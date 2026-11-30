#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf 'Usage: %s --version-code CODE --version-name NAME --bundletool JAR\n' "$0"
    printf '       --aapt2 PATH --keystore PATH --key-alias ALIAS [--sdk PATH]\n'
}

fail() {
    printf '%s\n' "$1" >&2
    usage >&2
    exit 1
}

if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    usage
    exit 0
fi

declare -A options=()
while (( $# )); do
    case $1 in
        --version-code|--version-name|--bundletool|--aapt2|--keystore|--key-alias|--sdk)
            [[ -n ${2:-} && $2 != --* ]] || fail "Missing value for $1"
            options[$1]=$2
            shift 2
            ;;
        *) fail "Unknown option: $1" ;;
    esac
done
for flag in --version-code --version-name --bundletool --aapt2 --keystore --key-alias; do
    [[ -v 'options[$flag]' ]] || fail "Missing required option: $flag"
done
version_code=${options[--version-code]}
[[ $version_code =~ ^[1-9][0-9]{0,9}$ ]] && (( version_code <= 2100000000 )) \
    || fail 'Version code must be an integer from 1 to 2100000000.'

bundletool=$(realpath -e -- "${options[--bundletool]}")
aapt2=$(realpath -e -- "${options[--aapt2]}")
keystore=$(realpath -e -- "${options[--keystore]}")
ANDROID_HOME=$(realpath -m -- "${options[--sdk]:-$HOME/.local/share/android-sdk}")
export ANDROID_HOME
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
# Match the pinned NDK in task_build_apk.sh.
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/30.0.16248370"
platform="$ANDROID_HOME/platforms/android-36/android.jar"
d8="$ANDROID_HOME/build-tools/35.0.0/d8"
toolchain="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$toolchain/aarch64-linux-android26-clang"
if [[ ! -f $platform || ! -x $d8 || ! -x $CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER ]]; then
    printf 'Install SDK platform android-36, build-tools 35.0.0 and NDK 30.0.16248370 under %s.\n' "$ANDROID_HOME" >&2
    exit 1
fi

out="$PWD/target/aab"
mkdir -p "$out"
work=$(mktemp -d "$out/work.XXXXXXXX")
trap 'find "$work" -depth -delete' EXIT

CARGO_PROFILE_RELEASE_STRIP=debuginfo cargo build --locked --release --lib \
    --target aarch64-linux-android --target-dir target

base="$work/base"
mkdir -p "$base/manifest" "$base/dex" "$base/lib/arm64-v8a"
cp target/aarch64-linux-android/release/libbarflarf.so "$base/lib/arm64-v8a/"
javac --release 8 -Xlint:-options -classpath "$platform" -d "$work/classes" android/*.java
"$d8" --release --lib "$platform" --min-api 26 --output "$base/dex" \
    "$work/classes/org/barflarf/prototype/"*.class

"$aapt2" compile --dir android/res -o "$work/res.zip"
"$aapt2" link --proto-format -I "$platform" --manifest android/AndroidManifest.xml \
    --version-code "$version_code" --version-name "${options[--version-name]}" \
    -o "$work/resources.apk" "$work/res.zip"
unzip -q "$work/resources.apk" AndroidManifest.xml resources.pb 'res/*' -d "$base"
mv "$base/AndroidManifest.xml" "$base/manifest/"
(cd "$base" && zip -qr "$work/base.zip" manifest dex lib res resources.pb)

# Tell Play to align uncompressed native libraries to 16 KiB in generated APKs.
printf '%s\n' '{"optimizations":{"uncompressNativeLibraries":{"enabled":true,"alignment":"PAGE_ALIGNMENT_16K"}}}' \
    > "$work/BundleConfig.json"
bundle="$work/barflarf.aab"
java -jar "$bundletool" build-bundle --modules="$work/base.zip" \
    --config="$work/BundleConfig.json" --output="$bundle"
java -jar "$bundletool" validate --bundle="$bundle"

signing_args=()
if [[ -v ANDROID_UPLOAD_STORE_PASSWORD ]]; then
    signing_args+=(-storepass:env ANDROID_UPLOAD_STORE_PASSWORD)
fi
if [[ -v ANDROID_UPLOAD_KEY_PASSWORD ]]; then
    signing_args+=(-keypass:env ANDROID_UPLOAD_KEY_PASSWORD)
fi
jarsigner "${signing_args[@]}" -keystore "$keystore" "$bundle" "${options[--key-alias]}"
mv -f -- "$bundle" "$out/barflarf.aab"
printf 'Signed bundle: %s\n' "$out/barflarf.aab"
