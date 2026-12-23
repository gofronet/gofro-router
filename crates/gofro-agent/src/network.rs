use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};

use crate::{AppState, config::validate_server, model::ServerProfile};

const SERVICE_COMMAND: &str = "/usr/libexec/gofro/service";
const CORE_DIR: &str = "/tmp/gofro-core";
const CORE_PROFILE: &str = "/tmp/gofro-core/client.json";
const CORE_STATUS: &str = "/tmp/gofro-core/status.json";
const CORE_SERVICE: &str = "gofro-core";

pub(crate) fn lock_apply(state: &AppState) -> Result<File> {
    lock_apply_path(&state.config_path)
}

pub(crate) fn lock_apply_path(config_path: &Path) -> Result<File> {
    let parent = config_path
        .parent()
        .context("configuration path has no parent")?;
    let directory =
        fs::symlink_metadata(parent).context("failed to inspect apply lock directory")?;
    if !directory.is_dir() || directory.mode() & 0o022 != 0 {
        bail!("unsafe apply lock directory");
    }
    // Production namespace is root-owned and not writable by other users. This
    // makes checking the existing leaf before opening safe from symlink swaps.
    // Unit fixtures instead live in the unprivileged test user's temporary tree.
    #[cfg(not(test))]
    for ancestor in parent.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            bail!("unsafe apply lock ancestor: {}", ancestor.display());
        }
    }
    let path = parent.join("apply.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).mode(0o600);
    let file = match options.create_new(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(&path)?;
            if !metadata.is_file()
                || metadata.nlink() != 1
                || metadata.mode() & 0o7777 != 0o600
                || metadata.uid() != directory.uid()
            {
                bail!("unsafe apply lock file: {}", path.display());
            }
            options.create_new(false).open(&path)?
        }
        Err(error) => return Err(error).context("failed to create apply lock"),
    };
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("network lifecycle operation is in progress"),
        Err(TryLockError::Error(error)) => Err(error).context("failed to acquire apply lock"),
    }
}

pub(crate) fn cleanup_dns_flows(state: &AppState) -> Result<()> {
    cleanup_dns_flows_on(&state.lan.device, state.dns_listen.port())
}

pub(crate) fn retire_tunnel_flows(warp_only: bool) -> Result<()> {
    run(Command::new("/usr/libexec/gofro/dns-flows")
        .args(["retire", if warp_only { "warp" } else { "vpn" }]))?;
    Ok(())
}

pub(crate) fn cleanup_dns_flows_on(lan_device: &str, dns_port: u16) -> Result<()> {
    cleanup_dns_flows_with(
        Path::new("/usr/libexec/gofro/dns-flows"),
        lan_device,
        dns_port,
    )
}

fn cleanup_dns_flows_with(command: &Path, lan_device: &str, dns_port: u16) -> Result<()> {
    run(Command::new(command).args(["cleanup", lan_device, &dns_port.to_string()]))?;
    Ok(())
}

#[cfg(test)]
fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn restore_file(path: &Path, contents: Option<&[u8]>) -> Result<()> {
    if let Some(contents) = contents {
        let temporary = path.with_extension("restore.tmp");
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)
            .with_context(|| format!("failed to open {}", temporary.display()))?;
        file.write_all(contents)
            .with_context(|| format!("failed to write {}", temporary.display()))?;
        drop(file);
        fs::rename(&temporary, path)
            .with_context(|| format!("failed to replace {}", path.display()))?;
    } else {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("failed to remove {}", path.display()));
            }
        }
    }
    Ok(())
}

fn run(command: &mut Command) -> Result<String> {
    let description = format!("{command:?}");
    let output = command
        .output()
        .with_context(|| format!("failed to run {description}"))?;
    if !output.status.success() {
        bail!(
            "{description} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).context("command returned non-UTF-8 output")
}

pub(crate) fn stop_tunnel(interface: &str) -> Result<()> {
    if core_configured()? {
        return stop_core();
    }
    anyhow::ensure!(!service_active(interface)?, "unexpected gt0 interface");
    Ok(())
}
pub(crate) fn service_active(interface: &str) -> Result<bool> {
    Ok(Command::new("ip")
        .args(["link", "show", "dev", interface])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("failed to query tunnel interface")?
        .success())
}

pub(crate) fn start_and_select(state: &AppState, server: &ServerProfile) -> Result<()> {
    validate_server(server)?;
    start_core(&state.interface, &server.core)
}

// procd may restart a crashed process, but only the controller under the
// apply lock may select a profile. No extra copy on OpenWrt flash.
fn core_configured() -> Result<bool> {
    if !Path::new(CORE_DIR).try_exists()? {
        return Ok(false);
    }
    let meta = fs::symlink_metadata(CORE_DIR)?;
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o777 == 0o700,
        "unsafe Gofro Core runtime directory"
    );
    Ok(Path::new(CORE_PROFILE).try_exists()?)
}

fn stop_core() -> Result<()> {
    run(Command::new(SERVICE_COMMAND).args(["stop", CORE_SERVICE]))?;
    // procd may acknowledge termination while the process still owns gt0.
    wait_for(|| Ok(!service_active("gt0")?), "Gofro Core shutdown")?;
    restore_file(Path::new(CORE_PROFILE), None)?;
    restore_file(Path::new(CORE_STATUS), None)
}

fn prepare_core_dir() -> Result<bool> {
    if !Path::new(CORE_DIR).try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(CORE_DIR)?;
    }
    core_configured()
}

