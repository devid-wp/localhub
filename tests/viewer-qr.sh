#!/usr/bin/env bash
# Run after cargo build --release. Pass a private IPv4 address assigned to this host.
set -euo pipefail
umask 077
ip=${1:?Usage: bash tests/viewer-qr.sh PRIVATE_IPV4}
tmp=$(mktemp -d)
trap 'if [[ -n ${hub:-} ]]; then kill "$hub" 2>/dev/null || true; wait "$hub" || true; fi; rm -rf -- "$tmp"' EXIT
export XDG_STATE_HOME="$tmp/state" LOCALHUB_TOKEN_FILE="$tmp/owner"
export LOCALHUB_ADDR="127.0.0.1:$((20000 + RANDOM % 10000))"
export LOCALHUB_LAN_ADDR="$ip:$((30000 + RANDOM % 10000))"
unset LOCALHUB_LAN_HOST
export CARGO_TARGET_DIR="$PWD/target/mobile-client"
export QR_TEST_PAYLOAD="$tmp/qr" QR_TEST_WRONG_CA="$tmp/wrong.der" QR_TEST_CREDENTIAL="$tmp/session"
hub_bin=target/release/localhub-hub
cargo_test=(cargo test --locked --offline --manifest-path apps/mobile/client/Cargo.toml --test qr_live)
"${cargo_test[@]}" --no-run
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/owner"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/owner")" > "$tmp/auth"
openssl req -x509 -nodes -newkey ec -pkeyopt ec_paramgen_curve:P-256 \
    -subj '/CN=Foreign QR test CA' -days 1 -keyout "$tmp/wrong.key" \
    -outform DER -out "$QR_TEST_WRONG_CA" 2>/dev/null
base="http://$LOCALHUB_ADDR"
request() { curl -q --noproxy '*' -sS --max-time 5 "$@"; }
start() {
    "$hub_bin" & hub=$!
    for _ in {1..80}; do
        if request -f "$base/health" >/dev/null 2>&1; then return; fi
        sleep .15
    done
    return 1
}

start
[[ $(request -X POST -o /dev/null -w '%{http_code}' "$base/admin/viewer-qr") == 401 ]]
"$hub_bin" viewer-qr > "$tmp/display"
grep -q '▀' "$tmp/display"
grep -Fq "https://$LOCALHUB_LAN_ADDR" "$tmp/display"
request -f -X POST -H "@$tmp/auth" "$base/admin/viewer-qr" > "$QR_TEST_PAYLOAD"
"${cargo_test[@]}" -- --ignored --exact redeem
kill "$hub"
wait "$hub"
hub=
start
"${cargo_test[@]}" -- --ignored --exact restored
id=$("$hub_bin" viewer-list | awk '/QR integration viewer/ {print $1}')
[[ $id =~ ^[0-9a-f-]{36}$ ]]
"$hub_bin" viewer-revoke "$id"
"${cargo_test[@]}" -- --ignored --exact revoked
echo 'QR pairing, wrong CA, expiry, replay, client and hub restart, and revocation passed'
