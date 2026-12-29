# DoraHacks submission draft: Sentinel

Paste each field below. Set the categories by hand (the auto-picker latches onto technical words).
Close: 2026-12-29 20:00 UTC (2026-12-30 01:30 IST). Aim to submit by 2026-12-29 17:00 UTC (22:30 IST).

## Project name
Sentinel

## One-liner
A guardian market that protects your Blend loan from liquidation: buy cover from a signed quote, with the guardian's money on the line.

## Links
- Live site: https://stellar-sentinel-sooty.vercel.app
- Demo video (2 min): https://stellar-sentinel-sooty.vercel.app/demo.mp4
- Guardian ledger (dashboard): https://stellar-sentinel-sooty.vercel.app/dashboard.html
- Pitch deck: https://stellar-sentinel-sooty.vercel.app/pitch/
- Repo: https://github.com/Ashar20/stellar-sentinel
- Contract (Stellar testnet): https://stellar.expert/explorer/testnet/contract/CDAARU5X3LHECSJOHY6GOENHTRPKULUG3ROCU2HYHPZIQZHIUYN7PO4R
- Best single transaction (the rescue, buffer first then the guardian's own advance): https://stellar.expert/explorer/testnet/tx/e52f493f7550ace123b13df0d8186190ded04e6c67c6dc86d3094f552b2b83d8
- Slash of the silent guardian: https://stellar.expert/explorer/testnet/tx/f5ad854f76a470d1e9675c4682eb9f7741602911bfc843fed9a7553b2d52e397
- Video: none (optional)

## Description
Borrowers on Blend get liquidated when collateral falls while they are not watching. Sentinel lets a borrower buy protection. Guardians stake USDC and register a signing key; their agents quote a premium priced from recent volatility. The borrower buys the cheapest signed quote while healthy: the premium is paid up front and the guardian's bond is locked for that policy. If health drops below the borrower's trigger, the guardian repays just enough debt to reach the target, using the borrower's buffer first and then a capped advance from its own funds, which the borrower repays. A guardian that sits out past its deadline loses part of its bond to the borrower, and anyone can trigger that.

How the Stellar stack is used: Sentinel deploys a small vault contract for each borrower, and that vault is the borrower in a live Blend v2 testnet pool, so Blend tracks and liquidates every borrower separately (Blend's `submit` needs the position owner's signature), computes health on-chain from the pool's reserve data, verifies ed25519 quote signatures on-chain with replay protection, and moves USDC for premiums, bonds, rescues and advances. A Python guardian agent (no dependencies) signs quotes, runs a deterministic policy engine that refuses unprofitable or unsafe jobs, logs each decision on chain, and sends the rescue.

What is real and what is simulated (also in the README): the Blend position, health maths, quotes, premium, bond, advance, rescue, flag and slash are real testnet transactions. The collateral price move is simulated with a price feed we control, because a crash cannot be ordered on demand. One person runs the owner and all three guardians in the demo. Not built: x402, Hedera logs, ENS names, an AI model for explanations (they are templated), a database or React dashboard.

## Additional info for judges
- Verify in 2 minutes, no wallet needed: open the contract link above; open `evidence.json` in the repo (29 transactions, each with an explorer link); open the guardian ledger, which sums every contract event into guardian profit and loss.
- Reference run: health 1.6150, then 1.2113 after the simulated price drop, then 1.5000 after the rescue (192.48 USDC repaid: 118.81 from the buffer, 73.67 advanced by the guardian, fee 1.19). Premium 5.48 USDC (volatility plus expected advance loss), bond 20, slash 10 USDC to the owner.
- Replay it yourself: `./scripts/demo.sh` (about 10 minutes, needs Stellar CLI 30+, Rust 1.84+ with the wasm32v1-none target, curl, python3; it uses one drop from Blend's public testnet faucet and throwaway accounts).
- 55 contract tests (`cargo test`) and 30 agent tests (`python3 -m unittest discover -s agent/tests`). MIT licensed. Testnet only, not audited.
- Economics and what is not yet validated (no users or pilots yet): docs/market.md in the repo.
- Blend (blend-capital) provides the lending pool, faucet and the mock price-feed wasm used for the test feed; the idea started from ETHGlobal's "Staked Sentinel" (a staked guardian protecting a borrower); the quote market, the per-borrower vaults, the policy engine and all code were written for this hackathon.

## Team
Ashar20 (GitHub). Add the X handle and any teammates here.
