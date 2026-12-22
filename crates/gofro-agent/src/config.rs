use std::{
    fs::{self, OpenOptions, Permissions},
    io::Write,
    net::{IpAddr, Ipv4Addr},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

use anyhow::{Context, Result, bail};
use ipnet::Ipv4Net;

use crate::model::{
    ControllerConfig, DomainMatch, IpMatch, ManagedServer, RoutingConfig, RuleRef, ServerProfile,
};

const MAX_RULES: usize = 128;
const MAX_PROFILE_SIZE: usize = 4096;
const ALLOWED_IPS: &str = "0.0.0.0/0";
const KEEPALIVE: u16 = 10;
const MTU: u16 = gofro_relay::TUNNEL_MTU;

pub(crate) fn validate_server(server: &ServerProfile) -> Result<()> {
    validate_saved_server(server)?;
    if server
        .endpoint
        .rsplit_once(':')
        .is_some_and(|(host, _)| host.contains([':', '[', ']']))
    {
        bail!(
            "IPv6 endpoint не поддерживается. Укажите IPv4-адрес или имя сервера с IPv4 в формате host:port."
        );
    }
    Ok(())
}

// Keep persisted legacy profiles readable without admitting new IPv6 endpoints.
fn validate_saved_server(server: &ServerProfile) -> Result<()> {
    validate_server_name(&server.name)?;
    validate_emoji(&server.emoji)?;
    validate_endpoint(&server.endpoint)?;
    if let Some(management) = &server.management {
        validate_management(management)?;
    }
    if let Some(client) = &server.core {
        client.validate()?;
        anyhow::ensure!(
            server.client_private_key.is_none()
                && server
                    .management
                    .as_ref()
                    .is_none_or(|m| client.warp && m.host == client.endpoint.ip().to_string())
                && server.client_tunnel_address.as_ref() == Some(&client.address())
                && server.endpoint == client.endpoint.to_string()
                && server.public_key == core_id(client)?,
            "параметры Gofro Core не совпадают с профилем"
        );
        return Ok(());
    }
    validate_wireguard_key(&server.public_key, "public")?;
    if let Some(address) = &server.client_tunnel_address {
        normalize_tunnel_address(address)?;
    }
    if let Some(private_key) = &server.client_private_key {
        validate_wireguard_key(private_key, "private")?;
    }
    Ok(())
}

pub(crate) fn normalize_server_name(name: &mut String) -> Result<()> {
    *name = name.trim().to_owned();
    validate_server_name(name)
}

fn validate_server_name(name: &str) -> Result<()> {
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        bail!("имя сервера должно содержать от 1 до 60 символов");
    }
    Ok(())
}

fn validate_emoji(emoji: &str) -> Result<()> {
    if emoji.len() > 32 || emoji.chars().any(char::is_control) {
        bail!("некорректный значок сервера");
    }
    Ok(())
}

pub(crate) fn validate_management(management: &ManagedServer) -> Result<()> {
    let host = management.host.parse::<IpAddr>();
    if host.as_ref().is_err()
        || host
            .ok()
            .is_some_and(|host| host.to_string() != management.host)
        || management.port == 0
    {
        bail!("управляемый сервер должен иметь IP-адрес и ненулевой SSH-порт");
    }
    crate::managed::parse_host_key(&management.host_key)?;
    Ok(())
}

fn normalize_tunnel_address(address: &str) -> Result<String> {
    let network = address
        .parse::<Ipv4Net>()
        .context("некорректный Address в WireGuard-профиле")?;
    let octets = network.addr().octets();
    if network.prefix_len() != 32
        || octets[0] != 10
        || octets[1] != 202
        || octets[2] != 0
        || !(2..=254).contains(&octets[3])
    {
        bail!("Gofro поддерживает Address из диапазона 10.202.0.2-10.202.0.254/32");
    }
    Ok(network.to_string())
}

fn validate_wireguard_key(key: &str, kind: &str) -> Result<()> {
    let bytes = key.as_bytes();
    if bytes.len() != 44
        || bytes[43] != b'='
        || !bytes[..43]
            .iter()
            .copied()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
    {
        bail!("некорректный WireGuard {kind} key");
    }
    Ok(())
}

