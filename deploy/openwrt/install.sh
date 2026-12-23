#!/bin/sh
set -eu

APP_ROOT=/usr/lib/gofro
RELEASES=$APP_ROOT/releases
CURRENT=$APP_ROOT/current
BUNDLE="$(CDPATH='' cd "$(dirname "$0")" && pwd)"
ROOTFS=$BUNDLE/root
DEFAULTS=$BUNDLE/defaults
STAGING=
CURRENT_TMP=
STATUS_FILE=
LOCK=/tmp/gofro-install.lock
LOCKED=
PENDING=/etc/gofro/update-previous
ROLLBACK=
BACKUP=
PLATFORM=
CONSUME_ROOT=0
RECOVER_INIT=${RECOVER_INIT:-/etc/init.d/gofro-recover}
RC_D=${RC_D:-/etc/rc.d}

die() {
	echo "error: $*" >&2
	exit 1
}

platform_for() {
	case "$1" in
		aarch64_*) echo aarch64-openwrt-linux-musl ;;
		arm_arm926ej-s|arm_xscale) echo armv5te-openwrt-linux-musleabi ;;
		arm_arm1176jzf-s_vfp) echo armv6-openwrt-linux-musleabihf ;;
		arm_cortex-*_neon*|arm_cortex-*_vfp*) echo armv7-openwrt-linux-musleabihf ;;
		arm_cortex-*) echo armv7-openwrt-linux-musleabi ;;
		i386_pentium-mmx|i386_pentium4) echo i586-openwrt-linux-musl ;;
		riscv64_generic) echo riscv64-openwrt-linux-musl ;;
		x86_64) echo x86_64-openwrt-linux-musl ;;
		*) return 1 ;;
	esac
}

enough_memory() {
	case "$1" in ''|*[!0-9]*) return 1 ;; esac
	[ "$1" -ge 81920 ]
}

ensure_packages() {
	# Routine updates already have these dependencies. Avoid loading repository
	# indexes and the solver beside the running agent on a small router.
	apk info --from installed -e "$@" >/dev/null 2>&1 && return 0
	apk update
	apk add "$@"
}

# shellcheck disable=SC2317,SC2329
cleanup() {
	status=$?
	trap - EXIT HUP INT TERM
	set +e
	[ -z "$ROLLBACK" ] || rollback_update || echo 'error: update rollback failed; do not restart Gofro until recovery succeeds' >&2
	[ -z "$STAGING" ] || rm -rf "$STAGING"
	[ -z "$CURRENT_TMP" ] || rm -f "$CURRENT_TMP"
	rm -f "$STATUS_FILE"
	[ -z "$LOCKED" ] || rmdir "$LOCK"
	exit "$status"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

valid_version() {
	case "$1" in ''|*[!0-9.]*) return 1 ;; esac
	old_ifs=$IFS
	IFS=.
	# shellcheck disable=SC2086
	set -- $1
	IFS=$old_ifs
	[ "$#" = 3 ] && [ -n "$1" ] && [ -n "$2" ] && [ -n "$3" ]
}

valid_release() {
	case "$1" in "$RELEASES/"*) ;; *) return 1 ;; esac
	version=${1#"$RELEASES/"}
	valid_version "$version" && [ "$1" = "$RELEASES/$version" ] && [ -d "$1" ] && [ ! -L "$1" ]
}

