#!/bin/sh
set -eu

ROOT="$(CDPATH='' cd "$(dirname "$0")/../../.." && pwd)"
TMP="$(mktemp -d)"
TMP="$(CDPATH='' cd "$TMP" && pwd -P)"
trap 'rm -rf "$TMP"' EXIT
export TEST_ROOT="$TMP" GOFRO_HELPERS="$TMP/bin" GOFRO_STATE_DIR="$TMP/state" GOFRO_MODE_LOCK="$TMP/lock"
env mkdir "$TMP/bin"
cp "$ROOT/deploy/openwrt/root/usr/libexec/gofro/direct" "$TMP/bin/direct"
cat > "$TMP/bin/stub" <<'EOF'
#!/bin/sh
set -eu
name=${0##*/}
printf '%s:%s\n' "$name" "$*" >> "$TEST_ROOT/log"
case "$name" in
id) echo 0 ;;
stat)
	case "$3" in
	*/apply.lock) echo "${TEST_APPLY_MODE:-0:600:1}" ;;
	"$TEST_ROOT") echo "${TEST_ANCESTOR_MODE:-0:700}" ;;
	*) echo 0:700 ;; esac ;;
chown|sync) : ;;
dns-flows)
	case "$*" in "cleanup ${TEST_DEVICE:-br-home} 5353"|"cleanup gofro-absent 5353"|"retire vpn"|"retire stale") ;; *) exit 2 ;; esac
	[ "${TEST_CLEANUP_FAIL:-0}" = 0 ] ;;
flock)
	[ "${TEST_LOCK_FAIL:-0}" = 0 ] || exit 1
	[ "$*" != 8 ] || [ "${TEST_FENCE_FAIL:-0}" = 0 ] || exit 1
	# macOS has flock(2), but no flock CLI. Exercise real inherited-FD locks.
	python3 - "$@" <<'PY'
import fcntl
import sys
args = sys.argv[1:]
flags = fcntl.LOCK_EX
if args[0] == '-n':
    flags |= fcntl.LOCK_NB
    args.pop(0)
assert len(args) == 1 and args[0] in ('7', '8', '9')
try:
    fcntl.flock(int(args[0]), flags)
except BlockingIOError:
    sys.exit(1)
PY
	printf 'flock-acquired:%s\n' "$*" >> "$TEST_ROOT/log" ;;
network)
	[ "${TEST_NETWORK_FAIL:-0}" = 0 ] || exit 1
	printf '%s\n' '{validated snapshot}' ;;
jsonfilter)
	cat >/dev/null
	[ "${TEST_JSON_FAIL:-0}" = 0 ] || exit 126
	case "$2" in
	'@') echo object ;;
	'@["gofro-agent"].instances[*].pid') printf '%s\n' "${TEST_PIDS:-}" ;;
	'@["gofro-agent"].instances[*].running')
		if [ "${TEST_MISSING_PID:-0}" = 1 ]; then echo true
		else for pid in ${TEST_PIDS:-}; do echo true; done; fi ;;
	'@["gofro-agent"].instances[*].term_timeout') printf '%s\n' "${TEST_TERM_TIMEOUT:-5}" ;;
	'@.device') echo "${TEST_DEVICE:-br-home}" ;;
	'@.subnet') echo "${TEST_SUBNET:-172.22.7.0/24}" ;;
	'@.address') echo "${TEST_ADDRESS:-172.22.7.1}" ;;
	esac ;;
mode)
	[ -s "$GOFRO_STATE_DIR/lan-device" ]
	[ ! -e "$TEST_ROOT/live" ]
	[ "$*" = "check ${TEST_DEVICE:-br-home} ${TEST_SUBNET:-172.22.7.0/24}" ]
	[ "${TEST_MODE_FAIL:-0}" = 0 ] ;;
nft)
	case "$*" in
	'list tables')
		echo 'table inet fw4'
		[ ! -e "$TEST_ROOT/obsolete" ] || echo 'table inet gofro_guard'
		echo 'table inet gofro_routing' ;;
	'delete table inet gofro_guard') rm "$TEST_ROOT/obsolete" ;;
	'delete table inet gofro_routing') [ "${TEST_LEGACY:-0}" = 1 ]; rm -f "$TEST_ROOT/live" ;;
	'-f -')
		[ "$(cat)" = 'flush set inet gofro_routing policy_live
flush set inet gofro_routing warp_live' ]
		[ "${TEST_LEGACY:-0}" = 0 ] || exit 1
		rm -f "$TEST_ROOT/live" ;;
	*) echo "unexpected nft command: $*" >&2; exit 1 ;;
	esac ;;
ubus)
	[ "$*" = 'call service list {"name":"gofro-agent"}' ] || exit 1
	[ "${TEST_UBUS_FAIL:-0}" = 0 ] || exit 1
	echo '{"gofro-agent":{"instances":{}}}' ;;
