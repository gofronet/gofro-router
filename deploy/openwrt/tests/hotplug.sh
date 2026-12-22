#!/bin/sh
set -eu
ROOT="$(CDPATH='' cd "$(dirname "$0")/../../.." && pwd)"; TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
if ! command -v flock >/dev/null 2>&1; then
cat > "$TMP/flock" <<'EOF'
#!/usr/bin/perl
use Fcntl qw(LOCK_EX LOCK_NB);
open(my $lock, '>&=', 9) or die $!;
flock($lock, LOCK_EX | LOCK_NB) or exit 1;
EOF
chmod +x "$TMP/flock"
fi
for command in uci ip; do
cat > "$TMP/$command" <<'EOF'
#!/bin/sh
case "$0" in
*/uci) [ "$3" = gofro.main.interface ] && echo gt0 ;;
*) echo "$*" >> "$GOFRO_TEST_LOG"; case "$*" in '-4 -N -o route show table 100') printf '%s\n' "${ROUTES:-}" ;; '-4 -N rule show') printf '%s\n' "${RULES:-}" ;; esac ;;
esac
EOF
chmod +x "$TMP/$command"
done
mkdir -p "$TMP/init.d"
cat > "$TMP/init.d/gofro-agent" <<'EOF'
#!/bin/sh
echo "$*" >> "$GOFRO_TEST_LOG"
EOF
chmod +x "$TMP/init.d/gofro-agent"; export GOFRO_TEST_LOG="$TMP/log"
cat > "$TMP/network" <<'EOF'
#!/bin/sh
[ "${NETWORK_FAIL:-0}" = 0 ] || exit 1
echo '{}'
EOF
cat > "$TMP/jsonfilter" <<'EOF'
#!/bin/sh
case "$*" in *'@.device'*) echo br-home ;; *'@.subnet'*) echo 192.168.44.0/24 ;; esac
EOF
chmod +x "$TMP/network" "$TMP/jsonfilter"
export GOFRO_NETWORK_COMMAND="$TMP/network" GOFRO_MODE_COMMAND="$ROOT/deploy/openwrt/root/usr/libexec/gofro/mode" GOFRO_ROUTING_LEGACY="$TMP/no-history" GOFRO_MODE_LOCK="$TMP/lock"
ACTION=ifupdate INTERFACE=lan DEVICE=br-home GOFRO_AGENT_INIT="$TMP/init.d/gofro-agent" PATH="$TMP:$PATH" sh "$ROOT/deploy/openwrt/root/etc/hotplug.d/iface/90-gofro-route"
grep -Fxq restart "$TMP/log"
ACTION=ifup INTERFACE=gt0 DEVICE=gt0 PATH="$TMP:$PATH" sh "$ROOT/deploy/openwrt/root/etc/hotplug.d/iface/90-gofro-route"
grep -Fxq 'route replace default dev gt0 table 100 metric 10 proto 186' "$TMP/log"
for action in ifup ifdown; do
	: > "$TMP/log"
	if ACTION="$action" INTERFACE=gt0 DEVICE=gt0 ROUTES='default dev foreign scope link metric 10' PATH="$TMP:$PATH" sh "$ROOT/deploy/openwrt/root/etc/hotplug.d/iface/90-gofro-route" 2>/dev/null; then exit 1; fi
	if grep -Eq '^(route replace|route del|rule add|rule del)' "$TMP/log"; then exit 1; fi
done
: > "$TMP/log"
if ACTION=ifup INTERFACE=gt0 DEVICE=gt0 NETWORK_FAIL=1 PATH="$TMP:$PATH" sh "$ROOT/deploy/openwrt/root/etc/hotplug.d/iface/90-gofro-route"; then exit 1; fi
[ ! -s "$TMP/log" ]
echo 'PASS hotplug uses shared ownership validation before mutation'

# Simulate netifd holding FD9 for the first lock attempt. Only the controller
# retries, and it must validate the route owner after the lock is acquired.
cat > "$TMP/flock" <<'EOF'
#!/bin/sh
[ "$*" = '-n 9' ] || exit 2
echo lock >> "$GOFRO_TEST_LOG"
[ -e "$GOFRO_TEST_LOG.ready" ]
EOF
cat > "$TMP/sleep" <<'EOF'
#!/bin/sh
[ "$1" = 1 ] || exit 2
echo retry >> "$GOFRO_TEST_LOG"
: > "$GOFRO_TEST_LOG.ready"
EOF
chmod +x "$TMP/flock" "$TMP/sleep"
for action in ifup ifdown; do
	: > "$TMP/log"
	if ACTION="$action" INTERFACE=gt0 DEVICE=gt0 PATH="$TMP:$PATH" sh "$ROOT/deploy/openwrt/root/etc/hotplug.d/iface/90-gofro-route" 2>/dev/null; then exit 1; fi
	[ "$(cat "$TMP/log")" = lock ]
done
for action in vpn bypass tunnel-up; do
	: > "$TMP/log"; rm -f "$TMP/log.ready"
	PATH="$TMP:$PATH" sh "$GOFRO_MODE_COMMAND" "$action" br-home 192.168.44.0/24
	[ "$(head -n 3 "$TMP/log")" = "$(printf 'lock\nretry\nlock')" ]
	grep -Fxq 'route replace unreachable default table 100 metric 32767 proto 186' "$TMP/log"
done
grep -Fxq 'route replace default dev gt0 table 100 metric 10 proto 186' "$TMP/log"
: > "$TMP/log"; rm -f "$TMP/log.ready"
if ROUTES='default dev foreign scope link metric 10' PATH="$TMP:$PATH" sh "$GOFRO_MODE_COMMAND" tunnel-up br-home 192.168.44.0/24 2>/dev/null; then exit 1; fi
grep -Fxq retry "$TMP/log"
if grep -Eq '^(route replace|route del|rule add|rule del)' "$TMP/log"; then exit 1; fi
echo 'PASS controller retries transient hotplug contention before validation; events do not queue'