fn validate_endpoint(endpoint: &str) -> Result<()> {
    if endpoint.is_empty() || endpoint.len() > 255 || endpoint.chars().any(char::is_whitespace) {
        bail!("некорректный endpoint");
    }
    let (host, port) = endpoint
        .rsplit_once(':')
        .context("endpoint должен иметь формат host:port")?;
    if host.is_empty() || port.parse::<u16>().ok().filter(|port| *port > 0).is_none() {
        bail!("endpoint должен иметь формат host:port");
    }
    Ok(())
}

// A CA and DNS name identify the server across certificate and address rotations.
// The prefix also prevents collisions with legacy WireGuard public keys.
fn core_id(client: &gofro_core::Client) -> Result<String> {
    use openssl::{base64, sha, x509::X509};

    let ca = X509::from_pem(client.identity.ca.as_bytes()).context("некорректный CA")?;
    let mut hash = sha::Sha256::new();
    hash.update(&ca.to_der()?);
    hash.update(client.server_name.to_ascii_lowercase().as_bytes());
    Ok(format!("core:{}", base64::encode_block(&hash.finish())))
}

fn parse_core(mut name: String, profile: &str) -> Result<ServerProfile> {
    use openssl::{pkey::PKey, x509::X509};

    anyhow::ensure!(
        profile.len() <= gofro_core::MAX_PROFILE,
        "профиль Gofro Core слишком большой"
    );
    // Never echo serde's unexpected input values or PEM data into the API.
    let Ok(gofro_core::Profile::Client(client)) = serde_json::from_str(profile) else {
        bail!("ожидается клиентский JSON-профиль Gofro Core");
    };
    normalize_server_name(&mut name)?;
    client.validate()?;
    let identity = &client.identity;
    let ca = X509::stack_from_pem(identity.ca.as_bytes())?;
    let leaf = X509::stack_from_pem(identity.certificate.as_bytes())?;
    let ([ca], [leaf]) = (ca.as_slice(), leaf.as_slice()) else {
        bail!("ожидается один сертификат клиента и один CA");
    };
    let key = PKey::private_key_from_pem_callback(identity.private_key.as_bytes(), |_| Ok(0))?;
    anyhow::ensure!(
        leaf.public_key()?.public_eq(&key) && leaf.verify(ca.public_key()?.as_ref())?,
        "сертификат, ключ и CA не соответствуют друг другу"
    );
    let server = ServerProfile {
        name,
        emoji: String::new(),
        endpoint: client.endpoint.to_string(),
        public_key: core_id(&client)?,
        client_tunnel_address: Some(client.address()),
        client_private_key: None,
        core: Some(client),
        management: None,
    };
    validate_server(&server)?;
    Ok(server)
}

pub(crate) fn parse_server_profile(name: String, profile: &str) -> Result<ServerProfile> {
    if profile.trim_start().starts_with('{') {
        return parse_core(name, profile);
    }
    if profile.len() > MAX_PROFILE_SIZE {
        bail!("WireGuard-профиль слишком большой");
    }

    let mut section = "";
    let mut private_key = None;
    let mut address = None;
    let mut mtu = None;
    let mut public_key = None;
    let mut allowed_ips = None;
    let mut endpoint = None;
    let mut keepalive = None;

    for raw_line in profile.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = match line {
                "[Interface]" => "interface",
                "[Peer]" => "peer",
                _ => bail!("неподдерживаемая секция WireGuard-профиля: {line}"),
            };
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .context("строка WireGuard-профиля должна иметь формат Key = Value")?;
        let key = key.trim();
        let value = value.trim();
        if value.is_empty() {
            bail!("пустое значение {key} в WireGuard-профиле");
        }
        match (section, key) {
            ("interface", "PrivateKey") => set_profile_value(&mut private_key, value, key)?,
            ("interface", "Address") => set_profile_value(&mut address, value, key)?,
            ("interface", "MTU") => set_profile_value(&mut mtu, value, key)?,
            ("peer", "PublicKey") => set_profile_value(&mut public_key, value, key)?,
            ("peer", "AllowedIPs") => set_profile_value(&mut allowed_ips, value, key)?,
            ("peer", "Endpoint") => set_profile_value(&mut endpoint, value, key)?,
            ("peer", "PersistentKeepalive") => {
                set_profile_value(&mut keepalive, value, key)?;
            }
            ("", _) => bail!("параметр {key} находится вне секции WireGuard-профиля"),
            _ => bail!("неподдерживаемый параметр WireGuard-профиля: {key}"),
        }
    }

    let client_tunnel_address =
        normalize_tunnel_address(&required_profile_value(address, "Address")?)?;
    let allowed_ips = required_profile_value(allowed_ips, "AllowedIPs")?
        .split(',')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(",");
    if allowed_ips != ALLOWED_IPS {
        bail!("Gofro поддерживает AllowedIPs = {ALLOWED_IPS}");
    }
    let persistent_keepalive: u16 = required_profile_value(keepalive, "PersistentKeepalive")?
        .parse()
        .context("PersistentKeepalive должен быть целым числом")?;
    if persistent_keepalive != KEEPALIVE {
        bail!("Gofro поддерживает PersistentKeepalive = {KEEPALIVE}");
    }
    let mtu: u16 = required_profile_value(mtu, "MTU")?
        .parse()
        .context("MTU должен быть целым числом")?;
    if !matches!(mtu, MTU | 1280 | 1360) {
        bail!("Gofro поддерживает MTU = {MTU}, 1280 или 1360");
    }

    let mut server = ServerProfile {
        name,
        emoji: String::new(),
        endpoint: required_profile_value(endpoint, "Endpoint")?,
        public_key: required_profile_value(public_key, "PublicKey")?,
        client_tunnel_address: Some(client_tunnel_address),
        client_private_key: Some(required_profile_value(private_key, "PrivateKey")?),
        core: None,
        management: None,
    };
    normalize_server_name(&mut server.name)?;
    validate_server(&server)?;
    Ok(server)
}

