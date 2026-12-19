use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default, rename_all = "kebab-case")]
pub struct Config {
    pub nip: String,
    pub app_dir: PathBuf,
    pub crt_path: PathBuf,
    pub key_path: PathBuf,
    #[serde(skip)]
    pub key_password: String,
    pub invoice_days: u16,
    pub renderer: Renderer,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Renderer {
    Software,
    #[default]
    Gpu,
}

#[cfg(not(test))]
fn with_password_entry<T>(
    service: &str,
    nip: &str,
    action: impl FnOnce(&keyring::Entry) -> Result<T>,
) -> Result<T> {
    action(&keyring::Entry::new(service, nip)?)
}

#[cfg(test)]
fn with_password_entry<T>(
    service: &str,
    _nip: &str,
    action: impl FnOnce(&keyring::Entry) -> Result<T>,
) -> Result<T> {
    thread_local! {
        static ENTRIES: std::cell::RefCell<std::collections::HashMap<String, keyring::Entry>> =
            std::cell::RefCell::default();
    }

    ENTRIES.with_borrow_mut(|entries| {
        action(entries.entry(service.to_owned()).or_insert_with(|| {
            keyring::Entry::new_with_credential(Box::<keyring::mock::MockCredential>::default())
        }))
    })
}

impl Default for Config {
    fn default() -> Self {
        Self {
            nip: String::new(),
            app_dir: dirs::home_dir().map_or_else(|| PathBuf::from("."), |home| home.join(".ksef")),
            crt_path: PathBuf::from("client.crt"),
            key_path: PathBuf::from("client.key"),
            key_password: String::new(),
            invoice_days: 45,
            renderer: Renderer::default(),
        }
    }
}

impl Config {
    fn config_path(explicit_path: Option<PathBuf>) -> Result<PathBuf> {
        if let Some(path) = explicit_path {
            return Ok(std::path::absolute(path)?);
        }

        if let Some(path) = std::env::var_os("KSEF_HOME") {
            if path.is_empty() {
                anyhow::bail!("KSEF_HOME must not be empty");
            }

            return Ok(std::path::absolute(
                PathBuf::from(path).join("config.toml"),
            )?);
        }

        let local = std::path::absolute("config.toml")?;

        if local.is_file() {
            return Ok(local);
        }

        Ok(dirs::home_dir()
            .context("Failed to get home directory")?
            .join(".ksef")
            .join("config.toml"))
    }

    fn with_password_entry<T>(
        &self,
        action: impl FnOnce(&keyring::Entry) -> Result<T>,
    ) -> Result<T> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

        let hash = openssl::sha::sha256(self.key_path.as_os_str().as_encoded_bytes());
        let service = format!("ksef-key-{}-{}", self.nip, URL_SAFE_NO_PAD.encode(hash));

        with_password_entry(&service, &self.nip, action)
    }

    fn read_password(entry: &keyring::Entry) -> Result<String> {
        match entry.get_password() {
            Ok(password) => Ok(password),
            Err(keyring::Error::NoEntry) => Ok(String::new()),
            Err(error) => Err(error.into()),
        }
    }

