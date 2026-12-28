#!/usr/bin/env python3
"""Turn the demo's transaction log and the contract's events into evidence/last-run.json
(same shape the site reads). Called by demo.sh; reads its inputs from environment variables."""
import json, os

E = os.environ
rows = [l.rstrip("\n").split("\t") for l in open(E["TXLOG"]) if l.strip()]
steps = [dict(step=r[0], tx=r[1], **({"simulated": True} if len(r) > 2 and r[2] == "sim" else {})) for r in rows]
events = json.load(open("evidence/last-events.json"))
by = lambda n: [e["params"] for e in events if e.get("event_name") == n]
usdc = lambda x: f"{int(x) / 1e7:.7f}"
rescued, slashed = (by("Rescued") or [{}])[-1], (by("Slashed") or [{}])[-1]
bought = (by("PolicyBought") or [{}])[-1]
cut = next(i for i, s in enumerate(steps) if s["step"].startswith("test feed price drop (wETH -> 2400)"))
out = {
    "network": "Stellar testnet",
    "contracts": {"sentinel": E["SENT"], "blend_pool": E["POOL"], "test_price_feed": E["FEED"], "vault_of_owner": E["VA"], "vault_of_second_owner": E["VB"], "vault_code_hash": E["VAULT_HASH"]},
    "accounts": {"owner": E["OWNER"], "second_owner": E["SECOND"], "winning_guardian": E["WIN"]},
    "second_owner_health": {"before_first_rescue": E["HB0"], "after_first_rescue": E["HB1"]},
    "run_1_rescue": {
        "health_before_drop": E["H0"], "health_after_drop": E["H1"], "health_after_rescue": E["H2"],
        "premium_usdc": usdc(bought.get("premium", 0)), "bond_usdc": usdc(bought.get("bond", 0)),
        "repaid_usdc": usdc(rescued.get("repaid", 0)), "advanced_usdc": usdc(rescued.get("advanced", 0)),
        "guardian_fee_usdc": usdc(rescued.get("fee", 0)),
        "steps": steps[:cut],
    },
    "run_2_slash": {"slashed_usdc": usdc(slashed.get("amount", 0)), "steps": steps[cut:]},
    "decisions": [{"code": d["code"], "memo": d["memo"]} for d in by("Decision")],
    "transcript": "evidence/reference-run.txt",
    "explorer_base": "https://stellar.expert/explorer/testnet/tx/",
}
json.dump(out, open("evidence/last-run.json", "w"), indent=2)
print("   run record saved to evidence/last-run.json")

# the static site reads these two files
import shutil
shutil.copy("evidence/last-events.json", "web/events.json")
shutil.copy("evidence/last-run.json", "web/evidence.json")
shutil.copy("evidence/last-run.json", "evidence.json")
print("   copied to web/events.json, web/evidence.json and evidence.json")
