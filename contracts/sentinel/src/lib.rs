#![no_std]
//! Sentinel: a borrower-protection layer on top of a Blend lending pool.
//!
//! The Sentinel contract itself holds the Blend position, so the pool only ever sees
//! the contract as the borrower. The owner sets the rules (trigger health, target
//! health, a cap per 24 hours, a fee). Guardians compete in a market: each registers a
//! quote key and signs quotes (premium, bond, advance limit, rescue deadline, term). The
//! owner buys protection from one, paying the premium; the guardian's bond is locked for
//! the term. Below the trigger the guardian repays debt, first from the owner's buffer and
//! then, up to its quoted limit, from its own funds (an advance the owner repays). A
//! guardian that misses its rescue deadline can be slashed by anyone.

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
    Address, Bytes, BytesN, Env, IntoVal, Map, String, Symbol, Vec,
};

const SCALAR_7: i128 = 10_000_000;
const SCALAR_12: i128 = 1_000_000_000_000;
const BPS: i128 = 10_000;
/// Owners one contract serves. The ledger is brought in line with the pool by walking them, so it is bounded.
const MAX_OWNERS: u32 = 32;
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
    StillLocked = 16,
    BufferTooSmall = 17,
    NotOwner = 18,
    PolicyActive = 19,
    PolicyExpired = 20,
    PolicyNotEnded = 21,
    QuoteExpired = 22,
    QuoteReplayed = 23,
    NoPubkey = 24,
    BondTooSmall = 25,
    DeadlineTooShort = 26,
    BadTerm = 27,
    AdvanceOutstanding = 28,
    NotYourPolicy = 29,
    MemoTooLong = 30,
    /// The request would take more than this owner has in the shared position.
    NotYours = 31,
    /// This contract already serves the most owners it can keep in step with the pool.
    TooManyOwners = 32,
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
    pub buffer: i128,
    /// Start of the current 24 h spending window (0 = none yet).
    pub window_start: u64,
    pub spent: i128,
    pub flagged_at: u64,
    /// Advance (guardian funds used in a rescue) the owner still owes, and to whom.
    pub owed: i128,
    pub owed_to: Option<Address>,
}

/// What a guardian signs and an owner buys.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Quote {
    pub guardian: Address,
    /// Paid by the owner to the guardian when the policy is bought (stake token units).
    pub premium: i128,
    /// Stake the guardian locks for the term; the slash is taken from it.
    pub bond: i128,
    /// Most guardian money that may be outstanding as an advance (debt asset units).
    pub advance_cap: i128,
    /// Seconds the guardian has to rescue after the position is flagged.
    pub deadline_secs: u64,
    /// Seconds the policy lasts.
    pub term_secs: u64,
    /// Latest ledger time at which this quote may be bought.
    pub expiry: u64,
    pub nonce: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Policy {
    pub guardian: Address,
    pub premium: i128,
    pub bond: i128,
    pub advance_cap: i128,
    pub deadline_secs: u64,
    pub expires_at: u64,
}

/// What a rescue would do right now (used by `rescue` and by guardians deciding whether to act).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RescuePlan {
    pub hf_before: i128,
    pub total: i128,
    pub from_buffer: i128,
    /// Part of `total` the guardian would put up from its own funds.
    pub advance: i128,
    /// Fee the guardian would earn, paid from the buffer.
    pub fee: i128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub stake_token: Address,
    /// Smallest bond a quote may carry.
    pub min_stake: i128,
    /// Share of the bond taken on a slash, in basis points (10_000 = the whole bond).
    pub slash_bps: u32,
    /// Shortest rescue deadline a quote may carry.
    pub min_deadline_secs: u64,
    /// The one Blend pool and price feed every owner of this contract uses. They are fixed at
    /// deployment so one owner cannot point their rules at a feed that overstates their collateral
    /// (all owners share one Blend position held by this contract).
    pub pool: Address,
    pub feed: Address,
}

/// What one owner holds inside the contract's shared Blend position, in pool tokens by reserve index.
/// Health, rescues and limits are computed from this, never from the shared total.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnerPos {
    pub collateral: Map<u32, i128>,
    pub liabilities: Map<u32, i128>,
}

#[contracttype]
enum Key {
    Config,
    Pos(Address),
    /// Sum of every owner's tallies: what the pool should hold for this contract.
    Total,
    /// Every owner that has opened, in order.
    Owners,
    Settings(Address),
    State(Address),
    Policy(Address),
    Stake(Address),
    /// Stake currently locked as bonds.
    Locked(Address),
    /// Key the guardian signs quotes with.
    Pubkey(Address),
    Nonce(Address, u64),
}

#[contractevent]
pub struct PolicyBought {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub premium: i128,
    pub bond: i128,
    pub advance_cap: i128,
    pub deadline_secs: u64,
    pub expires_at: u64,
}

#[contractevent]
pub struct PolicyEnded {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
}

