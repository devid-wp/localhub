#!/usr/bin/env python3
"""Simulated LocalHub LAN agents. Run against a release hub on Linux."""
import argparse
import concurrent.futures
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import socket
import ssl
import statistics
import subprocess
import tempfile
import threading
import time
import uuid


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def request(conn, method, path, body=None, headers=None):
    at = time.monotonic_ns()
    conn.request(method, path, body=body, headers=headers or {})
    result = conn.getresponse()
    data = result.read()
    return result.status, data, (time.monotonic_ns() - at) / 1e6


def usage(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    rss = re.search(r"^VmRSS:\s+(\d+)", Path(f"/proc/{pid}/status").read_text(), re.M)
    return int(fields[11]) + int(fields[12]), int(rss[1])


def traffic(lan):
    output = subprocess.check_output(["ss", "-Htin", "state", "established",
                                      f"( dport = :{lan} )"], text=True)
    sockets = sum("127.0.0.1:" in line for line in output.splitlines())
    count = lambda key: sum(map(int, re.findall(r"\b" + key + r":(\d+)", output)))
    return sockets, count("bytes_sent"), count("bytes_received")


def percentile(values, fraction):
    values = sorted(values)
    return round(values[min(len(values) - 1, int(len(values) * fraction))], 3)


def run(hub, count, duration):
    with tempfile.TemporaryDirectory(prefix="localhub-sim-", dir="target") as work:
        directory = Path(work).resolve()
        os.chmod(directory, 0o700)
        owner = secrets.token_hex(32)
        token = directory / "owner"
        token.write_text(owner)
        token.chmod(0o600)
        local, lan = port(), port()
        while lan == local:
            lan = port()
        credentials = [(str(uuid.uuid4()), secrets.token_hex(32)) for _ in range(count)]
        registry = directory / "state/localhub/hub/devices.json"
        registry.parent.mkdir(parents=True)
        registry.write_text(json.dumps({device: hashlib.sha256(token.encode()).hexdigest()
                                        for device, token in credentials}))
        env = {k: v for k, v in os.environ.items() if not k.startswith("LOCALHUB_")}
        env.update(XDG_STATE_HOME=str(directory / "state"), LOCALHUB_TOKEN_FILE=str(token),
                   LOCALHUB_ADDR=f"127.0.0.1:{local}", LOCALHUB_LAN_ADDR=f"127.0.0.1:{lan}",
                   LOCALHUB_FLUSH_SECS="10")
        log = (directory / "hub.log").open("w+")
        proc = subprocess.Popen([hub], env=env, stderr=log)
        owner_http = http.client.HTTPConnection("127.0.0.1", local, timeout=3)
        auth = {"Authorization": "Bearer " + owner}
        stop = threading.Event()
        try:
            ca = directory / "state/localhub/hub/ca.der"
            db = ca.parent / "history.sqlite3"
            for _ in range(100):
                try:
                    if ca.exists() and request(owner_http, "GET", "/health")[0] == 200:
                        break
                except (OSError, http.client.HTTPException):
                    owner_http.close()
                time.sleep(0.1)
            else:
                log.seek(0)
                raise RuntimeError(log.read())
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            context.load_verify_locations(cadata=ca.read_bytes())
            devices = []
            for i, (device, credential) in enumerate(credentials):
                conn = http.client.HTTPSConnection(
                    "127.0.0.1", lan, context=context, timeout=4,
                    source_address=(f"127.0.0.{i + 2}", 0),
                )
                sample = dict(version=1, device_id=device, hostname=f"simulated-{i:02d}",
                              os="SIMULATED Linux", kernel=None, uptime_seconds=None,
                              cpu_percent=23.5, ram=dict(total_bytes=8 * 1024**3, available_bytes=4 * 1024**3),
                              swap=None, root_disk=None, nvidia=None)
                devices.append((conn, sample, {"Content-Type": "application/json",
                         "Authorization": "Bearer " + credential, "x-localhub-interval": "3"}))

            def agent(index, conn, sample, headers):
                values = []
                stop.wait(index * 3 / count)
                due = time.monotonic()
                while not stop.is_set():
                    sample["sampled_at_ms"] = time.time_ns() // 1_000_000
                    result, _, latency = request(conn, "POST", "/api/v1/metrics", json.dumps(sample), headers)
                    if result != 204:
                        raise RuntimeError(f"simulated heartbeat returned {result}")
                    if measured.is_set():
                        values.append(latency)
                    due += 3
                    stop.wait(max(0, due - time.monotonic()))
                return values

            measured = threading.Event()
            with concurrent.futures.ThreadPoolExecutor(max_workers=max(count, 1)) as pool:
                jobs = [pool.submit(agent, i, *item) for i, item in enumerate(devices)]
                try:
                    time.sleep(4)
                    sizes = lambda: sum(p.stat().st_size for p in db.parent.glob("history.sqlite3*"))
                    initial_disk = sizes()
                    initial_net = traffic(lan)
                    initial_ticks, peak = usage(proc.pid)
                    era = time.monotonic()
                    measured.set()
                    reads = []
                    while time.monotonic() - era < duration:
                        if count:
                            result, data, latency = request(owner_http, "GET", "/api/v1/devices", headers=auth)
                            assert result == 200 and sum(d["online"] for d in json.loads(data)) == count
                            reads.append(latency)
                        peak = max(peak, usage(proc.pid)[1])
                        time.sleep(1)
                    end_ticks, rss = usage(proc.pid)
                    elapsed = time.monotonic() - era
                    end_net = traffic(lan)
                    assert initial_net[0] == end_net[0] == count, (initial_net, end_net)
                    growth = sizes() - initial_disk
                    final_disk = sizes()
                finally:
                    stop.set()
                writes = [value for job in jobs for value in job.result()]
            return {"simulated_agents": count, "seconds": round(elapsed, 2), "hub_peak_rss_kib": max(peak, rss),
                    "hub_cpu_percent_one_core": round((end_ticks - initial_ticks) * 100 / os.sysconf("SC_CLK_TCK") / elapsed, 3),
                    "tls_client_sent_bytes": end_net[1] - initial_net[1],
                    "tls_client_received_bytes": end_net[2] - initial_net[2],
                    "sqlite_growth_bytes": growth, "sqlite_final_bytes": final_disk, "samples": len(writes),
                    "post_p50_ms": round(statistics.median(writes), 3) if writes else None,
                    "post_p95_ms": percentile(writes, .95) if writes else None,
                    "owner_get_p95_ms": percentile(reads, .95) if reads else None}
        finally:
            owner_http.close()
            proc.terminate()
            proc.wait(timeout=8)
            log.close()


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hub")
    parser.add_argument("--seconds", type=int, default=75)
    parser.add_argument("--counts", type=int, nargs="+", default=[1, 5, 10, 25])
    options = parser.parse_args()
    for agents in options.counts:
        print(json.dumps(run(options.hub, agents, options.seconds)), flush=True)
