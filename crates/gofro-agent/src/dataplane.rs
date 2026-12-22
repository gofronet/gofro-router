use std::{
    collections::BTreeSet,
    fmt::Write as _,
    io::Write as _,
    net::Ipv4Addr,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};

use crate::{
    model::{
        ControllerConfig, IpMatch, LanContext, MacAddress, PANEL_VIRTUAL_IP, PanelPorts,
        RouteTarget,
    },
    routing::{LAN_RANGES, RoutingPolicy},
};

pub(crate) const DIRECT_MARK: u32 = 0x10000;
pub(crate) const VPN_MARK: u32 = 0x20000;
pub(crate) const BLOCK_MARK: u32 = 0x30000;
// Keep the VPN bits unchanged: the existing 0x20000/0x30000 policy rule also
// sends 0x60000 to the fail-closed VPN table. The extra bit selects VPS egress.
pub(crate) const WARP_MARK: u32 = 0x60000;
const GOFRO_MARK_MASK: &str = "0x70000";
const KEEP_FOREIGN_MARKS: &str = "0xfff8ffff";
const TABLE: &str = "gofro_routing";
const GUARD_TABLE: &str = "gofro_guard";
const FAKE_TARGET_SETS: [(RouteTarget, &str); 4] = [
    (RouteTarget::Direct, "fake_direct"),
    (RouteTarget::Vpn, "fake_vpn"),
    (RouteTarget::Warp, "fake_warp"),
    (RouteTarget::Block, "fake_block"),
];

#[derive(Clone, Copy, Default)]
pub(crate) struct VpnEgress {
    pub(crate) enabled: bool,
    pub(crate) warp_source: Option<Ipv4Addr>,
    core: bool,
}

impl VpnEgress {
    pub(crate) fn from_config(config: &ControllerConfig) -> Self {
        let selected = config
            .servers
            .iter()
            .find(|server| Some(&server.public_key) == config.active_server_key.as_ref());
        let warp_source = selected
            .filter(|server| {
                server
                    .core
                    .as_ref()
                    .map_or_else(|| server.management.is_some(), |c| c.warp)
            })
            .and_then(|server| server.client_tunnel_address.as_deref())
            .and_then(|address| address.parse::<ipnet::Ipv4Net>().ok())
            .and_then(|network| wireguard_status::warp::source_address(network.addr()));
        Self {
            enabled: config.vpn_enabled,
            warp_source,
            core: selected.is_some_and(|s| s.core.is_some()),
        }
    }

