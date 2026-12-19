use anyhow::{Context, Result};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

mod client;
pub mod config;
pub mod gui;
mod invoice_cache;
mod invoice_details;
pub mod invoices;
mod pdf;

pub use pdf::setup as setup_pdf;

fn validate_invoice_number(number: &str) -> Result<()> {
    anyhow::ensure!(
        !number.is_empty()
            && number
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "Invalid KSeF invoice number"
    );

    Ok(())
}

fn http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().timeout(std::time::Duration::from_mins(1))
}

pub fn background_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    command
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().context("File has no parent directory")?;

    loop {
        let temp = parent.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };

        let result = (|| -> Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temp, path)?;

            Ok(())
        })();

        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }

        return result.with_context(|| format!("Could not write file {}", path.display()));
    }
}

#[cfg(test)]
mod tests {
    use super::validate_invoice_number;

    #[test]
    fn invoice_numbers_allow_only_ascii_letters_digits_and_hyphens() {
        assert!(validate_invoice_number("123-AbC-456").is_ok());

        for number in ["", "../123", r"123bc", "123.xml", "a b", "ą"] {
            assert!(validate_invoice_number(number).is_err());
        }
    }
}
