"""Selling protection: price a quote from volatility, sign it, serve it; and buying: compare quotes."""
import json
import math
import secrets
import time
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from . import ed25519
from .chain import S7, ChainError, key_address, quote_message, view

# Each guardian has a risk appetite. `k` scales the price, `min_trigger` is the lowest trigger
# health it will cover (a trigger near 1.0 leaves no room to act), the rest become quote terms.
PROFILES = {
    "aurora": dict(k=0.50, bond=20, advance_cap=80, deadline=60, min_trigger=1.2),
    "basalt": dict(k=0.70, bond=30, advance_cap=120, deadline=90, min_trigger=1.2),
    "cinder": dict(k=0.40, bond=40, advance_cap=200, deadline=60, min_trigger=1.4),
}
ADVANCE_DEFAULT_RISK = 0.05  # the same default risk the keeper's policy engine assumes
FALLBACK_VOL = 0.045  # daily volatility used when the price API is unreachable
_vol_cache: dict = {}


def daily_volatility() -> tuple[float, str]:
    """Standard deviation of daily log returns of ETH over 14 days (CoinGecko, no key needed)."""
    if "v" in _vol_cache and time.time() - _vol_cache["t"] < 900:
        return _vol_cache["v"]
    try:
        url = "https://api.coingecko.com/api/v3/coins/ethereum/market_chart?vs_currency=usd&days=14&interval=daily"
        with urllib.request.urlopen(url, timeout=8) as r:
            prices = [p[1] for p in json.load(r)["prices"]]
        rets = [math.log(b / a) for a, b in zip(prices, prices[1:])]
        mean = sum(rets) / len(rets)
        vol = math.sqrt(sum((x - mean) ** 2 for x in rets) / (len(rets) - 1))
        out = (vol, "CoinGecko 14-day ETH")
    except Exception:
        out = (FALLBACK_VOL, "fallback constant (price API unreachable)")
    _vol_cache.update(v=out, t=time.time())
    return out


def price_premium(profile: dict, coverage_usdc: float, term_secs: int) -> tuple[float, str]:
    vol, src = daily_volatility()
    days = term_secs / 86_400
    # Two parts: the chance a rescue is needed (volatility over the term, scaled by the guardian's
    # appetite k) and the expected loss on the advance if the owner never repays it.
    risk_part = coverage_usdc * vol * math.sqrt(days) * profile["k"]
    advance_part = profile["advance_cap"] * ADVANCE_DEFAULT_RISK
    premium = risk_part + advance_part
    return max(0.25, round(premium, 2)), f"daily vol {vol * 100:.1f}% ({src}); advance default risk {ADVANCE_DEFAULT_RISK:.0%}"


def make_quote(*, name: str, guardian: str, contract: str, owner: str, term_secs: int,
               seed: bytes, read_key: str) -> dict:
    """Build and sign a quote, or explain why this guardian declines."""
    prof = PROFILES[name]
    settings = view(contract, read_key, "settings", owner=owner)
    cfg = view(contract, read_key, "get_config")
    if settings["debt_asset"] != cfg["stake_token"]:
        # a rescue advance is paid in the debt asset and a bond in the stake token: this guardian holds only the latter
        return dict(ok=False, guardian=guardian, reason="the debt asset is not the asset I stake and advance")
    if settings["pool"] != cfg["pool"] or settings["feed"] != cfg["feed"]:
        return dict(ok=False, guardian=guardian, reason="the position's pool or price feed is not the one this contract uses")
    trigger = int(settings["trigger_hf"]) / S7
    if trigger < prof["min_trigger"]:
        return dict(ok=False, guardian=guardian, reason=f"trigger {trigger:.2f} is below my minimum {prof['min_trigger']:.2f}")
    hf = int(view(contract, read_key, "health", owner=owner)) / S7
    if hf < trigger:
        return dict(ok=False, guardian=guardian, reason=f"position is already below its trigger (health {hf:.3f})")
    shash = bytes.fromhex(view(contract, read_key, "settings_hash", owner=owner))
    coverage = int(settings["daily_cap"]) / S7
    premium, note = price_premium(prof, coverage, term_secs)
    quote = dict(
        guardian=guardian,
        premium=str(int(premium * S7)),
        bond=str(prof["bond"] * S7),
        advance_cap=str(prof["advance_cap"] * S7),
        deadline_secs=prof["deadline"],
        term_secs=term_secs,
        expiry=int(time.time()) + 300,
        nonce=secrets.randbits(62),
    )
    sig = ed25519.sign(seed, quote_message(contract, owner, quote, shash))
    return dict(ok=True, guardian=guardian, quote=quote, signature=sig.hex(), note=note)


def serve(*, name: str, guardian_key: str, seed: bytes, contract: str, port: int):
    guardian = key_address(guardian_key)

    class H(BaseHTTPRequestHandler):
        def log_message(self, *a):  # quiet
            pass

        def do_GET(self):
            u = urllib.parse.urlparse(self.path)
            q = urllib.parse.parse_qs(u.query)
            try:
                if u.path != "/quote":
                    raise ChainError("use /quote?owner=G...&term=3600")
                body = make_quote(name=name, guardian=guardian, contract=contract, owner=q["owner"][0],
                                  term_secs=int(q.get("term", ["3600"])[0]), seed=seed, read_key=guardian_key)
            except Exception as e:
                body = dict(ok=False, guardian=guardian, reason=str(e))
            data = json.dumps(body).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("access-control-allow-origin", "*")
            self.end_headers()
            self.wfile.write(data)

    print(f"guardian {name} ({guardian}) quoting on :{port}", flush=True)
    ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()


def fetch_quotes(urls: list[str], owner: str, term: int) -> list[dict]:
    out = []
    for u in urls:
        try:
            with urllib.request.urlopen(f"{u}/quote?owner={owner}&term={term}", timeout=60) as r:
                out.append(dict(json.load(r), url=u))
        except Exception as e:
            out.append(dict(ok=False, url=u, reason=f"unreachable: {e}"))
    return out


def pick(quotes: list[dict], need_advance: int = 0, min_bond: int = 0):
    """Cheapest valid quote that carries enough advance room and bond."""
    good = [q for q in quotes if q.get("ok")
            and int(q["quote"]["advance_cap"]) >= need_advance and int(q["quote"]["bond"]) >= min_bond]
    return min(good, key=lambda q: int(q["quote"]["premium"])) if good else None
