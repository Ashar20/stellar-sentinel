# Sentinel demo video: script

Each numbered line is one voice line. Screen shows the live pitch deck slide (or the live dashboard).

1. [slide 1 title] Sentinel. A guardian market that protects your Blend loan from liquidation, built on Stellar.
2. [slide 2 problem] A price move can push a Blend loan to liquidation while you sleep. Liquidation bots protect the pool. Nobody protects the borrower.
3. [slide 3 why hard] Blend only lets the loan's owner act, so a helper can't repay for you without holding your keys.
4. [slide 4 how] Sentinel fixes that. When you open, it deploys a small vault contract just for you. That vault is your borrower in Blend, and only Sentinel can drive it.
5. [slide 5 market] Guardians stake USDC and sign quotes: a premium, a bond, an advance limit and a rescue deadline. The contract checks each signature on chain, and you buy cover from the cheapest.
6. [slide 6 product] If your health falls below your trigger, the guardian repays your debt. First from your own buffer, then from its own money, up to the quoted limit. You set the rules, and the contract enforces them.
7. [slide 7 slash] A guardian that stays silent past its deadline loses its bond to you. Anyone can flag the position and keep it flagged, and anyone can slash.
8. [slide 8 proof] This is a real run on Stellar testnet. Health falls to one point two one, the guardian rescues it back to one point five, and the silent guardian is slashed ten USDC.
9. [dashboard] Every quote, payment and decision is a contract event, summed into a public guardian ledger.
10. [slide 9 honest] What is simulated: the price move, from a feed we control, and one person runs all three guardians. Nothing has been liquidated on testnet, and the tests show vault isolation against a mock pool.
11. [slide 10 end] Everything is open source. Run the demo with one command. Sentinel: someone on your side before the liquidation.
