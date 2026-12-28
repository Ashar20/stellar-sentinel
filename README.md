# Sentinel

**A guardian market that protects your Blend loan from liquidation. Buy cover from a signed quote, with the guardian's money on the line.**

- Contract (testnet): [`CDAARU5X3LHECSJOHY6GOENHTRPKULUG3ROCU2HYHPZIQZHIUYN7PO4R`](https://stellar.expert/explorer/testnet/contract/CDAARU5X3LHECSJOHY6GOENHTRPKULUG3ROCU2HYHPZIQZHIUYN7PO4R)
- Lending pool it protects: Blend testnet pool [`CCEBVDYM…HGF`](https://stellar.expert/explorer/testnet/contract/CCEBVDYM32YNYCVNRXQKDFFPISJJCV557CDZEIRBEE4NCV4KHPQ44HGF)
- Live site: [stellar-sentinel-sooty.vercel.app](https://stellar-sentinel-sooty.vercel.app) · [guardian ledger](https://stellar-sentinel-sooty.vercel.app/dashboard.html) · [pitch deck](https://stellar-sentinel-sooty.vercel.app/pitch/)
- Demo video (2 minutes, narrated; script in [`video/script.md`](video/script.md)): [stellar-sentinel-sooty.vercel.app/demo.mp4](https://stellar-sentinel-sooty.vercel.app/demo.mp4)
- Run it: `./scripts/demo.sh` (one command, about 10 minutes, no wallet or secrets needed: it creates throwaway testnet accounts)
- The key transactions from a reference run (29 of the run's transactions, with the `Decision`, `Rescued` and `Slashed` events in [`web/events.json`](web/events.json)): [`evidence.json`](https://github.com/Ashar20/stellar-sentinel/blob/6528b5cdef0bcd9a957ad78bd8728320852873ba/evidence.json)

Sentinel started from ETHGlobal's "Staked Sentinel" idea (a staked guardian that protects a borrower). The market of signed quotes, the per-borrower vault factory, the policy engine and everything here were written for this hackathon, between Dec 14 and Dec 29, 2026; see "Not built" below for the parts of that idea we left out.

## Contracts and proof on testnet

- Sentinel (hub): `CDAARU5X3LHECSJOHY6GOENHTRPKULUG3ROCU2HYHPZIQZHIUYN7PO4R`
- First borrower's vault: `CBRRU5YS42CB7DO7PM4NKU3J6BWHF3SWMUOWA57JQERADYF7HX3M2KVR` · second borrower's vault: `CAQYCYZAXKK6KDSQR2YZP5RZXL4SQHLZB4R4Z2UA4BIHV44Y5S4LR6NE` · vault code hash (not a transaction): `73e10ef0df968dc136f1351757ed941af3e36cd02af281c319b75daed0678994`
- Test price feed (simulated, ours): `CAIRPKV46WLCJSHDOZKSKO5B6WCLS3GSG5CV6T7VHGBDALNS23ABNZXM`
- Guardian rescue (advance, fee, health 1.2113 to 1.5000): [`e52f493f…83d8`](https://stellar.expert/explorer/testnet/tx/e52f493f7550ace123b13df0d8186190ded04e6c67c6dc86d3094f552b2b83d8)
- Slash of the silent guardian (10 USDC to the owner): [`f5ad854f…e397`](https://stellar.expert/explorer/testnet/tx/f5ad854f76a470d1e9675c4682eb9f7741602911bfc843fed9a7553b2d52e397)

## The problem

Borrowers on Blend get liquidated when their collateral falls, usually while nobody is watching.
Blend's liquidation bots work for the pool and for whoever profits from liquidating. A borrower can
repay by hand, but only if they are awake. Sentinel turns the response into a product the borrower
buys: guardians can compete on price, and each one puts money behind showing up.

## How it works

1. **Sentinel gives you your own Blend account.** One Sentinel contract serves many borrowers, and the
   first time you open, it deploys a small vault contract just for you (`contracts/vault`). The vault is
   your borrower in Blend. You deposit and borrow through Sentinel, so Blend sees your vault as the
   borrower, not Sentinel. (Blend's `submit` needs the position owner's signature, so a helper can only act
   for you if a contract is the owner.) Only Sentinel can drive a vault. Blend tracks, health-checks and
   liquidates each vault on its own, so another borrower's loan, price risk or liquidation cannot reach yours.
2. **You set the rules:** trigger health, target health, a cap per rolling 24 hours, a fee.
3. **Guardians quote.** Each guardian stakes USDC and registers an ed25519 quote key. A guardian's
   agent prices cover from recent ETH volatility and signs a quote: premium, bond, advance limit,
   rescue deadline, term, expiry, nonce. Guardians decline positions they do not want.
4. **You buy cover while healthy.** `buy_protection` verifies the signature on-chain, pays the premium
   to the guardian up front and locks the quoted bond from the guardian's stake for this policy.
   A quote works once, only for you, and only against your exact rules (the signature covers their hash).
5. **A rescue fires only below your trigger.** The guardian's policy engine decides whether to act or
   refuse (deterministic rules, below) and records the decision on chain. A rescue repays just enough
   debt to reach the target, never more than your cap: your buffer first (the fee comes from it),
   then a capped advance from the guardian's own funds, which you owe back and repay later.
6. **A guardian who sits out loses the bond.** Anyone can flag a position below the trigger and keep
   flagging while it stays there. If it is still below once the policy's deadline has passed, it was seen
   unhealthy throughout, and a rescue was actually possible, anyone can slash the bond to the owner.

### The policy engine

`agent/policy.py` decides act or refuse from numbers only: health against trigger, the contract's own
`preview_rescue` plan (amount, advance, fee), the guardian's free funds, the bond at risk. It refuses
when the advance exceeds what the guardian can put up, when health is too low for an advance to be
recovered, or when acting loses more than being slashed would. The explanation recorded on chain is
a template filled from the same numbers. No language model is involved in any decision.

## What is real and what is simulated

| Piece | Status |
|---|---|
| Blend position (collateral, borrow, repay) | Real, on the live Blend testnet pool, held by each owner's own vault contract |
| Health factor | Real, computed on-chain from Blend's reserve data, against the simulated price feed below |
| Quotes, premium, bond, advance, rescue, flag, slash | Real transactions, enforced by the contract. Quote signatures are checked on-chain |
| Decisions | Real: the guardian agent's `Decision` events, written by the guardian's own transaction |
| Test tokens | Blend's public testnet faucet, one drop per demo run (the saved reference run was funded from an account that an earlier run had filled from that faucet, because the faucet was down) |
| Collateral price move | Simulated: a price feed we control stands in for a market fall, because a crash cannot be ordered on demand. Sentinel reads the feed in your settings (SEP-40 `lastprice`); it is not wired to a live oracle in this build |
| Quote pricing input | Real public data (CoinGecko 14-day ETH volatility). If the API is unreachable the agent uses a fixed fallback and says so in the quote note |
| Guardians | Three real agent processes with different risk settings, run by one person in the demo (the same machine controls the owner and all three guardians) |

Not built: ENS-style names for guardians, a Hedera/HCS log or HashScan (Soroban events and Stellar
Expert are the audit trail here), x402 paid data or payments, a database or React dashboard (the
[guardian ledger](web/dashboard.html) is a static page over the saved event log), and an AI model
for the explanations (they are templated).

## Run it

Needs the [Stellar CLI](https://developers.stellar.org/docs/tools/cli) 30+, Rust 1.84+ with the
`wasm32v1-none` target (`rustup target add wasm32v1-none`), `curl` and `python3` (3.9+, no packages).

```bash
git clone https://github.com/Ashar20/stellar-sentinel.git && cd stellar-sentinel
./scripts/demo.sh
```

The script builds the contract, creates five throwaway testnet accounts (two owners and three guardians),
takes one drop from Blend's faucet, opens a position, opens a second borrower on the same Sentinel (their own vault; 4000 XLM collateral, 400 USDC borrowed), starts three quote servers, buys the cheapest
quote, drops the test price, lets the winning guardian's keeper rescue (with an advance), has the owner
repay it, then drops the price again and slashes the now-silent guardian after its deadline, and finally closes the position so the shared pool is left as it was found. It prints
an explorer link for every step and saves the contract's events to `evidence/last-events.json`.
Each run deploys a fresh contract. If Blend's faucet is down, the script says so and stops; set `FUNDER_KEY` to a Stellar CLI identity that holds 1000 USDC and 0.5 wETH test tokens to fund the owner from it instead. The same run is saved in
[`evidence/reference-run.txt`](evidence/reference-run.txt) and [`evidence.json`](evidence.json).

Tests: `cargo test` (55 contract tests, mock pool and feed) and
`python3 -m unittest discover -s agent/tests` (22 agent tests, including the RFC 8032 signing vectors).
The Rust and Python sides share test vectors for the quote's address encoding.

## Reference run (hand-checked)

| Step | Result |
|---|---|
| Borrowed 1,000 USDC against 0.5 wETH | health 1.6150 |
| Quotes | aurora 5.48 USDC (bond 20, advance up to 80), basalt 8.07 (bond 30, advance up to 120), cinder declined (trigger under its minimum). Cheapest bought |
| Second borrower on the same Sentinel gets their own vault: 4000 XLM, 400 USDC borrowed; the first borrower tries to take their collateral | health 3.5910; Blend refuses (error 1217) |
| Blend's own records: one position per vault, none under Sentinel | two separate positions, Sentinel holds none |
| Test price: wETH 4,000 → 3,000 | health 1.2113 |
| Policy engine: act. Rescue repaid 192.48 USDC: 118.81 from the buffer, 73.67 advanced by the guardian, fee 1.19 | health 1.5000; second borrower 3.5910 before and after; Blend's record of their position is unchanged |
| Owner repays the advance | 73.67 USDC back to the guardian |
| Test price: wETH → 2,400, guardian silent, flagged and kept flagged, slashed after its 60 s deadline | 10 USDC of its bond to the owner |
| Clean-up: both owners repay their remaining Blend debt (the contract refunds the excess) and withdraw their collateral | positions closed, shared pool left as found |

Hand check at 4,000: collateral 0.5 × 4,000 × 0.85 = 1,700; debt 1,000 ÷ 0.95 = 1,052.6; health 1.615.

## Contract

| Function | Who | What |
|---|---|---|
| `open` | any owner | Register a position and its rules (pool and feed must be the ones fixed at deployment) |
| `deposit_collateral`, `borrow` | owner | Act on Blend through Sentinel; a borrow that leaves health under the trigger is refused |
| `fund_buffer`, `withdraw_buffer`, `repay`, `withdraw_collateral` | owner | Manage the buffer and the position; a collateral withdrawal that breaks the trigger is refused |
| `stake`, `register`, `unstake` | guardian | Stake USDC, register the quote key, take back stake that is not locked as a bond |
| `buy_protection`, `end_policy` | owner, anyone | Buy cover from a signed quote; close an expired policy and unlock the bond |
| `rescue`, `log_decision` | policy guardian | Repay debt below the trigger (buffer, then advance); record a decision |
| `repay_advance` | owner | Pay the guardian back |
| `flag`, `slash` | anyone | Hold an idle guardian to account |
| `health`, `preview_rescue`, `quote_message`, `settings`, `settings_hash`, `state`, `policy`, `stake_of`, `locked_of`, `pubkey_of`, `get_config` | anyone | Read state |

The guardian's advance is pulled with a token allowance the guardian grants the contract, because its
exact size depends on interest accrued in the ledger the transaction lands in.

Source: [`contracts/sentinel/src/lib.rs`](https://github.com/Ashar20/stellar-sentinel/blob/6528b5cdef0bcd9a957ad78bd8728320852873ba/contracts/sentinel/src/lib.rs),
tests: [`contracts/sentinel/src/test.rs`](https://github.com/Ashar20/stellar-sentinel/blob/6528b5cdef0bcd9a957ad78bd8728320852873ba/contracts/sentinel/src/test.rs).
Agent: [`agent/`](https://github.com/Ashar20/stellar-sentinel/tree/6528b5cdef0bcd9a957ad78bd8728320852873ba/agent) (`ed25519.py` signing, `market.py` quotes,
`policy.py` decisions, `keeper.py` watch loop, `chain.py` CLI and message encoding).

## Limits

- Each borrower has their own vault, so Blend liquidates borrowers separately. The vault code that Sentinel deploys is uploaded once and its hash is passed to Sentinel at deployment (it is in `evidence.json`). One thing is still shared: the guardians' stakes. A guardian that is slashed has less to back its other policies, and the contract refuses to lock more bond than a guardian has staked.
- Slashing is conservative on purpose, not exact. A flag only counts while someone keeps seeing the position below the trigger (at least one flag every three quarters of the guardian's deadline); a longer gap starts a new incident with a fresh deadline, and no clock runs while the guardian cannot act (daily cap or funds used up). That protects a guardian from a stale flag, but it also means a slash needs someone to keep flagging during the deadline, which the demo does. The owner cannot withdraw their buffer while a flag is running.
- A Blend liquidation has not been run on testnet. The shared testnet pool uses its own price oracle, so the demo cannot push a position into one. The unit tests show the effect against a mock pool: one vault is liquidated, the other owner's position and health are unchanged and that owner can still be rescued. Creating a vault goes through the deployer only on testnet; the unit tests register the vault directly (a test-only step), so the deploy path is covered by the demo run, not by `cargo test`.
- The price source is the feed fixed at deployment; a quote is signed against each owner's settings. Slash size is a fraction of the bond, not of the loan.
- A guardian's advance is an unsecured loan to the owner until repaid. While it is owed the contract refuses the owner's `borrow`, `withdraw_collateral` and `withdraw_buffer`, but it cannot force repayment; the guardian's policy engine prices that risk, and the contract caps it at the quoted limit.
- Testnet only, not audited.

Who it is for, how a guardian makes money, and what has to be true to scale: [`docs/market.md`](docs/market.md).

## Built with

Soroban SDK 30, Stellar CLI 30.1, Blend v2 (testnet pool, public faucet, and the mock price-feed wasm Blend publishes for testnet), SEP-40 price feeds, ed25519 quote signatures. MIT licensed.
