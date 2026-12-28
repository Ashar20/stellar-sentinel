#![no_std]
//! Sentinel: a borrower-protection layer on top of a Blend lending pool.
//!
//! The Sentinel contract itself holds the Blend position, so the pool only ever sees
//! the contract as the borrower. The owner sets the rules (trigger health, target
//! health, a daily spending cap, a fee). A staked guardian may then repay debt from the
//! owner's pre-funded buffer, but only when health is below the trigger and only
//! within those rules. A guardian that sits out an unhealthy position past the grace
//! period can be slashed by anyone.

mod blend;
#[cfg(test)]
mod test;

use blend::{
    FeedAsset, FeedClient, PoolClient, Request, REQUEST_BORROW, REQUEST_REPAY,
    REQUEST_SUPPLY_COLLATERAL, REQUEST_WITHDRAW_COLLATERAL,
};
use soroban_sdk::{
    auth::{ContractContext, InvokerContractAuthEntry, SubContractInvocation},
    contract, contracterror, contractevent, contractimpl, contracttype,
    token::TokenClient,
    vec,
    xdr::ToXdr,
    Address, BytesN, Env, IntoVal, Symbol,
};

const SCALAR_7: i128 = 10_000_000;
const SCALAR_12: i128 = 1_000_000_000_000;
const BPS: i128 = 10_000;
const DAY: u64 = 86_400;
const TTL_THRESHOLD: u32 = 100_000;
const TTL_BUMP: u32 = 500_000;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    AlreadyOpen = 1,
    NotOpen = 2,
    BadSettings = 3,
    NoGuardian = 4,
    GuardianNotStaked = 5,
    PositionHealthy = 6,
    PositionUnhealthy = 7,
    NothingToRepay = 8,
    DailyCapReached = 9,
    NoPrice = 10,
    StalePrice = 11,
    NotFlagged = 12,
    GraceNotOver = 13,
    BadAmount = 14,
    Flagged = 15,
    StillAssigned = 16,
    NotAccepted = 17,
    BufferTooSmall = 18,
    NotOwner = 19,
    SlashCooldown = 20,
    NotYourGuardian = 21,
}

/// Rules the owner sets for their position.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Settings {
    pub pool: Address,
    /// Price feed used for the health check (SEP-40 `lastprice`).
    pub feed: Address,
    /// Asset that is borrowed and repaid, also the asset of the rescue buffer.
    pub debt_asset: Address,
    /// A rescue may only run when health is below this (scaled 1e7, 1.3 = 13_000_000).
    pub trigger_hf: i128,
    /// A rescue repays just enough to reach this health (scaled 1e7).
    pub target_hf: i128,
    /// Most the guardian may repay per UTC day, in debt asset units.
    pub daily_cap: i128,
    /// Guardian fee on each repaid amount, in basis points.
    pub fee_bps: u32,
    /// Oldest price (seconds) the health check accepts.
    pub max_price_age: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct State {
    pub guardian: Option<Address>,
    pub buffer: i128,
    /// Start of the current 24 h spending window (0 = none yet).
    pub window_start: u64,
    pub spent: i128,
    pub flagged_at: u64,
    pub last_slash: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    /// The one borrower this contract serves. Deploy one Sentinel per borrower.
    pub owner: Address,
    pub stake_token: Address,
    pub min_stake: i128,
    pub slash_bps: u32,
    pub grace_secs: u64,
}

#[contracttype]
enum Key {
    Config,
    Settings(Address),
    State(Address),
    Stake(Address),
    /// (owner, guardian): the guardian agreed to watch this owner.
    Accepted(Address, Address),
    /// How many owners currently rely on this guardian (blocks unstaking).
    Assigned(Address),
}

#[contractevent]
pub struct Rescued {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub repaid: i128,
    pub fee: i128,
    pub hf_before: i128,
    pub hf_after: i128,
}

#[contractevent]
pub struct Slashed {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub amount: i128,
}

#[contract]
pub struct Sentinel;

#[contractimpl]
impl Sentinel {
    pub fn __constructor(
        env: Env,
        owner: Address,
        stake_token: Address,
        min_stake: i128,
        slash_bps: u32,
        grace_secs: u64,
    ) {
        env.storage().instance().set(
            &Key::Config,
            &Config {
                owner,
                stake_token,
                min_stake,
                slash_bps,
                grace_secs,
            },
        );
    }