binary_version() {
	reported="$($1 --version 2>/dev/null)" || return 1
	reported=${reported##* }
	valid_version "$reported" || return 1
	echo "$reported"
}

replace_link() {
	CURRENT_TMP=$APP_ROOT/current.new.$$
	rm -f "$CURRENT_TMP"
	ln -s "$1" "$CURRENT_TMP" || return 1
	mv -fT "$CURRENT_TMP" "$2" || return 1
	sync || return 1
	CURRENT_TMP=
}

switch_current() {
	replace_link "$1" "$CURRENT"
}

use_current_helpers() {
	# Some Direct test builds linked these two files to a specific release.
	# They must switch and roll back atomically with the agent that invokes them.
	for path in usr/libexec/gofro/direct usr/libexec/gofro/dns-flows; do
		destination=/$path
		existing="$(readlink "$destination")" || die "missing helper link: $destination"
		[ "$existing" != "$CURRENT/$path" ] || continue
		existing_release=${existing%/"$path"}
		if [ "$existing" != "$existing_release/$path" ] || ! valid_release "$existing_release"; then
			die "unexpected helper link: $destination"
		fi
		replace_link "$CURRENT/$path" "$destination"
	done
}

link_runtime() {
	for path in \
		usr/bin/gofro-agent \
		usr/bin/gofro-core \
		usr/libexec/gofro/mode \
		usr/libexec/gofro/network \
		usr/libexec/gofro/dns-flows \
		usr/libexec/gofro/direct \
		usr/libexec/gofro/onboarding \
		usr/libexec/gofro/service \
		usr/libexec/gofro/transaction \
		usr/libexec/gofro/update \
		usr/libexec/gofro/wifi \
		usr/sbin/gofro-setup \
		usr/sbin/gofro-update \
		usr/share/gofro/geosite.dat \
		usr/share/gofro/geoip.dat \
		usr/share/gofro/GEODATA-LICENSES.md \
		etc/init.d/gofro-recover \
		etc/init.d/gofro-onboarding \
		etc/init.d/gofro-agent \
		etc/init.d/gofro-core \
		etc/init.d/gofro-updater \
		etc/init.d/gofro-finalize \
		etc/hotplug.d/iface/90-gofro-route
	do
		destination=/$path
		mkdir -p "/$(dirname "$path")"
		target=$CURRENT/$path
		if [ -L "$destination" ] && [ "$(readlink "$destination")" = "$target" ]; then
			continue
		fi
		if [ -e "$destination" ] || [ -L "$destination" ]; then
			die "$destination already exists"
		fi
		ln -s "$target" "$destination"
	done
}

copy_default() {
	[ -e "$2" ] && return 0
	mkdir -p "$(dirname "$2")"
	cp "$DEFAULTS/$1" "$2"
	chmod "$3" "$2"
}

write_version() {
	printf '%s\n' "$1" > /etc/gofro/version.new || return 1
	chmod 644 /etc/gofro/version.new || return 1
	mv -f /etc/gofro/version.new /etc/gofro/version || return 1
	sync
}

write_pending() {
	rm -f /etc/gofro/update-restored || return 1
	printf '%s\n%s\n' "$1" "$2" > "$PENDING.new" || return 1
	chmod 600 "$PENDING.new" || return 1
	mv -f "$PENDING.new" "$PENDING" || return 1
	sync
}

clear_pending() {
	rm -f "$PENDING" || return 1
	sync
}

read_pending() {
	{ IFS= read -r pending; IFS= read -r pending_backup; } < "$PENDING" || return 1
}

rollback_update() {
	[ -n "$BACKUP" ] || return 1
	rm -f /etc/gofro/update-restored || return 1
	/etc/init.d/gofro-agent stop || return 1
	if [ -x /etc/init.d/gofro-core ]; then /etc/init.d/gofro-core stop || return 1; fi
	transaction restore "$BACKUP" || return 1
	/etc/init.d/firewall reload || return 1
	switch_current "$ROLLBACK" || return 1
	VERSION=${ROLLBACK##*/}
	write_version "$VERSION" || return 1
	restart_services || return 1; healthy || return 1
	"$BACKUP/restore" finish-rollback "$BACKUP" "$ROLLBACK"
}

transaction() {
	if [ -n "${release:-}" ] && [ -x "$release/usr/libexec/gofro/transaction" ]; then
		"$release/usr/libexec/gofro/transaction" "$@"
	else
		/usr/libexec/gofro/transaction "$@"
	fi
}

configure_vpn_zone() {
	interface="$(uci -q get gofro.main.interface || echo gt0)"
	[ "$interface" = gt0 ] || return 1
	[ "$(uci -q get firewall.gofro_vpn.name)" = gofro_vpn ] || return 1
	uci set firewall.gofro_vpn.mtu_fix='1' || return 1
	uci set firewall.gofro_vpn.masq='1' || return 1
	case "$(uci -q get firewall.gofro_vpn.device || :)" in
		'') uci add_list firewall.gofro_vpn.device=gt0 || return 1 ;;
		gt0) ;;
		*) return 1 ;;
	esac
	uci commit firewall || return 1
	/etc/init.d/firewall reload
}

restart_services() {
	/etc/init.d/gofro-agent disable || return 1
	/etc/init.d/gofro-agent enable || return 1
	/etc/init.d/gofro-agent restart
}

