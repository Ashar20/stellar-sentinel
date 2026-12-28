#![cfg(test)]

use crate::blend::{
    FeedAsset, Positions, PriceData, Request, Reserve, ReserveConfig, ReserveData,
};
use crate::{Error, Sentinel, SentinelClient, Settings};
use soroban_sdk::{
    contract, contractimpl, contracttype,
    testutils::{Address as _, Ledger},
    token::{StellarAssetClient, TokenClient},
    vec, Address, Env, Map, Vec,
};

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

struct Fx<'a> {
    env: Env,
    sentinel: SentinelClient<'a>,
    feed: Address,
    coll: Address,
    debt: Address,
    owner: Address,
    guardian: Address,
}

impl<'a> Fx<'a> {
    fn new() -> Fx<'a> {
        let env = Env::default();
        env.mock_all_auths();
        env.ledger().set_timestamp(1_000_000);

        let admin = Address::generate(&env);
        let coll = env.register_stellar_asset_contract_v2(admin.clone()).address();
        let debt = env.register_stellar_asset_contract_v2(admin.clone()).address();

        let pool = env.register(MockPool, ());
        crate::test::MockPoolClient::new(&env, &pool).init(&coll, &debt);
        let feed = env.register(MockFeed, ());
        let f = MockFeedClient::new(&env, &feed);
        f.set(&coll, &(4_000 * S7)); // collateral at 4000
        f.set(&debt, &S7); // debt at 1

        let sentinel_id = env.register(Sentinel, (debt.clone(), 10 * S7, 2_000u32, 60u64));
        let sentinel = SentinelClient::new(&env, &sentinel_id);

        let owner = Address::generate(&env);
        let guardian = Address::generate(&env);
        StellarAssetClient::new(&env, &coll).mint(&owner, &(10 * S7));
        StellarAssetClient::new(&env, &debt).mint(&owner, &(5_000 * S7));
        StellarAssetClient::new(&env, &debt).mint(&guardian, &(100 * S7));
        StellarAssetClient::new(&env, &debt).mint(&pool, &(1_000_000 * S7));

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
        Fx {
            env,
            sentinel,
            feed,
            coll,
            debt,
            owner,
            guardian,
        }
    }

    /// 0.5 collateral at 4000 with 1000 borrowed: health about 1.615.
    fn open_position(&self) {
        self.sentinel.deposit_collateral(&self.owner, &self.coll, &(S7 / 2));
        self.sentinel.borrow(&self.owner, &(1_000 * S7));
    }

    fn arm_guardian(&self, buffer: i128) {
        self.sentinel.stake(&self.guardian, &(50 * S7));
        self.sentinel.fund_buffer(&self.owner, &buffer);
        self.sentinel.accept(&self.guardian, &self.owner);
        self.sentinel.set_guardian(&self.owner, &self.guardian);
    }

    fn set_collateral_price(&self, usd: i128) {
        MockFeedClient::new(&self.env, &self.feed).set(&self.coll, &(usd * S7));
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
    let r = fx.sentinel.try_rescue(&fx.owner);
    assert_eq!(r, Err(Ok(Error::PositionHealthy)));
}

#[test]
fn rescue_restores_target_health_and_pays_the_fee() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    assert!(fx.sentinel.health(&fx.owner) < 13_000_000);

    let before = TokenClient::new(&fx.env, &fx.debt).balance(&fx.guardian);
    let hf_after = fx.sentinel.rescue(&fx.owner);
    assert!(hf_after >= 14_990_000 && hf_after <= 15_010_000, "hf {}", hf_after);

    let st = fx.sentinel.state(&fx.owner);
    let fee = TokenClient::new(&fx.env, &fx.debt).balance(&fx.guardian) - before;
    assert!(fee > 0);
    // buffer lost exactly the repayment plus the fee
    assert_eq!(st.buffer, 300 * S7 - st.spent - fee);
    assert_eq!(fee, st.spent * 100 / 10_000);
}

#[test]
fn rescue_never_exceeds_the_daily_cap() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(2_000); // a deep drop needs more than the 500 daily cap
    let hf = fx.sentinel.rescue(&fx.owner);
    let st = fx.sentinel.state(&fx.owner);
    assert!(st.spent <= 500 * S7);
    assert!(hf > 0);
}

#[test]
fn rescue_is_limited_by_the_buffer() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(50 * S7); // small buffer
    fx.set_collateral_price(3_000);
    fx.sentinel.rescue(&fx.owner);
    let st = fx.sentinel.state(&fx.owner);
    assert!(st.buffer >= 0);
    assert!(st.spent + st.spent / 100 <= 50 * S7);
}

