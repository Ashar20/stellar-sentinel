# Sentinel

**A staked guardian that saves your Blend loan from liquidation, inside rules you set.**

- Contract (testnet): [`CBRMYRAD25J6PVFAMBDY56ENBTUJ5M4UHQT4YH2Q2D4YDARYPOW257MO`](https://stellar.expert/explorer/testnet/contract/CBRMYRAD25J6PVFAMBDY56ENBTUJ5M4UHQT4YH2Q2D4YDARYPOW257MO)
- Lending pool it protects: Blend testnet pool [`CCEBVDYM…HGF`](https://stellar.expert/explorer/testnet/contract/CCEBVDYM32YNYCVNRXQKDFFPISJJCV557CDZEIRBEE4NCV4KHPQ44HGF)
- Live site: [stellar-sentinel-sooty.vercel.app](https://stellar-sentinel-sooty.vercel.app) (interactive rescue model and every transaction)
- Pitch deck: [/pitch](https://stellar-sentinel-sooty.vercel.app/pitch/)
- Run it: `./scripts/demo.sh` (one command, about 3 minutes, no wallet needed)
- Every transaction from a reference run: [`evidence.json`](https://github.com/Ashar20/stellar-sentinel/blob/9f8747440cc580d55600ba51f247f7947fc497e4/evidence.json)

## The problem

Borrowers on Blend get liquidated when their collateral falls, usually while nobody is watching.
Blend's liquidation bots work for the pool and for whoever profits from liquidating. A borrower can
repay by hand, but only if they are awake and watching. Sentinel makes that response automatic,
bounded by rules the borrower sets, and puts a guardian's stake behind showing up.

## How it works

1. **Sentinel holds your position.** One Sentinel contract serves one borrower (deploy one per
   borrower; the constructor takes the owner). You deposit and borrow through the Sentinel contract, so the Blend
   pool sees Sentinel as the borrower. (Blend's `submit` needs the position owner's signature, so a
   helper can only act for you if the contract itself is the owner.)
2. **You set the rules:** a trigger health factor, a target health factor, a daily spending cap and a
   guardian fee.
3. **You fund a rescue buffer** and choose a guardian who has put up a stake and agreed to watch you. The guardian accepts a hash of your exact rules (pool, feed, caps, fee), so
   you cannot change them afterwards without their consent.
4. **A rescue only fires below your trigger.** The guardian repays just enough debt from your buffer to
   reach the target, never more than your cap in any rolling 24 hours, and earns the fee. Health is computed on-chain from
   the pool's own reserve data.
5. **A guardian who sits out is slashed.** Anyone can flag a position that is below the trigger. If it
   is still below after a grace period and a rescue was actually possible (cap left and buffer
   available), anyone can slash part of the guardian's stake to the owner, at most once a day.

## What is real and what is simulated

| Piece | Status |
|---|---|
| Blend position (collateral, borrow, repay) | Real, on the live Blend testnet pool, held by the Sentinel contract |
| Health factor | Real, computed on-chain from Blend's reserve data |
| Rescue, daily cap, guardian fee | Real transactions, enforced by the contract |
| Guardian stake, flag, slash | Real transactions, enforced by the contract |
| Test tokens | Blend's public testnet faucet |
| Collateral price move | Simulated: a price feed we control stands in for a market fall, because a real crash cannot be ordered on demand. Sentinel reads the feed you configure (SEP-40 `lastprice`); Sentinel is not wired to a live market oracle in this build: pointing `feed` at Reflector is a settings change, not something we ran. |
| Guardian | A real bot ([`scripts/guardian_bot.py`](scripts/guardian_bot.py)) watches health and sends the rescue. In the demo one person controls both the owner and guardian accounts. |

## Run it

Needs the [Stellar CLI](https://developers.stellar.org/docs/tools/cli) 30+, Rust 1.84+ with the
`wasm32v1-none` target (`rustup target add wasm32v1-none`), `curl` and `python3`.

```bash
git clone https://github.com/Ashar20/stellar-sentinel.git && cd stellar-sentinel
./scripts/demo.sh
```

The script builds the contract, creates two throwaway testnet accounts, takes one drop from Blend's
testnet faucet, opens a position, drops the test price, runs the guardian bot (a rescue), then runs a missed rescue and a
slash. It prints an explorer link for every step. Each run deploys a fresh contract, so IDs differ
from the reference run below. If Blend's faucet is down, the same run is saved in
[`evidence/reference-run.txt`](evidence/reference-run.txt) and [`evidence.json`](evidence.json).
Unit tests: `cargo test` (26 tests, mock pool and feed).

## Reference run (hand-checked)

| Step | Health factor |
|---|---|
| Borrowed 1,000 USDC against 0.5 wETH | 1.6150 |
| Test price: wETH 4,000 → 3,000 | 1.2113 |
| After guardian rescue (repaid 192.50 USDC, fee 1.92 USDC) | 1.5000 |
| Test price: wETH → 2,400, guardian idle, flagged, slashed after 60 s | 1.2000, 10 USDC to owner |

Hand check at 4,000: collateral 0.5 × 4,000 × 0.85 = 1,700; debt 1,000 ÷ 0.95 = 1,052.6; health 1.615.

## Contract

| Function | Who | What |
|---|---|---|
| `open` | owner | Register a position and its rules |
| `deposit_collateral`, `borrow` | owner | Act on Blend through Sentinel; a borrow that leaves health under the trigger is refused |
| `fund_buffer`, `set_guardian`, `clear_guardian` | owner | Money guardians may use; who may use it |
| `repay`, `withdraw_buffer`, `withdraw_collateral` | owner | Take money back out; a collateral withdrawal that breaks the trigger is refused |
| `stake`, `accept`, `resign`, `unstake` | guardian | Stake behind a guardian address, agree to one owner's exact settings, step down (not while flagged), take stake back when no owner relies on it |
| `rescue` | guardian | Repay debt when below the trigger, within the target, cap and buffer |
| `flag`, `slash` | anyone | Hold an idle guardian to account |
| `health`, `settings`, `settings_hash`, `state`, `stake_of` | anyone | Read state |

Source: [`contracts/sentinel/src/lib.rs`](https://github.com/Ashar20/stellar-sentinel/blob/9f8747440cc580d55600ba51f247f7947fc497e4/contracts/sentinel/src/lib.rs). Tests with a mock pool and feed:
[`contracts/sentinel/src/test.rs`](https://github.com/Ashar20/stellar-sentinel/blob/9f8747440cc580d55600ba51f247f7947fc497e4/contracts/sentinel/src/test.rs) (26 tests).

## Limits

- One borrower per contract. Sharing one pool position between several owners would let one borrow against another's collateral, so the contract refuses any other owner.
- The price source is whatever feed the owner configures, which the guardian reviews before accepting. Slash size is a fraction of the stake, not of the loan.
- Testnet only, not audited.

## Built with

Soroban SDK 30, Stellar CLI 30.1, Blend v2 (testnet pool, public faucet, and the mock price-feed wasm Blend publishes for testnet), SEP-40 price feeds. MIT licensed.
