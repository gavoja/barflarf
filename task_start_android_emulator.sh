#!/usr/bin/env bash
set -euo pipefail

export ANDROID_HOME="${ANDROID_HOME:-$HOME/.local/share/android-sdk}"
tools="$ANDROID_HOME/cmdline-tools/latest/bin"
emulator="$ANDROID_HOME/emulator/emulator"
image="system-images;android-35;google_apis;x86_64"
avd=barflarf-test

if [[ ! -x "$emulator" ||
      ! -f "$ANDROID_HOME/system-images/android-35/google_apis/x86_64/package.xml" ]]; then
    if [[ ! -x "$tools/sdkmanager" ]]; then
        printf 'Install the Android command-line tools so sdkmanager is at:\n%s\n' "$tools/sdkmanager" >&2
        exit 1
    fi
    "$tools/sdkmanager" --sdk_root="$ANDROID_HOME" --install emulator "$image"
fi

avds=$("$emulator" -list-avds)
if ! grep -Fxq -- "$avd" <<< "$avds"; then
    if [[ ! -x "$tools/avdmanager" ]]; then
        printf 'Install the Android command-line tools so avdmanager is at:\n%s\n' "$tools/avdmanager" >&2
        exit 1
    fi
    "$tools/avdmanager" create avd --name "$avd" --package "$image" <<< no
fi

exec "$emulator" -avd "$avd" "$@"
