#![cfg(test)]

use crate::blend::{
    FeedAsset, Positions, PriceData, Request, Reserve, ReserveConfig, ReserveData,
};
use crate::{Error, Quote, Sentinel, SentinelClient, Settings};
use ed25519_dalek::{Signer, SigningKey};
use soroban_sdk::{
    contract, contractimpl, contracttype,
    testutils::{Address as _, Ledger},
    token::{StellarAssetClient, TokenClient},
    vec, Address, Bytes, BytesN, Env, Map, String, Vec,
};
extern crate std;

const S7: i128 = 10_000_000;
const R12: i128 = 1_000_000_000_000;

// ------------------------------------------------------------------ mocks

#[contracttype]
enum PoolKey {
    Coll,
    Debt,
    /// (b_rate, d_rate), 1e12 scaled. Both start at 1.0 and tests can move them to simulate interest.
    Rates,
    CollBalance(Address),
    DebtBalance(Address),
}

/// Stand-in for the Blend pool with the same read and submit surface. It keeps one position per
/// borrower address, like Blend does, in pool tokens (bTokens, dTokens) that convert to underlying
/// at the pool's rates, so interest can be simulated with `set_rates`. A repay takes only what is
/// owed and refunds the rest to `to`, as Blend does.
#[contract]
pub struct MockPool;

fn bal(env: &Env, k: &PoolKey) -> i128 {
    env.storage().instance().get(k).unwrap_or(0)
}

fn rates(env: &Env) -> (i128, i128) {
    env.storage().instance().get(&PoolKey::Rates).unwrap_or((R12, R12))
}

#[contractimpl]
impl MockPool {
    pub fn init(env: Env, coll: Address, debt: Address) {
        env.storage().instance().set(&PoolKey::Coll, &coll);
        env.storage().instance().set(&PoolKey::Debt, &debt);
    }

    /// Move the exchange rates (1e12 scaled), as interest accrual would.
    pub fn set_rates(env: Env, b_rate: i128, d_rate: i128) {
        env.storage().instance().set(&PoolKey::Rates, &(b_rate, d_rate));
    }

    /// A liquidation fill: the pool takes collateral and clears debt without the borrower acting.
    pub fn liquidate(env: Env, user: Address, coll_taken: i128, debt_cleared: i128) {
        let c = bal(&env, &PoolKey::CollBalance(user.clone()));
        let d = bal(&env, &PoolKey::DebtBalance(user.clone()));
        env.storage().instance().set(&PoolKey::CollBalance(user.clone()), &(c - coll_taken));
        env.storage().instance().set(&PoolKey::DebtBalance(user), &(d - debt_cleared));
    }

    pub fn get_reserve_list(env: Env) -> Vec<Address> {
        let coll: Address = env.storage().instance().get(&PoolKey::Coll).unwrap();
        let debt: Address = env.storage().instance().get(&PoolKey::Debt).unwrap();
        vec![&env, coll, debt]
    }

    pub fn get_reserve(env: Env, asset: Address) -> Reserve {
        let coll: Address = env.storage().instance().get(&PoolKey::Coll).unwrap();
        let is_coll = asset == coll;
        Reserve {
            asset,
            config: ReserveConfig {
                c_factor: if is_coll { 8_500_000 } else { 0 },
                decimals: 7,
                enabled: true,
                index: if is_coll { 0 } else { 1 },
                l_factor: 9_500_000,
                max_util: 9_500_000,
                r_base: 0,
                r_one: 0,
                r_three: 0,
                r_two: 0,
                reactivity: 0,
                supply_cap: i128::MAX,
                util: 0,
            },
            data: ReserveData {
                b_rate: rates(&env).0,
                b_supply: 0,
                backstop_credit: 0,
                d_rate: rates(&env).1,
                d_supply: 0,
                ir_mod: 0,
                last_time: 0,
            },
            scalar: S7,
        }
    }

    pub fn get_positions(env: Env, address: Address) -> Positions {
        let c = bal(&env, &PoolKey::CollBalance(address.clone()));
        let d = bal(&env, &PoolKey::DebtBalance(address));
        let mut collateral = Map::new(&env);
        let mut liabilities = Map::new(&env);
        if c > 0 {
            collateral.set(0u32, c);
        }
        if d > 0 {
            liabilities.set(1u32, d);
        }
        Positions {
            collateral,
            liabilities,
            supply: Map::new(&env),
        }
    }

    pub fn submit(
        env: Env,
        from: Address,
        spender: Address,
        to: Address,
        requests: Vec<Request>,
    ) -> Positions {
        from.require_auth();
        let me = env.current_contract_address();
        let ck = PoolKey::CollBalance(from.clone());
        let dk = PoolKey::DebtBalance(from.clone());
        let (b_rate, d_rate) = rates(&env);
        for r in requests.iter() {
            let token = TokenClient::new(&env, &r.address);
            match r.request_type {
                2 => {
                    token.transfer(&spender, &me, &r.amount);
                    let b_tokens = r.amount * R12 / b_rate;
                    env.storage().instance().set(&ck, &(bal(&env, &ck) + b_tokens));
                }
                3 => {
                    let b_tokens = (r.amount * R12 + b_rate - 1) / b_rate;
                    if bal(&env, &ck) < b_tokens {
                        panic!("not enough collateral");
                    }
                    token.transfer(&me, &to, &r.amount);
                    env.storage().instance().set(&ck, &(bal(&env, &ck) - b_tokens));
                }
                4 => {
                    token.transfer(&me, &to, &r.amount);
                    let d_tokens = (r.amount * R12 + d_rate - 1) / d_rate;
                    env.storage().instance().set(&dk, &(bal(&env, &dk) + d_tokens));
                }
                5 => {
                    // take the whole amount from the spender, burn only what is owed, refund the rest to `to`
                    token.transfer(&spender, &me, &r.amount);
                    let owed_tokens = bal(&env, &dk);
                    let owed_underlying = (owed_tokens * d_rate + R12 - 1) / R12;
                    let burn_underlying = r.amount.min(owed_underlying);
                    let burn_tokens = if burn_underlying == owed_underlying {
                        owed_tokens
                    } else {
                        burn_underlying * R12 / d_rate
                    };
                    env.storage().instance().set(&dk, &(owed_tokens - burn_tokens));
                    if r.amount > burn_underlying {
                        token.transfer(&me, &to, &(r.amount - burn_underlying));
                    }
                }
                _ => panic!("unsupported request"),
            }
        }
        Self::get_positions(env, from)
    }
}

