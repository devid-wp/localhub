# Native deployment on CachyOS and Arch Linux

Run commands as the desktop user, from a trusted copy of this repository on
each computer. Use Bash. The installer builds the locked release locally.
It does not install OS packages, change network policy, run as root or expose
administration over the LAN. Cargo may fetch missing dependencies. Set
`CARGO_NET_OFFLINE=true` if the locked crates are already cached.

## Before installing

Use a current stable Rust toolchain, native C toolchain, Bash, coreutils,
util-linux (flock) and systemd with a user session. Use systemd 254 or
newer for [stepped restart delays](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html).
The hub needs pkg-config and system SQLite. Prefer SQLite 3.54.0 or later
for [RUSTSEC-2026-0459](https://rustsec.org/advisories/RUSTSEC-2026-0459.html).
The verification commands also use OpenSSL, curl and jq.

```bash
cargo --version
cc --version
systemctl --version
systemctl --user is-system-running
command -v flock
pkg-config --modversion sqlite3  # hub
export PATH="$HOME/.local/bin:$PATH"
```

Stop any manually launched old hub or agent before activating its service.
Keep your existing state directory. If you previously used custom state or
token paths, put the **absolute paths** in the role configuration before
activation. Use `--no-start` on first install to prepare files. The examples
below assume default home and XDG paths.

## CachyOS laptop as hub

```bash
./install.sh install --role hub --dry-run
./install.sh install --role hub
localhub hub status
localhub hub health
ip -brief -4 address
```

The initial installation is loopback-only. Choose a private address already
assigned to the laptop. A DHCP reservation helps keep it stable. The
example uses 192.168.1.20. On a fresh install, enable the LAN line once.

```bash
cfg="$HOME/.config/localhub/hub.conf"
sed -i 's/^# LOCALHUB_LAN_ADDR=.*/LOCALHUB_LAN_ADDR=192.168.1.20:8788/' "$cfg"
chmod 600 "$cfg"
localhub hub check
localhub hub restart
localhub hub health
localhub hub logs
state="${XDG_STATE_HOME:-$HOME/.local/state}/localhub/hub"
sha256sum "$state/ca.der"
```

Optionally enable `LOCALHUB_LAN_HOST` before the first TLS startup if you
have reliable local name resolution. The address and hostname become
certificate SANs. If the address is temporarily absent, the hub still serves
loopback and retries the chosen address with delays capped at 30 seconds.
Only allow the chosen port from trusted LAN peers. Never forward it through
the router. Use a trusted network, since a private IP alone cannot identify
the network.

Copy **only ca.der** to the desktop via a trusted channel such as USB.
Read the CA and server SHA-256 values in the laptop's journal and compare
them in person. Never transfer identity.json, devices.json or the owner token.

## Arch desktop as agent — Ryzen 3 2200G and NVIDIA P106-100

```bash
export PATH="$HOME/.local/bin:$PATH"
./install.sh install --role agent --dry-run
./install.sh install --role agent --no-start
sha256sum "$HOME/ca.der"
openssl x509 -inform DER -in "$HOME/ca.der" -out "$HOME/localhub-ca.pem"
(
  set -eo pipefail
  openssl s_client -connect 192.168.1.20:8788 -verify_ip 192.168.1.20 \
    -verify_return_error -CAfile "$HOME/localhub-ca.pem" </dev/null |
    openssl x509 -outform DER | sha256sum
)
curl -q --noproxy '*' --cacert "$HOME/localhub-ca.pem" -fsS https://192.168.1.20:8788/health
```

Stop on any certificate failure or fingerprint mismatch. On the laptop run
`localhub hub code` privately, with shell tracing off. The code works once
and expires after five minutes. On the desktop run the following.

```bash
localhub agent pair
# Enter https://192.168.1.20:8788, the absolute ca.der path,
# the laptop's CA fingerprint, then the code at the hidden prompt.
./install.sh install --role agent
localhub agent status
localhub agent health
```

An already enrolled agent can skip pairing and install directly. A standalone
agent with no enrollment or loopback token will fail its startup check.

### Verify hardware on the desktop

Use the appropriate installed NVIDIA driver for the P106-100 and check
that the service user can run [nvidia-smi](https://docs.nvidia.com/deploy/nvidia-smi/index.html).
LocalHub never installs drivers or changes GPU settings.

```bash
command -v nvidia-smi
nvidia-smi -L
nvidia-smi --query-gpu=index,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,fan.speed --format=csv,noheader,nounits
localhub agent snapshot | jq '{cpu_percent,nvidia,advanced:(.advanced|{cores,temperatures,graphics,interfaces})}'
```

Compare the NVIDIA index, VRAM totals (MiB in the tool, bytes in JSON),
temperature and load. Instantaneous readings change between calls. The unit
uses /usr/local/bin, /usr/bin and /bin. Missing or unsupported readings
remain null. The Ryzen integrated GPU appears separately if the kernel
exposes its AMD counters.

### Owner acceptance checklist

On the laptop run the following with the desktop UUID shown by `devices`.

```bash
localhub hub devices
read -rp 'Desktop UUID? ' id
localhub hub metrics "$id"
localhub hub history "$id" 60
```

- [ ] Confirm the hostname and NVIDIA readings belong to the physical desktop.
- [ ] Disconnect desktop networking for over 10 seconds at default sampling.
  Confirm offline state, reconnect and check that timestamps advance again.
- [ ] Suspend the laptop, resume after more than 10 seconds with the desktop
  disconnected and check offline state. Reconnect and verify fresh samples.
- [ ] Wait for a history batch, reboot each computer, then sign in. Check
  health, the unchanged UUID, history and automatic reconnection. Test
  before login only if linger was explicitly enabled and home is available.
- [ ] Last, run `localhub hub revoke "$id"` on the laptop. Verify that
  `localhub agent health` fails with 401 even after a hub restart. To
  restore service, stop the agent, pair with a fresh code and start it.

- [ ] Rename the agent with `localhub hub rename "$id" "Desktop"`.
  Restart only the hub and inspect the retained name and last receipt.
  Confirm that an offline device stays disconnected until authenticated
  telemetry resumes.
- [ ] With discovery enabled, move the hub to a different private address.
  Reconfigure the bind and reissue the leaf certificate under the existing
  CA, then check the agent with its saved .local origin. Confirm there is
  one device UUID and live timestamps resume. Repeat with discovery
  disabled to check the manual path.
- [ ] Open an existing Android installation against Core 3.0. Confirm the
  dashboard, history and opt-in clipboard behavior with its saved
  credential. Test a fresh QR only on a test enrollment.

These are manual checks. Automated tests run on one machine.

## Administration and recovery

Use `hub`, `agent` or `both` for the installer. Use a single role with the
local CLI. For a single machine with both roles and no prior enrollment,
run `./install.sh install --role both`. A saved enrollment takes precedence
over the local token.

```bash
./install.sh status --role both
./install.sh update --role both --dry-run
./install.sh update --role both
localhub hub check
localhub hub health
localhub hub logs
localhub agent logs
localhub agent stop
localhub agent start
localhub agent restart
```

The CLI and selected binaries live under ~/.local/bin. User services in
~/.config/systemd/user are enabled at login. Edit ~/.config/localhub/hub.conf
or agent.conf, then run `localhub ROLE check` and `localhub ROLE restart`.
Use one literal KEY=value per line without shell quotes or expansion. Comments
begin with #. The CLI clears inherited LOCALHUB_* variables. Add the settings
from the [sampling table](README.md#storage-and-sampling) to the appropriate
file. Set XDG_STATE_HOME and LOCALHUB_TOKEN_FILE explicitly there if required.
Keep configuration and credential files at mode 600, private state directories
at 700. The default owner token is created once on hub installation.

The services use SIGTERM with a 12-second stop deadline. On failure, restart
delays increase from 2 to 60 seconds. Units also limit tasks, open files and
memory. Check `systemctl --user show localhub-agent.service -p NRestarts -p Result`
after a failure. After fixing configuration, use `systemctl --user reset-failed
localhub-agent.service` and `localhub agent start` if start limiting engaged.
A successful process start does not imply the remote network is reachable.
Use health to check end-to-end credentials and TLS. The agent retries without
accumulating offline samples. The hub retries failed SQLite batches with
[bounded buffering](PROTOCOL.md). Check free space and hub health after
an outage. Abrupt loss of power can lose the latest unflushed batch.

### Optional LAN discovery

Discovery is off by default. To advertise a private HTTPS listener, use
a stable `LOCALHUB_LAN_HOST` such as `workshop-hub.local` in its
certificate and set `LOCALHUB_DISCOVERY=1` in hub.conf. Reissue the server
certificate under the same CA if adding the hostname to an existing hub.
The hub announces only the bound private IPv4 endpoint and DNS-SD
protocol version. Keep the LAN port restricted to the trusted network.

On an agent, use `localhub agent discover` to list unverified candidates.
Enroll with the existing out-of-band CA check and one-time code. Set
`LOCALHUB_DISCOVERY=1` in agent.conf and use `localhub agent relocate`
to save the stable `https://workshop-hub.local:8788` origin if this
agent was enrolled with an IP literal. The agent tries the enrolled
hostname, then matches DNS-SD candidates to that hostname and rechecks
the original CA, TLS name and device credential. A verified port or
address change can recover without replacing the saved credential.
Manual IP configuration and existing QR pairing remain available.

### Change the laptop IP

For a permanent change, stop the hub, edit the LAN address in hub.conf,
then reissue just the server certificate under the same CA. Do this only
when the original CA is still trusted. Reissue needs exclusive access to
the hub directory and updates the server fingerprint.

```bash
localhub hub stop
# Edit ~/.config/localhub/hub.conf with the new private address.
localhub hub reissue
localhub hub start
localhub hub health
```

Compare the new server fingerprint on the desktop using the verification
commands above with the new IP. An enrolled hostname still in the SAN can
reconnect via updated local DNS or opt-in discovery. If the agent uses
a fixed IP origin, run the following on
the desktop. A failed TLS or credential check leaves the enrollment unchanged.

```bash
localhub agent stop
localhub agent relocate
localhub agent start
localhub agent health
```

### Linger and removal

For pre-login operation, opt in with `./install.sh install --role hub --linger`
or choose agent on the desktop. This invokes `loginctl enable-linger` for
the current user and may require local authorization. [Linger](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html)
starts the entire user manager at boot and keeps it alive after logout.
Other enabled user services can also run, consuming resources and exposing
their configured listeners. Login-unlocked home directories may be inaccessible
at boot. Inspect or reverse this account-wide setting explicitly.

```bash
loginctl show-user "$(id -un)" -p Linger
loginctl disable-linger "$(id -un)"
```

Updates check installed hashes and refuse unmanaged or edited destinations.
A deployment lock serializes changes. The installer stages files on the
destination filesystems, keeps hard-linked backups, atomically replaces each
file and validates selected services. A failed startup restores the previous
files and service states. After interrupted deployment rerun the same command
to recover the journal under ~/.local/share/localhub-install before retrying.
Each rename is atomic. The entire multi-file change is recoverable, with a
possible mixed version window until recovery. Configuration and database
contents are outside binary rollback. Back up important state before upgrading.

```bash
./install.sh uninstall --role agent
./install.sh uninstall --role hub
```

Uninstall stops and disables selected units and removes managed software.
It retains configuration, token, keys, enrollments, database and linger setting.
Revoke a retired device on its hub before uninstalling. No data purge is provided.

## Release verification scope

The deployment test uses the logged-in user's real service manager with
temporary unit names, a temporary home and runtime-only enablement. It
verifies immediate startup, automatic restarts, invalid configuration,
interrupted replacement, failed activation rollback, repeat installation,
uninstall and checksums of surviving credentials. A killed installer models
interruption. It does not reproduce hardware power loss. The network tests
exercise TLS, revocation, compatibility and address changes on loopback.
No firewall, persistent user unit or account linger change is part of the tests.

The Phase 4 review addressed the following issues.

- Strict owner-only regular-file checks now reject symlinks, multiple hard
  links and foreign owners for credentials. Reads are bounded. Avoid shared
  writable directories and protect the account and its home directory.
- Server startup verifies the certificate against the saved CA and configured
  names. Reissue keeps the CA. Agent relocation validates the saved CA,
  new name and scoped authorization before committing a new URL.
- Heartbeat and unused pairing-code timeouts use Linux CLOCK_BOOTTIME, which
  advances during suspend. The agent retains its bounded retry policy.
- Cargo audit 0.23.0 flagged the bundled SQLite version in libsqlite3-sys
  0.36.0. The tested hub actually linked system SQLite 3.55.0. The updated
  lock uses rusqlite 0.41.1 and libsqlite3-sys 0.39.1. The final scan of
  197 dependencies returned zero vulnerabilities and zero warnings against
  RustSec revision a55cc7fefab101e5223852f9110e3f61692a139b. This scan does
  not cover system packages. Check the SQLite version on each hub machine.

Core 3.0 was exercised with real release hub and agent processes and the same
isolated user-service deployment test. A Phase 7 hub prepared the migration
fixture. The Core 3.0 hub migrated it, the Phase 7 hub reopened it, and
Core 3.0 reopened it again. The suite checked durable naming, unchanged
credential bytes, history after forgetting, overlapping heartbeat replay,
SQLite write failure, SSE role isolation and the subscriber limit. The
discovery test used a private IPv4 interface and verified a hub restart
with a new LAN port. The existing viewer, QR and clipboard clients were
exercised through their original API paths on Linux. Physical phone and
two-host address-change checks remain on the acceptance checklist.

The Core 3.0 native lockfile passed cargo-audit 0.23.0 against the updated
RustSec database. The scan covered 208 Cargo dependencies. See
[benchmarks](README.md#core-30-sustained-load-comparison) for the build
comparison and test conditions.
