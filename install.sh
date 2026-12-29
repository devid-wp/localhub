#!/usr/bin/env bash
# Native LocalHub deployment. No network installer, privilege escalation or data purge.
set -euo pipefail
umask 077
usage() {
    echo 'Usage: ./install.sh install|update|uninstall|status --role hub|agent|both [--dry-run] [--no-start] [--linger]'
}
die() { printf 'LocalHub: %s\n' "$*" >&2; exit 1; }
action= role= dry=0 stage_only=0 linger=0
while (($#)); do
    case $1 in
        install|update|uninstall|status) [[ -z $action ]] || die 'Choose one action'; action=$1 ;;
        --role) [[ -z $role && $# -ge 2 ]] || die 'Specify one role'; shift; role=$1 ;;
        --dry-run) dry=1 ;;
        --no-start) stage_only=1 ;;
        --linger) linger=1 ;;
        -h|--help) usage; exit 0 ;;
        *) usage >&2; exit 2 ;;
    esac
    shift
done
[[ -n $action && $role =~ ^(hub|agent|both)$ ]] || { usage >&2; exit 2; }
[[ $action == install || $stage_only == 0 ]] || die '--no-start applies to install only'
[[ $action == install || $linger == 0 ]] || die '--linger applies to install only'
(( !stage_only || !linger )) || die 'Choose --no-start or --linger'
(( EUID != 0 )) || die 'Run as the desktop user without sudo'
[[ $HOME == /* && $HOME != / ]] || die 'Expected an absolute user home'
root=$(cd -- "$(dirname -- "$0")" && pwd -P)
bin=$HOME/.local/bin
units=$HOME/.config/systemd/user
config=$HOME/.config/localhub
token=${XDG_CONFIG_HOME:-$HOME/.config}/localhub/token
db=$HOME/.local/share/localhub-install
tx=$db/transaction
roles=("$role")
if [[ $role == both ]]; then roles=(hub agent); fi
ctl() { systemctl --user "$@"; }
for r in "${roles[@]}"; do
    printf '%s %s  %s  %s\n' "$action" "$r" "$bin/localhub-$r" "$units/localhub-$r.service"
done
if (( linger )); then
    echo 'Linger starts your whole user manager at boot and keeps it running after logout.'
fi
if ((dry)); then
    echo "Dry run. Config $config and existing credentials and history will be preserved."
    if [[ $action == install || $action == update ]]; then
        echo "Build locked release, verify ownership, stage replacements, install $bin/localhub"
        if ((stage_only)); then echo 'Leave services disabled and stopped'; else echo 'Validate, enable at login and restart selected services'; fi
    fi
    exit 0
fi
if [[ $action == status ]]; then
    result=0
    for r in "${roles[@]}"; do
        ctl --no-pager status "localhub-$r.service" || result=$?
    done
    exit "$result"
fi

# Never evaluate shell code from configuration or deployment metadata.
private_dir() {
    local path=$1
    [[ ! -L $path ]] || die "Refusing directory symlink $path"
    mkdir -p -- "$path"
    [[ -O $path && -d $path ]] || die "Unsafe owner of $path"
    (( (8#$(stat -c %a "$path") & 0022) == 0 )) || die "Group/other writable directory $path"
}
for dir in "$bin" "$units" "$config" "$db"; do private_dir "$dir"; done
exec 9<"$db"
flock -n 9 || die 'Another deployment is running'
if (( !stage_only )); then ctl show --property=Version >/dev/null; fi

destination() {
    case $1 in
        localhub|localhub-hub|localhub-agent) printf '%s/%s' "$bin" "$1" ;;
        localhub-hub.service|localhub-agent.service) printf '%s/%s' "$units" "$1" ;;
        *) die 'Invalid transaction filename' ;;
    esac
}
# All backups and replacements live next to their targets for atomic rename.
cleanup_stage() {
    local name path
    for name in localhub localhub-hub localhub-agent localhub-hub.service localhub-agent.service; do
        path=$(destination "$name")
        rm -f -- "$path.lh-new" "$path.lh-old"
    done
    rm -f -- "$tx"/{roles,files,next,manifest,ready,services,committed,hub.active,agent.active,hub.enabled,agent.enabled}
    rmdir -- "$tx"
}
rollback() {
    local name path r service
    [[ -d $tx ]] || return 0
    if [[ -f $tx/ready && ! -f $tx/committed ]]; then
        echo 'Restoring the previous deployment' >&2
        # Disable newly created units before their files disappear.
        if [[ -e $tx/services ]]; then
            while read -r r; do
                [[ $r == agent || $r == hub ]] || die 'Invalid recovery role'
                if [[ ! -f $units/localhub-$r.service.lh-old ]]; then
                    ctl disable --now "localhub-$r.service" || true
                fi
            done < "$tx/roles"
        fi
        while read -r name; do
            path=$(destination "$name")
            if [[ -f $path.lh-old ]]; then
                if [[ ! $path -ef $path.lh-old ]]; then
                    rm -f -- "$path.lh-new"
                    ln -- "$path.lh-old" "$path.lh-new"
                    mv -Tf -- "$path.lh-new" "$path"
                fi
            else
                rm -f -- "$path"
            fi
        done < "$tx/files"
        if [[ -f $tx/manifest ]]; then
            if [[ ! $db/manifest -ef $tx/manifest ]]; then
                ln -f -- "$tx/manifest" "$tx/next"
                mv -Tf -- "$tx/next" "$db/manifest"
            fi
        else
            rm -f -- "$db/manifest"
        fi
        if [[ -e $tx/services ]]; then
            ctl daemon-reload
            while read -r r; do
                [[ $r == agent || $r == hub ]] || die 'Invalid recovery role'
                service=localhub-$r.service
                [[ -f $units/$service ]] || continue
                if [[ -e $tx/$r.enabled ]]; then ctl enable "$service"; else ctl disable "$service" || true; fi
                if [[ -e $tx/$r.active ]]; then ctl restart "$service"; else ctl stop "$service" || true; fi
            done < "$tx/roles"
        fi
    fi
    cleanup_stage
}
if [[ -d $tx ]]; then
    [[ ! -L $tx && -O $tx ]] || die 'Unsafe transaction directory'
    rollback
fi
for name in localhub localhub-hub localhub-agent localhub-hub.service localhub-agent.service; do
    path=$(destination "$name")
    for suffix in lh-new lh-old; do
        [[ ! -e $path.$suffix && ! -L $path.$suffix ]] || die "Unexpected staging file $path.$suffix"
    done
done
declare -A managed=()
if [[ -e $db/manifest || -L $db/manifest ]]; then
    [[ -f $db/manifest && ! -L $db/manifest && -O $db/manifest ]] || die 'Unsafe manifest'
    while read -r hash name; do
        path=$(destination "$name")
        [[ -f $path && -O $path && ! -L $path ]] || die "Missing or unsafe installed file $path"
        [[ $(sha256sum < "$path") == "$hash  -" ]] || die "Modified file, refusing replacement: $path"
        managed[$name]=$hash
    done < "$db/manifest"
fi
files=()
for r in "${roles[@]}"; do
    if [[ $action != install && ! -v managed[localhub-$r] ]]; then die "$r is not installed"; fi
    files+=("localhub-$r" "localhub-$r.service")
done
if [[ $action != uninstall || $role == both || ( $role == hub && ! -v managed[localhub-agent] ) || ( $role == agent && ! -v managed[localhub-hub] ) ]]; then
    files+=(localhub)
fi
for name in "${files[@]}"; do
    path=$(destination "$name")
    [[ -v managed[$name] || ( ! -e $path && ! -L $path ) ]] || die "Refusing unmanaged destination $path"
done
if [[ $action != uninstall ]]; then
    packages=()
    for r in "${roles[@]}"; do packages+=(-p "localhub-$r"); done
    cargo build --locked --release --manifest-path "$root/Cargo.toml" --target-dir "$root/target" "${packages[@]}"
    for r in "${roles[@]}"; do
        if [[ ! -e $config/$r.conf && ! -L $config/$r.conf ]]; then
            install -m 600 "$root/deploy/$r.conf" "$config/$r.conf"
        fi
    done
    if [[ $role != agent ]]; then
        [[ -f $config/hub.conf && ! -L $config/hub.conf && -O $config/hub.conf ]] || die 'Unsafe hub configuration'
    fi
    if [[ $role != agent && ! -e $token && ! -L $token ]] && ! grep -q '^LOCALHUB_TOKEN_FILE=' "$config/hub.conf"; then
        private_dir "$(dirname "$token")"
        temp=$(mktemp "$token.XXXXXXXX")
        od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$temp"
        [[ $(stat -c %s "$temp") == 64 ]]
        sync -f "$temp"
        mv -Tn -- "$temp" "$token"
    fi
fi

mkdir "$tx"
trap 'rc=$?; trap - EXIT; if ((rc)); then rollback; fi; exit "$rc"' EXIT
trap 'exit 1' INT TERM HUP
printf '%s\n' "${roles[@]}" > "$tx/roles"
printf '%s\n' "${files[@]}" > "$tx/files"
if [[ -e $db/manifest ]]; then ln "$db/manifest" "$tx/manifest"; fi
for r in "${roles[@]}"; do
    service=localhub-$r.service
    if ((stage_only)); then
        [[ ! -v managed[localhub-$r] ]] || die '--no-start is for new roles only'
        continue
    fi
    if ctl is-enabled --quiet "$service" 2>/dev/null; then touch "$tx/$r.enabled"; fi
    if ctl is-active --quiet "$service"; then touch "$tx/$r.active"; fi
    if [[ ! -v managed[localhub-$r] && ( -e $tx/$r.active || -e $tx/$r.enabled ) ]]; then die "Unmanaged service $service"; fi
done
for name in "${files[@]}"; do
    path=$(destination "$name")
    if [[ -v managed[$name] ]]; then ln -- "$path" "$path.lh-old"; fi
    if [[ $action == uninstall ]]; then unset 'managed[$name]'; continue; fi
    case $name in
        *.service)
            r=${name#localhub-}
            sed "s/@ROLE@/${r%.service}/g" "$root/deploy/localhub@.service" > "$path.lh-new"
            ;;
        localhub) install -m 755 "$root/deploy/localhub" "$path.lh-new" ;;
        *) install -m 755 "$root/target/release/$name" "$path.lh-new" ;;
    esac
    hash=$(sha256sum < "$path.lh-new")
    managed[$name]=${hash%% *}
done
: > "$tx/next"
for name in "${!managed[@]}"; do printf '%s %s\n' "${managed[$name]}" "$name" >> "$tx/next"; done
sync -f "$bin" "$units" "$db"
touch "$tx/ready"
sync -f "$tx"
if [[ $action == uninstall ]]; then
    touch "$tx/services"
    sync -f "$tx"
    for r in "${roles[@]}"; do ctl disable --now "localhub-$r.service"; done
fi
for name in "${files[@]}"; do
    path=$(destination "$name")
    if [[ $action == uninstall ]]; then rm -- "$path"; else mv -Tf -- "$path.lh-new" "$path"; fi
done
if (( !stage_only )); then
    if [[ $action != uninstall ]]; then
        for r in "${roles[@]}"; do "$bin/localhub" "$r" check; done
    fi
    touch "$tx/services"
    sync -f "$tx"
    ctl daemon-reload
    if [[ $action != uninstall ]]; then
        for r in "${roles[@]}"; do
            service=localhub-$r.service
            ctl enable "$service"
            ctl restart "$service"
        done
        sleep 1
        for r in "${roles[@]}"; do
            ctl is-active --quiet "localhub-$r.service"
            if [[ $r == hub ]]; then "$bin/localhub" hub devices >/dev/null; fi
        done
    fi
fi
mv -Tf -- "$tx/next" "$db/manifest"
sync -f "$bin" "$units" "$db"
touch "$tx/committed"
sync -f "$tx"
cleanup_stage
trap - EXIT
echo "Completed $action for $role. Configuration and data retained."
if ((linger)); then loginctl enable-linger "$(id -un)"; fi
