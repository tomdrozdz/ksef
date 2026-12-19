use super::database::{open_database, query_state, save_index};
use super::{Coverage, Index, InvoiceCache, Range, Timestamp};
use crate::client::{InvoiceSubject, KsefClient};
use anyhow::{Context, Result, bail};
use chrono::Utc;

pub(super) fn split_range(range: Range) -> Vec<Range> {
    let mut result = Vec::new();
    let mut from = range.from;

    while from < range.to {
        let to = (from + chrono::Duration::days(100)).min(range.to);
        result.push(Range { from, to });
        from = to;
    }

    result
}

impl InvoiceCache {
    fn covered_at(
        &self,
        range: Range,
        now: Timestamp,
        lifetime: chrono::Duration,
    ) -> Result<Option<Timestamp>> {
        let mut latest = None;
        let db = open_database(&self.directory)?;
        for subject in InvoiceSubject::ALL {
            let state = query_state(&db, subject.role_name())?;
            let Some(checked_at) = state
                .coverage
                .iter()
                .filter(|entry| entry.covers(range, now, lifetime))
                .map(|entry| entry.checked_at)
                .max()
            else {
                return Ok(None);
            };

            latest = latest.max(Some(checked_at));
        }
        Ok(latest)
    }

    pub(super) fn month_covered(
        &self,
        from: Timestamp,
        to: Timestamp,
        now: Timestamp,
    ) -> Result<bool> {
        let lifetime = if to > now {
            chrono::Duration::minutes(15)
        } else {
            chrono::Duration::hours(24)
        };

        Ok(self
            .covered_at(Range { from, to }, now, lifetime)?
            .is_some())
    }

    // Publish both roles and all windows together, after every XML download succeeds.
    pub(super) fn publish_range(
        &self,
        requested: Range,
        started_at: Timestamp,
        pending: Vec<(&str, Index)>,
    ) -> Result<()> {
        let finished = Utc::now();
        let mut db = open_database(&self.directory)?;
        let transaction = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        for (role, mut index) in pending {
            let state = query_state(&transaction, role)?;
            index.coverage = state.coverage;
            index.coverage.retain(|entry| {
                finished - entry.checked_at < chrono::Duration::hours(24)
                    && !(requested.from <= entry.range.from && requested.to >= entry.range.to)
            });

            index
                .coverage
                .push(Coverage::completed(requested, started_at, finished));

            save_index(&transaction, role, &index)?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn recent_refresh(&self, from: Timestamp, to: Timestamp) -> Result<Option<Timestamp>> {
        let from = from
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .context("Invalid issue date")?
            .and_utc();

        self.covered_at(
            Range { from, to },
            Utc::now(),
            chrono::Duration::minutes(15),
        )
    }

    async fn fetch_range(&self, client: &KsefClient, requested: Range) -> Result<()> {
        let started_at = Utc::now();
        let mut pending = Vec::new();

        for subject in InvoiceSubject::ALL {
            let role = subject.role_name();
            let mut index = Index::default();

            for range in split_range(requested) {
                let mut offset = 0;
                let mut found = Vec::new();

                loop {
                    let page = client
                        .query_metadata(subject, range.from, range.to, offset, "Issue")
                        .await?;

                    if page.is_truncated {
                        bail!("KSeF truncated the invoice results; use a narrower date range");
                    }

                    found.extend(page.invoices);

                    if !page.has_more {
                        break;
                    }

                    offset += 1;
                }

                self.cache_xml_batch(client, subject, range.from, range.to, "Issue", &found)
                    .await?;

                for invoice in found {
                    index.invoices.insert(invoice.ksef_number.clone(), invoice);
                }
            }
            pending.push((role, index));
        }

        self.publish_range(requested, started_at, pending)
    }

    pub async fn sync(&self, client: &KsefClient, from: Timestamp, to: Timestamp) -> Result<()> {
        let from = from
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .context("Invalid issue date")?
            .and_utc();

        if self.recent_refresh(from, to)?.is_some() {
            return Ok(());
        }

        self.fetch_range(client, Range { from, to }).await
    }

    pub async fn sync_month(
        &self,
        client: &KsefClient,
        from: Timestamp,
        to: Timestamp,
        force: bool,
    ) -> Result<()> {
        let now = Utc::now();
        if !force && self.month_covered(from, to, now)? {
            return Ok(());
        }

        self.fetch_range(client, Range { from, to }).await
    }
}