#[contracttype]
enum FeedKey {
    Price(Address),
}

#[contract]
pub struct MockFeed;

#[contractimpl]
impl MockFeed {
    pub fn set(env: Env, asset: Address, price: i128) {
        env.storage().instance().set(&FeedKey::Price(asset), &price);
    }

    pub fn lastprice(env: Env, asset: FeedAsset) -> Option<PriceData> {
        let FeedAsset::Stellar(a) = asset else {
            return None;
        };
        let price: Option<i128> = env.storage().instance().get(&FeedKey::Price(a));
        price.map(|price| PriceData {
            price,
            timestamp: env.ledger().timestamp(),
        })
    }
}

// ---------------------------------------------------------------- fixture

const T0: u64 = 1_000_000;

struct Fx<'a> {
    env: Env,
    sentinel: SentinelClient<'a>,
    feed: Address,
    pool: Address,
    coll: Address,
    debt: Address,
    owner: Address,
    guardian: Address,
    signer: SigningKey,
    nonce: core::cell::Cell<u64>,
}

impl<'a> Fx<'a> {
    fn new() -> Fx<'a> {
        Self::build(true)
    }

    fn build(open: bool) -> Fx<'a> {
        let env = Env::default();
        env.mock_all_auths();
        env.ledger().set_timestamp(T0);

        let admin = Address::generate(&env);
        let coll = env.register_stellar_asset_contract_v2(admin.clone()).address();
        let debt = env.register_stellar_asset_contract_v2(admin.clone()).address();

        let pool = env.register(MockPool, ());
        crate::test::MockPoolClient::new(&env, &pool).init(&coll, &debt);
        let feed = env.register(MockFeed, ());
        let f = MockFeedClient::new(&env, &feed);
        f.set(&coll, &(4_000 * S7)); // collateral at 4000
        f.set(&debt, &S7); // debt at 1

        let owner = Address::generate(&env);
        // min bond 10, slash half the bond, quotes need a deadline of at least 60 s
        let sentinel_id = env.register(
            Sentinel,
            (debt.clone(), 10 * S7, 5_000u32, 60u64, pool.clone(), feed.clone(), BytesN::from_array(&env, &[0u8; 32])),
        );
        let sentinel = SentinelClient::new(&env, &sentinel_id);

        let guardian = Address::generate(&env);
        StellarAssetClient::new(&env, &coll).mint(&owner, &(10 * S7));
        StellarAssetClient::new(&env, &debt).mint(&owner, &(5_000 * S7));
        StellarAssetClient::new(&env, &debt).mint(&guardian, &(300 * S7));
        StellarAssetClient::new(&env, &debt).mint(&pool, &(1_000_000 * S7));

        let v = env.register(vault::Vault, (sentinel.address.clone(), pool.clone()));
        sentinel.test_vault(&owner, &v);
        if open {
            sentinel.open(
                &owner,
                &Settings {
                    pool: pool.clone(),
                    feed: feed.clone(),
                    debt_asset: debt.clone(),
                    trigger_hf: 13_000_000,
                    target_hf: 15_000_000,
                    daily_cap: 500 * S7,
                    fee_bps: 100,
                    max_price_age: 3_600,
                },
            );
        }
        Fx {
            env,
            sentinel,
            feed,
            pool,
            coll,
            debt,
            owner,
            guardian,
            signer: SigningKey::from_bytes(&[7u8; 32]),
            nonce: core::cell::Cell::new(1),
        }
    }

    /// 0.5 collateral at 4000 with 1000 borrowed: health about 1.615.
    fn open_position(&self) {
        self.sentinel.deposit_collateral(&self.owner, &self.coll, &(S7 / 2));
        self.sentinel.borrow(&self.owner, &(1_000 * S7));
    }

    fn default_settings(&self) -> Settings {
        Settings {
            pool: self.pool.clone(),
            feed: self.feed.clone(),
            debt_asset: self.debt.clone(),
            trigger_hf: 13_000_000,
            target_hf: 15_000_000,
            daily_cap: 500 * S7,
            fee_bps: 100,
            max_price_age: 3_600,
        }
    }

    /// A funded second owner with the same rules, already open.
    fn second_owner(&self) -> Address {
        let o = Address::generate(&self.env);
        StellarAssetClient::new(&self.env, &self.coll).mint(&o, &(10 * S7));
        StellarAssetClient::new(&self.env, &self.debt).mint(&o, &(5_000 * S7));
        let v = self.env.register(vault::Vault, (self.sentinel.address.clone(), self.pool.clone()));
        self.sentinel.test_vault(&o, &v);
        self.sentinel.open(&o, &self.default_settings());
        o
    }

    fn sign_for(&self, owner: &Address, q: &Quote) -> BytesN<64> {
        let msg = self.sentinel.quote_message(owner, q);
        let mut buf = std::vec![0u8; msg.len() as usize];
        msg.copy_into_slice(&mut buf);
        BytesN::from_array(&self.env, &self.signer.sign(&buf).to_bytes())
    }

    fn pubkey(&self) -> BytesN<32> {
        BytesN::from_array(&self.env, &self.signer.verifying_key().to_bytes())
    }

    /// Stake 50, register the quote key.
    fn enlist(&self) {
        self.sentinel.stake(&self.guardian, &(50 * S7));
        self.sentinel.register(&self.guardian, &self.pubkey());
    }

    fn quote(&self, premium: i128, bond: i128, advance_cap: i128, deadline: u64, term: u64) -> Quote {
        let n = self.nonce.get();
        self.nonce.set(n + 1);
        Quote {
            guardian: self.guardian.clone(),
            premium,
            bond,
            advance_cap,
            deadline_secs: deadline,
            term_secs: term,
            expiry: self.env.ledger().timestamp() + 600,
            nonce: n,
        }
    }

    fn sign_with(&self, key: &SigningKey, q: &Quote) -> BytesN<64> {
        let msg = self.sentinel.quote_message(&self.owner, q);
        let mut buf = std::vec![0u8; msg.len() as usize];
        msg.copy_into_slice(&mut buf);
        BytesN::from_array(&self.env, &key.sign(&buf).to_bytes())
    }

    fn sign(&self, q: &Quote) -> BytesN<64> {
        self.sign_with(&self.signer, q)
    }

    fn buy(&self, q: &Quote) {
        self.sentinel.buy_protection(&self.owner, q, &self.sign(q));
    }

    /// Enlist, fund the buffer and buy a default policy (premium 2, bond 20, deadline 60 s,
    /// term 1 h) with the given advance limit.
    fn arm_with(&self, buffer: i128, advance_cap: i128) {
        self.enlist();
        TokenClient::new(&self.env, &self.debt).approve(
            &self.guardian,
            &self.sentinel.address,
            &(300 * S7),
            &(self.env.ledger().sequence() + 100_000),
        );
        if buffer > 0 {
            self.sentinel.fund_buffer(&self.owner, &buffer);
        }
        let q = self.quote(2 * S7, 20 * S7, advance_cap, 60, 3_600);
        self.buy(&q);
    }

    fn arm_guardian(&self, buffer: i128) {
        self.arm_with(buffer, 0);
    }

    fn set_collateral_price(&self, usd: i128) {
        MockFeedClient::new(&self.env, &self.feed).set(&self.coll, &(usd * S7));
    }

    fn bal(&self, who: &Address) -> i128 {
        TokenClient::new(&self.env, &self.debt).balance(who)
    }

    fn at(&self, secs_after_start: u64) {
        self.env.ledger().set_timestamp(T0 + secs_after_start);
    }
}

