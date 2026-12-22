#!/usr/bin/env bash
# Invoked by both CI and the release gate, from the repository root.
set -euo pipefail
# After sudo + unshare -Ur, namespace root cannot traverse a runner's private
# home directory. Stage just the test inputs outside it, without changing any
# permissions on the checkout or dropping the user namespace.
stage=$(sudo mktemp -d /tmp/gofro-core-ci.XXXXXXXX)
trap 'sudo rm -rf -- "$stage"' EXIT
tests=$stage/deploy/core/tests
if [[ ${1:-} == --target ]]; then
    binary=${2:?missing Core executable}
    shift 2
    sudo install -Dm644 deploy/core/tests/target.sh "$tests/target.sh"
    sudo install -m644 deploy/core/profiles.py "$stage/deploy/core/"
    sudo install -m755 "$binary" "$stage/gofro-core"
    sudo bash "$tests/target.sh" "$@" "$stage/gofro-core"
    exit 0
fi
cargo build --locked -p gofro-core
agent_test=$(cargo test --locked -p gofro-agent --no-run --message-format json | jq -r 'select(.executable != null) | .executable')
export CORE_BIN="$PWD/target/debug/gofro-core"
python3 deploy/core/tests/managed.py
sudo install -d "$stage/deploy/openwrt"
sudo cp -R deploy/core deploy/server "$stage/deploy/"
sudo cp -R deploy/openwrt/root "$stage/deploy/openwrt/"
sudo install -m755 "$CORE_BIN" "$stage/gofro-core"
sudo install -m755 "$agent_test" "$stage/agent-test"
CORE_BIN=$stage/gofro-core
sudo env CORE_BIN="$CORE_BIN" MIB=1 TEST_LINK=1 TEST_OUTAGE=1 DUPLEX=1 QUIC_PROBE=1 TCP_PROBE=1 \
    PROBE_CLIENTS=20 TCP_PROBE_BYTES=8192 HTTPS_PROBE=1 UDP_STREAM_MBPS=3 UDP_STREAM_SECONDS=2 \
    bash "$tests/netns.sh"
sudo env CORE_BIN="$CORE_BIN" OFFLOAD=0 LANES=4 QUEUES=1 QUEUE=256 SPLIT_DIGEST=1 MIB=1 bash "$tests/netns.sh"
sudo env CORE_BIN="$CORE_BIN" TEST_PMTU=1 TEST_RELOAD=0 TCP_ECN=1 MIB=1 bash "$tests/netns.sh"
sudo env CORE_BIN="$CORE_BIN" bash "$tests/install.sh"
sudo env CORE_BIN="$CORE_BIN" AGENT_TEST="$stage/agent-test" bash "$tests/controller.sh"
sudo env CORE_BIN="$CORE_BIN" unshare -nmpf --mount-proc bash -eu -c '
    # On Ubuntu /etc/resolv.conf points into /run/systemd/resolve. Preserve
    # the resolver fixture when hiding the host network namespaces and sockets.
    resolver=$(readlink -f /etc/resolv.conf)
    exec 3</etc/resolv.conf
    mount -t tmpfs -o mode=755 tmpfs /run
    if [[ $resolver == /run/* ]]; then
        install -Dm644 /proc/self/fd/3 "$resolver"
    fi
    exec 3<&-
    mkdir /run/netns
    bash "$1"
' bash "$stage/deploy/server/tests/warp-wireguard.sh"