    // ---------------------------------------------------------------- owner

    /// Register a position with its rules. Call once per owner.
    pub fn open(env: Env, owner: Address, settings: Settings) -> Result<(), Error> {
        owner.require_auth();
        if owner != config(&env).owner {
            return Err(Error::NotOwner);
        }
        if load_settings(&env, &owner).is_some() {
            return Err(Error::AlreadyOpen);
        }
        if settings.trigger_hf <= SCALAR_7
            || settings.target_hf <= settings.trigger_hf
            || settings.daily_cap <= 0
            || settings.fee_bps > 1_000
            || settings.max_price_age == 0
            || settings.max_price_age > DAY
        {
            return Err(Error::BadSettings);
        }
        save_settings(&env, &owner, &settings);
        save_state(
            &env,
            &owner,
            &State {
                guardian: None,
                buffer: 0,
                window_start: 0,
                spent: 0,
                flagged_at: 0,
                last_slash: 0,
            },
        );
        Ok(())
    }

    /// Move `amount` of `asset` from the owner into the pool as collateral. The position
    /// is held by this contract.
    pub fn deposit_collateral(
        env: Env,
        owner: Address,
        asset: Address,
        amount: i128,
    ) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        let me = env.current_contract_address();
        TokenClient::new(&env, &asset).transfer(&owner, &me, &amount);
        authorize_transfer(&env, &asset, &s.pool, amount);
        PoolClient::new(&env, &s.pool).submit(
            &me,
            &me,
            &me,
            &vec![
                &env,
                Request {
                    address: asset,
                    amount,
                    request_type: REQUEST_SUPPLY_COLLATERAL,
                },
            ],
        );
        Ok(())
    }

    /// Borrow the debt asset against the deposited collateral. Tokens go to the owner.
    /// The borrow is refused if it would leave health below the trigger.
    pub fn borrow(env: Env, owner: Address, amount: i128) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        let me = env.current_contract_address();
        PoolClient::new(&env, &s.pool).submit(
            &me,
            &me,
            &owner,
            &vec![
                &env,
                Request {
                    address: s.debt_asset.clone(),
                    amount,
                    request_type: REQUEST_BORROW,
                },
            ],
        );
        if health_of(&env, &s)? < s.trigger_hf {
            return Err(Error::PositionUnhealthy);
        }
        Ok(())
    }

    /// Add funds the guardian may use for rescues.
    pub fn fund_buffer(env: Env, owner: Address, amount: i128) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        TokenClient::new(&env, &s.debt_asset).transfer(
            &owner,
            &env.current_contract_address(),
            &amount,
        );
        let mut st = load_state(&env, &owner);
        st.buffer += amount;
        save_state(&env, &owner, &st);
        Ok(())
    }

    /// Choose the guardian. It must have staked the minimum and have accepted this owner.
    pub fn set_guardian(env: Env, owner: Address, guardian: Address) -> Result<(), Error> {
        owner.require_auth();
        let settings = require_settings(&env, &owner)?;
        if stake_of(&env, &guardian) < config(&env).min_stake {
            return Err(Error::GuardianNotStaked);
        }
        let accepted: Option<BytesN<32>> = env
            .storage()
            .persistent()
            .get(&Key::Accepted(owner.clone(), guardian.clone()));
        if accepted != Some(hash_settings(&env, &settings)) {
            return Err(Error::NotAccepted);
        }
        let mut st = load_state(&env, &owner);
        if st.flagged_at != 0 {
            return Err(Error::Flagged);
        }
        if let Some(prev) = st.guardian.clone() {
            bump_assigned(&env, &prev, -1);
        }
        bump_assigned(&env, &guardian, 1);
        st.guardian = Some(guardian);
        save_state(&env, &owner, &st);
        Ok(())
    }

    /// Guardian steps down from one owner. Refused while the position is flagged, so
    /// a guardian cannot leave to dodge a slash.
    pub fn resign(env: Env, guardian: Address, owner: Address) -> Result<(), Error> {
        guardian.require_auth();
        require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        if st.guardian != Some(guardian.clone()) {
            return Err(Error::NotYourGuardian);
        }
        if st.flagged_at != 0 {
            return Err(Error::Flagged);
        }
        st.guardian = None;
        bump_assigned(&env, &guardian, -1);
        save_state(&env, &owner, &st);
        Ok(())
    }

    /// Drop the guardian. Refused while the position is flagged, so a guardian
    /// cannot be dodged after missing a rescue.
    pub fn clear_guardian(env: Env, owner: Address) -> Result<(), Error> {
        owner.require_auth();
        require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        if st.flagged_at != 0 {
            return Err(Error::Flagged);
        }
        if let Some(prev) = st.guardian.take() {
            bump_assigned(&env, &prev, -1);
        }
        save_state(&env, &owner, &st);
        Ok(())
    }

    /// Take unused rescue funds back out of the buffer.
    pub fn withdraw_buffer(env: Env, owner: Address, amount: i128) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        if amount > st.buffer {
            return Err(Error::BufferTooSmall);
        }
        st.buffer -= amount;
        save_state(&env, &owner, &st);
        TokenClient::new(&env, &s.debt_asset).transfer(
            &env.current_contract_address(),
            &owner,
            &amount,
        );
        Ok(())
    }

    /// Repay debt from the owner's own wallet. Any excess goes back to the owner.
    pub fn repay(env: Env, owner: Address, amount: i128) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        let me = env.current_contract_address();
        let amount = amount.min(owed_debt(&env, &s));
        if amount <= 0 {
            return Err(Error::NothingToRepay);
        }
        TokenClient::new(&env, &s.debt_asset).transfer(&owner, &me, &amount);
        authorize_transfer(&env, &s.debt_asset, &s.pool, amount);
        PoolClient::new(&env, &s.pool).submit(
            &me,
            &me,
            &owner,
            &vec![
                &env,
                Request {
                    address: s.debt_asset.clone(),
                    amount,
                    request_type: REQUEST_REPAY,
                },
            ],
        );
        Ok(())
    }

    /// Withdraw collateral. Refused if it would leave health below the trigger.
    pub fn withdraw_collateral(
        env: Env,
        owner: Address,
        asset: Address,
        amount: i128,
    ) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        let me = env.current_contract_address();
        PoolClient::new(&env, &s.pool).submit(
            &me,
            &me,
            &owner,
            &vec![
                &env,
                Request {
                    address: asset,
                    amount,
                    request_type: REQUEST_WITHDRAW_COLLATERAL,
                },
            ],
        );
        if health_of(&env, &s)? < s.trigger_hf {
            return Err(Error::PositionUnhealthy);
        }
        Ok(())
    }

    // ------------------------------------------------------------- guardian

    /// Put stake behind the guardian address. Stake can be slashed.
    pub fn stake(env: Env, guardian: Address, amount: i128) -> Result<(), Error> {
        guardian.require_auth();
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        let cfg = config(&env);
        TokenClient::new(&env, &cfg.stake_token).transfer(
            &guardian,
            &env.current_contract_address(),
            &amount,
        );
        set_stake(&env, &guardian, stake_of(&env, &guardian) + amount);
        Ok(())
    }

    /// Agree to watch one owner's position under exactly the rules that owner set
    /// (pass the hash from `settings_hash`, so the pool, feed, caps and fee were reviewed).
    /// Without this an owner could assign (and then slash) a guardian that never agreed.
    pub fn accept(
        env: Env,
        guardian: Address,
        owner: Address,
        settings_hash: BytesN<32>,
    ) -> Result<(), Error> {
        guardian.require_auth();
        let s = require_settings(&env, &owner)?;
        if settings_hash != hash_settings(&env, &s) {
            return Err(Error::NotAccepted);
        }
        let key = Key::Accepted(owner, guardian);
        env.storage().persistent().set(&key, &settings_hash);
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
        Ok(())
    }

    /// Take stake back, only while no owner relies on this guardian.
    pub fn unstake(env: Env, guardian: Address, amount: i128) -> Result<(), Error> {
        guardian.require_auth();
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        if assigned_count(&env, &guardian) > 0 {
            return Err(Error::StillAssigned);
        }
        let have = stake_of(&env, &guardian);
        if amount > have {
            return Err(Error::BadAmount);
        }
        set_stake(&env, &guardian, have - amount);
        TokenClient::new(&env, &config(&env).stake_token).transfer(
            &env.current_contract_address(),
            &guardian,
            &amount,
        );
        Ok(())
    }

    /// Repay debt from the owner's buffer. Only the assigned guardian, only below the
    /// trigger, only up to what restores the target health, the daily cap and the buffer.
    pub fn rescue(env: Env, owner: Address) -> Result<i128, Error> {
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        let guardian = st.guardian.clone().ok_or(Error::NoGuardian)?;
        guardian.require_auth();

        let me = env.current_contract_address();
        let (c_eff, l_eff) = effective_values(&env, &s)?;
        let hf_before = ratio(c_eff, l_eff);
        if hf_before >= s.trigger_hf {
            return Err(Error::PositionHealthy);
        }

        // rolling 24 h spending window, opened by the first rescue
        let now = env.ledger().timestamp();
        if st.window_start == 0 || now >= st.window_start + DAY {
            st.window_start = now;
            st.spent = 0;
        }
        let cap_left = s.daily_cap - st.spent;
        if cap_left <= 0 {
            return Err(Error::DailyCapReached);
        }

        // Effective liability that must go away so that c_eff / l_new == target.
        let l_target = c_eff * SCALAR_7 / s.target_hf;
        let l_cut = l_eff - l_target;
        if l_cut <= 0 {
            return Err(Error::NothingToRepay);
        }

        let pool = PoolClient::new(&env, &s.pool);
        let reserve = pool.get_reserve(&s.debt_asset);
        let price = price_of(&env, &s.feed, &s.debt_asset, s.max_price_age)?;
        // debt value to repay = l_cut * l_factor, converted into asset units
        let value = l_cut * reserve.config.l_factor as i128 / SCALAR_7;
        let mut amount = value * reserve.scalar / price;

        // never repay more than is owed
        let positions = pool.get_positions(&me);
        let list = pool.get_reserve_list();
        let mut owed = 0i128;
        for (idx, d_tokens) in positions.liabilities.iter() {
            if list.get(idx) == Some(s.debt_asset.clone()) {
                owed = d_tokens * reserve.data.d_rate / SCALAR_12;
            }
        }
        if amount > owed {
            amount = owed;
        }
        // cap, buffer (the fee comes out of the buffer too)
        if amount > cap_left {
            amount = cap_left;
        }
        let max_by_buffer = st.buffer * BPS / (BPS + s.fee_bps as i128);
        if amount > max_by_buffer {
            amount = max_by_buffer;
        }
        if amount <= 0 {
            return Err(Error::NothingToRepay);
        }

        authorize_transfer(&env, &s.debt_asset, &s.pool, amount);
        pool.submit(
            &me,
            &me,
            &me,
            &vec![
                &env,
                Request {
                    address: s.debt_asset.clone(),
                    amount,
                    request_type: REQUEST_REPAY,
                },
            ],
        );

        let fee = amount * s.fee_bps as i128 / BPS;
        if fee > 0 {
            TokenClient::new(&env, &s.debt_asset).transfer(&me, &guardian, &fee);
        }
        st.buffer -= amount + fee;
        st.spent += amount;
        st.flagged_at = 0;
        save_state(&env, &owner, &st);

        let hf_after = health_of(&env, &s)?;
        Rescued {
            owner,
            guardian,
            repaid: amount,
            fee,
            hf_before,
            hf_after,
        }
        .publish(&env);
        Ok(hf_after)
    }

    // ------------------------------------------------------ accountability

    /// Anyone: record that the position is below the trigger (or clear the mark if healthy).
    pub fn flag(env: Env, owner: Address) -> Result<(), Error> {
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        if st.guardian.is_none() {
            return Err(Error::NoGuardian);
        }
        let healthy = health_of(&env, &s)? >= s.trigger_hf;
        if healthy {
            st.flagged_at = 0;
        } else if st.flagged_at == 0 {
            st.flagged_at = env.ledger().timestamp();
        }
        save_state(&env, &owner, &st);
        Ok(())
    }

    /// Anyone: if the position stayed below the trigger for the whole grace period while the
    /// buffer could have paid for a rescue, part of the guardian's stake goes to the owner.
    pub fn slash(env: Env, owner: Address) -> Result<i128, Error> {
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        let guardian = st.guardian.clone().ok_or(Error::NoGuardian)?;
        let cfg = config(&env);
        if st.flagged_at == 0 {
            return Err(Error::NotFlagged);
        }
        if env.ledger().timestamp() < st.flagged_at + cfg.grace_secs {
            return Err(Error::GraceNotOver);
        }
        if health_of(&env, &s)? >= s.trigger_hf {
            return Err(Error::PositionHealthy);
        }
        // Only a guardian that could actually have rescued can be slashed.
        if rescue_capacity(&env, &s, &st) <= 0 {
            return Err(Error::NothingToRepay);
        }
        let now = env.ledger().timestamp();
        if st.last_slash != 0 && now < st.last_slash + DAY {
            return Err(Error::SlashCooldown);
        }
        let stake = stake_of(&env, &guardian);
        let cut = stake * cfg.slash_bps as i128 / BPS;
        if cut <= 0 {
            return Err(Error::GuardianNotStaked);
        }
        set_stake(&env, &guardian, stake - cut);
        TokenClient::new(&env, &cfg.stake_token).transfer(
            &env.current_contract_address(),
            &owner,
            &cut,
        );
        st.flagged_at = 0;
        st.last_slash = now;
        save_state(&env, &owner, &st);
        Slashed {
            owner,
            guardian,
            amount: cut,
        }
        .publish(&env);
        Ok(cut)
    }

    // ---------------------------------------------------------------- views

    /// Health factor scaled by 1e7 (1.5 = 15_000_000), using the owner's price feed.
    pub fn health(env: Env, owner: Address) -> Result<i128, Error> {
        let s = require_settings(&env, &owner)?;
        health_of(&env, &s)
    }

    /// Hash of the owner's settings. A guardian passes this to `accept`.
    pub fn settings_hash(env: Env, owner: Address) -> Result<BytesN<32>, Error> {
        let s = require_settings(&env, &owner)?;
        Ok(hash_settings(&env, &s))
    }

    pub fn settings(env: Env, owner: Address) -> Option<Settings> {
        load_settings(&env, &owner)
    }

    pub fn state(env: Env, owner: Address) -> State {
        load_state(&env, &owner)
    }

    pub fn stake_of(env: Env, guardian: Address) -> i128 {
        stake_of(&env, &guardian)
    }
}

