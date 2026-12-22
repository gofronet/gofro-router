#!/usr/bin/env bash
# Four disposable namespaces. Never edit the caller's routing or firewall.
set -euo pipefail
if [[ ${1:-} != --inside ]]; then
    exec unshare -Urn bash "$0" --inside "$(readlink /proc/self/ns/net)"
fi
[[ $(readlink /proc/self/ns/net) != "${2:?}" && $(readlink /proc/self/ns/net) != "$(readlink /proc/1/ns/net)" ]]
dir=$(cd "$(dirname "$0")/.." && pwd)
exe=${CORE_BIN:-"$dir/../../target/release/gofro-core"}
router_exe=${ROUTER_BIN:-"$exe"}
if [[ ${TEST_SLOW_LANE:-0} == 1 ]]; then
    # A fixed profile for comparing completion times with one slow connection.
    # Use a fresh set of lanes so only the discovery flow has sent bulk data.
    [[ ${WG_REFERENCE:-0} == 0 && ${TEST_OUTAGE:-0} == 0 && ${TEST_PMTU:-0} == 0 &&
        ${LANES:-8} == 8 && ${FLOWS:-20} == 20 && ${LOSS:-0} == 0 ]] || {
        echo 'TEST_SLOW_LANE requires 8 Core connections, 20 clients and no outages, PMTU tests or random loss' >&2
        exit 1
    }
    TEST_RELOAD=0
    SEGMENT_WAN=1
    DELAY_MS=25
    RATE_MBIT=1000
fi
data=$(mktemp -d)
trap 'jobs -pr | xargs -r kill 2>/dev/null || :; wait || :; rm -rf "$data"' EXIT

namespace() {
    unshare -n sh -c 'ip link set lo up && exec sleep 1800' &
    ns=$!
    for _ in {1..100}; do
        if [[ $(readlink "/proc/$ns/ns/net") != "$(readlink /proc/self/ns/net)" ]]; then return; fi
        sleep .02
    done
    exit 1
}
namespace; srv=$ns
namespace; lan=$ns
namespace; web=$ns
export TEST_SITE_PID=$web
server() { nsenter -t "$srv" -n "$@"; }
client() { nsenter -t "$lan" -n "$@"; }
ip link set lo up
ip link add outer type veth peer name public netns "$srv"
ip link add home type veth peer name pc netns "$lan"
server ip link add wan type veth peer name site netns "$web"
ip link set outer mtu "${WAN_MTU:-1480}"
server ip link set public mtu "${WAN_MTU:-1480}"
if [[ ${SEGMENT_WAN:-0} == 1 || ${TEST_PMTU:-0} == 1 ]]; then
    # Apply netem to wire-sized packets instead of dropping entire GSO bursts.
    ethtool -K outer tso off gso off gro off
    server ethtool -K public tso off gso off gro off
fi
for row in "self outer 192.0.2.2" "$srv public 192.0.2.1" \
           "self home 192.168.50.1" "$lan pc 192.168.50.2" \
           "$srv wan 198.51.100.1" "$web site 198.51.100.2"; do
    read -r pid dev address <<<"$row"
    nsenter --net="/proc/$pid/ns/net" ip link set "$dev" up
    nsenter --net="/proc/$pid/ns/net" ip addr add "$address/24" dev "$dev"
done
if [[ ${TEST_PMTU:-0} == 1 ]]; then
    # Both NICs still report MTU 1480. A link in the middle silently loses
    # larger packets in either direction, without sending fragmentation-needed.
    for pid in self "$srv"; do
        nsenter --net="/proc/$pid/ns/net" nft -f - <<'EOF'
table ip pmtu {
    chain input {
        type filter hook input priority filter; policy accept;
        ip saddr 192.0.2.0/24 ip length > 1280 counter drop
    }
}
EOF
    done
fi
for id in {3..21}; do client ip addr add "192.168.50.$id/24" dev pc; done
client ip route add default via 192.168.50.1
if [[ ${TCP_ECN:-0} == 1 ]]; then
    # Negotiate ECN on the inner TCP sockets without altering the TLS sockets.
    client sysctl -qw net.ipv4.tcp_ecn=1
    nsenter -t "$web" -n sysctl -qw net.ipv4.tcp_ecn=1