init_security() {
	chmod 700 /etc/gofro || return 1
	snapshot="$(/usr/libexec/gofro/direct prepare)" || return 1
	device="$(printf '%s' "$snapshot" | jsonfilter -e '@.device')" || return 1
	subnet="$(printf '%s' "$snapshot" | jsonfilter -e '@.subnet')" || return 1
	/usr/libexec/gofro/mode check "$device" "$subnet" || return 1
	address="$(printf '%s' "$snapshot" | jsonfilter -e '@.address')" || return 1
	fingerprint="$(/usr/bin/gofro-agent --https-listen "$address:8443" --init-security)" || return 1
	logger -t gofro "Gofro HTTPS certificate fingerprint: $fingerprint"
}

status_healthy() {
	[ "$(jsonfilter -i "$STATUS_FILE" -e '@.version' 2>/dev/null)" = "$VERSION" ] || return 1
	[ "$(jsonfilter -i "$STATUS_FILE" -e '@.dns_active' 2>/dev/null)" = true ] || return 1
	[ "$(jsonfilter -i "$STATUS_FILE" -e '@.dataplane_active' 2>/dev/null)" = true ] || return 1
	[ "$(jsonfilter -i "$STATUS_FILE" -e '@.degraded' 2>/dev/null)" = false ] || return 1
	[ ! -e /etc/gofro/routing-legacy.json ] || return 1
	tables="$(nft list tables)" || return 1
	if printf '%s\n' "$tables" | grep -Eq '^table inet gofro_guard[[:space:]]*$'; then
		echo 'error: obsolete blocking table is still installed' >&2
		return 1
	fi
	vpn_enabled="$(jsonfilter -i "$STATUS_FILE" -e '@.vpn_enabled' 2>/dev/null)"
	[ "$vpn_enabled" = false ] && return 0
	[ "$vpn_enabled" = true ] || return 1
	[ "$(jsonfilter -i "$STATUS_FILE" -e '@.tunnel_active' 2>/dev/null)" = true ] || return 1
	interface="$(uci -q get gofro.main.interface || echo gt0)"
	[ "$(jsonfilter -i "$STATUS_FILE" -e '@.core_active' 2>/dev/null)" = true ] || return 1
	mtu=1500
	ip link show "$interface" | grep -q " mtu $mtu " || return 1
	handshake_age="$(jsonfilter -i "$STATUS_FILE" -e '@.handshake_age_seconds' 2>/dev/null)"
	case "$handshake_age" in ''|*[!0-9]*) return 1 ;; esac
	[ "$handshake_age" -le 180 ]
}

healthy() {
	count=0
	while [ "$count" -lt 30 ]; do
		if uclient-fetch -q -T 2 -O "$STATUS_FILE" 'http://127.0.0.1:8080/healthz' 2>/dev/null &&
			status_healthy; then
			return 0
		fi
		count=$((count + 1))
		sleep 1
	done
	return 1
}

enough_space() {
	if [ "$CONSUME_ROOT" = 1 ]; then required=0
	else required="$(du -sk "$ROOTFS" | awk 'NR == 1 { print $1 }')"; fi
	available="$(df -Pk /usr/lib | awk 'END { print $4 }')"
	case "$required:$available" in *[!0-9:]*) return 1 ;; esac
	[ "$available" -ge "$((required + 512))" ]
}

[ "$(id -u)" = 0 ] || die 'run as root'
[ -r /etc/openwrt_release ] || die 'OpenWrt is required'
# shellcheck disable=SC1091
. /etc/openwrt_release
case "${DISTRIB_RELEASE:-}" in 25.12.*) ;; *) die 'OpenWrt 25.12 is required' ;; esac
PLATFORM="$(platform_for "${DISTRIB_ARCH:-}")" || die "unsupported OpenWrt architecture: ${DISTRIB_ARCH:-unknown}"
MEMORY_KIB="$(awk '$1 == "MemTotal:" { print $2; exit }' /proc/meminfo)" || die 'router memory is unavailable'
enough_memory "$MEMORY_KIB" || die 'Gofro Core requires at least 80 MiB RAM visible to OpenWrt'

country=
case "$#:${1:-}" in
	1:--update) mode=update ;;
	0:) mode=install ;;
	1:[A-Z][A-Z]) mode=install; country=$1 ;;
	*) die 'usage: install.sh [COUNTRY] | install.sh --update' ;;
esac
if [ -e /etc/gofro/onboarding-state ]; then
	onboarding_state="$(cat /etc/gofro/onboarding-state)"
	case "$onboarding_state" in
		server) ;;
		admin)
			if [ "$mode" != install ] || { [ -e /etc/gofro/version ] && [ ! -s /etc/gofro/install-pending ]; }; then
				die 'setup is already open; use the existing console setup code'
			fi ;;
		*) die 'finish legacy onboarding manually before updating';;
	esac
