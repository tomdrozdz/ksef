mod database;
mod sync;
mod xml;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Datelike, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::client::{InvoiceMetadata, InvoiceSubject};
use database::{initialize_database, open_database, read_invoices};

type Timestamp = DateTime<Utc>;

impl InvoiceSubject {
    fn role_name(self) -> &'static str {
        match self {
            Self::Sales => "sales",
            Self::Purchases => "purchases",
        }
    }

    fn from_role_name(key: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|subject| subject.role_name() == key)
            .context("Unknown invoice role")
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Range {
    from: Timestamp,
    to: Timestamp,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    #[serde(skip)]
    invoices: BTreeMap<String, InvoiceMetadata>,
    coverage: Vec<Coverage>,
}

#[derive(Serialize, Deserialize)]
struct Coverage {
    range: Range,
    checked_at: Timestamp,
    through_now: bool,
}

impl Coverage {
    fn completed(range: Range, started: Timestamp, finished: Timestamp) -> Self {
        Self {
            range,
            checked_at: finished,
            // A slow download should still start the cooldown when it finishes.
            through_now: range.from <= started && started - range.to < chrono::Duration::minutes(2),
        }
    }

    fn covers(&self, requested: Range, now: Timestamp, lifetime: chrono::Duration) -> bool {
        let age = now - self.checked_at;
        let recent_tail = self.through_now
            && requested.to >= self.checked_at
            && requested.to <= now
            && age < chrono::Duration::minutes(15);

        age >= chrono::Duration::zero()
            && age < lifetime
            && self.range.from <= requested.from
            && (self.range.to >= requested.to || recent_tail)
    }
}

#[derive(Clone)]
pub struct InvoiceCache {
    directory: PathBuf,
}

fn sort_invoices(invoices: &mut [InvoiceMetadata]) {
    invoices.sort_by(|left, right| {
        right
            .permanent_storage_date
            .cmp(&left.permanent_storage_date)
            .then_with(|| left.ksef_number.cmp(&right.ksef_number))
    });
}

impl InvoiceCache {
    pub fn new(app_dir: &Path, nip: &str) -> Result<Self> {
        if nip.is_empty() || !nip.bytes().all(|byte| byte.is_ascii_digit()) {
            bail!("NIP must contain only digits to use the invoice cache");
        }

        let directory = app_dir.join("invoices").join(nip);
        std::fs::create_dir_all(&directory)?;

        initialize_database(&directory)?;
        Ok(Self { directory })
    }

    pub fn invoice_directory(
        &self,
        invoice: &InvoiceMetadata,
        subject: InvoiceSubject,
    ) -> Result<PathBuf> {
        let date = invoice.issue_date.context("Invoice has no issue date")?;
        let role = subject.role_name();

        Ok(self
            .directory
            .join(format!("{:04}", date.year()))
            .join(format!("{:02}", date.month()))
            .join(role))
    }

    pub fn default_invoice_directory(&self, invoice: &InvoiceMetadata) -> Result<PathBuf> {
        let db = open_database(&self.directory)?;
        let role: String = db.query_row(
            "SELECT role FROM invoices WHERE number = ?1 ORDER BY role LIMIT 1",
            [&invoice.ksef_number],
            |row| row.get(0),
        )?;

        let subject = InvoiceSubject::from_role_name(&role)?;
        self.invoice_directory(invoice, subject)
    }

    pub fn search(&self, from: Timestamp, to: Timestamp) -> Result<Vec<InvoiceMetadata>> {
        let mut invoices = BTreeMap::new();

        for subject in InvoiceSubject::ALL {
            let role = subject.role_name();
            // The same number can occur in both roles.
            for invoice in read_invoices(&self.directory, role, from, to)? {
                invoices.insert(invoice.ksef_number.clone(), invoice);
            }
        }

        let mut invoices: Vec<_> = invoices.into_values().collect();
        sort_invoices(&mut invoices);

        Ok(invoices)
    }

    pub fn search_subject(
        &self,
        from: Timestamp,
        to: Timestamp,
        sales: bool,
    ) -> Result<Vec<InvoiceMetadata>> {
        let subject = InvoiceSubject::from_sales(sales);
        let role = subject.role_name();
        let mut invoices = read_invoices(&self.directory, role, from, to)?;

        for invoice in &mut invoices {
            if invoice.counterparty_name(sales).is_none() {
                invoice.cached_counterparty_name = self
                    .cached_xml(invoice, subject)
                    .ok()
                    .flatten()
                    .and_then(|xml| {
                        let doc = roxmltree::Document::parse(&xml).ok()?;
                        let party = if sales { "Podmiot2" } else { "Podmiot1" };
                        let element = doc
                            .root_element()
                            .children()
                            .find(|node| node.has_tag_name(party))?;
                        element
                            .descendants()
                            .find(|node| node.has_tag_name("Nazwa"))?
                            .text()
                            .map(str::to_string)
                    });
            }
        }

        sort_invoices(&mut invoices);
        Ok(invoices)
    }

    pub fn update_metadata(&self, invoice: &InvoiceMetadata) -> Result<()> {
        let db = open_database(&self.directory)?;

        db.execute(
            "UPDATE invoices SET issue_date = ?1, data = ?2
             WHERE number = ?3 AND (issue_date IS NOT ?1 OR data != ?2)",
            params![
                invoice.issue_date.map(|date| date.to_string()),
                serde_json::to_string(invoice)?,
                invoice.ksef_number
            ],
        )?;

        Ok(())
    }
}

#[cfg(test)]
mod tests;
