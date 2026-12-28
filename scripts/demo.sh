#!/usr/bin/env bash
# One command: runs the full Sentinel story on Stellar testnet and prints every explorer link.
#   ./scripts/demo.sh
# Needs: stellar CLI 30+, curl, python3. Creates four throwaway testnet keys (no real funds).
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/env.sh

NET=testnet
RUN=$(date +%s)
OWNER_KEY="sentinel-owner-$RUN"; B_KEY="sentinel-second-$RUN"
GA_KEY="sentinel-aurora-$RUN"; GB_KEY="sentinel-basalt-$RUN"; GC_KEY="sentinel-cinder-$RUN"
FAUCET=https://ewqw4hx7oa.execute-api.us-east-1.amazonaws.com
ISSUER=GATALTGTWIOT6BUDBCZM3Q4OQ4BO2COLOAZ7IYSKPLC2PMSOPPGF5V56   # issuer of the Blend testnet test tokens
FEED_WASM_HASH=66c0b87b5eb481be594175d59e66ec9a9ac8945be0fec4e09f6c28bf7a1708be  # Blend's published mock oracle
S7=10000000
AG="python3 -m agent"
PIDS=""
cleanup() { for p in $PIDS; do kill $p 2>/dev/null || true; done; rm -f /tmp/sentinel-$RUN-*.seed; }
trap cleanup EXIT

quiet() { grep -v "dotenv\|^$\|settings\|^  +\|⚠\|^ℹ️\|^🌎" || true; }
say()   { printf '\n\033[1m%s\033[0m\n' "$*"; }
TXLOG="/tmp/sentinel-txlog-$RUN"; : > "$TXLOG"
rec()   { local u; u=$({ grep -o 'https://stellar.expert/explorer/testnet/tx/[0-9a-f]*' || true; } | tail -1); [ -n "$u" ] && printf '%s\t%s\t%s\n' "$1" "${u##*/}" "${2:-}" >> "$TXLOG"; true; }
link()  { local out; out=$(cat); printf '%s\n' "$out" | { grep -o 'https://stellar.expert[^ ]*' || true; } | tail -1 | sed 's/^/   tx: /'; [ -n "${1:-}" ] && printf '%s\n' "$out" | rec "$1" "${2:-}"; true; }
call()  { # call <contract> <source-key> <fn> [args...]: sends a transaction, echoes its output
  local id=$1 src=$2 out; shift 2
  local n=0
  while :; do
    if out=$(stellar contract invoke --id "$id" --source "$src" --network $NET -- "$@" 2>&1); then echo "$out"; return 0; fi
    n=$((n+1))
    if [ $n -lt 4 ] && echo "$out" | grep -qiE "queue full|try again|timed out|timeout|temporar|-32004|503|429"; then sleep $((4*n)); continue; fi
    echo "$out" | quiet >&2; return 1
  done
}
read_() { stellar contract invoke --id "$1" --source "$OWNER_KEY" --network $NET --send no -- "${@:2}" 2>&1 | quiet | tail -1; }
hf()    { python3 -c "print(f'{int(${1//\"/})/1e7:.4f}')"; }

