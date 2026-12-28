# Who this is for, and why a guardian would run it

Honest status: Sentinel is a testnet prototype. There are no users, pilots or letters of intent. This
page says who it is for, what the guardian's economics look like using the numbers the code uses, and
what has to be true before it scales.

## The customer

A Blend borrower who holds volatile collateral and cannot watch it all day: a small DAO treasury, a
yield farmer who borrows against wETH or wBTC, a retail user on a different timezone from the market.
Today their options are to over-collateralise (idle capital), watch alerts and repay by hand, or accept
Blend's liquidation penalty. Sentinel adds a fourth: pay a small premium for someone with money at
stake to act in time, inside limits the borrower set.

## The guardian

A guardian earns two things per policy: the **premium**, paid up front, and a **fee** (basis points of
what a rescue repays from the buffer). It risks two things: the **bond** (slashed if it sits out past
its deadline) and the **advance** (its own USDC lent to the owner during a rescue, which the owner
owes back).

The agent prices cover in `agent/market.py`:

    premium = daily_volatility x sqrt(term in days) x coverage x k  +  advance_limit x default_risk

- the first part is the chance a rescue is needed (recent ETH volatility from CoinGecko, with a fixed
  fallback), scaled by the guardian's appetite `k`;
- the second part is the expected loss on the advance if the owner never repays: the same 5% default
  risk the keeper's policy engine assumes when it decides to act (`agent/policy.py`).

The contract limits the downside. A guardian's advance is capped by the quote it signed. While an
advance is owed the contract refuses the owner's `borrow`, `withdraw_collateral` and `withdraw_buffer`
(so the owner cannot pull the collateral back out and walk away), and the guardian's bond is only at
risk if it fails to act, not if the owner fails to repay. The owner's debt to the guardian is still an
unsecured claim: the contract cannot force repayment. That is the main economic risk and is priced in
the second term above.

Break-even for one policy, with the demo's own quote shapes (advance limit 80, 5% default risk): the
premium must exceed about 4 USDC of expected advance loss plus transaction costs, and the volatility
part pays for being on call. Guardians that price too low lose money to borrowers who default; guardians
that price too high lose quotes to others. That is the market.

## What has to be true to scale (not built)

1. **Pooled guardian capital.** Today each guardian stakes its own USDC. A vault that several guardians
   or LPs fund would let one borrower's advance come from a bigger pool.
2. **Secured advances.** Make the advance a lien on the owner's buffer and collateral so it is repaid
   from them first, instead of relying on the owner calling `repay_advance`.
3. **Isolated positions per borrower.** One contract now serves many borrowers with a ledger of each
   owner's share and charges any Blend liquidation to the weakest owners first, but Blend still sees one
   combined position and would liquidate it together. A factory that gives each borrower their own
   position (and a shared guardian-stake vault) would remove that.
4. **A live oracle.** Point `feed` at Reflector (a settings change); the demo uses a feed we control to
   stage a price fall.
5. **Demand.** Talk to Blend borrowers and pool operators, and measure how often liquidations
   happen to users who were not at the screen. None of this has been done.