// ------------------------------------------------------------------ tests

#[test]
fn health_matches_hand_calculation() {
    let fx = Fx::new();
    fx.open_position();
    // collateral 0.5 * 4000 * 0.85 = 1700, liability 1000 / 0.95 = 1052.63..
    let hf = fx.sentinel.health(&fx.owner);
    assert_eq!(hf, 1700 * S7 * S7 / (10_000_000_000i128 * S7 / 9_500_000));
    assert!(hf > 16_000_000 && hf < 16_200_000);
}

#[test]
fn borrow_that_breaks_the_trigger_is_refused() {
    let fx = Fx::new();
    fx.sentinel.deposit_collateral(&fx.owner, &fx.coll, &(S7 / 2));
    // 1500 USDC against 1700 effective collateral leaves health about 1.07
    let r = fx.sentinel.try_borrow(&fx.owner, &(1_500 * S7));
    assert_eq!(r, Err(Ok(Error::PositionUnhealthy)));
}

#[test]
fn rescue_is_refused_while_healthy() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    assert_eq!(fx.sentinel.try_rescue(&fx.owner), Err(Ok(Error::PositionHealthy)));
}

#[test]
fn rescue_restores_target_health_and_pays_the_fee() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    assert!(fx.sentinel.health(&fx.owner) < 13_000_000);

    let before = fx.bal(&fx.guardian);
    let hf_after = fx.sentinel.rescue(&fx.owner);
    assert!((14_990_000..=15_010_000).contains(&hf_after), "hf {}", hf_after);

    let st = fx.sentinel.state(&fx.owner);
    let fee = fx.bal(&fx.guardian) - before;
    assert!(fee > 0);
    assert_eq!(st.buffer, 300 * S7 - st.spent - fee); // buffer lost the repayment plus the fee
    assert_eq!(fee, st.spent * 100 / 10_000);
    assert_eq!(st.owed, 0); // the buffer was enough: no advance
}

#[test]
fn rescue_never_exceeds_the_daily_cap() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(2_000); // a deep drop needs more than the 500 daily cap
    let hf = fx.sentinel.rescue(&fx.owner);
    assert!(fx.sentinel.state(&fx.owner).spent <= 500 * S7);
    assert!(hf > 0);
}

#[test]
fn rescue_is_limited_by_the_buffer_without_an_advance() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(50 * S7); // small buffer, no advance limit
    fx.set_collateral_price(3_000);
    fx.sentinel.rescue(&fx.owner);
    let st = fx.sentinel.state(&fx.owner);
    assert!(st.buffer >= 0);
    assert!(st.spent + st.spent / 100 <= 50 * S7);
}

#[test]
fn no_policy_means_no_rescue() {
    let fx = Fx::new();
    fx.open_position();
    fx.set_collateral_price(3_000);
    assert_eq!(fx.sentinel.try_rescue(&fx.owner), Err(Ok(Error::NoGuardian)));
}

#[test]
fn slash_needs_a_flag_and_the_deadline_and_ends_the_policy() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);

    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::NotFlagged)));
    fx.sentinel.flag(&fx.owner);
    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::GraceNotOver)));

    // someone keeps seeing it unhealthy during the deadline (a flag at least every 45 s)
    fx.at(40);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    fx.at(61);
    fx.set_collateral_price(3_000); // keep the price fresh for the health check
    let owner_before = fx.bal(&fx.owner);
    let cut = fx.sentinel.slash(&fx.owner);
    assert_eq!(cut, 10 * S7); // half of the 20 bond
    assert_eq!(fx.sentinel.stake_of(&fx.guardian), 40 * S7);
    assert_eq!(fx.bal(&fx.owner) - owner_before, cut);
    assert!(fx.sentinel.policy(&fx.owner).is_none());
    assert_eq!(fx.sentinel.locked_of(&fx.guardian), 0);
}

#[test]
fn flag_clears_when_the_position_recovers() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    assert!(fx.sentinel.state(&fx.owner).flagged_at != 0);
    fx.set_collateral_price(4_000);
    fx.sentinel.flag(&fx.owner);
    assert_eq!(fx.sentinel.state(&fx.owner).flagged_at, 0);
}

#[test]
fn a_rescue_clears_the_flag_so_slash_is_refused() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    fx.sentinel.rescue(&fx.owner);
    fx.at(61);
    fx.set_collateral_price(3_000);
    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::NotFlagged)));
}

