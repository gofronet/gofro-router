#!/usr/bin/env bash
# Simulate netifd/procd only. Use Linux WireGuard, TUN, mTLS, nft and the Rust controller.
set -euo pipefail
if [[ ${1:-} != --inside ]]; then
    exec unshare -Urnmpf --mount-proc bash "$0" --inside "$(readlink /proc/self/ns/mnt)" "$(readlink /proc/self/ns/net)"
fi
[[ $$ == 1 && $(readlink /proc/self/ns/mnt) != "${2:?}" && $(readlink /proc/self/ns/net) != "${3:?}" ]]
dir=$(cd "$(dirname "$0")/.." && pwd)
helpers=$dir/../openwrt/root/usr/libexec/gofro
mount -t tmpfs -o mode=755 tmpfs /opt
cp "${AGENT_TEST:?set AGENT_TEST to the gofro-agent unit test executable}" /opt/agent-test
cp "$(command -v wg)" /opt/wg
# Ubuntu's /usr/bin/awk points through /etc/alternatives, hidden by the
# disposable /etc mounted below. Keep the runner's actual awk for the helpers.
cp -L "$(command -v awk)" /opt/awk
cp "${CORE_BIN:-"$dir/../../target/release/gofro-core"}" /opt/gofro-core
cp -R "$helpers" /opt/helpers
cp "$dir/../openwrt/root/etc/hotplug.d/iface/90-gofro-route" /opt/hotplug
cp "$dir/../openwrt/root/etc/init.d/gofro-core" /opt/core-init
python3 "$dir/profiles.py" /opt/keys init 127.0.0.1 vpn.test
python3 "$dir/profiles.py" /opt/keys add 2 --warp
python3 "$dir/profiles.py" /opt/keys add 3 --warp
python3 "$dir/profiles.py" /opt/keys add 4
mkdir -p /opt/upper/bin /opt/upper/libexec/gofro /opt/work
mount -t overlay overlay -o lowerdir=/usr,upperdir=/opt/upper,workdir=/opt/work,userxattr /usr
mount -t tmpfs -o mode=755 tmpfs /etc
mount -t tmpfs -o mode=1777 tmpfs /tmp
export PATH=/opt:/usr/bin:/usr/sbin:/bin:/sbin
export GOFRO_MODE_LOCK=/opt/mode.lock
mkdir -p /etc/gofro /etc/init.d /etc/wireguard /usr/libexec/gofro
cp /opt/helpers/{mode,service,tunnel} /usr/libexec/gofro/
chmod 755 /usr/libexec/gofro/*
install -m755 /opt/gofro-core /usr/bin/gofro-core
ip link set lo up
ip link add br-lan type dummy
ip address add 192.168.8.1/24 dev br-lan
ip link set br-lan up
cat > /opt/uci <<'EOF'
#!/bin/sh
case "$3" in
    gofro.main.interface) echo gt0 ;;
    gofro.main.memory_profile) echo "${MEMORY:-compact}" ;;
    gofro.main.core_upload_mbps) echo "${RATE:-935}" ;;
    gofro.main.core_tcp_cc) echo "${ALGORITHM:-cubic}" ;;
    gofro.main.core_lanes) echo "${CHANNELS:-15}" ;;
    network.gt0.mtu) echo 1360 ;;
    *) exit 1 ;;
esac
EOF
cat > /opt/ifup <<'EOF'
#!/bin/sh
set -eu
ip link add "$1" type wireguard
ip addr add 10.202.0.2/32 dev "$1"
ip link set "$1" up
EOF
cat > /opt/ifdown <<'EOF'
#!/bin/sh
if ip link show "$1" >/dev/null 2>&1; then ip link del "$1"; fi
EOF
cat > /etc/init.d/gofro-core <<'EOF'
#!/bin/bash
set -eu
source /opt/core-init
procd_open_instance() { cmd=(); }
procd_set_param() {
    if [[ $1 == command ]]; then cmd=("${@:2}"); fi
}
procd_append_param() {
    [[ $1 == command ]]
    cmd+=("${@:2}")
}
procd_close_instance() {
    if [[ -n ${VERIFY_CMD:-} ]]; then
        printf '%s\n' "${cmd[*]}"
        return
    fi
    [[ ${cmd[*]} == '/usr/bin/gofro-core --openwrt --config /tmp/gofro-core/client.json --status /tmp/gofro-core/status.json --queues 1 --lanes 4 --queue 256 --offload --rate-mbps 935 --tcp-cc cubic' ]]
    if [ -e /opt/fail-connect ]; then
        # The probe succeeded but the real service cannot authenticate.
        umask 077
        sed 's/vpn\.test/offline.test/' "${cmd[3]}" > /opt/offline.json
        cmd[3]=/opt/offline.json
    elif [ -e /opt/slow-connect ]; then
        # Delay only the actual client, after the temporary probe succeeded.
        nft -f - <<'NFT'
table inet slow_start {
    set offline { type ipv4_addr; flags timeout; elements = { 127.0.0.1 timeout 11s }; }
    chain output {
        type filter hook output priority filter; policy accept;
        oifname lo tcp dport 443 ip daddr @offline counter drop
    }
}
NFT
    fi
    "${cmd[@]}" </dev/null >>/opt/client.log 2>&1 &
    echo $! >/opt/client.pid
}
case $1 in
    start)
        [ ! -e /opt/fail-start ] || exit 1
        start_service ;;
    stop)
        if [ -f /opt/client.pid ]; then
            kill "$(cat /opt/client.pid)"
            rm /opt/client.pid
        fi
        service_stopped ;;
    *) exit 1 ;;
esac
EOF
cat > /etc/init.d/gofro-relay <<'EOF'
#!/bin/sh
case $1 in
    restart|start) touch /opt/relay ;;
    stop) rm -f /opt/relay ;;
    status) [ -e /opt/relay ] ;;
    *) exit 1 ;;
esac
EOF
cp /bin/true /usr/libexec/gofro/dns-flows
chmod +x /opt/{uci,ifup,ifdown} /etc/init.d/*
# Inspect procd arguments in the same private /tmp as the lifecycle test.
install -d -m700 /tmp/gofro-core
install -m600 /opt/keys/client-2.json /tmp/gofro-core/client.json
# netifd entered the hotplug script before the Core profile was published,
# but only reached the mode helper after publication.
before=$(ip -4 rule show)
for action in tunnel-down tunnel-up; do
    GOFRO_HOTPLUG=1 /usr/libexec/gofro/mode "$action" br-lan 192.168.8.0/24
done
[[ $(ip -4 rule show) == "$before" ]]
echo 'PASS: stale WireGuard events ignored under the mode lock after Core took over'
args() { env VERIFY_CMD=1 MEMORY=standard "$@" /etc/init.d/gofro-core start; }
[[ $(args ALGORITHM=bbr CHANNELS=16) == *'--queues 2 --lanes 16 --queue 2048 --offload --rate-mbps 935 --tcp-cc bbr' ]]
[[ $(args MEMORY=compact ALGORITHM=system) == *'--queues 1 --lanes 4 --queue 256 --offload --rate-mbps 935' ]]
for bad in CHANNELS=0 CHANNELS=17 CHANNELS=08 RATE=-1 RATE=1000000 'ALGORITHM=bbr --debug'; do
    if args "$bad" 2>/dev/null; then exit 1; fi
done
rm /tmp/gofro-core/client.json
rmdir /tmp/gofro-core
echo 'PASS: OpenWrt lane count, compact limit, pacing and congestion-control validation'
cat > /opt/wg.conf <<EOF
[Interface]
Address = 10.202.0.4/32
PrivateKey = $(wg genkey)
MTU = 1360
[Peer]
PublicKey = $(wg genkey | wg pubkey)
Endpoint = 192.0.2.1:8443
AllowedIPs = 0.0.0.0/0
PersistentKeepalive = 10
EOF
printf isolated >/opt/core-test
gofro-core --server --interface gt9 --config /opt/keys/server.json &
timeout 75 /opt/agent-test --ignored --exact controller::tests::core_transport_lifecycle --nocapture
ip route show table 100 | grep 'unreachable default'
if nft list table inet gofro_guard >/dev/null 2>&1; then exit 1; fi
echo 'PASS: rollback after failed Core start and authentication, WireGuard → Core → WireGuard → Core → off'