fi
sysctl -qw net.ipv4.ip_forward=1
server sysctl -qw net.ipv4.ip_forward=1
server sh "$dir/firewall.sh" wan
server sh "$dir/firewall.sh" wan
ip rule add pref 81 iif home lookup 100
ip route add unreachable default table 100 metric 32767
nft -f - <<'EOF'
table inet test {
    chain postrouting {
        type nat hook postrouting priority srcnat; policy accept;
        oifname "gt0" masquerade
    }
}
EOF
if [[ ${DELAY_MS:-0} != 0 || ${RATE_MBIT:-0} != 0 || ${LOSS:-0} != 0 ]]; then
    impair=(netem delay "${DELAY_MS:-0}ms" loss "${LOSS:-0}%" limit "${NETEM_QUEUE:-20000}")
    if [[ ${RATE_MBIT:-0} != 0 ]]; then impair+=(rate "${RATE_MBIT}mbit"); fi
    up=()
    down=()
    if [[ -n ${NETEM_SEED:-} ]]; then
        [[ $NETEM_SEED =~ ^[1-9][0-9]{0,8}$ ]]
        up=(seed "$NETEM_SEED")
        down=(seed "$((NETEM_SEED + 1))")
    fi
    tc qdisc add dev outer root "${impair[@]}" "${up[@]}"
    server tc qdisc add dev public root "${impair[@]}" "${down[@]}"
fi
if [[ ${HTTPS_PROBE:-0} == 1 ]]; then
    # A separate, short-lived test identity for the site beyond both NATs.
    # This also runs in WireGuard reference mode, without a tunnel CA.
    export HTTPS_DIR="$data"
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
        -days 1 -subj /CN=site.test -addext subjectAltName=DNS:site.test \
        -addext basicConstraints=critical,CA:FALSE -addext extendedKeyUsage=serverAuth \
        -keyout "$data/site.key" -out "$data/site.pem"
fi
nsenter -t "$web" -n python3 "$dir/tests/traffic.py" server &
if [[ ${WG_REFERENCE:-0} == 1 ]]; then
    # Optional reference, under the same netem, NAT and LAN settings.
    # No key or traffic ever leaves these namespaces.
    umask 077
    wg genkey > "$data/local"
    wg genkey > "$data/remote"
    ip link add gt0 type wireguard
    server ip link add gt0 type wireguard
    ip addr add 10.202.0.2/32 dev gt0
    server ip addr add 10.202.0.1/24 dev gt0
    server wg set gt0 listen-port 51820 private-key "$data/remote" \
        peer "$(wg pubkey < "$data/local")" allowed-ips 10.202.0.2/32
    wg set gt0 private-key "$data/local" peer "$(wg pubkey < "$data/remote")" \
        endpoint 192.0.2.1:51820 allowed-ips 0.0.0.0/0
    ip link set gt0 mtu "$((${WAN_MTU:-1480} - 60))" up
    server ip link set gt0 mtu "$((${WAN_MTU:-1480} - 60))" up
    ip route add default dev gt0 table 100 metric 10 proto 186
    echo 'WireGuard kernel reference'
    if [[ ${PACE_MBIT:-0} != 0 ]]; then
        # Compare with a paced kernel tunnel too. Both ends shape inner IP
        # bytes; allow the same 3 ms burst or at least one full GSO buffer.
        [[ $PACE_MBIT =~ ^[1-9][0-9]{0,5}$ ]]
        burst=$((PACE_MBIT * 375))
        if (( burst < 65536 )); then burst=65536; fi
        for pid in self "$srv"; do
            nsenter --net="/proc/$pid/ns/net" tc qdisc replace dev gt0 root handle 1: \
                tbf rate "${PACE_MBIT}mbit" burst "$burst" limit 8mb
            nsenter --net="/proc/$pid/ns/net" tc qdisc replace dev gt0 parent 1:1 \
                fq_codel limit 4096 memory_limit 8mb
        done
        echo "WireGuard TBF + FQ-CoDel: $PACE_MBIT Mbit/s per direction"
    fi
    client python3 "$dir/tests/traffic.py" bench
    exit 0
