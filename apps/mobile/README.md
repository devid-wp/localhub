# LocalHub Android monitor

The Android app bundles its HTML, CSS and JavaScript in a Tauri 2 binary.
The WebView calls a small Rust API for enrollment, session management and
telemetry. Rust sends HTTPS requests to the configured hub on the LAN. Android
shows the pairing prompt and protects the saved credential with an AES-GCM key
held by Android Keystore. The native hub and agent build from the repository root.

## Build a signed ARM64 debug APK

Use Linux with a Rust toolchain, an ARM64 Android Rust target, the Tauri 2 CLI,
JDK 17, Android SDK Platform 36, Build-Tools 36.0.0, NDK 29.0.14206865,
and Android Platform-Tools for adb. The preparation script uses Bash, ripgrep
and Linux sed. The checked build used Rust 1.101.0 and Tauri
CLI 2.13.1. Tauri generates the Android project and downloads Gradle
dependencies on the first build. These dependencies are needed on the build
host. The installed app works on the LAN with the hub and Android System
WebView. See the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/).

With the tools installed, point the current shell at them. The paths below
are examples. An existing Tauri CLI binary can be used directly. To build it
with Cargo, use `cargo install tauri-cli --version 2.13.1 --locked`.

```bash
export JAVA_HOME=/path/to/jdk-17
export ANDROID_HOME=/path/to/android-sdk
export NDK_HOME="$ANDROID_HOME/ndk/29.0.14206865"
export PATH="$JAVA_HOME/bin:$ANDROID_HOME/platform-tools:$PATH"
rustup target add aarch64-linux-android
cd apps/mobile
./prepare-android.sh
cargo tauri android build --apk --debug --target aarch64 --ci
```

The generated APK is
`apps/mobile/src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk`
relative to the repository root. The universal flavor contains only the
requested ARM64 library. Gradle signs it with its Android debug key. Verify
before installation with `"$ANDROID_HOME/build-tools/36.0.0/apksigner" verify --verbose APK`.

### Install or update an authorized device

Use an ARM64 phone or compatible emulator running Android 7.0 or newer.
With USB debugging enabled and this workstation authorized on the device,
run from the repository root. The second command uses the Phase 7 build
in the local output directory. The Phase 7 APK retains application ID
`io.localhub.monitor` and the Phase 5 and 6 debug signing certificate.
Its version code is 3000. To reproduce an in-place debug update, retain the
original Gradle debug keystore and point `ANDROID_USER_HOME` at its
directory before rebuilding. Keep that keystore outside version control.

```bash
adb devices -l
adb -s "$AUTHORIZED_SERIAL" install -r target/localhub-phase7-arm64-debug.apk
```

### Release signing

Use `cargo tauri android build --apk --target aarch64 --ci` after preparing the
project. Keep the release keystore and passwords outside the checkout. For
an unsigned Gradle APK, align before signing and verify the final APK. Store
the release key securely so future versions can update the installed app.

```bash
build_tools="$ANDROID_HOME/build-tools/36.0.0"
"$build_tools/zipalign" -P 16 -f 4 "$UNSIGNED_APK" "$ALIGNED_APK"
"$build_tools/apksigner" sign --ks "$RELEASE_KEYSTORE" --ks-key-alias "$RELEASE_ALIAS" \
  --out "$SIGNED_APK" "$ALIGNED_APK"
"$build_tools/apksigner" verify --verbose "$SIGNED_APK"
```