fn set_profile_value(slot: &mut Option<String>, value: &str, key: &str) -> Result<()> {
    if slot.replace(value.to_owned()).is_some() {
        bail!("параметр {key} указан несколько раз");
    }
    Ok(())
}

fn required_profile_value(value: Option<String>, key: &str) -> Result<String> {
    value.with_context(|| format!("в WireGuard-профиле отсутствует {key}"))
}

pub(crate) fn normalize_routing(routing: &mut RoutingConfig) -> Result<()> {
    if routing.domain_rules.len() > MAX_RULES || routing.ip_rules.len() > MAX_RULES {
        bail!("допускается не более {MAX_RULES} правил каждого типа");
    }
    if let Some(order) = &routing.rule_order {
        if order.len() != routing.domain_rules.len() + routing.ip_rules.len() {
            bail!("порядок правил должен содержать каждое правило ровно один раз");
        }
        let mut domains = vec![false; routing.domain_rules.len()];
        let mut ips = vec![false; routing.ip_rules.len()];
        for reference in order {
            let (seen, kind, index) = match *reference {
                RuleRef::Domain { index } => (&mut domains, "domain", index),
                RuleRef::Ip { index } => (&mut ips, "ip", index),
            };
            let Some(slot) = seen.get_mut(index) else {
                bail!("{kind} правило в порядке отсутствует");
            };
            if std::mem::replace(slot, true) {
                bail!("правило в порядке указано несколько раз");
            }
        }
    }
    for rule in &mut routing.domain_rules {
        normalize_rule_name(&mut rule.name)?;
        match &mut rule.matcher {
            DomainMatch::Exact { value } | DomainMatch::Suffix { value } => {
                *value = normalize_domain(value)?;
            }
            DomainMatch::GeoSite { value } => *value = normalize_tag(value)?,
        }
    }
    for rule in &mut routing.ip_rules {
        normalize_rule_name(&mut rule.name)?;
        match &mut rule.matcher {
            IpMatch::Cidr { value } => {
                let network = value
                    .parse::<Ipv4Net>()
                    .context("правило CIDR должно содержать корректную IPv4-сеть")?;
                let fake_dns = Ipv4Net::new(Ipv4Addr::new(198, 18, 0, 0), 15)
                    .expect("the fixed FakeDNS network is valid");
                if network.contains(&fake_dns.network()) || fake_dns.contains(&network.network()) {
                    bail!("диапазон FakeDNS 198.18.0.0/15 зарезервирован");
                }
                *value = network.trunc().to_string();
            }
            IpMatch::GeoIp { value } => *value = normalize_tag(value)?,
        }
    }
    Ok(())
}

fn normalize_rule_name(name: &mut String) -> Result<()> {
    *name = name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        bail!("название правила должно содержать от 1 до 64 символов");
    }
    Ok(())
}

