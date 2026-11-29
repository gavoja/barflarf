#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

export ANDROID_HOME="${ANDROID_HOME:-$HOME/.local/share/android-sdk}"
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/30.0.16248370"

rustup target add x86_64-linux-android
cargo metadata --locked --format-version 1 --filter-platform x86_64-linux-android >/dev/null
CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo apk build --lib --target x86_64-linux-android --target-dir target/android-emulator
bash android/package-apk.sh target/android-emulator/debug/apk
"$ANDROID_HOME/platform-tools/adb" -e install -r target/android-emulator/debug/apk/barflarf.apk