See [Android APK signing](https://developer.android.com/tools/apksigner).

## Scan to pair

1. Run the [updated hub](../../DEPLOYMENT.md) with LAN HTTPS enabled on
   its private IPv4 address. Put the phone on a network that can reach
   this address and port.
2. On the owner's trusted hub display, run `localhub hub viewer-qr`.
   When running the binary directly with owner configuration loaded,
   use `localhub-hub viewer-qr`. Widen the terminal to the printed width
   so the QR stays intact. Each QR carries one code that expires in five
   minutes. Keep the QR on the trusted display.
3. In the app, tap **Scan QR** and grant camera access. Scan directly
   from that display. Review the hub address and CA fingerprint, then tap
   **Connect**. The address and fingerprint are both read from the QR.
   The physical source of the QR supplies the out-of-band trust.
4. The app checks the hub's certificate and address before sending the code.
   It saves the viewer credential, hub URL and CA in its existing
   Keystore-backed store. Relaunching the app restores the connection.
   Use **Scan again** to discard a preview, or **Connection → Forget hub**
   to remove the saved connection before scanning another hub.

The camera opens only when scanning. It decodes locally and closes when
it returns a result. If camera permission is denied, allow it in Android
settings or open **Manual connection**. If an earlier installation is
already paired, it will open the dashboard after the update. To exercise
first-launch pairing on that phone, choose **Forget hub** first.

### Manual pairing

Use **Manual connection** for a hub DNS name or to enroll without a camera.

1. Run a Phase 5 hub with LAN HTTPS enabled. Use the configured private IPv4
   address or DNS name included in the server certificate. The phone and hub
   must be able to reach one another on the LAN. See [native deployment](../../DEPLOYMENT.md).
2. Expose only the public CA certificate `ca.der` from the hub state directory
   to the phone, for example through Android Files. Read its SHA-256 from the
   hub startup log or calculate it at the hub with `sha256sum /path/to/ca.der`.
   Give the fingerprint to the phone user via an independent trusted channel.
3. Generate a code locally with `localhub hub viewer-code`. When running the
   binary directly with the owner configuration loaded, use
   `localhub-hub viewer-code`. A code expires in five minutes and works once.
4. In the app, enter the HTTPS origin and viewer name, import `ca.der` and
   enter the independently verified fingerprint. Tap **Verify and enter code**.
   Enter the viewer code in the native prompt.

To list or revoke a viewer, use `localhub hub viewer-list` or
`localhub hub viewer-revoke UUID`. The viewer API checks authorization for
every request. **Forget hub** removes the saved credential from the phone.
Revoke the viewer on the hub to invalidate the credential. To reconnect
after a hub address change, use **Connection** and enter the new HTTPS
origin. The new address must validate against the original CA and the
credential must still be accepted by the hub.

Device status uses hub heartbeat expiry. An offline device can show its
last received values and persisted history. Unavailable fields display
`N/A`. Live requests use a three-second refresh interval. The app requests
history every 15 seconds while the detail screen is active, with up to
120 aggregate points. Failed requests back off to a maximum of 30 seconds.

## Clipboard on Android

The **Clipboard** tab shows whether the owner granted access for this
phone. The owner can find the phone's viewer UUID with
`localhub hub viewer-list` and grant access using
`localhub hub clipboard-grant viewer UUID`. The sending and receiving
endpoints each need a grant. See the [clipboard command guide](../../README.md#local-clipboard).

**Paste & Send** reads the Android clipboard once, after the user selects
a recipient and taps the button. **Preview** opens an incoming text
preview. **Copy** consumes the transfer and copies the text locally.
**Dismiss** discards it. The app clears visible previews when leaving
the tab or entering the background, and when they expire or vanish
from the inbox. Android clipboard operations require a focused app.
A transfer can expire if a device stays offline for more than 60 seconds.

## Validation

From the repository root, run the native checks in [README.md](../../README.md).
The following commands exercise the viewer API and reuse the Android app's
Rust networking code against the real release hub and agent. The Firefox
test uses labeled simulated telemetry to check the standalone frontend.

```bash
cargo build --locked --release
LOCALHUB_TEST_MOBILE=1 bash tests/viewer.sh
LOCALHUB_TEST_CLIPBOARD_MOBILE=1 bash tests/clipboard.sh
bash tests/viewer-qr.sh YOUR_HOST_PRIVATE_IPV4
python3 tests/mobile-ui.py /path/to/geckodriver
```

Set `LOCALHUB_TEST_PROFILE=1` alongside `LOCALHUB_TEST_MOBILE=1` to time two
30-second windows on Linux with and without one viewer polling over loopback
TLS. The test reports peak process RSS and CPU as a share of one core.

### Phase 7 results

The signed ARM64 debug APK is 37,519,589 bytes (35.78 MiB). Its SHA-256 is
`625ff961b4111badf937d7b298831b53cc8b4408e057cfa481c70acd3c9a78a8`.
The SDK tools verified its application ID, original signing certificate,
ARM64 ABI and 16 KiB ZIP alignment. Its package version is 0.3.0.

The Linux suite exercised the real release hub and agent binaries,
including bidirectional Unicode and multiline text, 64 KiB boundary
checks, replay, permission isolation, revocation, expiration and restart
behavior. A native Rust harness exercised phone-to-agent round trips using
the Android app's authenticated transport. Wayland helpers and desktop
notifications used explicit fixtures. The 320 CSS px Firefox harness
covered the clipboard controls and existing QR workflow with labeled
fixtures. The updated APK was built and inspected. Physical Android
clipboard APIs and GNOME/Niri compositor integration remain to be tested.

The idle profile sampled the same Linux hub and agent before and after
granting clipboard access. The agent reported every three seconds over
loopback TLS. There were no pending messages or clipboard polls during
these measurements. CPU is process ticks as a share of one core.

| Idle window | Time | Hub peak RSS | Hub CPU | Agent peak RSS | Agent CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clipboard disabled | 30.18 s | 9,840 KiB | 0.033% | 6,848 KiB | 0.199% |
| Clipboard enabled | 30.21 s | 9,880 KiB | 0.000% | 6,864 KiB | 0.232% |

The CPU differences were at the granularity of about one process tick.
To repeat the idle profile and the real-time expiry check, run
`tests/clipboard.sh` with `LOCALHUB_TEST_CLIPBOARD_PROFILE=1` and
`LOCALHUB_TEST_CLIPBOARD_EXPIRY=1`. Mobile resource usage was unmeasured.

### Phase 6 results

The updated ARM64 debug APK is 36,988,071 bytes (35.27 MiB). Its SHA-256 is
`c2496b1e0467ecb83c96480a9760d6a9a06795a0004f109a1178af1917639dcb`.
The APK signature matches Phase 5, and the SDK tools verified its ARM64 ABI
and 16 KiB ZIP alignment. The release hub and agent are
`target/release/localhub-hub` and `target/release/localhub-agent`.

The terminal QR decoded in a round-trip test. QR and manual viewer
integrations passed against real hub binaries on Linux. The QR suite
covered wrong CA, expiry, replay, restoring the credential in a fresh
process after a hub restart, and revocation. The 320 CSS px Firefox harness
exercised first launch, camera-denial and invalid-code messages using test
fixtures, review and confirmation, Scan again, Forget hub, and the manual
fallback. The updated APK was built and inspected on Linux. Its camera
permission prompt, scan, update installation, and Keystore restore still
require testing on the physical Android phone.

### Phase 5 baseline

The first Phase 5 build produced a 36,442,497-byte ARM64 debug APK. The
Android SDK tools verified its debug signature, ABI and 16 KiB ZIP alignment.
The bundled frontend was present in the packaged Rust library. The viewer API and Rust transport passed on Linux
with real release hub and agent binaries. The frontend passed in headless
Firefox at 320 CSS pixels. No Android device or emulator was connected,
so Android runtime behavior and handset resource usage remain unmeasured.

| One hub and agent on loopback TLS | Hub peak RSS | Hub CPU | Agent peak RSS | Agent CPU |
| --- | ---: | ---: | ---: | ---: |
| Without viewer polling | 9,512 KiB | 0.000% | 6,684 KiB | 0.267% |
| One viewer polling every 3 seconds | 9,524 KiB | 0.033% | 6,692 KiB | 0.333% |

These are two consecutive 30-second samples using the same processes with
one device. CPU readings are sampled process ticks, and small differences
can be caused by timing and background activity.
