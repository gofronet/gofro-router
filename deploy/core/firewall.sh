#!/bin/sh
# Run before the server. Does not flush or replace any other firewall table.
set -eu
wan=${1:?specify the VPS Internet interface}
if [ "$wan" = --ready ]; then
    while [ ! -s /run/gofro-core/status.json ] || [ ! -e /sys/class/net/gt0/tun_flags ]; do
        sleep .1
    done
    # TUN teardown removes this route. Restore it on every server start.
    ip route add 10.202.1.0/24 dev gt0 proto 186
    exit 0
fi
render=false
if [ "$wan" = --render ]; then render=true; wan=${2:?}; fi
case "$wan" in -*|*[!A-Za-z0-9_.-]*|gt0|lo|gofro-warp0|????????????????*) exit 2 ;; esac
if ! "$render"; then
if ip link show dev gt0 >/dev/null 2>&1; then
    echo 'gt0 already exists; refusing to change its firewall' >&2
    exit 1
fi
ip link show dev "$wan" >/dev/null
test "$(cat /proc/sys/net/ipv4/ip_forward)" = 1 || {
    echo 'Enable IPv4 forwarding on the dedicated VPS first' >&2
    exit 1
}
fi
apply() {
    if "$render"; then cat; else nft -f -; fi
}
apply <<EOF
table inet gofro_core
flush table inet gofro_core
table inet gofro_core {
  chain input {
    type filter hook input priority filter; policy accept;
    iifname "gt0" drop
    iifname "gofro-warp0" drop
  }
  chain forward {
    type filter hook forward priority filter; policy accept;
    iifname "gt0" oifname "gt0" drop
    iifname "gt0" ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/4, 240.0.0.0/4 } drop
    iifname "gt0" ip saddr 10.202.1.0/24 oifname "gofro-warp0" accept
    iifname "gofro-warp0" oifname "gt0" ip daddr 10.202.1.0/24 ct state established,related accept
    iifname "gofro-warp0" oifname "$wan" ip saddr 169.254.203.2 accept
    iifname "$wan" oifname "gofro-warp0" ip daddr 169.254.203.2 ct state established,related accept
    iifname "gofro-warp0" drop
    oifname "gofro-warp0" drop
    iifname "gt0" ip saddr 10.202.0.0/24 oifname "$wan" accept
    iifname "$wan" oifname "gt0" ip daddr 10.202.0.0/24 ct state established,related accept
    iifname "gt0" drop
    oifname "gt0" drop
  }
  chain postrouting {
    type nat hook postrouting priority srcnat; policy accept;
    iifname "gt0" ip saddr 10.202.0.0/24 oifname "$wan" masquerade
    iifname "gofro-warp0" ip saddr 169.254.203.2 oifname "$wan" masquerade
  }
}
EOF
