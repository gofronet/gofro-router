#!/usr/bin/env bash
# Only test installation in private mounts and a disposable network namespace.
set -euo pipefail
if [[ ${1:-} != --inside ]]; then
    exec unshare -Urnm bash "$0" --inside "$(readlink /proc/self/ns/mnt)" "$(readlink /proc/self/ns/net)"
fi
for ns in mnt net; do
    [[ $(readlink "/proc/self/ns/$ns") != "$(readlink "/proc/1/ns/$ns")" ]]
done
[[ $(readlink /proc/self/ns/mnt) != "${2:?}" && $(readlink /proc/self/ns/net) != "${3:?}" ]]
dir=$(cd "$(dirname "$0")/.." && pwd)
exe=${CORE_BIN:-"$dir/../../target/release/gofro-core"}
for m in /opt /etc/systemd/system /etc/sysctl.d /usr/local /run; do
    mount -t tmpfs -o mode=755 tmpfs "$m"
done
ip link add public type dummy
ip addr add 192.0.2.1/24 dev public
ip link set public up
ip route add default dev public
base=/opt/bundle/root/usr/local
install -Dm755 "$exe" "$base/bin/gofro-core"
install -Dm755 "$dir/install.sh" "$base/sbin/gofro-core-install"
install -Dm755 "$dir/firewall.sh" "$base/libexec/gofro-core-firewall"
install -Dm644 "$dir/gofro-core.service" /opt/bundle/root/etc/systemd/system/gofro-core.service
install -Dm644 "$dir/"{profiles,managed}.py -t "$base/libexec/gofro-core"
install -Dm644 "$dir/../server/"{WGCF-LICENSE,WGCF.md} -t "$base/share/gofro"
install -m755 "$dir/../server/"{gofro-server-install,gofro-warp} "$base/sbin"
install -m755 /bin/false "$base/libexec/gofro-wgcf"
cat > /opt/systemctl <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
case "$1" in
    daemon-reload) exit 0 ;;
    is-enabled) [[ $3 == gofro-relay.service && -e /run/legacy ]] ;;
    is-active) [[ $3 == gofro-core.service && -f /run/live ]] ;;
    stop) rm -f /run/live ;;
    start|restart)
        if [[ $1 == restart && -e /run/fail ]]; then exit 1; fi
        cd /opt/gofro-core/current
        ./gofro-core --server --check --config server.json
        ./firewall.sh public
        readlink -f . > /run/live ;;
    *) exit 1 ;;
