use super::InvoiceCache;
use super::Timestamp;
use super::database::open_database;
use crate::atomic_write;
use crate::client::{InvoiceMetadata, InvoiceSubject, KsefClient};
use anyhow::{Context, Result, bail};
use rusqlite::OptionalExtension;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use tokio::task::JoinSet;

type DownloadLock = tokio::sync::Mutex<()>;

struct XmlDownload {
    path: PathBuf,
    xml: String,
}

#[derive(Default)]
struct DownloadLocks {
    entries: BTreeMap<PathBuf, Weak<DownloadLock>>,
    next_cleanup: usize,
}

pub(super) fn xml_download_lock(path: &Path) -> Result<Arc<DownloadLock>> {
    static LOCKS: LazyLock<Mutex<DownloadLocks>> = LazyLock::new(Mutex::default);
    let mut locks = LOCKS
        .lock()
        .map_err(|_| anyhow::anyhow!("Invoice download lock is unavailable"))?;

    if let Some(lock) = locks.entries.get(path).and_then(Weak::upgrade) {
        return Ok(lock);
    }

    // Let a batch grow geometrically between scans of the live locks.
    if locks.entries.len() >= locks.next_cleanup {
        locks.entries.retain(|_, lock| lock.strong_count() > 0);
        locks.next_cleanup = (locks.entries.len() * 2).max(64);
    }

    let lock = Arc::new(DownloadLock::new(()));
    locks
        .entries
        .insert(path.to_path_buf(), Arc::downgrade(&lock));

    Ok(lock)
}

fn save_xml(path: &Path, xml: &str) -> Result<()> {
    let directory = path.parent().context("XML file has no parent directory")?;
    std::fs::create_dir_all(directory)?;

    atomic_write(path, xml.as_bytes())
}

async fn finish_xml_download(downloads: &mut JoinSet<Result<XmlDownload>>) -> Result<()> {
    let task = downloads
        .join_next()
        .await
        .context("No XML download to finish")?;

    let result = task.context("XML download task failed")?;
    let download = result?;

    save_xml(&download.path, &download.xml)
}

