#!/usr/bin/env python3
"""Real Phase 7 migration/rollback, device lifecycle, and scoped streaming."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import ssl
import subprocess
import tempfile
import time


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def call(conn, method, route, body=None, token=None, headers=None):
    headers = dict(headers or {})
    if token:
        headers["Authorization"] = "Bearer " + token
    if body is not None:
        headers["Content-Type"] = "application/json"
    conn.request(method, route, body=json.dumps(body) if body is not None else None, headers=headers)
    reply = conn.getresponse()
    return reply.status, reply.read()


def sse(conn, path, token):
    conn.request("GET", path, headers={"Authorization": "Bearer " + token})
    stream = conn.getresponse()
    assert stream.status == 200
    assert stream.getheader("Content-Type").startswith("text/event-stream")
    assert stream.getheader("Cache-Control") == "no-store"
    return stream


def frame(stream, wanted, forbidden=()):
    kind = None
    for _ in range(100):
        line = stream.readline()
        if not line:
            raise AssertionError(f"Stream closed before {wanted}")
        if line.startswith(b"event:"):
            kind = line.split(b":", 1)[1].strip().decode()
            assert kind not in forbidden, kind
        if line.startswith(b"data:") and kind == wanted:
            return json.loads(line.split(b":", 1)[1])
    raise AssertionError(f"No {wanted} frame")


def test(old_hub, hub, agent):
    with tempfile.TemporaryDirectory(prefix="localhub-core3-") as work:
        root = Path(work)
        owner = secrets.token_hex(32)
        secret = root / "owner"
        secret.write_text(owner)
        local, lan = port(), port()
        while lan == local:
            lan = port()
        env = {k: v for k, v in os.environ.items() if not k.startswith("LOCALHUB_")}
        env.update(XDG_STATE_HOME=str(root / "hub"), LOCALHUB_TOKEN_FILE=str(secret),
                   LOCALHUB_ADDR=f"127.0.0.1:{local}", LOCALHUB_LAN_ADDR=f"127.0.0.1:{lan}",
                   LOCALHUB_FLUSH_SECS="5")
        child = None
        agent_env = dict(env, XDG_STATE_HOME=str(root / "agent"))
        state = root / "hub/localhub/hub"
        database = state / "history.sqlite3"
        ca = state / "ca.der"
        loopback = http.client.HTTPConnection("127.0.0.1", local, timeout=10)
        connections = [loopback]

        def start(binary):
            nonlocal child
            child = subprocess.Popen([binary], env=env)
            for _ in range(100):
                try:
                    if ca.exists() and call(loopback, "GET", "/health")[0] == 200:
                        return
                except (OSError, http.client.HTTPException):
                    loopback.close()
                time.sleep(.1)
            raise AssertionError("Hub did not start")

        def stop():
            child.terminate()
            assert child.wait(timeout=7) == 0
            for connection in connections:
                connection.close()

        def cli(*args):
            return subprocess.check_output(args, env=env, text=True).strip()

        try:
            start(old_hub)
            code = cli(old_hub, "code")
            pair_input = f"https://127.0.0.1:{lan}\n{ca}\n{hashlib.sha256(ca.read_bytes()).hexdigest()}\n{code}\n"
            subprocess.run([agent, "pair"], input=pair_input, env=agent_env, check=True, text=True)
            credential = root / "agent/localhub/agent/enrollment.json"
            original = credential.read_bytes()
            paired = json.loads(original)
            id = paired["device_id"]
            console = json.loads(subprocess.check_output([agent, "snapshot"], env=agent_env))
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            context.load_verify_locations(cadata=ca.read_bytes())

            def client():
                c = http.client.HTTPSConnection("127.0.0.1", lan, context=context, timeout=15)
                connections.append(c)
                return c

            agent_http = client()
            viewer_http = client()
            viewer_code = cli(old_hub, "viewer-code")
            status, raw = call(viewer_http, "POST", "/mobile/v1/pair", {"code": viewer_code, "label": "Compatibility fixture"})
            assert status == 200
            viewer = raw.decode()
            viewer_id = cli(old_hub, "viewer-list").split()[0]
            metric_headers = {"x-localhub-interval": "1"}

            def post(extra=None):
                console["sampled_at_ms"] = time.time_ns() // 1_000_000
                return call(agent_http, "POST", "/api/v1/metrics", console, paired["token"],
                            dict(metric_headers, **(extra or {})))[0]

            assert post() == 204
            stop()
            assert sqlite3.connect(database).execute("PRAGMA user_version").fetchone()[0] == 0
            start(hub)
            path = f"/api/v1/registry/{id}"
            old_view = f"/mobile/v1/devices/{id}"
            assert sqlite3.connect(database).execute("PRAGMA user_version").fetchone()[0] == 1
            status, raw = call(viewer_http, "GET", old_view, token=viewer)
            assert status == 200 and json.loads(raw)["snapshot"] is None
            assert json.loads(call(loopback, "GET", path, token=owner)[1])["state"] == "disconnected"
            assert call(viewer_http, "GET", f"/mobile/v1/devices/{id}/history", token=viewer)[0] == 200
            assert call(viewer_http, "GET", "/viewer/v1/events", token=paired["token"])[0] == 401
            assert call(viewer_http, "GET", "/viewer/v1/events", token=owner)[0] == 401
            assert call(loopback, "GET", "/api/v1/events", token=viewer)[0] == 401
            assert call(viewer_http, "GET", "/viewer/v1/events?token=invalid")[0] == 401

            stream = sse(client(), "/viewer/v1/events", viewer)
            owner_stream_conn = http.client.HTTPConnection("127.0.0.1", local, timeout=15)
            connections.append(owner_stream_conn)
            owner_stream = sse(owner_stream_conn, "/api/v1/events", owner)
            assert frame(stream, "snapshot")["devices"][0]["state"] == "disconnected"
            assert "clipboard" in frame(owner_stream, "snapshot")["devices"][0]
            slow = []
            for _ in range(15):
                conn = http.client.HTTPConnection("127.0.0.1", local, timeout=15)
                connections.append(conn)
                slow.append((conn, sse(conn, "/api/v1/events", owner)))
            excess = http.client.HTTPConnection("127.0.0.1", local, timeout=15)
            connections.append(excess)
            assert call(excess, "GET", "/api/v1/events", token=owner)[0] == 429
            excess.close()
            for conn, response in slow:
                response.close()
                conn.close()
            assert post({"x-localhub-collector": "fake:error"}) == 400
            console["sampled_at_ms"] = time.time_ns() // 1_000_000
            sampled = dict(console)
            racing = [agent_http, client()]
            with ThreadPoolExecutor(max_workers=2) as pool:
                results = list(pool.map(lambda conn: call(
                    conn, "POST", "/api/v1/metrics", sampled, paired["token"],
                    dict(metric_headers, **{"x-localhub-collector": "mounts:timeout"})
                )[0], racing))
            assert sorted(results) == [204, 409], results
            assert frame(stream, "telemetry")["device_id"] == id
            capability_event = frame(stream, "capabilities")
            assert "clipboard" not in capability_event and "collector_issues" not in capability_event
            assert json.loads(call(loopback, "GET", path, token=owner)[1])["collector_issues"] == [["mounts", "timeout"]]
            assert call(loopback, "POST", path, {"name": "Durable test name"}, owner)[0] == 204
            named = frame(stream, "device")
            while named["name"] != "Durable test name":
                named = frame(stream, "device")
            assert call(loopback, "DELETE", path, token=owner)[0] == 409

            # A disk write blocked by a separate writer must not announce or apply a rename.
            with sqlite3.connect(database, isolation_level=None) as locked:
                locked.execute("BEGIN IMMEDIATE")
                assert call(loopback, "POST", path, {"name": "Must not apply"}, owner)[0] == 503
                locked.execute("ROLLBACK")
            assert json.loads(call(loopback, "GET", path, token=owner)[1])["name"] == "Durable test name"
            assert call(loopback, "POST", f"/admin/clipboard/agent/{id}", token=owner)[0] == 204
            assert frame(owner_stream, "registry")["clipboard"] is True
            stale = frame(stream, "device", forbidden=("registry",))
            while stale["state"] != "stale":
                stale = frame(stream, "device", forbidden=("registry",))
            assert "clipboard" not in stale
            assert call(loopback, "DELETE", "/admin/viewers/" + viewer_id, token=owner)[0] == 204
            assert all(not line.strip() or line.startswith(b":") for line in stream.read().splitlines())
            stop()
            assert credential.read_bytes() == original

            # Phase 7 still reads the identity and history after the additive SQLite migration.
            start(old_hub)
            assert post() == 204
            stop()
            start(hub)
            stored = json.loads(call(loopback, "GET", path, token=owner)[1])
            assert stored["state"] == "disconnected" and stored["last_seen_ms"]
            assert stored["name"] == "Durable test name"
            assert call(loopback, "DELETE", "/admin/devices/" + id, token=owner)[0] == 204
            assert post() == 401
            stop()
            start(hub)
            assert json.loads(call(loopback, "GET", path, token=owner)[1])["state"] == "revoked"
            assert call(loopback, "DELETE", path, token=owner)[0] == 204
            assert call(loopback, "GET", path, token=owner)[0] == 404
            history = call(loopback, "GET", f"/api/v1/devices/{id}/history", token=owner)
            assert history[0] == 200 and json.loads(history[1])
            print("Phase 7 migration and rollback, live SSE scopes, storage failure, and lifecycle passed")
        finally:
            for conn in connections:
                conn.close()
            if child and child.poll() is None:
                stop()


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase7_hub")
    parser.add_argument("--hub", default="target/release/localhub-hub")
    parser.add_argument("--agent", default="target/release/localhub-agent")
    args = parser.parse_args()
    test(args.phase7_hub, args.hub, args.agent)
