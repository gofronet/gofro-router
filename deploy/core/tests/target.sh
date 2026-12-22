#!/usr/bin/env bash
# Exercise the release ABI, including TLS primitives only reached in a real
# handshake. Pass the exact client command (optionally prefixed with QEMU).
set -euo pipefail
if [[ ${1:-} != --inside ]]; then
    exec unshare -Urn bash "$0" --inside "$(readlink /proc/self/ns/net)" "$@"
fi
[[ $# -ge 3 && $(readlink /proc/self/ns/net) != "${2:?}" && $(readlink /proc/self/ns/net) != "$(readlink /proc/1/ns/net)" ]]
shift 2
ulimit -c 0
ip link set lo up
dir=$(cd "$(dirname "$0")/.." && pwd)
data=$(mktemp -d)
pid=
cleanup() {
    if [[ -n $pid ]]; then
        kill "$pid" 2>/dev/null || :
        wait "$pid" || :
    fi
    rm -rf "$data"
}
trap cleanup EXIT
python3 "$dir/profiles.py" "$data/keys" init 127.0.0.1 vpn.test
python3 "$dir/profiles.py" "$data/keys" add 2
client=$data/keys/client-2.json
server=$data/keys/server.json
"$@" --check --openwrt --config "$client"
"$@" --check --server --config "$server"
listener=("$@")
if [[ -n ${CORE_BIN:-} ]]; then listener=("$CORE_BIN"); fi
"${listener[@]}" --server --test-listen --config "$server" > "$data/listener" &
pid=$!
for _ in {1..100}; do
    if grep -q '^Temporary Core link test' "$data/listener"; then break; fi
    kill -0 "$pid"
    sleep .05
done
grep -q '^Temporary Core link test' "$data/listener"
for lanes in 1 8; do
    "$@" --config "$client" --test-mib "$((lanes * 2))" --lanes "$lanes" > "$data/result"
    cat "$data/result"
    for direction in download upload; do
        grep -q "^$direction: $((lanes * 2100000)) B over $lanes TLS connections" "$data/result"
    done
done
echo 'PASS: target TLS authentication and checked transfers on one and eight connections'
