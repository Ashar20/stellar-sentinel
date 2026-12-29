"""Talking to the chain: the Stellar CLI for calls, plus the byte layout guardians sign."""
import base64
import hashlib
import json
import re
import struct
import subprocess
import time

NET = "testnet"
S7 = 10_000_000


class ChainError(RuntimeError):
    pass


# ---- addresses and the quote message (must match `quote_message` in the contract) ----------

def _strkey_payload(addr: str) -> tuple[int, bytes]:
    raw = base64.b32decode(addr)
    return raw[0], raw[1:33]


def address_xdr(addr: str) -> bytes:
    """XDR of an `Address` value (ScVal::Address), as the contract's `to_xdr` produces."""
    version, key = _strkey_payload(addr)
    if version == 6 << 3:  # G...: account, ed25519 key
        return struct.pack(">III", 18, 0, 0) + key
    if version == 2 << 3:  # C...: contract
        return struct.pack(">II", 18, 1) + key
    raise ValueError("unsupported address " + addr)


TESTNET_PASSPHRASE = "Test SDF Network ; September 2015"


def network_id(passphrase: str = TESTNET_PASSPHRASE) -> bytes:
    return hashlib.sha256(passphrase.encode()).digest()


def quote_message(contract: str, owner: str, quote: dict, settings_hash: bytes,
                  net_id: bytes = None) -> bytes:
    m = b"SNTL-QUOTE-2" + (net_id or network_id())
    m += address_xdr(contract) + address_xdr(owner) + address_xdr(quote["guardian"])
    m += settings_hash
    for k in ("premium", "bond", "advance_cap"):
        m += int(quote[k]).to_bytes(16, "big", signed=True)
    for k in ("deadline_secs", "term_secs", "expiry", "nonce"):
        m += int(quote[k]).to_bytes(8, "big")
    return m


# ---- the Stellar CLI ----------------------------------------------------------------------

def _noise(line: str) -> bool:
    return (not line.strip()) or "dotenv" in line or line.startswith(("  +", "⚠", "ℹ", "🌎"))


def cli(args: list[str]) -> tuple[int, str, str]:
    cmd = ["stellar", "contract", "invoke", "--network", NET] + args
    r = subprocess.run(cmd, capture_output=True, text=True)
    return r.returncode, r.stdout, r.stderr


ARCHIVED = ("archived", "restore", "entryarchived")


def _needs_restore(err: str) -> bool:
    low = err.lower()
    return any(t in low for t in ARCHIVED)


def restore(contract: str, source: str) -> bool:
    """Bring an archived contract instance and code back (Soroban archives entries whose TTL ran out)."""
    r = subprocess.run(["stellar", "contract", "restore", "--id", contract, "--source-account", source,
                        "--network", NET, "--durability", "persistent"], capture_output=True, text=True)
    return r.returncode == 0


def view(contract: str, source: str, fn: str, **kw):
    """Read-only call; returns parsed JSON. If the contract's state was archived, restore it once and retry."""
    args = ["--id", contract, "--source", source, "--send", "no", "--", fn]
    for k, v in kw.items():
        args += [f"--{k}", v if isinstance(v, str) else json.dumps(v)]
    rc, out, err = cli(args)
    if rc != 0 and _needs_restore(err) and restore(contract, source):
        rc, out, err = cli(args)
    if rc != 0:
        lines = [l for l in err.splitlines() if not _noise(l)]
        raise ChainError(lines[-1] if lines else "call failed")
    lines = [l for l in out.splitlines() if l.strip()]
    return json.loads(lines[-1])


def send(contract: str, source: str, fn: str, **kw) -> str:
    """Send a transaction; returns the explorer link (or '')."""
    args = ["--id", contract, "--source", source, "--", fn]
    for k, v in kw.items():
        args += [f"--{k}", v if isinstance(v, str) else json.dumps(v)]
    for attempt in range(4):
        rc, out, err = cli(args)
        if rc == 0:
            break
        if attempt < 3 and _needs_restore(err) and restore(contract, source):
            continue
        if attempt < 3 and any(t in err.lower() for t in ("queue full", "try again", "timed out", "-32004", "429", "503")):
            time.sleep(4 * (attempt + 1))
            continue
        lines = [l for l in err.splitlines() if not _noise(l)]
        raise ChainError(lines[-1] if lines else "transaction failed")
    m = re.search(r"https://stellar\.expert\S+", out + err)
    return m.group(0) if m else ""


def key_address(name: str) -> str:
    return subprocess.run(["stellar", "keys", "address", name], capture_output=True, text=True).stdout.strip()


def usdc(x: int) -> float:
    return int(x) / S7
