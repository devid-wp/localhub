#!/usr/bin/env bash
set -euo pipefail
umask 077
tmp=$(mktemp -d "$PWD/target/localhub-bench.XXXXXXXX")
trap 'if [[ -n ${agent:-} ]]; then kill "$agent" || true; fi; if [[ -n ${hub:-} ]]; then kill "$hub" || true; fi; wait || true; rm -rf -- "$tmp"' EXIT
export LOCALHUB_TOKEN_FILE="$tmp/token" XDG_STATE_HOME="$tmp/state"
export LOCALHUB_ADDR=127.0.0.1:$((20000+RANDOM%10000))
port=$((30000+RANDOM%10000))
export LOCALHUB_LAN_ADDR=127.0.0.1:$port LOCALHUB_INTERVAL_SECS=3
unset LOCALHUB_LAN_HOST LOCALHUB_PROCESSES
od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$tmp/token"
H=target/release/localhub-hub
A=target/release/localhub-agent
"$H" &
hub=$!
sleep 1
ca=$XDG_STATE_HOME/localhub/hub/ca.der
{ printf '%s\n' "https://$LOCALHUB_LAN_ADDR" "$ca" "$(sha256sum "$ca" | cut -d' ' -f1)"; "$H" code; } | "$A" pair
"$A" run &
agent=$!
sleep 4
echo "Filesystem $(stat -f -c %T "$tmp")"
echo "CLK_TCK $(getconf CLK_TCK)"
echo 'uptime_s hub_rss_KiB ticks write_bytes agent_rss_KiB ticks write_bytes socket sent received'
for ((i=0;i<=60;i++)); do
    read -r now _ < /proc/uptime
    printf '%s ' "$now"
    for pid in "$hub" "$agent"; do
        awk '/^VmRSS:/ {printf "%s ",$2}' /proc/"$pid"/status
        awk '{printf "%s ",$14+$15}' /proc/"$pid"/stat
        awk '/^write_bytes:/ {printf "%s ",$2}' /proc/"$pid"/io
    done
    ss -Htin state established "( dport = :$port )" | awk 'NR==1{socket=$3} {for(i=1;i<=NF;i++){split($i,a,":");if(a[1]=="bytes_sent")s=a[2];if(a[1]=="bytes_received")r=a[2]}} END {if(!s||!r)exit 1; print socket,s,r}'
    if ((i<60)); then sleep 10; fi
done
db=$XDG_STATE_HOME/localhub/hub/history.sqlite3
if [[ -f "$db" ]]; then
    stat -c 'Database size %s bytes' "$db"
    sqlite3 -readonly "$db" 'SELECT step,count(*) FROM aggregates GROUP BY step;'
    "$H" doctor
fi