pub(crate) fn probe_core(client: &gofro_core::Client) -> Result<()> {
    crate::resources::require_core_memory()?;
    prepare_core_dir()?;
    let path = Path::new(CORE_DIR).join("probe.json");
    let profile = serde_json::to_vec(&gofro_core::Profile::Client(client.clone()))?;
    restore_file(&path, Some(&profile))?;
    let result = run(Command::new("/usr/bin/gofro-core")
        .args(["--probe", "--config"])
        .arg(&path));
    fs::remove_file(path)?;
    result.context("не удалось подтвердить подключение к Gofro Core")?;
    Ok(())
}

fn start_core(interface: &str, client: &gofro_core::Client) -> Result<()> {
    anyhow::ensure!(interface == "gt0", "Gofro Core requires gt0");
    let configured = prepare_core_dir()?;
    let profile = serde_json::to_vec(&gofro_core::Profile::Client(client.clone()))?;
    if configured
        && fs::read(CORE_PROFILE)? == profile
        && core_status().is_some()
        && service_active(interface)?
    {
        return Ok(());
    }
    let candidate = Path::new(CORE_DIR).join("candidate.json");
    restore_file(&candidate, Some(&profile))?;
    let result = (|| {
        run(Command::new("/usr/bin/gofro-core")
            .args(["--check", "--openwrt", "--config"])
            .arg(&candidate))?;
        if configured {
            stop_core()?;
        } else if service_active(interface)? {
            bail!("unexpected gt0 interface");
        }
        restore_file(Path::new(CORE_STATUS), None)?;
        fs::rename(&candidate, CORE_PROFILE)?;
        run(Command::new(SERVICE_COMMAND).args(["start", CORE_SERVICE]))?;
        // A live TUN is sufficient for boot without WAN; the engine retries
        // mTLS independently and the UI remains offline until it succeeds.
        wait_for(
            || Ok(core_status().is_some() && service_active(interface)?),
            "Gofro Core startup",
        )
    })();
    let _ = fs::remove_file(candidate);
    result
}

fn wait_for(ready: impl FnMut() -> Result<bool>, what: &str) -> Result<()> {
    wait_until(ready, what, Duration::from_secs(5))
}

fn wait_until(mut ready: impl FnMut() -> Result<bool>, what: &str, limit: Duration) -> Result<()> {
    let start = std::time::Instant::now();
    loop {
        if ready()? {
            return Ok(());
        }
        if start.elapsed() >= limit {
            bail!("{what} timed out")
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn confirm_core() -> Result<()> {
    // Include reconnect backoff and the one-second status publication interval.
    wait_until(
        || Ok(core_status().is_some_and(|s| s.has_responsive_lane()) && service_active("gt0")?),
        "Gofro Core authentication",
        gofro_core::SWITCH_TIMEOUT + Duration::from_secs(2),
    )
}

pub(crate) fn core_status() -> Option<gofro_core::Status> {
    if !core_configured().ok()? {
        return None;
    }
    let status: gofro_core::Status = serde_json::from_slice(&fs::read(CORE_STATUS).ok()?).ok()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    (now.abs_diff(status.updated) <= 3).then_some(status)
}

pub(crate) fn apply_mode(state: &AppState, mode: &str) -> Result<()> {
    let subnet = state.lan.subnet.to_string();
    run(Command::new(&state.mode_command).args([mode, &state.lan.device, &subnet]))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_flow_helper_receives_only_cleanup_lan_and_port_and_propagates_failure() {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("gofro-dns-helper-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let helper = directory.join("dns-flows");
        fs::write(&helper, "#!/bin/sh\n[ \"$#\" = 3 ] && [ \"$1\" = cleanup ] && [ \"$2\" = br-home ] && [ \"$3\" = 5353 ]\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        cleanup_dns_flows_with(&helper, "br-home", 5353).unwrap();
        assert!(cleanup_dns_flows_with(&helper, "br-home", 53).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn restores_saved_credentials_atomically_including_absent_files() {
        let directory = std::env::temp_dir().join(format!("gofro-network-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("tunnel.conf");
        fs::write(&path, b"original").unwrap();
        fs::create_dir(path.with_extension("restore.tmp")).unwrap();
        assert!(restore_file(&path, Some(b"replacement")).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        fs::remove_dir(path.with_extension("restore.tmp")).unwrap();
        restore_file(&path, Some(b"replacement")).unwrap();
        assert_eq!(read_optional(&path).unwrap().unwrap(), b"replacement");
        restore_file(&path, None).unwrap();
        restore_file(&path, None).unwrap();
        assert!(read_optional(&path).unwrap().is_none());
        fs::remove_dir_all(directory).unwrap();
    }
}
