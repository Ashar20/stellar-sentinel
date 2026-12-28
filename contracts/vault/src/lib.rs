#![no_std]
//! Vault: one Blend position for one owner.
//!
//! Sentinel deploys one of these per borrower. The vault is the borrower Blend sees, so
//! Blend tracks, health-checks and liquidates each borrower on their own: nothing one owner
//! does, and nothing that happens to one owner, can touch another owner's position.
//!
//! The vault holds no rules and no money of its own. It does exactly what Sentinel (the hub
//! that deployed it) tells it to and nothing else: send requests to Blend, and move tokens out.

use soroban_sdk::{
    auth::{ContractContext, InvokerContractAuthEntry, SubContractInvocation},
    contract, contractclient, contractimpl, contracttype,
    token::TokenClient,
    vec, Address, Env, IntoVal, Map, Symbol, Vec,
};

const TTL_THRESHOLD: u32 = 100_000;
const TTL_BUMP: u32 = 500_000;

/// Same shape as the pool's request (field names and order match the deployed pool).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Request {
    pub address: Address,
    pub amount: i128,
    pub request_type: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Positions {
    pub collateral: Map<u32, i128>,
    pub liabilities: Map<u32, i128>,
    pub supply: Map<u32, i128>,
}

#[contractclient(name = "PoolClient")]
#[allow(dead_code)]
pub trait Pool {
    fn submit(
        env: Env,
        from: Address,
        spender: Address,
        to: Address,
        requests: Vec<Request>,
    ) -> Positions;
}

#[contracttype]
enum Key {
    Hub,
    Pool,
}

#[contract]
pub struct Vault;

#[contractimpl]
impl Vault {
    pub fn __constructor(env: Env, hub: Address, pool: Address) {
        env.storage().instance().set(&Key::Hub, &hub);
        env.storage().instance().set(&Key::Pool, &pool);
    }

    /// Hub only. Send `requests` to Blend as this vault. If Blend will pull `amount` of a token
    /// from the vault (supply, repay), that transfer is authorised for this call only.
    pub fn submit(env: Env, to: Address, pull: Option<(Address, i128)>, requests: Vec<Request>) {
        let (hub, pool) = parts(&env);
        hub.require_auth();
        let me = env.current_contract_address();
        if let Some((token, amount)) = pull {
            env.authorize_as_current_contract(vec![
                &env,
                InvokerContractAuthEntry::Contract(SubContractInvocation {
                    context: ContractContext {
                        contract: token,
                        fn_name: Symbol::new(&env, "transfer"),
                        args: (me.clone(), pool.clone(), amount).into_val(&env),
                    },
                    sub_invocations: vec![&env],
                }),
            ]);
        }
        PoolClient::new(&env, &pool).submit(&me, &me, &to, &requests);
    }

    /// Hub only. Move tokens out of the vault (a refund, or leftovers after a repay).
    pub fn send(env: Env, token: Address, to: Address, amount: i128) {
        let (hub, _) = parts(&env);
        hub.require_auth();
        TokenClient::new(&env, &token).transfer(&env.current_contract_address(), &to, &amount);
    }

    pub fn hub(env: Env) -> Address {
        parts(&env).0
    }

    pub fn pool(env: Env) -> Address {
        parts(&env).1
    }
}

fn parts(env: &Env) -> (Address, Address) {
    env.storage().instance().extend_ttl(TTL_THRESHOLD, TTL_BUMP);
    (
        env.storage().instance().get(&Key::Hub).unwrap(),
        env.storage().instance().get(&Key::Pool).unwrap(),
    )
}