pub(crate) fn normalize_domain(value: &str) -> Result<String> {
    let value = value.trim().trim_end_matches('.').to_lowercase();
    let ascii = idna::domain_to_ascii(&value).context("некорректное доменное имя")?;
    if ascii.is_empty()
        || ascii.len() > 253
        || ascii.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        bail!("некорректное доменное имя");
    }
    Ok(ascii)
}

fn normalize_tag(value: &str) -> Result<String> {
    let value = value.trim().to_ascii_lowercase();
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'!' | b'-' | b'_'))
    {
        bail!("некорректный тег GeoSite/GeoIP");
    }
    Ok(value)
}

pub(crate) fn load(path: &Path) -> Result<ControllerConfig> {
    let contents =
        fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut config: ControllerConfig =
        serde_json::from_str(&contents).with_context(|| format!("invalid {}", path.display()))?;
    for server in &mut config.servers {
        normalize_server_name(&mut server.name)?;
        validate_saved_server(server)?;
    }
    normalize_routing(&mut config.routing)?;
    normalize_exclusions(&mut config.device_exclusions)?;
    Ok(config)
}

// Called under the lifecycle lock, whose parent/ancestor checks protect the namespace.
pub(crate) fn load_committed(path: &Path) -> Result<ControllerConfig> {
    let metadata = fs::symlink_metadata(path)?;
    let parent = fs::symlink_metadata(path.parent().context("configuration has no parent")?)?;
    anyhow::ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.mode() & 0o022 == 0
            && metadata.uid() == parent.uid(),
        "unsafe configuration file"
    );
    load(path)
}

pub(crate) fn normalize_exclusions(macs: &mut Vec<crate::model::MacAddress>) -> Result<()> {
    macs.sort_unstable();
    macs.dedup();
    anyhow::ensure!(
        macs.len() <= 256,
        "at most 256 device exclusions are allowed"
    );
    Ok(())
}

pub(crate) fn sync_committed(path: &Path) -> Result<()> {
    fs::File::open(path)?.sync_all()?;
    fs::File::open(path.parent().context("configuration has no parent")?)?.sync_all()?;
    Ok(())
}

#[derive(Debug)]
pub(crate) struct PublishedSaveError(pub(crate) std::io::Error);
impl std::fmt::Display for PublishedSaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "configuration published but directory sync failed: {}",
            self.0
        )
    }
}
impl std::error::Error for PublishedSaveError {}

#[cfg(test)]
thread_local! { pub(crate) static FAIL_SYNC: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) }; }

#[cfg(test)]
fn check_sync(stage: &str) -> std::io::Result<()> {
    FAIL_SYNC.with(|failure| {
        if failure.get() == Some(stage) {
            failure.set(None);
            return Err(std::io::Error::other("injected sync failure"));
        }
        Ok(())
    })
}

