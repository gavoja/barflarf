#!/usr/bin/env bash
set -euo pipefail

# cargo-apk builds the native libraries but cannot declare services or include classes.dex.
apk_dir=$(cd -- "$1" && pwd)
android_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
build_tools="$ANDROID_HOME/build-tools/35.0.0"
platform="$ANDROID_HOME/platforms/android-35/android.jar"
work=$(mktemp -d "$apk_dir/java.XXXXXXXX")
trap 'find "$work" -depth -delete' EXIT
# Do not leave an installable but incomplete APK if packaging fails.
mv -- "$apk_dir/barflarf.apk" "$work/native.apk"
mkdir "$work/payload"
javac --release 8 -Xlint:-options -classpath "$platform" -d "$work/classes" "$android_dir"/*.java
"$build_tools/d8" --lib "$platform" --min-api 26 --output "$work/payload" \
    "$work/classes/org/barflarf/prototype/"*.class

manifest=$(<"$apk_dir/AndroidManifest.xml")
closing='</application>'
[[ "$manifest" == *"$closing"* ]]
service=$(cat <<'XML'
<meta-data android:name="com.google.android.gms.car.application" android:resource="@xml/automotive_app_desc" />
<service android:name="org.barflarf.prototype.BarflarfService" android:exported="true"
         android:foregroundServiceType="mediaPlayback">
    <intent-filter><action android:name="android.media.browse.MediaBrowserService" /></intent-filter>
</service>
</application>
XML
)
printf '%s\n' "${manifest/"$closing"/"$service"}" > "$work/AndroidManifest.xml"
unzip -q "$apk_dir/barflarf-unaligned.apk" 'lib/*' -d "$work/payload"
"$build_tools/aapt" package -I "$platform" -M "$work/AndroidManifest.xml" \
    -S "$android_dir/res" -0 so -F "$work/with-java.apk" "$work/payload"
"$build_tools/zipalign" -f -P 16 4 "$work/with-java.apk" "$work/aligned.apk"
keystore="${CARGO_APK_DEV_KEYSTORE:-${ANDROID_USER_HOME:-${ANDROID_SDK_HOME:-$HOME}/.android}/debug.keystore}"
"$build_tools/apksigner" sign --ks "$keystore" \
    --ks-pass "pass:${CARGO_APK_DEV_KEYSTORE_PASSWORD:-android}" \
    --out "$apk_dir/barflarf.apk" "$work/aligned.apk"
