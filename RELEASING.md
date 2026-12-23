# Releases

The next release workflow cross-compiles static musl binaries for eight
supported OpenWrt 25.12 ABIs and one x86_64 VPS target: nine signed bundles,
nine manifests, nine signatures and two installers (29 release assets total).
Version 0.6.0 requires clean installs. The old release series stays immutable.
Each router bundle contains exactly `gofro-agent` and `gofro-core` in
`root/usr/bin`. The VPS uses the same Core binary as the x86-64 router.
Check all 17 executable copies for static linkage, target ABI and version.

## Create a release

1. In a dedicated pull request, update `[workspace.package].version` in
   `Cargo.toml` and the workspace package versions in `Cargo.lock`.
2. Run the checks below and squash-merge the pull request into `main`.
3. Open **Actions -> Release -> Run workflow**, select `main`, and enter the
   version without the `v` prefix (`0.6.0`). Leave **publish** unchecked
   (the default) to build a candidate.

The workflow requires the latest `main` commit and a matching Cargo workspace
version. Candidate runs execute all tests, eight platform builds, packaging and
signing, but create no tag or release and do not change Latest. Signing requires
the protected `release` environment and its GitHub `UPDATE_SIGNING_KEY` secret;
there is no local private-key or signature-verification bypass.

Both modes upload the exact 29 release files as an immutable workflow artifact:
`signed-release-vVERSION-SHA` (full commit SHA). The separate artifact
`signed-release-metadata-vVERSION-SHA` contains `release-metadata.json` with
version, commit, run ID/attempt and every file's SHA-256. Metadata is outside
the 29-file download/publication inventory. Retention is 30 days; retain the
downloaded artifacts and qualification record before expiration. Artifact names
are scoped to a workflow run; record the run ID and artifact IDs as well.

### Qualify the candidate on hardware

1. Download both artifacts from the successful candidate run. Check the metadata
   version/commit against that run and verify all 29 file hashes. Verify each
   manifest signature with the repository's trusted `update-public.pem` and
   each archive checksum against its signed manifest before extracting it.
2. Have the hardware operator install those exact bundles on the test OpenWrt
   router and x86_64 VPS using the documented platform installation procedure
   with locally staged verified bundles. Do not use the normal Latest updater
   to test an unpublished candidate. Preserve signature verification throughout.
3. Record target ABI, firmware/OS, bundle hashes and results: installation and
   management access, DNS, VPN and WARP routing, PPPoE, reboot/recovery and
   rollback. Record untested ABIs explicitly. Keep emulation and physical
   testing separate.

Run [Core tests](deploy/core/README.md), including real TUN traffic with 20 LAN
addresses, full-duplex transfers, packet loss, a one-way outage, credential
revocation and server restart. Measure rates and response times on the actual
line separately. Use the temporary `--test-listen` and `--test-mib` modes
with a disposable CA to check the path without changing routing.

Verify a fresh router install, onboarding, signed update, interrupted update
and reboot. Exercise visible memory below and above 81920 kB. Confirm refusal
before package or network changes on incompatible systems. Preserve PPPoE,
firewall ownership, exclusions, DNS and LuCI. Check the actual served panel
files against `web/dist` from the qualified build. Equal version numbers on
pre-release devices do not establish binary identity.

Verify fresh VPS setup, restricted SSH management, guest profiles and renewal,
update and rollback. With explicit operator consent, test [WARP](deploy/server/README.md)
on the VPS. Confirm MASQUE, route and DNS isolation, selected TCP and UDP over
Cloudflare, ordinary VPN and Direct egress, Direct fallback on WARP loss,
reconnection, Core restart and cold boot. A simulated Cloudflare device only
checks the policy. Keep the prior Latest until the hardware tests pass.

### Publish after qualification

Dispatch the same version from the same latest `main` commit with **publish**
explicitly checked. This runs the full build/sign/check pipeline again; it does
**not** promote the earlier run's artifact. The separate publish job downloads
only its own run's immutable signed artifact and waits on the protected `release`
environment. Keep required reviewers enabled: signing approval is not publication
approval. Before approving the publish job, compare version, full commit SHA and
all 29 filename/SHA-256 pairs in this run's metadata with the hardware-qualified
candidate (run ID/attempt naturally differ). The workflow uses the commit time
for OpenSSL and archive entries and sorts TAR members by name. These measures
reduce variation between builds; always compare the actual files.
If any hash differs, qualify this exact new artifact
before approval; if `main` advanced, build and qualify a new candidate. Never
describe another commit or an unchecked rebuild as hardware-tested. This hash
comparison and hardware gate are operator requirements, not automated assertions.

Only the explicit publish job can create the protected tag and publish Latest.
A failed run can be retried when its existing
tag points to the same commit and its release remains a draft. Published
releases are immutable. Signed artifacts are never overwritten; if a full rerun
hits an existing artifact name, dispatch a new run rather than replacing it.

## Checks

Build the embedded UI before Cargo builds or tests. From the repository root:

```sh
(cd web && bun install --frozen-lockfile && bun run check && bun run build && bun test)
cargo fmt --check
cargo test --locked --workspace
cargo clippy --workspace --all-targets --locked -- -D warnings
bash deploy/server/tests/version.sh
bash deploy/server/tests/warp.sh
sh deploy/openwrt/tests/transaction.sh
```

Run the complete [CI workflow](.github/workflows/ci.yml) on disposable Linux
runners. It exercises the [Core test driver](deploy/core/tests/ci.sh), native
OpenWrt UCI helpers, DNS, routing, namespace isolation, lifecycle and rollback.
The [release workflow](.github/workflows/release.yml) additionally checks the
target ABIs under QEMU, verifies package contents, and signs the manifests.
Never use production credentials or enable registration in automated tests.

## Upgrade a router

On an installed 0.6.x router run `gofro-update`. The VPS command is
`/usr/local/sbin/gofro-server-install --update`. `GOFRO_RELEASE_URL` can point
the installers at an isolated mirror of a complete signed release. Preserve
the configured trust anchor, compare manifest targets, and verify recovery
and service health as described in [OpenWrt maintenance](deploy/openwrt/README.md).

Use an isolated LAN or a dedicated test device for fault injection. Verify
native DNS and Direct forwarding on loss of the server, Core and the agent.
Check lease expiry with a hung agent, cached fake addresses, persistent UDP
flows and automatic recovery. Test WARP loss separately while VPN remains up.
Confirm the provider address on Direct, the VPS address on VPN and the
Cloudflare trace on WARP. A reachable panel alone cannot qualify a release.