    fn target(self, target: RouteTarget) -> RouteTarget {
        if target == RouteTarget::Warp && self.warp_source.is_none() {
            RouteTarget::Block
        } else {
            effective_target(target, self.enabled)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FakeMapping {
    pub(crate) fake: Ipv4Addr,
    pub(crate) real: Ipv4Addr,
    pub(crate) target: RouteTarget,
}

pub(crate) fn apply(
    lan: &LanContext,
    dns_port: u16,
    egress: VpnEgress,
    policy: &RoutingPolicy,
    mappings: &[FakeMapping],
    panel_ports: PanelPorts,
    exclusions: &[MacAddress],
) -> Result<()> {
    run_nft(&render_with_exclusions(
        lan,
        dns_port,
        egress,
        policy,
        mappings,
        panel_ports,
        exclusions,
    ))
}

pub(crate) fn install_guard(lan: &LanContext, exclusions: &[MacAddress]) -> Result<()> {
    run_nft(&render_guard_with_exclusions(lan, exclusions))
}

#[cfg(test)]
fn render_guard(lan: &LanContext) -> String {
    render_guard_with_exclusions(lan, &[])
}

fn render_guard_with_exclusions(lan: &LanContext, exclusions: &[MacAddress]) -> String {
    let condition = if exclusions.is_empty() {
        ""
    } else {
        "ether saddr != @device_exclusions "
    };
    format!(
        "destroy table inet {GUARD_TABLE}\n\
         add table inet {GUARD_TABLE}\n\
         {}\
         add chain inet {GUARD_TABLE} gofro_guard {{ type filter hook forward priority filter; policy accept; }}\n\
         add rule inet {GUARD_TABLE} gofro_guard iifname \"{}\" oifname != \"{}\" {condition}drop\n",
        render_exclusion_set(GUARD_TABLE, exclusions),
        lan.device,
        lan.device
    )
}

fn render_exclusion_set(table: &str, exclusions: &[MacAddress]) -> String {
    let mut script = format!("add set inet {table} device_exclusions {{ type ether_addr; }}\n");
    if !exclusions.is_empty() {
        let elements = exclusions
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            script,
            "add element inet {table} device_exclusions {{ {elements} }}"
        )
        .unwrap();
    }
    script
}

pub(crate) fn publish_exclusions(lan: &LanContext, exclusions: &[MacAddress]) -> Result<()> {
    run_nft(&render_publish_exclusions(lan, exclusions))
}

fn render_publish_exclusions(lan: &LanContext, exclusions: &[MacAddress]) -> String {
    let mut script = format!("flush set inet {TABLE} device_exclusions\n");
    if !exclusions.is_empty() {
        let elements = exclusions
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            script,
            "add element inet {TABLE} device_exclusions {{ {elements} }}"
        )
        .unwrap();
    }
    script.push_str(&render_guard_with_exclusions(lan, exclusions));
    script
}

fn render_startup(
    lan: &LanContext,
    exclusions: &[MacAddress],
    table_exists: bool,
    has_set: bool,
) -> Result<String> {
    if table_exists && has_set {
        return Ok(render_publish_exclusions(lan, exclusions));
    }
    anyhow::ensure!(
        !table_exists || exclusions.is_empty(),
        "legacy routing table cannot honor saved device exclusions; full routing repair required"
    );
    Ok(render_guard_with_exclusions(lan, exclusions))
}

fn has_exclusion_return(entries: &[serde_json::Value], chain: &str) -> bool {
    entries.iter().any(|entry| {
        let rule = &entry["rule"];
        rule["chain"] == chain
            && rule["expr"].as_array().is_some_and(|expressions| {
                expressions.iter().any(|expr| expr.get("return").is_some())
                    && expressions.iter().any(|expr| {
                        let condition = &expr["match"];
                        condition["left"]["payload"]["protocol"] == "ether"
                            && condition["left"]["payload"]["field"] == "saddr"
                            && condition["right"] == "@device_exclusions"
                            && matches!(condition["op"].as_str(), Some("==" | "in"))
                    })
            })
    })
}

pub(crate) fn synchronize_startup(lan: &LanContext, exclusions: &[MacAddress]) -> Result<()> {
    let result = (|| {
        let output = Command::new("nft")
            .args(["-j", "list", "tables"])
            .output()?;
        anyhow::ensure!(output.status.success(), "failed to inspect nft tables");
        let tables: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let exists = tables["nftables"]
            .as_array()
            .context("invalid nft tables")?
            .iter()
            .any(|entry| entry["table"]["family"] == "inet" && entry["table"]["name"] == TABLE);
        if !exists {
            return run_nft(&render_startup(lan, exclusions, false, false)?);
        }
        let output = Command::new("nft")
            // Startup validates definitions/rules, never set elements. A full
            // dump duplicates every GeoIP range and FakeDNS mapping as JSON.
            .args(["-j", "--terse", "list", "table", "inet", TABLE])
            .output()?;
        anyhow::ensure!(output.status.success(), "failed to inspect routing table");
        let table: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let entries = table["nftables"].as_array().context("invalid nft table")?;
        let has_set = entries.iter().any(|entry| {
            entry["set"]["name"] == "device_exclusions" && entry["set"]["type"] == "ether_addr"
        });
        // Clean service stop removes DNS interception; absence is already native DNS.
        let has_dns_rules = entries
            .iter()
            .any(|entry| entry["rule"]["chain"] == "gofro_dns");
        anyhow::ensure!(
            exclusions.is_empty()
                || (has_exclusion_return(entries, "gofro_mark")
                    && (!has_dns_rules || has_exclusion_return(entries, "gofro_dns"))),
            "routing table lacks device bypass rules; full routing repair required"
        );
        run_nft(&render_startup(lan, exclusions, true, has_set)?)
    })();
    if result.is_err() {
        install_guard(lan, &[])?;
    }
    result
}

pub(crate) fn clear_guard() -> Result<()> {
    run_nft(&format!("destroy table inet {GUARD_TABLE}\n"))
}

pub(crate) fn install_mappings(mappings: &[FakeMapping]) -> Result<()> {
    run_nft(&render_mappings(mappings))
}

fn render_mappings(mappings: &[FakeMapping]) -> String {
    let mut script = String::new();
    append_mappings(&mut script, mappings);
    script
}

fn append_list(script: &mut String, items: impl IntoIterator<Item = impl std::fmt::Display>) {
    for (index, item) in items.into_iter().enumerate() {
        if index != 0 {
            script.push_str(", ");
        }
        write!(script, "{item}").unwrap();
    }
}

fn append_networks(script: &mut String, networks: &[ipnet::Ipv4Net]) {
    let mut networks = networks.iter().peekable();
    let mut first = true;
    while let Some(network) = networks.next() {
        let start = network.network();
        let mut end = network.broadcast();
        while let Some(next) = networks.peek() {
            if u32::from(next.network()) > u32::from(end).saturating_add(1) {
                break;
            }
            end = end.max(next.broadcast());
            networks.next();
        }
        if !first {
            script.push_str(", ");
        }
        first = false;
        if start == end {
            write!(script, "{start}").unwrap();
        } else {
            write!(script, "{start}-{end}").unwrap();
        }
    }
}

fn append_mappings(script: &mut String, mappings: &[FakeMapping]) {
    if mappings.is_empty() {
        return;
    }
    write!(script, "add element inet {TABLE} fake_to_real {{ ").unwrap();
    for (index, mapping) in mappings.iter().enumerate() {
        if index != 0 {
            script.push_str(", ");
        }
        write!(script, "{} : {}", mapping.fake, mapping.real).unwrap();
    }
    script.push_str(" }\n");
    append_target_elements(script, mappings, "add");
}

fn append_target_elements(script: &mut String, mappings: &[FakeMapping], operation: &str) {
    for (target, set) in FAKE_TARGET_SETS {
        let mut keys = mappings
            .iter()
            .filter(|mapping| mapping.target == target)
            .map(|mapping| mapping.fake)
            .peekable();
        if keys.peek().is_some() {
            write!(script, "{operation} element inet {TABLE} {set} {{ ").unwrap();
            append_list(script, keys);
            script.push_str(" }\n");
        }
    }
}

pub(crate) fn remove_mappings(mappings: &[FakeMapping]) -> Result<()> {
    if mappings.is_empty() {
        return Ok(());
    }
    let mut script = format!("delete element inet {TABLE} fake_to_real {{ ");
    append_list(&mut script, mappings.iter().map(|mapping| mapping.fake));
    script.push_str(" }\n");
    append_target_elements(&mut script, mappings, "delete");
    run_nft(&script)
}

pub(crate) fn is_installed() -> bool {
    table_exists()
}

fn table_exists() -> bool {
    Command::new("nft")
        .args(["--terse", "list", "table", "inet", TABLE])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
fn render(
    lan: &LanContext,
    dns_port: u16,
    vpn_enabled: bool,
    policy: &RoutingPolicy,
    mappings: &[FakeMapping],
    panel_ports: PanelPorts,
) -> String {
    render_with_exclusions(
        lan,
        dns_port,
        VpnEgress {
            enabled: vpn_enabled,
            warp_source: None,
            core: false,
        },
        policy,
        mappings,
        panel_ports,
        &[],
    )
}

fn render_with_exclusions(
    lan: &LanContext,
    dns_port: u16,
    egress: VpnEgress,
    policy: &RoutingPolicy,
    mappings: &[FakeMapping],
    panel_ports: PanelPorts,
    exclusions: &[MacAddress],
) -> String {
    let port_set = |ports: &[u16]| {
        ports
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let http_ports = port_set(&[80, 8081, panel_ports.http]);
    let https_ports = port_set(&[443, 8443, panel_ports.https]);
    let allowed_ports = port_set(&[80, 443, 8081, 8443, panel_ports.http, panel_ports.https]);
    let mut script = String::new();
    writeln!(script, "destroy table inet {TABLE}").unwrap();
    writeln!(script, "add table inet {TABLE}").unwrap();
    script.push_str(&render_exclusion_set(TABLE, exclusions));
    writeln!(
        script,
        "add map inet {TABLE} fake_to_real {{ type ipv4_addr : ipv4_addr; }}"
    )
    .unwrap();
    for (_, set) in FAKE_TARGET_SETS {
        writeln!(script, "add set inet {TABLE} {set} {{ type ipv4_addr; }}").unwrap();
    }
    append_mappings(&mut script, mappings);

    for index in policy.ip_rule_indices() {
        let rule = &policy.config().ip_rules[index];
        if !rule.enabled {
            continue;
        }
        if let IpMatch::GeoIp { value } = &rule.matcher {
            let networks = policy.geodata().ip_networks(value);
            writeln!(
                script,
                "add set inet {TABLE} ip_rule_{index} {{ type ipv4_addr; flags interval; auto-merge; }}"
            )
            .unwrap();
            if !networks.is_empty() {
                write!(script, "add element inet {TABLE} ip_rule_{index} {{ ").unwrap();
                append_networks(&mut script, networks);
                script.push_str(" }\n");
            }
        }
    }

    writeln!(
        script,
        "add chain inet {TABLE} gofro_mark {{ type filter hook prerouting priority mangle; policy accept; }}"
    )
    .unwrap();
    // The VIP is only a LAN TCP panel endpoint, including before DNS redirect.
    for condition in [
        format!("iifname != \"{}\"", lan.device),
        "meta l4proto != tcp".to_owned(),
        format!("tcp dport != {{ {allowed_ports} }}"),
    ] {
        writeln!(
            script,
            "add rule inet {TABLE} gofro_mark ip daddr {PANEL_VIRTUAL_IP} {condition} drop"
        )
        .unwrap();
    }
    // DNS ownership is conntrack-only; all other foreign mark bits are preserved.
    for protocol in ["udp", "tcp"] {
        writeln!(script, "add rule inet {TABLE} gofro_mark iifname \"{}\" ct direction original {protocol} dport 53 ct mark set ct mark | 0x40000000", lan.device).unwrap();
    }
    writeln!(script, "add rule inet {TABLE} gofro_mark iifname \"{}\" ether saddr @device_exclusions meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {DIRECT_MARK} ct mark set (ct mark & {KEEP_FOREIGN_MARKS}) | {DIRECT_MARK} return", lan.device).unwrap();
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" ct direction reply meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {DIRECT_MARK}",
        lan.device,
    )
    .unwrap();
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" ct direction reply ct mark set (ct mark & {KEEP_FOREIGN_MARKS}) | {DIRECT_MARK}",
        lan.device,
    )
    .unwrap();
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" ct direction reply return",
        lan.device
    )
    .unwrap();
    // Re-evaluate established original-direction packets after every policy change.
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" meta mark set meta mark & {KEEP_FOREIGN_MARKS}",
        lan.device,
    )
    .unwrap();
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" ip daddr {PANEL_VIRTUAL_IP} meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {DIRECT_MARK}",
        lan.device,
    )
    .unwrap();
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" fib daddr type local meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {DIRECT_MARK}",
        lan.device,
    )
    .unwrap();
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" ip daddr {} meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {DIRECT_MARK}",
        lan.device, lan.subnet,
    )
    .unwrap();
    // Sets retain policy intent; only the rule's constant mark changes when VPN is off.
    for (target, set) in FAKE_TARGET_SETS {
        let mark = target_mark(egress.target(target));
        writeln!(
            script,
            "add rule inet {TABLE} gofro_mark iifname \"{}\" meta mark & {GOFRO_MARK_MASK} == 0 ip daddr @{set} meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {mark}",
            lan.device,
        )
        .unwrap();
    }
    writeln!(
        script,
            "add rule inet {TABLE} gofro_mark iifname \"{}\" meta mark & {GOFRO_MARK_MASK} == 0 ip daddr {{ {} }} meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {DIRECT_MARK}",
            lan.device,
        LAN_RANGES.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
    )
    .unwrap();
    for index in policy.ip_rule_indices() {
        let rule = &policy.config().ip_rules[index];
        if !rule.enabled {
            continue;
        }
        let destination = match &rule.matcher {
            IpMatch::Cidr { value } => value.clone(),
            IpMatch::GeoIp { .. } => format!("@ip_rule_{index}"),
        };
        let mark = target_mark(egress.target(rule.target));
        writeln!(
            script,
            "add rule inet {TABLE} gofro_mark iifname \"{}\" meta mark & {GOFRO_MARK_MASK} == 0 ip daddr {destination} meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {mark}",
            lan.device,
        )
        .unwrap();
    }
    let fallback = policy.effective_fallback();
    let default_mark = target_mark(egress.target(fallback));
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" meta mark & {GOFRO_MARK_MASK} == 0 meta mark set (meta mark & {KEEP_FOREIGN_MARKS}) | {default_mark}",
        lan.device,
    )
    .unwrap();
    for mark in [DIRECT_MARK, VPN_MARK, WARP_MARK, BLOCK_MARK] {
        writeln!(
            script,
            "add rule inet {TABLE} gofro_mark iifname \"{}\" meta mark & {GOFRO_MARK_MASK} == {mark} ct mark set (ct mark & {KEEP_FOREIGN_MARKS}) | {mark}",
            lan.device,
        )
        .unwrap();
    }
    writeln!(
        script,
        "add rule inet {TABLE} gofro_mark iifname \"{}\" meta mark & {GOFRO_MARK_MASK} == {BLOCK_MARK} drop",
        lan.device,
    )
    .unwrap();
    writeln!(
        script,
        "add chain inet {TABLE} gofro_dnat {{ type nat hook prerouting priority dstnat; policy accept; }}"
    )
    .unwrap();
    for (ports, destination) in [
        (http_ports, panel_ports.http),
        (https_ports, panel_ports.https),
    ] {
        writeln!(
            script,
            "add rule inet {TABLE} gofro_dnat iifname \"{}\" ip daddr {PANEL_VIRTUAL_IP} tcp dport {{ {ports} }} dnat ip to {}:{destination}",
            lan.device, lan.address,
        )
        .unwrap();
    }
    writeln!(
        script,
        "add rule inet {TABLE} gofro_dnat iifname \"{}\" dnat ip to ip daddr map @fake_to_real",
        lan.device,
    )
    .unwrap();
    writeln!(
        script,
        "add chain inet {TABLE} gofro_dns {{ type nat hook prerouting priority -101; policy accept; }}"
    )
    .unwrap();
    writeln!(
        script,
        "add rule inet {TABLE} gofro_dns iifname \"{}\" ether saddr @device_exclusions return\nadd rule inet {TABLE} gofro_dns iifname \"{}\" udp dport 53 redirect to :{dns_port}",
        lan.device,
        lan.device,
    )
    .unwrap();
    writeln!(
        script,
        "add rule inet {TABLE} gofro_dns iifname \"{}\" tcp dport 53 redirect to :{dns_port}",
        lan.device,
    )
    .unwrap();
    if egress.enabled {
        // fw4's ingress rt-mtu clamp follows the LAN route rather than the
        // tunnel. Bambu and other clients must not send oversized TCP segments.
        let mss = if egress.core {
            gofro_core::MAX_MTU - 40
        } else {
            gofro_relay::TCP_MSS
        };
        writeln!(
            script,
            "add chain inet {TABLE} gofro_mss {{ type filter hook forward priority -149; policy accept; }}"
        )
        .unwrap();
        for (incoming, outgoing) in [(lan.device.as_str(), "gt0"), ("gt0", lan.device.as_str())] {
            let syn = format!(
                "add rule inet {TABLE} gofro_mss meta nfproto ipv4 iifname \"{incoming}\" oifname \"{outgoing}\" tcp flags & (syn | rst) == syn"
            );
            // Only WARP goes through a second, smaller tunnel on the VPS.
            // The conntrack mark survives DNAT and is shared by SYN and SYN-ACK.
            if egress.core && egress.warp_source.is_some() {
                let cap = gofro_relay::TCP_MSS;
                writeln!(
                    script,
                    "{syn} ct mark & {GOFRO_MARK_MASK} == {WARP_MARK} tcp option maxseg size > {cap} tcp option maxseg size set {cap}"
                )
                .unwrap();
            }
            writeln!(
                script,
                "{syn} tcp option maxseg size > {mss} tcp option maxseg size set {mss}"
            )
            .unwrap();
        }
    }
    if egress.enabled || policy.uses_warp() {
        writeln!(
            script,
            "add chain inet {TABLE} gofro_ipv6 {{ type filter hook forward priority filter; policy accept; }}"
        )
        .unwrap();
        writeln!(
            script,
            "add rule inet {TABLE} gofro_ipv6 iifname \"{}\" ether saddr != @device_exclusions meta nfproto ipv6 reject with icmpv6 type admin-prohibited",
            lan.device,
        )
        .unwrap();
    }
    // This SNAT runs before fw4 masquerading. Never reuse an established
    // non-WARP NAT binding when a rule changes to WARP (or the reverse).
    writeln!(script, "add chain inet {TABLE} gofro_warp_guard {{ type filter hook forward priority -150; policy accept; }}").unwrap();
    writeln!(script, "add rule inet {TABLE} gofro_warp_guard iifname \"{}\" ct direction original ct reply ip daddr {} meta mark & {GOFRO_MARK_MASK} != {WARP_MARK} drop", lan.device, wireguard_status::warp::SOURCE_SUBNET).unwrap();
    if let Some(source) = egress.warp_source.filter(|_| egress.enabled) {
        writeln!(script, "add rule inet {TABLE} gofro_warp_guard iifname \"{}\" meta mark & {GOFRO_MARK_MASK} == {WARP_MARK} oifname != \"gt0\" drop", lan.device).unwrap();
        writeln!(script, "add rule inet {TABLE} gofro_warp_guard iifname \"{}\" meta mark & {GOFRO_MARK_MASK} == {WARP_MARK} ct status confirmed ct reply ip daddr != {source} drop", lan.device).unwrap();
        writeln!(script, "add chain inet {TABLE} gofro_warp_snat {{ type nat hook postrouting priority 99; policy accept; }}").unwrap();
        writeln!(script, "add rule inet {TABLE} gofro_warp_snat iifname \"{}\" oifname \"gt0\" meta mark & {GOFRO_MARK_MASK} == {WARP_MARK} snat ip to {source}", lan.device).unwrap();
        // FakeDNS originates on the router, so the LAN-ingress SNAT rule above
        // cannot give its WARP lookups the source alias required by the VPS.
        writeln!(script, "add rule inet {TABLE} gofro_warp_snat oifname \"gt0\" meta nfproto ipv4 meta l4proto {{ tcp, udp }} th dport 53 meta mark & {GOFRO_MARK_MASK} == {WARP_MARK} snat ip to {source}").unwrap();
    }
    append_dns_egress_guard(&mut script, egress.warp_source.filter(|_| egress.enabled));
    script
}

