#!/usr/bin/env bash
# Invoked by both CI and the release gate, from the repository root.
set -euo pipefail
cargo build --locked -p gofro-core
agent_test=$(cargo test --locked -p gofro-agent --no-run --message-format json | jq -r 'select(.executable != null) | .executable')
export CORE_BIN="$PWD/target/debug/gofro-core"
python3 deploy/core/tests/managed.py
sudo env CORE_BIN="$CORE_BIN" MIB=1 TEST_LINK=1 TEST_OUTAGE=1 DUPLEX=1 QUIC_PROBE=1 TCP_PROBE=1 \
    PROBE_CLIENTS=20 TCP_PROBE_BYTES=8192 HTTPS_PROBE=1 UDP_STREAM_MBPS=3 UDP_STREAM_SECONDS=2 \
    bash deploy/core/tests/netns.sh
sudo env CORE_BIN="$CORE_BIN" OFFLOAD=0 LANES=4 QUEUES=1 QUEUE=256 SPLIT_DIGEST=1 MIB=1 bash deploy/core/tests/netns.sh
sudo env CORE_BIN="$CORE_BIN" TEST_PMTU=1 TEST_RELOAD=0 TCP_ECN=1 MIB=1 bash deploy/core/tests/netns.sh
sudo env CORE_BIN="$CORE_BIN" bash deploy/core/tests/install.sh
sudo env CORE_BIN="$CORE_BIN" AGENT_TEST="$agent_test" bash deploy/core/tests/controller.sh
sudo env CORE_BIN="$CORE_BIN" unshare -nmpf --mount-proc bash -eu -c '
    mount -t tmpfs -o mode=755 tmpfs /run
    mkdir /run/netns
    bash deploy/server/tests/warp-wireguard.sh
'
