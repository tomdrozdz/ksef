use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, NaiveDate, Utc};

use futures_util::{StreamExt, stream::FuturesUnordered};

use crate::{
    client::{InvoiceSubject, KsefClient},
    config::Config,
    invoice_cache::InvoiceCache,
    pdf,
};

pub use crate::client::InvoiceMetadata;

pub struct InvoiceService {
    client: KsefClient,
    cache: InvoiceCache,
    app_dir: PathBuf,
}

pub enum SavedPdf {
    Created(PathBuf),
    AlreadyExists(PathBuf),
}

pub struct MonthlyExport {
    pub archives: Vec<PathBuf>,
    pub sales_count: usize,
    pub purchase_count: usize,
}

struct Archive<'a> {
    output: &'a Path,
    staged: PathBuf,
    backup: PathBuf,
    backed_up: bool,
    published: bool,
}

impl Archive<'_> {
    fn stage(&self, files: &BTreeMap<String, PathBuf>) -> Result<()> {
        let target = std::fs::File::create_new(&self.staged)?;
        let mut writer = zip::ZipWriter::new(target);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);

        for (name, path) in files {
            let mut pdf = std::fs::File::open(path)?;
            writer.start_file(name.as_str(), options)?;
            std::io::copy(&mut pdf, &mut writer)?;
        }

        writer.finish()?.sync_all()?;
        Ok(())
    }

    fn publish(&mut self) -> Result<()> {
        if self.output.try_exists()? {
            anyhow::ensure!(
                self.output.is_file(),
                "Expected a file at {}",
                self.output.display()
            );
            std::fs::rename(self.output, &self.backup)?;
            self.backed_up = true;
        }

        std::fs::rename(&self.staged, self.output)?;
        self.published = true;
        Ok(())
    }

    fn rollback(&self) -> Result<()> {
        if self.backed_up {
            std::fs::rename(&self.backup, self.output).map_err(|error| {
                anyhow::anyhow!(
                    "Could not restore {} from {}: {error}",
                    self.output.display(),
                    self.backup.display()
                )
            })?;
        } else if self.published {
            std::fs::remove_file(self.output)?;
        }

        Ok(())
    }
}

fn publish_archives(
    sales_output: &Path,
    sales_files: &BTreeMap<String, PathBuf>,
    purchase_output: &Path,
    purchase_files: &BTreeMap<String, PathBuf>,
) -> Result<()> {
    // Keep staging on the same volume so publication only needs renames.
    let staging = sales_output.with_extension("zip.staging");
    std::fs::create_dir(&staging)?;

    let mut sales = Archive {
        output: sales_output,
        staged: staging.join("sales.zip"),
        backup: staging.join("sales.old"),
        backed_up: false,
        published: false,
    };
    let mut purchases = Archive {
        output: purchase_output,
        staged: staging.join("purchases.zip"),
        backup: staging.join("purchases.old"),
        backed_up: false,
        published: false,
    };

    let result = (|| -> Result<()> {
        sales.stage(sales_files)?;
        purchases.stage(purchase_files)?;
        sales.publish()?;
        purchases.publish()?;
        Ok(())
    })();

    if result.is_err() {
        sales.rollback()?;
        purchases.rollback()?;
    }

    if let Err(error) = std::fs::remove_dir_all(&staging) {
        log::warn!("Could not clean up {}: {error}", staging.display());
    }
    result
}

fn validate_range(from: DateTime<Utc>, to: DateTime<Utc>) -> Result<()> {
    if from >= to {
        bail!("Invoice range start must be before its end");
    }

    Ok(())
}

async fn run_pdf_jobs<T>(
    jobs: impl IntoIterator<Item = impl Future<Output = Result<T>>>,
    mut finished: impl FnMut(T),
) -> Result<()> {
    let mut pending = jobs.into_iter();
    let mut running: FuturesUnordered<_> =
        pending.by_ref().take(pdf::MAX_CONCURRENT_PDFS).collect();
    let mut result = Ok(());

    while let Some(job) = running.next().await {
        // Keep the first error and drain only jobs already in flight.
        result = result.and(job.map(&mut finished));

        if result.is_ok() {
            running.extend(pending.next());
        }
    }

    result
}

