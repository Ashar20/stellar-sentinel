"""python3 -m agent <command>

  keygen   --out FILE                      make a quote key (prints the public key to register on-chain)
  serve    --profile P --guardian-key K --seed-file F --contract C --port N
  buy      --contract C --owner-key K --guardians URL,URL,... [--term S] [--need-advance USDC]
  keeper   --contract C --owner G... --key K --token T [--once] [--interval S]
  ledger                                   profit and loss from the keeper's local ledger
"""
import argparse
import json
import os
import secrets
import sys

from . import ed25519, keeper, market
from .chain import S7, ChainError, key_address, send, view, usdc


def main():
    ap = argparse.ArgumentParser(prog="agent")
    sub = ap.add_subparsers(dest="cmd", required=True)

    k = sub.add_parser("keygen"); k.add_argument("--out", required=True)

    s = sub.add_parser("serve")
    s.add_argument("--profile", required=True, choices=sorted(market.PROFILES))
    s.add_argument("--guardian-key", required=True); s.add_argument("--seed-file", required=True)
    s.add_argument("--contract", required=True); s.add_argument("--port", type=int, required=True)

    b = sub.add_parser("buy")
    b.add_argument("--contract", required=True); b.add_argument("--owner-key", required=True)
    b.add_argument("--guardians", required=True); b.add_argument("--term", type=int, default=3600)
    b.add_argument("--need-advance", type=float, default=0)

    w = sub.add_parser("keeper")
    w.add_argument("--contract", required=True); w.add_argument("--owner", required=True)
    w.add_argument("--key", required=True); w.add_argument("--token", required=True)
    w.add_argument("--once", action="store_true"); w.add_argument("--interval", type=int, default=15)
    w.add_argument("--ledger", default=keeper.LEDGER)

    l = sub.add_parser("ledger"); l.add_argument("--ledger", default=keeper.LEDGER)
    a = ap.parse_args()

    if a.cmd == "keygen":
        seed = secrets.token_bytes(32)
        fd = os.open(a.out, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            f.write(seed.hex())
        print(ed25519.public_key(seed).hex())
    elif a.cmd == "serve":
        seed = bytes.fromhex(open(a.seed_file).read().strip())
        market.serve(name=a.profile, guardian_key=a.guardian_key, seed=seed, contract=a.contract, port=a.port)
    elif a.cmd == "buy":
        owner = key_address(a.owner_key)
        quotes = market.fetch_quotes(a.guardians.split(","), owner, a.term)
        print(f"{'guardian':<14}{'premium':>9}{'bond':>7}{'advance':>9}{'deadline':>10}  note")
        for q in quotes:
            if q.get("ok"):
                x = q["quote"]
                print(f"{q['guardian'][:6]}…{q['guardian'][-4:]:<6}{usdc(x['premium']):>9.2f}{usdc(x['bond']):>7.0f}"
                      f"{usdc(x['advance_cap']):>9.0f}{x['deadline_secs']:>9}s  {q['note']}")
            else:
                print(f"{q.get('guardian', q['url'])[:6]}…{'':<8} declined: {q['reason']}")
        best = market.pick(quotes, need_advance=int(a.need_advance * S7))
        if not best:
            sys.exit("no acceptable quote")
        x = best["quote"]
        print(f"buying from {best['guardian'][:6]}…{best['guardian'][-4:]} for {usdc(x['premium']):.2f} USDC")
        print("   tx:", send(a.contract, a.owner_key, "buy_protection", owner=owner, quote=x, signature=best["signature"]))
    elif a.cmd == "keeper":
        keeper.watch(contract=a.contract, owner=a.owner, key=a.key, token=a.token, once=a.once,
                     interval=a.interval, ledger=a.ledger)
    elif a.cmd == "ledger":
        print(json.dumps(keeper.summary(a.ledger), indent=2))


if __name__ == "__main__":
    try:
        main()
    except ChainError as e:
        sys.exit(f"error: {e}")
