#!/usr/bin/env bash
# Offline checks: no Cloudflare account or running system manager required.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
sed '/^case ${1:-} in/,$d' "$ROOT/deploy/server/gofro-warp" > "$TMP/functions"
# shellcheck disable=SC1091
source "$TMP/functions"
STATE=$TMP/state
UNIT=$TMP/system
OVERRIDE=$UNIT/warp-svc.service.d/gofro.conf
systemctl() { [[ $* == daemon-reload ]]; }
[[ $(status) == '{"installed":false,"enabled":false,"connected":false}' ]]
for suite in noble jammy resolute bookworm trixie; do
  [[ $(package_digest "$suite") =~ ^[0-9a-f]{64}$ ]]
done
if (package_digest unsupported >/dev/null 2>&1); then exit 1; fi
mkdir -m 700 "$STATE"
write_units
grep -Fxq 'NetworkNamespacePath=/run/netns/gofro-warp' "$OVERRIDE"
grep -Fxq 'NetworkNamespacePath=/run/netns/gofro-warp' "$UNIT/gofro-warp.service"
grep -Fxq 'BindReadOnlyPaths=/opt/gofro-core/warp/resolv.conf:/etc/resolv.conf' "$OVERRIDE"
for f in "$OVERRIDE" "$UNIT"/gofro-warp*.service; do
  grep -Fxq 'ConditionPathExists=/opt/gofro-core/warp/enabled' "$f"
done
[[ ! -e $STATE/enabled ]]
echo 'PASS WARP package pins, namespace and DNS isolation, inactive before explicit enable'
# Simulate a verified owner for file checks when CI runs as an ordinary user.
stat() {
  case "$1:$2" in
    '-c:%u:%h') echo "0:$(command stat -c '%h' "$3")" ;;
    '-c:%u:%a') echo "0:$(command stat -c '%a' "$3")" ;;
    *) command stat "$@" ;;
  esac
}
echo masque-v1 > "$STATE/layout"
read_network
# Called by connected_exit in the sourced helper.
# shellcheck disable=SC2317
ip() {
  case "$*" in
    "-n $NS route show table $TABLE")
      printf 'default dev %s scope link metric 10\n' "${LINK:-CloudflareWARP}"
      awk 'BEGIN { for (i=0;i<20000;i++) print "unreachable default metric " i }'
      return "${ROUTE_STATUS:-0}" ;;
    "netns exec $NS curl "*)
      printf 'warp=%s\n' "${TRACE:-on}"
      return "${CURL_STATUS:-0}" ;;
    *) return 2 ;;
  esac
}
connected_exit
TRACE=plus connected_exit
if TRACE=off connected_exit || CURL_STATUS=1 connected_exit ||
   ROUTE_STATUS=1 connected_exit || LINK=eth0 connected_exit; then exit 1; fi
unset -f ip
echo 'PASS WARP status drains large route tables and requires a successful tunnel trace'
write_units
echo 'operator setting' >> "$OVERRIDE"
if (write_units >/dev/null 2>&1); then exit 1; fi
grep -Fxq 'operator setting' "$OVERRIDE"
chmod 666 "$STATE/layout"
if (read_network >/dev/null 2>&1); then exit 1; fi
echo 'PASS WARP idempotent setup, foreign service and unsafe state refusal'
