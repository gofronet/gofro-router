# OpenWrt installation

Gofro installs on official OpenWrt 25.12 without replacing the firmware. It is
not tied to a router vendor or model: the bootstrap selects a signed static
bundle from OpenWrt's `DISTRIB_ARCH`.

Gofro Core requires fresh installations of v0.6.0 or later on both nodes.
Back up existing devices and retain recovery access. Incompatible installations
are rejected, including v0.5.x and test builds without Direct recovery. Check the published
Latest before using the command below. See [release qualification](../../RELEASING.md)
for testing unpublished packages.

Release bundles cover these OpenWrt package ABIs:

- `aarch64_*`;
- `arm_arm926ej-s`, `arm_xscale`, and `arm_arm1176jzf-s_vfp`;
- `arm_cortex-*`, with soft-float and hard-float bundles selected separately;
- `i386_pentium-mmx`, `i386_pentium4`, `riscv64_generic`, and `x86_64`.

MIPS, big-endian ARM, LoongArch, and PowerPC builds are not published because
their OpenWrt ABI is not covered by a qualified Rust 1.99 target. The installer
rejects an unsupported ABI before changing the router.

**Core requires at least 80 MiB visible to OpenWrt**
(`MemTotal` of 81920 kB or more). Use a router with at least 128 MiB of
physical RAM for Core. All installations require a validated OpenWrt logical
`lan`, with a primary IPv4 address and a device
separate from WAN/WAN6 (including bridge members). Its firewall zone must belong
exclusively to logical `lan`, without extra device/subnet membership. A custom
unique zone name is allowed; the literal zone name `lan` is not required, and
`wan`/`wan6` are not allowed. LAN must not overlap reserved `10.202.0.0/23` or
`198.18.0.0/15`. Budget at least 40 MiB free on the filesystem containing `/usr/lib`
for the compact release, downloaded archive and extraction; an update needs
this free space in addition to the installed release. The verified bootstrap
downloads and extracts on persistent storage, then publishes the extracted root
by rename on the same filesystem. It does not keep the release archive or bundle
in RAM-backed `/tmp`. Manually supplied bundles on another filesystem use the
copy-based installation path and its measured free-space check.

### Memory budget

The agent indexes the complete GeoSite/GeoIP tag catalog by file offset and
decodes only enabled tags in **Rules** mode. **All internet** needs no decoded
geodata. Rule changes reuse active tags and release unused data. Original V2Ray
databases remain readable; releases contain a prepared IPv4-only GeoIP database
with identical IPv4 coverage. Domain roots use indexed suffix lookup, and IPv4
ranges use binary search. Contiguous GeoIP CIDRs become compact nft intervals.

FakeDNS keeps one domain string per lease, a 256 KiB SQLite page-cache target,
and a WAL checkpoint target of 64 pages (normally about 256 KiB). New allocation
is limited to 32,768 mappings; existing mappings continue to renew at that limit
and larger pre-upgrade stores drain normally. Live addresses are never recycled
to admit another mapping. The 24-hour connection grace remains in effect.

The agent uses at most two async workers, a 24-thread blocking pool and 512 KiB
worker stacks. Four concurrent management requests are admitted; excess requests
receive HTTP 503 with `Retry-After: 1`, while DNS and loopback health remain
independent.

Core runs as a separate process. With the compact profile or less than 192 MiB
`MemTotal` it uses four TLS connections, one TUN queue and up to 256 queued
datagrams per connection. Larger routers use eight connections, two TUN queues
and up to 2048 datagrams per connection. Include kernel socket buffers and both
processes in the RAM budget. Allow headroom for `nft` to load the full policy
while Core is running. On OpenWrt 25.12.0 x86-64 in KVM, the kernel killed
`nft` at 74992 kB `MemTotal` during a switch. Install, update, profile
import, managed Core setup and activation check the 80 MiB threshold first.

Devices reporting less than 96 MiB `MemTotal` automatically use **compact**:
one async worker, up to 16 blocking threads, 256 KiB worker stacks, eight DNS
workers and eight DNS TCP connections. FakeDNS admits up to 8192 mappings,
targets a 128 KiB SQLite cache and checkpoints WAL at 32 pages (about 128 KiB).
The UDP upstream buffer is 4 KiB in both profiles; full or TC-marked replies
fall back to TCP, which retains complete DNS message support.