fi
[ "$mode" != install ] || [ ! -e /etc/gofro/version ] || [ -s /etc/gofro/install-pending ] || die 'Gofro is already installed; run gofro-update'
# Never execute activation or recovery against a different installation layout.
if [ -e /etc/gofro/layout ]; then
	[ "$(cat /etc/gofro/layout)" = core-v1 ] || die 'unsupported Gofro installation layout'
	if [ -L /usr/lib/gofro/current ] && { [ ! -x /usr/lib/gofro/current/usr/libexec/gofro/direct ] ||
		[ ! -x /usr/lib/gofro/current/usr/libexec/gofro/dns-flows ]; }; then
		die 'Gofro Core requires a fresh installation: the installed release lacks Direct recovery'
	fi
elif [ "$mode" = update ] || [ -L /usr/lib/gofro/current ] || [ -e /etc/gofro/version ] ||
	[ -e /etc/gofro/openwrt-owned-v16 ] || [ -e /etc/gofro/controller.json ] || [ -e /etc/gofro/update-previous ]; then
	die 'Gofro Core requires a fresh installation'
fi
if [ ! -s /etc/gofro/update-previous ]; then
	if uci -q get network.gt0 >/dev/null; then die 'Core installation conflicts with network.gt0'; fi
	if [ "$mode" = install ] && [ -e /sys/class/net/gt0 ]; then die 'gt0 already exists'; fi
fi
IFS= read -r VERSION < "$BUNDLE/VERSION" || die 'bundle has no VERSION'
valid_version "$VERSION" || die 'bundle version is invalid'
IFS= read -r TARGET < "$BUNDLE/TARGET" || die 'bundle has no TARGET'
[ "$TARGET" = "$PLATFORM" ] || die 'bundle target does not match this router'
[ "$(binary_version "$ROOTFS/usr/bin/gofro-agent")" = "$VERSION" ] || die 'gofro-agent version mismatch'
[ "$(binary_version "$ROOTFS/usr/bin/gofro-core")" = "$VERSION" ] || die 'gofro-core version mismatch'
for path in \
	usr/sbin/gofro-update \
	usr/libexec/gofro/update \
	usr/libexec/gofro/network \
	usr/libexec/gofro/direct \
	usr/libexec/gofro/dns-flows \
	usr/libexec/gofro/mode \
	usr/libexec/gofro/onboarding \
	usr/share/gofro/geosite.dat \
	usr/share/gofro/geoip.dat \
	etc/init.d/gofro-recover \
	etc/init.d/gofro-onboarding \
	etc/init.d/gofro-agent \
	etc/init.d/gofro-core \
	etc/init.d/gofro-updater \
	etc/init.d/gofro-finalize \
	usr/libexec/gofro/transaction
do
	[ -f "$ROOTFS/$path" ] || die "bundle is missing $path"
done

mkdir "$LOCK" 2>/dev/null || die 'another installation or update is running'
LOCKED=1
STATUS_FILE="$(mktemp /tmp/gofro-status.XXXXXX)"
sh "$ROOTFS/usr/libexec/gofro/transaction" panel-check || die 'panel DNS ownership validation failed'
for abandoned in "$RELEASES"/.staging.*; do
	if [ -d "$abandoned" ] && [ ! -L "$abandoned" ] && [ -f "$abandoned/.gofro-staging" ]; then
		rm -rf "$abandoned"
	fi
done

previous=
if [ -L "$CURRENT" ]; then
	previous="$(readlink "$CURRENT")"
	valid_release "$previous" || die 'invalid current release link'
elif [ -e "$CURRENT" ]; then
	die 'current release is not a symlink'
fi

release=$RELEASES/$VERSION
pending=
[ ! -e /etc/gofro/routing-legacy.json ] || die 'unexpected routing history; check the installation'
# Install security-validation dependencies before activation OR pending recovery.
# OpenWrt does not ship stat by default; direct/transaction/service require it.
if [ "$mode" = install ]; then
	set -- ca-bundle conntrack coreutils-stat dnsmasq firewall4 ip-full jq jsonfilter kmod-tun \
		openssl-util openssh-client openssh-client-utils openssh-keygen sshpass uclient-fetch uhttpd
	ensure_packages "$@"
else
	[ -n "$previous" ] || die 'Gofro is not installed'
	ensure_packages conntrack coreutils-stat ip-full jq jsonfilter kmod-tun openssh-client openssh-client-utils openssh-keygen sshpass
