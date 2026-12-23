#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:?Set ANDROID_HOME}}
tools=$sdk/build-tools/35.0.0
jar=$sdk/platforms/android-35/android.jar
src=crates/caber-android
min=26
version=$(awk -F '"' '/^\[workspace.package\]/{pkg=1; next} /^\[/{pkg=0}
    pkg && /^version[[:space:]]*=/ {print $2; exit}' Cargo.toml)
[[ $version =~ ^([0-9]{1,3})\.([0-9]{1,3})\.([0-9]{1,3})$ ]] || exit 1
# Keep the previous APK's 0x01MMmmpp version codes.
IFS=. read -r major minor patch <<< "$version"
(( major < 256 && minor < 256 && patch < 256 )) || exit 1
code=$((0x01000000 + (major << 16) + (minor << 8) + patch))
case ${CABER_ABI:-arm64-v8a} in
    arm64-v8a) abi=arm64-v8a; arch=arm64 ;;
    x86_64) abi=x86_64; arch=x64 ;;
    *) exit 1 ;;
esac
base=Caber-$version-android-$arch
unsigned=$base-unsigned.apk
mkdir -p dist
stage=$(mktemp -d "$PWD/dist/.android.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

if [[ ${1:-} == --sign ]]; then
    [[ ${GITHUB_EVENT_NAME:-} == push && ${GITHUB_REF:-} == refs/heads/main ]] || exit 1
    : "${CABER_ANDROID_PASSWORD:?Missing signing password}"
    printf '%s' "${CABER_ANDROID_KEYSTORE:?Missing keystore}" | base64 -d > "$stage/key.p12"
    unset CABER_ANDROID_KEYSTORE
    apk=$base.apk
    "$tools/apksigner" sign --ks "$stage/key.p12" --ks-type PKCS12 --ks-key-alias caber \
        --ks-pass env:CABER_ANDROID_PASSWORD --key-pass env:CABER_ANDROID_PASSWORD \
        --out "$stage/$apk" "dist/$unsigned"
    unset CABER_ANDROID_PASSWORD
    "$tools/apksigner" verify --print-certs "$stage/$apk" > "$stage/certs"
    expected=7b608ed6e1500753d7a76ee3f9a48a1bb3aa9861442c652c50210b1292175bc6
    [[ $(awk '/^Signer #[0-9]+ certificate SHA-256 digest:/ {print $NF}' "$stage/certs") == "$expected" ]] || {
        echo "Unexpected Android signing certificate" >&2; exit 1;
    }
elif (( $# == 0 )); then
    apk=$unsigned
    export ANDROID_NDK_HOME="$sdk/ndk/28.2.13676358"
    export ANDROID_NDK_ROOT="$ANDROID_NDK_HOME" ANDROID_NDK="$ANDROID_NDK_HOME"
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"
    export CARGO_TARGET_X86_64_LINUX_ANDROID_RUSTFLAGS="$CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS"
    cargo ndk -t "$abi" --platform "$min" -o "$stage/lib" build --locked --release --package caber-android --lib
    native=lib/$abi/libcaber_android.so
    mkdir "$stage/classes"
    javac --release 8 -classpath "$jar" -d "$stage/classes" "$src/CaberActivity.java"
    "$tools/d8" --release --min-api "$min" --lib "$jar" --output "$stage" \
        "$stage"/classes/dev/mewery/caber/*.class
    "$tools/aapt2" compile --dir "$src/res" -o "$stage/res.zip"
    "$tools/aapt2" link -I "$jar" --manifest "$src/AndroidManifest.xml" \
        --min-sdk-version "$min" --target-sdk-version 34 --version-code "$code" \
        --version-name "$version" -o "$stage/base.apk" "$stage/res.zip"
    (cd "$stage" && zip -0qX -MM base.apk classes.dex "$native")
    "$tools/zipalign" -P 16 4 "$stage/base.apk" "$stage/$apk"
else
    echo "Usage: ./scripts/build-android.sh [--sign]" >&2; exit 2
fi

"$tools/zipalign" -c -P 16 4 "$stage/$apk"
(cd "$stage" && sha256sum "$apk" > "$apk.sha256")
mv -- "$stage/$apk" "$stage/$apk.sha256" dist/
if [[ $apk != "$unsigned" ]]; then rm -- "dist/$unsigned" "dist/$unsigned.sha256"; fi
echo "dist/$apk"