Compact policy admission limits selected GeoSite wire data to 512 KiB, eight
regexes (128 KiB compilation limit and 16 KiB DFA cache per regex), and a total
of 16,384 GeoIP intervals across enabled IP rules. An oversized policy is
rejected before publication rather than partially applied. Standard retains
the larger budgets. The complete catalog remains available for rule selection.

`gofro-kdf` preserves the existing `gofro-scrypt-v1` format and N=16384/r=8/p=1
parameters. It stores every eighth ROMix checkpoint and reconstructs the other
blocks, reducing checkpoint memory from 16 MiB to **2 MiB**. Derived keys match
RFC 7914 and OpenSSL, including existing credentials and rollback. This trades
approximately 2.75x as many BlockMix operations for lower memory; intermediate
buffers are zeroized and hashing remains serialized.

Profile selection is `gofro.main.memory_profile` in `/etc/config/gofro`:
`auto` (default), `compact`, or `standard`. The equivalent agent option is
`--memory-profile`. Normal updates inspect only the installed package database
and skip apk repository/solver work when dependencies are already present.

## Install

Configure LAN, WAN, DHCP, Wi-Fi, country, and LuCI in OpenWrt first. Gofro can
run on the main router; a separate downstream router is optional. Gofro does
not configure these settings. Disable both software and hardware flow
offloading in OpenWrt before installation or activation. The network helper
refuses enabled offloading; it never disables it for you. On a fresh supported
router, run:

```sh
tmp="$(mktemp)" && trap 'rm -f "$tmp"' EXIT && uclient-fetch -q -O "$tmp" https://github.com/gofronet/gofro-router/releases/latest/download/gofro-install && sh "$tmp" --install
```

For a verified local release, run `sh install.sh` from the extracted bundle.
Keep `/etc/gofro/layout` (`core-v1`) with the rest of the private state in
backups. Setup refuses a conflicting `network.gt0` or an existing `gt0`
device. Never create an ownership marker to force an upgrade.

Successful installation prints a one-time setup code and its 15-minute expiry.
Use the code to create the administrator and add a VPN profile or VPS from the
Gofro panel. It does not create a setup SSID or change network configuration.

Open bare `wifi.gofro.net` from LAN to reach Gofro. Clients must use
the router's local LAN resolver; external DNS/DoH does not provide this access.
Local DNS answers with VIP `198.18.0.0`, reserved outside FakeDNS lease
allocation. Gofro DNS uses TTL 30 seconds; native dnsmasq uses its local-record
TTL. Clients with an old cached DNS answer must
wait out its previous TTL or flush their DNS cache and resolve the name again.

LAN-only TCP traffic to VIP ports `80`/`8081` is redirected to the existing
LAN `8081` listener; VIP ports `443`/`8443` go to the existing LAN `8443`
listener. Host/Origin validation strictly accepts the canonical alias
`wifi.gofro.net` while preserving existing LAN-address validation. This adds
no LAN IP, network configuration, proxy, listener or dependency. All existing
panel and LuCI ports stay in place, including LuCI's normal `80` and `443`.

Direct access remains `https://<LAN-address>:8443`; `http://<LAN-address>:8081`
redirects to it. Use the direct-IP HTTPS fallback when the domain is unavailable,
especially after an initial reconcile failure: VIP access requires successfully
installed rules. For example, `192.168.0.1` remains configured in OpenWrt; Gofro
never forces `10.203.1.1` or any other LAN address.

WAN can be DHCP behind another router or PPPoE. Existing PPPoE credentials and
MTU stay in OpenWrt and are preserved, as are LAN, DHCP, Wi-Fi and LuCI settings.
For [Gofro Core](../core/README.md), `gt0` is a userspace TUN with MTU 1500.
TCP segmentation on the outer connection follows the WAN route. The agent
sets the inner MSS limit to 1460 for Core and 1240 only for connections
marked for WARP, in both directions. `kmod-tun`
and the direct firewall device match are required even when netifd is down.
The controller starts Core under procd while LAN forwarding uses Direct;
do not enable a separate boot-time Core instance. The runtime profile under
`/tmp/gofro-core` is private and is recreated from the controller configuration.
The optional `gofro.main.core_upload_mbps` limits outgoing inner IP traffic
(default 0, unlimited). `gofro.main.core_lanes` selects 1–16 connections
(default 8, fixed at 4 in compact mode). `gofro.main.core_tcp_cc` selects
`system` (default), `cubic` or `bbr` for Core sockets. Unavailable algorithms
fall back to the kernel default. Check system-wide sysctl settings if installing
`kmod-tcp-bbr`. Settings take effect at the next Core start.

