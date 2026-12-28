//! How Sentinel reaches the vault that is each owner's Blend account.

use super::*;

/// This owner's position in Blend, read straight from the pool (their vault is the borrower).
pub(crate) fn load_pos(env: &Env, s: &Settings, owner: &Address) -> Positions {
    PoolClient::new(env, &s.pool).get_positions(&vault_of(env, owner))
}

pub(crate) fn vault_of(env: &Env, owner: &Address) -> Address {
    find_vault(env, owner).unwrap_or_else(|| soroban_sdk::panic_with_error!(env, Error::NotOpen))
}

/// Deploy this owner's vault. The address is fixed by the owner, so there is one per owner.
#[cfg(not(test))]
#[allow(deprecated)]
pub(crate) fn deploy_vault(env: &Env, cfg: &Config, owner: &Address) -> Address {
    let salt: BytesN<32> = env.crypto().sha256(&owner.clone().to_xdr(env)).into();
    env.deployer()
        .with_current_contract(salt)
        .deploy_v2(cfg.vault_wasm.clone(), (env.current_contract_address(), cfg.pool.clone()))
}

/// Unit tests cannot create contract addresses inside a contract call, so the test registers the
/// vault natively first (`test_vault`) and `open` picks it up. The wasm path is exercised on testnet.
#[cfg(test)]
pub(crate) fn deploy_vault(env: &Env, _cfg: &Config, owner: &Address) -> Address {
    find_vault(env, owner).expect("register a test vault first")
}

/// Send requests to Blend as this owner's vault. `pull` is a token the pool will take from the vault.
pub(crate) fn via_vault(
    env: &Env,
    owner: &Address,
    to: &Address,
    pull: Option<(Address, i128)>,
    requests: Vec<Request>,
) {
    VaultClient::new(env, &vault_of(env, owner)).submit(to, &pull, &requests);
}