#[test]
fn bad_settings_are_rejected() {
    let fx = Fx::build(false);
    let good = Settings {
        pool: fx.pool.clone(),
        feed: fx.feed.clone(),
        debt_asset: fx.debt.clone(),
        trigger_hf: 13_000_000,
        target_hf: 15_000_000,
        daily_cap: 500 * S7,
        fee_bps: 100,
        max_price_age: 3_600,
    };
    let mut s = good.clone();
    s.target_hf = s.trigger_hf; // target must sit above trigger
    assert_eq!(fx.sentinel.try_open(&fx.owner, &s), Err(Ok(Error::BadSettings)));
    let mut s = good.clone();
    s.max_price_age = 0;
    assert_eq!(fx.sentinel.try_open(&fx.owner, &s), Err(Ok(Error::BadSettings)));
    s.max_price_age = u64::MAX; // would overflow the staleness check
    assert_eq!(fx.sentinel.try_open(&fx.owner, &s), Err(Ok(Error::BadSettings)));
}

#[test]
fn each_owner_has_a_separate_position_in_their_own_vault() {
    let fx = Fx::new();
    fx.open_position(); // owner A: 0.5 collateral, 1000 borrowed
    let b = fx.second_owner();
    // B deposits 0.25 and borrows 500: half of A's position
    fx.sentinel.deposit_collateral(&b, &fx.coll, &(S7 / 4));
    fx.sentinel.borrow(&b, &(500 * S7));
    let ha = fx.sentinel.health(&fx.owner);
    let hb = fx.sentinel.health(&b);
    assert!(ha > 16_000_000 && ha < 16_200_000, "A {}", ha);
    assert!(hb > 16_000_000 && hb < 16_200_000, "B {}", hb);
}

#[test]
fn an_owner_cannot_borrow_against_someone_elses_collateral() {
    let fx = Fx::new();
    fx.open_position(); // A has collateral in the shared position
    let b = fx.second_owner();
    // B has deposited nothing, so any borrow leaves B unhealthy and is refused
    assert_eq!(fx.sentinel.try_borrow(&b, &(10 * S7)), Err(Ok(Error::PositionUnhealthy)));
    // and B cannot withdraw collateral that is A's
    assert!(fx.sentinel.try_withdraw_collateral(&b, &fx.coll, &(S7 / 100)).is_err());
}

#[test]
fn one_owners_rescue_does_not_touch_another() {
    let fx = Fx::new();
    fx.open_position();
    let b = fx.second_owner();
    fx.sentinel.deposit_collateral(&b, &fx.coll, &(S7 / 4));
    fx.sentinel.borrow(&b, &(500 * S7));
    fx.arm_with(300 * S7, 0);
    fx.set_collateral_price(3_000);
    let hb_before = fx.sentinel.health(&b);
    fx.sentinel.rescue(&fx.owner);
    // A is back at target; B's own debt and collateral are exactly as they were
    assert!(fx.sentinel.health(&fx.owner) >= 14_990_000);
    assert_eq!(fx.sentinel.health(&b), hb_before);
    assert!(fx.sentinel.state(&b).spent == 0);
}

#[test]
fn two_owners_can_buy_cover_from_one_guardian_and_bonds_add_up() {
    let fx = Fx::new();
    fx.open_position();
    let b = fx.second_owner();
    fx.sentinel.deposit_collateral(&b, &fx.coll, &(S7 / 4));
    fx.sentinel.borrow(&b, &(500 * S7));
    fx.enlist(); // stakes 50
    let q1 = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    fx.buy(&q1);
    let q2 = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    let sig = fx.sign_for(&b, &q2);
    fx.sentinel.buy_protection(&b, &q2, &sig);
    assert_eq!(fx.sentinel.locked_of(&fx.guardian), 40 * S7);
    // a third bond of 20 would exceed the 50 staked
    let q3 = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    let c = fx.second_owner();
    fx.sentinel.deposit_collateral(&c, &fx.coll, &(S7 / 4));
    assert_eq!(
        fx.sentinel.try_buy_protection(&c, &q3, &fx.sign_for(&c, &q3)),
        Err(Ok(Error::GuardianNotStaked))
    );
}

#[test]
fn only_the_pool_and_feed_fixed_at_deployment_are_accepted() {
    let fx = Fx::build(false);
    let mut s = fx.default_settings();
    s.feed = Address::generate(&fx.env); // an owner's own price feed
    assert_eq!(fx.sentinel.try_open(&fx.owner, &s), Err(Ok(Error::BadSettings)));
    let mut s = fx.default_settings();
    s.pool = Address::generate(&fx.env);
    assert_eq!(fx.sentinel.try_open(&fx.owner, &s), Err(Ok(Error::BadSettings)));
}

#[test]
fn opening_twice_is_rejected() {
    let fx = Fx::new();
    let s = fx.sentinel.settings(&fx.owner).unwrap();
    assert_eq!(fx.sentinel.try_open(&fx.owner, &s), Err(Ok(Error::AlreadyOpen)));
}

#[test]
fn owner_can_take_unused_buffer_back() {
    let fx = Fx::new();
    fx.sentinel.fund_buffer(&fx.owner, &(100 * S7));
    let before = fx.bal(&fx.owner);
    fx.sentinel.withdraw_buffer(&fx.owner, &(40 * S7));
    assert_eq!(fx.bal(&fx.owner) - before, 40 * S7);
    assert_eq!(fx.sentinel.state(&fx.owner).buffer, 60 * S7);
    assert_eq!(
        fx.sentinel.try_withdraw_buffer(&fx.owner, &(61 * S7)),
        Err(Ok(Error::BufferTooSmall))
    );
}

#[test]
fn owner_repays_debt_from_their_wallet() {
    let fx = Fx::new();
    fx.open_position();
    let before = fx.sentinel.health(&fx.owner);
    fx.sentinel.repay(&fx.owner, &(500 * S7));
    assert!(fx.sentinel.health(&fx.owner) > before);
}

#[test]
fn collateral_withdrawal_that_breaks_the_trigger_is_refused() {
    let fx = Fx::new();
    fx.open_position();
    // taking back 40% of the collateral drops health to about 0.97
    let r = fx.sentinel.try_withdraw_collateral(&fx.owner, &fx.coll, &(S7 * 2 / 10));
    assert_eq!(r, Err(Ok(Error::PositionUnhealthy)));
    // a tiny withdrawal keeps health above the trigger
    fx.sentinel.withdraw_collateral(&fx.owner, &fx.coll, &(S7 / 100));
}

