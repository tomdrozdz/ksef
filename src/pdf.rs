use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

const GENERATE_INVOICE_SCRIPT: &str = r"
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const generator = process.env.KSEF_GENERATOR_DIR;
if (!generator) throw new Error('KSEF_GENERATOR_DIR is missing');
const require = createRequire(join(generator, 'package.json'));
const { JSDOM } = require('jsdom');

const dom = new JSDOM('<!DOCTYPE html><html><body></body></html>', {
    url: 'http://localhost',
    pretendToBeVisual: true,
});

globalThis.window = dom.window;
globalThis.document = dom.window.document;
globalThis.File = dom.window.File;
globalThis.Blob = dom.window.Blob;
globalThis.FileReader = dom.window.FileReader;
Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true });

const pdfMake = require(join(generator, 'node_modules', 'pdfmake', 'build', 'pdfmake.js'));
pdfMake.vfs = require(join(generator, 'node_modules', 'pdfmake', 'build', 'vfs_fonts.js'));
globalThis.pdfMake = pdfMake;

// Reserve stdout for the PDF bytes, even if a dependency logs during startup.
console.log = (...args) => console.error(...args);

const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const { xml, ksefNumber } = JSON.parse(Buffer.concat(chunks).toString('utf8'));

const moduleUrl = pathToFileURL(join(generator, 'dist', 'ksef-fe-invoice-converter.js')).href;
const { generateInvoice } = await import(moduleUrl);
const file = new File([xml], 'invoice.xml', { type: 'application/xml' });
const pdf = await generateInvoice(file, { nrKSeF: ksefNumber }, 'base64');

process.stdout.write(Buffer.from(pdf, 'base64'));
";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    zipball_url: String,
}

pub(crate) async fn open(path: &Path) -> Result<()> {
    let path = path.to_owned();
    let status = tokio::task::spawn_blocking(move || {
        crate::background_command("rundll32")
            .args(["url.dll,FileProtocolHandler"])
            .arg(path)
            .status()
    })
    .await??;

    if !status.success() {
        bail!("Nie można otworzyć PDF");
    }

    Ok(())
}

fn generator_lock() -> &'static tokio::sync::RwLock<()> {
    static LOCK: OnceLock<tokio::sync::RwLock<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::RwLock::new(()))
}

pub(crate) const MAX_CONCURRENT_PDFS: usize = 4;

fn generation_limit() -> &'static tokio::sync::Semaphore {
    static LIMIT: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    LIMIT.get_or_init(|| tokio::sync::Semaphore::new(MAX_CONCURRENT_PDFS))
}

fn generator_ready(generator: &Path) -> bool {
    generator
        .join("dist/ksef-fe-invoice-converter.js")
        .is_file()
        && generator.join("node_modules/jsdom").is_dir()
}

fn install_in_staging(app: &Path, archive: &[u8], staging: &Path, id: i64) -> Result<()> {
    let generator = app.join("pdf-generator");
    let zip = staging.join("source.zip");
    fs::write(&zip, archive)?;

    let status = crate::background_command("tar")
        .args(["-xf"])
        .arg(&zip)
        .arg("-C")
        .arg(staging)
        .status()
        .context("Could not start tar. Check that tar is on PATH.")?;

    if !status.success() {
        bail!("Could not extract PDF generator archive");
    }

    let source = fs::read_dir(staging)?
        .filter_map(std::result::Result::ok)
        .find(|entry| entry.path().join("package.json").is_file())
        .context("PDF generator archive has no package.json")?
        .path();

    for args in [
        &["ci", "--no-audit", "--no-fund"][..],
        &["run", "build"][..],
    ] {
        let status = crate::background_command(if cfg!(windows) { "npm.cmd" } else { "npm" })
            .args(args)
            .current_dir(&source)
            .status()
            .context("Could not start npm. Check that npm is installed and on PATH.")?;

        if !status.success() {
            bail!(
                "PDF generator setup failed while running npm {}",
                args.join(" ")
            );
        }
    }

    let backup = app.join(format!("pdf-previous-{id}"));
    let had_previous = generator.exists();

    if had_previous {
        fs::rename(&generator, &backup)?;
    }

    if let Err(error) = fs::rename(&source, &generator) {
        if had_previous {
            fs::rename(&backup, &generator).context("Could not restore previous PDF generator")?;
        }

        return Err(error).context("Could not move the built PDF generator into the app directory");
    }

    if had_previous && let Err(error) = fs::remove_dir_all(&backup) {
        log::warn!(
            "Could not remove previous PDF generator {}: {error}",
            backup.display()
        );
    }

    Ok(())
}

