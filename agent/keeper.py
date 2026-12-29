"""The keeper: watches a position and, when the policy engine says so, rescues it."""
import json
import time

from .chain import S7, ChainError, key_address, send, usdc, view
from .policy import ACT, WAIT, Params, decide

LEDGER = "agent-ledger.jsonl"
LOG_EVERY = 600          # seconds: the same decision for the same owner is put on chain at most this often
ALLOWANCE_MARGIN = 1.005  # interest can grow the advance by a hair between preview and execution


def _latest_ledger() -> int:
    import urllib.request
    req = urllib.request.Request("https://soroban-testnet.stellar.org", method="POST",
        data=b'{"jsonrpc":"2.0","id":1,"method":"getLatestLedger"}', headers={"content-type": "application/json", "user-agent": "sentinel-agent/1"})
    return json.load(urllib.request.urlopen(req, timeout=10))["result"]["sequence"]


def record(path: str, **row):
    row["t"] = int(time.time())
    with open(path, "a") as f:
        f.write(json.dumps(row) + "\n")


def _should_log(path: str, owner: str, code: int, now: float) -> bool:
    """A keeper that polls every 15 s must not write the same decision on chain every time."""
    last = None
    try:
        for line in open(path):
            r = json.loads(line)
            if r.get("owner") == owner and r.get("logged"):
                last = r
    except FileNotFoundError:
        pass
    return last is None or last.get("code") != code or now - last["t"] >= LOG_EVERY


def tick(*, contract, owner, key, token, ledger=LEDGER, params=Params(), echo=print) -> dict:
    me = key_address(key)
    policy = view(contract, key, "policy", owner=owner)
    if not policy or policy["guardian"] != me:
        echo("no active policy for this guardian; nothing to do")
        return dict(action="none")
    settings = view(contract, key, "settings", owner=owner)
    state = view(contract, key, "state", owner=owner)
    hf = int(view(contract, key, "health", owner=owner)) / S7
    trigger = int(settings["trigger_hf"]) / S7
    try:
        p = view(contract, key, "preview_rescue", owner=owner)
        plan = dict(total=usdc(p["total"]), advance=usdc(p["advance"]), fee=usdc(p["fee"]))
    except ChainError:
        plan = None
    free = usdc(view(token, key, "balance", id=me))
    slash_bps = int(view(contract, key, "get_config")["slash_bps"])
    d = decide(hf=hf, trigger=trigger, plan=plan, guardian_free=free, bond=usdc(policy["bond"]),
               slash_bps=slash_bps, params=params)
    echo(f"health {hf:.4f} (trigger {trigger:.4f}) -> {d.name}: {'; '.join(d.reasons)}")
    link = ""
    logged = False
    if d.code != WAIT and _should_log(ledger, owner, d.code, time.time()):
        try:
            send(contract, key, "log_decision", guardian=me, owner=owner, code=d.code, memo=json.dumps(d.memo()))
            logged = True
        except ChainError as e:
            echo(f"could not log the decision: {e}")
    if d.code == ACT:
        approved = bool(plan and plan["advance"] > 0)
        try:
            if approved:
                # The contract pulls the advance with an allowance. Grant the advance plus a hair for
                # interest, never more than the cap the guardian quoted, and take it back afterwards.
                cap = usdc(policy["advance_cap"])
                amount = min(plan["advance"] * ALLOWANCE_MARGIN + 0.01, cap)
                send(token, key, "approve", **{"from": me, "spender": contract,
                     "amount": str(int(amount * S7)), "live_until_ledger": int(_latest_ledger()) + 2000})
            link = send(contract, key, "rescue", owner=owner)
            echo(f"rescue sent {link}")
        finally:
            if approved:
                try:
                    send(token, key, "approve", **{"from": me, "spender": contract, "amount": "0",
                         "live_until_ledger": int(_latest_ledger()) + 1})
                except ChainError as e:
                    echo(f"could not clear the allowance: {e}")
    record(ledger, kind=d.name, owner=owner, code=d.code, logged=logged, hf=hf, plan=plan,
           net_act=d.net_act, link=link, reasons=d.reasons)
    return dict(action=d.name, link=link)


def watch(*, once=False, interval=15, **kw):
    while True:
        try:
            tick(**kw)
        except Exception as e:  # a stale price or RPC hiccup must not kill the keeper
            print("check failed:", e)
            if once:
                raise SystemExit(1)
        if once:
            return
        time.sleep(interval)


def summary(path: str = LEDGER) -> dict:
    """Profit and loss from the local ledger of what the keeper did."""
    acts = refused = 0
    fees = advances = 0.0
    try:
        for line in open(path):
            r = json.loads(line)
            if r["kind"] == "act":
                acts += 1
                if r.get("plan"):
                    fees += r["plan"]["fee"]
                    advances += r["plan"]["advance"]
            elif r["kind"].startswith("refuse"):
                refused += 1
    except FileNotFoundError:
        pass
    return dict(rescues=acts, refused=refused, fees_earned=round(fees, 4), advances_made=round(advances, 4))