#[test]
fn the_daily_cap_is_a_rolling_window() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.rescue(&fx.owner);
    let first = fx.sentinel.state(&fx.owner);
    assert!(first.spent > 0 && first.window_start == T0);
    fx.at(1_000); // not a new window yet
    assert_eq!(fx.sentinel.state(&fx.owner).window_start, T0);
}

// ---- the guardian market

#[test]
fn quote_message_matches_the_documented_layout() {
    use soroban_sdk::xdr::ToXdr;
    let fx = Fx::new();
    let q = fx.quote(2 * S7, 20 * S7, 100 * S7, 60, 3_600);
    let mut m = Bytes::from_slice(&fx.env, b"SNTL-QUOTE-2");
    m.append(&Bytes::from_array(&fx.env, &fx.env.ledger().network_id().to_array()));
    m.append(&fx.sentinel.address.clone().to_xdr(&fx.env));
    m.append(&fx.owner.clone().to_xdr(&fx.env));
    m.append(&fx.guardian.clone().to_xdr(&fx.env));
    m.append(&Bytes::from_array(&fx.env, &fx.sentinel.settings_hash(&fx.owner).to_array()));
    for v in [q.premium, q.bond, q.advance_cap] {
        m.append(&Bytes::from_array(&fx.env, &v.to_be_bytes()));
    }
    for v in [q.deadline_secs, q.term_secs, q.expiry, q.nonce] {
        m.append(&Bytes::from_array(&fx.env, &v.to_be_bytes()));
    }
    assert_eq!(fx.sentinel.quote_message(&fx.owner, &q), m);
}

#[test]
fn buying_pays_the_premium_and_locks_the_bond() {
    let fx = Fx::new();
    fx.open_position();
    fx.enlist();
    let g0 = fx.bal(&fx.guardian);
    let o0 = fx.bal(&fx.owner);
    let q = fx.quote(2 * S7, 20 * S7, 0, 60, 3_600);
    fx.buy(&q);
    assert_eq!(fx.bal(&fx.guardian) - g0, 2 * S7);
    assert_eq!(o0 - fx.bal(&fx.owner), 2 * S7);
    assert_eq!(fx.sentinel.locked_of(&fx.guardian), 20 * S7);
    let p = fx.sentinel.policy(&fx.owner).unwrap();
    assert_eq!((p.bond, p.premium, p.expires_at), (20 * S7, 2 * S7, T0 + 3_600));
    // only the unlocked 30 can leave
    assert_eq!(
        fx.sentinel.try_unstake(&fx.guardian, &(31 * S7)),
        Err(Ok(Error::StillLocked))
    );
    fx.sentinel.unstake(&fx.guardian, &(30 * S7));
}

#[test]
fn a_bad_or_tampered_signature_is_rejected() {
    let fx = Fx::new();
    fx.open_position();
    fx.enlist();
    let q = fx.quote(2 * S7, 20 * S7, 0, 60, 3_600);
    let other = SigningKey::from_bytes(&[9u8; 32]);
    let wrong_key = fx.sign_with(&other, &q);
    assert!(fx.sentinel.try_buy_protection(&fx.owner, &q, &wrong_key).is_err());
    // sign a cheap quote, then try to buy a different (cheaper) premium
    let sig = fx.sign(&q);
    let mut cheaper = q.clone();
    cheaper.premium = 0;
    assert!(fx.sentinel.try_buy_protection(&fx.owner, &cheaper, &sig).is_err());
    assert!(fx.sentinel.policy(&fx.owner).is_none());
}

#[test]
fn an_unregistered_guardian_cannot_sell() {
    let fx = Fx::new();
    fx.open_position();
    fx.sentinel.stake(&fx.guardian, &(50 * S7)); // staked but no quote key
    let q = fx.quote(2 * S7, 20 * S7, 0, 60, 3_600);
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &q, &fx.sign(&q)),
        Err(Ok(Error::NoPubkey))
    );
}

#[test]
fn quote_terms_are_checked() {
    let fx = Fx::new();
    fx.open_position();
    fx.enlist();
    let low_bond = fx.quote(S7, 5 * S7, 0, 60, 3_600);
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &low_bond, &fx.sign(&low_bond)),
        Err(Ok(Error::BondTooSmall))
    );
    let short = fx.quote(S7, 20 * S7, 0, 10, 3_600);
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &short, &fx.sign(&short)),
        Err(Ok(Error::DeadlineTooShort))
    );
    let no_term = fx.quote(S7, 20 * S7, 0, 60, 0);
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &no_term, &fx.sign(&no_term)),
        Err(Ok(Error::BadTerm))
    );
    let big_bond = fx.quote(S7, 80 * S7, 0, 60, 3_600); // more than the 50 staked
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &big_bond, &fx.sign(&big_bond)),
        Err(Ok(Error::GuardianNotStaked))
    );
}

#[test]
fn an_expired_quote_is_rejected() {
    let fx = Fx::new();
    fx.open_position();
    fx.enlist();
    let q = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    let sig = fx.sign(&q);
    fx.at(601);
    fx.set_collateral_price(4_000);
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &q, &sig),
        Err(Ok(Error::QuoteExpired))
    );
}

#[test]
fn protection_cannot_be_bought_twice_or_while_unhealthy() {
    let fx = Fx::new();
    fx.open_position();
    fx.enlist();
    fx.set_collateral_price(3_000); // already below the trigger
    let q = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &q, &fx.sign(&q)),
        Err(Ok(Error::PositionUnhealthy))
    );
    fx.set_collateral_price(4_000);
    fx.buy(&q);
    let q2 = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &q2, &fx.sign(&q2)),
        Err(Ok(Error::PolicyActive))
    );
}

#[test]
fn a_used_quote_cannot_be_replayed() {
    let fx = Fx::new();
    fx.open_position();
    fx.enlist();
    let q = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    let sig = fx.sign(&q);
    fx.sentinel.buy_protection(&fx.owner, &q, &sig);
    fx.at(3_601);
    fx.set_collateral_price(4_000);
    fx.sentinel.end_policy(&fx.owner);
    // fresh expiry so only the nonce is wrong
    let mut again = q.clone();
    again.expiry = fx.env.ledger().timestamp() + 600;
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &again, &fx.sign(&again)),
        Err(Ok(Error::QuoteReplayed))
    );
}

