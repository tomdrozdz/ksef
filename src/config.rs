use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default, rename_all = "kebab-case")]
pub struct Config {
    pub nip: String,
    pub database_path: PathBuf,
    pub crt_path: PathBuf,
    pub key_path: PathBuf,
    pub key_password: String,
}

impl Config {
    fn config_path(explicit_path: Option<PathBuf>) -> Result<PathBuf> {
        let path = if let Some(path) = explicit_path {
            path
        } else {
            let home = dirs::home_dir().context("Failed to get home directory")?;
            home.join(".ksef").join("config.toml")
        };

        let path = std::path::absolute(path)?;
        Ok(path)
    }

    fn from_path(config_path: &Path) -> Result<Self> {
        let config_str =
            std::fs::read_to_string(config_path).context("Failed to read config file")?;

        let config: Config = toml::from_str(&config_str)?;
        Ok(config)
    }

    pub fn write(&self, path: Option<PathBuf>) -> Result<()> {
        let path = Self::config_path(path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let config_str = toml::to_string_pretty(self)?;
        std::fs::write(&path, config_str)?;
        Ok(())
    }

    pub fn new(path: Option<PathBuf>) -> Result<Self> {
        let path = Self::config_path(path)?;
        log::debug!("Using config path: {}", path.display());

        if !path.exists() {
            log::warn!(
                "Config file {} does not exist, creating default config",
                path.display()
            );

            let config = Config::default();
            config.write(Some(path))?;
            return Ok(config);
        }

        Self::from_path(path.as_path())
    }
}

impl Default for Config {
    fn default() -> Self {
        let home = dirs::home_dir().expect("Failed to get home directory");
        let app_dir = home.join(".ksef");
        let crt_path = app_dir.join("client.crt");
        let key_path = app_dir.join("client.key");
        let database_path = app_dir.join("db.sqlite");

        Self {
            nip: "1234567890".to_string(),
            crt_path,
            key_path,
            database_path,
            key_password: String::new(),
        }
    }
}
