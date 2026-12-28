#!/usr/bin/env python3
"""Sentinel guardian bot: watches one owner's position and calls `rescue` the moment health
falls below the owner's trigger. Uses only the Stellar CLI and the Python standard library.

  ./scripts/guardian_bot.py --contract C... --owner G... --key <stellar key name> [--once] [--interval 15]

The key must belong to the guardian the owner assigned. Without --once it keeps polling until stopped.
"""
import argparse, json, re, subprocess, sys, time

def cli(args, send=True):
    cmd = ["stellar", "contract", "invoke", "--network", "testnet"] + args
    r = subprocess.run(cmd, capture_output=True, text=True)
    return r.returncode, r.stdout, r.stderr

def view(a, fn, *extra):
    rc, out, err = cli(["--id", a.contract, "--source", a.key, "--send", "no", "--", fn, "--owner", a.owner, *extra])
    if rc != 0:
        lines = [l for l in err.splitlines() if l.strip() and "dotenv" not in l and not l.startswith(("  +", "⚠"))]
        raise RuntimeError(lines[-1] if lines else "call failed")
    return json.loads(out.strip().splitlines()[-1])

def main():
    p = argparse.ArgumentParser()
    p.add_argument("--contract", required=True)
    p.add_argument("--owner", required=True)
    p.add_argument("--key", required=True, help="stellar CLI key name of the guardian")
    p.add_argument("--interval", type=int, default=15)
    p.add_argument("--once", action="store_true", help="check once and exit")
    a = p.parse_args()

    me = subprocess.run(["stellar", "keys", "address", a.key], capture_output=True, text=True).stdout.strip()
    print(f"guardian {me} watching {a.owner} on {a.contract}")
    while True:
        try:
            trigger = int(view(a, "settings")["trigger_hf"])
            guardian = view(a, "state")["guardian"]
            if guardian != me:
                print("this key is not the assigned guardian; nothing to do")
            else:
                hf = int(view(a, "health"))
                print(f"health {hf/1e7:.4f} (trigger {trigger/1e7:.4f})")
                if hf < trigger:
                    rc, out, err = cli(["--id", a.contract, "--source", a.key, "--", "rescue", "--owner", a.owner])
                    m = re.search(r"https://stellar\.expert\S+", out + err)
                    msg = "rescue sent" if rc == 0 else "rescue failed: " + (err.strip().splitlines() or ["?"])[-1]
                    print(msg, m.group(0) if m else "")
        except Exception as e:  # a stale price or RPC hiccup must not kill the bot
            print("check failed:", e, file=sys.stderr)
        if a.once:
            return
        time.sleep(a.interval)

if __name__ == "__main__":
    main()