fi

# Fail before taking down a working controller. The standalone client's
# parser cannot validate the controller envelope, active server or rules.
if [ "$mode" = update ] && [ ! -s "$PENDING" ]; then
	"$ROOTFS/usr/bin/gofro-agent" --check-config --config /etc/gofro/controller.json \
		--geosite "$ROOTFS/usr/share/gofro/geosite.dat" --geoip "$ROOTFS/usr/share/gofro/geoip.dat" ||
		die 'the new agent cannot load the current controller'
fi

if [ "${GOFRO_STAGED_BUNDLE:-}" = "$BUNDLE" ] &&
	[ "$(stat -c '%d' "$ROOTFS")" = "$(stat -c '%d' /usr/lib)" ]; then
	CONSUME_ROOT=1
fi

if [ -s "$PENDING" ]; then
	[ "$mode" = update ] || die 'a pending update must be recovered before installing'
	read_pending || die 'pending update is invalid'
	valid_release "$pending" || die 'pending update is invalid'
	if [ ! -x "$pending/usr/libexec/gofro/direct" ] || [ ! -x "$pending/usr/libexec/gofro/dns-flows" ]; then
		die 'pending rollback lacks Direct recovery'
	fi
	[ -d "$pending_backup" ] || die 'pending update is invalid'
elif [ "$previous" != "$release" ] && { [ -e "$release" ] || [ -L "$release" ]; }; then
	# A fresh install can lose power between publishing the directory and
	# creating current. Only reclaim our own unpublished, marked tree.
	if [ "$mode" = install ] && [ -z "$previous" ] && valid_release "$release" &&
		[ -f "$release/.gofro-installing" ] && [ ! -L "$release/.gofro-installing" ] &&
		[ "$(cat "$release/.gofro-installing")" = "$VERSION" ]; then
		rm -rf "$release"
	else
		die "release path already exists: $release"
	fi
fi

if [ "$mode" = update ]; then use_current_helpers; fi

# Only stale links can remain here: the active release supports Direct.
if [ -L /etc/init.d/gofro-guard ]; then
	rm -f "$RC_D"/[SK][0-9][0-9]gofro-guard /etc/init.d/gofro-guard /usr/libexec/gofro/guard
	nft destroy table inet gofro_guard
fi

if [ -n "$pending" ]; then
	ROLLBACK=$pending
	BACKUP=$pending_backup
	rollback_update || die 'pending update restoration failed; do not restart Gofro until recovery succeeds'
	ROLLBACK=
	die 'pending update was rolled back; retry the update'
fi
[ "$previous" = "$release" ] || enough_space || die 'not enough persistent space for this release'

if [ "$previous" = "$release" ]; then
	if [ "$mode" = install ] && { [ ! -e /etc/gofro/version ] || [ -s /etc/gofro/install-pending ]; }; then
		rm -f "$release/.gofro-installing"
		link_runtime
		"$RECOVER_INIT" enable
		/etc/init.d/gofro-onboarding enable
		/etc/init.d/gofro-agent enable
		/etc/init.d/gofro-updater enable
		/etc/init.d/gofro-finalize enable
		/etc/init.d/gofro-updater start
		if [ "${onboarding_state:-}" = server ] || [ -e /etc/gofro/admin-password ]; then
			if [ ! -s /etc/gofro/install-pending ]; then
				printf '%s\n' "$VERSION" > /etc/gofro/install-pending.new
				chmod 600 /etc/gofro/install-pending.new
				mv -f /etc/gofro/install-pending.new /etc/gofro/install-pending
				sync
			fi
			if ! restart_services || ! healthy || ! /etc/init.d/gofro-finalize boot; then
				die "Gofro $VERSION failed its health check"
			fi
		else
			GOFRO_INSTALL_VERSION=$VERSION /usr/sbin/gofro-setup ${country:+"$country"}
		fi
		echo "Gofro $VERSION installation resumed"
		exit 0
	fi
	echo "Gofro $VERSION is already installed"
	exit 0
fi
[ "$mode" != install ] || [ ! -s /etc/gofro/install-pending ] || die 'resume the pending installation using the same release'
if [ "$mode" = install ] && [ -n "$previous" ] && [ -e /etc/gofro/version ]; then
	die 'Gofro is already installed; run gofro-update'
fi