ip|uci|service) echo "forbidden command: $name" >&2; exit 1 ;;
*) exit 1 ;;
esac
EOF
chmod +x "$TMP/bin/stub" "$TMP/bin/direct"
for name in id stat chown sync flock network jsonfilter mode nft ubus ip uci service dns-flows; do
	ln -s stub "$TMP/bin/$name"
done
export PATH="$TMP/bin:$PATH"
: > "$TMP/log"

reject() {
	if ("$@") > "$TMP/out" 2> "$TMP/error"; then
		echo "unexpected success: $*" >&2; exit 1
	fi
}
reject "$TMP/bin/direct" boot
: > "$TMP/obsolete"
: > "$TMP/live"
reject env TEST_NETWORK_FAIL=1 "$TMP/bin/direct" prepare
[ ! -e "$TMP/live" ] && [ ! -e "$TMP/obsolete" ]
reject env TEST_DEVICE='bad";flush ruleset' "$TMP/bin/direct" prepare
reject "$TMP/bin/direct" watch 'bad;device'
TEST_LEGACY=1 "$TMP/bin/direct" stop
grep -qx 'nft:delete table inet gofro_routing' "$TMP/log"
: > "$TMP/log"
# Source the actual procd service, stubbing all runtime operations.
. "$ROOT/deploy/openwrt/root/etc/init.d/gofro-agent"
action=start
service_running() { [ "$*" = instance1 ] || exit 2; procd_json=clobbered; [ "${TEST_RUNNING:-0}" = 1 ]; }
config_load() { printf 'config\n' >> "$TMP/log"; [ "${TEST_CONFIG_FAIL:-0}" = 0 ]; }
config_get() {
	case "$1" in
	interface) interface=${TEST_INTERFACE:-gt0} ;;
	memory_profile) memory_profile=${TEST_MEMORY_PROFILE:-auto} ;;
	*) exit 1 ;;
	esac
}
mkdir() {
	case "$*" in
	'-p /tmp/gofro') : ;;
	"-p $GOFRO_STATE_DIR") command mkdir "$@" ;;
	*) exit 1 ;;
	esac
}
procd_open_instance() {
	[ ! -e "$TMP/live" ] && [ -s "$GOFRO_STATE_DIR/lan-device" ]
	[ -z "${1:-}" ] || [ "$1" = dns_cleanup ]
	printf 'launch\n' >> "$TMP/log"
}
procd_set_param() { printf 'procd:%s\n' "$*" >> "$TMP/log"; }
procd_append_param() { procd_set_param "$@"; }
procd_close_instance() {
	writer_blocked || exit 1
	[ "${TEST_LAUNCH_FAIL:-0}" = 0 ]
}
writer_blocked() {
	(
		exec 7>>"$GOFRO_STATE_DIR/apply.lock"
		if flock -n 7; then echo 'unfenced writer could renew routing' >&2; exit 1; fi
	)
}
writer_available() {
	(exec 7>>"$GOFRO_STATE_DIR/apply.lock"; flock -n 7)
}
rc_start() {
	start_service
	# rc_procd submits after this return, not after service_started. A fresh
	# controller's nonblocking lock must succeed even if it runs immediately.
	writer_available || exit 1
	printf 'submit\n' >> "$TMP/log"
	writer_available || exit 1
}
procd_kill() {
	writer_blocked || exit 1
	[ ! -e "$TMP/live" ] || exit 1
	printf 'procd-kill\n' >> "$TMP/log"
	if [ "${TEST_RESPAWN:-0}" = 1 ]; then
		TEST_PIDS=102; export TEST_PIDS
	fi
	if [ "${TEST_POST_CLEANUP_FAIL:-0}" = 1 ]; then TEST_CLEANUP_FAIL=1; export TEST_CLEANUP_FAIL; fi
	if [ "${TEST_POST_QUERY_FAIL:-0}" = 1 ]; then TEST_UBUS_FAIL=1; export TEST_UBUS_FAIL; fi
}
kill() {
	if [ "$#" != 2 ] || [ "$1" != -0 ]; then exit 1; fi
	case "$2" in 101|102) ;; *) exit 1 ;; esac
	printf 'probe:%s\n' "$2" >> "$TMP/log"
	[ -e "$TMP/pid.$2" ]
}
sleep() {
	[ "$*" = 1 ] || exit 1
	writer_blocked || exit 1
	[ ! -e "$TMP/live" ] || exit 1
	printf 'wait\n' >> "$TMP/log"
	[ "${TEST_STUCK:-0}" = 0 ] || return 0
	for pid in 101 102; do
		[ -e "$TMP/pid.$pid" ] || continue
		ticks="$(cat "$TMP/pid.$pid")"
		if [ "$ticks" = 1 ]; then rm "$TMP/pid.$pid"
		else printf '%s\n' "$((ticks - 1))" > "$TMP/pid.$pid"; fi
	done
}
rc_stop() {
	# Exact rc.common hook order, deliberately ignoring hook return codes.
	stop_service
	procd_kill
	service_stopped
	writer_available || exit 1
}
procd_json=instances
rc_start
[ "$procd_json" = instances ]
[ "$(cat "$GOFRO_STATE_DIR/lan-device")" = br-home ]
awk '/^network:/ {network=NR} /^nft:-f -/ {reset=NR} /^mode:/ {mode=NR} /^launch$/ {exit !(reset && reset<network && network<mode && mode<NR)}' "$TMP/log"
grep -Fxq "procd:command $TMP/bin/direct watch br-home" "$TMP/log"
grep -Fxq "procd:respawn 3600 2 0" "$TMP/log"
grep -Fq 'procd:command --memory-profile auto' "$TMP/log"
TEST_MEMORY_PROFILE=compact rc_start
grep -Fq 'procd:command --memory-profile compact' "$TMP/log"