impl InvoiceService {
    pub fn new(config: &Config) -> Result<Self> {
        static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
            crate::http_client_builder()
                .build()
                .expect("Failed to initialize KSeF HTTP client")
        });

        let client = KsefClient::new(
            HTTP.clone(),
            config.nip.clone(),
            config.crt_path.clone(),
            config.key_path.clone(),
            config.key_password.clone(),
        );
        let cache = InvoiceCache::new(&config.app_dir, &config.nip)?;

        Ok(Self {
            client,
            cache,
            app_dir: config.app_dir.clone(),
        })
    }

    /// Synchronize issued and received invoices for an inclusive issue-date range.
    pub async fn sync(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<()> {
        validate_range(from, to)?;
        self.cache.sync(&self.client, from, to).await
    }

    pub fn recent_refresh(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>> {
        validate_range(from, to)?;
        self.cache.recent_refresh(from, to)
    }

    pub fn refresh_due(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<bool> {
        Ok(self.recent_refresh(from, to)?.is_none())
    }

    /// Search already synchronized invoices without contacting `KSeF`.
    pub fn search(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<InvoiceMetadata>> {
        validate_range(from, to)?;
        self.cache.search(from, to)
    }

    pub fn search_subject(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        sales: bool,
    ) -> Result<Vec<InvoiceMetadata>> {
        validate_range(from, to)?;
        self.cache.search_subject(from, to, sales)
    }

    /// Return the cached XML, downloading it from `KSeF` if it is missing.
    pub async fn xml(&self, ksef_number: &str) -> Result<String> {
        self.cache.xml(&self.client, ksef_number).await
    }

    pub async fn details(&self, invoice: InvoiceMetadata) -> Result<InvoiceMetadata> {
        if invoice.seller.is_some() && invoice.buyer.is_some() {
            return Ok(invoice);
        }

        let details = self
            .client
            .invoice_details(&invoice)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Invoice metadata not found in KSeF"))?;

        self.cache.update_metadata(&details)?;
        Ok(details)
    }

    pub fn invoice_directory(&self, invoice: &InvoiceMetadata, sales: bool) -> Result<PathBuf> {
        self.cache
            .invoice_directory(invoice, InvoiceSubject::from_sales(sales))
    }

    pub fn default_invoice_directory(&self, invoice: &InvoiceMetadata) -> Result<PathBuf> {
        self.cache.default_invoice_directory(invoice)
    }

    /// Reuse XML already read by the caller when a PDF needs to be generated.
    pub async fn save_pdf_with_xml(
        &self,
        ksef_number: &str,
        directory: &Path,
        xml: Option<String>,
    ) -> Result<SavedPdf> {
        crate::validate_invoice_number(ksef_number)?;

        let path = directory.join(format!("{ksef_number}.pdf"));

        if path.exists() {
            return Ok(SavedPdf::AlreadyExists(path));
        }

        let xml = match xml {
            Some(xml) => xml,
            None => self.xml(ksef_number).await?,
        };

        pdf::setup(&self.app_dir, false).await?;

        Ok(SavedPdf::Created(
            pdf::generate(&self.app_dir, Some(xml), ksef_number, directory).await?,
        ))
    }

    /// Reuse an existing PDF or generate it from the invoice XML.
    pub async fn save_pdf(&self, ksef_number: &str, directory: &Path) -> Result<SavedPdf> {
        self.save_pdf_with_xml(ksef_number, directory, None).await
    }

    async fn generate_pdfs(
        &self,
        pending: Vec<(String, PathBuf)>,
        xml_in_directory: bool,
        mut finished: impl FnMut(&str, SavedPdf),
    ) -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }

        pdf::setup(&self.app_dir, false).await?;
        let jobs = pending.into_iter().map(|(number, directory)| async move {
            let xml = if xml_in_directory {
                None
            } else {
                Some(self.xml(&number).await?)
            };
            let path = pdf::generate(&self.app_dir, xml, &number, &directory).await?;
            Ok((number, path))
        });

        run_pdf_jobs(jobs, |(number, path)| {
            finished(&number, SavedPdf::Created(path));
        })
        .await
    }

    pub async fn save_pdfs(
        &self,
        invoices: &[InvoiceMetadata],
        output: Option<&Path>,
        mut finished: impl FnMut(&str, SavedPdf),
    ) -> Result<()> {
        let mut pending = Vec::new();

        for invoice in invoices {
            let number = &invoice.ksef_number;
            crate::validate_invoice_number(number)?;
            let directory = match output {
                Some(path) => path.to_path_buf(),
                None => self.default_invoice_directory(invoice)?,
            };
            let path = directory.join(format!("{number}.pdf"));

            if path.exists() {
                finished(number, SavedPdf::AlreadyExists(path));
            } else {
                pending.push((number.clone(), directory));
            }
        }

        self.generate_pdfs(pending, false, finished).await
    }

    async fn export_files(
        &self,
        subject: InvoiceSubject,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        pending: &mut Vec<(String, PathBuf)>,
    ) -> Result<BTreeMap<String, PathBuf>> {
        let invoices =
            self.cache
                .search_subject(from, to, matches!(subject, InvoiceSubject::Sales))?;

        self.cache
            .cache_xml_batch(&self.client, subject, from, to, "Issue", &invoices)
            .await?;

        let mut files = BTreeMap::new();
        for invoice in invoices {
            let directory = self.cache.invoice_directory(&invoice, subject)?;
            let number = invoice.ksef_number;
            crate::validate_invoice_number(&number)?;
            let path = directory.join(format!("{number}.pdf"));

            if !path.is_file() {
                pending.push((number.clone(), directory));
            }

            files.insert(format!("{number}.pdf"), path);
        }

        Ok(files)
    }

    pub async fn export_month(
        &self,
        year: i32,
        month: u32,
        directory: &Path,
        force_refresh: bool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<MonthlyExport> {
        let start = NaiveDate::from_ymd_opt(year, month, 1)
            .ok_or_else(|| anyhow::anyhow!("Invalid month"))?;
        let next = start
            .checked_add_months(chrono::Months::new(1))
            .ok_or_else(|| anyhow::anyhow!("Invalid month"))?;

        let from = start.and_hms_opt(0, 0, 0).unwrap().and_utc();
        let to = next.and_hms_opt(0, 0, 0).unwrap().and_utc() - Duration::nanoseconds(1);

        std::fs::create_dir_all(directory)?;
        let sales_output = directory.join(format!("faktury_sprzedazowe_{month:02}_{year}.zip"));
        let purchase_output = directory.join(format!("faktury_zakupowe_{month:02}_{year}.zip"));

        self.cache
            .sync_month(&self.client, from, to, force_refresh)
            .await?;

        let mut pending = Vec::new();
        let sales_files = self
            .export_files(InvoiceSubject::Sales, from, to, &mut pending)
            .await?;
        let purchase_files = self
            .export_files(InvoiceSubject::Purchases, from, to, &mut pending)
            .await?;

        let total = sales_files.len() + purchase_files.len();
        let mut completed = total - pending.len();
        progress(completed, total);

        self.generate_pdfs(pending, true, |_, _| {
            completed += 1;
            progress(completed, total);
        })
        .await?;

        publish_archives(
            &sales_output,
            &sales_files,
            &purchase_output,
            &purchase_files,
        )?;

        Ok(MonthlyExport {
            archives: vec![sales_output, purchase_output],
            sales_count: sales_files.len(),
            purchase_count: purchase_files.len(),
        })
    }
}

#[must_use]
pub fn invoice_period_start(now: DateTime<Utc>, days: u16) -> DateTime<Utc> {
    now - Duration::days(i64::from(days))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pdf_queue_runs_four_jobs_at_a_time() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let jobs = (0..13).map(|_| {
            let active = active.clone();
            let peak = peak.clone();

            async move {
                let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(count, Ordering::SeqCst);
                tokio::task::yield_now().await;
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            }
        });

        let mut completed = 0;
        run_pdf_jobs(jobs, |()| completed += 1).await.unwrap();

        assert_eq!(peak.load(Ordering::SeqCst), 4);
        assert_eq!(completed, 13);
    }

    #[tokio::test]
    async fn failed_pdf_job_stops_scheduling_and_drains_running_jobs() {
        let jobs = (0..10).map(|index| async move {
            if index == 0 {
                bail!("failed PDF");
            }

            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            Ok(index)
        });

        let mut completed = Vec::new();
        let error = run_pdf_jobs(jobs, |index| completed.push(index))
            .await
            .unwrap_err();
        completed.sort_unstable();

        assert_eq!(error.to_string(), "failed PDF");
        assert_eq!(completed, [1, 2, 3]);
    }

    #[test]
    fn failed_archive_publication_restores_previous_export() {
        let directory =
            std::env::temp_dir().join(format!("ksef-publish-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let outputs = [directory.join("sales.zip"), directory.join("purchases.zip")];
        std::fs::write(&outputs[0], b"existing").unwrap();
        std::fs::create_dir(&outputs[1]).unwrap();

        assert!(
            publish_archives(&outputs[0], &BTreeMap::new(), &outputs[1], &BTreeMap::new()).is_err()
        );
        assert!(outputs[1].is_dir());
        assert_eq!(std::fs::read(&outputs[0]).unwrap(), b"existing");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn missing_pdf_rolls_back_both_archives() {
        let directory =
            std::env::temp_dir().join(format!("ksef-zip-rollback-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let outputs = [directory.join("sales.zip"), directory.join("purchases.zip")];
        let missing = BTreeMap::from([("missing.pdf".into(), directory.join("missing.pdf"))]);

        assert!(publish_archives(&outputs[0], &BTreeMap::new(), &outputs[1], &missing).is_err());
        assert!(outputs.iter().all(|path| !path.exists()));
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn export_archive_places_pdfs_at_the_root() {
        let directory =
            std::env::temp_dir().join(format!("ksef-export-test-{}", std::process::id()));
        let contents = directory.join("contents");
        std::fs::create_dir_all(&contents).unwrap();
        std::fs::write(contents.join("invoice.pdf"), b"test").unwrap();
        let outputs = [directory.join("sales.zip"), directory.join("purchases.zip")];
        let files = BTreeMap::from([("invoice.pdf".to_string(), contents.join("invoice.pdf"))]);
        for path in &outputs {
            std::fs::write(path, b"old export").unwrap();
        }
        publish_archives(&outputs[0], &files, &outputs[1], &BTreeMap::new()).unwrap();

        let open = |path| zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        let mut archive = open(&outputs[0]);

        assert_eq!(archive.len(), 1);
        assert_eq!(
            std::io::read_to_string(archive.by_name("invoice.pdf").unwrap()).unwrap(),
            "test"
        );
        assert!(open(&outputs[1]).is_empty());
        drop(archive);

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn period_starts_the_configured_number_of_days_ago() {
        let december_tenth = DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
            .unwrap()
            .to_utc();
        let december_fifteenth = DateTime::parse_from_rfc3339("2026-12-15T12:00:00Z")
            .unwrap()
            .to_utc();

        assert_eq!(
            invoice_period_start(december_tenth, 45).to_rfc3339(),
            "2026-10-26T12:00:00+00:00"
        );

        assert_eq!(
            invoice_period_start(december_fifteenth, 10).to_rfc3339(),
            "2026-12-05T12:00:00+00:00"
        );
    }
}