fn append_dns_egress_guard(script: &mut String, warp_source: Option<Ipv4Addr>) {
    // SO_MARK chooses the DNS path before connect(). Guard OUTPUT as well as
    // FORWARD: missing policy routes or a missing WARP alias must never turn a
    // protected router-originated lookup into ordinary VPN or WAN traffic.
    writeln!(script, "add chain inet {TABLE} gofro_dns_egress {{ type filter hook output priority filter; policy accept; }}").unwrap();
    let dns = "meta nfproto ipv4 meta l4proto { tcp, udp } th dport 53";
    for mark in [VPN_MARK, WARP_MARK] {
        writeln!(script, "add rule inet {TABLE} gofro_dns_egress {dns} meta mark & {GOFRO_MARK_MASK} == {mark} ct mark set (ct mark & {KEEP_FOREIGN_MARKS}) | {mark}").unwrap();
        writeln!(script, "add rule inet {TABLE} gofro_dns_egress {dns} meta mark & {GOFRO_MARK_MASK} == {mark} oifname != \"gt0\" drop").unwrap();
    }
    writeln!(script, "add rule inet {TABLE} gofro_dns_egress {dns} ct reply ip daddr {} meta mark & {GOFRO_MARK_MASK} != {WARP_MARK} drop", wireguard_status::warp::SOURCE_SUBNET).unwrap();
    if let Some(source) = warp_source {
        writeln!(script, "add rule inet {TABLE} gofro_dns_egress {dns} meta mark & {GOFRO_MARK_MASK} == {WARP_MARK} ct status confirmed ct reply ip daddr != {source} drop").unwrap();
    } else {
        writeln!(script, "add rule inet {TABLE} gofro_dns_egress {dns} meta mark & {GOFRO_MARK_MASK} == {WARP_MARK} drop").unwrap();
    }
}

pub(crate) fn effective_target(target: RouteTarget, vpn_enabled: bool) -> RouteTarget {
    match target {
        RouteTarget::Vpn if !vpn_enabled => RouteTarget::Direct,
        RouteTarget::Warp if !vpn_enabled => RouteTarget::Block,
        target => target,
    }
}

pub(crate) fn target_mark(target: RouteTarget) -> u32 {
    match target {
        RouteTarget::Direct => DIRECT_MARK,
        RouteTarget::Vpn => VPN_MARK,
        RouteTarget::Warp => WARP_MARK,
        RouteTarget::Block => BLOCK_MARK,
    }
}

fn run_nft(script: &str) -> Result<()> {
    if script.is_empty() {
        return Ok(());
    }
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to start nft")?;
    child
        .stdin
        .take()
        .context("failed to open nft stdin")?
        .write_all(script.as_bytes())
        .context("failed to write nft transaction")?;
    let output = child.wait_with_output().context("failed to wait for nft")?;
    if !output.status.success() {
        bail!(
            "nft transaction failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
