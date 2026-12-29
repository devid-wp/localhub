#!/usr/bin/env bash
set -euo pipefail
umask 077
tmp=$(mktemp -d)
cleanup() {
    if [[ -n ${agent:-} ]]; then kill "$agent" || true; fi
    if [[ -n ${hub:-} ]]; then kill "$hub" || true; fi
    wait || true
    rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'echo "Core integration failure at line $LINENO" >&2' ERR
export XDG_STATE_HOME="$tmp/state" LOCALHUB_TOKEN_FILE="$tmp/token" LOCALHUB_FLUSH_SECS=5
export LOCALHUB_ADDR="127.0.0.1:$((20000+RANDOM%10000))" LOCALHUB_INTERVAL_SECS=1
unset LOCALHUB_LAN_ADDR LOCALHUB_LAN_HOST LOCALHUB_PROCESSES LOCALHUB_LOOPBACK
unset LOCALHUB_FINE_SECS LOCALHUB_FINE_HOURS LOCALHUB_COARSE_SECS LOCALHUB_COARSE_HOURS
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/token"
printf 'Authorization: Bearer %s\n' "$(cat "$tmp/token")" > "$tmp/auth"
A=target/release/localhub-agent
H=target/release/localhub-hub
api=http://$LOCALHUB_ADDR/api/v1
db=$XDG_STATE_HOME/localhub/hub/history.sqlite3
request() { curl -q --noproxy '*' --max-time 3 -sS "$@"; }
auth() { request -H "@$tmp/auth" "$@"; }
code() { request -o /dev/null -w '%{http_code}' "$@"; }
wait_for() {
    for i in {1..80}; do
        if "$@" >/dev/null 2>&1; then return 0; fi
        sleep .15
    done
    echo "Timed out waiting for $1" >&2
    exit 1
}
start() {
    "$H" &
    hub=$!
    wait_for request -f "http://$LOCALHUB_ADDR/health"
    kill -0 "$hub"
}
stop() { kill "$hub"; wait "$hub"; hub=; }
"$A" snapshot > "$tmp/sample"
id=$(cat "$XDG_STATE_HOME/localhub/device-id")
history_url=$api/devices/$id/history
jq -e '.advanced | (.cores|length)>0 and .processes==null and ([.interfaces[]?.name]|index("lo")==null)' "$tmp/sample" >/dev/null
LOCALHUB_PROCESSES=1 LOCALHUB_LOOPBACK=1 "$A" snapshot |
    jq -e '.advanced | (.processes.ram|length)>0 and ([.processes.ram[] | keys[]] - ["cpu_percent","pid","rss_bytes","name"] | length)==0 and any(.interfaces[];.name=="lo")' >/dev/null
start
wait_for "$H" doctor
"$A" doctor
[[ $(code "$history_url") == 401 ]]
[[ $(code -H "@$tmp/auth" "$history_url?limit=9999") == 400 ]]
[[ $(code -H "@$tmp/auth" "$history_url?step=999") == 400 ]]
[[ $(code -H "@$tmp/auth" "$history_url?from_ms=5&to_ms=4") == 400 ]]
post() { code -H "@$tmp/auth" -H 'Content-Type: application/json' --data-binary @- "$api/metrics"; }
[[ $(jq 'del(.advanced)' "$tmp/sample" | post) == 204 ]]
[[ $(jq '.advanced.cores[0].percent=200' "$tmp/sample" | post) == 422 ]]
"$A" run &
agent=$!
recent() { auth -f "$history_url?step=0" | jq -e 'length>=3'; }
persisted() { [[ $(sqlite3 -readonly "$db" 'SELECT count(DISTINCT step) FROM aggregates;') == 2 ]]; }
wait_for recent
wait_for persisted
"$H" status
"$H" metrics "$id"
"$H" history "$id"
[[ $(stat -c %a "$db") == 600 ]]
auth -f "$history_url?step=0&limit=2" | jq -e 'length==2 and all(.[];.samples==1)' >/dev/null
kill "$agent"
wait "$agent"
agent=
kill -KILL "$hub"
wait "$hub" || true
hub=
start
wait_for "$H" doctor
for tier in 60 300; do
    auth -f "$history_url?step=$tier" | jq -e 'length>=1 and .[0].samples>0' >/dev/null
done
[[ $(auth -f "$history_url?step=0") == '[]' ]]
stop
# Make the SQLite path unusable, verify live service, then restore it.
mv "$db" "$tmp/saved"
mkdir "$db"
start
if "$H" doctor; then exit 1; fi
[[ $("$A" snapshot | post) == 204 ]]
auth -f "$history_url?step=0" | jq -e 'length==1' >/dev/null
[[ $(code -H "@$tmp/auth" "$history_url") == 503 ]]
rmdir "$db"
mv "$tmp/saved" "$db"
wait_for "$H" doctor
auth -f "$history_url" | jq -e 'length>=1' >/dev/null
stop
echo 'Core integration passed'
