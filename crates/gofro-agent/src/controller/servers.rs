use anyhow::{Context, Result, bail};

use super::{Change, update_config};

use crate::{
    AppState,
    config::{normalize_server_name, parse_server_profile, validate_server},
    model::{ControllerConfig, ServerProfile, ServerUpdate},
};

pub(crate) fn import_server(state: &AppState, name: String, profile: String) -> Result<()> {
    let server = parse_server_profile(name, &profile)?;
    upsert_server(state, server)
}

// Only the pinned management connection can stage a new owner credential.
// The old one stays valid until the caller acknowledges the durable save.
pub(crate) fn renew_core(state: &AppState, previous: &ServerProfile, profile: &str) -> Result<()> {
    let next = parse_server_profile(previous.name.clone(), profile)?;
    let client = next.core;
    let old = &previous.core;
    anyhow::ensure!(
        previous.management.is_some()
            && old.warp
            && client.warp
            && previous.public_key == next.public_key
            && old.endpoint == client.endpoint
            && old.server_name == client.server_name
            && old.identity.ca == client.identity.ca
            && old.id != client.id,
        "renewal changed server identity, endpoint or permissions"
    );
    update_config(state, |config| {
        let current = config
            .servers
            .iter_mut()
            .find(|s| s.public_key == next.public_key)
            .context("server removed during renewal")?;
        anyhow::ensure!(
            current.management.is_some()
                && current.core.identity == old.identity
                && current.core.endpoint == old.endpoint,
            "owner profile changed during renewal"
        );
        let live =
            config.vpn_enabled && config.active_server_key.as_ref() == Some(&next.public_key);
        if !live {
            crate::network::probe_core(&client)?;
        }
        current.core = client;
        validate_server(current)?;
        Ok(if live {
            Change::Network
        } else {
            Change::Config
        })
    })
}

pub(crate) fn upsert_server(state: &AppState, server: ServerProfile) -> Result<()> {
    validate_server(&server)?;
    crate::resources::require_core_memory()?;
    update_config(state, |config| {
        if config
            .servers
            .iter()
            .any(|old| old.public_key == server.public_key && old.management.is_some())
        {
            bail!("импорт профиля не может заменить доступ владельца Gofro Core");
        }
        if let Some((next, reconnect)) = replace_imported_server(config, &server) {
            *config = next;
            Ok(if reconnect {
                Change::Network
            } else {
                Change::Config
            })
        } else {
            insert_server(config, server)
        }
    })
}

fn replace_imported_server(
    config: &ControllerConfig,
    server: &ServerProfile,
) -> Option<(ControllerConfig, bool)> {
    let index = config
        .servers
        .iter()
        .position(|item| item.public_key == server.public_key)?;
    let previous = &config.servers[index];
    let reconnect =
        config.vpn_enabled && config.active_server_key.as_deref() == Some(&server.public_key);
    let mut next = config.clone();
    let mut server = server.clone();
    server.emoji = previous.emoji.clone();
    next.servers[index] = server;
    Some((next, reconnect))
}

pub(crate) fn add_server(state: &AppState, server: ServerProfile) -> Result<()> {
    validate_server(&server)?;
    crate::resources::require_core_memory()?;
    update_config(state, |config| insert_server(config, server))
}

fn insert_server(config: &mut ControllerConfig, server: ServerProfile) -> Result<Change> {
    if config
        .servers
        .iter()
        .any(|item| item.public_key == server.public_key)
    {
        bail!("сервер с таким public key уже существует");
    }

    let becomes_active = config.active_server_key.is_none();
    if becomes_active {
        config.active_server_key = Some(server.public_key.clone());
    }
    config.servers.push(server);
    Ok(if becomes_active && config.vpn_enabled {
        Change::Network
    } else {
        Change::Config
    })
}

pub(crate) fn update_server(state: &AppState, mut update: ServerUpdate) -> Result<()> {
    normalize_server_name(&mut update.name)?;
    update_config(state, |config| {
        let index = config
            .servers
            .iter()
            .position(|server| server.public_key == update.previous_public_key)
            .context("сервер не найден")?;
        let mut server = config.servers[index].clone();
        if server.endpoint != update.endpoint || server.public_key != update.public_key {
            bail!("для смены адреса или ключа требуется новый профиль");
        }
        server.name = update.name;
        if let Some(emoji) = update.emoji {
            server.emoji = emoji;
        }
        validate_server(&server)?;
        config.servers[index] = server;
        Ok(Change::Config)
    })
}

pub(crate) fn select_server(state: &AppState, public_key: &str) -> Result<()> {
    update_config(state, |config| {
        let server = config
            .servers
            .iter()
            .find(|server| server.public_key == public_key)
            .context("сервер не найден")?;
        if config.active_server_key.as_deref() == Some(public_key) {
            return Ok(Change::Config);
        }

        config.active_server_key = Some(server.public_key.clone());
        Ok(if config.vpn_enabled {
            Change::Network
        } else {
            Change::Config
        })
    })
}

pub(crate) fn delete_server(state: &AppState, public_key: &str) -> Result<()> {
    update_config(state, |config| {
        // Preserve the host pin before removing its profile.
        crate::managed::preserve_host_pins(&state.management_dir, config)?;
        let original_len = config.servers.len();
        config
            .servers
            .retain(|server| server.public_key != public_key);
        if config.servers.len() == original_len {
            bail!("сервер не найден");
        }

        if config.active_server_key.as_deref() == Some(public_key) {
            config.active_server_key = config
                .servers
                .first()
                .map(|server| server.public_key.clone());
            if config.vpn_enabled {
                if config.servers.is_empty() {
                    bail!("сначала отключите VPN, затем удалите последний сервер");
                }
                return Ok(Change::Network);
            }
        }
        Ok(Change::Config)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reimport_replaces_credentials_for_active_server() {
        let fixture = crate::managed::tests::Fixture::new();
        let mut config = fixture.state.config.lock().unwrap();
        let mut server = crate::config::test_server('V');
        config.active_server_key = Some(server.public_key.clone());
        config.vpn_enabled = true;
        config.servers.push(server.clone());
        config.servers[0].emoji = "🛰".into();
        server.core.id = 5;
        let (next, reconnect) = replace_imported_server(&config, &server).unwrap();
        assert!(reconnect);
        assert_eq!(next.servers[0].core.id, 5);
        assert_eq!(next.servers[0].emoji, "🛰");
        assert_eq!(config.servers[0].core.id, 2);
    }
}