fi
python3 "$dir/profiles.py" "$data/keys" init 192.0.2.1 vpn.test
python3 "$dir/profiles.py" "$data/keys" add 2
python3 "$dir/profiles.py" "$data/keys" add 3
cp "$data/keys/client-3.json" "$data/revoked.json"
python3 "$dir/profiles.py" "$data/keys" revoke 3
opts=(--queues "${QUEUES:-2}" --lanes "${LANES:-8}" --queue "${QUEUE:-2048}")
opts+=(--rate-mbps "${PACE_MBIT:-0}")
cc=(--tcp-cc "${TCP_CC:-system}")
opts+=("${cc[@]}")
if [[ ${OFFLOAD:-1} == 1 ]]; then opts+=(--offload); fi
vps_affinity=()
router_affinity=()
if [[ -n ${VPS_CPUS:-} ]]; then vps_affinity=(taskset -c "$VPS_CPUS"); fi
if [[ -n ${ROUTER_CPUS:-} ]]; then router_affinity=(taskset -c "$ROUTER_CPUS"); fi
start_vps() {
    nsenter -t "$srv" -n "${vps_affinity[@]}" "$exe" --config "$data/keys/server.json" "${opts[@]}" --status "$data/vps" &
    vps=$!
}
ready() {
    for _ in {1..160}; do
        if grep -q "\"connected\":${LANES:-8}," "$data/router" 2>/dev/null; then return; fi
        kill -0 "$router" "$vps"
        sleep .1
    done
    echo 'tunnel did not become ready' >&2
    exit 1
}
start_router() {
    "${router_affinity[@]}" "$router_exe" --config "$data/keys/client-2.json" "${opts[@]}" --status "$data/router" --openwrt &
    router=$!
}
start_streams() {
    rm -f "$data/resumed" "$data/resume"
    client python3 "$dir/tests/traffic.py" recovery "$data/resumed" > "$data/resume" &
    transfer=$!
    for _ in {1..200}; do
        if grep -qx ready "$data/resume" 2>/dev/null; then return; fi
        kill -0 "$transfer"
        sleep .05
    done
    echo 'LAN streams were not ready for the interruption' >&2
    exit 1
}
check_streams() {
    touch "$data/resumed"
    wait "$transfer"
    cat "$data/resume"
}
if [[ ${TEST_LINK:-0} == 1 ]]; then
    # A transport trial on an occupied host must leave the existing tunnel
    # and its policy alone, and must never qualify as a production endpoint.
    ip link add gt0 type dummy
    server ip link add gt0 type dummy
    before=$(ip -4 route show table all)
    remote_before=$(server ip -4 route show table all)
    nsenter -t "$srv" -n "${vps_affinity[@]}" "$exe" --config "$data/keys/server.json" --server --test-listen "${cc[@]}" &
    trial=$!
    for _ in {1..100}; do
        if [[ -n $(server ss -Hlnt 'sport = :443') ]]; then break; fi
        kill -0 "$trial"
        sleep .05
    done
    if "$router_exe" --config "$data/keys/client-2.json" --probe 2>/dev/null; then exit 1; fi
    if "$router_exe" --config "$data/revoked.json" --test-mib 1 2>/dev/null; then exit 1; fi
    "${router_affinity[@]}" "$router_exe" --config "$data/keys/client-2.json" "${cc[@]}" --test-mib "${LINK_MIB:-2}" \
        --lanes "${LANES:-8}" > "$data/link"
    cat "$data/link"
    grep -Eq '^first TLS connection ready in [0-9]+\.[0-9]+s$' "$data/link"
    grep -Eq "^setup: ${LANES:-8} TLS connections ready in [0-9]+\.[0-9]+s$" "$data/link"
    grep -q '^download: .* (no TUN)$' "$data/link"
    grep -q '^upload: .* (no TUN)$' "$data/link"
    kill "$trial"
    wait "$trial"
    [[ $(ip -4 route show table all) == "$before" && $(server ip -4 route show table all) == "$remote_before" ]]
    ip link del gt0
    server ip link del gt0
    echo 'PASS: standalone mTLS link test preserved both interfaces and routing'
fi
if [[ ${TEST_OUTAGE:-0} == 0 ]]; then start_vps; fi
start_router
if [[ ${TEST_OUTAGE:-0} == 1 ]]; then
    for _ in {1..50}; do
        if [[ -s $data/router ]]; then break; fi
        sleep .1
    done
    grep -q '"connected":0,' "$data/router"
    ip route show table 100 | grep 'default dev gt0'
    start_vps
fi
ready
CORE_BIN="$exe" "$dir/install.sh" --check wan "$data/keys/server.json"
if CORE_BIN="$exe" "$dir/install.sh" --check wan "$data/keys/client-2.json" 2>/dev/null; then exit 1; fi
"$router_exe" --config "$data/keys/client-2.json" "${cc[@]}" --probe
if [[ ${TEST_LINK:-0} == 1 ]]; then
    if "$router_exe" --config "$data/keys/client-2.json" --test-mib 1 2>/dev/null; then exit 1; fi
    echo 'PASS: production listener rejected throughput test, regular probe succeeded'
