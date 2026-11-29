#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"

export ANDROID_HOME="${ANDROID_HOME:-$HOME/.local/share/android-sdk}"
# Skia 0.157's prebuilt Android libraries require the libc++ in NDK r30.
ndk_version=30.0.16248370
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/$ndk_version"
sdkmanager="$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager"

if [[ ! -x "$ANDROID_HOME/platform-tools/adb" ||
      ! -f "$ANDROID_HOME/platforms/android-35/android.jar" ||
      ! -x "$ANDROID_HOME/build-tools/35.0.0/apksigner" ||
      ! -f "$ANDROID_NDK_HOME/source.properties" ]]; then
    if [[ ! -x "$sdkmanager" ]]; then
        printf 'Install the Android command-line tools so sdkmanager is at:\n%s\n' "$sdkmanager" >&2
        exit 1
    fi
    "$sdkmanager" --sdk_root="$ANDROID_HOME" --licenses
    "$sdkmanager" --sdk_root="$ANDROID_HOME" --install \
        "platform-tools" "platforms;android-35" \
        "build-tools;35.0.0" "ndk;$ndk_version"
fi

if ! command -v cargo-apk >/dev/null; then
    cargo install cargo-apk --locked
fi
# cargo-apk does not accept --locked; check the lockfile with Cargo first.
cargo metadata --locked --format-version 1 --filter-platform aarch64-linux-android >/dev/null
# Keep debug signing but optimize the audio analysis and codec code.
CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo apk build --lib --target-dir target
bash android/package-apk.sh target/debug/apk
