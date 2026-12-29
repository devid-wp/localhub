# LocalHub

Local Linux telemetry over loopback HTTP. Requires a current stable Rust toolchain
with Cargo and a native linker. Runs as your user. No cloud service is involved.

## Build and run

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
Both processes read it at startup. Restart both after rotation. The standalone
snapshot command needs no token. Set `LOCALHUB_ADDR` for both processes to
change the loopback IP and port (default `127.0.0.1:8787`). The agent bypasses
proxies and refuses redirects.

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
  in memory for up to 256 devices. Each device response contains `snapshot`,
  `last_seen_ms` and `online`. A device goes offline 10 s after receipt, so use
  a shorter interval for continuous presence. Restarting clears all records.

| Method and path | Access | Result |
|---|---|---|
| GET /health | Public | 200 ok |
| POST /api/v1/metrics | Bearer | Send snapshot JSON with application/json, 16 KiB maximum. Success returns 204 |
| GET /api/v1/devices | Bearer | Array of devices |
| GET /api/v1/devices/{id} | Bearer | Device by UUID or 404 |

## Verify

Install rustfmt and Clippy with your Rust toolchain. The live integration test
uses Bash, curl, coreutils, grep, sed and ps. It starts isolated release processes,
checks authentication, payload limits, UUID reuse, reconnects and expiry, and
prints a sample plus RSS in KiB and lifetime CPU percentages.

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
bash tests/live.sh
```