#[test]
fn the_guardian_advances_what_the_buffer_cannot_cover() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_with(100 * S7, 150 * S7); // small buffer, generous advance limit
    fx.set_collateral_price(3_000); // needs about 192.5 repaid
    let g0 = fx.bal(&fx.guardian);
    let hf_after = fx.sentinel.rescue(&fx.owner);
    assert!((14_990_000..=15_010_000).contains(&hf_after), "hf {}", hf_after);

    let st = fx.sentinel.state(&fx.owner);
    // buffer part: 100 / 1.01; the rest came from the guardian
    let from_buffer = 100 * S7 * 10_000 / 10_100;
    assert_eq!(st.spent - st.owed, from_buffer);
    assert!(st.owed > 90 * S7 && st.owed < 100 * S7, "owed {}", st.owed);
    assert_eq!(st.owed_to, Some(fx.guardian.clone()));
    assert_eq!(st.buffer, 100 * S7 - from_buffer - from_buffer / 100);
    // guardian paid the advance and received the fee on the buffer part
    assert_eq!(fx.bal(&fx.guardian) - g0, from_buffer / 100 - st.owed);
}

#[test]
fn the_advance_is_limited_by_the_quoted_cap() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_with(100 * S7, 30 * S7);
    fx.set_collateral_price(3_000);
    let hf_after = fx.sentinel.rescue(&fx.owner);
    assert!(hf_after < 14_990_000); // not fully restored
    assert_eq!(fx.sentinel.state(&fx.owner).owed, 30 * S7);
}

#[test]
fn the_owner_repays_the_advance_and_may_then_buy_again() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_with(100 * S7, 150 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.rescue(&fx.owner);
    let owed = fx.sentinel.state(&fx.owner).owed;
    assert!(owed > 0);

    // the old policy ends, but a new one cannot be bought while the advance is owed
    fx.at(3_601);
    fx.set_collateral_price(4_000);
    fx.sentinel.end_policy(&fx.owner);
    let q = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    assert_eq!(
        fx.sentinel.try_buy_protection(&fx.owner, &q, &fx.sign(&q)),
        Err(Ok(Error::AdvanceOutstanding))
    );

    let g0 = fx.bal(&fx.guardian);
    fx.sentinel.repay_advance(&fx.owner, &(owed * 2)); // more than owed is clamped
    assert_eq!(fx.bal(&fx.guardian) - g0, owed);
    let st = fx.sentinel.state(&fx.owner);
    assert_eq!((st.owed, st.owed_to), (0, None));
    let q = fx.quote(S7, 20 * S7, 0, 60, 3_600);
    fx.buy(&q);
}

#[test]
fn a_policy_ends_only_after_its_term_and_unlocks_the_bond() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(0);
    assert_eq!(fx.sentinel.try_end_policy(&fx.owner), Err(Ok(Error::PolicyNotEnded)));
    fx.at(3_601);
    fx.set_collateral_price(4_000);
    fx.sentinel.end_policy(&fx.owner);
    assert_eq!(fx.sentinel.locked_of(&fx.guardian), 0);
    fx.sentinel.unstake(&fx.guardian, &(50 * S7));
}

#[test]
fn a_flagged_policy_cannot_be_ended_to_dodge_a_slash() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    // flagged inside the term and kept in view, so the deadline still binds after the term ends
    fx.at(3_560);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    fx.at(3_601);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    assert_eq!(fx.sentinel.try_end_policy(&fx.owner), Err(Ok(Error::PolicyNotEnded)));
    fx.at(3_625);
    fx.set_collateral_price(3_000);
    fx.sentinel.slash(&fx.owner);
}

#[test]
fn rescue_is_refused_after_the_term() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.at(3_601);
    fx.set_collateral_price(3_000);
    assert_eq!(fx.sentinel.try_rescue(&fx.owner), Err(Ok(Error::PolicyExpired)));
}

#[test]
fn a_guardian_with_nothing_left_to_spend_cannot_be_slashed() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7); // no advance limit
    fx.set_collateral_price(3_000);
    fx.sentinel.rescue(&fx.owner);
    fx.set_collateral_price(2_400);
    fx.sentinel.rescue(&fx.owner); // drains the buffer
    assert!(fx.sentinel.state(&fx.owner).buffer < S7);
    fx.set_collateral_price(1_500);
    // the guardian cannot act, so no clock runs: flagging does not start one
    fx.sentinel.flag(&fx.owner);
    assert_eq!(fx.sentinel.state(&fx.owner).flagged_at, 0);
    fx.at(61);
    fx.set_collateral_price(1_500);
    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::NotFlagged)));
}

#[test]
fn only_the_policys_guardian_can_log_a_decision() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(0);
    let memo = String::from_str(&fx.env, "act: fee covers cost");
    fx.sentinel.log_decision(&fx.guardian, &fx.owner, &1, &memo);
    let stranger = Address::generate(&fx.env);
    assert_eq!(
        fx.sentinel.try_log_decision(&stranger, &fx.owner, &1, &memo),
        Err(Ok(Error::NotYourPolicy))
    );
    let long = String::from_str(&fx.env, &"x".repeat(201));
    assert_eq!(
        fx.sentinel.try_log_decision(&fx.guardian, &fx.owner, &1, &long),
        Err(Ok(Error::MemoTooLong))
    );
}

#[test]
fn address_xdr_matches_the_agents_encoding() {
    // The same vectors are produced by agent/chain.py (address_xdr); if either side changes, both tests fail.
    use soroban_sdk::xdr::ToXdr;
    let env = Env::default();
    let g = Address::from_str(&env, "GBDC5WIPXO7L6YNSX3RZQ3MLVFWRRSV4DLQLTQSZQ6N7TWWTOWXDMRX6");
    let c = Address::from_str(&env, "CDCEFH6MW2B6FMMZNIUUDEJUSLRQS4QYZ5NUHJN5W5IHEW6KL7J47HGL");
    let hex = |b: Bytes| {
        let mut buf = std::vec![0u8; b.len() as usize];
        b.copy_into_slice(&mut buf);
        buf.iter().map(|x| std::format!("{:02x}", x)).collect::<std::string::String>()
    };
    assert_eq!(
        hex(g.to_xdr(&env)),
        "000000120000000000000000462ed90fbbbebf61b2bee3986d8ba96d18cabc1ae0b9c259879bf9dad375ae36"
    );
    assert_eq!(
        hex(c.to_xdr(&env)),
        "0000001200000001c4429fccb683e2b1996a2941913492e3097218cf5b43a5bdb750725bca5fd3cf"
    );
}