fi
if [[ ${TEST_PMTU:-0} == 1 ]]; then
    # The fallback must work during a router boot as well as a manual probe.
    grep -Eq 'counter packets [1-9]' <<< "$(server nft list chain ip pmtu input)" ||
        grep -Eq 'counter packets [1-9]' <<< "$(nft list chain ip pmtu input)"
    client python3 "$dir/tests/traffic.py" probe
    echo 'PASS: full-size inner datagrams over a silent WAN path MTU of 1280'
fi
if [[ ${TEST_OUTAGE:-0} == 1 ]]; then
    # Only new connections get the test mark: established lanes must survive.
    nft -f - <<'EOF'
table inet cutoff {
    chain output {
        type filter hook output priority filter; policy accept;
        oifname "outer" tcp dport 443 ct state new ct mark set 1
        ct mark 1 quota over 24 kbytes reject with tcp reset
    }
}
EOF
    if "$router_exe" --config "$data/keys/client-2.json" --probe 2>/dev/null; then exit 1; fi
    nft delete table inet cutoff
    "$router_exe" --config "$data/keys/client-2.json" --probe
    echo 'PASS: preflight rejects a path that cuts off after 24 KiB'
    # First socket stops receiving data. One of the parallel replacements
    # gets an immediate reset; the other candidates can still authenticate.
    nft -f - <<'EOF'
table inet mixed {
    counter rejected {}
    counter lost {}
    chain output {
        type filter hook output priority filter; policy accept;
        oifname "outer" tcp dport 443 tcp flags & (syn | ack) == syn limit rate 1/minute burst 1 packets ct mark set 2 return
        oifname "outer" tcp dport 443 tcp flags & (syn | ack) == syn limit rate 1/minute burst 1 packets counter name rejected reject with tcp reset
    }
    chain input {
        type filter hook input priority filter; policy accept;
        ct mark 2 quota over 24 kbytes counter name lost drop
    }
}
EOF
    "$router_exe" --config "$data/keys/client-2.json" --probe
    for counter in lost rejected; do
        grep -Eq 'packets [1-9]' <<< "$(nft list counter inet mixed "$counter")"
    done
    nft delete table inet mixed
    echo 'PASS: a reset on one probe candidate did not cancel healthy parallel attempts'
    # Read a ClientHello then close without a TLS reply. The first probe
    # loses one socket, the second loses both. Never retry indefinitely.
    nsenter -t "$srv" -n python3 -u - > "$data/eof" <<'PY' &
import socket
with socket.create_server(("192.0.2.1", 9443)) as listener:
    listener.settimeout(10)
    print("ready")
    for _ in range(3):
        conn, _ = listener.accept()
        with conn:
            conn.settimeout(5)
            header = conn.recv(5, socket.MSG_WAITALL)
            assert len(header) == 5 and header[0] == 22
            length = int.from_bytes(header[3:], "big")
            hello = conn.recv(length, socket.MSG_WAITALL)
            assert len(hello) == length and hello[0] == 1
            conn.shutdown(socket.SHUT_WR)
            while conn.recv(4096):
                pass
            print("closed")
PY
    closer=$!
    for _ in {1..100}; do
        if grep -qx ready "$data/eof" 2>/dev/null; then break; fi
        kill -0 "$closer"
        sleep .05
    done
    grep -qx ready "$data/eof"
    server nft -f - <<'EOF'
table ip early_fin {
    counter attempts {}
    chain prerouting {
        type nat hook prerouting priority dstnat; policy accept;
        iifname "public" tcp dport 443 counter name attempts limit rate 1/minute burst 1 packets redirect to :9443
    }
}
EOF
    "$router_exe" --config "$data/keys/client-2.json" --probe
    grep -q 'packets 2 ' <<< "$(server nft list counter ip early_fin attempts)"
    server nft -f - <<'EOF'
flush chain ip early_fin prerouting
add rule ip early_fin prerouting iifname "public" tcp dport 443 counter name attempts limit rate 1/minute burst 2 packets redirect to :9443
EOF
    if "$router_exe" --config "$data/keys/client-2.json" --probe 2>"$data/repeated"; then exit 1; fi
    wait "$closer"
    [[ $(grep -cx closed "$data/eof") == 3 ]]
    grep -q 'tls handshake eof' "$data/repeated"
    grep -q 'packets 4 ' <<< "$(server nft list counter ip early_fin attempts)"
    server nft delete table ip early_fin
    echo 'PASS: one clean EOF during TLS setup recovered, two ended the probe after one retry'
    # A different socket can fail after a successful manual probe. Simulate a
    # silent downstream cutoff on a replacement for lane 0 of the same peer.
    # Neither endpoint should count it or evict the original productive lane.
    nft -f - <<'EOF'
