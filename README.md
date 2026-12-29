# LocalHub

Linux telemetry over loopback HTTP with optional private LAN HTTPS. Requires a current stable Rust toolchain
with Cargo, a C compiler for ring and a native linker. Runs as your user. No cloud service is involved.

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
and optional hostname as SANs. Changes to these names require manual rotation.
For rotation, stop the hub, securely archive the entire hub state directory
outside the checkout, start with fresh state and repeat verification and enrollment.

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

- `crates/core` defines the v1 JSON snapshot, validation and shared configuration.
  Timestamps are Unix milliseconds, uptime is seconds, capacities are bytes,
  utilization is percent and temperatures are Celsius. Unknown readings are null.
- `crates/agent` stores a UUID in
  `${XDG_STATE_HOME:-$HOME/.local/state}/localhub/device-id`. CPU usage uses two
  aggregate /proc/stat readings 250 ms apart, excluding idle and I/O wait from
  busy time. Memory comes from /proc/meminfo. Root disk availability uses
  statvfs blocks available to ordinary users. Optional nvidia-smi has a 2 s timeout.
  The agent samples every 3 s by default (`LOCALHUB_INTERVAL_SECS`, 1–86400).
  Failed submissions trigger fresh samples after 1, 2, 4, 8, 16, then 30 s.
  SIGINT or SIGTERM stops the agent.
- `crates/hub` uses Axum and Tokio. It keeps the latest submission per UUID
  in memory for up to 256 devices. Each response includes `device_id`, `snapshot`,
  `last_seen_ms` and `online`. Treat offline readings as historical. The agent
  sends `x-localhub-interval` in seconds (default 3). Expiry is the interval
  plus twice the interval + 1 second of grace, with grace bounded to 7–60 seconds.
  The default expires after 10 seconds. Only enrolled UUIDs and SHA-256 hashes
  of random device credentials persist in the registry. Restart clears telemetry
  and returns enrolled devices offline with null snapshot and last-seen fields.

The following table covers loopback. Owner credentials authorize the private
reads, local submissions for unenrolled UUIDs, and CLI administration.

| Method and path | Access | Result |
|---|---|---|
| GET /health | Public | 200 ok |
| POST /api/v1/metrics | Bearer | Send snapshot JSON with application/json, 16 KiB maximum. Success returns 204 |
| GET /api/v1/devices | Bearer | Array of devices |
| GET /api/v1/devices/{id} | Bearer | Device by UUID or 404 |

The TLS listener exposes GET /health, POST /api/v1/pair and POST /api/v1/metrics.
A credential is valid only for its own UUID. The hub rejects non-increasing LAN
sample timestamps within a session. Limits per minute are 180 LAN requests per
source IP, 20 pairing attempts across the hub and 600 owner API requests.
Pairing codes and rate limits live in memory.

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
```
