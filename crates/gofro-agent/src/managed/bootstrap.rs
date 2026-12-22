use std::fs;

use anyhow::{Context, Result, anyhow, bail};

use super::{
    pins::{pin_host, preserve_host_pins},
    ssh::{
        key_ssh, known_hosts, management_key, password_ssh, probe, ssh_keygen, validate_password,
        validate_target,
    },
};
use crate::{
    AppState,
    config::{normalize_server_name, parse_server_profile},
    controller,
    model::{BootstrapStage, ManagedServer},
};

const SERVER_INSTALLER: &str = include_str!("../../../../deploy/server/gofro-server-install");

pub(crate) fn bootstrap(
    state: &AppState,
    mut name: String,
    host: String,
    port: u16,
    password: String,
    core_server_name: String,
    progress: &mut dyn FnMut(BootstrapStage),
) -> Result<()> {
    progress(BootstrapStage::Waiting);
    let _operation = state
        .managed_operations
        .try_lock()
        .map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => anyhow!(
                "A managed VPS operation is already running. This request was not queued; check its outcome before retrying."
            ),
            std::sync::TryLockError::Poisoned(_) => anyhow!("managed operation lock poisoned"),
        })?;
    validate_password(&password)?;
    normalize_server_name(&mut name)?;
    validate_target(&host, port)?;
    gofro_core::validate_dns_name(&core_server_name)?;
    crate::resources::require_core_memory()?;
    progress(BootstrapStage::HostKey);
    let config = state
        .config
        .lock()
        .map_err(|_| anyhow!("configuration lock poisoned"))?;
    preserve_host_pins(&state.management_dir, &config)?;
    if config.servers.iter().any(|server| {
        server
            .management
            .as_ref()
            .is_some_and(|managed| managed.host == host && managed.port == port)
    }) {
        bail!("управляемый сервер с этим host уже существует");
    }
    drop(config);
    let fresh = probe(host.clone(), port)?;
    let host_key = fresh.host_key;
    {
        let config = state
            .config
            .lock()
            .map_err(|_| anyhow!("configuration lock poisoned"))?;
        preserve_host_pins(&state.management_dir, &config)?;
        pin_host(&state.management_dir, &host, port, &host_key)?;
    }
    let private_key = management_key(&state.management_dir)?;
    let public_key = ssh_keygen(&[
        "-y",
        "-f",
        private_key
            .to_str()
            .context("invalid management key path")?,
    ])?;
    let known_hosts = known_hosts(&state.management_dir, &host, port, &host_key)?;
    let remote = {
        let key = public_key
            .split_whitespace()
            .nth(1)
            .context("invalid SSH key")?;
        let owner = openssl::sha::sha256(key.as_bytes())
            .map(|b| format!("{b:02x}"))
            .concat();
        let authorized = format!(
            "restrict,command=\"/usr/bin/python3 -I /opt/gofro-core/current/managed.py {owner}\" {}",
            public_key.trim()
        );
        core_bootstrap_script(&authorized, &host, &core_server_name)
    };
    progress(BootstrapStage::Connect);
    let result = password_ssh(&host, port, &known_hosts, &password, &remote, progress);
    let _ = fs::remove_file(&known_hosts);
    result?;

    let capabilities = key_ssh(
        &host,
        port,
        &private_key,
        &state.management_dir,
        &host_key,
        "capabilities",
        None,
    )?;
    let dns = core_server_name;
    let caps: serde_json::Value = serde_json::from_str(&capabilities)
        .map_err(|_| anyhow!("некорректный ответ Gofro Core"))?;
    if caps["core_protocol"] != 2 {
        bail!("обновите серверный пакет Gofro Core");
    }
    progress(BootstrapStage::Profile);
    // The restricted command returns the same owner identity on retries.
    // Local save/probe failures never revoke another router's certificate.
    let profile = key_ssh(
        &host,
        port,
        &private_key,
        &state.management_dir,
        &host_key,
        "create-router-profile",
        None,
    )?;
    let mut server = parse_server_profile(name, &profile)
        .map_err(|_| anyhow!("VPS вернул некорректный профиль Gofro Core"))?;
    let client = &server.core;
    if !client.warp || client.server_name != dns || server.endpoint != format!("{host}:443") {
        bail!("параметры владельца Gofro Core не соответствуют выбранному VPS");
    }
    {
        let _apply = crate::network::lock_apply(state)?;
        crate::network::probe_core(client)?;
    }
    progress(BootstrapStage::Save);
    server.management = Some(ManagedServer {
        host,
        port,
        host_key,
    });
    controller::add_server(state, server)
}
fn core_bootstrap_script(authorized: &str, host: &str, dns: &str) -> String {
    format!(
        r#"set -eu
printf 'GOFRO_STAGE inspect\n'
[ ! -e /etc/gofro/version ] || exit 42
if [ ! -s /opt/gofro-core/current/managed.py ]; then
  [ ! -e /opt/gofro-core/current ] || exit 42
  printf 'GOFRO_STAGE install\n'
  installer=$(mktemp /tmp/gofro-core-install.XXXXXX)
  trap 'rm -f "$installer"' EXIT
  printf %s {} > "$installer"
  bash "$installer" {} {} >&2 || exit 43
fi
jq -e --arg host {} --arg dns {} '.endpoint == $host and .server_name == $dns' /opt/gofro-core/managed/endpoint.json >/dev/null || exit 42
systemctl is-active --quiet gofro-core.service || exit 43
printf 'GOFRO_STAGE authorize\n'
install -d -m 700 /root/.ssh
touch /root/.ssh/authorized_keys
chmod 600 /root/.ssh/authorized_keys
grep -qxF {} /root/.ssh/authorized_keys || printf '\n%s\n' {} >> /root/.ssh/authorized_keys
"#,
        shell_quote(SERVER_INSTALLER),
        shell_quote(host),
        shell_quote(dns),
        shell_quote(&format!("{host}:443")),
        shell_quote(dns),
        shell_quote(authorized),
        shell_quote(authorized)
    )
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fixture, fake_ssh};
    use super::*;
    use std::{process::Command, sync::mpsc, thread, time::Duration};

    #[test]
    fn bootstrap_rejects_busy_without_queuing_or_advancing_past_waiting() {
        let fixture = Fixture::new();
        let state = fixture.state.clone();
        let lock = fixture.state.managed_operations.lock().unwrap();
        let (sender, receiver) = mpsc::channel();
        let task = thread::spawn(move || {
            let mut stages = Vec::new();
            let result = bootstrap(
                &state,
                "VPS".into(),
                "1.1.1.1".into(),
                22,
                String::new(),
                "vpn.test".into(),
                &mut |stage| stages.push(stage),
            );
            let _ = sender.send((result, stages));
        });
        let result = receiver.recv_timeout(Duration::from_secs(30));
        drop(lock);
        task.join().unwrap();
        let (result, stages) = result.expect("bootstrap waited for the busy lock");
        assert!(result.unwrap_err().to_string().contains("not queued"));
        assert_eq!(stages, [BootstrapStage::Waiting]);
        assert!(!fixture.state.management_dir.exists());
    }

    #[test]
    fn core_bootstrap_is_idempotent_and_refuses_other_endpoints_and_legacy_servers() {
        let fixture = Fixture::new();
        let root = &fixture.root;
        for dir in ["etc/gofro", "opt/gofro-core", "tmp", "root", "bin"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fake_ssh(
            &root.join("bin"),
            "systemctl",
            "#!/bin/sh\n[ \"$*\" = 'is-active --quiet gofro-core.service' ]\n",
        );
        let installer = r#"set -eu
[ "$*" = '192.0.2.1 vpn.test' ]
cd "$FIXTURE/opt/gofro-core"
mkdir current managed
echo ready >current/managed.py
echo '{"endpoint":"192.0.2.1:443","server_name":"vpn.test"}' >managed/endpoint.json
echo install >> "$FIXTURE/installs""#;
        let run = |name| {
            let script = core_bootstrap_script("restricted owner key", "192.0.2.1", name)
                .replace(&shell_quote(SERVER_INSTALLER), &shell_quote(installer))
                .replace("/opt/gofro-core/", "\"$FIXTURE\"/opt/gofro-core/")
                .replace("/etc/", "\"$FIXTURE\"/etc/")
                .replace("/root/", "\"$FIXTURE\"/root/")
                .replace("/tmp/gofro", "\"$FIXTURE\"/tmp/gofro");
            Command::new("bash")
                .args(["-c", &script])
                .env("FIXTURE", root)
                .env(
                    "PATH",
                    format!(
                        "{}:{}",
                        root.join("bin").display(),
                        std::env::var("PATH").unwrap()
                    ),
                )
                .output()
                .unwrap()
                .status
                .code()
        };
        let marker = root.join("etc/gofro/version");
        fs::write(&marker, "0.5.28\n").unwrap();
        assert_eq!(run("vpn.test"), Some(42));
        assert!(!root.join("installs").exists());
        fs::remove_file(marker).unwrap();
        assert_eq!(run("vpn.test"), Some(0));
        assert_eq!(run("vpn.test"), Some(0));
        assert_eq!(run("other.test"), Some(42));
        assert_eq!(
            fs::read_to_string(root.join("installs")).unwrap(),
            "install\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("root/.ssh/authorized_keys"))
                .unwrap()
                .trim(),
            "restricted owner key"
        );
    }

    #[test]
    fn quotes_shell_data_without_leaving_single_quotes() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}