say "1/10  Build the contract"
stellar contract build 2>&1 | quiet | tail -3
L0=$(curl -s https://soroban-testnet.stellar.org -H 'content-type: application/json' -d '{"jsonrpc":"2.0","id":1,"method":"getLatestLedger"}' | python3 -c 'import sys,json;print(json.load(sys.stdin)["result"]["sequence"])')
mkdir -p evidence; : > evidence/agent-ledger.jsonl

say "2/10  Create four throwaway testnet accounts: an owner and three guardians"
for K in "$OWNER_KEY" "$B_KEY" "$GA_KEY" "$GB_KEY" "$GC_KEY"; do stellar keys generate "$K" --network $NET --fund 2>&1 | quiet | tail -1; done
OWNER=$(stellar keys address "$OWNER_KEY" 2>/dev/null); GA=$(stellar keys address "$GA_KEY" 2>/dev/null)
GB=$(stellar keys address "$GB_KEY" 2>/dev/null); GC=$(stellar keys address "$GC_KEY" 2>/dev/null)
B=$(stellar keys address "$B_KEY" 2>/dev/null)
echo "   owner    $OWNER"; echo "   second   $B (a second borrower on the same contract)"; echo "   aurora   $GA"; echo "   basalt   $GB"; echo "   cinder   $GC"

# The shared Blend testnet pool caps USDC utilisation at 95%. If other users have filled it, the borrow
# below would be refused (Blend error 1207), so check first instead of wasting a faucet drop.
ROOM=$(stellar contract invoke --id $POOL --source "$OWNER_KEY" --network $NET --send no -- get_reserve --asset $USDC 2>/dev/null </dev/null | tail -1 | python3 -c 'import sys,json
try:
    r=json.loads(sys.stdin.read()); d=r["data"]
    print(int((0.95*int(d["b_supply"])*int(d["b_rate"])/1e12-int(d["d_supply"])*int(d["d_rate"])/1e12)/1e7))
except Exception:
    print(-1)')
if [ "$ROOM" != "-1" ] && [ "$ROOM" -lt 1410 ]; then
  echo "The shared Blend testnet pool has only $ROOM USDC of borrowing room left (this demo borrows 1400). Try again later; a saved run is in evidence/reference-run.txt."; exit 1
fi

if [ -n "${FUNDER_KEY:-}" ]; then
  # Optional: pay the owner from an account that already holds test tokens (for when the faucet is down).
  say "3/10  Fund the owner from the account named in FUNDER_KEY (instead of the faucet): 1000 USDC, 0.5 wETH"
  for L in USDC wETH; do stellar tx new change-trust --source "$OWNER_KEY" --line $L:$ISSUER --network $NET >/dev/null 2>&1; done
  stellar tx new payment --source-account "$FUNDER_KEY" --destination "$OWNER" --asset USDC:$ISSUER --amount $((1000*S7)) --network $NET 2>&1 | link "funding: 1000 USDC from FUNDER_KEY account (faucet skipped)"
  stellar tx new payment --source-account "$FUNDER_KEY" --destination "$OWNER" --asset wETH:$ISSUER --amount $((S7/2)) --network $NET 2>&1 | link "funding: 0.5 wETH from FUNDER_KEY account (faucet skipped)"
else
  say "3/10  Take one drop from Blend's public testnet faucet (1000 USDC, 0.5 wETH)"
  curl -s -m 30 "$FAUCET/getAssets?userId=$OWNER" > "/tmp/sentinel-faucet-$RUN.b64"
  if [ "$(wc -c < "/tmp/sentinel-faucet-$RUN.b64")" -lt 200 ]; then
    echo "Blend's testnet faucet is not answering ($(head -c 120 "/tmp/sentinel-faucet-$RUN.b64")). Try again later, or set FUNDER_KEY to a Stellar CLI identity that holds 1000 USDC and 0.5 wETH test tokens."; exit 1
  fi
  stellar tx sign "/tmp/sentinel-faucet-$RUN.b64" --sign-with-key "$OWNER_KEY" --network $NET 2>/dev/null | stellar tx send --network $NET 2>&1 | link "faucet: Blend testnet test tokens (1000 USDC, 0.5 wETH)"
fi
for K in "$B_KEY" "$GA_KEY" "$GB_KEY" "$GC_KEY"; do stellar tx new change-trust --source "$K" --line USDC:$ISSUER --network $NET >/dev/null 2>&1; done
for G in "$GA" "$GB" "$GC"; do call $USDC "$OWNER_KEY" transfer --from "$OWNER" --to "$G" --amount $((150*S7)) >/dev/null; done
call $USDC "$OWNER_KEY" transfer --from "$OWNER" --to "$B" --amount $((50*S7)) >/dev/null  # covers interest when the second borrower closes their debt

say "4/10  Deploy a test price feed (SIMULATED: stands in for a market price move) and Sentinel"
FEED=$(stellar contract deploy --wasm-hash $FEED_WASM_HASH --source "$OWNER_KEY" --network $NET 2>&1 | grep -E '^C[A-Z0-9]{55}$' | tail -1)
call "$FEED" "$OWNER_KEY" set_data --admin "$OWNER" --base '{"Other":"USD"}' \
  --assets "[{\"Stellar\":\"$USDC\"},{\"Stellar\":\"$XLM\"},{\"Stellar\":\"$WETH\"},{\"Stellar\":\"$WBTC\"}]" --decimals 7 --resolution 300 2>&1 | link "test price feed initialised" sim
setprice() { call "$FEED" "$OWNER_KEY" set_price_stable --prices "[\"$S7\",\"4200000\",\"$(( $1 * S7 ))\",\"650000000000\"]" 2>&1 | link "$2" sim; }
setprice 4000 "test feed price set (wETH 4000)"
# Sentinel deploys one vault per borrower from this code; each vault is that borrower's own Blend account
VAULT_HASH=$(stellar contract upload --wasm target/wasm32v1-none/release/vault.wasm --source "$OWNER_KEY" --network $NET 2>&1 | grep -E '^[0-9a-f]{64}$' | tail -1)
SENT=$(stellar contract deploy --wasm target/wasm32v1-none/release/sentinel.wasm --source "$OWNER_KEY" --network $NET -- \
  --stake_token $USDC --min_stake $((10*S7)) --slash_bps 5000 --min_deadline_secs 60 --pool $POOL --feed $FEED --vault_wasm $VAULT_HASH 2>&1 | grep -E '^C[A-Z0-9]{55}$' | tail -1)
echo "   feed     $FEED"; echo "   sentinel $SENT"; echo "   vault code $VAULT_HASH"

say "5/10  Open a REAL position in the Blend pool through Sentinel: 0.5 wETH collateral, borrow 1000 USDC"
call $SENT "$OWNER_KEY" open --owner "$OWNER" --settings "{\"pool\":\"$POOL\",\"feed\":\"$FEED\",\"debt_asset\":\"$USDC\",\"trigger_hf\":\"13000000\",\"target_hf\":\"15000000\",\"daily_cap\":\"$((500*S7))\",\"fee_bps\":100,\"max_price_age\":3600}" 2>&1 | link "open position with rules"
call $SENT "$OWNER_KEY" deposit_collateral --owner "$OWNER" --asset $WETH --amount $((S7/2)) 2>&1 | link "deposit 0.5 wETH collateral into Blend via Sentinel"
call $SENT "$OWNER_KEY" borrow --owner "$OWNER" --amount $((1000*S7)) 2>&1 | link "borrow 1000 USDC from Blend via Sentinel"
H0=$(hf "$(read_ $SENT health --owner "$OWNER")"); echo "   health: $H0"

say "5b/10  A second borrower uses the SAME Sentinel: 4000 XLM collateral, 400 USDC borrowed (their own vault, their own Blend position)"
SET="{\"pool\":\"$POOL\",\"feed\":\"$FEED\",\"debt_asset\":\"$USDC\",\"trigger_hf\":\"13000000\",\"target_hf\":\"15000000\",\"daily_cap\":\"$((500*S7))\",\"fee_bps\":100,\"max_price_age\":3600}"
call $SENT "$B_KEY" open --owner "$B" --settings "$SET" 2>&1 | link "second borrower opens a position on the same contract"
call $SENT "$B_KEY" deposit_collateral --owner "$B" --asset $XLM --amount $((4000*S7)) 2>&1 | link "second borrower deposits 4000 XLM"
call $SENT "$B_KEY" borrow --owner "$B" --amount $((400*S7)) 2>&1 | link "second borrower borrows 400 USDC"
HB0=$(hf "$(read_ $SENT health --owner "$B")"); echo "   second borrower health: $HB0"
VA=$(read_ $SENT vault --owner "$OWNER" | tr -d '"'); VB=$(read_ $SENT vault --owner "$B" | tr -d '"')
echo "   first borrower's vault:  $VA"; echo "   second borrower's vault: $VB"
echo "   Blend holds for the second borrower's vault: $(read_ $POOL get_positions --address $VB)"
echo "   Blend holds for Sentinel itself:             $(read_ $POOL get_positions --address $SENT)"
echo "   the first borrower tries to take 100 XLM of the second borrower's collateral (Blend refuses: that vault holds none):"
stellar contract invoke --id $SENT --source "$OWNER_KEY" --network $NET --send no -- withdraw_collateral --owner "$OWNER" --asset $XLM --amount $((100*S7)) 2>&1 | grep -o "Error(Contract, #[0-9]*)" | head -1 | sed 's/^/   refused: /' || true

say "6/10  Three guardians stake 50 USDC each and register a quote key"
i=0
for P in "aurora:$GA_KEY:$GA" "basalt:$GB_KEY:$GB" "cinder:$GC_KEY:$GC"; do
  N=${P%%:*}; R=${P#*:}; K=${R%%:*}; A=${R#*:}
  PUB=$($AG keygen --out /tmp/sentinel-$RUN-$N.seed)
  call $SENT "$K" stake --guardian "$A" --amount $((50*S7)) 2>&1 | link "$N stakes 50 USDC"
  call $SENT "$K" register --guardian "$A" --pubkey "$PUB" 2>&1 | link "$N registers its quote key"
  i=$((i+1)); $AG serve --profile $N --guardian-key "$K" --seed-file /tmp/sentinel-$RUN-$N.seed --contract $SENT --port $((8800+i)) >/dev/null 2>&1 &
  PIDS="$PIDS $!"
done
call $SENT "$OWNER_KEY" fund_buffer --owner "$OWNER" --amount $((120*S7)) 2>&1 | link "owner funds a 120 USDC rescue buffer"

say "7/10  The owner asks all three for a quote and buys the cheapest (premium paid, bond locked)"
sleep 3
OUT=$($AG buy --contract $SENT --owner-key "$OWNER_KEY" --guardians http://127.0.0.1:8801,http://127.0.0.1:8802,http://127.0.0.1:8803 --term 3600 --need-advance 70 2>&1) || { echo "$OUT"; exit 1; }
echo "$OUT" | sed 's/^/   /'; echo "$OUT" | rec "owner buys protection from the cheapest quote"
WIN=$(read_ $SENT policy --owner "$OWNER" | python3 -c 'import sys,json;print(json.loads(sys.stdin.read())["guardian"])')
case "$WIN" in "$GA") WIN_KEY=$GA_KEY;; "$GB") WIN_KEY=$GB_KEY;; *) WIN_KEY=$GC_KEY;; esac
echo "   policy guardian: $WIN"

say "8/10  wETH falls 4000 -> 3000; the guardian's keeper checks its policy engine and rescues (buffer first, then its own money)"
setprice 3000 "test feed price drop (wETH 4000 -> 3000)"
H1=$(hf "$(read_ $SENT health --owner "$OWNER")"); echo "   health after drop: $H1"
OUT=$($AG keeper --contract $SENT --owner "$OWNER" --key "$WIN_KEY" --token $USDC --once --ledger evidence/agent-ledger.jsonl 2>&1) || { echo "$OUT"; exit 1; }
echo "$OUT" | sed 's/^/   /'; echo "$OUT" | rec "guardian keeper rescue (buffer first, then advance)"
H2=$(hf "$(read_ $SENT health --owner "$OWNER")"); echo "   health after rescue: $H2"
HB1=$(hf "$(read_ $SENT health --owner "$B")"); echo "   second borrower health after the first one's rescue: $HB1 (was $HB0)"
echo "   Blend's own record for the second borrower's vault is unchanged by the rescue: $(read_ $POOL get_positions --address $VB)"
OWED=$(read_ $SENT state --owner "$OWNER" | python3 -c 'import sys,json;print(json.loads(sys.stdin.read())["owed"])')
echo "   advance the owner now owes the guardian: $(python3 -c "print(int($OWED)/1e7)") USDC"
call $SENT "$OWNER_KEY" repay_advance --owner "$OWNER" --amount "$OWED" 2>&1 | link "owner repays the guardian's advance"

say "9/10  wETH falls to 2400 and the guardian goes silent: anyone flags, then slashes after the 60 s deadline"
setprice 2400 "test feed price drop (wETH -> 2400)"
call $SENT "$OWNER_KEY" flag --owner "$OWNER" 2>&1 | link "flag unhealthy position (anyone)"
# a flag only counts while the position keeps being seen unhealthy (at least every 3/4 of the deadline)
for _ in 1 2 3; do
  echo "   waiting 22s, then flagging again so the flag stays current..."; sleep 22
  call $SENT "$OWNER_KEY" flag --owner "$OWNER" 2>&1 | link "keep the flag current: still unhealthy (anyone)"
done
call $SENT "$OWNER_KEY" slash --owner "$OWNER" 2>&1 | link "slash the silent guardian's bond after its deadline (anyone)"
echo "   guardian stake left: $(python3 -c "print(int($(read_ $SENT stake_of --guardian "$WIN" | tr -d '"'))/1e7)") USDC"

say "Clean up: the owner repays the remaining debt and takes the collateral back, so the shared pool is left as it was found"
call $SENT "$OWNER_KEY" repay --owner "$OWNER" --amount $((1200*S7)) 2>&1 | link "owner repays the remaining Blend debt (excess is returned)"
call $SENT "$OWNER_KEY" withdraw_collateral --owner "$OWNER" --asset $WETH --amount $((S7/2)) 2>&1 | link "owner withdraws the collateral"
call $SENT "$B_KEY" repay --owner "$B" --amount $((450*S7)) 2>&1 | link "second borrower repays their Blend debt (excess is returned)"
call $SENT "$B_KEY" withdraw_collateral --owner "$B" --asset $XLM --amount $((4000*S7)) 2>&1 | link "second borrower withdraws their XLM"

say "10/10  Done. Save the on-chain log and the run record"
stellar events --id $SENT --network $NET --start-ledger $L0 --output json 2>/dev/null | python3 -c '
import sys, json
ev = []
for l in sys.stdin:
    l = l.strip()
    if l.startswith("{"):
        try: ev.append(json.loads(l))
        except Exception: pass
json.dump(ev, open("evidence/last-events.json", "w"), indent=1)
print("   %d contract events saved to evidence/last-events.json" % len(ev))'
SENT=$SENT VA=$VA VB=$VB VAULT_HASH=$VAULT_HASH FEED=$FEED POOL=$POOL OWNER=$OWNER SECOND=$B WIN=$WIN H0=$H0 H1=$H1 H2=$H2 HB0=$HB0 HB1=$HB1 TXLOG=$TXLOG python3 scripts/make_evidence.py
echo "   Sentinel contract: https://stellar.expert/explorer/testnet/contract/$SENT"
echo "   Blend pool:        https://stellar.expert/explorer/testnet/contract/$POOL"
echo "   Keeper ledger:     $($AG ledger --ledger evidence/agent-ledger.jsonl | tr -d '\n ')"
