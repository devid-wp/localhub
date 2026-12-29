#!/usr/bin/env bash
# Apply the app's settings to the ignored Tauri-generated Android project.
set -euo pipefail
cd -- "$(dirname -- "$0")"
if [[ ! -f src-tauri/gen/android/gradlew ]]; then
    cargo tauri android init --ci --skip-targets-install
fi
gradle=src-tauri/gen/android/app/build.gradle.kts
manifest=src-tauri/gen/android/app/src/main/AndroidManifest.xml
sed -i -E 's/(compileSdk|targetSdk) = [0-9]+/\1 = 36/; s/(\["usesCleartextTraffic"\] = )"true"/\1"false"/' "$gradle"
if ! rg -q 'android:allowBackup=' "$manifest"; then
    sed -i '/<application$/a\        android:allowBackup="false"' "$manifest"
fi
rg -q 'compileSdk = 36' "$gradle"
rg -q 'targetSdk = 36' "$gradle"
rg -q 'android:allowBackup="false"' "$manifest"
if rg -q '\["usesCleartextTraffic"\] = "true"' "$gradle"; then
    echo 'Cleartext must be disabled in all variants' >&2
    exit 1
fi