#[test]
fn preview_matches_what_rescue_does() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_with(100 * S7, 150 * S7);
    fx.set_collateral_price(3_000);
    let plan = fx.sentinel.preview_rescue(&fx.owner);
    fx.sentinel.rescue(&fx.owner);
    let st = fx.sentinel.state(&fx.owner);
    assert_eq!(plan.total, st.spent);
    assert_eq!(plan.advance, st.owed);
    assert_eq!(plan.total, plan.from_buffer + plan.advance);
    assert_eq!(plan.fee, plan.from_buffer / 100);
    assert!(plan.hf_before < 13_000_000);
}

#[test]
fn the_owner_cannot_pull_money_out_while_an_advance_is_owed() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_with(100 * S7, 150 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.rescue(&fx.owner);
    assert!(fx.sentinel.state(&fx.owner).owed > 0);
    assert_eq!(fx.sentinel.try_borrow(&fx.owner, &S7), Err(Ok(Error::AdvanceOutstanding)));
    assert_eq!(
        fx.sentinel.try_withdraw_collateral(&fx.owner, &fx.coll, &(S7 / 1000)),
        Err(Ok(Error::AdvanceOutstanding))
    );
    assert_eq!(fx.sentinel.try_withdraw_buffer(&fx.owner, &1), Err(Ok(Error::AdvanceOutstanding)));
    // after repaying, the owner is free again
    let owed = fx.sentinel.state(&fx.owner).owed;
    fx.sentinel.repay_advance(&fx.owner, &owed);
    fx.sentinel.withdraw_collateral(&fx.owner, &fx.coll, &(S7 / 1000));
}

#[test]
fn a_partial_rescue_does_not_reset_the_slash_clock() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_with(30 * S7, 0); // far too little to reach the target
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    let flagged = fx.sentinel.state(&fx.owner).flagged_at;
    assert!(flagged != 0);
    let hf = fx.sentinel.rescue(&fx.owner);
    assert!(hf < 13_000_000); // still unhealthy
    assert_eq!(fx.sentinel.state(&fx.owner).flagged_at, flagged);
}

#[test]
fn quote_terms_longer_than_25_days_are_refused() {
    let fx = Fx::new();
    fx.open_position();
    fx.enlist();
    let q = fx.quote(S7, 20 * S7, 0, 60, 26 * 86_400);
    assert_eq!(fx.sentinel.try_buy_protection(&fx.owner, &q, &fx.sign(&q)), Err(Ok(Error::BadTerm)));
}

#[test]
fn repaying_more_than_the_debt_returns_the_excess() {
    let fx = Fx::new();
    fx.open_position(); // 1000 borrowed
    let before = fx.bal(&fx.owner);
    fx.sentinel.repay(&fx.owner, &(1_500 * S7));
    let spent = before - fx.bal(&fx.owner);
    assert!(spent > 990 * S7 && spent < 1_010 * S7, "spent {}", spent);
    assert_eq!(fx.sentinel.try_repay(&fx.owner, &S7), Err(Ok(Error::NothingToRepay)));
}

#[test]
fn the_owner_can_close_the_position_completely() {
    let fx = Fx::new();
    fx.open_position();
    fx.sentinel.repay(&fx.owner, &(1_500 * S7));
    fx.sentinel.withdraw_collateral(&fx.owner, &fx.coll, &(S7 / 2));
    assert_eq!(TokenClient::new(&fx.env, &fx.coll).balance(&fx.owner), 10 * S7);
}



// ------------------------------------------------ one Blend position per owner (the factory)

fn pool_client<'a>(fx: &'a Fx) -> MockPoolClient<'a> {
    MockPoolClient::new(&fx.env, &fx.pool)
}

#[test]
fn every_owner_gets_their_own_vault_and_it_is_the_borrower() {
    let fx = Fx::new();
    fx.open_position();
    let b = fx.second_owner();
    fx.sentinel.deposit_collateral(&b, &fx.coll, &(S7 / 4));
    fx.sentinel.borrow(&b, &(500 * S7));
    let (va, vb) = (fx.sentinel.vault(&fx.owner).unwrap(), fx.sentinel.vault(&b).unwrap());
    assert!(va != vb && va != fx.sentinel.address);
    // Blend itself holds a separate position under each vault, and none under Sentinel
    let (pa, pb) = (pool_client(&fx).get_positions(&va), pool_client(&fx).get_positions(&vb));
    assert_eq!(pa.collateral.get(0), Some(S7 / 2));
    assert_eq!(pa.liabilities.get(1), Some(1_000 * S7));
    assert_eq!(pb.collateral.get(0), Some(S7 / 4));
    assert_eq!(pb.liabilities.get(1), Some(500 * S7));
    assert_eq!(pool_client(&fx).get_positions(&fx.sentinel.address).collateral.len(), 0);
}

#[test]
fn a_liquidation_of_one_owner_leaves_the_other_untouched() {
    let fx = Fx::new();
    fx.open_position(); // A
    let b = fx.second_owner();
    fx.sentinel.deposit_collateral(&b, &fx.coll, &(S7 / 2));
    fx.sentinel.borrow(&b, &(500 * S7));
    let (hb, pb) = (fx.sentinel.health(&b), fx.sentinel.position_of(&b));
    // Blend liquidates A's whole position: A's vault loses everything, nobody else is involved
    pool_client(&fx).liquidate(&fx.sentinel.vault(&fx.owner).unwrap(), &(S7 / 2), &(1_000 * S7));
    assert_eq!(fx.sentinel.position_of(&fx.owner).collateral.len(), 0);
    assert_eq!(fx.sentinel.health(&b), hb);
    assert_eq!(fx.sentinel.position_of(&b), pb);
    // B can still use their position normally
    fx.sentinel.withdraw_collateral(&b, &fx.coll, &(S7 / 100));
}