## VPN setup

Import a client JSON from [Core](../core/README.md) or use the VPS wizard.
The wizard requires the public IPv4, TLS server name, SSH port and root password.
The first SSH connection pins the host key. Later operations use a restricted
key on the router. Verify the server address on a trusted network first.
The wizard requires both nodes to support the same Core protocol.
To change the endpoint, import a new profile. Renaming a profile or changing
its emoji leaves the running connections intact.
In **Settings -> Security -> Change password**, enter the current administrator password and
the new password twice. The new password requires at least eight Unicode
characters and at most 128 UTF-8 bytes. A successful change keeps the current
browser signed in with new session/CSRF cookies and invalidates other sessions.
If the result cannot be confirmed, check login with the new password before
retrying; the panel never automatically repeats the password-change request.

The one-time setup window only creates the administrator and configures VPN.
Network settings are not part of the Gofro UI.

## Direct fallback and maintenance

Boot, agent shutdown and VPN failure leave traffic on the provider route,
including DNS and WARP destinations. Sites may see the WAN address. An outage
bypasses even explicit Block rules; switching VPN off in the panel retains
those rules while the agent is healthy. If only WARP fails, its destinations
go Direct and normal VPN connections continue. A working WAN is required.

Every two seconds the agent checks for a fresh Core status, a responsive
channel, `gt0` and a DNS response through the marked route. The `policy_live`
and `warp_live` nft sets expire six seconds after the last renewal. An empty
policy set bypasses interception and IPv6 filtering. The `fake_to_real` map
keeps cached addresses usable. A second procd instance, `dns_cleanup`, retires
stale DNS and NAT bindings even if the agent hangs. During an exit change a
TCP session may need to reconnect. The agent resumes routing after verification.

The Direct helper records the LAN interface in `/etc/gofro/lan-device`.
Cleanup of older DNS redirects uses
current LAN addresses (IPv4 and IPv6, including link-local, ULA and GUA), never
client discovery/ARP. At early boot, a successful validated `ip -j link show`
dump can prove the LAN device is absent. Marked-flow cleanup still runs; only
address-based legacy cleanup is deferred until the device exists. Thus START=08
pending recovery can finish before LAN creation. Genuine
netlink/cleanup errors fail the operation rather than masquerading as zero
matches. No whole-conntrack flush is used.

Address renumbering on the same LAN device is supported. Manual LAN device or
zone reassignment requires a new network validation and agent restart.
Normal fw4 reload preserves Gofro's tables. Avoid flushing the entire ruleset:
this removes the native firewall and the DNAT map for cached FakeDNS answers.

### Activation and recovery

The agent holds an exclusive apply lock across policy and network changes.
The controller and netifd also coordinate changes to table 100 through
`/var/lock/gofro-mode.lock`. The controller retries transient contention once;
hotplug never waits. An event received before publication of a Core profile
must recheck the profile after acquiring the lock. Only Gofro-owned routes
with protocol 186 may be replaced. Resolve conflicts in table 100 or rule
priorities 80 and 81 before enabling the VPN.

On interrupted update, `S08gofro-recover` restores the previous release and
installer-owned changes before LAN creation. `S99gofro-finalize` checks service
health after boot. Keep both release directories intact during recovery. Diagnose
the first failure with `logread`, `nft list tables`, `ip -4 -N rule show`,
`ip -4 -N route show table 100` and the loopback health endpoint:

```sh
uclient-fetch -O - http://127.0.0.1:8080/healthz
```

## Update
Run `gofro-update` as root or check for updates in **Settings**.
Optional automatic checks run every six hours. The updater
verifies the signed manifest and checksum. The candidate runs `--check-config`
on the full saved controller before the running agent is stopped. A
failed health check restores the previous release; an interrupted update is
rolled back on boot. Direct and DNS cleanup follow the active release during
both activation and recovery. Once the restored service passes its health
check, the installer resets the boot links and removes the failed release
to make room for a retry of the same version. It leaves unrelated directories
in place. If an update stopped after creating a snapshot but before recording
the transaction, a retry keeps the snapshot under `/etc/gofro/abandoned.*`.
The updater preserves OpenWrt
firmware and settings in `/etc/config/gofro` and `/etc/gofro`.

The agent reports a failed routing configuration as HTTP `503` and retries
with Direct forwarding. Check actual DNS resolution and egress addresses
after an update or rollback, including WARP when configured.
