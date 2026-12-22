#!/usr/bin/env bash
# Exercise binaries from the ZIP, not the workspace or a user's installed server.
set -euo pipefail
umask 077
if (( $# != 2 )); then echo 'Usage: scripts/smoke.sh linux|vps|server path.zip' >&2; exit 2; fi
mode=$1
case "$mode" in linux|vps|server) ;; *) exit 2 ;; esac
archive=$(realpath -- "$2")
(cd "$(dirname -- "$archive")" && sha256sum -c "$(basename -- "$archive").sha256")
tmp=$(mktemp -d)
root="$tmp/server profile"
manager="$tmp/bin/sorcery-server-manager"
server="$tmp/bin/sorcery-server"
client="$tmp/bin/sorcery-client"
running=false
cleanup() {
    if $running; then "$manager" --cli --root "$root" stop || return 1; fi
    rm -rf -- "$tmp"
}
trap cleanup EXIT
unset SORCERY_SERVER_BIN
export XDG_CONFIG_HOME="$tmp/config" XDG_DATA_HOME="$tmp/data"
unzip -q "$archive" -d "$tmp/bin"
[[ -x $server ]]
if [[ $mode != linux ]]; then [[ ! -e $client ]]; fi
if [[ $mode == server ]]; then [[ ! -e $manager ]]; else [[ -x $manager ]]; fi
if [[ $mode == linux ]]; then [[ -x $client ]]; fi
for exe in "$server" "$manager"; do
    [[ -e $exe ]] || continue
    if [[ $mode == linux && $exe == "$manager" ]]; then continue; fi
    libs=$(ldd "$exe")
    if grep -Ei 'not found|lib(X11|xcb|wayland|GL|EGL|gtk|asound|pulse|pipewire|opus)' <<< "$libs"; then
        echo "Unexpected dependency for $exe" >&2; exit 1
    fi
done
port=$(python3 -c 'import socket
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
    sock.bind(("127.0.0.1", 0))
    print(sock.getsockname()[1])')
"$server" init --name SmokeTest --root "$root" --bind 127.0.0.1 --port "$port" >"$tmp/init" 2>&1
for file in server.db admin.key cert.der key.der config.toml; do [[ -s $root/$file ]]; done
if [[ $mode != server ]]; then
    running=true
    "$manager" --cli --root "$root" start
    "$manager" --cli --root "$root" status
    if [[ $mode == linux ]]; then
        printf '/list\n/quit\n' | timeout 30 "$client" --cli "127.0.0.1:$port" \
            --no-desktop --no-audio --cert "$root/cert.der" --save smoke >"$tmp/client"
        grep -Fq SmokeTest "$tmp/client"
        grep -Fq 'servers.smoke' "$XDG_CONFIG_HOME/sorceryvoice/client.toml"
    fi
    "$manager" --cli --root "$root" export "$tmp/check.sorcerybak"
    "$manager" --cli --root "$root" stop
    running=false
    "$manager" --cli --root "$tmp/restored" import "$tmp/check.sorcerybak"
    cmp "$root/cert.der" "$tmp/restored/cert.der"
    root="$tmp/restored"
    running=true
    "$manager" --cli --root "$root" start
    "$manager" --cli --root "$root" status
    "$manager" --cli --root "$root" stop
    running=false
fi
echo "Smoke test passed: $mode"