// ------------------------------------------------------------------ helpers

/// (effective collateral, effective liabilities) in the feed's price scale.
fn effective_values(env: &Env, s: &Settings) -> Result<(i128, i128), Error> {
    let me = env.current_contract_address();
    let pool = PoolClient::new(env, &s.pool);
    let positions = pool.get_positions(&me);
    let list = pool.get_reserve_list();

    let mut c_eff = 0i128;
    for (idx, b_tokens) in positions.collateral.iter() {
        let asset = list.get(idx).ok_or(Error::NoPrice)?;
        let r = pool.get_reserve(&asset);
        let price = price_of(env, &s.feed, &asset, s.max_price_age)?;
        let underlying = b_tokens * r.data.b_rate / SCALAR_12;
        let value = underlying * price / r.scalar;
        c_eff += value * r.config.c_factor as i128 / SCALAR_7;
    }
    let mut l_eff = 0i128;
    for (idx, d_tokens) in positions.liabilities.iter() {
        let asset = list.get(idx).ok_or(Error::NoPrice)?;
        let r = pool.get_reserve(&asset);
        let price = price_of(env, &s.feed, &asset, s.max_price_age)?;
        let underlying = d_tokens * r.data.d_rate / SCALAR_12;
        let value = underlying * price / r.scalar;
        l_eff += value * SCALAR_7 / r.config.l_factor as i128;
    }
    Ok((c_eff, l_eff))
}

