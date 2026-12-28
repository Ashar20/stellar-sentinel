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

// ------------------------------------------------------------------ mocks

#[contracttype]
enum PoolKey {
    Coll,
    Debt,
    CollBalance,
    DebtBalance,
}

/// Stand-in for the Blend pool with the same read and submit surface.
/// Rates are 1.0 so one pool token equals one underlying unit.
#[contract]
pub struct MockPool;

#[contractimpl]
impl MockPool {
    pub fn init(env: Env, coll: Address, debt: Address) {
        env.storage().instance().set(&PoolKey::Coll, &coll);
        env.storage().instance().set(&PoolKey::Debt, &debt);
        env.storage().instance().set(&PoolKey::CollBalance, &0i128);
        env.storage().instance().set(&PoolKey::DebtBalance, &0i128);
    }

    /// A liquidation fill: the pool takes collateral and clears debt without the position holder acting.
    pub fn liquidate(env: Env, coll_taken: i128, debt_cleared: i128) {
        let c: i128 = env.storage().instance().get(&PoolKey::CollBalance).unwrap();
        let d: i128 = env.storage().instance().get(&PoolKey::DebtBalance).unwrap();
        env.storage().instance().set(&PoolKey::CollBalance, &(c - coll_taken));
        env.storage().instance().set(&PoolKey::DebtBalance, &(d - debt_cleared));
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
                b_rate: 1_000_000_000_000,
                b_supply: 0,
                backstop_credit: 0,
                d_rate: 1_000_000_000_000,
                d_supply: 0,
                ir_mod: 0,
                last_time: 0,
            },
            scalar: S7,
        }
    }

    pub fn get_positions(env: Env, _address: Address) -> Positions {
        let c: i128 = env.storage().instance().get(&PoolKey::CollBalance).unwrap();
        let d: i128 = env.storage().instance().get(&PoolKey::DebtBalance).unwrap();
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
        spender.require_auth();
        let me = env.current_contract_address();
        for r in requests.iter() {
            match r.request_type {
                2 => {
                    TokenClient::new(&env, &r.address).transfer(&spender, &me, &r.amount);
                    let c: i128 = env.storage().instance().get(&PoolKey::CollBalance).unwrap();
                    env.storage().instance().set(&PoolKey::CollBalance, &(c + r.amount));
                }
                3 => {
                    TokenClient::new(&env, &r.address).transfer(&me, &to, &r.amount);
                    let c: i128 = env.storage().instance().get(&PoolKey::CollBalance).unwrap();
                    env.storage().instance().set(&PoolKey::CollBalance, &(c - r.amount));
                }
                4 => {
                    TokenClient::new(&env, &r.address).transfer(&me, &to, &r.amount);
                    let d: i128 = env.storage().instance().get(&PoolKey::DebtBalance).unwrap();
                    env.storage().instance().set(&PoolKey::DebtBalance, &(d + r.amount));
                }
                5 => {
                    TokenClient::new(&env, &r.address).transfer(&spender, &me, &r.amount);
                    let d: i128 = env.storage().instance().get(&PoolKey::DebtBalance).unwrap();
                    env.storage().instance().set(&PoolKey::DebtBalance, &(d - r.amount));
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
            (debt.clone(), 10 * S7, 5_000u32, 60u64, pool.clone(), feed.clone()),
        );
        let sentinel = SentinelClient::new(&env, &sentinel_id);

        let guardian = Address::generate(&env);
        StellarAssetClient::new(&env, &coll).mint(&owner, &(10 * S7));
        StellarAssetClient::new(&env, &debt).mint(&owner, &(5_000 * S7));
        StellarAssetClient::new(&env, &debt).mint(&guardian, &(300 * S7));
        StellarAssetClient::new(&env, &debt).mint(&pool, &(1_000_000 * S7));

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
    assert!(hf_after >= 14_990_000 && hf_after <= 15_010_000, "hf {}", hf_after);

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
fn each_owner_has_a_separate_position_inside_the_shared_one() {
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
    assert_eq!(
        fx.sentinel.try_withdraw_collateral(&b, &fx.coll, &(S7 / 100)),
        Err(Ok(Error::NotYours))
    );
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
    assert!(hf_after >= 14_990_000 && hf_after <= 15_010_000, "hf {}", hf_after);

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
    fx.sentinel.flag(&fx.owner);
    fx.at(3_601);
    fx.set_collateral_price(3_000);
    assert_eq!(fx.sentinel.try_end_policy(&fx.owner), Err(Ok(Error::PolicyNotEnded)));
    // flagged inside the term, so the deadline still binds after it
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
    fx.sentinel.flag(&fx.owner);
    fx.at(61);
    fx.set_collateral_price(1_500);
    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::NothingToRepay)));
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


// ------------------------------------------------ Blend liquidates the shared position

impl<'a> Fx<'a> {
    /// A: 0.5 collateral, 1000 borrowed (weaker). B: 0.5 collateral, 500 borrowed (healthier).
    fn two_owners_one_weaker(&self) -> Address {
        self.open_position();
        let b = self.second_owner();
        self.sentinel.deposit_collateral(&b, &self.coll, &(S7 / 2));
        self.sentinel.borrow(&b, &(500 * S7));
        b
    }

    fn liquidate(&self, coll_taken: i128, debt_cleared: i128) {
        crate::test::MockPoolClient::new(&self.env, &self.pool).liquidate(&coll_taken, &debt_cleared);
    }

    fn coll_of(&self, o: &Address) -> i128 {
        self.sentinel.position_of(o).collateral.get(0).unwrap_or(0)
    }

    fn debt_of(&self, o: &Address) -> i128 {
        self.sentinel.position_of(o).liabilities.get(1).unwrap_or(0)
    }
}

#[test]
fn a_liquidation_is_charged_to_the_weaker_owner_first() {
    let fx = Fx::new();
    let b = fx.two_owners_one_weaker();
    // Blend takes 0.2 collateral and clears 600 of the debt. The contract did not act.
    fx.liquidate(S7 / 5, 600 * S7);
    fx.sentinel.reconcile(&b);
    // A is the weaker one: A's collateral pays, A's debt is cleared. B is untouched.
    assert_eq!(fx.coll_of(&fx.owner), S7 / 2 - S7 / 5);
    assert_eq!(fx.debt_of(&fx.owner), 400 * S7);
    assert_eq!(fx.coll_of(&b), S7 / 2);
    assert_eq!(fx.debt_of(&b), 500 * S7);
}

#[test]
fn a_bigger_liquidation_spills_to_the_healthier_owner_only_after_the_weaker_one_is_empty() {
    let fx = Fx::new();
    let b = fx.two_owners_one_weaker();
    // 0.7 taken: A's 0.5 goes first, then 0.2 of B's. 1200 of debt cleared in proportion to value lost.
    fx.liquidate(7 * S7 / 10, 1_200 * S7);
    fx.sentinel.reconcile(&fx.owner);
    assert_eq!(fx.coll_of(&fx.owner), 0);
    assert_eq!(fx.coll_of(&b), 3 * S7 / 10);
    let (da, db) = (fx.debt_of(&fx.owner), fx.debt_of(&b));
    assert_eq!(da + db, 1_500 * S7 - 1_200 * S7, "debt still owed adds up");
    // A lost 5/7 of the collateral value, so A is credited about 5/7 of the debt cleared
    assert!(1_000 * S7 - da > 850 * S7 && 1_000 * S7 - da < 860 * S7, "A cleared {}", 1_000 * S7 - da);
}

#[test]
fn the_ledger_always_adds_up_to_the_pool_after_a_liquidation() {
    let fx = Fx::new();
    let b = fx.two_owners_one_weaker();
    fx.liquidate(3 * S7 / 10, 777 * S7 + 12_345);
    fx.sentinel.reconcile(&b);
    let sum_c = fx.coll_of(&fx.owner) + fx.coll_of(&b);
    let sum_d = fx.debt_of(&fx.owner) + fx.debt_of(&b);
    let live = crate::test::MockPoolClient::new(&fx.env, &fx.pool).get_positions(&fx.sentinel.address);
    assert_eq!(sum_c, live.collateral.get(0).unwrap_or(0));
    assert_eq!(sum_d, live.liabilities.get(1).unwrap_or(0));
    assert_eq!(fx.sentinel.totals().collateral.get(0).unwrap_or(0), sum_c);
    assert_eq!(fx.sentinel.totals().liabilities.get(1).unwrap_or(0), sum_d);
}

#[test]
fn every_call_catches_up_with_a_liquidation_first() {
    let fx = Fx::new();
    let b = fx.two_owners_one_weaker();
    fx.liquidate(7 * S7 / 10, 1_200 * S7); // wipes A, takes 0.2 from B
    // B tries to withdraw the 0.5 B used to have: B now has 0.3 and still owes debt, so this is refused
    assert!(fx.sentinel.try_withdraw_collateral(&b, &fx.coll, &(S7 / 2)).is_err());
    // a rescue plan for B is computed from what B really has left
    assert_eq!(fx.coll_of(&b), 3 * S7 / 10);
    // A, wiped out, cannot take anything out either
    assert_eq!(
        fx.sentinel.try_withdraw_collateral(&fx.owner, &fx.coll, &(S7 / 100)),
        Err(Ok(Error::NotYours))
    );
}

#[test]
fn no_liquidation_means_no_change() {
    let fx = Fx::new();
    let b = fx.two_owners_one_weaker();
    let (ca, da, cb, db) = (fx.coll_of(&fx.owner), fx.debt_of(&fx.owner), fx.coll_of(&b), fx.debt_of(&b));
    fx.sentinel.reconcile(&b);
    fx.sentinel.reconcile(&fx.owner);
    assert_eq!((ca, da, cb, db), (fx.coll_of(&fx.owner), fx.debt_of(&fx.owner), fx.coll_of(&b), fx.debt_of(&b)));
}

#[test]
fn one_contract_serves_a_bounded_number_of_owners() {
    let fx = Fx::new(); // one owner already
    for _ in 0..31 {
        fx.second_owner();
    }
    let extra = Address::generate(&fx.env);
    assert_eq!(
        fx.sentinel.try_open(&extra, &fx.default_settings()),
        Err(Ok(Error::TooManyOwners))
    );
}