table inet cutoff {
    chain output {
        type filter hook output priority filter; policy accept;
        oifname "outer" tcp dport 443 ct state new ct mark set 1
    }
    chain input {
        type filter hook input priority filter; policy accept;
        ct mark 1 quota over 24 kbytes counter drop
    }
}
EOF
    "$router_exe" --config "$data/keys/client-2.json" --interface gftrial --lanes 1 \
        --status "$data/trial" &
    trial=$!
    for _ in {1..50}; do
        if grep -Eq 'counter packets [1-9]' <<< "$(nft list chain inet cutoff input)"; then break; fi
        sleep .1
    done
    grep -Eq 'counter packets [1-9]' <<< "$(nft list chain inet cutoff input)"
    sleep 2
    grep -q '"connected":0,' "$data/trial"
    grep -q '"sessions":0,' "$data/trial"
    grep -q "\"sessions\":${LANES:-8}," "$data/vps"
    grep -q "\"connected\":${LANES:-8}," "$data/router"
    client python3 "$dir/tests/traffic.py" probe
    kill "$trial"
    wait "$trial"
    nft delete table inet cutoff
    echo 'PASS: a transfer stall on a new socket cannot replace a working lane'
fi
python3 - "$data" <<'PY'
import sys, json, os
from pathlib import Path
os.umask(0o077)
path = Path(sys.argv[1])
client = json.loads((path / "keys/client-2.json").read_text())
for name, changes in (("id", {"id": 3}), ("warp", {"warp": True}), ("name", {"server_name": "wrong.test"})):
    (path / f"{name}.json").write_text(json.dumps({**client, **changes}))
PY
python3 "$dir/profiles.py" "$data/foreign" init 192.0.2.1 vpn.test
python3 "$dir/profiles.py" "$data/foreign" add 2
python3 - "$data" <<'PY'
import json, sys, os
from pathlib import Path
os.umask(0o077)
path = Path(sys.argv[1])
other = json.loads((path / "foreign/client-2.json").read_text())
other["identity"]["ca"] = (path / "keys/ca.pem").read_text()
(path / "untrusted.json").write_text(json.dumps(other))
PY
for bad in id warp name revoked untrusted; do
    if "$router_exe" --config "$data/$bad.json" --probe 2>/dev/null; then
        echo "accepted invalid $bad profile" >&2
        exit 1
    fi
done
echo 'PASS: mutual TLS, server name, certificate revocation, address and WARP authorization'
if [[ ${TEST_RELOAD:-1} == 1 ]]; then
    revision() {
        for _ in {1..75}; do
            if grep -q "\"revision\":$1," "$data/vps" && grep -q "\"connected\":$2," "$data/vps"; then return; fi
            sleep .1
        done
        cat "$data/vps" >&2
        exit 1
    }
    lanes=${LANES:-8}
    revision 3 "$lanes"
    python3 "$dir/profiles.py" "$data/keys" add 3
    kill -HUP "$vps"
    revision 4 "$lanes"
    "$router_exe" --config "$data/keys/client-3.json" --interface gt1 --lanes 1 &
    friend=$!
    revision 4 "$((lanes + 1))"
    # Only locally originated test traffic uses the friend's TUN. Forwarded
    # home traffic still uses the owner's policy route in table 100.
    ip route add 198.51.100.2/32 dev gt1 src 10.202.0.3
    python3 "$dir/tests/traffic.py" probe
    client python3 "$dir/tests/traffic.py" probe
    cp "$data/keys/client-3.json" "$data/revoked.json"
    python3 "$dir/profiles.py" "$data/keys" revoke 3
    kill -HUP "$vps"
    revision 5 "$lanes"
    kill -0 "$friend"
    python3 - <<'PY'
import os, socket
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
    s.bind(("10.202.0.3", 0))
    s.connect(("198.51.100.2", 9000))
    s.settimeout(1)
    s.send(os.urandom(64))
    try:
        s.recv(2048)
    except TimeoutError:
        pass
    else:
        raise RuntimeError("revoked client still receives traffic")