#[test]
fn a_liquidation_of_one_owner_does_not_stop_a_rescue_of_another() {
    let fx = Fx::new();
    fx.open_position(); // A
    let b = fx.second_owner();
    fx.sentinel.deposit_collateral(&b, &fx.coll, &(S7 / 2));
    fx.sentinel.borrow(&b, &(1_000 * S7));
    fx.arm_with(300 * S7, 0); // A's cover
    pool_client(&fx).liquidate(&fx.sentinel.vault(&b).unwrap(), &(S7 / 2), &(1_000 * S7)); // B is liquidated
    fx.set_collateral_price(3_000);
    fx.sentinel.rescue(&fx.owner);
    assert!(fx.sentinel.health(&fx.owner) >= 14_990_000);
}

#[test]
fn the_vault_holds_no_tokens_after_any_action() {
    let fx = Fx::new();
    fx.open_position();
    fx.sentinel.repay(&fx.owner, &(1_500 * S7)); // more than owed: the excess must come back
    let v = fx.sentinel.vault(&fx.owner).unwrap();
    assert_eq!(fx.bal(&v), 0);
    assert_eq!(TokenClient::new(&fx.env, &fx.coll).balance(&v), 0);
}

#[test]
fn only_sentinel_can_drive_a_vault() {
    let env = Env::default(); // no mocked authorisations
    let hub = Address::generate(&env);
    let pool = Address::generate(&env);
    let v = env.register(vault::Vault, (hub.clone(), pool));
    let c = vault::VaultClient::new(&env, &v);
    let (token, to) = (Address::generate(&env), Address::generate(&env));
    assert!(c.try_send(&token, &to, &1).is_err());
    assert!(c.try_submit(&to, &None, &Vec::new(&env)).is_err());
    assert_eq!(c.hub(), hub);
}


// ------------------------------------------------ slash freshness and the buffer lock

#[test]
fn a_position_that_recovered_and_dipped_again_gets_a_fresh_deadline() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner); // a dip, flagged at t=0
    fx.at(10);
    fx.set_collateral_price(4_000); // it recovers; nobody calls flag, so the mark stays
    fx.at(55);
    fx.set_collateral_price(3_000); // and dips again
    fx.at(61);
    fx.set_collateral_price(3_000);
    // the old flag is not evidence about this dip: nobody saw it unhealthy in the last 45 s
    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::NotFlagged)));
    // flagging now starts a new incident with the full deadline
    fx.sentinel.flag(&fx.owner);
    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::GraceNotOver)));
    // and the guardian can still rescue in that time
    fx.sentinel.rescue(&fx.owner);
}

#[test]
fn the_buffer_is_locked_while_a_flag_is_running() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    assert_eq!(fx.sentinel.try_withdraw_buffer(&fx.owner, &(10 * S7)), Err(Ok(Error::Flagged)));
    // once the position recovers and the flag is cleared, the owner can take it back
    fx.set_collateral_price(4_000);
    fx.sentinel.flag(&fx.owner);
    fx.sentinel.withdraw_buffer(&fx.owner, &(10 * S7));
}

#[test]
fn the_debt_asset_must_be_a_pool_reserve() {
    let fx = Fx::build(false);
    let mut s = fx.default_settings();
    s.debt_asset = Address::generate(&fx.env);
    assert_eq!(fx.sentinel.try_open(&fx.owner, &s), Err(Ok(Error::BadSettings)));
}

// ------------------------------------------------ interest, and authorisation without mocks

#[test]
fn interest_grows_the_debt_and_a_full_repay_clears_it() {
    let fx = Fx::new();
    fx.open_position(); // 1000 borrowed
    let h0 = fx.sentinel.health(&fx.owner);
    pool_client(&fx).set_rates(&R12, &(R12 * 11 / 10)); // debt grows 10%
    let h1 = fx.sentinel.health(&fx.owner);
    assert!(h1 < h0 * 92 / 100, "health {} -> {}", h0, h1);
    let before = fx.bal(&fx.owner);
    fx.sentinel.repay(&fx.owner, &(1_300 * S7)); // more than the 1100 now owed
    let v = fx.sentinel.vault(&fx.owner).unwrap();
    assert_eq!(pool_client(&fx).get_positions(&v).liabilities.len(), 0, "debt is gone");
    assert_eq!(before - fx.bal(&fx.owner), 1_100 * S7, "only what was owed is taken, the rest comes back");
    assert_eq!(fx.bal(&v), 0);
}

#[test]
fn a_rescue_repays_the_debt_as_grown_by_interest() {
    let fx = Fx::new();
    fx.open_position();
    pool_client(&fx).set_rates(&R12, &(R12 * 105 / 100));
    fx.arm_with(300 * S7, 0);
    fx.set_collateral_price(3_000);
    fx.sentinel.rescue(&fx.owner);
    assert!(fx.sentinel.health(&fx.owner) >= 14_990_000);
}

#[test]
fn the_vault_authorises_the_pools_pull_without_mocked_auth() {
    use soroban_sdk::{testutils::{MockAuth, MockAuthInvoke}, IntoVal};
    let fx = Fx::new();
    let vault = fx.sentinel.vault(&fx.owner).unwrap();
    let amount = S7 / 10;
    // Only the owner's own signature on this call is granted. The pool's pull of the collateral out of
    // the vault has no owner signature behind it: it works only if the vault authorised it itself.
    fx.env.mock_auths(&[MockAuth {
        address: &fx.owner,
        invoke: &MockAuthInvoke {
            contract: &fx.sentinel.address,
            fn_name: "deposit_collateral",
            args: (fx.owner.clone(), fx.coll.clone(), amount).into_val(&fx.env),
            sub_invokes: &[MockAuthInvoke {
                contract: &fx.coll,
                fn_name: "transfer",
                args: (fx.owner.clone(), vault.clone(), amount).into_val(&fx.env),
                sub_invokes: &[],
            }],
        },
    }]);
    fx.sentinel.deposit_collateral(&fx.owner, &fx.coll, &amount);
    assert_eq!(pool_client(&fx).get_positions(&vault).collateral.get(0), Some(amount));
}
