#![no_std]
// The constructor takes each deployment setting as its own argument so `stellar contract deploy -- --flag`
// stays flat and readable; the generated client mirrors it.
#![allow(clippy::too_many_arguments)]
//! Sentinel: a borrower-protection layer on top of a Blend lending pool.
//!
//! Each owner's Blend position is held by their own vault contract (see `contracts/vault`),
//! which Sentinel deploys, so Blend only ever sees the vault as the borrower. The owner sets the rules (trigger health, target
//! health, a cap per 24 hours, a fee). Guardians compete in a market: each registers a
//! quote key and signs quotes (premium, bond, advance limit, rescue deadline, term). The
//! owner buys protection from one, paying the premium; the guardian's bond is locked for
//! the term. Below the trigger the guardian repays debt, first from the owner's buffer and
//! then, up to its quoted limit, from its own funds (an advance the owner repays). A
//! guardian that misses its rescue deadline can be slashed by anyone.

mod blend;
mod health;
mod storage;
mod types;
mod vault_link;
#[cfg(test)]
mod test;

pub use types::*;
use health::*;
use storage::*;
use vault_link::*;

use blend::{
    FeedAsset, FeedClient, PoolClient, Positions, Request, VaultClient, REQUEST_BORROW, REQUEST_REPAY,
    REQUEST_SUPPLY_COLLATERAL, REQUEST_WITHDRAW_COLLATERAL,
};
use soroban_sdk::{
    contract, contractimpl,
    token::TokenClient,
    vec,
    xdr::ToXdr,
    Address, Bytes, BytesN, Env, String, Vec,
};

