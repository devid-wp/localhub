# LocalHub v1 API

## Transport and authorization

The owner uses the authenticated loopback API. The separately enabled LAN
listener requires verified HTTPS. See the [pairing procedure](README.md#pair-two-linux-computers).
Send a single `Authorization: Bearer <credential>` header. Keep credentials
out of URLs, command arguments and debug logs.

| Request | Loopback | LAN TLS |
|---|---|---|
| GET /health | Public | Public |
| POST /api/v1/metrics | Owner, unenrolled UUID only | Device, own UUID only |
| GET /api/v1/devices | Owner | Absent |
| GET /api/v1/devices/{id} | Owner | Absent |
| GET /api/v1/devices/{id}/history | Owner | Absent |
| HEAD /api/v1/identity/{id} | Absent | Device, own UUID only |
| POST /api/v1/pair | Absent | One-use pairing code |
| POST /admin/code, GET /admin/devices, DELETE /admin/devices/{id}, GET /admin/history | Owner | Absent |

The identity check returns 204 for a valid credential and 401 otherwise.
It neither updates last seen nor returns a snapshot. The local agent's
`relocate` command uses this check with the saved CA and device credential
before replacing the origin. On success it includes `x-localhub-server-time-ms`. Pairing accepts a JSON
object with `device_id` and `code`, and returns the scoped token once. Use
the interactive agent command to perform this exchange.

## Submission

Use `Content-Type: application/json`. The body limit is 16 KiB. Set
`x-localhub-interval` to the integer sampling interval in seconds (1–86400,
default 3). Successful submission returns 204. The hub rejects invalid
intervals (400), authentication failures (401), owner writes to an enrolled
identity (403), repeated or older timestamps while a LAN device is healthy or has a recent persisted heartbeat (409), oversized bodies (413), invalid fields or samples more than
60 seconds from the hub clock (422), and rate-limited requests (429).

Agents may also send one `x-localhub-collector` header. Its value is a
comma-separated list of `group:failure` observations. Groups are
`base`, `rates`, `mounts`, `temperatures`, `batteries`, `graphics`
and `nvidia`. Failures are `busy`, `timeout` and `failed`. Duplicate
groups, unsupported values and headers over 160 bytes return 400 for a
new submission. The owner inventory shows these observations. A hardware
reading can be absent without any collector failure.

Send a JSON object with `version: 1`, a non-nil `device_id` UUID, and
`sampled_at_ms` in Unix milliseconds. The original fields remain available.

| Field | Meaning |
|---|---|
| hostname, os, kernel | Host name, OS display name, kernel release |
| uptime_seconds | Whole seconds since boot |
| cpu_percent | Aggregate busy share, 0–100 |
| ram, swap, root_disk | Objects with total_bytes and available_bytes |
| nvidia | Legacy list with utilization_percent, vram_used_bytes, vram_total_bytes and temperature_c |

The optional `advanced` object extends v1. Older agents can continue sending
the original shape. When a hub returns 413 or 422, the agent retries that
sample once with the original fields only. Very large inventories may therefore
lose advanced detail in transit. Upgrade the hub first. Use `snapshot` to see
the full local reading and `doctor` to inspect serialized size. Unknown JSON
fields are rejected. Unavailable measurements are null. A successful inventory
with no eligible entries can be an empty array.

### Advanced fields

| Field | Contents and units |
|---|---|
| cores | Logical CPU id, busy percent and scaling frequency_khz |
| load | Linux load averages over 1, 5, 15 minutes |
| temperatures | CPU sensor labels and celsius from hwmon or thermal zones |
| ram_used_bytes, swap_used_bytes | Total minus available or free bytes |
| memory_psi, io_psi | Each has some and full arrays of 10, 60, 300 second stall percentages |
| mounts | path, fs_type, total_bytes, free_bytes and available_bytes for ordinary users |
| disks | Block name, read_bps and write_bps in bytes per second |
| interfaces | Interface name, kernel operational state, rx_bps and tx_bps in bytes per second |
| graphics | AMD card or NVIDIA index name, utilization percent, used_bytes and total_bytes of VRAM, celsius, watts, fan_rpm and fan_percent |
| batteries | Battery name, capacity percent, kernel status and watts (power magnitude) |
| processes | Optional cpu and ram lists of up to five entries each, with pid, name, cpu_percent and rss_bytes |

The collector uses monotonic time between frames. The first frame pair has a
250 ms sampling delay. New devices, missing counters, zero elapsed time and
backward counters produce null rates. CPU accounting uses the first eight
/proc/stat fields. Idle and I/O wait do not count toward busy time. A process
can exceed 100% on multiple logical CPUs. PID and kernel start time identify
the same process across samples. The scan considers up to 32,768 readable
process entries and uses only /proc/PID/stat. The setting is off by default.

Storage enumeration covers root, device-backed mounts and selected local and
network filesystems. Free space includes reserved blocks. Available space
excludes blocks unavailable to the current user. Disk counters exclude
partitions, loop devices and ram disks. Stacked devices and multiple mounts
can describe the same storage. Avoid treating their sum as unique physical
capacity. A disk sector counter unit represents 512 bytes. Network enumeration
excludes lo unless enabled explicitly.

The agent bounds individual blocking worker groups to 1.5 seconds per
request and the optional nvidia-smi process to 2 seconds. A stalled kernel
operation may continue in its dedicated worker. Each group has a one-request
mailbox and late replies are discarded. Sensor availability varies by driver.
NVIDIA fan speed is a percentage, AMD hwmon reports RPM where present.
Battery watts come from power_now or the magnitude of current times voltage.

Kernel references cover [disk counters](https://docs.kernel.org/block/stat.html),
[pressure stall information](https://docs.kernel.org/accounting/psi.html),
[hardware monitoring](https://docs.kernel.org/hwmon/sysfs-interface.html) and
[power supply units](https://docs.kernel.org/power/power_supply_class.html).

## Device state

A device view contains `device_id`, `last_seen_ms`, `online` and `snapshot`.
Last seen is receipt time at the hub. Expiry uses Linux CLOCK_BOOTTIME, which includes suspend time, with a timeout
of `interval + clamp(2 * interval + 1, 7, 60)` seconds. When offline, any
remaining snapshot is historical. On restart only enrolled devices reappear
in the device list. They begin offline with null last-seen and snapshot fields.
Numeric history is queried separately by UUID, including for offline devices.

## Persistent inventory

| Listener | Method and path | Result |
| --- | --- | --- |
| Loopback, owner | `GET /api/v1/registry` | Inventory with retained revoked entries |
| Loopback, owner | `GET /api/v1/registry/{id}` | One inventory record or 404 |
| Loopback, owner | `POST /api/v1/registry/{id}` | Rename using `{"name":"Workshop"}` |
| Loopback, owner | `DELETE /api/v1/registry/{id}` | Forget offline, unenrolled metadata |
| LAN HTTPS, viewer | `GET /viewer/v1/registry` | Visible devices with public metadata |

A record includes a display name, observed hostname, last receipt time,
observed capability flags and lifecycle state. Owner records also include
the enrollment kind, authorization status, collector failures, stale
sample indicator and an estimated clock delta. The delta is the client's
sample timestamp minus the hub's receipt timestamp, so it includes transit
and collection delay. `healthy` requires a fresh heartbeat within the
advertised timeout. `stale` covers the following 60 seconds.
`disconnected` covers a longer outage and devices that have yet to
send a heartbeat in this hub process. `revoked` is visible to owners.
Legacy polling keeps its original fields and nulls until a new sample.

Rename and forget return 204 after committing to SQLite, or 503 if storage
cannot accept the change. Forget returns 409 while an enrollment exists
or the local device is healthy. Revoke the enrollment explicitly to
invalidate credentials and its clipboard capability. Forgetting or
revoking preserves numeric history. The inventory bounds retired
records separately from active devices. An abrupt stop can lose the
unflushed observations in the current batch.

## Server-sent events

Use authenticated `GET /api/v1/events` on owner loopback or
`GET /viewer/v1/events` over LAN HTTPS with a viewer credential.
`/mobile/v1/events` uses the same viewer handler. Use an HTTP stream
client that can set an Authorization header. Browser clients can read
the stream with authenticated `fetch`. The server accepts credentials
through the bearer header.

Each connection starts with a `snapshot` containing `devices` and
`storage_ready`. Subsequent JSON frames use these event names.

| Event | Meaning |
| --- | --- |
| `telemetry` | Compact current metrics for a device, suitable for refreshing its live view |
| `device` | Lifecycle or display-name update, including `state: "removed"` for a device that leaves the view |
| `capabilities` | Observed telemetry capabilities changed |
| `hub` | SQLite readiness changed |
| `registry` | Owner-only administrative inventory notification |
| `resync` | Subscriber fell behind. Reconnect for a fresh snapshot |

The stream keeps at most 128 pending change hints in a shared ring, with
up to 16 connections per role. Expiry checks run about once a second
for active subscribers. Reconnect begins with a fresh snapshot. Hints
may describe a newer observation than the one that triggered the frame.
Polling device, inventory and history endpoints remains the fallback.
Viewer streams omit credential material, owner administrative events
and clipboard content. An open viewer stream ends when its credential
is revoked. TLS and LAN rate limits also apply to stream connections.

## GET /api/v1/devices/{id}/history

Run in the owner's shell. This example retrieves up to 60 one-minute buckets.

```bash
read -rp 'Device UUID? ' id
printf 'Authorization: Bearer %s\n' "$(cat "$LOCALHUB_TOKEN_FILE")" |
  curl -q --noproxy '*' -fsS -H @- \
    "http://${LOCALHUB_ADDR:-127.0.0.1:8787}/api/v1/devices/$id/history?step=60&limit=60"
```

| Query parameter | Rule |
|---|---|
| step | 0 for recent points, otherwise a configured width in seconds. Defaults to the fine tier |
| from_ms | Inclusive start. Defaults to the smaller of the retention span and seven days before the end |
| to_ms | Inclusive end. Defaults to the hub's current Unix millisecond clock |
| limit | 1–360, default 120 |

Results select the newest matching points and return them oldest first.
The maximum requested span is 31 days. Earlier data is clipped to retention.
For older pages set to_ms to one less than the earliest returned at_ms and
adjust from_ms accordingly. Future end times, unsupported tiers and invalid
bounds return 400. A valid empty query returns an empty JSON array. A busy
or unavailable history worker can return 503. Recent queries can still work
with SQLite offline.

Each point contains `at_ms`, `samples` and `mean`. A step-0 point uses the
hub receipt timestamp and a count of 1. Aggregate timestamps are bucket starts,
aligned to multiples of the step since the Unix epoch. Time filters apply to
these timestamps. The current bucket is partial and can change. Both tiers
accumulate incoming samples independently, using an arithmetic mean per field.
Missing values contribute neither zero nor weight. Fields with no measurements
are null. There is no interpolation during outages.

| Mean fields | Per-sample calculation |
|---|---|
| cpu_percent, ram_used_bytes, swap_used_bytes, root_available_bytes | Aggregate CPU and capacity readings |
| load_1m, memory_some_10s, io_some_10s | First load and PSI some values |
| rx_bps, tx_bps, read_bps, write_bps | Sum across reported interfaces or disks, null if empty or any rate is missing |
| gpu_percent, cpu_celsius, battery_percent | Busiest GPU, hottest CPU sensor, lowest battery level |

The recent buffer holds 120 points per UUID for up to 256 UUIDs. Recent queries
look back at most 24 hours. A 512-message channel feeds one SQLite writer.
Queries include pending aggregates when storage is healthy. A transaction
commits both tiers and prunes expired buckets every 60 seconds by default.
Failed writes leave up to 4,096 pending buckets for retry. If the channel
or pending buffer fills, samples can be dropped from history while live
submissions continue. The authenticated hub doctor reports this counter
since startup. Historical rows persist through revocation until retention
expires. See [storage settings](README.md#storage-and-sampling).

## Viewer access

The LAN HTTPS listener exposes a separate read-only viewer API. The
existing agent enrollment and upload paths and loopback owner API retain
their original scope.

| Listener | Method and path | Access |
| --- | --- | --- |
| Loopback | `POST /admin/viewer-code` | Owner bearer token |
| Loopback | `POST /admin/viewer-qr` | Owner bearer token |
| Loopback | `GET /admin/viewers` | Owner bearer token |
| Loopback | `DELETE /admin/viewers/{id}` | Owner bearer token |
| LAN HTTPS | `POST /viewer/v1/pair` | Single-use viewer code |
| LAN HTTPS | `HEAD /viewer/v1/session` | Viewer bearer token |
| LAN HTTPS | `GET /viewer/v1/devices` | Viewer bearer token |
| LAN HTTPS | `GET /viewer/v1/devices/{id}` | Viewer bearer token |
| LAN HTTPS | `GET /viewer/v1/devices/{id}/history` | Viewer bearer token |

The `/mobile/v1` prefix remains an alias for existing Android clients.

Viewer codes begin with `lhvc_`, expire five minutes after issue, and are
stored in memory until consumed or expired. Pairing accepts a JSON body
with `code` and `label`. A successful response returns the viewer bearer
token as text with `Cache-Control: no-store`. The hub persists a credential
hash, viewer ID, label and enrollment time in its private state directory.
The owner listing omits the credential and its hash.

The overview returns a compact list with device IDs, hostnames, heartbeat
status, last seen time, CPU, memory, primary graphics/VRAM, temperature,
battery and network rates. Device details use the native device JSON
format. Viewer history uses the same query parameters, limits and
aggregates as the owner history endpoint for devices known to the hub.
Agent and owner credentials do not authorize viewer reads. Viewer
credentials do not authorize agent uploads or owner operations. Revocation
applies to subsequent requests on existing connections. The existing LAN
per-peer limits apply, with a separate budget for viewer pairing attempts.


### Version 1 pairing QR

The owner-only loopback endpoint returns the QR text as a no-store
response. The CLI renders that text as a terminal QR. A listener on
a private IPv4 address is required. The QR is limited to 1,200 ASCII bytes
and a 133-module symbol before the quiet zone.

The prefix is `LHQ1:` followed by unpadded URL-safe Base64 of the following
fields in order.

| Field | Bytes |
| --- | ---: |
| Unix expiry in milliseconds, big-endian | 8 |
| RFC 1918 IPv4 address octets | 4 |
| HTTPS port, big-endian | 2 |
| SHA-256 of the DER certificate | 32 |
| ASCII viewer code including the `lhvc_` prefix | 69 |
| Public CA certificate in DER format | Remaining bytes |

The viewer checks the schema, bounds, expiry and CA digest before
confirmation. The digest checks consistency within the QR. The user
supplies trust by scanning directly from the owner's trusted display
and approving the shown address and fingerprint. The client validates
the hub certificate chain and IP SAN over HTTPS before submitting to
`/mobile/v1/pair`. The hub still enforces the original five-minute
lifetime and single-use redemption using its monotonic clock.


## Clipboard capability

Clipboard access is disabled for each new enrollment. The hub stores
capability grants bound to the enrolled identity and its credential hash.
Revoking an enrollment purges its pending messages. Re-enrolling with the
same agent ID requires a new grant. Clipboard authorization does not
change agent uploads, viewer reads, or owner operations.

| Listener | Method and path | Authorization |
| --- | --- | --- |
| Loopback | `GET /admin/clipboard` | Owner |
| Loopback | `POST /admin/clipboard/{kind}/{id}` | Owner grants clipboard |
| Loopback | `DELETE /admin/clipboard/{kind}/{id}` | Owner revokes clipboard |
| LAN HTTPS | `GET /clipboard/v1/state` | Enrolled agent or viewer |
| LAN HTTPS | `POST /clipboard/v1/outbox/{kind}/{id}/{request_uuid}` | Granted sender and recipient |
| LAN HTTPS | `GET /clipboard/v1/inbox/{id}` | Granted recipient previews |
| LAN HTTPS | `POST /clipboard/v1/inbox/{id}/accept` | Granted recipient consumes and reads |
| LAN HTTPS | `DELETE /clipboard/v1/inbox/{id}` | Granted recipient discards |

Use `agent` or `viewer` as the endpoint kind. Send the existing bearer
credential. Agents also send `x-localhub-device` with their enrolled UUID.
Disabled clients receive an empty state with `enabled: false`. Enabled
clients receive eligible recipients, incoming metadata, and a
`send_window`. The outgoing request sends that window in
`x-localhub-clipboard-window`. Its body is plain UTF-8 text with
`Content-Type: text/plain; charset=utf-8`. A successful send returns
HTTP 201 and a server-generated message UUID as a JSON string. Preview
returns plain text with the remaining lifetime in
`x-localhub-remaining-ms`. Accept returns and removes the text in one
operation. An acknowledgement or dismissal cannot be replayed.

The hub permits up to 32 messages overall, four per sender and four per
recipient. At 64 KiB per message, the stored queue holds up to 2 MiB of
text. Separate per-principal clipboard budgets allow up to 80 requests
and eight successful sends per minute, subject to existing LAN limits
and queue capacity. Up to 256 recent send request IDs are held in memory.
Repeated send IDs and stale windows return HTTP 409. Windows are valid for
60 seconds on the hub's monotonic clock and bound to its current process,
so pre-restart requests cannot enqueue after restart. If a send or
accept response is lost, reconcile with the recipient or refresh the
inbox before retrying. Clients do not automatically retry transfer
actions. Clipboard responses use `Cache-Control: no-store`.