    fn set_password(entry: &keyring::Entry, password: &str) -> Result<()> {
        if password.is_empty() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(error) => Err(error.into()),
            }
        } else {
            entry.set_password(password)?;
            Ok(())
        }
    }

    fn from_path(config_path: &Path) -> Result<Self> {
        let config_str =
            std::fs::read_to_string(config_path).context("Failed to read config file")?;

        let mut config: Config = toml::from_str(&config_str).map_err(|error| {
            anyhow::anyhow!(
                "Invalid config {}: {}",
                config_path.display(),
                error.message()
            )
        })?;

        anyhow::ensure!(
            config.invoice_days > 0,
            "invoice-days must be greater than zero"
        );

        let parent = config_path
            .parent()
            .context("Config has no parent directory")?;

        if config.app_dir.is_relative() {
            config.app_dir = if config.app_dir == Path::new(".") {
                parent.to_path_buf()
            } else {
                parent.join(&config.app_dir)
            };
        }

        for path in [&mut config.crt_path, &mut config.key_path] {
            if path.is_relative() {
                *path = config.app_dir.join(&*path);
            }
        }

        if !config.nip.is_empty() {
            config.key_password = config.with_password_entry(Self::read_password)?;
        }

        Ok(config)
    }

    fn persist(&self, path: &Path, contents: &str) -> Result<()> {
        if self.nip.is_empty() && self.key_password.is_empty() {
            return crate::atomic_write(path, contents.as_bytes());
        }
        anyhow::ensure!(!self.nip.is_empty(), "Podaj NIP przed zapisaniem hasła");

        self.with_password_entry(|entry| {
            let previous = Self::read_password(entry)?;
            if previous == self.key_password {
                return crate::atomic_write(path, contents.as_bytes());
            }

            Self::set_password(entry, &self.key_password)
                .context("Nie udało się zapisać hasła w Menedżerze poświadczeń")?;

            if let Err(error) = crate::atomic_write(path, contents.as_bytes()) {
                Self::set_password(entry, &previous)
                    .context("Nie udało się przywrócić poprzedniego hasła")?;
                return Err(error);
            }
            Ok(())
        })
    }

    pub fn write(&self, path: Option<PathBuf>) -> Result<()> {
        anyhow::ensure!(
            self.invoice_days > 0,
            "invoice-days must be greater than zero"
        );

        let path = Self::config_path(path)?;

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let config_str = toml::to_string_pretty(self)?;
        let mut resolved = self.clone();
        if resolved.key_path.is_relative() {
            resolved.key_path = path
                .parent()
                .context("Config has no parent directory")?
                .join(&self.app_dir)
                .join(&self.key_path);
        }

        resolved.persist(&path, &config_str)
    }

    pub fn new(path: Option<PathBuf>) -> Result<Self> {
        let path = Self::config_path(path)?;

        log::debug!("Using config path: {}", path.display());

        if !path.exists() {
            log::warn!(
                "Config file {} does not exist, creating default config",
                path.display()
            );

            let config = Self {
                app_dir: path
                    .parent()
                    .context("Config has no parent directory")?
                    .to_path_buf(),
                ..Self::default()
            };

            config.write(Some(path.clone()))?;

            return Self::from_path(&path);
        }

        Self::from_path(&path)
    }

    pub fn app_dir() -> Result<PathBuf> {
        Ok(Self::new(None)?.app_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_config_writes_absolute_app_dir_and_relative_certificate_paths() {
        let directory = std::env::temp_dir().join(format!("ksef-defaults-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("config.toml");

        let loaded = Config::new(Some(path.clone())).unwrap();
        let saved: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();

        assert!(saved.app_dir.is_absolute());
        assert_eq!(saved.app_dir, directory);
        assert_eq!(saved.crt_path, Path::new("client.crt"));
        assert_eq!(saved.key_path, Path::new("client.key"));
        assert_eq!(loaded.crt_path, directory.join("client.crt"));
        assert_eq!(loaded.key_path, directory.join("client.key"));

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn renderer_config_supports_both_backends_and_defaults_to_gpu() {
        let default: Config = toml::from_str("").unwrap();

        assert_eq!(default.renderer, Renderer::Gpu);

        for (value, expected) in [("software", Renderer::Software), ("gpu", Renderer::Gpu)] {
            let config: Config = toml::from_str(&format!("renderer = '{value}'")).unwrap();

            assert_eq!(config.renderer, expected);

            let serialized = toml::to_string(&config).unwrap();

            assert_eq!(
                toml::from_str::<Config>(&serialized).unwrap().renderer,
                expected
            );
        }

        assert!(toml::from_str::<Config>("renderer = 'unknown'").is_err());
    }

    #[test]
    fn omitted_app_directory_uses_the_application_default() {
        let config: Config = toml::from_str("nip = '123'").unwrap();

        assert_eq!(config.app_dir, Config::default().app_dir);
    }

    #[test]
    fn resolves_app_directory_relative_to_config() {
        let directory = std::env::current_dir().unwrap().join("target/config-test");
        std::fs::create_dir_all(&directory).unwrap();

        let path = directory.join("config.toml");
        std::fs::write(&path, "nip = '123'\napp-dir = 'data'\n").unwrap();

        let config = Config::from_path(&path).unwrap();

        assert_eq!(config.app_dir, directory.join("data"));
        assert_eq!(config.crt_path, directory.join("data/client.crt"));

        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn passwords_use_only_the_credential_store() {
        let dir = std::env::temp_dir().join(format!("ksef-credentials-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "nip = '123'\nkey-password = 'secret'\n").unwrap();
        let error = Config::from_path(&path).err().unwrap().to_string();
        assert!(error.contains("key-password"));
        assert!(!error.contains("secret"));

        std::fs::write(&path, "nip = '123'\napp-dir = '.'\n").unwrap();
        let mut config = Config::from_path(&path).unwrap();
        assert!(config.key_password.is_empty());

        for password in ["initial", "new password", ""] {
            config.key_password = password.into();
            config.write(Some(path.clone())).unwrap();
            assert!(
                !std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("key-password")
            );
            assert_eq!(Config::from_path(&path).unwrap().key_password, password);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