#[contractevent]
pub struct Rescued {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub repaid: i128,
    pub fee: i128,
    /// Part of `repaid` that came from the guardian's own funds.
    pub advanced: i128,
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

/// Blend changed the shared position without us (a liquidation): the ledger was brought back in line.
#[contractevent]
pub struct Reconciled {
    /// Reserves where collateral was taken from owners.
    pub collateral_reserves: u32,
    /// Reserves where debt was cleared for owners.
    pub debt_reserves: u32,
}

#[contractevent]
pub struct Flagged {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub hf: i128,
    /// Ledger time after which the guardian can be slashed if the position is still unhealthy.
    pub slashable_at: u64,
}

#[contractevent]
pub struct AdvanceRepaid {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub amount: i128,
    pub still_owed: i128,
}

/// The guardian's own record of a decision (act, refuse, wait), for the public audit trail.
#[contractevent]
pub struct Decision {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub code: u32,
    pub memo: String,
}

#[contract]
pub struct Sentinel;

#[contractimpl]
impl Sentinel {
    pub fn __constructor(
        env: Env,
        stake_token: Address,
        min_stake: i128,
        slash_bps: u32,
        min_deadline_secs: u64,
        pool: Address,
        feed: Address,
    ) {
        env.storage().instance().set(
            &Key::Config,
            &Config {
                stake_token,
                min_stake,
                slash_bps,
                min_deadline_secs,
                pool,
                feed,
            },
        );
    }

    // ---------------------------------------------------------------- owner