mkdir -p "$RELEASES" /etc/gofro
chmod 700 /etc/gofro
if [ "$mode" = install ] && [ ! -e /etc/gofro/layout ]; then
	printf 'core-v1\n' > /etc/gofro/layout.new
	mv -f /etc/gofro/layout.new /etc/gofro/layout
	sync
fi
# The bootstrap already extracted in its marked workspace on this filesystem.
# Keep the root there until publication so even an interrupted download can
# reclaim its space before the next extraction. Only manual installs need a copy.
if [ "$CONSUME_ROOT" != 1 ]; then
	STAGING="$(mktemp -d "$RELEASES/.staging.XXXXXX")"
	: > "$STAGING/.gofro-staging"
	cp -R "$ROOTFS" "$STAGING/root"
	ROOTFS=$STAGING/root
fi
chmod 755 "$ROOTFS/usr/bin/gofro-agent" "$ROOTFS/usr/bin/gofro-core" \
	"$ROOTFS/usr/sbin/gofro-setup" "$ROOTFS/usr/sbin/gofro-update" \
	"$ROOTFS/usr/libexec/gofro/"* "$ROOTFS/etc/init.d/"* \
	"$ROOTFS/etc/hotplug.d/iface/"*

copy_default etc/config/gofro /etc/config/gofro 600
copy_default etc/gofro/controller.json /etc/gofro/controller.json 600
if [ ! -e /etc/gofro/update-public.pem ]; then
	cp "$BUNDLE/update-public.pem" /etc/gofro/update-public.pem
	chmod 644 /etc/gofro/update-public.pem
fi

if [ "$mode" = install ]; then
	printf '%s\n' "$VERSION" > "$ROOTFS/.gofro-installing"
	mv "$ROOTFS" "$release"
	switch_current "$release"
	rm -f "$release/.gofro-installing"
	link_runtime
	"$RECOVER_INIT" enable
	/etc/init.d/gofro-onboarding enable
	/etc/init.d/gofro-agent enable
	/etc/init.d/gofro-updater enable
	/etc/init.d/gofro-finalize enable
	/etc/init.d/gofro-updater start
	GOFRO_INSTALL_VERSION=$VERSION /usr/sbin/gofro-setup ${country:+"$country"}
	exit 0
fi

BACKUP=/etc/gofro/update-$VERSION
# No pending transaction exists here. A cut just after snapshot creation or
# commit may have left its private copy behind. Retain it outside the retry path.
if [ -d "$BACKUP" ] && [ ! -L "$BACKUP" ] && [ -f "$BACKUP/restore" ] &&
	[ ! -L "$BACKUP/restore" ] && cmp -s "$ROOTFS/usr/libexec/gofro/transaction" "$BACKUP/restore"; then
	saved="$(mktemp -d /etc/gofro/abandoned.XXXXXX)"
	mv "$BACKUP" "$saved/"
fi
GOFRO_INTERFACE="$(uci -q get gofro.main.interface || echo gt0)" \
	"$ROOTFS/usr/libexec/gofro/transaction" snapshot "$BACKUP" || die 'cannot snapshot update state'
ROLLBACK=$previous
# Keep the large tree in marked staging until recovery knows which release
# to discard. A power cut must never strand a second copy on a small overlay.
write_pending "$previous" "$BACKUP"
mv "$ROOTFS" "$release"
ln -sf "$release/etc/init.d/gofro-recover" "$RC_D/S08gofro-recover"
ln -sf "$release/etc/init.d/gofro-finalize" "$RC_D/S99gofro-finalize"
sync
# Older rc.common installations created S8, which can run recovery again
# after networking has started. Only retire our own link once S08 is durable.
if [ "$(readlink "$RC_D/S8gofro-recover" 2>/dev/null || :)" = ../init.d/gofro-recover ]; then
	rm -f "$RC_D/S8gofro-recover"
fi
rm -f "$RC_D/S89gofro-recover"
link_runtime
/etc/init.d/gofro-agent stop || die 'cannot stop Gofro agent; update activation aborted'
if [ -x /etc/init.d/gofro-core ]; then /etc/init.d/gofro-core stop || die 'cannot stop Gofro Core'; fi
switch_current "$release"
if init_security && transaction panel-apply && configure_vpn_zone && restart_services && healthy; then
	write_version "$VERSION"
	clear_pending
	ROLLBACK=
	rm -rf "$BACKUP"
	[ "$(readlink "$CURRENT")" = "$release" ] || die 'current release changed during update'
	rm -rf "$previous"
	echo "Gofro updated to $VERSION"
	exit 0
fi

die "Gofro $VERSION failed its health check"