PY
    client python3 "$dir/tests/traffic.py" probe
    kill "$friend"
    wait "$friend"
    echo 'PASS: owner and friend data paths, revoked TUN blocked while owner keeps forwarding'
    if "$router_exe" --config "$data/revoked.json" --probe 2>/dev/null; then exit 1; fi
    grep -q "\"sessions\":$lanes," "$data/router"
    cp "$data/keys/server.json" "$data/saved.json"
    printf '{}\n' > "$data/keys/server.json"
    kill -HUP "$vps"
    "$router_exe" --config "$data/keys/client-2.json" --probe
    mv "$data/saved.json" "$data/keys/server.json"
    python3 "$dir/profiles.py" "$data/keys" renew-server
    kill -HUP "$vps"
    revision 6 "$lanes"
    "$router_exe" --config "$data/keys/client-2.json" --probe
    grep -q "\"sessions\":$lanes," "$data/router"
    echo 'PASS: server certificate rotation without interrupting existing sessions'
    echo 'PASS: live revocation, retained owner sessions and rejected malformed reload'
fi
client python3 "$dir/tests/traffic.py" probe
if [[ ${TEST_OUTAGE:-0} == 1 ]]; then
    # Lose one outer connection. Its replacement must leave all healthy
    # lanes and the existing TUN alone.
    if (( ${LANES:-8} > 1 )); then
        sessions=$(sed -n 's/.*"sessions":\([0-9]*\),.*/\1/p' "$data/router")
        if (( ${LANES:-8} >= 4 )); then
            # Identify the connection carrying DNS by its traffic, independent
            # of TCP port assignment and the order in which the lanes joined.
            nft -f - <<'EOF'
table inet partial {
    set control { type inet_service; flags dynamic; size 32; }
    chain output {
        type filter hook output priority filter; policy accept;
        oifname "outer" tcp dport 443 ip length > 512 add @control { tcp sport }
    }
}
EOF
            client python3 "$dir/tests/traffic.py" control
            nft -f - <<'EOF'
flush chain inet partial output
add rule inet partial output oifname "outer" tcp dport 443 tcp sport @control counter drop
EOF
            # Only the upstream is cut. New control traffic must use another
            # lane before the failed socket's 8 s timeout and without redialing.
            for _ in {1..55}; do
                if grep -q '"stalled":1,' "$data/router" && grep -q '"stalled":1,' "$data/vps"; then break; fi
                sleep .1
            done
            grep -Eq 'counter packets [1-9]' <<< "$(nft list chain inet partial output)"
            client python3 "$dir/tests/traffic.py" control
            for host in router vps; do
                grep -q '"stalled":1,' "$data/$host"
                grep -q "\"connected\":${LANES:-8}," "$data/$host"
            done
            grep -q "\"sessions\":$sessions," "$data/router"
            echo 'PASS: control traffic switched away from a one-way outage before reconnect'
        else
            port=$(ss -Hnt 'dport = :443' | awk '$1=="ESTAB" && !seen++ {sub(/^.*:/,"",$4); print $4}')
            [[ $port =~ ^[0-9]+$ ]]
            nft -f - <<EOF
table inet partial {
    chain output { type filter hook output priority filter; policy accept; oifname "outer" tcp sport $port drop; }
    chain input { type filter hook input priority filter; policy accept; iifname "outer" tcp dport $port drop; }
}
EOF
        fi
        for _ in {1..130}; do
            if grep -q "\"sessions\":$((sessions + 1))," "$data/router"; then break; fi
            if grep -q '"connected":0,' "$data/router"; then exit 1; fi
            sleep .1
        done
        nft delete table inet partial
        ready
        grep -q "\"sessions\":$((sessions + 1))," "$data/router"
        grep -q '"stalled":0,' "$data/router"
        client python3 "$dir/tests/traffic.py" probe
        echo 'PASS: one blackholed connection replaced, all other sessions retained'
    fi
    # Blackhole established sockets without a FIN/RST. Exercise heartbeat,
    # exponential backoff and recovery while every client still has its TUN.
    start_streams
    before=$(awk '/gt0:/ {print $2}' /proc/net/dev)
    nft -f - <<'EOF'