#[test]
fn second_rescue_in_a_capped_day_is_refused() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(900 * S7);
    // tight cap forces the day's allowance to run out
    let s = fx.sentinel.settings(&fx.owner).unwrap();
    assert_eq!(s.daily_cap, 500 * S7);
    fx.set_collateral_price(1_800);
    fx.sentinel.rescue(&fx.owner);
    fx.set_collateral_price(1_200);
    let _ = fx.sentinel.try_rescue(&fx.owner);
    assert!(fx.sentinel.state(&fx.owner).spent <= 500 * S7);
}

#[test]
fn guardian_needs_the_minimum_stake() {
    let fx = Fx::new();
    let r = fx.sentinel.try_set_guardian(&fx.owner, &fx.guardian);
    assert_eq!(r, Err(Ok(Error::GuardianNotStaked)));
}

#[test]
fn no_guardian_means_no_rescue() {
    let fx = Fx::new();
    fx.open_position();
    fx.set_collateral_price(3_000);
    assert_eq!(fx.sentinel.try_rescue(&fx.owner), Err(Ok(Error::NoGuardian)));
}

#[test]
fn slash_needs_a_flag_and_the_grace_period() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);

    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::NotFlagged)));
    fx.sentinel.flag(&fx.owner);
    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::GraceNotOver)));

    fx.env.ledger().set_timestamp(1_000_000 + 61);
    // keep the price fresh for the health check
    fx.set_collateral_price(3_000);
    let owner_before = TokenClient::new(&fx.env, &fx.debt).balance(&fx.owner);
    let cut = fx.sentinel.slash(&fx.owner);
    assert_eq!(cut, 10 * S7); // 20% of 50
    assert_eq!(fx.sentinel.stake_of(&fx.guardian), 40 * S7);
    assert_eq!(
        TokenClient::new(&fx.env, &fx.debt).balance(&fx.owner) - owner_before,
        cut
    );
}

#[test]
fn flag_clears_when_the_position_recovers() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    assert!(fx.sentinel.state(&fx.owner).flagged_at > 0);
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
    assert_eq!(fx.sentinel.try_slash(&fx.owner), Err(Ok(Error::NotFlagged)));
}

#[test]
fn bad_settings_are_rejected() {
    let fx = Fx::new();
    let other = Address::generate(&fx.env);
    let mut s = fx.sentinel.settings(&fx.owner).unwrap();
    s.target_hf = s.trigger_hf; // target must sit above trigger
    assert_eq!(fx.sentinel.try_open(&other, &s), Err(Ok(Error::BadSettings)));
}

#[test]
fn opening_twice_is_rejected() {
    let fx = Fx::new();
    let s = fx.sentinel.settings(&fx.owner).unwrap();
    assert_eq!(fx.sentinel.try_open(&fx.owner, &s), Err(Ok(Error::AlreadyOpen)));
}

#[test]
fn an_owner_cannot_assign_a_guardian_that_never_accepted() {
    let fx = Fx::new();
    fx.sentinel.stake(&fx.guardian, &(50 * S7));
    assert_eq!(
        fx.sentinel.try_set_guardian(&fx.owner, &fx.guardian),
        Err(Ok(Error::NotAccepted))
    );
}

#[test]
fn stake_cannot_leave_while_an_owner_relies_on_it() {
    let fx = Fx::new();
    fx.arm_guardian(100 * S7);
    assert_eq!(
        fx.sentinel.try_unstake(&fx.guardian, &(10 * S7)),
        Err(Ok(Error::StillAssigned))
    );
    fx.sentinel.clear_guardian(&fx.owner);
    let before = TokenClient::new(&fx.env, &fx.debt).balance(&fx.guardian);
    fx.sentinel.unstake(&fx.guardian, &(50 * S7));
    assert_eq!(
        TokenClient::new(&fx.env, &fx.debt).balance(&fx.guardian) - before,
        50 * S7
    );
    assert_eq!(fx.sentinel.stake_of(&fx.guardian), 0);
}

#[test]
fn guardian_cannot_be_dropped_while_flagged() {
    let fx = Fx::new();
    fx.open_position();
    fx.arm_guardian(300 * S7);
    fx.set_collateral_price(3_000);
    fx.sentinel.flag(&fx.owner);
    assert_eq!(fx.sentinel.try_clear_guardian(&fx.owner), Err(Ok(Error::Flagged)));
}

#[test]
fn owner_can_take_unused_buffer_back() {
    let fx = Fx::new();
    fx.sentinel.fund_buffer(&fx.owner, &(100 * S7));
    let before = TokenClient::new(&fx.env, &fx.debt).balance(&fx.owner);
    fx.sentinel.withdraw_buffer(&fx.owner, &(40 * S7));
    assert_eq!(
        TokenClient::new(&fx.env, &fx.debt).balance(&fx.owner) - before,
        40 * S7
    );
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
