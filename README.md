# LocalHub

LocalHub Core 3.0 is a headless Rust hub and Linux agent for telemetry and local clipboard transfer over loopback HTTP or private LAN HTTPS. Requires a current stable Rust toolchain
with Cargo, a C compiler for ring, a native linker, pkg-config and SQLite 3
development files. Check SQLite discovery with `pkg-config --modversion sqlite3`. Runs as your user. No cloud service is involved.

The optional Android monitor pairs over LAN HTTPS using `localhub hub viewer-qr` on
the owner’s trusted display. See the [Android build and pairing guide](apps/mobile/README.md).

## Local clipboard

Update the hub and agent using the [native deployment guide](DEPLOYMENT.md)
and install the [Android update](apps/mobile/README.md). Clipboard depends
on LAN HTTPS pairing. A loopback-only agent first needs its own enrolled
agent credential. A phone can use its existing viewer credential.

On the hub, identify each endpoint with `localhub hub list` for Linux
agents and `localhub hub viewer-list` for Android phones. The owner grants
clipboard access separately to each sender and recipient. Agents and
viewers keep their original monitoring permissions.

```bash
localhub hub clipboard-grant agent "$LINUX_UUID"
localhub hub clipboard-grant viewer "$PHONE_UUID"
localhub hub clipboard-list
localhub hub clipboard-revoke viewer "$PHONE_UUID"
```

On Linux, use a terminal in the same user Wayland session as the clipboard.
Install `wl-clipboard` for `wl-copy` and `wl-paste`, including on GNOME or
Niri. The commands use the enrolled agent identity and run on demand.

```bash
localhub clipboard list
localhub clipboard send viewer "$PHONE_UUID"
localhub clipboard inbox
localhub clipboard inbox --notify
localhub clipboard receive "$MESSAGE_UUID"
localhub clipboard dismiss "$MESSAGE_UUID"
```

Use `send agent "$LINUX_UUID"` for an agent recipient. The default send
reads the existing clipboard once. Use `send viewer "$PHONE_UUID" --stdin`
for text explicitly piped from another command. `inbox` lists metadata
and message IDs. `--notify` also runs `notify-send` when something is
pending, with generic copy and no message text. `receive` consumes the
message and copies it to the local clipboard. `dismiss` discards it.
If copying fails after the hub accepts a receive, ask the sender to resend.

On Android, open **Clipboard**, choose a recipient and tap **Paste & Send**.
Use **Preview**, **Copy**, or **Dismiss** on incoming messages. Copy and
paste require the app to be in the foreground.