table inet outage {
    chain output { type filter hook output priority filter; policy accept; oifname "outer" drop; }
    chain input { type filter hook input priority filter; policy accept; iifname "outer" drop; }
}
EOF
    for _ in {1..220}; do
        if grep -q '"connected":0,' "$data/router"; then break; fi
        sleep .1
    done
    grep -q '"connected":0,' "$data/router"
    ip route show table 100 | grep 'default dev gt0'
    if client python3 "$dir/tests/traffic.py" probe 2>/dev/null; then exit 1; fi
    nft delete table inet outage
    ready
    check_streams
    client python3 "$dir/tests/traffic.py" probe
    [[ $(awk '/gt0:/ {print $2}' /proc/net/dev) -gt $before ]]
    echo 'PASS: offline boot, WAN blackhole, heartbeat timeout and reconnection'
    # Simulate the old process dying between status publications. The kernel
    # removes the non-persistent TUN; only the permanent guard route may remain.
    kill -KILL "$router"
    wait "$router" || [[ $? == 137 ]]
    [[ -s $data/router ]]
    # Keep the stale status in place, but never let ready() mistake it for
    # a publication by the replacement process after it restores the route.
    ln "$data/router" "$data/pre-crash"
    ip route show table 100 | grep 'unreachable default'
    if ip route get 198.51.100.2 from 192.168.50.2 iif home 2>/dev/null; then exit 1; fi
    ip route add blackhole default metric 10 proto static table 100
    if timeout 4 "$router_exe" --config "$data/keys/client-2.json" --openwrt; then exit 1; else [[ $? != 124 ]]; fi
    ip route show table 100 | grep 'blackhole default.*metric 10'
    ip route del blackhole default metric 10 proto static table 100
    # Lose the first new socket after the TLS handshake. The client should
    # try multiple candidates for that lane, yet register only one of them.
    for _ in {1..120}; do
        if grep -q '"connected":0,' "$data/vps"; then break; fi
        sleep .1
    done
    grep -q '"connected":0,' "$data/vps"
    previous=$(sed -n 's/.*"sessions":\([0-9]*\),.*/\1/p' "$data/vps")
    nft -f - <<'EOF'
table inet startup {
    counter requests {}
    counter lost {}
    chain output {
        type filter hook output priority filter; policy accept;
        oifname "outer" tcp dport 443 tcp flags & (syn | ack) == syn counter name requests limit rate 1/minute burst 1 packets ct mark set 2
    }
    chain input {
        type filter hook input priority filter; policy accept;
        ct mark 2 quota over 24 kbytes counter name lost drop
    }
}
EOF
    start_router
    for _ in {1..60}; do
        if [[ ! $data/router -ef $data/pre-crash && $(ip route show table 100) == *'default dev gt0'* ]]; then break; fi
        sleep .1
    done
    [[ ! $data/router -ef $data/pre-crash ]]
    ip route show table 100 | grep 'default dev gt0'
    ready
    requests=$(nft list counter inet startup requests | awk '/packets/ { print $2 }')
    (( requests >= ${LANES:-8} + 2 ))
    grep -Eq 'packets [1-9]' <<< "$(nft list counter inet startup lost)"
    nft delete table inet startup
    for _ in {1..40}; do
        if grep -q "\"connected\":${LANES:-8}," "$data/vps"; then break; fi
        sleep .1
    done
    grep -q "\"sessions\":$((previous + ${LANES:-8}))," "$data/vps"
    grep -q "\"sessions\":${LANES:-8}," "$data/router"
    echo "PASS: $requests TCP attempts, exactly ${LANES:-8} new sessions on each side"
    client python3 "$dir/tests/traffic.py" probe
    # Publication failures are retried; they must not terminate data sessions.
    rm "$data/router"
    mkdir "$data/router"
    sleep 1.2
    client python3 "$dir/tests/traffic.py" probe
    rmdir "$data/router"
    ready
    echo 'PASS: SIGKILL, fail-closed restart, foreign route refusal and status recovery'
fi
if [[ ${TEST_SLOW_LANE:-0} == 1 ]]; then
    # Identify the same bulk lane on both ends without depending on ephemeral
    # TCP port ordering. The echo exceeds the short-flow credit in both directions.
    client python3 - <<'PY'
import os, socket
with socket.create_connection(("198.51.100.2", 9000), timeout=10) as s:
    data = os.urandom(384 * 1024)
    s.sendall(b"R" + data)
    with s.makefile("rb") as stream:
        assert stream.read(len(data)) == data
