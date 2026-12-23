#!/bin/sh
set -eu
ROOT="$(CDPATH='' cd "$(dirname "$0")/../../.." && pwd)"
SOURCE=$ROOT/deploy/openwrt
TMP="$(mktemp -d)"
TMP="$(CDPATH='' cd "$TMP" && pwd -P)"
cleanup() {
	status=$?
	if [ "$status" = 0 ]; then check_direct || status=1; fi
	if [ "$status" != 0 ]; then
		printf 'FAIL fixture: %s\n' "${FS:-initialization}" >&2
		if [ -f "${FS:-}/output" ]; then cat "$FS/output" >&2; fi
	fi
	rm -rf "$TMP"
	exit "$status"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
export FS

check_direct() {
	[ ! -e "$FS/early-tls" ] || return 1
	# Every fresh fixture starts like native OpenWrt: no stat until apk installs it.
	[ ! -e "$FS/early-stat" ] || return 1
	[ ! -e "$FS/runtime-guard" ] && [ ! -L "$FS/etc/rc.d/S18gofro-guard" ] || return 1
	if grep '^nft:' "$FS/commands" | grep -Ev '^nft:(list tables|(delete|destroy) table inet gofro_guard)$'; then
		printf 'FAIL: installer/recovery changed unrelated firewall state\n' >&2
		return 1
	fi
}

# Run complete scripts, rewriting only absolute OS paths in disposable copies.
# No installer test switches or host /etc writes, and no real networking commands.
copy_script() {
	# Dollar expressions belong to the copied script, not this shell.
	# shellcheck disable=SC2016
	sed -E 's#(^|[[:space:]="<>(:-])/(etc|usr|tmp|proc|sys|var)/#\1@ROOT@/\2/#g; s#destination=/#destination=@ROOT@/#; s#"/\$path"#"@ROOT@/$path"#; s#"/\$\(dirname#"@ROOT@/$(dirname#' "$1" > "$2.new"
	# Check before expanding @ROOT@: Linux fixture paths themselves start in /tmp.
	if grep -Eq '(^|[[:space:]="<>(:-])/(etc|usr|tmp|proc|sys)/' "$2.new"; then
		printf 'FAIL unconfined OS path in %s\n' "$1" >&2; exit 1
	fi
	sed "1s|.*|#!/bin/sh|; s|@ROOT@|$FS|g" "$2.new" > "$2"
	rm "$2.new"
	chmod 755 "$2"
}

fresh() {
	[ -z "${FS:-}" ] || check_direct
	FS=$TMP/$1
	mkdir -p "$FS/bin" "$FS/uci" "$FS/etc/config" "$FS/etc/gofro" "$FS/etc/init.d" "$FS/etc/rc.d" \
		"$FS/proc/sys/kernel/random" "$FS/tmp" "$FS/usr/lib" "$FS/bundle/root/usr/bin" \
		"$FS/bundle/root/usr/sbin" "$FS/bundle/root/usr/libexec/gofro" "$FS/bundle/root/etc/init.d" \
		"$FS/bundle/root/etc/hotplug.d/iface" "$FS/bundle/root/usr/share/gofro" "$FS/var/lock"
	for cmd in uci id apk sync sleep logger nft ip openssl df mv jsonfilter uclient-fetch sha256sum tar chown stat; do
		ln -s "$SOURCE/tests/fixtures/commands" "$FS/bin/$cmd"
	done
	if ! PATH="$BASE_PATH" command -v flock >/dev/null 2>&1; then ln -s "$SOURCE/tests/fixtures/commands" "$FS/bin/flock"; fi
	PATH=$FS/bin:$BASE_PATH; export PATH
	printf 'DISTRIB_RELEASE=25.12.0\nDISTRIB_ARCH=x86_64\n' > "$FS/etc/openwrt_release"
	printf 'MemTotal: 262144 kB\n' > "$FS/proc/meminfo"
	printf 'boot-fixture\n' > "$FS/proc/sys/kernel/random/boot_id"
	printf '100.00 0.00\n' > "$FS/proc/uptime"
	printf '0.6.1\n' > "$FS/bundle/VERSION"
	printf 'x86_64-openwrt-linux-musl\n' > "$FS/bundle/TARGET"
	cp -R "$SOURCE/defaults" "$FS/bundle/defaults"
	cp "$SOURCE/update-public.pem" "$FS/bundle/update-public.pem"
	copy_script "$SOURCE/install.sh" "$FS/bundle/install.sh"
	for name in gofro-setup gofro-update; do copy_script "$SOURCE/root/usr/sbin/$name" "$FS/bundle/root/usr/sbin/$name"; done
	copy_script "$SOURCE/root/usr/libexec/gofro/transaction" "$FS/bundle/root/usr/libexec/gofro/transaction"
	copy_script "$SOURCE/root/usr/libexec/gofro/direct" "$FS/bundle/root/usr/libexec/gofro/direct"
	for name in gofro-finalize gofro-recover; do
		copy_script "$SOURCE/root/etc/init.d/$name" "$FS/bundle/root/etc/init.d/$name"
		# shellcheck disable=SC2016
		printf '\ncase "$1" in enable|disable) exit 0 ;; esac\n"$@"\n' >> "$FS/bundle/root/etc/init.d/$name"
	done
	for path in usr/bin/gofro-agent usr/bin/gofro-core usr/libexec/gofro/network \
		usr/libexec/gofro/mode usr/libexec/gofro/onboarding usr/libexec/gofro/service \
		usr/libexec/gofro/update usr/libexec/gofro/wifi \
		usr/libexec/gofro/dns-flows \
		etc/init.d/gofro-agent etc/init.d/gofro-core etc/init.d/gofro-onboarding etc/init.d/gofro-updater \
		etc/hotplug.d/iface/90-gofro-route; do
		cp "$SOURCE/tests/fixtures/commands" "$FS/bundle/root/$path"
		chmod 755 "$FS/bundle/root/$path"
	done
	for name in firewall dnsmasq; do ln -s "$SOURCE/tests/fixtures/commands" "$FS/etc/init.d/$name"; done
	for name in geosite.dat geoip.dat GEODATA-LICENSES.md; do : > "$FS/bundle/root/usr/share/gofro/$name"; done
	uci set gofro.main.interface=gt0
	uci set network.lan.ipaddr=192.168.8.1
	uci set network.wan.proto=pppoe
	uci set wireless.radio0.country=US
	uci set firewall.operator.name=operator
	uci set dhcp.@dnsmasq[0].port=53
	uci set uhttpd.main.listen_http=80
	: > "$FS/commands"
	: > "$FS/services"
	unset FAIL_MATCH FAIL_ALWAYS BAD_HEALTH KILL_MATCH FAIL_AFTER_MATCH DEGRADED
}

fails() {
	if "$@" > "$FS/output" 2>&1; then
		printf 'FAIL: unexpectedly succeeded: %s\n' "$*" >&2
		cat "$FS/output" >&2
		exit 1
	fi
}

BASE_PATH=$PATH
REAL_HASH="$(command -v sha256sum || command -v shasum)"; export REAL_HASH
REAL_STAT="$(command -v stat)"; export REAL_STAT
fresh low-memory-staging
printf 'MemTotal: 81920 kB\n' > "$FS/proc/meminfo"
GOFRO_STAGED_BUNDLE="$FS/bundle" sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
[ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
[ ! -d "$FS/bundle/root" ]
grep -Fxq "mv:$FS/bundle/root $FS/usr/lib/gofro/releases/0.6.1" "$FS/commands"
printf 'PASS 80 MiB staging publishes the verified root by rename without a duplicate copy\n'
fresh cross-filesystem-staging
: > "$FS/staging-other-device"
GOFRO_STAGED_BUNDLE="$FS/bundle" sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
[ -d "$FS/bundle/root" ]
[ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
printf 'PASS cross-filesystem/manual bundle retains the copy-based installation path\n'
fresh low-memory-bootstrap
printf 'MemTotal: 81920 kB\n' > "$FS/proc/meminfo"
GOFRO_RELEASE_URL=https://fixture.invalid sh "$FS/bundle/root/usr/sbin/gofro-update" --install > "$FS/output" 2>&1
[ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
grep -F 'tar:' "$FS/commands" | grep -Fq "$FS/usr/lib/gofro/.download."
for workspace in "$FS/usr/lib/gofro"/.download.*; do [ ! -e "$workspace" ]; done
printf 'PASS verified bootstrap downloads/extracts on persistent storage and cleans its workspace\n'
core_check() {
	[ "$(cat "$FS/etc/gofro/layout")" = core-v1 ]
	[ ! -e "$FS/uci/network.gt0" ] && [ ! -e "$FS/uci/network.gt0.mtu" ]
	[ ! -e "$FS/uci/firewall.gofro_vpn.network" ]
	[ "$(uci get firewall.gofro_vpn.device)" = gt0 ]
	[ "$(uci get firewall.gofro_vpn.masq)" = 1 ]
	[ -x "$FS/usr/bin/gofro-core" ] && [ -x "$FS/usr/bin/gofro-agent" ]
	if grep -Eq '^uci:commit network$' "$FS/commands"; then exit 1; fi
}
fresh low-memory-core
printf 'MemTotal: 81919 kB\n' > "$FS/proc/meminfo"
fails sh "$FS/bundle/root/usr/sbin/gofro-update" --install
grep -Fq 'Core requires at least 80 MiB' "$FS/output"
fails sh "$FS/bundle/install.sh"
grep -Fq 'Core requires at least 80 MiB' "$FS/output"
[ ! -e "$FS/etc/gofro/layout" ]
[ ! -e "$FS/usr/lib/gofro/current" ]
if grep -Eq '^apk:|^uci:commit |^uclient-fetch:' "$FS/commands"; then exit 1; fi
printf 'PASS both Core installers refuse insufficient visible RAM before package or network changes\n'
fresh core-bootstrap
printf 'MemTotal: 81920 kB\n' > "$FS/proc/meminfo"
GOFRO_RELEASE_URL=https://fixture.invalid sh "$FS/bundle/root/usr/sbin/gofro-update" --install > "$FS/output" 2>&1
grep -Eq '^apk:add .*kmod-tun' "$FS/commands"
core_check
[ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
printf 'PASS bootstrap installs TUN and preserves netifd\n'
for marker in current openwrt-owned-v16 version; do
	fresh "core-conflict-$marker"
	case "$marker" in
		current)
			mkdir -p "$FS/usr/lib/gofro"
			ln -s releases/missing "$FS/usr/lib/gofro/current" ;;
		openwrt-owned-v16) : > "$FS/etc/gofro/openwrt-owned-v16" ;;
		version)
			printf '0.5.15\n' > "$FS/etc/gofro/version"
			printf '0.5.15\n' > "$FS/etc/gofro/install-pending" ;;
	esac
	fails sh "$FS/bundle/install.sh"
	grep -Fq 'requires a fresh installation' "$FS/output"
	[ ! -e "$FS/etc/gofro/layout" ]
	if grep -Eq '^apk:|^uci:commit ' "$FS/commands"; then exit 1; fi
done
printf 'PASS Core refuses each existing installation marker before package or UCI changes\n'
fresh core-pre-current
: > "$FS/kill-after-publish"
fails sh "$FS/bundle/install.sh"
rm "$FS/kill-after-publish"
rmdir "$FS/tmp/gofro-install.lock"
[ ! -L "$FS/usr/lib/gofro/current" ]
[ -f "$FS/usr/lib/gofro/releases/0.6.1/.gofro-installing" ]
sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
[ ! -e "$FS/usr/lib/gofro/releases/0.6.1/.gofro-installing" ]
core_check
echo 'PASS interrupted fresh installation before current creation can be retried'
fresh core-pre-setup
: > "$FS/kill-after-current"
fails sh "$FS/bundle/install.sh"
rm "$FS/kill-after-current"
rmdir "$FS/tmp/gofro-install.lock"
sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
core_check
printf 'PASS interrupted staging can be resumed\n'
fresh core-resume
FAIL_MATCH='uci:set firewall.gofro_vpn.name=gofro_vpn'; export FAIL_MATCH
fails sh "$FS/bundle/install.sh"
unset FAIL_MATCH
sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
core_check
printf 'PASS Core installation survives an interrupted setup and an unflagged retry\n'
core_previous() {
	# Model the Direct prerelease that pinned both cleanup helpers by version.
	printf 'server\n' > "$FS/etc/gofro/onboarding-state"
	printf 'password-hash\n' > "$FS/etc/gofro/admin-password"
	old=$FS/usr/lib/gofro/releases/0.6.0
	mv "$FS/usr/lib/gofro/releases/0.6.1" "$old"
	ln -sfn "$old" "$FS/usr/lib/gofro/current"
	for path in usr/libexec/gofro/direct usr/libexec/gofro/dns-flows; do
		ln -sf "$old/$path" "$FS/$path"
	done
	printf '0.6.0\n' > "$FS/etc/gofro/version"
}
retry_after_rollback() {
	[ ! -e "$FS/usr/lib/gofro/releases/0.6.1" ]
	[ ! -e "$FS/etc/gofro/update-0.6.1" ]
	for path in usr/libexec/gofro/direct usr/libexec/gofro/dns-flows; do
		[ "$(readlink "$FS/$path")" = "$FS/usr/lib/gofro/current/$path" ]
		[ -x "$FS/$path" ]
	done
	[ -x "$FS/etc/rc.d/S08gofro-recover" ]
	[ -x "$FS/etc/rc.d/S99gofro-finalize" ]
	sh "$FS/bundle/install.sh" --update > "$FS/output" 2>&1
	[ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
	core_check
}
core_previous
uci set network.gt0=interface
fails sh "$FS/bundle/install.sh" --update
grep -Fq 'Core installation conflicts' "$FS/output"
[ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
uci delete network.gt0
rm -f "$FS/failed"
FAIL_MATCH='uci:set firewall.gofro_vpn.masq=1'; export FAIL_MATCH
fails sh "$FS/bundle/install.sh" --update
unset FAIL_MATCH
[ -e "$FS/failed" ]
[ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
[ ! -e "$FS/etc/gofro/update-previous" ]
core_check
fresh core-update
sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
core_previous
: > "$FS/core-selected"
: > "$FS/core-running"
sh "$FS/bundle/install.sh" --update > "$FS/output" 2>&1
[ -e "$FS/core-running" ] && [ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
core_check
printf 'PASS Core update refuses a foreign network, rolls back and upgrades without a netifd tunnel\n'
fresh core-recovery
sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
core_previous
: > "$FS/kill-after-current"
fails sh "$FS/bundle/install.sh" --update
rm "$FS/kill-after-current"
rmdir "$FS/tmp/gofro-install.lock"
[ -s "$FS/etc/gofro/update-previous" ]
sh "$FS/etc/rc.d/S08gofro-recover" boot
sh "$FS/etc/rc.d/S99gofro-finalize" boot
[ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
[ ! -e "$FS/etc/gofro/update-previous" ]
core_check
printf 'PASS Core boot recovery restores the previous release without network commits\n'
retry_after_rollback
echo 'PASS interrupted update frees candidate space and permits a retry of the same version'

fresh incompatible
printf '0.5.28\n' > "$FS/etc/gofro/version"
printf 'original\n' > "$FS/etc/gofro/controller.json"
for installer in "$FS/bundle/install.sh" "$FS/bundle/root/usr/sbin/gofro-update"; do
	case "$installer" in */install.sh) fails sh "$installer" --update ;; *) fails sh "$installer" ;; esac
	grep -Fq 'requires a fresh installation' "$FS/output"
	[ "$(cat "$FS/etc/gofro/controller.json")" = original ]
	[ "$(cat "$FS/etc/gofro/version")" = 0.5.28 ]
	if grep -Eq '^apk:|^uci:commit |^uclient-fetch:|^gofro-agent:' "$FS/commands"; then exit 1; fi
done
echo 'PASS incompatible installations refuse update before download or mutation'

upgrade() {
	fresh "$1"
	sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
	core_previous
	: > "$FS/commands"
	: > "$FS/services"
}
upgrade incompatible-prerelease
mv "$old/usr/libexec/gofro/direct" "$old/usr/libexec/gofro/guard"
ln -s "$old/usr/libexec/gofro/guard" "$FS/usr/libexec/gofro/guard"
ln -s "$old/etc/init.d/gofro-agent" "$FS/etc/init.d/gofro-guard"
for installer in "$FS/bundle/install.sh" "$FS/bundle/root/usr/sbin/gofro-update"; do
	case "$installer" in */install.sh) fails sh "$installer" --update ;; *) fails sh "$installer" ;; esac
	grep -Fq 'requires a fresh installation' "$FS/output"
	[ -x "$FS/usr/libexec/gofro/guard" ] && [ -L "$FS/etc/init.d/gofro-guard" ]
	[ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
	[ ! -s "$FS/services" ] && [ ! -e "$FS/etc/gofro/update-previous" ]
	if grep -Eq '^apk:|^uci:commit |^uclient-fetch:|^nft:' "$FS/commands"; then exit 1; fi
done
echo 'PASS incompatible prerelease is rejected before touching its service dependencies'
upgrade protect-current
mkdir "$FS/etc/gofro/update-0.6.0"
fails "$FS/usr/libexec/gofro/transaction" finish-rollback "$FS/etc/gofro/update-0.6.0" "$old"
[ -d "$FS/etc/gofro/update-0.6.0" ] && [ -x "$old/usr/bin/gofro-agent" ]
ln -sf "$FS/bin/id" "$FS/usr/libexec/gofro/direct"
fails sh "$FS/bundle/install.sh" --update
grep -Fq 'unexpected helper link' "$FS/output"
[ "$(readlink "$FS/usr/libexec/gofro/direct")" = "$FS/bin/id" ]
[ ! -s "$FS/services" ]
echo 'PASS rollback cleanup protects the active release and installation leaves foreign links alone'
upgrade preserve-foreign
releases=$FS/usr/lib/gofro/releases
for name in saved .123-backup 0.6.1 0.7.0; do
	mkdir "$releases/$name"
	printf '%s\n' keep > "$releases/$name/operator"
done
fails sh "$FS/bundle/install.sh" --update
grep -q 'release path already exists' "$FS/output"
[ ! -s "$FS/services" ] && [ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
mv "$releases/0.6.1" "$releases/moved"
sh "$FS/bundle/install.sh" --update > "$FS/output" 2>&1
for name in saved .123-backup moved 0.7.0; do [ "$(cat "$releases/$name/operator")" = keep ]; done
[ ! -e "$old" ] && [ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
echo 'PASS update removes only the superseded release and refuses an occupied destination'
upgrade unconfirmed-rollback
: > "$FS/kill-after-current"
fails sh "$FS/bundle/install.sh" --update
rm "$FS/kill-after-current"
rmdir "$FS/tmp/gofro-install.lock"
sh "$FS/etc/rc.d/S08gofro-recover" boot
BAD_HEALTH=0.6.0; export BAD_HEALTH
fails sh "$FS/etc/rc.d/S99gofro-finalize" boot
unset BAD_HEALTH
[ -f "$FS/etc/gofro/update-previous" ]
[ -x "$FS/etc/gofro/update-0.6.1/restore" ]
[ -x "$FS/usr/lib/gofro/releases/0.6.1/usr/bin/gofro-agent" ]
sh "$FS/etc/rc.d/S99gofro-finalize" boot
retry_after_rollback
echo 'PASS unconfirmed rollback retains both releases and the snapshot until health recovers'
upgrade before-activation
: > "$FS/kill-after-publish"
fails sh "$FS/bundle/install.sh" --update
rm "$FS/kill-after-publish"
rmdir "$FS/tmp/gofro-install.lock"
[ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
[ -s "$FS/etc/gofro/update-previous" ]
sh "$FS/etc/init.d/gofro-recover" boot
sh "$FS/etc/init.d/gofro-finalize" boot
retry_after_rollback
echo 'PASS interrupted update before activation restores the original service and permits retry'
upgrade replaced-candidate
: > "$FS/kill-after-current"
fails sh "$FS/bundle/install.sh" --update
rm "$FS/kill-after-current"
rmdir "$FS/tmp/gofro-install.lock"
sh "$FS/etc/rc.d/S08gofro-recover" boot
candidate=$FS/usr/lib/gofro/releases/0.6.1
mv "$candidate" "$FS/detached"
mkdir "$candidate"
echo keep > "$candidate/operator"
sh "$FS/detached/etc/init.d/gofro-finalize" boot > "$FS/output" 2>&1
grep -q 'unrecognized release path retained' "$FS/output"
[ "$(cat "$candidate/operator")" = keep ]
[ ! -e "$FS/etc/gofro/update-previous" ]
core_check
echo 'PASS rollback leaves an unrelated directory at the failed release path untouched'
upgrade after-snapshot
backup=$FS/etc/gofro/update-0.6.1
"$FS/bundle/root/usr/libexec/gofro/transaction" snapshot "$backup"
sh "$FS/bundle/install.sh" --update > "$FS/output" 2>&1
[ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
set -- "$FS"/etc/gofro/abandoned.*/update-0.6.1/restore
[ "$#" = 1 ] && [ -x "$1" ]
echo 'PASS snapshot interrupted before writing the pending record retained separately on retry'
upgrade bad-controller
: > "$FS/reject-controller"
fails sh "$FS/bundle/install.sh" --update
grep -Fq 'cannot load the current controller' "$FS/output"
[ ! -s "$FS/services" ] && [ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
echo 'PASS invalid controller rejected by the candidate before service shutdown'
for service in agent core; do
	upgrade "stop-$service"
	FAIL_MATCH="gofro-$service:stop"; export FAIL_MATCH
	fails sh "$FS/bundle/install.sh" --update
	[ -e "$FS/failed" ]
	[ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
	[ "$(cat "$FS/etc/gofro/version")" = 0.6.0 ]
	printf 'PASS failed %s stop prevents activation\n' "$service"
done
for fault in health apply; do
	upgrade "rollback-$fault"
	cp -R "$FS/uci" "$FS/before"
	if [ "$fault" = health ]; then BAD_HEALTH=0.6.1; export BAD_HEALTH
	else FAIL_MATCH='firewall:reload'; export FAIL_MATCH; fi
	fails sh "$FS/bundle/install.sh" --update
	[ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
	[ ! -e "$FS/etc/gofro/update-previous" ]
	diff -ru "$FS/before" "$FS/uci"
	printf 'PASS failed %s rolls back the release and preserves UCI\n' "$fault"
	unset BAD_HEALTH FAIL_MATCH
	retry_after_rollback
	printf 'PASS same version can be retried after failed %s\n' "$fault"
done
for recovery in updater installer; do
	upgrade "recovery-$recovery"
	: > "$FS/kill-after-current"
	fails sh "$FS/bundle/install.sh" --update
	rm "$FS/kill-after-current"
	rmdir "$FS/tmp/gofro-install.lock"
	[ -s "$FS/etc/gofro/update-previous" ]
	if [ "$recovery" = updater ]; then
		GOFRO_RELEASE_URL=https://fixture.invalid fails sh "$FS/bundle/root/usr/sbin/gofro-update"
	else fails sh "$FS/bundle/install.sh" --update; fi
	grep -q 'pending update was rolled back' "$FS/output"
	[ "$(readlink "$FS/usr/lib/gofro/current")" = "$old" ]
	[ ! -e "$FS/etc/gofro/update-previous" ]
	core_check
	printf 'PASS %s resolves a pending update\n' "$recovery"
done
for collision in network.gt0 firewall.gofro_lan_dns marker interface; do
	fresh "collision-$collision"
	case "$collision" in
		marker) printf 'wan\n' > "$FS/etc/gofro/openwrt-owned-v16" ;;
		interface) uci set gofro.main.interface=wan ;;
		*) uci set "$collision=operator" ;;
	esac
	cp -R "$FS/uci" "$FS/before"
	fails sh "$FS/bundle/install.sh"
	diff -ru "$FS/before" "$FS/uci"
	if [ "$collision" = marker ]; then [ "$(cat "$FS/etc/gofro/openwrt-owned-v16")" = wan ]
	else [ ! -e "$FS/etc/gofro/openwrt-owned-v16" ]; fi
	printf 'PASS fresh setup collision: %s\n' "$collision"
done

for failure in partial-uci interrupted finalize finalize-write finalize-published; do
	fresh "setup-$failure"
	if [ "$failure" = partial-uci ]; then FAIL_MATCH='uci:set firewall.gofro_vpn.name=gofro_vpn'; export FAIL_MATCH
	elif [ "$failure" = interrupted ]; then KILL_MATCH='uci:set firewall.gofro_vpn.name=gofro_vpn'; export KILL_MATCH
	elif [ "$failure" = finalize-write ]; then FAIL_MATCH="mv:-f $FS/etc/gofro/version.new $FS/etc/gofro/version"; export FAIL_MATCH
	elif [ "$failure" = finalize-published ]; then FAIL_AFTER_MATCH="mv:-f $FS/etc/gofro/version.new $FS/etc/gofro/version"; export FAIL_AFTER_MATCH
	else BAD_HEALTH=0.6.1; export BAD_HEALTH; fi
	fails sh "$FS/bundle/install.sh"
	if [ "$failure" = finalize-published ]; then [ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
	else [ ! -e "$FS/etc/gofro/version" ]; fi
	[ "$(cat "$FS/etc/gofro/openwrt-owned-v16")" = gt0 ]
	if [ "$failure" = interrupted ]; then
		# A reboot clears /tmp, including the lock left by an untrappable SIGKILL.
		rmdir "$FS/tmp/gofro-setup.lock"
	else grep -q 'gofro-agent:stop' "$FS/commands"; fi
	unset FAIL_MATCH BAD_HEALTH KILL_MATCH FAIL_AFTER_MATCH
	sh "$FS/bundle/install.sh" > "$FS/retry-output" 2>&1
	[ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
	[ ! -e "$FS/etc/gofro/install-pending" ]
	[ ! -L "$FS/etc/rc.d/S18gofro-guard" ]
	[ "$(cat "$FS/etc/gofro/lan-device")" = br-old ]
	[ "$(find "$FS/etc/gofro/lan-device" -type f -perm 0600)" = "$FS/etc/gofro/lan-device" ]
	[ ! -e "$FS/etc/gofro/routing-legacy.json" ]
	[ ! -e "$FS/at-new-history" ]
	[ "$(cat "$FS/etc/gofro/onboarding-state")" = admin ]
	[ "$(cat "$FS/etc/gofro/onboarding-window")" = 'boot-fixture 1000' ]
	[ "$(find "$FS/etc/gofro" -prune -type d -perm 0700)" = "$FS/etc/gofro" ]
	[ "$(find "$FS/etc/gofro/setup-code" -type f -perm 0600)" = "$FS/etc/gofro/setup-code" ]
	[ "$(find "$FS/etc/gofro/openwrt-owned-v16" -type f -perm 0600)" = "$FS/etc/gofro/openwrt-owned-v16" ]
	core_check
	[ "$(uci get network.wan.proto)" = pppoe ]
	[ "$(uci get dhcp.@dnsmasq[0].port)" = 53 ]
	[ "$(uci get uhttpd.main.listen_http)" = 80 ]
	grep -q 'Gofro setup URL: https://192.168.8.1:8443' "$FS/retry-output"
	printf 'PASS setup %s failure retains ownership and installer retry completes\n' "$failure"
done

for failure in network cleanup mode tls; do
	fresh "setup-direct-$failure"
	case "$failure" in
		network) FAIL_MATCH='network:' ;;
		cleanup) FAIL_MATCH='dns-flows:retire vpn' ;;
		mode) FAIL_MATCH='mode:check br-old 192.168.8.0/24' ;;
		tls) FAIL_MATCH='gofro-agent:--https-listen 192.168.8.1:8443 --init-security' ;;
	esac
	export FAIL_MATCH
	fails sh "$FS/bundle/install.sh"
	[ ! -e "$FS/etc/gofro/version" ]
	[ "$(cat "$FS/etc/gofro/openwrt-owned-v16")" = gt0 ]
	if [ "$failure" != tls ]; then
		if grep -q '^gofro-agent:.*--init-security' "$FS/commands"; then exit 1; fi
	fi
	check_direct
	case "$failure" in mode|tls) [ "$(cat "$FS/etc/gofro/lan-device")" = br-old ] ;; esac
	unset FAIL_MATCH
	sh "$FS/bundle/install.sh" > "$FS/output" 2>&1
	[ "$(cat "$FS/etc/gofro/version")" = 0.6.1 ]
	check_direct
	[ "$(cat "$FS/etc/gofro/lan-device")" = br-old ]
	printf 'PASS setup %s failure leaves Direct and retries without early TLS\n' "$failure"
done
