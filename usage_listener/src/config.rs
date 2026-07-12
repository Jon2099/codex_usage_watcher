use std::{fs, path::PathBuf};

use anyhow::{Context, Result};
use base64::{Engine as _, engine::general_purpose};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct AppConfig {
    pub udp: UdpConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct UdpConfig {
    pub enabled: bool,
    pub app_key: String,
}

pub struct LoadedConfig {
    pub value: AppConfig,
    pub path: PathBuf,
}

impl Default for UdpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            app_key: generate_app_key().unwrap_or_default(),
        }
    }
}

pub fn load() -> Result<LoadedConfig> {
    let path = config_path()?;
    if !path.exists() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create config directory `{}`", parent.display())
            })?;
        }
        let template = serde_json::to_string_pretty(&AppConfig::default())? + "\n";
        fs::write(&path, template)
            .with_context(|| format!("failed to create config `{}`", path.display()))?;
    }

    let source = fs::read_to_string(&path)
        .with_context(|| format!("failed to read config `{}`", path.display()))?;
    let value = serde_json::from_str(&source)
        .with_context(|| format!("invalid config `{}`", path.display()))?;
    Ok(LoadedConfig { value, path })
}

fn config_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("USAGE_LISTENER_CONFIG").filter(|path| !path.is_empty()) {
        return Ok(path.into());
    }
    let executable = std::env::current_exe().context("current executable path is unavailable")?;
    let directory = executable
        .parent()
        .context("current executable has no parent directory")?;
    Ok(directory.join("config.json"))
}

fn generate_app_key() -> Result<String> {
    let mut key = [0_u8; 32];
    getrandom::fill(&mut key)
        .map_err(|error| anyhow::anyhow!("OS random source failed: {error}"))?;
    Ok(format!(
        "base64url:{}",
        general_purpose::URL_SAFE_NO_PAD.encode(key)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_udp_enabled_with_random_key() {
        let config = AppConfig::default();
        assert!(config.udp.enabled);
        assert!(config.udp.app_key.starts_with("base64url:"));
        let encoded = config.udp.app_key.strip_prefix("base64url:").unwrap();
        assert_eq!(
            general_purpose::URL_SAFE_NO_PAD
                .decode(encoded)
                .unwrap()
                .len(),
            32
        );
    }
}