for failure in TEST_CONFIG_FAIL TEST_MODE_FAIL TEST_NETWORK_FAIL; do
	: > "$TMP/log"
	: > "$TMP/live"
	export "$failure=1"
	reject rc_start
	unset "$failure"
	[ ! -e "$TMP/live" ]
	if grep -q '^launch$' "$TMP/log"; then exit 1; fi
done
TEST_LAUNCH_FAIL=1
reject rc_start
unset TEST_LAUNCH_FAIL
[ ! -e "$TMP/live" ]
TEST_INTERFACE=foreign; export TEST_INTERFACE
reject rc_start
unset TEST_INTERFACE
TEST_MEMORY_PROFILE=invalid; export TEST_MEMORY_PROFILE
reject rc_start
unset TEST_MEMORY_PROFILE
TEST_DEVICE=br-new "$TMP/bin/direct" prepare > "$TMP/snapshot"
[ "$(cat "$GOFRO_STATE_DIR/lan-device")" = br-new ]
TEST_SUBNET=192.168.44.0/24 TEST_ADDRESS=192.168.44.7 rc_start
grep -Fq 'procd:command --dns-listen 192.168.44.7:5353' "$TMP/log"

# rc_procd always closes/submits after start_service returns. An explicit
# already-running start must exit the invocation, not submit empty instances.
: > "$TMP/log"
(
	TEST_RUNNING=1
	rc_start
	echo 'empty-submit' >> "$TMP/log"
)
[ ! -s "$TMP/log" ]
restart() {
	printf 'restart\n' >> "$TMP/log"
	rc_stop
	TEST_RUNNING=1 rc_start
}
action=reload
reload_service
grep -qx restart "$TMP/log"
grep -qx launch "$TMP/log"
action=restart
: > "$TMP/log"
restart
grep -qx launch "$TMP/log"
action=start


reject env TEST_LOCK_FAIL=1 "$TMP/bin/direct" stop
printf 'bad;device\n' > "$GOFRO_STATE_DIR/lan-device"
reject "$TMP/bin/direct" stop
printf 'br-home\n' > "$GOFRO_STATE_DIR/lan-device"
mv "$GOFRO_STATE_DIR/lan-device" "$TMP/device"
ln -s "$TMP/device" "$GOFRO_STATE_DIR/lan-device"
reject "$TMP/bin/direct" prepare
rm "$GOFRO_STATE_DIR/lan-device"
mv "$TMP/device" "$GOFRO_STATE_DIR/lan-device"
printf 'invalid JSON' > "$GOFRO_STATE_DIR/controller.json"
rc_stop
grep -qx 'dns-flows:cleanup br-home 5353' "$TMP/log"
grep -qx 'dns-flows:retire vpn' "$TMP/log"
echo 'PASS obsolete firewall removal and native DNS cleanup despite malformed controller'

# An in-flight writer may renew until stop has acquired the apply lock.
# Both captured procd PIDs then outlive delete; 8 must fence every wait tick.
: > "$TMP/log"
printf '2\n' > "$TMP/pid.101"
printf '3\n' > "$TMP/pid.102"
(
	exec 7>>"$GOFRO_STATE_DIR/apply.lock"
	flock 7
	: > "$TMP/controller-ready"
	i=0
	while [ ! -e "$TMP/controller-release" ]; do
		i=$((i + 1)); [ "$i" -lt 300 ] || exit 1
		command sleep 0.01
	done
	: > "$TMP/live"
	printf 'old-transaction-finished\n' >> "$TMP/log"
) &
controller=$!
i=0
while [ ! -e "$TMP/controller-ready" ]; do
	i=$((i + 1)); [ "$i" -lt 300 ]; command sleep 0.01