fn install(app: &Path, archive: &[u8]) -> Result<()> {
    fs::create_dir_all(app)?;
    let id = chrono::Utc::now()
        .timestamp_nanos_opt()
        .context("Invalid clock")?;

    let staging = app.join(format!("pdf-staging-{id}"));
    fs::create_dir(&staging)?;

    let result = install_in_staging(app, archive, &staging, id);

    if let Err(error) = fs::remove_dir_all(&staging) {
        log::warn!(
            "Could not remove PDF setup directory {}: {error}",
            staging.display()
        );
    }
    result
}

pub async fn setup(app: &Path, upgrade: bool) -> Result<Option<String>> {
    let generator = app.join("pdf-generator");

    if !upgrade && generator_ready(&generator) {
        return Ok(None);
    }

    let _guard = generator_lock().write().await;

    if !upgrade && generator_ready(&generator) {
        return Ok(None);
    }

    let http = crate::http_client_builder()
        .user_agent("ksef-pdf-setup")
        .build()?;

    let release: Release = http
        .get("https://api.github.com/repos/CIRFMF/ksef-pdf-generator/releases/latest")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let archive = http
        .get(&release.zipball_url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;

    let app = app.to_path_buf();
    let installation = tokio::task::spawn_blocking(move || install(&app, &archive))
        .await
        .context("PDF generator setup task failed")?;
    installation?;

    Ok(Some(release.tag_name))
}

fn publish_pdf(directory: &Path, ksef_number: &str, bytes: &[u8]) -> Result<PathBuf> {
    fs::create_dir_all(directory).context("Could not create PDF output directory")?;
    let path = directory.join(format!("{ksef_number}.pdf"));
    let temp = directory.join(format!(
        ".{ksef_number}-{}-{}.tmp",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;

    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);

    let result = written.and_then(|()| fs::rename(&temp, &path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }

    result.with_context(|| format!("Could not create {}", path.display()))?;
    Ok(path)
}

pub fn save_invoice(app: &Path, xml: &str, ksef_number: &str, directory: &Path) -> Result<PathBuf> {
    crate::validate_invoice_number(ksef_number)?;

    let node = std::env::var_os("KSEF_NODE").unwrap_or_else(|| "node".into());
    let mut child = crate::background_command(node)
        .args(["--input-type=module", "-e", GENERATE_INVOICE_SCRIPT])
        .env("KSEF_GENERATOR_DIR", app.join("pdf-generator"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(
            "Could not start Node.js. Put node on PATH or set KSEF_NODE to the Node.js executable.",
        )?;

    let input = serde_json::json!({ "xml": xml, "ksefNumber": ksef_number });
    let input_result = serde_json::to_writer(child.stdin.take().unwrap(), &input);
    let output = child.wait_with_output()?;

    if !output.status.success() {
        bail!(
            "PDF generator failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    input_result.context("Could not send invoice to PDF generator")?;

    if !output.stdout.starts_with(b"%PDF-") {
        bail!("PDF generator returned an invalid PDF");
    }

    publish_pdf(directory, ksef_number, &output.stdout)
}

pub async fn generate(
    app: &Path,
    xml: Option<String>,
    number: &str,
    directory: &Path,
) -> Result<PathBuf> {
    crate::validate_invoice_number(number)?;
    let permit = generation_limit().acquire().await?;
    let guard = generator_lock().read().await;
    let app = app.to_path_buf();
    let number = number.to_string();
    let directory = directory.to_path_buf();

    tokio::task::spawn_blocking(move || {
        // A cancelled caller cannot stop a running blocking task.
        let _locks = (permit, guard);
        let xml = match xml {
            Some(xml) => xml,
            None => fs::read_to_string(directory.join(format!("{number}.xml")))?,
        };

        save_invoice(&app, &xml, &number, &directory)
    })
    .await
    .context("PDF generator task failed")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_pdf_replaces_another_jobs_output() {
        let dir = std::env::temp_dir().join(format!("ksef-publish-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = publish_pdf(&dir, "test", b"%PDF-first").unwrap();
        publish_pdf(&dir, "test", b"%PDF-second").unwrap();

        assert_eq!(fs::read(path).unwrap(), b"%PDF-second");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_invoice_numbers_that_could_escape_the_output_directory() {
        for number in ["", "../invoice", "invoice/other", "invoice\\other"] {
            assert!(save_invoice(Path::new("unused"), "", number, Path::new("unused")).is_err());
        }
    }

    #[test]
    fn failed_install_cleans_staging_and_keeps_previous_generator() {
        let directory = std::env::temp_dir().join(format!(
            "ksef-pdf-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let generator = directory.join("pdf-generator");
        fs::create_dir_all(&generator).unwrap();
        fs::write(generator.join("marker"), b"previous").unwrap();

        assert!(install(&directory, b"invalid archive").is_err());
        assert_eq!(fs::read(generator.join("marker")).unwrap(), b"previous");
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);

        fs::remove_dir_all(directory).unwrap();
    }
}
