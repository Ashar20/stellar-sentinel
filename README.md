# Sentinel

**A guardian market that protects your Blend loan from liquidation. Buy cover from a signed quote, with the guardian's money on the line.**

- Contract (testnet): [`CDXT4ZMFHAX256D5UIQKPLN2VXSVDCWCPS7DQ7GORXQR5N2OERNXWBVO`](https://stellar.expert/explorer/testnet/contract/CDXT4ZMFHAX256D5UIQKPLN2VXSVDCWCPS7DQ7GORXQR5N2OERNXWBVO)
- Lending pool it protects: Blend testnet pool [`CCEBVDYM…HGF`](https://stellar.expert/explorer/testnet/contract/CCEBVDYM32YNYCVNRXQKDFFPISJJCV557CDZEIRBEE4NCV4KHPQ44HGF)
- Live site: [stellar-sentinel-sooty.vercel.app](https://stellar-sentinel-sooty.vercel.app) · [guardian ledger](https://stellar-sentinel-sooty.vercel.app/dashboard.html) · [pitch deck](https://stellar-sentinel-sooty.vercel.app/pitch/)
- Run it: `./scripts/demo.sh` (one command, about 10 minutes, no wallet or secrets needed: it creates throwaway testnet accounts)
- The key transactions from a reference run (27 of the run's transactions, with the `Decision`, `Rescued` and `Slashed` events in [`web/events.json`](web/events.json)): [`evidence.json`](https://github.com/Ashar20/stellar-sentinel/blob/260b2343ce48ce6cd9ab601c857f63d9f3c82681/evidence.json)

## The problem

Borrowers on Blend get liquidated when their collateral falls, usually while nobody is watching.
Blend's liquidation bots work for the pool and for whoever profits from liquidating. A borrower can
repay by hand, but only if they are awake. Sentinel turns the response into a product the borrower
buys: guardians can compete on price, and each one puts money behind showing up.

## How it works

1. **Sentinel holds your position.** One Sentinel contract serves many borrowers. You deposit and borrow
   through it, so the Blend pool sees Sentinel as the borrower. (Blend's `submit` needs the position
   owner's signature, so a helper can only act for you if the contract itself is the owner.) Blend sees
   one combined position, so the contract keeps a ledger of each owner's share (collateral and debt in
   pool tokens) from the change each request makes. Health, rescues, caps and limits use that share,
   never the total, and a request that would take more than an owner's share is rejected.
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
6. **A guardian who sits out loses the bond.** Anyone can flag a position below the trigger. If it is
   still below once the policy's deadline has passed, and a rescue was actually possible, anyone can
   slash the bond to the owner.

### The policy engine

`agent/policy.py` decides act or refuse from numbers only: health against trigger, the contract's own
`preview_rescue` plan (amount, advance, fee), the guardian's free funds, the bond at risk. It refuses
when the advance exceeds what the guardian can put up, when health is too low for an advance to be
recovered, or when acting loses more than being slashed would. The explanation recorded on chain is
a template filled from the same numbers. No language model is involved in any decision.

## What is real and what is simulated

| Piece | Status |
|---|---|
| Blend position (collateral, borrow, repay) | Real, on the live Blend testnet pool, held by the Sentinel contract |
| Health factor | Real, computed on-chain from Blend's reserve data, against the simulated price feed below |
| Quotes, premium, bond, advance, rescue, flag, slash | Real transactions, enforced by the contract. Quote signatures are checked on-chain |
| Decisions | Real: the guardian agent's `Decision` events, written by the guardian's own transaction |
| Test tokens | Blend's public testnet faucet, one drop per demo run |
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

The script builds the contract, creates four throwaway testnet accounts (owner and three guardians),
takes one drop from Blend's faucet, opens a position, opens a second borrower on the same contract (4000 XLM collateral, 400 USDC borrowed), starts three quote servers, buys the cheapest
quote, drops the test price, lets the winning guardian's keeper rescue (with an advance), has the owner
repay it, then drops the price again and slashes the now-silent guardian after its deadline, and finally closes the position so the shared pool is left as it was found. It prints
an explorer link for every step and saves the contract's events to `evidence/last-events.json`.
Each run deploys a fresh contract. If Blend's faucet is down, the same run is saved in
[`evidence/reference-run.txt`](evidence/reference-run.txt) and [`evidence.json`](evidence.json).

Tests: `cargo test` (50 contract tests, mock pool and feed) and
`python3 -m unittest discover -s agent/tests` (22 agent tests, including the RFC 8032 signing vectors).
The Rust and Python sides share test vectors for the quote's address encoding.

## Reference run (hand-checked)

| Step | Result |
|---|---|
| Borrowed 1,000 USDC against 0.5 wETH | health 1.6150 |
| Quotes | aurora 5.48 USDC (bond 20, advance up to 80), basalt 8.08 (bond 30, advance up to 120), cinder declined (trigger under its minimum). Cheapest bought |
| Second borrower on the same contract: 4000 XLM, 400 USDC borrowed; tries to take the first borrower's collateral | health 3.5910; refused with `NotYours` |
| Ledger check: the owner-by-owner ledger vs Blend's own record of the contract's position | adds up: yes |
| Test price: wETH 4,000 → 3,000 | health 1.2113 |
| Policy engine: act. Rescue repaid 192.49 USDC: 118.81 from the buffer, 73.67 advanced by the guardian, fee 1.19 | health 1.5000; second borrower still 3.5910 |
| Owner repays the advance | 73.67 USDC back to the guardian |
| Test price: wETH → 2,400, guardian silent, flagged, slashed after its 60 s deadline | 10 USDC of its bond to the owner |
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

Source: [`contracts/sentinel/src/lib.rs`](https://github.com/Ashar20/stellar-sentinel/blob/260b2343ce48ce6cd9ab601c857f63d9f3c82681/contracts/sentinel/src/lib.rs),
tests: [`contracts/sentinel/src/test.rs`](https://github.com/Ashar20/stellar-sentinel/blob/260b2343ce48ce6cd9ab601c857f63d9f3c82681/contracts/sentinel/src/test.rs).
Agent: [`agent/`](https://github.com/Ashar20/stellar-sentinel/tree/260b2343ce48ce6cd9ab601c857f63d9f3c82681/agent) (`ed25519.py` signing, `market.py` quotes,
`policy.py` decisions, `keeper.py` watch loop, `chain.py` CLI and message encoding).

## Limits

- Borrowers on one contract share one Blend position, and Blend liquidates it as one. The contract cannot stop that, and it cannot turn one owner's collateral into the debt asset to pay that owner's debt. What it does: every call first compares its owner-by-owner ledger with what Blend holds for it, and if Blend took collateral or cleared debt, the ledger is corrected before anything else runs. Collateral taken from a reserve is charged to the weakest owners holding that reserve first, so a healthier owner loses that asset only once the weaker ones have none left. Debt cleared is credited in proportion to the collateral value each owner lost. A price fall past every guardian's reach can therefore still cost owners who hold the same collateral as the weakest one. Full isolation needs one Blend position per borrower (a factory), which is listed under next steps.
- The liquidation path is tested only against the mock pool (6 unit tests: weakest owner first, spill to the next owner, ledger adds up to the pool, calls catch up first, no change when nothing happened). The shared testnet pool uses its own price oracle, so the demo cannot push it into a real liquidation. The demo does check on testnet that the ledger adds up to Blend's own record of the position. One contract serves at most 32 owners, because the ledger is brought in line by walking them.
- The price source is the feed fixed at deployment; a quote is signed against each owner's settings. Slash size is a fraction of the bond, not of the loan.
- A guardian's advance is an unsecured loan to the owner until repaid. While it is owed the contract refuses the owner's `borrow`, `withdraw_collateral` and `withdraw_buffer`, but it cannot force repayment; the guardian's policy engine prices that risk, and the contract caps it at the quoted limit.
- Testnet only, not audited.

Who it is for, how a guardian makes money, and what has to be true to scale: [`docs/market.md`](docs/market.md).

## Built with

Soroban SDK 30, Stellar CLI 30.1, Blend v2 (testnet pool, public faucet, and the mock price-feed wasm Blend publishes for testnet), SEP-40 price feeds, ed25519 quote signatures. MIT licensed.