/// Most a guardian could repay right now: what is left of the daily cap, and what the
/// buffer covers after the fee.
fn rescue_capacity(env: &Env, s: &Settings, st: &State) -> i128 {
    let now = env.ledger().timestamp();
    let spent = if st.window_start == 0 || now >= st.window_start + DAY {
        0
    } else {
        st.spent
    };
    let cap_left = s.daily_cap - spent;
    let by_buffer = st.buffer * BPS / (BPS + s.fee_bps as i128);
    if cap_left < by_buffer {
        cap_left
    } else {
        by_buffer
    }
}

/// Debt currently owed to the pool in the debt asset, in asset units.
fn owed_debt(env: &Env, s: &Settings) -> i128 {
    let pool = PoolClient::new(env, &s.pool);
    let positions = pool.get_positions(&env.current_contract_address());
    let list = pool.get_reserve_list();
    let reserve = pool.get_reserve(&s.debt_asset);
    let mut owed = 0i128;
    for (idx, d_tokens) in positions.liabilities.iter() {
        if list.get(idx) == Some(s.debt_asset.clone()) {
            owed = d_tokens * reserve.data.d_rate / SCALAR_12;
        }
    }
    owed
}

fn ratio(c_eff: i128, l_eff: i128) -> i128 {
    if l_eff == 0 {
        i128::MAX
    } else {
        c_eff * SCALAR_7 / l_eff
    }
}