Transfers support 1–65,536 bytes of UTF-8 text and expire after 60 seconds.
Both sides require a current clipboard grant. The trusted hub terminates
TLS and keeps pending text only in memory and removes it on acceptance, dismissal, expiry,
revocation, or restart. The Linux copy path uses memory-backed temporary
storage for `wl-copy` and passes its sensitive-content hint when
supported. The Android copy path marks the content sensitive. After a user
copies a message, the destination system and any clipboard history manager
control how long that local copy remains. Desktop clipboard tools and
notification services must be available for their corresponding actions.
See the [wl-clipboard manual](https://man.archlinux.org/man/wl-clipboard.1.en).

## Native installation and background services

See [Native deployment](DEPLOYMENT.md) for the CachyOS laptop hub, Arch
desktop agent, out-of-band fingerprint checks, NVIDIA P106-100 verification,
recovery and the physical acceptance checklist. On a fresh single machine
use the following commands as your regular user. Choose one explicit role
(`hub`, `agent` or `both`). The example starts both services on loopback.

```bash
./install.sh install --role both --dry-run
./install.sh install --role both
export PATH="$HOME/.local/bin:$PATH"
localhub hub health
localhub agent health
localhub hub devices
./install.sh status --role both
```

The installer uses a locked release build, ~/.local/bin and systemd user units
under ~/.config/systemd/user. It enables login startup. The optional
`--linger` affects the entire user account, including other user services.
LAN remains off unless configured. Use `./install.sh update --role both`
after reviewing changes. `./install.sh uninstall --role both` removes managed
software and retains configuration, credentials and history. For an unpaired
desktop, first install the agent with `--no-start` and follow the pairing
instructions. The direct binary commands below remain available for manual
operation. Avoid running a second copy alongside an installed service.

## Build and run on one computer

From the repository root in Bash, generate a private token once. Skip generation
if you already have a token. The subshell refuses to overwrite an existing file.

```bash
cargo build --release
export LOCALHUB_TOKEN_FILE="${XDG_CONFIG_HOME:-$HOME/.config}/localhub/token"
(
  set -eo pipefail
  set -C
  umask 077
  mkdir -p "$(dirname "$LOCALHUB_TOKEN_FILE")"
  od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$LOCALHUB_TOKEN_FILE"
)
target/release/localhub-agent snapshot
target/release/localhub-hub &
hub=$!
target/release/localhub-agent run &
agent=$!
sleep 3
curl -q --noproxy '*' -fsS http://127.0.0.1:8787/health
printf 'Authorization: Bearer %s\n' "$(cat "$LOCALHUB_TOKEN_FILE")" |
  curl -q --noproxy '*' -fsS -H @- http://127.0.0.1:8787/api/v1/devices
kill "$agent" "$hub"
```

Keep the token outside the repository, mode 600, and disable shell tracing.
The hub and unpaired agent read it at startup. Restart both after rotation. The standalone
snapshot command needs no token. Set `LOCALHUB_ADDR` for both processes to
change the loopback IP and port (default `127.0.0.1:8787`). The agent bypasses
proxies and refuses redirects.

## Core 3.0 commands

While the processes are running, use the hub owner's shell for the hub
commands. Run the agent check on the machine that collects telemetry.

```bash
target/release/localhub-agent doctor
target/release/localhub-hub doctor
target/release/localhub-hub status
target/release/localhub-hub inventory
read -rp 'Device UUID? ' id
target/release/localhub-hub inspect "$id"
target/release/localhub-hub rename "$id" "Workshop computer"
target/release/localhub-hub metrics "$id"
target/release/localhub-hub history "$id" 0
target/release/localhub-hub history "$id" 60
target/release/localhub-hub history "$id" 300
```

The agent checks collector availability, sample validity, available storage,
connection and credentials without submitting a heartbeat. The hub checks
owner access, the SQLite worker, retention settings and the TLS listener if
enabled. `status` includes local and enrolled devices. `list` shows enrollments.
`metrics` suppresses historical readings for offline devices.

The persistent inventory reports the owner's display name, observed
hostname and capabilities, last receipt time, clock delta and current
lifecycle. A restart keeps the inventory and marks devices disconnected
until they submit a fresh heartbeat. At the heartbeat deadline a device
becomes stale, then disconnected after another 60 seconds. `revoke UUID`
removes the enrollment and drops its pending clipboard transfers.
`forget UUID` removes an offline, unenrolled inventory entry and preserves
numeric history. Revoke an enrolled device explicitly before forgetting it.

By default, the agent omits loopback traffic and process lists. To inspect
one sample with both enabled, run the command below. To keep the settings,
use the same environment variables with `run`. Enabling process summaries
shares process names and PIDs with the owner. The collector reads process
statistics only. It never reads other processes' arguments or environment.

```bash
LOCALHUB_LOOPBACK=1 LOCALHUB_PROCESSES=1 target/release/localhub-agent snapshot
```

### Storage and sampling

Set these variables before starting the corresponding process.

| Variable | Default | Meaning |
|---|---:|---|
| Agent `LOCALHUB_INTERVAL_SECS` | 3 | Sampling interval, 1–86400 seconds |
| Hub `LOCALHUB_FINE_SECS` | 60 | Short-term bucket width, 10–3600 seconds |
| Hub `LOCALHUB_FINE_HOURS` | 24 | Short-term retention, 1–720 hours |
| Hub `LOCALHUB_COARSE_SECS` | 300 | Long-term width, greater than fine width and at most 86400 seconds |
| Hub `LOCALHUB_COARSE_HOURS` | 168 | Long-term retention, at least fine retention and at most 8760 hours |
| Hub `LOCALHUB_FLUSH_SECS` | 60 | Batch interval, 5–300 seconds |

The hub keeps up to 120 recent numeric points per device in memory. History
step 0 selects these points. Positive steps select configured bucket widths.
The SQLite file at `${XDG_STATE_HOME:-$HOME/.local/state}/localhub/hub/history.sqlite3`
stores numeric aggregates keyed by UUID. Process names, PIDs, mount paths and
raw snapshots stay out of the database. Revoking a credential stops submissions.
Historical points remain available to the owner until they expire.

When bucket widths change, the obsolete widths age out using the longest
configured retention. The same database stores inventory metadata. On
SIGINT or SIGTERM the hub stops accepting requests, closes streams, and
drains the history and inventory writer within a bounded shutdown window. An abrupt stop can lose the current
batch. If SQLite is unavailable, live telemetry and recent history can still
work. The worker retries on its batch schedule. Check the dropped sample
counter with `localhub-hub doctor` after prolonged storage problems.

See [Protocol and history queries](PROTOCOL.md) for field units, aggregation,
limits and a curl example.

## Pair two Linux computers

Run `cargo build --release` in the checkout on each machine. Keep clocks within
60 seconds of each other. Use a stable private IPv4 address on the hub.
Allow the selected TCP port only from the trusted LAN. Avoid router port
forwarding, tunnels and public DNS. No system-wide CA installation is needed.

### Desktop (hub)

Generate the owner token once as above. Stop any previous hub before starting.
Replace 192.168.1.20 with the desktop's address. Set the optional hostname
before first launch only if it resolves locally on the laptop.

```bash
export LOCALHUB_TOKEN_FILE="${XDG_CONFIG_HOME:-$HOME/.config}/localhub/token"
export LOCALHUB_LAN_ADDR=192.168.1.20:8788
# export LOCALHUB_LAN_HOST=desktop.home.arpa
target/release/localhub-hub &
hub=$!
state="${XDG_STATE_HOME:-$HOME/.local/state}/localhub/hub"
sha256sum "$state/ca.der"
```

The default owner API stays on 127.0.0.1:8787. Without `LOCALHUB_LAN_ADDR`
there is no TLS listener. The extra listener accepts private IPv4 and loopback
only, including for peers. Wildcard and public binds are rejected.

Transfer **only ca.der** to the laptop, e.g. by USB. Compare the CA SHA-256
printed on the desktop with the laptop's file hash in person or over an
independently authenticated channel. Keep identity.json (both private keys),
devices.json and the owner token on the desktop. Private files use mode 600
and the hub state directory uses 700. The five-year identity includes the IP
and optional hostname as SANs. For an address change use the
[certificate reissue and agent relocation procedure](DEPLOYMENT.md#change-the-laptop-ip).
The equivalent manual commands are `target/release/localhub-hub reissue`
and `target/release/localhub-agent relocate`. For a compromised CA, replace
the entire identity and repeat trusted enrollment.

### Laptop (agent)

Assuming you copied ca.der to your home directory, verify the file and the
live server fingerprint. Compare the second digest to **Server SHA-256** on
the desktop. Stop on any mismatch or verification error.

```bash
cd "$HOME"  # run these verification commands from home
sha256sum ca.der
openssl x509 -inform DER -in ca.der -out localhub-ca.pem
(
  set -eo pipefail
  openssl s_client -connect 192.168.1.20:8788 -verify_ip 192.168.1.20 \
    -verify_return_error -CAfile localhub-ca.pem </dev/null |
    openssl x509 -outform DER | sha256sum
)
cd -
```

On the **desktop**, run `target/release/localhub-hub code` in the same shell
as the hub. Share the displayed secret privately. Each code lasts five
minutes, works once and expires on restart. Keep it out of shell history,
command arguments, screenshots and logs.

On the **laptop**, from the repository, run the following commands.

```bash
target/release/localhub-agent pair
# Enter https://192.168.1.20:8788, the absolute path to ca.der,
# the desktop CA SHA-256 (64 hex digits), then the hidden code.
target/release/localhub-agent run &
agent=$!
```

Pairing pins the verified CA and uses standard TLS name verification. The
agent trusts only that CA for this connection, bypasses proxies and refuses
redirects. It saves the origin, CA, UUID and scoped credential together in
`$XDG_STATE_HOME/localhub/agent/enrollment.json` (default state base
`~/.local/state`). A paired agent uses HTTPS automatically. Stop it before
re-pairing. If a pairing response is lost, check the desktop list and revoke
the orphan enrollment before generating another code.

### Inspect, revoke and stop

On the desktop, use the shell with the owner token file configured.

```bash
target/release/localhub-hub list
printf 'Authorization: Bearer %s\n' "$(cat "$LOCALHUB_TOKEN_FILE")" |
  curl -q --noproxy '*' -fsS -H @- http://127.0.0.1:8787/api/v1/devices
read -rp 'UUID to revoke? ' id
target/release/localhub-hub revoke "$id"
kill "$hub"
```

On the laptop, run `kill "$agent"`. Revocation removes the server-side hash
and any current reading immediately. The old credential stays invalid after
restart. Run pair with a new code to replace it.

### Two-computer acceptance checklist

- [ ] Confirm both fingerprints independently and verify the laptop can reach
  HTTPS health using `curl -q --noproxy '*' --cacert ~/localhub-ca.pem https://192.168.1.20:8788/health`.
- [ ] Pair once. Verify the listed UUID matches the laptop and the desktop
  sees fresh readings for its hostname. Confirm device reads are absent on LAN.
- [ ] Disconnect laptop Wi-Fi for over 10 seconds at default cadence. Confirm
  offline status and fresh timestamps after reconnecting.
- [ ] Restart the desktop hub while the laptop is disconnected. Verify the
  enrollment remains offline with a null snapshot until the laptop reconnects.
- [ ] Revoke while the laptop is running. Confirm HTTP 401, including after
  another hub restart. Stop both processes.


## Architecture and protocol

- Linux agents collect telemetry in bounded worker groups. They send a
  fresh sample every three seconds by default and back off with jitter
  during network failure. The agent reports collector timeouts separately
  from absent hardware.
- The Rust hub owns authentication, the device inventory, aggregation and
  ephemeral clipboard delivery. Axum and Tokio serve the loopback owner
  listener and the optionally enabled LAN HTTPS listener. One SQLite worker
  batches history and observed inventory changes. Owner names and inventory
  removal are acknowledged after a durable database write.
- The SQLite migration is additive. Credential hashes still live in the
  existing private files so Phase 7 can read the same authorizations on
  rollback. SQLite inventory state is reconciled against the authoritative
  enrollments at boot. Live snapshots and pending clipboard transfers are
  process-local. History and last-observation metadata survive a clean
  restart.
- Optional discovery advertises the bound private HTTPS endpoint with
  DNS-SD. Backing addresses remain subject to the enrollment's CA and
  hostname validation. The owner controls the bind address and can
  reissue a server certificate under the same CA when the address changes.
- Clients use the same [v1 API](PROTOCOL.md). The optional Android client
  keeps its existing paths. New viewers can use the client-neutral
  `/viewer/v1` routes. Realtime consumers start with an SSE snapshot and
  process bounded updates. Polling remains available for older clients.

## Verify

Install rustfmt and Clippy with your Rust toolchain. The live integration test
uses Bash, curl, coreutils, grep, sed and ps. It starts isolated release processes,
checks authentication, payload limits, UUID reuse, reconnects and expiry, and
prints a sample plus RSS in KiB and lifetime CPU percentages. The LAN test
also needs jq, OpenSSL and truncate. It simulates two profiles on loopback,
checks TLS, enrollment, scope, slow heartbeat, restart and revocation, and
measures an HTTPS POST using curl. HTTP byte counts exclude TLS and TCP/IP.

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
bash tests/live.sh
bash tests/lan.sh
bash tests/core.sh
bash tests/reliability.sh
```

Run `bash tests/deploy.sh` in a logged-in systemd session with dependencies
cached. It creates a disposable home, remaps unit names and enables only
temporary runtime units. It deliberately crashes these test services,
interrupts an installer copy, checks automatic recovery and removes its units.
It leaves account linger unchanged. Run `cargo audit` with cargo-audit
installed separately to check Cargo.lock against current RustSec advisories.

The Core suite uses the sqlite3 CLI and jq. It exercises both v1 formats,
bounded queries, abrupt termination, database outage and recovery in a
temporary state directory. Run the optional ten-minute profile with iproute2
(`ss`), awk, sqlite3 and a disk-backed checkout.

```bash
bash tests/profile.sh > target/profile.log
awk -f tests/profile.awk target/profile.log
```

The profile runs one TLS agent with a three-second interval on loopback.
It samples process RSS, CPU ticks, storage writes and TCP byte counters every
ten seconds. The summary requires a single uninterrupted connection. Measurements
exclude initial pairing and final shutdown. TCP counters include encrypted
payload and exclude packet headers.

To repeat the mixed-version test without changing the checkout, build the
Phase 2 commit in a temporary directory and pass its release directory to
the script. The script enrolls once, tests both upgrade orders over TLS and
checks the advanced fields after both processes are upgraded.

```bash
old=$(mktemp -d)
git archive 00b42cf Cargo.toml Cargo.lock crates | tar -x -C "$old"
cargo build --locked --release --manifest-path "$old/Cargo.toml"
bash tests/upgrade.sh "$old/target/release"
```

To test the Core 2.0 upgrade, use commit `c76f3a6` instead and run
`bash tests/upgrade.sh "$old/target/release" core` with that build.

### Core 3.0 release checks

```bash
bash tests/clipboard.sh
LOCALHUB_TEST_MOBILE=1 bash tests/viewer.sh
bash tests/viewer-qr.sh YOUR_PRIVATE_IPV4
bash tests/discovery.sh YOUR_PRIVATE_IPV4
python3 tests/core3.py /path/to/phase7/localhub-hub
python3 tests/load.py target/release/localhub-hub
```

The Core 3.0 harness runs a Phase 7 hub, migrates the same state, rolls
back, and starts Core 3.0 again. It checks persistent metadata, concurrent
heartbeats, authorization, event scopes, failed SQLite writes, and
history retention after forget. The mobile transport harness exercises
the existing Android API against the new hub without altering the app.

### Measured release profile

One Linux laptop, one hub and one paired agent over loopback TLS. Both runs
used three-second sampling, process summaries disabled, 61 observations and
a continuous TCP connection. CPU is the change in process ticks as a share
of one core. RSS is the sum of both processes, including shared pages.

| Measurement | Phase 2 (00b42cf) | Core 2.0 (6a5263b) |
|---|---:|---:|
| Elapsed seconds | 602.16 | 602.27 |
| Mean hub RSS, KiB | 6,629.9 | 9,101.0 |
| Mean agent RSS, KiB | 6,202.0 | 6,776.9 |
| Mean combined RSS, MiB | 12.53 | 15.51 |
| Peak sampled combined RSS, MiB | 12.54 | 15.52 |
| Hub CPU | 0.0083% | 0.0183% |
| Agent CPU | 0.0399% | 0.2806% |
| Hub write_bytes | 0 | 2,113,536 |
| Agent write_bytes | 0 | 0 |
| Agent TCP bytes sent | 135,884 | 617,341 |
| Agent TCP bytes received | 17,200 | 17,286 |
| Bidirectional bytes/s | 254.2 | 1,053.7 |

The Phase 2 temporary state was on tmpfs. Core 2.0 used disk-backed Btrfs
to measure SQLite activity. Linux /proc/PID/io write_bytes reflects storage
accounting, which varies with the filesystem. The Core run ended with a
12,288-byte database, 11 fine buckets, 3 coarse buckets and zero reported
drops. These runs used real local sensors and simulated the network peer.
They do not measure Wi-Fi overhead or two physical computers.

### Phase 4 comparison

The Phase 4 profile repeated the Core 2.0 workload with the same
`tests/profile.sh` script on Btrfs. It measures the two release processes
directly, excluding the user manager, journal and installation activity.

| Measurement | Core 2.0 | Phase 4 |
|---|---:|---:|
| Seconds | 602.27 | 601.88 |
| Combined RSS mean / sampled peak, MiB | 15.51 / 15.52 | 15.65 / 15.68 |
| Hub CPU, % of one core | 0.0183 | 0.0150 |
| Agent CPU, % of one core | 0.2806 | 0.2658 |
| Hub storage writes, bytes | 2,113,536 | 1,966,080 |
| Agent storage writes, bytes | 0 | 0 |
| Agent TLS TCP bytes sent / received | 617,341 / 17,286 | 609,287 / 17,200 |
| Bidirectional bytes/s | 1,053.7 | 1,040.9 |

Phase 4 recorded 61 observations, 11 one-minute buckets, 3 five-minute
buckets and zero history drops. These are single runs on one laptop.
See the [release verification notes](DEPLOYMENT.md#release-verification-scope)
for the systemd and security checks and their limitations.

### Core 3.0 sustained load comparison

The comparison uses the release binaries from Phase 4 (`a5d3dfd`) and
Core 3.0 on one AMD Ryzen 5 7430U host with Linux 7.4.0, SQLite 3.55.0
and Btrfs. Each load point ran for about 75 seconds after warmup, with a
three-second heartbeat and a ten-second SQLite batch interval. The hub
received one owner device-list request per second. The fixture pre-seeds
random test enrollments and gives each **simulated** agent its own loopback
source address and persistent, CA-verified HTTPS connection. The fixture
measures hub processing and storage with synthetic readings. The agent
collector, an SSE subscriber and a physical LAN are outside the load
measurement.

CPU is a share of one logical CPU measured from process ticks. RSS is
the largest sample, taken once a second. TCP byte counters cover the
simulated agents' TLS connections from the client socket's perspective.
SQLite growth compares the file and any sidecars after warmup and at the
end of the same window. The request latency values include loopback TLS
I/O from the client. These single-run measurements can vary with system
load and SQLite bucket boundaries.

To repeat the comparison with the default load durations, build the
Phase 4 release hub in a separate checkout and run the same driver for
both binaries.

```bash
old=$(mktemp -d)
git archive a5d3dfd Cargo.toml Cargo.lock crates | tar -x -C "$old"
cargo build --release --locked --manifest-path "$old/Cargo.toml"
python3 tests/load.py "$old/target/release/localhub-hub"
python3 tests/load.py target/release/localhub-hub
python3 tests/load.py "$old/target/release/localhub-hub" --counts 0 --seconds 30
python3 tests/load.py target/release/localhub-hub --counts 0 --seconds 30
```

| Simulated agents | Phase 4 RSS KiB | Core 3.0 RSS KiB | Phase 4 CPU | Core 3.0 CPU | Phase 4 POST p95 ms | Core 3.0 POST p95 ms | Phase 4 owner GET p95 ms | Core 3.0 owner GET p95 ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 9,212 | 10,712 | 0.053% | 0.053% | 1.031 | 1.481 | 0.965 | 1.490 |
| 5 | 9,080 | 10,736 | 0.093% | 0.093% | 1.051 | 1.106 | 0.966 | 1.073 |
| 10 | 9,396 | 10,828 | 0.146% | 0.146% | 1.083 | 1.028 | 0.953 | 0.898 |
| 25 | 10,140 | 11,364 | 0.293% | 0.346% | 1.639 | 1.064 | 1.318 | 1.025 |

| Simulated agents | Phase 4 TLS bytes sent / received | Core 3.0 TLS bytes sent / received | Phase 4 SQLite growth / final KiB | Core 3.0 SQLite growth / final KiB |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 15,525 / 2,150 | 15,525 / 2,150 | 0 / 12 | 0 / 16 |
| 5 | 77,625 / 10,750 | 77,625 / 10,750 | 0 / 12 | 0 / 16 |
| 10 | 155,250 / 21,500 | 155,250 / 21,500 | 8 / 20 | 8 / 24 |
| 25 | 388,746 / 53,836 | 388,746 / 53,836 | 28 / 40 | 24 / 40 |

| Idle hub over 30.02 s | Peak RSS KiB | Observed CPU | SQLite file KiB |
| --- | ---: | ---: | ---: |
| Phase 4 | 8,872 | 0.000% | 12 |
| Core 3.0 | 9,804 | 0.000% | 16 |

Core 3.0 used 932 KiB more idle RSS. Neither idle run accumulated a CPU
tick during the measured window. At 25 simulated agents, Core 3.0 used
1,224 KiB more peak RSS and 0.053 percentage points more hub CPU. The final
SQLite size and measured TLS traffic at that load were equal. POST p95 was
1.064 ms in the Core 3.0 run and 1.639 ms in the Phase 4 run. The one-agent
Core 3.0 run had higher tail latency than Phase 4. Treat these as observed
runs rather than latency guarantees.
