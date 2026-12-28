#!/usr/bin/env bash
# One command: runs the full Sentinel story on Stellar testnet and prints every explorer link.
#   ./scripts/demo.sh
# Needs: stellar CLI 30+, curl, python3. Creates two throwaway testnet keys (no real funds).
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/env.sh

NET=testnet
RUN=$(date +%s)
OWNER_KEY="sentinel-owner-$RUN"
GUARD_KEY="sentinel-guardian-$RUN"
FAUCET=https://ewqw4hx7oa.execute-api.us-east-1.amazonaws.com
ISSUER=GATALTGTWIOT6BUDBCZM3Q4OQ4BO2COLOAZ7IYSKPLC2PMSOPPGF5V56   # issuer of the Blend testnet test tokens
FEED_WASM_HASH=66c0b87b5eb481be594175d59e66ec9a9ac8945be0fec4e09f6c28bf7a1708be  # Blend's published mock oracle
S7=10000000

quiet() { grep -v "dotenv\|^$\|settings\|^  +\|⚠\|^ℹ️\|^🌎" || true; }
say()   { printf '\n\033[1m%s\033[0m\n' "$*"; }
link()  { { grep -o 'https://stellar.expert[^ ]*' || true; } | tail -1 | sed 's/^/   tx: /'; }
call()  { # call <contract> <source-key> <fn> [args...]: sends a transaction, echoes its output
  local id=$1 src=$2 out; shift 2
  out=$(stellar contract invoke --id "$id" --source "$src" --network $NET -- "$@" 2>&1) || { echo "$out" | quiet >&2; return 1; }
  echo "$out"
}
read_() { stellar contract invoke --id "$1" --source "$OWNER_KEY" --network $NET --send no -- "${@:2}" 2>&1 | quiet | tail -1; }
hf()    { python3 -c "print(f'{int(${1//\"/})/1e7:.4f}')"; }

say "1/9  Build the contract"
stellar contract build 2>&1 | quiet | tail -3

say "2/9  Create two throwaway testnet accounts and fund them"
stellar keys generate "$OWNER_KEY" --network $NET --fund 2>&1 | quiet | tail -1
stellar keys generate "$GUARD_KEY" --network $NET --fund 2>&1 | quiet | tail -1
OWNER=$(stellar keys address "$OWNER_KEY" 2>/dev/null); GUARD=$(stellar keys address "$GUARD_KEY" 2>/dev/null)
echo "   owner    $OWNER"; echo "   guardian $GUARD"

say "3/9  Take one drop from Blend's public testnet faucet (1000 USDC, 0.5 wETH)"
curl -s -m 30 "$FAUCET/getAssets?userId=$OWNER" > "/tmp/sentinel-faucet-$RUN.b64"
stellar tx sign "/tmp/sentinel-faucet-$RUN.b64" --sign-with-key "$OWNER_KEY" --network $NET 2>/dev/null | stellar tx send --network $NET 2>&1 | link
stellar tx new change-trust --source "$GUARD_KEY" --line USDC:$ISSUER --network $NET >/dev/null 2>&1
call $USDC "$OWNER_KEY" transfer --from "$OWNER" --to "$GUARD" --amount $((100*S7)) >/dev/null

say "4/9  Deploy a test price feed (SIMULATED: stands in for a market price move) and Sentinel"
FEED=$(stellar contract deploy --wasm-hash $FEED_WASM_HASH --source "$OWNER_KEY" --network $NET 2>&1 | grep -E '^C[A-Z0-9]{55}$' | tail -1)
call "$FEED" "$OWNER_KEY" set_data --admin "$OWNER" --base '{"Other":"USD"}' \
  --assets "[{\"Stellar\":\"$USDC\"},{\"Stellar\":\"$XLM\"},{\"Stellar\":\"$WETH\"},{\"Stellar\":\"$WBTC\"}]" --decimals 7 --resolution 300 2>&1 | link
setprice() { call "$FEED" "$OWNER_KEY" set_price_stable --prices "[\"$S7\",\"4200000\",\"$(( $1 * S7 ))\",\"650000000000\"]" 2>&1 | link; }
setprice 4000
SENT=$(stellar contract deploy --wasm target/wasm32v1-none/release/sentinel.wasm --source "$OWNER_KEY" --network $NET -- \
  --owner "$OWNER" --stake_token $USDC --min_stake $((10*S7)) --slash_bps 2000 --grace_secs 60 2>&1 | grep -E '^C[A-Z0-9]{55}$' | tail -1)
echo "   feed     $FEED"; echo "   sentinel $SENT"

say "5/9  Open a REAL position in the Blend pool through Sentinel: 0.5 wETH collateral, borrow 1000 USDC"
call $SENT "$OWNER_KEY" open --owner "$OWNER" --settings "{\"pool\":\"$POOL\",\"feed\":\"$FEED\",\"debt_asset\":\"$USDC\",\"trigger_hf\":\"13000000\",\"target_hf\":\"15000000\",\"daily_cap\":\"$((500*S7))\",\"fee_bps\":100,\"max_price_age\":3600}" 2>&1 | link
call $SENT "$OWNER_KEY" deposit_collateral --owner "$OWNER" --asset $WETH --amount $((S7/2)) 2>&1 | link
call $SENT "$OWNER_KEY" borrow --owner "$OWNER" --amount $((1000*S7)) 2>&1 | link
echo "   health: $(hf "$(read_ $SENT health --owner "$OWNER")")"

say "6/9  Guardian stakes 50 USDC and accepts this owner; owner funds a 300 USDC buffer and assigns the guardian"
call $SENT "$GUARD_KEY" stake --guardian "$GUARD" --amount $((50*S7)) 2>&1 | link
call $SENT "$OWNER_KEY" fund_buffer --owner "$OWNER" --amount $((300*S7)) 2>&1 | link
SHASH=$(read_ $SENT settings_hash --owner "$OWNER" | tr -d '"')
call $SENT "$GUARD_KEY" accept --guardian "$GUARD" --owner "$OWNER" --settings_hash "$SHASH" 2>&1 | link
call $SENT "$OWNER_KEY" set_guardian --owner "$OWNER" --guardian "$GUARD" 2>&1 | link

say "7/9  wETH falls 4000 -> 3000 in the test feed; the guardian rescues the position"
setprice 3000 | cat
echo "   health after drop: $(hf "$(read_ $SENT health --owner "$OWNER")")"
echo "   guardian bot checks the position (scripts/guardian_bot.py)"
./scripts/guardian_bot.py --contract $SENT --owner "$OWNER" --key "$GUARD_KEY" --once 2>&1 | grep -v "^$" | sed 's/^/   /'
echo "   health after rescue: $(hf "$(read_ $SENT health --owner "$OWNER")")"

say "8/9  wETH falls to 2400 and the guardian does nothing: anyone flags, then slashes after 60s"
setprice 2400 | cat
call $SENT "$OWNER_KEY" flag --owner "$OWNER" 2>&1 | link
echo "   waiting 65s for the grace period..."; sleep 65
call $SENT "$OWNER_KEY" slash --owner "$OWNER" 2>&1 | link
echo "   guardian stake left: $(python3 -c "print(int($(read_ $SENT stake_of --guardian "$GUARD" | tr -d '"'))/1e7)") USDC"

say "9/9  Done"
echo "   Sentinel contract: https://stellar.expert/explorer/testnet/contract/$SENT"
echo "   Blend pool:        https://stellar.expert/explorer/testnet/contract/$POOL"
