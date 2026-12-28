//! Every read and write of contract storage lives here. Persistent entries get their lifetime
//! extended on every touch, so state in use never expires.

use super::*;
use soroban_sdk::{IntoVal, TryFromVal, Val};

fn read<K: IntoVal<Env, Val>, V: TryFromVal<Env, Val>>(env: &Env, key: &K) -> Option<V> {
    let v = env.storage().persistent().get(key);
    if v.is_some() {
        env.storage().persistent().extend_ttl(key, TTL_THRESHOLD, TTL_BUMP);
    }
    v
}

fn write<K: IntoVal<Env, Val>, V: IntoVal<Env, Val>>(env: &Env, key: &K, value: &V) {
    env.storage().persistent().set(key, value);
    env.storage().persistent().extend_ttl(key, TTL_THRESHOLD, TTL_BUMP);
}

pub(crate) fn config(env: &Env) -> Config {
    env.storage().instance().extend_ttl(TTL_THRESHOLD, TTL_BUMP);
    env.storage().instance().get(&Key::Config).unwrap()
}

pub(crate) fn set_config(env: &Env, cfg: &Config) {
    env.storage().instance().set(&Key::Config, cfg);
}

// ---- owners

pub(crate) fn load_settings(env: &Env, owner: &Address) -> Option<Settings> {
    read(env, &Key::Settings(owner.clone()))
}

pub(crate) fn save_settings(env: &Env, owner: &Address, s: &Settings) {
    write(env, &Key::Settings(owner.clone()), s);
}

pub(crate) fn require_settings(env: &Env, owner: &Address) -> Result<Settings, Error> {
    load_settings(env, owner).ok_or(Error::NotOpen)
}

pub(crate) fn fresh_state() -> State {
    State {
        buffer: 0,
        window_start: 0,
        spent: 0,
        flagged_at: 0,
        seen_at: 0,
        owed: 0,
        owed_to: None,
    }
}

pub(crate) fn load_state(env: &Env, owner: &Address) -> State {
    read(env, &Key::State(owner.clone())).unwrap_or_else(fresh_state)
}

pub(crate) fn save_state(env: &Env, owner: &Address, st: &State) {
    write(env, &Key::State(owner.clone()), st);
}

pub(crate) fn find_vault(env: &Env, owner: &Address) -> Option<Address> {
    read(env, &Key::Vault(owner.clone()))
}

pub(crate) fn set_vault(env: &Env, owner: &Address, vault: &Address) {
    write(env, &Key::Vault(owner.clone()), vault);
}

pub(crate) fn load_policy(env: &Env, owner: &Address) -> Option<Policy> {
    read(env, &Key::Policy(owner.clone()))
}

pub(crate) fn save_policy(env: &Env, owner: &Address, p: &Policy) {
    write(env, &Key::Policy(owner.clone()), p);
}

/// End a policy: unlock the bond and forget it.
pub(crate) fn close_policy(env: &Env, owner: &Address, p: &Policy) {
    let left = (locked_of(env, &p.guardian) - p.bond).max(0);
    set_locked(env, &p.guardian, left);
    env.storage().persistent().remove(&Key::Policy(owner.clone()));
    PolicyEnded {
        owner: owner.clone(),
        guardian: p.guardian.clone(),
    }
    .publish(env);
}

// ---- guardians

pub(crate) fn stake_of(env: &Env, guardian: &Address) -> i128 {
    read(env, &Key::Stake(guardian.clone())).unwrap_or(0)
}

pub(crate) fn set_stake(env: &Env, guardian: &Address, amount: i128) {
    write(env, &Key::Stake(guardian.clone()), &amount);
}

pub(crate) fn locked_of(env: &Env, guardian: &Address) -> i128 {
    read(env, &Key::Locked(guardian.clone())).unwrap_or(0)
}

pub(crate) fn set_locked(env: &Env, guardian: &Address, amount: i128) {
    write(env, &Key::Locked(guardian.clone()), &amount);
}

pub(crate) fn pubkey_of(env: &Env, guardian: &Address) -> Option<BytesN<32>> {
    read(env, &Key::Pubkey(guardian.clone()))
}

pub(crate) fn set_pubkey(env: &Env, guardian: &Address, key: &BytesN<32>) {
    write(env, &Key::Pubkey(guardian.clone()), key);
}

pub(crate) fn nonce_used(env: &Env, guardian: &Address, nonce: u64) -> bool {
    env.storage().persistent().has(&Key::Nonce(guardian.clone(), nonce))
}

pub(crate) fn mark_nonce_used(env: &Env, guardian: &Address, nonce: u64) {
    write(env, &Key::Nonce(guardian.clone(), nonce), &true);
}
