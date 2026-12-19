use super::{Index, Timestamp};
use crate::client::InvoiceMetadata;
use anyhow::Result;
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

const SCHEMA_VERSION: i64 = 2;

pub(super) fn open_database(directory: &Path) -> Result<Connection> {
    let db = Connection::open(directory.join("cache.sqlite"))?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;

    Ok(db)
}

fn backup_database(directory: &Path) -> Result<()> {
    let path = directory.join("cache.sqlite");
    let backup = directory.join(format!(
        "cache-previous-{}-{}.sqlite",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::rename(path, backup)?;

    Ok(())
}

fn initialize_database_inner(directory: &Path) -> Result<()> {
    let db = open_database(directory)?;
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let integrity: String = db.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
    let incompatible = version != 0 && version != SCHEMA_VERSION;

    if integrity != "ok" || incompatible {
        drop(db);
        backup_database(directory)?;

        return initialize_database_inner(directory);
    }

    db.execute_batch(
        "BEGIN IMMEDIATE;

        CREATE TABLE IF NOT EXISTS invoices (
            role TEXT NOT NULL,
            number TEXT NOT NULL,
            issue_date TEXT,
            data TEXT NOT NULL,
            PRIMARY KEY(role, number)
        );
        CREATE INDEX IF NOT EXISTS invoices_issue_date ON invoices(role, issue_date);
        CREATE INDEX IF NOT EXISTS invoices_number ON invoices(number);

        CREATE TABLE IF NOT EXISTS query_state (
            role TEXT PRIMARY KEY,
            data TEXT NOT NULL
        );
        PRAGMA user_version = 2;
        COMMIT;",
    )?;

    Ok(())
}

pub(super) fn initialize_database(directory: &Path) -> Result<()> {
    static INITIALIZED: LazyLock<Mutex<BTreeSet<PathBuf>>> = LazyLock::new(Mutex::default);
    let directory = directory.canonicalize()?;
    let mut initialized = INITIALIZED
        .lock()
        .map_err(|_| anyhow::anyhow!("Cache initialization lock is unavailable"))?;

    // A deleted or incompatible database must still go through recovery.
    if initialized.contains(&directory) {
        let db = open_database(&directory)?;
        let version = db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0));

        if matches!(version, Ok(SCHEMA_VERSION)) {
            return Ok(());
        }

        initialized.remove(&directory);
    }

    match initialize_database_inner(&directory) {
        Err(error)
            if matches!(
                error.downcast_ref::<rusqlite::Error>(),
                Some(rusqlite::Error::SqliteFailure(code, _))
                    if matches!(code.code, rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
            ) =>
        {
            backup_database(&directory)?;
            initialize_database_inner(&directory)
        }
        result => result,
    }?;

    initialized.insert(directory);

    Ok(())
}

pub(super) fn query_state(db: &Connection, role: &str) -> Result<Index> {
    let state: Option<String> = db
        .query_row(
            "SELECT data FROM query_state WHERE role = ?1",
            [role],
            |row| row.get(0),
        )
        .optional()?;

    Ok(state
        .map(|value| serde_json::from_str(&value))
        .transpose()?
        .unwrap_or_default())
}

#[cfg(test)]
pub(super) fn read_query_state(directory: &Path, role: &str) -> Result<Index> {
    let db = open_database(directory)?;
    query_state(&db, role)
}

pub(super) fn read_invoices(
    directory: &Path,
    role: &str,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<InvoiceMetadata>> {
    let db = open_database(directory)?;
    let mut statement =
        db.prepare("SELECT data FROM invoices WHERE role = ?1 AND issue_date BETWEEN ?2 AND ?3")?;

    let rows = statement.query_map(
        params![
            role,
            from.date_naive().to_string(),
            to.date_naive().to_string()
        ],
        |row| row.get::<_, String>(0),
    )?;

    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}

pub(super) fn save_index(
    transaction: &rusqlite::Transaction<'_>,
    role: &str,
    index: &Index,
) -> Result<()> {
    for invoice in index.invoices.values() {
        transaction.execute(
            "INSERT INTO invoices(role, number, issue_date, data) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(role, number) DO UPDATE
             SET issue_date = excluded.issue_date, data = excluded.data
             WHERE invoices.issue_date IS NOT excluded.issue_date OR invoices.data != excluded.data",
            params![
                role,
                invoice.ksef_number,
                invoice.issue_date.map(|date| date.to_string()),
                serde_json::to_string(invoice)?,
            ],
        )?;
    }

    transaction.execute(
        "INSERT INTO query_state(role, data) VALUES (?1, ?2)
         ON CONFLICT(role) DO UPDATE SET data = excluded.data",
        params![role, serde_json::to_string(index)?],
    )?;

    Ok(())
}

#[cfg(test)]
pub(super) fn write_index(directory: &Path, role: &str, index: &Index) -> Result<()> {
    let mut db = open_database(directory)?;
    let transaction = db.transaction()?;
    save_index(&transaction, role, index)?;
    transaction.commit()?;
    Ok(())
}