fn health_of(env: &Env, s: &Settings) -> Result<i128, Error> {
    let (c, l) = effective_values(env, s)?;
    Ok(ratio(c, l))
}

fn price_of(env: &Env, feed: &Address, asset: &Address, max_age: u64) -> Result<i128, Error> {
    let p = FeedClient::new(env, feed)
        .lastprice(&FeedAsset::Stellar(asset.clone()))
        .ok_or(Error::NoPrice)?;
    if p.price <= 0 {
        return Err(Error::NoPrice);
    }
    if p.timestamp + max_age < env.ledger().timestamp() {
        return Err(Error::StalePrice);
    }
    Ok(p.price)
}

/// Pre-authorize the pool's inner `transfer(from = this contract)` call.
fn authorize_transfer(env: &Env, token: &Address, to: &Address, amount: i128) {
    let me = env.current_contract_address();
    env.authorize_as_current_contract(vec![
        env,
        InvokerContractAuthEntry::Contract(SubContractInvocation {
            context: ContractContext {
                contract: token.clone(),
                fn_name: Symbol::new(env, "transfer"),
                args: (me, to.clone(), amount).into_val(env),
            },
            sub_invocations: vec![env],
        }),
    ]);
}

fn hash_settings(env: &Env, s: &Settings) -> BytesN<32> {
    env.crypto().sha256(&s.clone().to_xdr(env)).to_bytes()
}

