#!/usr/bin/env bash
set -euo pipefail

usage() {
    echo "Usage: ./build.sh [linux|vps|server|windows|source]"
}

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
if (( $# > 1 )); then usage >&2; exit 2; fi
mode=${1:-linux}
case "$mode" in
    -h|--help) usage; exit 0 ;;
    linux|vps|server|windows|source) ;;
    *) usage >&2; exit 2 ;;
esac
version=$(awk '/^\[workspace.package\]/{pkg=1; next} /^\[/{pkg=0}
    pkg && /^version[[:space:]]*=/ {split($0,a,"\"");print a[2];exit}' Cargo.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][A-Za-z0-9.+-]+)?$ ]] || {
    echo "Invalid workspace.package.version" >&2; exit 1;
}
mkdir -p dist
stage=$(mktemp -d "$PWD/dist/.build.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
docs=(README.md CLIENT.md SERVER.md MANAGER.md AUDIO.md PROTOCOL.md PERFORMANCE.md SorceryVoice.png)
bins=(sorcery-client sorcery-server sorcery-server-manager)
suffix=
linux_target=x86_64-unknown-linux-gnu
profile=target/$linux_target/release
if [[ $mode != source ]]; then
    host=$(rustc -vV | awk '/^host: / {print $2}')
    [[ $host == "$linux_target" ]] || {
        echo "Expected Linux x86_64 GNU host; on Windows use build.ps1" >&2; exit 1;
    }
fi

case "$mode" in
    linux)
        platform=linux-x64
        cargo build --locked --release --bins --target "$linux_target" --target-dir target \
            -p sorcery-client -p sorcery-server -p sorcery-server-manager
        ;;
    server)
        platform=server-linux-x64
        bins=(sorcery-server)
        cargo build --locked --release --target "$linux_target" --target-dir target \
            -p sorcery-server --bin sorcery-server
        ;;
    vps)
        platform=vps-linux-x64
        bins=(sorcery-server sorcery-server-manager)
        profile=target/vps/$linux_target/release
        cargo build --locked --release --bins --target "$linux_target" --target-dir target/vps --no-default-features \
            -p sorcery-server -p sorcery-server-manager
        ;;
    windows)
        platform=windows-x64
        suffix=.exe
        triple=x86_64-pc-windows-gnullvm
        profile=target/sv-cross/$triple/release
        export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang
        export CXX_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang++
        export AR_x86_64_pc_windows_gnullvm=llvm-ar
        export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=$CC_x86_64_pc_windows_gnullvm
        # Isolate the static archive from MinGW's libunwind.dll.a import library.
        unwind=$("$CC_x86_64_pc_windows_gnullvm" -print-file-name=libunwind.a)
        [[ -f $unwind && $unwind == /* ]] || {
            echo "llvm-mingw: cannot locate static libunwind.a" >&2; exit 1;
        }
        mkdir -p target/sv-cross
        cp -- "$unwind" target/sv-cross/libunwind.a
        for bin in "${bins[@]}"; do
            cargo rustc --release --locked --target "$triple" --target-dir target/sv-cross \
                -p "$bin" --bin "$bin" -- -L "native=$PWD/target/sv-cross" -l static=unwind
        done
        ;;
    source)
        platform=source
        ;;
esac

archive=SorceryVoice-$version-$platform.zip
if [[ $mode == source ]]; then
    # Include build inputs, never a developer's target/, local keys or server profiles.
    inputs=(.cargo/config.toml .gitignore .gitattributes Cargo.toml Cargo.lock
        build.sh build.ps1 .github/workflows/ci.yml scripts/smoke.sh "${docs[@]}"
        vendor/pulseaudio/{README,LICENSE}.md)
    find crates vendor/pulseaudio/src -type f \( -name '*.rs' -o -name Cargo.toml \) -print0 > "$stage/inputs"
    inputs+=(vendor/pulseaudio/Cargo.toml)
    while IFS= read -r -d '' file; do inputs+=("$file"); done < "$stage/inputs"
    mkdir "$stage/SorceryVoice"
    cp --parents -- "${inputs[@]}" "$stage/SorceryVoice/"
    (cd "$stage" && zip -9qrX "$archive" SorceryVoice)
else
    files=("${docs[@]}")
    if [[ $mode == linux ]]; then files+=(vendor/pulseaudio/LICENSE.md); fi
    for bin in "${bins[@]}"; do
        file=$profile/$bin$suffix
        [[ -s $file ]] || { echo "Missing binary: $file" >&2; exit 1; }
        files+=("$file")
    done
    zip -9qjX -MM "$stage/$archive" "${files[@]}"
fi
(cd "$stage" && sha256sum "$archive" > "$archive.sha256")
mv -f -- "$stage/$archive" "$stage/$archive.sha256" dist/
echo "dist/$archive"