PY
    port=$(ss -HntiO 'dport = :443' | awk '$1=="ESTAB" {
        sent=0; received=0
        for(i=6;i<=NF;i++){
          if($i~/^bytes_sent:/){split($i,s,":");sent=s[2]+0}
          if($i~/^bytes_received:/){split($i,r,":");received=r[2]+0}
        }
        if(sent>262144 && received>262144){sub(/^.*:/,"",$4);print $4}
    }')
    [[ $port =~ ^[0-9]+$ ]]
    for row in 'self outer sport' "$srv public dport"; do
        read -r pid dev field <<< "$row"
        ctl=(nsenter --net="/proc/$pid/ns/net" tc)
        "${ctl[@]}" qdisc replace dev "$dev" root handle 1: prio bands 2 priomap 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1
        "${ctl[@]}" qdisc add dev "$dev" parent 1:1 handle 10: netem delay 25ms limit 192 rate 25mbit
        "${ctl[@]}" qdisc add dev "$dev" parent 1:2 handle 20: netem delay 25ms limit 20000 rate 1000mbit
        "${ctl[@]}" filter add dev "$dev" parent 1: protocol ip prio 1 u32 \
            match ip protocol 6 0xff match ip "$field" "$port" 0xffff flowid 1:1
    done
    echo "One bulk TCP connection limited to 25 Mbit/s each way"
    sleep 4 # Expire the discovery flow before distributing the transfers.
fi
if [[ -n ${TCP_TRACE:-} ]]; then
    (
        while true; do
            date +%s.%N
            ss -ntio 'dport = :443'
            server ss -ntio 'sport = :443'
            client ss -ntio 'dport = :9000'
            nsenter -t "$web" -n ss -ntio 'sport = :9000'
            ip -s link show gt0
            server ip -s link show gt0
            tc -s qdisc show dev gt0
            server tc -s qdisc show dev gt0
            sleep 1
        done
    ) > "$TCP_TRACE" &
    trace=$!
fi
python3 "$dir/tests/traffic.py" usage "$router" "$vps" > "$data/before"
client python3 "$dir/tests/traffic.py" bench "$router" "$vps"
python3 "$dir/tests/traffic.py" usage "$router" "$vps" > "$data/after"
if [[ ${TEST_SLOW_LANE:-0} == 1 ]]; then
    for row in 'self outer' "$srv public"; do
        read -r pid dev <<< "$row"
        bytes=$(nsenter --net="/proc/$pid/ns/net" tc -s qdisc show dev "$dev" |
            awk '/^qdisc netem 10:/ {getline; print $2}')
        (( bytes > 1048576 ))
        echo "$dev slow lane: $bytes bytes"
    done
fi
if [[ -n ${TCP_TRACE:-} ]]; then kill "$trace"; fi
python3 - "$data" "$router" "$vps" <<'PY'
import json, sys, time
from pathlib import Path
before, after = ((Path(sys.argv[1]) / name).read_text().splitlines() for name in ("before", "after"))
duration = float(after[0]) - float(before[0])
for i, (role, pid) in enumerate(zip(("router", "vps"), sys.argv[2:]), 1):
    start, rx0, tx0 = before[i].split()
    stop, rx1, tx1 = after[i].split()
    cpu = (float(stop) - float(start)) / duration
    path = Path(sys.argv[1]) / role
    previous = json.loads(path.read_text())["updated"]
    for _ in range(30):
        stats = json.loads(path.read_text())
        if stats["updated"] != previous:
            break
        time.sleep(0.1)
    assert stats["updated"] != previous and stats["tx_bytes"] and stats["rx_bytes"]
    assert stats["dropped"] == sum(stats["dropped_" + kind] for kind in ("invalid", "offline", "queue", "early"))
    memory = next(s for s in Path(f"/proc/{pid}/status").read_text().splitlines() if s.startswith("VmHWM:"))
    print(role, f"CPU: {cpu:.2f} cores,", memory, stats)
    print(role, f"TUN drops during benchmark: RX {int(rx1)-int(rx0)}, TX {int(tx1)-int(tx0)}")
PY
start_streams
kill "$vps"
wait "$vps"
for _ in {1..60}; do
    if grep -q '"connected":0,' "$data/router"; then break; fi
    sleep .1
done
grep -q '"connected":0,' "$data/router"
ip route show table 100 | grep 'default dev gt0'
start_vps
ready
check_streams
client python3 "$dir/tests/traffic.py" probe
kill "$router"
wait "$router"
ip route show table 100 | grep 'unreachable default'
if ip route get 198.51.100.2 from 192.168.50.2 iif home 2>/dev/null; then exit 1; fi
echo 'PASS: reconnect, retained TUN and fail-closed routing'
