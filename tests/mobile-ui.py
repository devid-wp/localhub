"""Run the bundled frontend in headless Firefox with labeled test fixtures.

Usage: python3 tests/mobile-ui.py /path/to/geckodriver
"""
import functools
import http.server
import json
import pathlib
import socket
import subprocess
import sys
import threading
import time
import urllib.request


class Handler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path == "/phone.html":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write(b'<iframe id="phone" width="320" height="640" src="/"></iframe>')
        else:
            super().do_GET()


def until(check, timeout=12):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.05)
    raise AssertionError("Timed out waiting for a browser assertion")


def run(driver):
    web = pathlib.Path(__file__).resolve().parents[1] / "apps/mobile/web"
    content = http.server.ThreadingHTTPServer(
        ("127.0.0.1", 0), functools.partial(Handler, directory=str(web))
    )
    threading.Thread(target=content.serve_forever, daemon=True).start()
    with socket.socket() as port:
        port.bind(("127.0.0.1", 0))
        address = port.getsockname()[1]
    browser = subprocess.Popen(
        [driver, "--port", str(address)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )
    session = None

    def wd(path, method="GET", payload=None):
        req = urllib.request.Request(
            f"http://127.0.0.1:{address}{path}",
            data=json.dumps(payload).encode() if payload is not None else None,
            headers={"Content-Type": "application/json"},
            method=method,
        )
        with urllib.request.urlopen(req, timeout=20) as response:
            return json.load(response)["value"]

    def ready():
        try:
            return wd("/status")["ready"]
        except OSError:
            return False

    try:
        until(ready)
        session = wd("/session", "POST", {"capabilities": {
            "alwaysMatch": {"browserName": "firefox", "moz:firefoxOptions": {"args": ["-headless"]}}
        }})["sessionId"]
        prefix = "/session/" + session

        def js(script, *args, asynchronous=False):
            mode = "async" if asynchronous else "sync"
            return wd(prefix + "/execute/" + mode, "POST", {"script": script, "args": args})

        wd(prefix + "/url", "POST", {"url": f"http://127.0.0.1:{content.server_port}/phone.html"})
        frame = wd(prefix + "/element", "POST", {"using": "css selector", "value": "#phone"})
        wd(prefix + "/frame", "POST", {"id": frame})
        result = js("""
            const done = arguments[0];
            import('/monitor.js').then(({startMonitor}) => {
              const banner = document.createElement('p');
              banner.textContent = 'TEST FIXTURE – simulated telemetry';
              document.body.prepend(banner);
              const id = 'a98b778e-b478-4f65-ba91-9c7372915180';
              window.fixture = { calls: 0, offline: false, lost: false, revoked: false,
                                 scanError: 'camera_denied', confirmations: 0,
                                 clipEnabled: false, clipPending: true, clipSent: 0, clipCopied: 0 };
              const state = window.fixture;
              function check() {
                state.calls++;
                if (state.lost) throw 'unreachable';
                if (state.revoked) throw 'unauthorized';
              }
              startMonitor({
                load: async () => null,
                scan: async () => {
                  if (state.scanError) throw state.scanError;
                  return {origin:'https://192.168.0.2:8788',fingerprint:'ab'.repeat(32)};
                },
                confirm: async () => {
                  state.confirmations++;
                  return 'https://192.168.0.2:8788';
                },
                discard: async () => { state.discarded = true; },
                enroll: async () => 'https://127.0.0.1:8788',
                logout: async () => {},
                reconnect: async () => 'https://127.0.0.1:8788',
                devices: async () => {
                  check();
                  return [{device_id:id, online:!state.offline, hostname:'Test node',
                           cpu_percent:27, last_seen_ms:Date.now()}];
                },
                device: async () => {
                  check();
                  return {device_id:id, online:!state.offline, last_seen_ms:Date.now(),
                          snapshot: {hostname:'Test node', uptime_seconds:3600,
                                     advanced:{cores:[{id:0,percent:12}]}}};
                },
                clipboard: {
                  state: async () => ({
                    enabled: state.clipEnabled,
                    recipients: state.clipEnabled ? [{peer:{kind:'agent',id},label:'Test laptop'}] : [],
                    incoming: state.clipEnabled && state.clipPending ? [{
                      id:'test-clipboard-message',sender:{label:'Test laptop'},bytes:15,remaining_ms:1000
                    }] : []
                  }),
                  send: async to => {
                    if (to.id !== id) throw 'invalid';
                    state.clipSent++;
                  },
                  preview: async () => ({text:'TEST FIXTURE clipboard',remaining_ms:450}),
                  accept: async () => { state.clipCopied++; state.clipPending = false; },
                  dismiss: async () => { state.clipPending = false; }
                },
                history: async () => [
                  {at_ms:Date.now()-60000,mean:{cpu_percent:32}},
                  {at_ms:Date.now(),mean:{cpu_percent:19}}
                ]
              });
              done(true);
            }).catch(error => done(String(error)));
        """, asynchronous=True)
        assert result is True, result
        until(lambda: js("return !document.querySelector('#setup').hidden"))
        assert js("return innerWidth === 320 && document.documentElement.scrollWidth === 320")
        assert js("return !document.querySelector('.manual').open")
        js("document.querySelector('#scan').click()")
        until(lambda: js("return document.querySelector('#notice').textContent.includes('Camera access was denied')"))
        js("fixture.scanError = 'invalid_qr'; document.querySelector('#scan').click()")
        until(lambda: js("return document.querySelector('#notice').textContent.includes('valid LocalHub pairing QR')"))
        js("fixture.scanError = null; document.querySelector('#scan').click()")
        until(lambda: js("return !document.querySelector('#scan-confirm').hidden"))
        assert js("""
            return fixture.confirmations === 0 && fixture.calls === 0 &&
              document.querySelector('#qr-origin').textContent === 'https://192.168.0.2:8788' &&
              document.querySelector('#qr-fingerprint').textContent === 'ab'.repeat(32) &&
              document.documentElement.scrollWidth === 320;
        """)
        js("document.querySelector('#discard').click()")
        until(lambda: js("return fixture.discarded && !document.querySelector('#scan-start').hidden"))
        js("document.querySelector('#scan').click()")
        until(lambda: js("return !document.querySelector('#scan-confirm').hidden"))
        js("document.querySelector('#scan-again').click()")
        until(lambda: js("return !document.querySelector('#scan-confirm').hidden"))
        js("document.querySelector('#confirm').click()")
        until(lambda: js("return document.querySelector('.card-name')?.textContent === 'Test node'"))
        assert js("return document.querySelector('.card').textContent.includes('N/A')")
        js("""
          window.firstCard = document.querySelector('.card');
          fixture.offline = true;
          document.querySelector('#refresh').click();
        """)
        until(lambda: js("return document.querySelector('.card .pill').textContent === 'Offline'"))
        assert js("return window.firstCard === document.querySelector('.card')")
        js("document.querySelector('.card').click()")
        until(lambda: js("return document.querySelector('#history-note').textContent.startsWith('Hub aggregates')"))
        assert js("return document.querySelector('#advanced').textContent.includes('Core 0')")
        assert js("""
          const canvas = document.querySelector('#graphs canvas');
          return canvas.getContext('2d').getImageData(0,0,canvas.width,canvas.height)
            .data.some((value, index) => index % 4 === 3 && value !== 0);
        """)
        assert js("return document.documentElement.scrollWidth === 320")
        js("history.back()")
        until(lambda: js("return !document.querySelector('#overview').hidden"))
        js("""
          window.dispatchEvent(new Event('localhub-pause'));
          window.lastPollCount = fixture.calls;
        """)
        time.sleep(3.3)
        assert js("return fixture.calls === lastPollCount")
        js("fixture.lost = true; window.dispatchEvent(new Event('localhub-resume'))")
        until(lambda: js("return document.querySelector('#status').textContent === 'Reconnecting'"))
        js("fixture.lost = false")
        until(lambda: js("return document.querySelector('#status').textContent === 'Connected'"))
        js("document.querySelector('#tab-clipboard').click()")
        until(lambda: js("return document.querySelector('#clipboard-state').textContent.includes('disabled')"))
        assert js("return document.querySelector('#clipboard-send').hidden")
        js("fixture.clipEnabled = true; document.querySelector('#refresh').click()")
        until(lambda: js("return !document.querySelector('#clipboard-send').hidden"))
        assert js("return document.querySelector('#clipboard-paste').disabled && fixture.clipSent === 0")
        js("""
          const select = document.querySelector('#clipboard-recipient');
          select.selectedIndex = 1;
          select.dispatchEvent(new Event('change'));
          document.querySelector('#clipboard-paste').click();
        """)
        until(lambda: js("return fixture.clipSent === 1"))
        js("document.querySelector('.clipboard-message button').click()")
        until(lambda: js("return document.querySelector('.clipboard-preview')?.textContent.includes('TEST FIXTURE')"))
        until(lambda: js("return !document.querySelector('.clipboard-preview')?.textContent"))
        js("document.querySelector('.clipboard-message button:nth-child(2)').click()")
        until(lambda: js("return fixture.clipCopied === 1 && !document.querySelector('#clipboard-empty').hidden"))
        js("fixture.clipPending = true; document.querySelector('#refresh').click()")
        until(lambda: js("return !!document.querySelector('.clipboard-message button:nth-child(3)')"))
        js("document.querySelector('.clipboard-message button:nth-child(3)').click()")
        until(lambda: js("return !fixture.clipPending && !document.querySelector('#clipboard-empty').hidden"))
        assert js("return document.documentElement.scrollWidth === 320")
        js("document.querySelector('#tab-connection').click()")
        until(lambda: js("return !document.querySelector('#settings').hidden"))
        assert js("return document.querySelector('#relocate input').value === 'https://192.168.0.2:8788'")
        js("document.querySelector('#logout').click()")
        until(lambda: js("return !document.querySelector('#setup').hidden"))
        # Exercise the advanced fallback after discarding the QR enrollment.
        js("document.querySelector('.manual').open = true")
        js("document.querySelector('#enrollment').dispatchEvent(new Event('submit', {cancelable:true}))")
        until(lambda: js("return !document.querySelector('#overview').hidden"))
        js("fixture.revoked = true")
        until(lambda: js("return !document.querySelector('#setup').hidden"))
        assert js("return document.querySelector('#notice').textContent.includes('Viewer access ended')")
        print("Firefox at 320 CSS px passed fixture clipboard and QR workflows, rendering, back, pause, recovery and revocation")
    finally:
        if session:
            try:
                wd("/session/" + session, "DELETE")
            except OSError:
                pass
        browser.terminate()
        browser.wait(timeout=10)
        content.shutdown()
        content.server_close()


if __name__ == "__main__":
    run(sys.argv[1])
