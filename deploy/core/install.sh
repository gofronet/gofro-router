#!/usr/bin/env bash
# Install only the direct server from a verified bundle, or from a local build.
set -euo pipefail
umask 077
die() { echo "gofro-core: $*" >&2; exit 1; }
base=$(cd "$(dirname "$0")" && pwd)
if [[ -f "$base/gofro-core.service" ]]; then
    bin=${CORE_BIN:-"$base/../../target/release/gofro-core"}
    firewall=$base/firewall.sh
    unit=$base/gofro-core.service
else
    bin=$base/../bin/gofro-core
    firewall=$base/../libexec/gofro-core-firewall
    unit=$base/../../../etc/systemd/system/gofro-core.service
fi
check=false
if [[ ${1:-} == --check ]]; then check=true; shift; fi
root=/opt/gofro-core
managed=false
tcp_cc=system
if [[ ${1:-} == --core || ${1:-} == --core-update ]]; then
    [[ $EUID == 0 && $check == false && -f $base/../libexec/gofro-core/managed.py ]] || die 'need a verified server bundle and root'
    managed=true
    if [[ $1 == --core ]]; then
        [[ $# == 3 && ! -e $root/current && ! -e /etc/gofro/version ]] || die 'need a fresh VPS'
        host=$2
        dns=$3
        wan=$(ip -4 route get 1.1.1.1 | awk 'NR==1 {for(i=1;i<NF;i++) if($i=="dev") print $(i+1)}')
        set -- "$wan" "$root/managed/server.json"
    else
        [[ -s $root/current/managed.py ]] || die 'no managed Core installation'
        tcp_cc=$(sed -n 's/^TCP_CC=//p' "$root/current/environment")
        tcp_cc=${tcp_cc:-system}
        set -- "$(sed -n 's/^WAN_INTERFACE=//p' "$root/current/environment")" "$root/current/server.json" \
                "$(sed -n 's/^RATE_MBPS=//p' "$root/current/environment")"
    fi
elif [[ -e $root/managed && $check == false ]]; then
    die 'use --core-update for a managed VPS'
fi
(( $# >= 2 && $# <= 4 )) || die 'usage: install.sh [--check] WAN_INTERFACE SERVER_JSON [RATE_MBPS [TCP_CC]]'
wan=$1
profile=$2
rate=${3:-0}
tcp_cc=${4:-$tcp_cc}
case "$tcp_cc" in system|cubic|bbr) ;; *) die 'invalid TCP congestion control' ;; esac
[[ $wan =~ ^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,14}$ && $wan != gt0 && $wan != lo && $wan != gofro-warp0 ]] || die 'invalid WAN'
[[ $rate =~ ^[0-9]{1,6}$ ]] || die 'invalid rate'
[[ -f $unit && -x $bin && -f $firewall ]] || die 'incomplete server bundle'
if ! $managed; then "$bin" --server --config "$profile" --rate-mbps "$rate" --tcp-cc "$tcp_cc" --check; fi
if $check; then exit 0; fi
[[ $EUID == 0 ]] || die 'run as root'
for utility in ip nft systemctl flock; do command -v "$utility" >/dev/null || die "missing $utility"; done
[[ -c /dev/net/tun ]] || die 'need /dev/net/tun'
ip link show dev "$wan" >/dev/null
service=/etc/systemd/system/gofro-core.service
wants=/etc/systemd/system/multi-user.target.wants/gofro-core.service
if [[ -e $wants || -L $wants ]]; then
    [[ $(readlink "$wants") == "$service" ]] || die 'foreign service dependency'
fi
if [[ ! -e $root ]]; then install -d -m 700 "$root"; fi
[[ -d $root && ! -L $root && $(stat -c '%u:%a' "$root") == 0:700 ]] || die 'unsafe server directory'
exec 9>"$root/install.lock"
flock -n 9 || die 'another install is running'
old=$(readlink "$root/current" || :)
if [[ -n $old ]]; then
    [[ $old =~ ^release\.[a-zA-Z0-9]+$ && -d $root/$old && ! -L $root/$old &&
       $(readlink "$service") == "$root/current/gofro-core.service" ]] || die 'unknown server installation'
else
    [[ ! -e $root/current && ! -e $service && ! -L $service ]] || die 'existing service or release'
    if nft list table inet gofro_core &>/dev/null; then die 'existing gofro_core firewall table'; fi
fi
if systemctl is-active --quiet wg-quick@gt0.service || systemctl is-enabled --quiet wg-quick@gt0.service ||
   systemctl is-active --quiet gofro-relay.service || systemctl is-enabled --quiet gofro-relay.service; then
    die 'stop and disable the legacy tunnel and relay before migrating this VPS'
fi
if ip link show dev gt0 &>/dev/null && ! systemctl is-active --quiet gofro-core.service; then
    die 'gt0 is already owned by another service'
fi
stage=$(mktemp -d "$root/release.XXXXXXXX")
forward=/etc/sysctl.d/90-gofro-core.conf
changed_forward=false
created=()
# The EXIT trap calls this on both successful and failed activations.
# shellcheck disable=SC2317,SC2329
cleanup() {
    if [[ $(readlink "$root/current" || :) != "${stage##*/}" ]]; then
        rm -rf -- "$stage"
        for path in "${created[@]}"; do rm -f "$path"; done
        if $changed_forward; then sysctl -qw net.ipv4.ip_forward=0; fi
    fi
}
trap cleanup EXIT
if $managed; then
    install -m 600 "$base/../libexec/gofro-core/"{profiles,managed}.py "$stage/"
    install -m 755 "$base/gofro-server-install" "$base/gofro-warp" "$base/../libexec/gofro-wgcf" "$stage/"
    install -m 644 "$base/../share/gofro/"{WGCF-LICENSE,WGCF.md} "$stage/"
    for path in /usr/local/sbin/gofro-warp /usr/local/libexec/gofro-wgcf; do
        target="$root/current/${path##*/}"
        if [[ -L $path || -e $path ]]; then
            [[ $(readlink "$path") == "$target" ]] || die "foreign $path"
        else
            mkdir -p "$(dirname "$path")"
            ln -s "$target" "$path"
            created+=("$path")
        fi
    done
    if [[ -z $old ]]; then
        [[ -n ${host:-} && -n ${dns:-} ]] || die 'missing Core enrollment'
        if [[ ! -e $root/managed ]]; then
            python3 -I "$stage/profiles.py" "$stage/new" init "$host" "$dns"
            mv "$stage/new" "$root/managed"
        fi
        jq -e --arg host "$host:443" --arg dns "$dns" '.endpoint == $host and .server_name == $dns' \
           "$root/managed/endpoint.json" >/dev/null || die 'existing enrollment for another endpoint'
        if [[ ! -e $forward && ! -L $forward ]]; then
            printf 'net.ipv4.ip_forward=1\n' > "$forward"
            created+=("$forward")
        else
            die 'existing sysctl configuration'
        fi
        if [[ $(cat /proc/sys/net/ipv4/ip_forward) != 1 ]]; then
            sysctl -qw net.ipv4.ip_forward=1
            changed_forward=true
        fi
    fi
fi
[[ $(cat /proc/sys/net/ipv4/ip_forward) == 1 ]] || die 'need net.ipv4.ip_forward=1'
install -m 755 "$bin" "$stage/gofro-core"
install -m 755 "$firewall" "$stage/firewall.sh"
install -m 644 "$unit" "$stage/gofro-core.service"
install -m 600 "$profile" "$stage/server.json"
printf 'WAN_INTERFACE=%s\nRATE_MBPS=%s\nTCP_CC=%s\n' "$wan" "$rate" "$tcp_cc" > "$stage/environment"
"$stage/gofro-core" --server --config "$stage/server.json" --tcp-cc "$tcp_cc" --check
activate() {
    ln -s "$1" "$root/next.$$" && mv -Tf "$root/next.$$" "$root/current"
}
if [[ -z $old ]]; then
    ln -s "$root/current/gofro-core.service" "$service"
    created+=("$service")
fi
# systemctl enable follows "current" to the concrete release. Keep a stable
# dependency across upgrades and rollback instead of linking a deleted path.
if [[ ! -L $wants ]]; then
    mkdir -p "${wants%/*}"
    ln -s "$service" "$wants"
    created+=("$wants")
fi
sync -f "$stage"
activate "${stage##*/}"
if systemctl daemon-reload && systemctl restart gofro-core.service &&
   systemctl is-active --quiet gofro-core.service; then
    sync -f "$root"
    if [[ -n $old ]]; then rm -rf -- "$root/${old:?}"; fi
    if $managed; then rm -f "$root/managed/server.json"; fi
    echo 'Gofro Core started. Allow the configured TCP port in the VPS firewall.'
    exit 0
fi
systemctl stop gofro-core.service
if [[ -n $old ]]; then
    activate "$old"
    systemctl daemon-reload
    systemctl start gofro-core.service
else
    rm -f "$wants" "$service" "$root/current"
    systemctl daemon-reload
    if nft list table inet gofro_core &>/dev/null; then nft delete table inet gofro_core; fi
fi
die 'activation failed; previous selection restored'
