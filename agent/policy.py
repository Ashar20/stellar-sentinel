"""The guardian's policy engine: deterministic rules decide whether to act. No model is involved;
the explanation is built from the same numbers the rule used."""
from dataclasses import dataclass, field

WAIT, ACT, REFUSE_COST, REFUSE_UNSAFE, REFUSE_FUNDS = 0, 1, 2, 3, 4
NAMES = {WAIT: "wait", ACT: "act", REFUSE_COST: "refuse:unprofitable", REFUSE_UNSAFE: "refuse:unsafe",
         REFUSE_FUNDS: "refuse:cannot-fund"}


@dataclass
class Params:
    tx_cost: float = 0.05        # USDC-equivalent cost of sending one transaction
    default_risk: float = 0.05   # chance the owner never repays an advance
    min_safe_hf: float = 1.05    # below this health an advance is much more likely to be lost
    unsafe_risk: float = 0.50    # chance the advance is lost when health is below min_safe_hf


@dataclass
class Decision:
    code: int
    reasons: list = field(default_factory=list)
    net_act: float = 0.0
    net_refuse: float = 0.0

    @property
    def name(self):
        return NAMES[self.code]

    def memo(self) -> str:
        text = f"{self.name}: " + "; ".join(self.reasons)
        return text[:200]


def decide(*, hf, trigger, plan, guardian_free, bond, slash_bps, params: Params = Params()) -> Decision:
    """hf, trigger: health factors (1.0 = liquidation). plan: dict(total, advance, fee) in USDC, or
    None when the contract says nothing can be repaid. guardian_free: USDC the guardian can advance."""
    if hf >= trigger:
        return Decision(WAIT, [f"healthy: health {hf:.3f} >= trigger {trigger:.3f}"])
    if plan is None:
        return Decision(WAIT, ["no rescue possible now (cap, buffer and advance room are used up)"])

    slash = bond * slash_bps / 10_000
    advance, fee = plan["advance"], plan["fee"]
    unsafe = hf < params.min_safe_hf
    risk = params.unsafe_risk if unsafe else params.default_risk
    cost = params.tx_cost + advance * risk
    net_act = fee - cost
    net_refuse = -slash  # a guardian that does nothing is flagged and then slashed
    d = Decision(ACT, [], net_act, net_refuse)

    if advance > guardian_free:
        d.code = REFUSE_FUNDS
        d.reasons.append(f"advance {advance:.2f} exceeds the {guardian_free:.2f} USDC I can put up")
        return d
    if net_act < net_refuse:
        # One comparison decides: refusing costs the slash, acting costs the expected loss on the advance.
        d.code = REFUSE_UNSAFE if unsafe else REFUSE_COST
        why = (f"health {hf:.3f} is under {params.min_safe_hf:.2f}, so the {advance:.2f} advance is likely lost; "
               if unsafe else "")
        d.reasons.append(f"{why}acting nets {net_act:.2f} but being slashed costs {slash:.2f}: refusing is cheaper")
        return d
    d.reasons.append(
        f"health {hf:.3f} < trigger {trigger:.3f}; repay {plan['total']:.2f} "
        f"(advance {advance:.2f}); fee {fee:.2f} vs cost {cost:.2f}; refusing would risk a {slash:.2f} slash"
    )
    return d