pub(crate) fn save(path: &Path, config: &ControllerConfig) -> Result<()> {
    let temporary = path.with_extension("json.tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)
        .with_context(|| format!("failed to open {}", temporary.display()))?;
    file.set_permissions(Permissions::from_mode(0o600))
        .with_context(|| format!("failed to protect {}", temporary.display()))?;
    file.write_all(&serde_json::to_vec_pretty(config)?)
        .with_context(|| format!("failed to write {}", temporary.display()))?;
    #[cfg(test)]
    check_sync("file")?;
    file.sync_all().context("failed to sync configuration")?;
    drop(file);
    fs::rename(&temporary, path)
        .with_context(|| format!("failed to replace {}", path.display()))?;
    #[cfg(test)]
    check_sync("parent").map_err(PublishedSaveError)?;
    fs::File::open(path.parent().unwrap_or(Path::new(".")))
        .and_then(|parent| parent.sync_all())
        .map_err(PublishedSaveError)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_import_binds_identity_and_keeps_credentials_out_of_status() {
        use crate::{dataplane::VpnEgress, model::ServerStatus};
        use std::process::{Command, Stdio};

        let root = std::env::temp_dir().join(format!("gofro-enroll-{}", std::process::id()));
        for args in [
            vec!["init", "192.0.2.1", "vpn.test"],
            vec!["add", "4", "--warp"],
            vec!["add", "5"],
        ] {
            assert!(
                Command::new("python3")
                    .arg(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../../deploy/core/profiles.py"
                    ))
                    .arg(&root)
                    .args(args)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let read = |file| fs::read_to_string(root.join(file)).unwrap();
        let mut profile: serde_json::Value = serde_json::from_str(&read("client-4.json")).unwrap();
        let friend: serde_json::Value = serde_json::from_str(&read("client-5.json")).unwrap();
        let mut server = parse_server_profile("Home".into(), &profile.to_string()).unwrap();
        assert!(server.public_key.starts_with("core:"));
        let status = serde_json::to_string(&ServerStatus::from(&server)).unwrap();
        assert!(
            !status.contains("private_key")
                && !status.contains("BEGIN")
                && !status.contains("certificate")
        );
        assert!(parse_server_profile("Wrong".into(), &read("server.json")).is_err());
        profile["identity"]["private_key"] = friend["identity"]["private_key"].clone();
        assert!(parse_server_profile("Wrong".into(), &profile.to_string()).is_err());
        server.endpoint = "192.0.2.1:8443".into();
        assert!(validate_server(&server).is_err());
        server.endpoint = "192.0.2.1:443".into();
        let mut config = ControllerConfig {
            vpn_enabled: true,
            active_server_key: Some(server.public_key.clone()),
            servers: vec![server],
            routing: RoutingConfig::default(),
            auto_update_enabled: false,
            device_exclusions: vec![],
        };
        let path = root.join("controller.json");
        save(&path, &config).unwrap();
        assert_eq!(
            VpnEgress::from_config(&load(&path).unwrap()).warp_source,
            Some(Ipv4Addr::new(10, 202, 1, 4))
        );
        config.servers[0].core.as_mut().unwrap().warp = false;
        assert!(VpnEgress::from_config(&config).warp_source.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exclusion_load_deduplicates_and_bounds_unique_macs() {
        let path =
            std::env::temp_dir().join(format!("gofro-exclusions-{}.json", std::process::id()));
        let mut config: ControllerConfig = serde_json::from_str(r#"{"vpn_enabled":false,"active_server_key":null,"servers":[],"routing":{"domain_rules":[],"ip_rules":[],"default_target":"direct"}}"#).unwrap();
        config.device_exclusions = vec!["02:00:00:00:00:01".parse().unwrap(); 300];
        save(&path, &config).unwrap();
        assert_eq!(load(&path).unwrap().device_exclusions.len(), 1);
        config.device_exclusions = (0..256)
            .map(|n| format!("02:00:00:00:00:{n:02x}").parse().unwrap())
            .collect();
        save(&path, &config).unwrap();
        assert_eq!(load(&path).unwrap().device_exclusions.len(), 256);
        config
            .device_exclusions
            .push("02:00:00:00:01:00".parse().unwrap());
        save(&path, &config).unwrap();
        assert!(load(&path).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn committed_config_rejects_symlink_hardlink_and_foreign_writable_file() {
        let directory =
            std::env::temp_dir().join(format!("gofro-committed-config-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("config.json");
        fs::write(
            &path,
            r#"{"vpn_enabled":false,"active_server_key":null,"servers":[]}"#,
        )
        .unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        load_committed(&path).unwrap();
        let alias = directory.join("alias");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        assert!(load_committed(&alias).is_err());
        fs::remove_file(&alias).unwrap();
        fs::hard_link(&path, &alias).unwrap();
        assert!(load_committed(&path).is_err());
        fs::remove_file(&alias).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o622)).unwrap();
        assert!(load_committed(&path).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn validates_server_profile() {
        let server = ServerProfile {
            name: "Primary".into(),
            emoji: String::new(),
            endpoint: "vpn.example.com:8443".into(),
            public_key: "aq2K6tZ6JqYCpNPLseGJPHceMMxxEdkx5AeRm6cEfSE=".into(),
            client_tunnel_address: Some("10.202.0.2/32".into()),
            client_private_key: None,
            core: None,
            management: None,
        };
        assert!(validate_server(&server).is_ok());
        assert!(validate_endpoint("missing-port").is_err());
    }

    #[test]
    fn parses_profile_without_exposing_private_key() {
        let profile = r#"
            [Interface]
            PrivateKey = 4E64fyqMJsXY6YaAp8M3qM7r6Xj6YjAfuPeWbdMvIHE=
            Address = 10.202.0.5/32
            MTU = 1280

            [Peer]
            PublicKey = aq2K6tZ6JqYCpNPLseGJPHceMMxxEdkx5AeRm6cEfSE=
            AllowedIPs = 0.0.0.0/0
            Endpoint = vpn.example.com:8443
            PersistentKeepalive = 10
        "#;
        let server = parse_server_profile("Primary".into(), profile).unwrap();
        for endpoint in [
            "[2606:4700:4700::1111]:8443",
            "2606:4700:4700::1111:8443",
            "[::ffff:1.1.1.1]:8443",
            "[fe80::1%eth0]:8443",
        ] {
            assert!(
                parse_server_profile(
                    "Primary".into(),
                    &profile.replace("vpn.example.com:8443", endpoint)
                )
                .err()
                .unwrap()
                .to_string()
                .contains("IPv4")
            );
        }
        assert!(
            parse_server_profile(
                "Primary".into(),
                &profile.replace("vpn.example.com:8443", "1.1.1.1:8443")
            )
            .is_ok()
        );
        assert_eq!(
            server.client_tunnel_address.as_deref(),
            Some("10.202.0.5/32")
        );
        assert!(server.client_private_key.is_some());
        let status = crate::model::ServerStatus::from(&server);
        let json = serde_json::to_string(&status).unwrap();
        assert!(!json.contains("client_private_key"));
        assert!(!json.contains("4E64fyqMJsXY6YaAp8M3qM7r6Xj6YjAfuPeWbdMvIHE="));
        assert!(
            parse_server_profile("Primary".into(), &format!("{profile}\nDNS = 1.1.1.1")).is_err()
        );
        assert!(
            parse_server_profile(
                "Primary".into(),
                &profile.replace("MTU = 1280", "MTU = 1360")
            )
            .is_ok()
        );
        assert!(
            parse_server_profile(
                "Primary".into(),
                &profile.replace("MTU = 1280", "MTU = 1379")
            )
            .is_ok()
        );
        assert!(
            parse_server_profile(
                "Primary".into(),
                &profile.replace("MTU = 1280", "MTU = 1380")
            )
            .is_err()
        );
        assert!(
            parse_server_profile(
                "Primary".into(),
                &profile.replace("10.202.0.5/32", "10.202.0.1/32")
            )
            .is_err()
        );
    }

    #[test]
    fn saves_private_keys_with_owner_only_permissions() {
        let path = std::env::temp_dir().join(format!("gofro-config-{}.json", std::process::id()));
        let config = ControllerConfig {
            auto_update_enabled: false,
            device_exclusions: vec![],
            vpn_enabled: false,
            active_server_key: None,
            servers: vec![ServerProfile {
                name: "Private".into(),
                emoji: "🛰".into(),
                endpoint: "vpn.example.com:8443".into(),
                public_key: "aq2K6tZ6JqYCpNPLseGJPHceMMxxEdkx5AeRm6cEfSE=".into(),
                client_tunnel_address: Some("10.202.0.2/32".into()),
                client_private_key: Some("4E64fyqMJsXY6YaAp8M3qM7r6Xj6YjAfuPeWbdMvIHE=".into()),
                core: None,
                management: None,
            }],
            routing: RoutingConfig::default(),
        };

        save(&path, &config).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("client_private_key")
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn ignores_legacy_ap_ssid() {
        let config: ControllerConfig = serde_json::from_str(
            r#"{"vpn_enabled":false,"active_server_key":null,"servers":[{"name":"Old","endpoint":"vpn.example.com:8443","public_key":"aq2K6tZ6JqYCpNPLseGJPHceMMxxEdkx5AeRm6cEfSE="}],"ap_ssid":"Old Wi-Fi"}"#,
        )
        .unwrap();
        assert_eq!(config.servers[0].client_tunnel_address, None);
        assert!(config.servers[0].client_private_key.is_none());
        assert!(
            serde_json::to_value(&config)
                .unwrap()
                .get("ap_ssid")
                .is_none()
        );
    }

    #[test]
    fn serializes_emoji_and_accepts_legacy_profiles() {
        let legacy: ServerProfile = serde_json::from_str(
            r#"{"name":" Old ","endpoint":"vpn.example.com:8443","public_key":"aq2K6tZ6JqYCpNPLseGJPHceMMxxEdkx5AeRm6cEfSE="}"#,
        )
        .unwrap();
        assert!(legacy.emoji.is_empty());
        let mut named = legacy.clone();
        normalize_server_name(&mut named.name).unwrap();
        named.emoji = "🛰".into();
        validate_server(&named).unwrap();
        let output = serde_json::to_string(&named).unwrap();
        assert!(output.contains("emoji"));
        assert!(validate_emoji("\n").is_err());
    }

    #[test]
    fn normalizes_routing_rules() {
        let mut routing = RoutingConfig {
            domain_rules: vec![crate::model::DomainRule {
                name: " RU ".into(),
                enabled: true,
                matcher: DomainMatch::Suffix {
                    value: "РФ.".into(),
                },
                target: crate::model::RouteTarget::Direct,
            }],
            ip_rules: vec![crate::model::IpRule {
                name: "LAN".into(),
                enabled: true,
                matcher: IpMatch::Cidr {
                    value: "10.0.0.1/8".into(),
                },
                target: crate::model::RouteTarget::Direct,
            }],
            default_target: crate::model::RouteTarget::Vpn,
            mode: crate::model::RoutingMode::Rules,
            rule_order: None,
        };
        normalize_routing(&mut routing).unwrap();
        assert!(matches!(
            &routing.domain_rules[0].matcher,
            DomainMatch::Suffix { value } if value == "xn--p1ai"
        ));
        assert!(matches!(
            &routing.ip_rules[0].matcher,
            IpMatch::Cidr { value } if value == "10.0.0.0/8"
        ));
        assert_eq!(normalize_tag("GEOLOCATION-!CN").unwrap(), "geolocation-!cn");
    }

    #[test]
    fn routing_names_count_unicode_scalars_and_trim_before_validation() {
        for character in ["a", "я", "\u{1f680}"] {
            let mut name = format!(" \u{85}\u{a0}{}\u{2003}\n", character.repeat(64));
            normalize_rule_name(&mut name).unwrap();
            assert_eq!(name, character.repeat(64));
            assert!(normalize_rule_name(&mut character.repeat(65)).is_err());
        }
        for input in [
            "",
            " \t\n\u{85}\u{a0}\u{2003}",
            "a\0b",
            "a\tb",
            "a\nb",
            "a\u{7f}b",
            "a\u{85}b",
            "a\u{9f}b",
        ] {
            assert!(
                normalize_rule_name(&mut input.to_owned()).is_err(),
                "{input:?}"
            );
        }
        for (input, expected) in [
            (" \tName\n", "Name"),
            ("a\u{a0}b", "a\u{a0}b"),
            ("\u{feff}Name\u{feff}", "\u{feff}Name\u{feff}"),
        ] {
            let mut name = input.to_owned();
            normalize_rule_name(&mut name).unwrap();
            assert_eq!(name, expected);
        }
    }

    #[test]
    fn loads_legacy_ipv6_profiles_without_rewriting_them() {
        let path =
            std::env::temp_dir().join(format!("gofro-config-ipv6-{}.json", std::process::id()));
        let contents = r#"{"vpn_enabled":false,"active_server_key":null,"servers":[{"name":"Legacy","endpoint":"[2606:4700:4700::1111]:8443","public_key":"aq2K6tZ6JqYCpNPLseGJPHceMMxxEdkx5AeRm6cEfSE="}]}"#;
        fs::write(&path, contents).unwrap();
        let config = load(&path).unwrap();
        assert_eq!(config.servers.len(), 1);
        assert_eq!(config.servers[0].endpoint, "[2606:4700:4700::1111]:8443");
        assert!(validate_server(&config.servers[0]).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_incomplete_duplicate_and_out_of_range_rule_order() {
        let mut routing = RoutingConfig {
            rule_order: Some(vec![RuleRef::Domain { index: 0 }]),
            ..RoutingConfig::default()
        };
        assert!(normalize_routing(&mut routing).is_err());
        routing.rule_order = Some(vec![
            RuleRef::Domain { index: 0 },
            RuleRef::Domain { index: 0 },
        ]);
        assert!(normalize_routing(&mut routing).is_err());
        routing.rule_order = Some(vec![RuleRef::Domain { index: 0 }, RuleRef::Ip { index: 1 }]);
        assert!(normalize_routing(&mut routing).is_err());
    }
}