done
(
	TEST_PIDS='101
102'; export TEST_PIDS
	rc_stop
	printf 'stop-complete\n' >> "$TMP/log"
) &
stopper=$!
i=0
while ! grep -qx 'flock:8' "$TMP/log"; do
	i=$((i + 1)); [ "$i" -lt 300 ]; command sleep 0.01
done
if grep -q '^procd-kill$\|^nft:' "$TMP/log"; then exit 1; fi
: > "$TMP/controller-release"
wait "$controller"
wait "$stopper"
[ ! -e "$TMP/live" ]
[ ! -e "$TMP/pid.101" ] && [ ! -e "$TMP/pid.102" ]
awk '/old-transaction-finished/ {old=NR} /^flock-acquired:8$/ {fence=NR}
 /^nft:-f -$/ {reset=NR} /^procd-kill$/ {stopped=NR; if (!(old<fence && fence<reset && reset<NR)) exit 1}
 /^wait$/ {lastwait=NR} /^stop-complete$/ {if (!(stopped<lastwait && lastwait<reset && reset<NR)) exit 1}' "$TMP/log"

# exit, not return: no native kill or replacement submission after failure.
action=restart
for failure in TEST_FENCE_FAIL TEST_UBUS_FAIL TEST_JSON_FAIL TEST_MISSING_PID; do
	: > "$TMP/log"
	export "$failure=1"
	reject restart
	unset "$failure"
	if grep -Eq '^procd-kill$|^submit$' "$TMP/log"; then exit 1; fi
	writer_available
done
for bad in -1 0 1 01 2147483648 '101;kill'; do
	: > "$TMP/log"
	TEST_PIDS=$bad; export TEST_PIDS
	reject restart
	if grep -Eq '^procd-kill$|^submit$|^probe:' "$TMP/log"; then exit 1; fi
done
unset TEST_PIDS
for bad in -1 007 301 junk; do
	: > "$TMP/log"
	TEST_TERM_TIMEOUT=$bad; export TEST_TERM_TIMEOUT
	reject restart
	if grep -Eq '^procd-kill$|^submit$' "$TMP/log"; then exit 1; fi
done
unset TEST_TERM_TIMEOUT
for bad in 1000:600:1 0:600:2 0:666:1; do
	TEST_APPLY_MODE=$bad; export TEST_APPLY_MODE
	reject restart
done
unset TEST_APPLY_MODE
TEST_ANCESTOR_MODE=0:777; export TEST_ANCESTOR_MODE
reject restart
unset TEST_ANCESTOR_MODE
mv "$GOFRO_STATE_DIR/apply.lock" "$TMP/apply.lock"
ln -s "$TMP/apply.lock" "$GOFRO_STATE_DIR/apply.lock"
reject restart
rm "$GOFRO_STATE_DIR/apply.lock"
mv "$TMP/apply.lock" "$GOFRO_STATE_DIR/apply.lock"

: > "$TMP/log"
printf '1\n' > "$TMP/pid.101"
TEST_PIDS=101 TEST_STUCK=1 TEST_TERM_TIMEOUT=7
export TEST_PIDS TEST_STUCK TEST_TERM_TIMEOUT
reject restart
grep -q 'restart aborted' "$TMP/error"
[ "$(grep -c '^wait$' "$TMP/log")" = 12 ]
[ ! -e "$TMP/live" ]
if grep -q '^submit$' "$TMP/log"; then exit 1; fi
unset TEST_PIDS TEST_STUCK TEST_TERM_TIMEOUT
rm "$TMP/pid.101"
: > "$TMP/log"
TEST_POST_CLEANUP_FAIL=1; export TEST_POST_CLEANUP_FAIL
reject restart
unset TEST_POST_CLEANUP_FAIL
if grep -q '^submit$' "$TMP/log"; then exit 1; fi
writer_available
printf '2\n' > "$TMP/pid.102"
(
	TEST_PIDS=101 TEST_RESPAWN=1; export TEST_PIDS TEST_RESPAWN
	rc_stop
)
[ ! -e "$TMP/pid.102" ]
echo 'PASS Direct start/stop, apply-lock fencing, delayed PID exit, timeout abort, repeated start and restart/reload'

mv "$GOFRO_STATE_DIR/lan-device" "$TMP/device"
: > "$TMP/log"
rc_stop
[ "$(grep -c '^ubus:' "$TMP/log")" = 2 ]
grep -qx 'dns-flows:cleanup gofro-absent 5353' "$TMP/log"
if grep -Eq '^(network|mode):' "$TMP/log"; then exit 1; fi
TEST_POST_QUERY_FAIL=1; export TEST_POST_QUERY_FAIL
reject rc_stop
unset TEST_POST_QUERY_FAIL
writer_available
echo 'PASS early stop before LAN discovery and failed procd recheck'
