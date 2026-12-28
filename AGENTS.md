# Agent instructions

## How to run the demo

Sentinel is a Soroban contract that protects a Blend loan on Stellar testnet. To see it work end to end:

```sh
./scripts/demo.sh
```

Needs Stellar CLI 30+, Rust with the `wasm32v1-none` target, `curl` and `python3`. It builds the contract, creates five throwaway testnet accounts (two owners and three guardians), takes one drop from Blend's public testnet faucet (or, if `FUNDER_KEY` names a Stellar CLI identity holding 1000 USDC and 0.5 wETH, pays the owner from it), opens a position, collects three signed quotes, buys the cheapest, runs a rescue with an advance and a slash, and prints an explorer link for every step (about 10 minutes). No secrets or environment variables are needed. Unit tests: `cargo test` (55 tests) and `python3 -m unittest discover -s agent/tests` (22 tests). The static site in `web/` opens as plain HTML (`cd web && python3 -m http.server`).

This is a Stellar smart-contract workspace (Soroban). Each contract is a workspace member under `contracts/<name>/`. The crate is `sentinel`.

## Layout

- `Cargo.toml` — workspace root; contract crates inherit `soroban-sdk` from here
- `contracts/<name>/src/lib.rs` — contract implementation (`#![no_std]`)
- `contracts/<name>/src/test.rs` — host-side unit tests
- `agent/` — Python guardian agent (quotes, policy engine, keeper); `python3 -m agent -h`

## Build

From the workspace root:

```sh
stellar contract build
```

That compiles every `cdylib` member to WASM. Artifacts land in `target/wasm32v1-none/release/*.wasm`. Build one crate with `stellar contract build --package <name>`.

Do not substitute this with `cargo build --target wasm32v1-none`. `stellar contract build` applies the flags and metadata the network expects.

The `wasm32v1-none` Rust target must be installed (`rustup target add wasm32v1-none`). Rust 1.84 or newer is required for that target. Rust 1.82 and 1.83 cannot build contracts.

## Test

Host tests run with the normal Cargo test harness (not on-chain):

```sh
cargo test
```

A single crate: `cargo test -p <name>`.

## Deploy and invoke

`./scripts/demo.sh` deploys and drives everything on testnet. To deploy by hand (one Sentinel serves many borrowers and deploys a vault for each; the pool, price feed and vault code are fixed at deployment):

```sh
stellar contract deploy --wasm target/wasm32v1-none/release/sentinel.wasm \
  --source-account <identity> --network testnet -- \
  --stake_token <asset contract> --min_stake 100000000 --slash_bps 5000 --min_deadline_secs 60 --pool <blend pool> --feed <price feed> --vault_wasm <hash from `stellar contract upload --wasm target/wasm32v1-none/release/vault.wasm`>
stellar contract invoke --id <contract id> --network testnet -- -h   # generated CLI for every function
```

## Further reading

- https://developers.stellar.org/docs/build/smart-contracts/overview
- https://github.com/blend-capital/blend-contracts-v2