esac
EOF
chmod +x /opt/systemctl
export PATH="/opt:$PATH"
installer="$base/sbin/gofro-core-install"
current=/opt/gofro-core/current
wants=/etc/systemd/system/multi-user.target.wants/gofro-core.service
sysctl -qw net.ipv4.ip_forward=0
touch /run/legacy
if "$installer" --core 192.0.2.1 vpn.test; then exit 1; fi
rm /run/legacy
echo 'operator unit' > /etc/systemd/system/gofro-core.service
if "$installer" --core 192.0.2.1 vpn.test; then exit 1; fi
grep -Fxq 'operator unit' /etc/systemd/system/gofro-core.service
rm /etc/systemd/system/gofro-core.service
ip link add gt0 type dummy
if "$installer" --core 192.0.2.1 vpn.test; then exit 1; fi
ip link del gt0
[[ $(cat /proc/sys/net/ipv4/ip_forward) == 0 && ! -L $current && ! -L $wants ]]
touch /run/fail
if "$installer" --core 192.0.2.1 vpn.test; then exit 1; fi
[[ ! -e $current && ! -L $wants && ! -L /usr/local/sbin/gofro-warp ]]
[[ $(cat /proc/sys/net/ipv4/ip_forward) == 0 ]]
rm /run/fail
# Exercise the full installer using a disposable signing key and a local
# release URL. Only the test copy trusts this key. No apt or external network.
mkdir /run/lock
install -m755 /bin/true /opt/apt-get
install -m755 /bin/false /opt/bundle/install.sh
target=x86_64-server-linux-musl
version=$("$base/bin/gofro-core" --version)
version=${version#gofro-core }
echo "$version" > /opt/bundle/VERSION
echo "$target" > /opt/bundle/TARGET
archive="gofro-router-$target.tar.gz"
manifest="/opt/gofro-router-manifest-$target.json"
tar -czf "/opt/$archive" -C /opt/bundle VERSION TARGET install.sh root
openssl genpkey -algorithm Ed25519 -out /opt/test.key
openssl pkey -in /opt/test.key -pubout -out /opt/test.pem
sed -e '/^-----BEGIN PUBLIC KEY-----$/r /opt/test.pem' \
    -e '/^-----BEGIN PUBLIC KEY-----$/,/^-----END PUBLIC KEY-----$/d' \
    -e 's|^source /etc/os-release .*|ID=debian|' "$base/sbin/gofro-server-install" > /opt/verify
jq -n --arg version "$version" --arg target "$target" --arg archive "$archive" \
    --arg sha256 "$(sha256sum "/opt/$archive" | cut -d' ' -f1)" \
    '{schema:1, $version, $target, $archive, $sha256}' > "$manifest"
openssl pkeyutl -sign -inkey /opt/test.key -rawin -in "$manifest" -out "$manifest.sig"
export GOFRO_RELEASE_URL=file:///opt
cp "$manifest" /opt/ok
echo ' ' >> "$manifest"
if bash /opt/verify --core 192.0.2.1 vpn.test; then exit 1; fi
mv /opt/ok "$manifest"
cp "/opt/$archive" /opt/ok
echo ' ' >> "/opt/$archive"
if bash /opt/verify --core 192.0.2.1 vpn.test; then exit 1; fi
mv /opt/ok "/opt/$archive"
[[ ! -L $current ]]
bash /opt/verify --core 192.0.2.1 vpn.test
grep -Fxq 'TCP_CC=system' "$current/environment"
bash /opt/verify --core-update
# Upgrade a pre-option release and retain explicit configuration thereafter.
sed -i '/^TCP_CC=/d' "$current/environment"
"$installer" --core-update
grep -Fxq 'TCP_CC=system' "$current/environment"
sed -i 's/^TCP_CC=.*/TCP_CC=bbr/' "$current/environment"
if "$installer" --check wan "$current/server.json" 935 'bbr --debug'; then exit 1; fi
if bash "$dir/../server/install.sh" --install 2>/run/legacy-error; then exit 1; fi
grep -Fq 'Gofro Core is already installed' /run/legacy-error
[[ -s $wants && $(stat -c '%u:%a' "$current/server.json") == 0:600 ]]
systemd-analyze verify "$current/gofro-core.service"
first=$(readlink -f "$current")
cp "$current/server.json" /run/saved
touch /run/fail
if "$installer" --core-update; then exit 1; fi
[[ $(readlink -f "$current") == "$first" && $(cat /run/live) == "$first" ]]
rm /run/fail
"$installer" --core-update
[[ $(readlink -f "$current") != "$first" && ! -e $first && -s $wants ]]
cmp /run/saved "$current/server.json"
grep -Fxq 'TCP_CC=bbr' "$current/environment"
cmp "$base/share/gofro/WGCF-LICENSE" "$current/WGCF-LICENSE"
cmp "$base/share/gofro/WGCF.md" "$current/WGCF.md"
[[ $(readlink -f "$wants") == "$(readlink -f "$current/gofro-core.service")" ]]
[[ $(SSH_ORIGINAL_COMMAND=capabilities python3 -I "$current/managed.py" "$(printf '%064d' 0)") == '{"core_protocol":2}' ]]
echo "PASS: foreign service refusal, signed bundle, systemd verification, activation, rollback and stable boot dependency"