fn read_nonempty(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl InvoiceCache {
    fn invoice_filename(number: &str, extension: &str) -> Result<String> {
        crate::validate_invoice_number(number)?;

        Ok(format!("{number}.{extension}"))
    }

    // Rebuilt caches may have XML without an index entry.
    fn unindexed_xml(&self, filename: &str) -> Result<Option<String>> {
        let years = match std::fs::read_dir(&self.directory) {
            Ok(years) => years,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };

        for year in years {
            let year = year?;

            if !year.file_type()?.is_dir() {
                continue;
            }

            for month in std::fs::read_dir(year.path())? {
                let month = month?;

                if !month.file_type()?.is_dir() {
                    continue;
                }

                for subject in InvoiceSubject::ALL {
                    let role = subject.role_name();

                    if let Some(xml) = read_nonempty(&month.path().join(role).join(filename))? {
                        return Ok(Some(xml));
                    }
                }
            }
        }

        Ok(None)
    }

    pub(super) fn cached_xml(
        &self,
        invoice: &InvoiceMetadata,
        subject: InvoiceSubject,
    ) -> Result<Option<String>> {
        let filename = Self::invoice_filename(&invoice.ksef_number, "xml")?;
        let other = match subject {
            InvoiceSubject::Sales => InvoiceSubject::Purchases,
            InvoiceSubject::Purchases => InvoiceSubject::Sales,
        };

        for role in [subject, other] {
            let path = self.invoice_directory(invoice, role)?.join(&filename);

            if let Some(xml) = read_nonempty(&path)? {
                return Ok(Some(xml));
            }
        }

        Ok(None)
    }

    async fn read_cached_xml(
        &self,
        invoice: InvoiceMetadata,
        subject: InvoiceSubject,
    ) -> Result<(InvoiceMetadata, Option<String>)> {
        let cache = self.clone();

        tokio::task::spawn_blocking(move || {
            let xml = cache.cached_xml(&invoice, subject)?;
            Ok((invoice, xml))
        })
        .await?
    }

    pub async fn xml(&self, client: &KsefClient, number: &str) -> Result<String> {
        let filename = Self::invoice_filename(number, "xml")?;
        let row: Option<(String, String)> = open_database(&self.directory)?
            .query_row(
                "SELECT role, data FROM invoices WHERE number = ?1 LIMIT 1",
                [number],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((role, data)) = row else {
            let cache = self.clone();

            return tokio::task::spawn_blocking(move || cache.unindexed_xml(&filename))
                .await??
                .context("Invoice metadata is needed to save XML");
        };

        let invoice: InvoiceMetadata = serde_json::from_str(&data)?;
        let subject = InvoiceSubject::from_role_name(&role)?;
        let (invoice, cached) = self.read_cached_xml(invoice, subject).await?;

        if let Some(xml) = cached {
            return Ok(xml);
        }

        let _guard = xml_download_lock(&self.directory.join(&filename))?
            .lock_owned()
            .await;
        let (invoice, cached) = self.read_cached_xml(invoice, subject).await?;

        if let Some(xml) = cached {
            return Ok(xml);
        }

        let directory = self.invoice_directory(&invoice, subject)?;
        let path = directory.join(filename);
        let xml = client.invoice_xml(number).await?;

        if xml.is_empty() {
            bail!("KSeF returned an empty invoice");
        }

        save_xml(&path, &xml)?;
        Ok(xml)
    }

    pub async fn cache_xml_batch(
        &self,
        client: &KsefClient,
        subject: InvoiceSubject,
        from: Timestamp,
        to: Timestamp,
        date_type: &str,
        invoices: &[InvoiceMetadata],
    ) -> Result<()> {
        // Acquire only missing invoices, in stable order across overlapping batches.
        let mut pending = BTreeMap::new();

        for invoice in invoices {
            let filename = Self::invoice_filename(&invoice.ksef_number, "xml")?;
            let directory = self.invoice_directory(invoice, subject)?;
            let path = directory.join(&filename);

            if !std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > 0) {
                pending.insert(filename, (invoice, path));
            }
        }

        let mut guards = Vec::with_capacity(pending.len());
        let mut missing = Vec::new();

        for (filename, (invoice, path)) in pending {
            let guard = xml_download_lock(&self.directory.join(filename))?
                .lock_owned()
                .await;

            if read_nonempty(&path)?.is_some() {
                continue;
            }

            if let Some(xml) = self.cached_xml(invoice, subject)? {
                save_xml(&path, &xml)?;
            } else {
                guards.push(guard);
                missing.push((invoice, path));
            }
        }

        let bulk = missing.len() > 16;

        if bulk {
            let exported = client.export_invoices(subject, from, to, date_type).await?;

            for (invoice, path) in &missing {
                let xml = exported
                    .get(&invoice.ksef_number)
                    .filter(|xml| !xml.is_empty())
                    .with_context(|| {
                        format!(
                            "Invoice {} is missing from KSeF export",
                            invoice.ksef_number
                        )
                    })?;
                save_xml(path, xml)?;
            }
        } else {
            // Reuse a valid token and limit concurrent requests to avoid
            // flooding KSeF while fetching unrelated invoices.
            if !missing.is_empty() {
                client.access_token().await?;
            }

            let mut downloads = JoinSet::new();

            for (invoice, path) in missing {
                let downloader = client.clone();
                let number = invoice.ksef_number.clone();

                downloads.spawn(async move {
                    let xml = downloader.invoice_xml(&number).await?;
                    if xml.is_empty() {
                        bail!("KSeF returned an empty invoice");
                    }

                    Ok(XmlDownload { path, xml })
                });

                if downloads.len() >= 3 {
                    finish_xml_download(&mut downloads).await?;
                }
            }

            while !downloads.is_empty() {
                finish_xml_download(&mut downloads).await?;
            }
        }

        Ok(())
    }
}