const SCALAR_7: i128 = 10_000_000;
const SCALAR_12: i128 = 1_000_000_000_000;
const BPS: i128 = 10_000;
const DAY: u64 = 86_400;
const TTL_THRESHOLD: u32 = 100_000;
const TTL_BUMP: u32 = 500_000;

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
        vault_wasm: BytesN<32>,
    ) {
        assert!(slash_bps as i128 <= BPS, "slash_bps is out of range");
        set_config(
            &env,
            &Config {
                stake_token,
                min_stake,
                slash_bps,
                min_deadline_secs,
                pool,
                feed,
                vault_wasm,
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
        if !PoolClient::new(&env, &cfg.pool).get_reserve_list().contains(&settings.debt_asset) {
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
        // this owner's own Blend position: a vault that only this contract can drive
        let vault = deploy_vault(&env, &cfg, &owner);
        set_vault(&env, &owner, &vault);
        save_settings(&env, &owner, &settings);
        save_state(
            &env,
            &owner,
            &State {
                buffer: 0,
                window_start: 0,
                spent: 0,
                flagged_at: 0,
                seen_at: 0,
                owed: 0,
                owed_to: None,
            },
        );
        Ok(())
    }

    /// Move `amount` of `asset` from the owner into the pool as collateral. The position
    /// is held by the owner's vault.
    pub fn deposit_collateral(
        env: Env,
        owner: Address,
        asset: Address,
        amount: i128,
    ) -> Result<(), Error> {
        owner.require_auth();
        require_settings(&env, &owner)?;
        if amount <= 0 {
            return Err(Error::BadAmount);
        }
        let vault = vault_of(&env, &owner);
        TokenClient::new(&env, &asset).transfer(&owner, &vault, &amount);
        via_vault(&env, &owner, &vault, Some((asset.clone(), amount)), vec![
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
        via_vault(&env, &owner, &owner, None, vec![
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
            env.current_contract_address(),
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
        if nonce_used(&env, &quote.guardian, quote.nonce) {
            return Err(Error::QuoteReplayed);
        }
        let pubkey = pubkey_of(&env, &quote.guardian).ok_or(Error::NoPubkey)?;
        let free = stake_of(&env, &quote.guardian) - locked_of(&env, &quote.guardian);
        if free < quote.bond {
            return Err(Error::GuardianNotStaked);
        }
        if health_of(&env, &s, &owner)? < s.trigger_hf {
            return Err(Error::PositionUnhealthy);
        }
        let msg = quote_message(&env, &owner, &quote, &hash_settings(&env, &s));
        env.crypto().ed25519_verify(&pubkey, &msg, &signature);

        mark_nonce_used(&env, &quote.guardian, quote.nonce);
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
        if st.flagged_at != 0 {
            // the guardian is counting on this buffer for the rescue it is being timed on
            return Err(Error::Flagged);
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
        let vault = vault_of(&env, &owner);
        let token = TokenClient::new(&env, &s.debt_asset);
        // Pull exactly what the owner asked for (their signature covers this amount), repay no more
        // than the debt, which grows every ledger, and hand any excess straight back.
        token.transfer(&owner, &vault, &amount);
        let pay = amount.min(owed_debt(&env, &s, &owner));
        if pay <= 0 {
            return Err(Error::NothingToRepay);
        }
        if amount > pay {
            VaultClient::new(&env, &vault).send(&s.debt_asset, &owner, &(amount - pay));
        }
        let amount = pay;
        via_vault(&env, &owner, &owner, Some((s.debt_asset.clone(), amount)), vec![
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
        via_vault(&env, &owner, &owner, None, vec![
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
            env.current_contract_address(),
            &amount,
        );
        set_stake(&env, &guardian, stake_of(&env, &guardian) + amount);
        Ok(())
    }

    /// Register the ed25519 key this guardian signs quotes with. Only the guardian can do it.
    pub fn register(env: Env, guardian: Address, pubkey: BytesN<32>) {
        guardian.require_auth();
        set_pubkey(&env, &guardian, &pubkey);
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
        // the repayment is paid out of this contract's funds (buffer plus advance) into the owner's vault
        let vault = vault_of(&env, &owner);
        token.transfer(&me, &vault, &total);
        via_vault(&env, &owner, &vault, Some((s.debt_asset.clone(), total)), vec![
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
            st.seen_at = 0;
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
        let now = env.ledger().timestamp();
        if hf >= s.trigger_hf || rescue_capacity(&env, &s, &owner, &st, &p) <= 0 {
            // healthy, or the guardian cannot act right now (its cap or funds are used up): no clock runs
            st.flagged_at = 0;
            st.seen_at = 0;
        } else {
            // A flag only counts while the position keeps being seen below the trigger. If it was
            // not seen for more than a quarter of the rescue deadline, it may have recovered in the
            // meantime, so this is a new incident and the guardian gets its full deadline again.
            if st.flagged_at == 0 || now > st.seen_at + observation_gap(&p) {
                st.flagged_at = now;
                Flagged {
                    owner: owner.clone(),
                    guardian: p.guardian.clone(),
                    hf,
                    slashable_at: now + p.deadline_secs,
                }
                .publish(&env);
            }
            st.seen_at = now;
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
        let now = env.ledger().timestamp();
        if now < st.flagged_at + p.deadline_secs {
            return Err(Error::GraceNotOver);
        }
        if now > st.seen_at + observation_gap(&p) {
            // nobody has seen it unhealthy recently enough: it may have recovered, so flag it again first
            return Err(Error::NotFlagged);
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
        st.seen_at = 0;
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

    #[cfg(test)]
    pub fn test_vault(env: Env, owner: Address, vault: Address) {
        set_vault(&env, &owner, &vault);
    }

    /// The vault that holds this owner's Blend position (the borrower Blend sees).
    pub fn vault(env: Env, owner: Address) -> Option<Address> {
        find_vault(&env, &owner)
    }

    /// This owner's position in Blend.
    pub fn position_of(env: Env, owner: Address) -> Result<Positions, Error> {
        let s = require_settings(&env, &owner)?;
        Ok(load_pos(&env, &s, &owner))
    }

    /// Health factor scaled by 1e7 (1.5 = 15_000_000), using the feed fixed at deployment.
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
        pubkey_of(&env, &guardian)
    }

    /// The exact bytes a guardian signs for this quote (so off-chain signers can check themselves).
    pub fn quote_message(env: Env, owner: Address, quote: Quote) -> Result<Bytes, Error> {
        let s = require_settings(&env, &owner)?;
        Ok(quote_message(&env, &owner, &quote, &hash_settings(&env, &s)))
    }
}

// ------------------------------------------------------------------ helpers

/// Longest time the position may go unobserved while a flag is running: three quarters of the deadline.
fn observation_gap(p: &Policy) -> u64 {
    p.deadline_secs * 3 / 4
}

fn hash_settings(env: &Env, s: &Settings) -> BytesN<32> {
    env.crypto().sha256(&s.clone().to_xdr(env)).to_bytes()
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