    /// Register a position with its rules. Call once per owner.
    pub fn open(env: Env, owner: Address, settings: Settings) -> Result<(), Error> {
        owner.require_auth();
        if load_settings(&env, &owner).is_some() {
            return Err(Error::AlreadyOpen);
        }
        let cfg = config(&env);
        if settings.pool != cfg.pool || settings.feed != cfg.feed {
            return Err(Error::BadSettings);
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
        let mut owners = load_owners(&env);
        if owners.len() >= MAX_OWNERS {
            return Err(Error::TooManyOwners);
        }
        owners.push_back(owner.clone());
        save_owners(&env, &owners);
        save_settings(&env, &owner, &settings);
        save_state(
            &env,
            &owner,
            &State {
                buffer: 0,
                window_start: 0,
                spent: 0,
                flagged_at: 0,
                owed: 0,
                owed_to: None,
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
        submit_tracked(&env, &s, &owner, &me, Some(((&asset).clone(), amount)), vec![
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
        if load_state(&env, &owner).owed > 0 {
            // an unrepaid guardian advance is unsecured: the owner may not pull money out first
            return Err(Error::AdvanceOutstanding);
        }
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        submit_tracked(&env, &s, &owner, &owner, None, vec![
                &env,
                Request {
                    address: s.debt_asset.clone(),
                    amount,
                    request_type: REQUEST_BORROW,
                },
            ],
        );
        if health_of(&env, &s, &owner)? < s.trigger_hf {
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

    /// Buy protection from a guardian: pay the premium, lock the guardian's bond, start the
    /// term. The quote must be signed by the key the guardian registered, and is bound to this
    /// contract, this owner and these exact rules. Only while the position is healthy.
    pub fn buy_protection(
        env: Env,
        owner: Address,
        quote: Quote,
        signature: BytesN<64>,
    ) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        let cfg = config(&env);
        let now = env.ledger().timestamp();
        let st = load_state(&env, &owner);
        if load_policy(&env, &owner).is_some() {
            return Err(Error::PolicyActive);
        }
        if st.owed > 0 {
            return Err(Error::AdvanceOutstanding);
        }
        if now > quote.expiry {
            return Err(Error::QuoteExpired);
        }
        if quote.bond < cfg.min_stake || quote.bond <= 0 {
            return Err(Error::BondTooSmall);
        }
        if quote.deadline_secs < cfg.min_deadline_secs {
            return Err(Error::DeadlineTooShort);
        }
        if quote.term_secs == 0 || quote.term_secs > 25 * DAY || quote.premium < 0 || quote.advance_cap < 0 {
            return Err(Error::BadTerm);
        }
        let nonce_key = Key::Nonce(quote.guardian.clone(), quote.nonce);
        if env.storage().persistent().has(&nonce_key) {
            return Err(Error::QuoteReplayed);
        }
        let pubkey: BytesN<32> = env
            .storage()
            .persistent()
            .get(&Key::Pubkey(quote.guardian.clone()))
            .ok_or(Error::NoPubkey)?;
        let free = stake_of(&env, &quote.guardian) - locked_of(&env, &quote.guardian);
        if free < quote.bond {
            return Err(Error::GuardianNotStaked);
        }
        if health_of(&env, &s, &owner)? < s.trigger_hf {
            return Err(Error::PositionUnhealthy);
        }
        let msg = quote_message(&env, &owner, &quote, &hash_settings(&env, &s));
        env.crypto().ed25519_verify(&pubkey, &msg, &signature);

        env.storage().persistent().set(&nonce_key, &true);
        env.storage().persistent().extend_ttl(&nonce_key, TTL_THRESHOLD, TTL_BUMP);
        set_locked(&env, &quote.guardian, locked_of(&env, &quote.guardian) + quote.bond);
        if quote.premium > 0 {
            TokenClient::new(&env, &cfg.stake_token).transfer(&owner, &quote.guardian, &quote.premium);
        }
        let expires_at = now + quote.term_secs;
        save_policy(
            &env,
            &owner,
            &Policy {
                guardian: quote.guardian.clone(),
                premium: quote.premium,
                bond: quote.bond,
                advance_cap: quote.advance_cap,
                deadline_secs: quote.deadline_secs,
                expires_at,
            },
        );
        PolicyBought {
            owner,
            guardian: quote.guardian,
            premium: quote.premium,
            bond: quote.bond,
            advance_cap: quote.advance_cap,
            deadline_secs: quote.deadline_secs,
            expires_at,
        }
        .publish(&env);
        Ok(())
    }

    /// Anyone: close a policy whose term is over (and that is not flagged), unlocking the
    /// guardian's bond.
    pub fn end_policy(env: Env, owner: Address) -> Result<(), Error> {
        require_settings(&env, &owner)?;
        let st = load_state(&env, &owner);
        let p = load_policy(&env, &owner).ok_or(Error::NoGuardian)?;
        if env.ledger().timestamp() < p.expires_at || st.flagged_at != 0 {
            return Err(Error::PolicyNotEnded);
        }
        close_policy(&env, &owner, &p);
        Ok(())
    }

    /// Pay back an advance the guardian made during a rescue, from the owner's wallet.
    pub fn repay_advance(env: Env, owner: Address, amount: i128) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        let to = st.owed_to.clone().ok_or(Error::NothingToRepay)?;
        let amount = amount.min(st.owed);
        if amount <= 0 {
            return Err(Error::NothingToRepay);
        }
        TokenClient::new(&env, &s.debt_asset).transfer(&owner, &to, &amount);
        st.owed -= amount;
        if st.owed == 0 {
            st.owed_to = None;
        }
        save_state(&env, &owner, &st);
        AdvanceRepaid {
            owner,
            guardian: to,
            amount,
            still_owed: st.owed,
        }
        .publish(&env);
        Ok(())
    }

    /// Take unused rescue funds back out of the buffer.
    pub fn withdraw_buffer(env: Env, owner: Address, amount: i128) -> Result<(), Error> {
        owner.require_auth();
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        if st.owed > 0 {
            return Err(Error::AdvanceOutstanding);
        }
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
        let token = TokenClient::new(&env, &s.debt_asset);
        // Pull exactly what the owner asked for (their signature covers this amount), repay no more
        // than the debt, which grows every ledger, and hand any excess straight back.
        token.transfer(&owner, &me, &amount);
        let pay = amount.min(owed_debt(&env, &s, &owner));
        if pay <= 0 {
            return Err(Error::NothingToRepay);
        }
        if amount > pay {
            token.transfer(&me, &owner, &(amount - pay));
        }
        let amount = pay;
        submit_tracked(&env, &s, &owner, &owner, Some(((&s.debt_asset).clone(), amount)), vec![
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
        if load_state(&env, &owner).owed > 0 {
            // an unrepaid guardian advance is unsecured: the owner may not pull money out first
            return Err(Error::AdvanceOutstanding);
        }
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        submit_tracked(&env, &s, &owner, &owner, None, vec![
                &env,
                Request {
                    address: asset,
                    amount,
                    request_type: REQUEST_WITHDRAW_COLLATERAL,
                },
            ],
        );
        if health_of(&env, &s, &owner)? < s.trigger_hf {
            return Err(Error::PositionUnhealthy);
        }
        Ok(())
    }

    // ------------------------------------------------------------- guardian

    /// Put stake behind the guardian address. Stake can be slashed (up to the bond of a policy).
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

    /// Register the ed25519 key this guardian signs quotes with. Only the guardian can do it.
    pub fn register(env: Env, guardian: Address, pubkey: BytesN<32>) {
        guardian.require_auth();
        let key = Key::Pubkey(guardian);
        env.storage().persistent().set(&key, &pubkey);
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
    }

    /// Take stake back, only what is not locked as a bond.
    pub fn unstake(env: Env, guardian: Address, amount: i128) -> Result<(), Error> {
        guardian.require_auth();
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        let free = stake_of(&env, &guardian) - locked_of(&env, &guardian);
        if amount > free {
            return Err(Error::StillLocked);
        }
        set_stake(&env, &guardian, stake_of(&env, &guardian) - amount);
        TokenClient::new(&env, &config(&env).stake_token).transfer(
            &env.current_contract_address(),
            &guardian,
            &amount,
        );
        Ok(())
    }

    /// Repay debt. Only the policy's guardian, only below the trigger, only up to what restores
    /// the target health and the cap. The buffer pays first (plus the fee); if it is not enough,
    /// the guardian advances its own funds up to the quoted limit, which the owner then owes.
    pub fn rescue(env: Env, owner: Address) -> Result<i128, Error> {
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        let p = load_policy(&env, &owner).ok_or(Error::NoGuardian)?;
        let guardian = p.guardian.clone();
        guardian.require_auth();
        let now = env.ledger().timestamp();
        if now >= p.expires_at && st.flagged_at == 0 {
            return Err(Error::PolicyExpired);
        }

        let me = env.current_contract_address();
        let plan = plan_rescue(&env, &s, &owner, &st, &p)?;
        let RescuePlan { hf_before, total, from_buffer, advance, fee } = plan;
        // rolling 24 h spending window, opened by the first rescue
        if st.window_start == 0 || now >= st.window_start + DAY {
            st.window_start = now;
            st.spent = 0;
        }

        let token = TokenClient::new(&env, &s.debt_asset);
        if advance > 0 {
            // Pulled with the allowance the guardian granted this contract (`approve`), because the
            // exact amount depends on interest accrued by the ledger the transaction lands in.
            token.transfer_from(&me, &guardian, &me, &advance);
        }
        submit_tracked(&env, &s, &owner, &me, Some(((&s.debt_asset).clone(), total)), vec![
                &env,
                Request {
                    address: s.debt_asset.clone(),
                    amount: total,
                    request_type: REQUEST_REPAY,
                },
            ],
        );

        if fee > 0 {
            token.transfer(&me, &guardian, &fee);
        }
        st.buffer -= from_buffer + fee;
        st.spent += total;
        if advance > 0 {
            st.owed += advance;
            st.owed_to = Some(guardian.clone());
        }
        // A partial rescue does not reset the slash clock: only a position back above the trigger does.
        let hf_after = health_of(&env, &s, &owner)?;
        if hf_after >= s.trigger_hf {
            st.flagged_at = 0;
        }
        save_state(&env, &owner, &st);
        Rescued {
            owner,
            guardian,
            repaid: total,
            fee,
            advanced: advance,
            hf_before,
            hf_after,
        }
        .publish(&env);
        Ok(hf_after)
    }

    /// The assigned guardian records a decision (act, refuse, wait) for the public audit trail.
    pub fn log_decision(
        env: Env,
        guardian: Address,
        owner: Address,
        code: u32,
        memo: String,
    ) -> Result<(), Error> {
        guardian.require_auth();
        require_settings(&env, &owner)?;
        let p = load_policy(&env, &owner).ok_or(Error::NoGuardian)?;
        if p.guardian != guardian {
            return Err(Error::NotYourPolicy);
        }
        if memo.len() > 200 {
            return Err(Error::MemoTooLong);
        }
        Decision { owner, guardian, code, memo }.publish(&env);
        Ok(())
    }

    // ------------------------------------------------------ accountability

    /// Anyone: record that the position is below the trigger (or clear the mark if healthy).
    pub fn flag(env: Env, owner: Address) -> Result<(), Error> {
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        let p = load_policy(&env, &owner).ok_or(Error::NoGuardian)?;
        if env.ledger().timestamp() >= p.expires_at && st.flagged_at == 0 {
            return Err(Error::PolicyExpired);
        }
        let hf = health_of(&env, &s, &owner)?;
        if hf >= s.trigger_hf {
            st.flagged_at = 0;
        } else if st.flagged_at == 0 {
            st.flagged_at = env.ledger().timestamp();
            Flagged {
                owner: owner.clone(),
                guardian: p.guardian.clone(),
                hf,
                slashable_at: st.flagged_at + p.deadline_secs,
            }
            .publish(&env);
        }
        save_state(&env, &owner, &st);
        Ok(())
    }

    /// Anyone: if the position stayed below the trigger for the guardian's whole rescue deadline
    /// while a rescue was possible, the bond is slashed to the owner and the policy ends.
    pub fn slash(env: Env, owner: Address) -> Result<i128, Error> {
        let s = require_settings(&env, &owner)?;
        let mut st = load_state(&env, &owner);
        let p = load_policy(&env, &owner).ok_or(Error::NoGuardian)?;
        let cfg = config(&env);
        if st.flagged_at == 0 {
            return Err(Error::NotFlagged);
        }
        if env.ledger().timestamp() < st.flagged_at + p.deadline_secs {
            return Err(Error::GraceNotOver);
        }
        if health_of(&env, &s, &owner)? >= s.trigger_hf {
            return Err(Error::PositionHealthy);
        }
        // Only a guardian that could actually have rescued can be slashed.
        if rescue_capacity(&env, &s, &owner, &st, &p) <= 0 {
            return Err(Error::NothingToRepay);
        }
        let stake = stake_of(&env, &p.guardian);
        let cut = (p.bond * cfg.slash_bps as i128 / BPS).min(stake);
        if cut <= 0 {
            return Err(Error::GuardianNotStaked);
        }
        set_stake(&env, &p.guardian, stake - cut);
        TokenClient::new(&env, &cfg.stake_token).transfer(
            &env.current_contract_address(),
            &owner,
            &cut,
        );
        st.flagged_at = 0;
        save_state(&env, &owner, &st);
        close_policy(&env, &owner, &p);
        Slashed {
            owner,
            guardian: p.guardian,
            amount: cut,
        }
        .publish(&env);
        Ok(cut)
    }

    // ---------------------------------------------------------------- views

    /// Health factor scaled by 1e7 (1.5 = 15_000_000), using the owner's price feed.
    /// Anyone: bring the ledger in line with the pool. Every other call that reads a position
    /// does this first, so this only matters if you want to see the effect of a liquidation now.
    pub fn reconcile(env: Env, owner: Address) -> Result<(), Error> {
        require_settings(&env, &owner)?;
        Ok(())
    }

    /// What this owner holds inside the shared position (after bringing the ledger in line).
    pub fn position_of(env: Env, owner: Address) -> Result<OwnerPos, Error> {
        require_settings(&env, &owner)?;
        Ok(load_pos(&env, &owner))
    }

    /// What the ledger says the pool holds for this contract (the sum of all owners).
    pub fn totals(env: Env) -> OwnerPos {
        load_total(&env)
    }

    pub fn health(env: Env, owner: Address) -> Result<i128, Error> {
        let s = require_settings(&env, &owner)?;
        health_of(&env, &s, &owner)
    }

    /// Hash of the owner's settings. Every quote is bound to it.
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

    /// What `rescue` would do right now, without doing it.
    pub fn preview_rescue(env: Env, owner: Address) -> Result<RescuePlan, Error> {
        let s = require_settings(&env, &owner)?;
        let st = load_state(&env, &owner);
        let p = load_policy(&env, &owner).ok_or(Error::NoGuardian)?;
        plan_rescue(&env, &s, &owner, &st, &p)
    }

    /// Stake currently locked as bonds.
    pub fn locked_of(env: Env, guardian: Address) -> i128 {
        locked_of(&env, &guardian)
    }

    pub fn get_config(env: Env) -> Config {
        config(&env)
    }

    pub fn policy(env: Env, owner: Address) -> Option<Policy> {
        load_policy(&env, &owner)
    }

    pub fn pubkey_of(env: Env, guardian: Address) -> Option<BytesN<32>> {
        env.storage().persistent().get(&Key::Pubkey(guardian))
    }

    /// The exact bytes a guardian signs for this quote (so off-chain signers can check themselves).
    pub fn quote_message(env: Env, owner: Address, quote: Quote) -> Result<Bytes, Error> {
        let s = require_settings(&env, &owner)?;
        Ok(quote_message(&env, &owner, &quote, &hash_settings(&env, &s)))
    }
}

// ------------------------------------------------------------------ helpers

/// (effective collateral, effective liabilities) in the feed's price scale.
fn effective_values(env: &Env, s: &Settings, owner: &Address) -> Result<(i128, i128), Error> {
    values_of(env, s, &load_pos(env, owner))
}

fn values_of(env: &Env, s: &Settings, positions: &OwnerPos) -> Result<(i128, i128), Error> {
    let pool = PoolClient::new(env, &s.pool);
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

/// Work out a rescue: how much to repay, from which funds, and the fee. Nothing is changed.
fn plan_rescue(env: &Env, s: &Settings, owner: &Address, st: &State, p: &Policy) -> Result<RescuePlan, Error> {
    let now = env.ledger().timestamp();
    let (c_eff, l_eff) = effective_values(env, s, owner)?;
    let hf_before = ratio(c_eff, l_eff);
    if hf_before >= s.trigger_hf {
        return Err(Error::PositionHealthy);
    }
    let spent = if st.window_start == 0 || now >= st.window_start + DAY {
        0
    } else {
        st.spent
    };
    let cap_left = s.daily_cap - spent;
    if cap_left <= 0 {
        return Err(Error::DailyCapReached);
    }
    // Effective liability that must go away so that c_eff / l_new == target.
    let l_target = c_eff * SCALAR_7 / s.target_hf;
    let l_cut = l_eff - l_target;
    if l_cut <= 0 {
        return Err(Error::NothingToRepay);
    }
    let pool = PoolClient::new(env, &s.pool);
    let reserve = pool.get_reserve(&s.debt_asset);
    let price = price_of(env, &s.feed, &s.debt_asset, s.max_price_age)?;
    // debt value to repay = l_cut * l_factor, converted into asset units
    let value = l_cut * reserve.config.l_factor as i128 / SCALAR_7;
    let mut want = value * reserve.scalar / price;
    let owed_pool = owed_debt(env, s, owner);
    if want > owed_pool {
        want = owed_pool;
    }
    if want > cap_left {
        want = cap_left;
    }
    // first line: the owner's buffer (the fee comes out of it too)
    let max_by_buffer = st.buffer * BPS / (BPS + s.fee_bps as i128);
    let from_buffer = if want < max_by_buffer { want } else { max_by_buffer };
    // second line: the guardian's own funds, up to the quoted limit still unused
    let room = (p.advance_cap - st.owed).max(0);
    let rest = want - from_buffer;
    let advance = if rest < room { rest } else { room };
    let total = from_buffer + advance;
    if total <= 0 {
        return Err(Error::NothingToRepay);
    }
    let fee = from_buffer * s.fee_bps as i128 / BPS;
    Ok(RescuePlan { hf_before, total, from_buffer, advance, fee })
}

/// Most a guardian could repay right now: what is left of the cap, and what the buffer
/// (after the fee) plus the unused advance limit cover.
fn rescue_capacity(env: &Env, s: &Settings, owner: &Address, st: &State, p: &Policy) -> i128 {
    let now = env.ledger().timestamp();
    let spent = if st.window_start == 0 || now >= st.window_start + DAY {
        0
    } else {
        st.spent
    };
    let cap_left = s.daily_cap - spent;
    let by_funds = st.buffer * BPS / (BPS + s.fee_bps as i128) + (p.advance_cap - st.owed).max(0);
    // nothing to rescue beyond what this owner still owes the pool
    let most = cap_left.min(by_funds);
    most.min(owed_debt(env, s, owner))
}

/// Debt currently owed to the pool in the debt asset, in asset units.
fn owed_debt(env: &Env, s: &Settings, owner: &Address) -> i128 {
    let pool = PoolClient::new(env, &s.pool);
    let positions = load_pos(env, owner);
    let list = pool.get_reserve_list();
    let reserve = pool.get_reserve(&s.debt_asset);
    let mut owed = 0i128;
    for (idx, d_tokens) in positions.liabilities.iter() {
        if list.get(idx) == Some(s.debt_asset.clone()) {
            // round up so a repayment never leaves a stroop of debt behind
            owed = (d_tokens * reserve.data.d_rate + SCALAR_12 - 1) / SCALAR_12;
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

fn health_of(env: &Env, s: &Settings, owner: &Address) -> Result<i128, Error> {
    let (c, l) = effective_values(env, s, owner)?;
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
    let s = load_settings(env, owner).ok_or(Error::NotOpen)?;
    // Blend may have liquidated the shared position since the last call. Make the ledger match first.
    sync(env, &s);
    Ok(s)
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
        buffer: 0,
        window_start: 0,
        spent: 0,
        flagged_at: 0,
        owed: 0,
        owed_to: None,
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

fn locked_of(env: &Env, guardian: &Address) -> i128 {
    let key = Key::Locked(guardian.clone());
    let v: Option<i128> = env.storage().persistent().get(&key);
    if v.is_some() {
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
    }
    v.unwrap_or(0)
}

fn set_locked(env: &Env, guardian: &Address, amount: i128) {
    let key = Key::Locked(guardian.clone());
    env.storage().persistent().set(&key, &amount);
    env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
}

fn load_policy(env: &Env, owner: &Address) -> Option<Policy> {
    let key = Key::Policy(owner.clone());
    let v = env.storage().persistent().get(&key);
    if v.is_some() {
        env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
    }
    v
}

fn save_policy(env: &Env, owner: &Address, p: &Policy) {
    let key = Key::Policy(owner.clone());
    env.storage().persistent().set(&key, p);
    env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
}

/// End a policy: unlock the bond and forget it.
fn close_policy(env: &Env, owner: &Address, p: &Policy) {
    let left = (locked_of(env, &p.guardian) - p.bond).max(0);
    set_locked(env, &p.guardian, left);
    env.storage().persistent().remove(&Key::Policy(owner.clone()));
    PolicyEnded {
        owner: owner.clone(),
        guardian: p.guardian.clone(),
    }
    .publish(env);
}

/// Bytes a guardian signs: a fixed tag, the contract, owner and guardian as XDR addresses, the
/// settings hash, then every number big-endian. Off-chain signers build the same bytes.
fn quote_message(env: &Env, owner: &Address, q: &Quote, settings_hash: &BytesN<32>) -> Bytes {
    // The network id (hash of the network passphrase) stops a quote signed for testnet being
    // replayed on a same-address deployment on another network.
    let mut m = Bytes::from_slice(env, b"SNTL-QUOTE-2");
    m.append(&Bytes::from_array(env, &env.ledger().network_id().to_array()));
    m.append(&env.current_contract_address().to_xdr(env));
    m.append(&owner.clone().to_xdr(env));
    m.append(&q.guardian.clone().to_xdr(env));
    m.append(&Bytes::from_array(env, &settings_hash.to_array()));
    m.append(&Bytes::from_array(env, &q.premium.to_be_bytes()));
    m.append(&Bytes::from_array(env, &q.bond.to_be_bytes()));
    m.append(&Bytes::from_array(env, &q.advance_cap.to_be_bytes()));
    m.append(&Bytes::from_array(env, &q.deadline_secs.to_be_bytes()));
    m.append(&Bytes::from_array(env, &q.term_secs.to_be_bytes()));
    m.append(&Bytes::from_array(env, &q.expiry.to_be_bytes()));
    m.append(&Bytes::from_array(env, &q.nonce.to_be_bytes()));
    m
}

fn set_stake(env: &Env, guardian: &Address, amount: i128) {
    let key = Key::Stake(guardian.clone());
    env.storage().persistent().set(&key, &amount);
    env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
}

fn load_pos(env: &Env, owner: &Address) -> OwnerPos {
    let key = Key::Pos(owner.clone());
    match env.storage().persistent().get(&key) {
        Some(p) => {
            env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
            p
        }
        None => OwnerPos {
            collateral: Map::new(env),
            liabilities: Map::new(env),
        },
    }
}

fn save_pos(env: &Env, owner: &Address, p: &OwnerPos) {
    let key = Key::Pos(owner.clone());
    env.storage().persistent().set(&key, p);
    env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_BUMP);
}

fn bump(env: &Env, own: &mut Map<u32, i128>, idx: u32, delta: i128) {
    if delta == 0 {
        return;
    }
    let v = own.get(idx).unwrap_or(0) + delta;
    if v < 0 {
        // someone tried to take collateral or repay debt that belongs to another owner
        soroban_sdk::panic_with_error!(env, Error::NotYours);
    }
    if v == 0 {
        own.remove(idx);
    } else {
        own.set(idx, v);
    }
}

/// Add to `own` whatever changed between two snapshots of the shared position.
fn apply_delta(env: &Env, own: &mut Map<u32, i128>, before: &Map<u32, i128>, after: &Map<u32, i128>) {
    for (idx, a) in after.iter() {
        bump(env, own, idx, a - before.get(idx).unwrap_or(0));
    }
    for (idx, b) in before.iter() {
        if !after.contains_key(idx) {
            bump(env, own, idx, -b);
        }
    }
}

/// Send requests to Blend on behalf of the shared position and credit the change to `owner` only.
/// The pool reports the whole position, so the owner's share is the difference it makes.
fn submit_tracked(
    env: &Env,
    s: &Settings,
    owner: &Address,
    to: &Address,
    pull: Option<(Address, i128)>,
    requests: Vec<Request>,
) {
    let me = env.current_contract_address();
    let pool = PoolClient::new(env, &s.pool);
    let before = pool.get_positions(&me);
    if let Some((asset, amount)) = pull {
        // Pre-authorise the pool's transfer of `asset` out of this contract (right before the call).
        authorize_transfer(env, &asset, &s.pool, amount);
    }
    let after = pool.submit(&me, &me, to, &requests);
    let mut own = load_pos(env, owner);
    apply_delta(env, &mut own.collateral, &before.collateral, &after.collateral);
    apply_delta(env, &mut own.liabilities, &before.liabilities, &after.liabilities);
    save_pos(env, owner, &own);
    let mut tot = load_total(env);
    apply_delta(env, &mut tot.collateral, &before.collateral, &after.collateral);
    apply_delta(env, &mut tot.liabilities, &before.liabilities, &after.liabilities);
    save_total(env, &tot);
}

// ------------------------------------------------------- keeping the ledger true to the pool

fn load_owners(env: &Env) -> Vec<Address> {
    env.storage().persistent().get(&Key::Owners).unwrap_or(Vec::new(env))
}

fn save_owners(env: &Env, owners: &Vec<Address>) {
    env.storage().persistent().set(&Key::Owners, owners);
    env.storage().persistent().extend_ttl(&Key::Owners, TTL_THRESHOLD, TTL_BUMP);
}

fn load_total(env: &Env) -> OwnerPos {
    let empty = OwnerPos {
        collateral: Map::new(env),
        liabilities: Map::new(env),
    };
    let t = env.storage().persistent().get(&Key::Total).unwrap_or(empty);
    if env.storage().persistent().has(&Key::Total) {
        env.storage().persistent().extend_ttl(&Key::Total, TTL_THRESHOLD, TTL_BUMP);
    }
    t
}

fn save_total(env: &Env, t: &OwnerPos) {
    env.storage().persistent().set(&Key::Total, t);
    env.storage().persistent().extend_ttl(&Key::Total, TTL_THRESHOLD, TTL_BUMP);
}

/// Value (in the feed's scale, no risk factors) of `amount` pool tokens of the reserve at `idx`.
/// If a price is missing the raw amount stands in, so ordering and shares still work.
fn raw_value(env: &Env, s: &Settings, list: &Vec<Address>, idx: u32, amount: i128, is_debt: bool) -> i128 {
    let Some(asset) = list.get(idx) else { return amount };
    let pool = PoolClient::new(env, &s.pool);
    let r = pool.get_reserve(&asset);
    let Ok(price) = price_of(env, &s.feed, &asset, s.max_price_age) else { return amount };
    let rate = if is_debt { r.data.d_rate } else { r.data.b_rate };
    amount * rate / SCALAR_12 * price / r.scalar
}

/// Owners ordered by health, weakest first (an owner whose health cannot be priced goes last).
fn weakest_first(env: &Env, s: &Settings, owners: &Vec<Address>) -> Vec<Address> {
    let mut order: Vec<Address> = Vec::new(env);
    let mut healths: Vec<i128> = Vec::new(env);
    for o in owners.iter() {
        let h = health_of(env, s, &o).unwrap_or(i128::MAX);
        let mut at = healths.len();
        for j in 0..healths.len() {
            if healths.get(j).unwrap() > h {
                at = j;
                break;
            }
        }
        healths.insert(at, h);
        order.insert(at, o);
    }
    order
}

/// If Blend changed the position this contract holds (a liquidation takes collateral and clears
/// debt), bring every owner's tally back in line so the ledger always adds up to the pool.
///
/// Who pays: collateral taken from a reserve comes from the weakest owners holding that reserve
/// first, so an owner who is healthy is touched only once the weaker ones have nothing left of it.
/// Debt cleared is credited in proportion to the collateral value each owner lost, because that
/// collateral is what paid it off. Nothing here moves tokens; it only corrects the books.
fn sync(env: &Env, s: &Settings) {
    let me = env.current_contract_address();
    let live = PoolClient::new(env, &s.pool).get_positions(&me);
    let mut tot = load_total(env);
    if live.collateral == tot.collateral && live.liabilities == tot.liabilities {
        return;
    }
    let owners = load_owners(env);
    let order = weakest_first(env, s, &owners);
    let list = PoolClient::new(env, &s.pool).get_reserve_list();

    // collateral taken, weakest owner first, remembering the value each owner lost
    let mut lost: Map<Address, i128> = Map::new(env);
    let mut c_reserves = 0u32;
    for (idx, was) in tot.collateral.iter() {
        let now = live.collateral.get(idx).unwrap_or(0);
        if now >= was {
            continue;
        }
        c_reserves += 1;
        let mut rem = was - now;
        for o in order.iter() {
            if rem == 0 {
                break;
            }
            let mut pos = load_pos(env, &o);
            let have = pos.collateral.get(idx).unwrap_or(0);
            let take = if have < rem { have } else { rem };
            if take > 0 {
                bump(env, &mut pos.collateral, idx, -take);
                save_pos(env, &o, &pos);
                rem -= take;
                let v = raw_value(env, s, &list, idx, take, false);
                lost.set(o.clone(), lost.get(o.clone()).unwrap_or(0) + v);
            }
        }
    }

    // debt cleared: shared out by the collateral value each owner lost; if none was lost, by debt held
    let mut d_reserves = 0u32;
    for (idx, was) in tot.liabilities.iter() {
        let now = live.liabilities.get(idx).unwrap_or(0);
        if now >= was {
            continue;
        }
        d_reserves += 1;
        let rem = was - now;
        let mut weight_total = 0i128;
        let mut weights: Vec<i128> = Vec::new(env);
        for o in order.iter() {
            let debt = load_pos(env, &o).liabilities.get(idx).unwrap_or(0);
            let w = if debt == 0 { 0 } else { lost.get(o.clone()).unwrap_or(0) };
            weights.push_back(w);
            weight_total += w;
        }
        if weight_total == 0 {
            weights = Vec::new(env);
            for o in order.iter() {
                let debt = load_pos(env, &o).liabilities.get(idx).unwrap_or(0);
                weights.push_back(debt);
                weight_total += debt;
            }
        }
        let mut left = rem;
        if weight_total > 0 {
            for (i, o) in order.iter().enumerate() {
                let mut pos = load_pos(env, &o);
                let have = pos.liabilities.get(idx).unwrap_or(0);
                let share = rem * weights.get(i as u32).unwrap() / weight_total;
                let take = if share < have { share } else { have };
                if take > 0 {
                    bump(env, &mut pos.liabilities, idx, -take);
                    save_pos(env, &o, &pos);
                    left -= take;
                }
            }
        }
        // whatever rounding or caps left over goes to the weakest owners that still owe
        for o in order.iter() {
            if left == 0 {
                break;
            }
            let mut pos = load_pos(env, &o);
            let have = pos.liabilities.get(idx).unwrap_or(0);
            let take = if have < left { have } else { left };
            if take > 0 {
                bump(env, &mut pos.liabilities, idx, -take);
                save_pos(env, &o, &pos);
                left -= take;
            }
        }
    }

    tot.collateral = live.collateral.clone();
    tot.liabilities = live.liabilities.clone();
    save_total(env, &tot);
    Reconciled {
        collateral_reserves: c_reserves,
        debt_reserves: d_reserves,
    }
    .publish(env);
}