fn config(env: &Env) -> Config {
    env.storage().instance().extend_ttl(TTL_THRESHOLD, TTL_BUMP);
    env.storage().instance().get(&Key::Config).unwrap()
}

fn require_settings(env: &Env, owner: &Address) -> Result<Settings, Error> {
    if *owner != config(env).owner {
        return Err(Error::NotOwner);
    }
    load_settings(env, owner).ok_or(Error::NotOpen)
}

fn load_settings(env: &Env, owner: &Address) -> Option<Settings> {
    let key = Key::Settings(owner.clone());
    let v = env.storage().persistent().get(&key);
    if v.is_some() {
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
    }
    v
}

fn save_settings(env: &Env, owner: &Address, s: &Settings) {
    let key = Key::Settings(owner.clone());
    env.storage().persistent().set(&key, s);
    env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
}

fn load_state(env: &Env, owner: &Address) -> State {
    let key = Key::State(owner.clone());
    let st = env.storage().persistent().get(&key).unwrap_or(State {
        guardian: None,
        buffer: 0,
        window_start: 0,
        spent: 0,
        flagged_at: 0,
        last_slash: 0,
    });
    if env.storage().persistent().has(&key) {
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
    }
    st
}

fn save_state(env: &Env, owner: &Address, st: &State) {
    let key = Key::State(owner.clone());
    env.storage().persistent().set(&key, st);
    env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
}

fn stake_of(env: &Env, guardian: &Address) -> i128 {
    let key = Key::Stake(guardian.clone());
    let v: Option<i128> = env.storage().persistent().get(&key);
    if v.is_some() {
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
    }
    v.unwrap_or(0)
}

fn assigned_count(env: &Env, guardian: &Address) -> u32 {
    let key = Key::Assigned(guardian.clone());
    let v: Option<u32> = env.storage().persistent().get(&key);
    if v.is_some() {
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
    }
    v.unwrap_or(0)
}

fn bump_assigned(env: &Env, guardian: &Address, delta: i32) {
    let key = Key::Assigned(guardian.clone());
    let n = (assigned_count(env, guardian) as i32 + delta).max(0) as u32;
    env.storage().persistent().set(&key, &n);
    env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
}

fn set_stake(env: &Env, guardian: &Address, amount: i128) {
    let key = Key::Stake(guardian.clone());
    env.storage().persistent().set(&key, &amount);
    env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
}
