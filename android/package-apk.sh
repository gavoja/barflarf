#!/usr/bin/env bash
set -euo pipefail

# cargo-apk builds the native APK but cannot include classes.dex.
apk_dir=$(cd -- "$1" && pwd)
java_source="$(dirname -- "${BASH_SOURCE[0]}")/BarflarfActivity.java"
build_tools="$ANDROID_HOME/build-tools/35.0.0"
platform="$ANDROID_HOME/platforms/android-35/android.jar"
work="$apk_dir/java"
mkdir -p "$work"
# Do not leave a signed APK with a missing activity if the Java build fails.
mv -- "$apk_dir/barflarf.apk" "$work/native.apk"
javac --release 8 -Xlint:-options -classpath "$platform" -d "$work" "$java_source"
"$build_tools/d8" --lib "$platform" --min-api 26 --output "$work" \
    "$work/org/barflarf/prototype/BarflarfActivity.class"
cp -- "$apk_dir/barflarf-unaligned.apk" "$work/with-java.apk"
(cd "$work" && "$build_tools/aapt" add with-java.apk classes.dex)
"$build_tools/zipalign" -f -P 16 4 "$work/with-java.apk" "$work/aligned.apk"
keystore="${CARGO_APK_DEV_KEYSTORE:-${ANDROID_USER_HOME:-${ANDROID_SDK_HOME:-$HOME}/.android}/debug.keystore}"
"$build_tools/apksigner" sign --ks "$keystore" \
    --ks-pass "pass:${CARGO_APK_DEV_KEYSTORE_PASSWORD:-android}" \
    --out "$apk_dir/barflarf.apk" "$work/aligned.apk"
