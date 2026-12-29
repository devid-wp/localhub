#!/usr/bin/env bash
# Run as a logged-in user. Real systemd, private HOME and runtime-only test units.
set -euo pipefail
umask 077
real_home=$HOME
export real_home
export CARGO_HOME=${CARGO_HOME:-$HOME/.cargo} RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
export CARGO_NET_OFFLINE=true
export manager=$(command -v systemctl)
"$manager" --user show --property=Version >/dev/null
tmp=$(mktemp -d)
export tmp tag=localhub-test-${tmp##*.}
export runtime=${XDG_RUNTIME_DIR:?}/systemd/user
mkdir -p "$runtime" "$tmp/tools" "$tmp/home" "$tmp/candidate"
cleanup() {
    for r in agent hub; do
        HOME=$real_home "$manager" --user --runtime disable --now "$tag-$r.service" >/dev/null 2>&1 || true
        rm -f -- "$runtime/$tag-$r.service"
    done
    HOME=$real_home "$manager" --user daemon-reload
    rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'echo "Deployment test failed at line $LINENO" >&2' ERR
unset XDG_CONFIG_HOME XDG_STATE_HOME LOCALHUB_TOKEN_FILE LOCALHUB_LAN_ADDR
export HOME=$tmp/home
# Remap only the service names, home and enablement lifetime. All unit
# execution, restart scheduling and stop handling use the real manager.
cat > "$tmp/tools/systemctl" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
args=()
for arg in "$@"; do
    case $arg in
        localhub-hub.service|localhub-agent.service) arg=$tag-${arg#localhub-} ;;
        enable|disable) args+=(--runtime) ;;
        daemon-reload)
            for r in hub agent; do
                src=$HOME/.config/systemd/user/localhub-$r.service
                dst=$runtime/$tag-$r.service
                if [[ -f $src ]]; then
                    sed "s|%h|$HOME|g; /^\[Service\]/a Environment=HOME=$HOME XDG_STATE_HOME=$HOME/.local/state XDG_CONFIG_HOME=$HOME/.config" "$src" > "$dst"
                else
                    rm -f -- "$dst"
                fi
            done
            ;;
    esac
    args+=("$arg")
done
export HOME=$real_home
exec "$manager" "${args[@]}"
SH
chmod 700 "$tmp/tools/systemctl"
export PATH="$tmp/tools:$PATH"
expect_failure() { if "$@"; then echo 'Expected a failure' >&2; exit 1; fi; }
./install.sh install --role both --dry-run
[[ ! -e $HOME/.local ]]
expect_failure ./install.sh install
./install.sh install --role agent --no-start
bin=$HOME/.local/bin
cfg=$HOME/.config/localhub
state=$HOME/.local/state/localhub
cli=$bin/localhub
[[ ! -e $bin/localhub-hub && ! -e $cfg/token ]]
local_addr=127.0.0.1:$((20000+RANDOM%10000))
lan=127.0.0.1:$((30000+RANDOM%10000))
printf 'LOCALHUB_ADDR=%s\nLOCALHUB_LAN_ADDR=%s\nLOCALHUB_FLUSH_SECS=5\n' "$local_addr" "$lan" > "$cfg/hub.conf"
printf 'LOCALHUB_ADDR=%s\n' "$local_addr" > "$cfg/agent.conf"
./install.sh install --role hub
"$cli" hub health
ca=$state/hub/ca.der
{ printf '%s\n' "https://$lan" "$ca" "$(sha256sum "$ca"|cut -d' ' -f1)"; "$cli" hub code; } | "$cli" agent pair
./install.sh install --role both
"$cli" agent health
id=$(cat "$state/device-id")
online() { "$cli" hub devices | grep -q "$id  online"; }
wait_for() {
    for i in {1..65}; do
        if "$@" >/dev/null 2>&1; then return 0; fi
        sleep .25
    done
    echo "Timeout waiting for $1" >&2
    return 1
}
wait_for online
for r in hub agent; do
    systemctl --user is-enabled --quiet "localhub-$r.service"
    systemd-analyze --user verify "$runtime/$tag-$r.service"
done
[[ $(stat -c %a "$cfg/token") == 600 ]]
sha256sum "$cfg/token" "$state"/hub/{identity,devices}.json "$state/agent/enrollment.json" > "$tmp/state-hashes"
chmod 644 "$cfg/agent.conf"
expect_failure ./install.sh update --role agent
chmod 600 "$cfg/agent.conf"
printf 'UNRECOGNIZED=$(touch %s/injected)\n' "$tmp" >> "$cfg/agent.conf"
expect_failure "$cli" agent check
[[ ! -e $tmp/injected ]]
sed -i '$d' "$cfg/agent.conf"
./install.sh update --role both
"$cli" hub history "$id" | grep -qE '^[0-9]+ '
# A candidate that passes the preflight but exits on actual service startup.
cp -r install.sh deploy "$tmp/candidate/"
ln -s "$PWD/Cargo.toml" "$PWD/Cargo.lock" "$PWD/crates" "$PWD/target" "$tmp/candidate/"
sed -i '/^case "\$role\/\$action" in/a\    agent/serve) touch "$HOME/attempted"; exit 1 ;;' "$tmp/candidate/deploy/localhub"
sha256sum "$bin"/localhub* > "$tmp/files"
expect_failure "$tmp/candidate/install.sh" update --role both
[[ -f $HOME/attempted ]]
sha256sum -c "$tmp/files"
wait_for online
# Interrupt only a copy of this test installer, after its atomic swaps.
sed -i '/^    touch "\$tx\/services"$/i\    kill -KILL "$$"' "$tmp/candidate/install.sh"
expect_failure "$tmp/candidate/install.sh" update --role both
[[ -f $HOME/.local/share/localhub-install/transaction/ready ]]
! cmp -s "$cli" deploy/localhub || exit 1
./install.sh update --role both
sha256sum -c "$tmp/files"
wait_for online
for r in agent hub; do
    name=localhub-$r.service
    pid=$(systemctl --user show -p MainPID --value "$name")
    systemctl --user kill --kill-whom=main --signal=KILL "$name"
    changed() {
        local now
        now=$(systemctl --user show -p MainPID --value "$name")
        [[ $now != 0 && $now != "$pid" ]]
    }
    wait_for changed
    echo "$r restarted with a new PID"
    wait_for online
done
./install.sh status --role both >/dev/null
./install.sh uninstall --role agent
[[ ! -e $bin/localhub-agent && -x $cli ]]
"$cli" hub health
./install.sh uninstall --role hub
[[ ! -e $bin/localhub-hub && ! -e $cli && -s $state/hub/history.sqlite3 ]]
sha256sum -c "$tmp/state-hashes"
# Existing user files are never treated as managed installation targets.
printf 'private data\n' > "$bin/localhub-agent"
expect_failure ./install.sh install --role agent
[[ $(cat "$bin/localhub-agent") == "private data" ]]
echo 'Installation, rollback, systemd restart and preserved state passed'
