use super::database::{read_query_state, write_index};
use super::sync::split_range;
use super::xml::xml_download_lock;
use super::*;
use crate::atomic_write;
use crate::client::KsefClient;
use chrono::Duration;

#[tokio::test]
async fn organizes_invoices_by_issue_month_and_reuses_xml_across_roles() {
    let dir = std::env::temp_dir().join(format!("ksef-layout-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();

    assert!(dir.join("invoices/123/cache.sqlite").is_file());
    let invoice: InvoiceMetadata = serde_json::from_value(serde_json::json!({
        "ksefNumber": "123-abc", "issueDate": "2026-03-15",
        "permanentStorageDate": "2026-04-02T00:00:00Z"
    }))
    .unwrap();
    let sales = cache
        .invoice_directory(&invoice, InvoiceSubject::Sales)
        .unwrap();
    let purchases = cache
        .invoice_directory(&invoice, InvoiceSubject::Purchases)
        .unwrap();

    assert_eq!(sales, dir.join("invoices/123/2026/03/sales"));
    assert_eq!(purchases, dir.join("invoices/123/2026/03/purchases"));
    std::fs::create_dir_all(&sales).unwrap();
    std::fs::write(sales.join("123-abc.xml"), "<Invoice />").unwrap();

    let client = KsefClient::new(
        reqwest::Client::new(),
        "123".into(),
        PathBuf::new(),
        PathBuf::new(),
        String::new(),
    );
    let now = Utc::now();
    let lock = xml_download_lock(&cache.directory.join("123-abc.xml")).unwrap();
    let guard = lock.lock().await;
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        cache.cache_xml_batch(
            &client,
            InvoiceSubject::Sales,
            now - Duration::days(1),
            now,
            "Issue",
            std::slice::from_ref(&invoice),
        ),
    )
    .await
    .expect("cached XML must not wait for a download lock")
    .unwrap();
    drop(guard);

    cache
        .cache_xml_batch(
            &client,
            InvoiceSubject::Purchases,
            now - Duration::days(1),
            now,
            "Issue",
            &[invoice],
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(purchases.join("123-abc.xml")).unwrap(),
        "<Invoice />"
    );

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reusing_a_database_does_not_require_a_schema_write_lock() {
    let dir = std::env::temp_dir().join(format!("ksef-reopen-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    let db = open_database(&cache.directory).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();

    InvoiceCache::new(&dir, "123").unwrap();

    db.execute_batch("ROLLBACK").unwrap();
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn incompatible_or_corrupt_database_is_preserved_and_rebuilt() {
    let dir = std::env::temp_dir().join(format!("ksef-recovery-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    let xml = cache.directory.join("2026/01/sales/123-abc.xml");
    std::fs::create_dir_all(xml.parent().unwrap()).unwrap();
    std::fs::write(&xml, "<Invoice />").unwrap();
    let db = open_database(&cache.directory).unwrap();
    db.pragma_update(None, "user_version", 999).unwrap();
    drop(db);

    InvoiceCache::new(&dir, "123").unwrap();
    std::fs::write(cache.directory.join("cache.sqlite"), b"not sqlite").unwrap();
    InvoiceCache::new(&dir, "123").unwrap();

    assert_eq!(std::fs::read_to_string(xml).unwrap(), "<Invoice />");
    let backups = std::fs::read_dir(&cache.directory)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("cache-previous-")
        })
        .count();

    assert_eq!(backups, 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn searches_using_issue_date_not_storage_date() {
    let dir = std::env::temp_dir().join(format!("ksef-issue-date-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    let invoice: InvoiceMetadata = serde_json::from_value(serde_json::json!({
        "ksefNumber": "123-abc", "issueDate": "2026-01-31",
        "permanentStorageDate": "2026-02-02T00:00:00Z"
    }))
    .unwrap();
    let mut index = Index::default();
    index.invoices.insert(invoice.ksef_number.clone(), invoice);
    write_index(&cache.directory, InvoiceSubject::Sales.role_name(), &index).unwrap();
    let from = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .to_utc();
    let to = DateTime::parse_from_rfc3339("2026-01-31T23:59:59Z")
        .unwrap()
        .to_utc();

    assert_eq!(cache.search_subject(from, to, true).unwrap().len(), 1);
    assert!(cache.search_subject(from, to, false).unwrap().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn searches_return_newest_ksef_arrivals_first() {
    let dir = std::env::temp_dir().join(format!("ksef-sort-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    let mut index = Index::default();

    for (number, date, stored) in [
        ("123-a", "2026-01-01", "2026-02-02T10:00:00Z"),
        ("123-c", "2026-02-01", "2026-02-02T09:00:00Z"),
        ("123-b", "2026-02-01", "2026-02-02T09:00:00Z"),
    ] {
        let invoice: InvoiceMetadata = serde_json::from_value(serde_json::json!({
            "ksefNumber": number, "issueDate": date,
            "permanentStorageDate": stored
        }))
        .unwrap();
        index.invoices.insert(number.into(), invoice);
    }
    write_index(&cache.directory, InvoiceSubject::Sales.role_name(), &index).unwrap();
    let from = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .to_utc();
    let to = DateTime::parse_from_rfc3339("2026-02-28T23:59:59Z")
        .unwrap()
        .to_utc();

    for invoices in [
        cache.search(from, to).unwrap(),
        cache.search_subject(from, to, true).unwrap(),
    ] {
        assert_eq!(
            invoices
                .iter()
                .map(|invoice| invoice.ksef_number.as_str())
                .collect::<Vec<_>>(),
            ["123-a", "123-b", "123-c"]
        );
    }

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unchanged_metadata_skips_updates_but_enrichment_is_saved() {
    let dir = std::env::temp_dir().join(format!("ksef-updates-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    let mut invoice: InvoiceMetadata = serde_json::from_value(serde_json::json!({
        "ksefNumber": "123-abc", "issueDate": "2026-01-15",
        "permanentStorageDate": "2026-01-16T00:00:00Z"
    }))
    .unwrap();
    let mut index = Index::default();
    index
        .invoices
        .insert(invoice.ksef_number.clone(), invoice.clone());
    write_index(&cache.directory, InvoiceSubject::Sales.role_name(), &index).unwrap();

    let db = open_database(&cache.directory).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_rewrites BEFORE UPDATE ON invoices
            WHEN OLD.data = NEW.data BEGIN SELECT RAISE(ABORT, 'redundant update'); END;",
    )
    .unwrap();
    write_index(&cache.directory, InvoiceSubject::Sales.role_name(), &index).unwrap();
    cache.update_metadata(&invoice).unwrap();

    invoice.invoice_number = Some("FV-1".into());
    index
        .invoices
        .insert(invoice.ksef_number.clone(), invoice.clone());
    write_index(&cache.directory, InvoiceSubject::Sales.role_name(), &index).unwrap();
    let data: String = db
        .query_row("SELECT data FROM invoices", [], |row| row.get(0))
        .unwrap();

    assert_eq!(data, serde_json::to_string(&invoice).unwrap());
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn partial_updates_keep_other_invoices() {
    let dir = std::env::temp_dir().join(format!("ksef-incremental-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    for number in ["123-first", "123-second"] {
        let invoice: InvoiceMetadata = serde_json::from_value(serde_json::json!({
            "ksefNumber": number, "issueDate": "2026-01-15",
            "permanentStorageDate": "2026-01-16T00:00:00Z"
        }))
        .unwrap();
        let mut index = Index::default();
        index.invoices.insert(number.into(), invoice);
        write_index(&cache.directory, InvoiceSubject::Sales.role_name(), &index).unwrap();
    }

    let from = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .to_utc();
    let to = DateTime::parse_from_rfc3339("2026-02-01T00:00:00Z")
        .unwrap()
        .to_utc();

    assert_eq!(cache.search_subject(from, to, true).unwrap().len(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn failed_update_rolls_back_metadata_and_query_state() {
    let dir = std::env::temp_dir().join(format!("ksef-transaction-test-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    let invoice: InvoiceMetadata = serde_json::from_value(serde_json::json!({
        "ksefNumber": "123-abc", "issueDate": "2026-01-31",
        "permanentStorageDate": "2026-02-02T00:00:00Z"
    }))
    .unwrap();
    let mut index = Index::default();
    index.invoices.insert(invoice.ksef_number.clone(), invoice);
    let now = Utc::now();
    let db = open_database(&cache.directory).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_state BEFORE INSERT ON query_state
             WHEN NEW.role = 'purchases'
             BEGIN SELECT RAISE(ABORT, 'test failure'); END;",
    )
    .unwrap();
    drop(db);

    let pending = vec![
        (InvoiceSubject::Sales.role_name(), index),
        (InvoiceSubject::Purchases.role_name(), Index::default()),
    ];
    let range = Range {
        from: now - Duration::days(1),
        to: now,
    };
    assert!(cache.publish_range(range, now, pending).is_err());
    let db = open_database(&cache.directory).unwrap();
    let count: i64 = db
        .query_row("SELECT count(*) FROM invoices", [], |row| row.get(0))
        .unwrap();

    assert_eq!(count, 0);
    assert!(
        read_query_state(&cache.directory, InvoiceSubject::Sales.role_name())
            .unwrap()
            .coverage
            .is_empty()
    );
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn slow_refresh_starts_cooldown_at_completion() {
    let finished = Utc::now();
    let started = finished - Duration::minutes(20);
    let from = started - Duration::days(45);
    let to = started - Duration::seconds(1);
    let query = Coverage::completed(Range { from, to }, started, finished);
    let lifetime = Duration::minutes(15);
    assert!(query.covers(Range { from, to: finished }, finished, lifetime));
    let old = Coverage::completed(
        Range {
            from,
            to: to - Duration::days(1),
        },
        started,
        finished,
    );
    assert!(!old.covers(Range { from, to: finished }, finished, lifetime));
}

#[test]
fn recent_refresh_only_suppresses_the_already_queried_tail() {
    let now = Utc::now();
    let checked = now - Duration::minutes(5);
    let range = Range {
        from: now - Duration::minutes(20),
        to: checked,
    };
    let query = Coverage::completed(range, checked, checked);
    let lifetime = Duration::minutes(15);
    assert!(query.covers(
        Range {
            from: now - Duration::minutes(10),
            to: now
        },
        now,
        lifetime
    ));
    assert!(!query.covers(
        Range {
            from: now - Duration::days(1),
            to: now
        },
        now,
        lifetime
    ));
    assert!(!query.covers(range, now + lifetime, lifetime));
}

#[test]
fn startup_refresh_requires_recent_coverage_for_both_roles() {
    let dir = std::env::temp_dir().join(format!("ksef-startup-refresh-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    let now = Utc::now();
    let from = now - Duration::days(45);
    let midnight = from.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc();

    assert_eq!(cache.recent_refresh(from, now).unwrap(), None);

    let mut state = Index {
        coverage: vec![Coverage {
            range: Range {
                from: midnight,
                to: now,
            },
            checked_at: now - Duration::minutes(1),
            through_now: true,
        }],
        ..Index::default()
    };
    write_index(&cache.directory, InvoiceSubject::Sales.role_name(), &state).unwrap();

    assert_eq!(cache.recent_refresh(from, now).unwrap(), None);
    let latest = now - Duration::seconds(15);
    state.coverage[0].checked_at = latest;
    write_index(
        &cache.directory,
        InvoiceSubject::Purchases.role_name(),
        &state,
    )
    .unwrap();

    assert_eq!(cache.recent_refresh(from, now).unwrap(), Some(latest));
    assert_eq!(
        cache.recent_refresh(from - Duration::days(1), now).unwrap(),
        None
    );

    state.coverage[0].checked_at = now - Duration::minutes(16);
    write_index(&cache.directory, InvoiceSubject::Sales.role_name(), &state).unwrap();

    assert_eq!(cache.recent_refresh(from, now).unwrap(), None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn monthly_cache_reuses_a_completed_query_without_network() {
    let dir = std::env::temp_dir().join(format!("ksef-month-cache-{}", std::process::id()));
    let cache = InvoiceCache::new(&dir, "123").unwrap();
    let now = Utc::now();
    let from = now - Duration::days(60);
    let to = now - Duration::days(30);
    for subject in InvoiceSubject::ALL {
        let mut index = Index::default();
        index.coverage.push(Coverage {
            range: Range { from, to },
            checked_at: now - Duration::hours(1),
            through_now: false,
        });
        write_index(&cache.directory, subject.role_name(), &index).unwrap();
    }
    let client = KsefClient::new(
        reqwest::Client::new(),
        "123".into(),
        PathBuf::new(),
        PathBuf::new(),
        String::new(),
    );
    cache.sync_month(&client, from, to, false).await.unwrap();
    assert!(
        !cache
            .month_covered(from - Duration::days(1), to, now)
            .unwrap()
    );
    assert!(
        !cache
            .month_covered(from, to, now + Duration::hours(24))
            .unwrap()
    );
    assert!(cache.sync_month(&client, from, to, true).await.is_err());

    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn monthly_export_includes_late_invoices_from_a_partial_refresh() {
    let dir = std::env::temp_dir().join(format!("ksef-shared-export-{}", std::process::id()));
    let config = crate::config::Config {
        nip: "123".into(),
        app_dir: dir.clone(),
        ..Default::default()
    };
    let service = crate::invoices::InvoiceService::new(&config).unwrap();
    let cache = InvoiceCache::new(&dir, &config.nip).unwrap();
    let from = "2026-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
    let to = from + Duration::days(31) - Duration::nanoseconds(1);
    let publish = |range, sales| {
        cache
            .publish_range(
                range,
                Utc::now(),
                vec![
                    (InvoiceSubject::Sales.role_name(), sales),
                    (InvoiceSubject::Purchases.role_name(), Index::default()),
                ],
            )
            .unwrap();
    };
    publish(Range { from, to }, Index::default());
    assert_eq!(
        service
            .export_month(2026, 1, &dir, false, |_, _| {})
            .await
            .unwrap()
            .sales_count,
        0
    );

    let invoice: InvoiceMetadata = serde_json::from_value(serde_json::json!({
        "ksefNumber": "123-late", "issueDate": "2026-01-31",
        "permanentStorageDate": "2026-02-02T00:00:00Z"
    }))
    .unwrap();
    let folder = service.invoice_directory(&invoice, true).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("123-late.xml"), "<Invoice/>").unwrap();
    std::fs::write(folder.join("123-late.pdf"), b"cached PDF").unwrap();

    let mut refreshed = Index::default();
    refreshed
        .invoices
        .insert(invoice.ksef_number.clone(), invoice);
    publish(
        Range {
            from: from + Duration::days(20),
            to: to + Duration::days(5),
        },
        refreshed,
    );

    assert_eq!(service.search_subject(from, to, true).unwrap().len(), 1);
    let export = service
        .export_month(2026, 1, &dir, false, |_, _| {})
        .await
        .unwrap();
    assert_eq!(export.sales_count, 1);
    let archive = zip::ZipArchive::new(std::fs::File::open(&export.archives[0]).unwrap()).unwrap();
    assert_eq!(archive.len(), 1);
    assert_eq!(
        archive.file_names().next().unwrap().unwrap(),
        "123-late.pdf"
    );
    drop(archive);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn splits_long_queries_into_adjacent_windows() {
    let from = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .to_utc();
    let windows = split_range(Range {
        from,
        to: from + Duration::days(250),
    });

    assert_eq!(windows.len(), 3);
    assert_eq!(windows[0].to, windows[1].from);
    assert_eq!(windows[1].to, windows[2].from);
    assert_eq!(windows[2].to, from + Duration::days(250));
    assert_eq!(windows[0].to - windows[0].from, Duration::days(100));
    assert_eq!(
        split_range(Range {
            from,
            to: from + Duration::days(45)
        })
        .len(),
        1
    );
}

#[test]
fn writes_atomically_and_replaces_existing_file() {
    let dir = std::env::temp_dir().join(format!("ksef-cache-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("index.json");
    atomic_write(&path, b"first").unwrap();
    atomic_write(&path, b"second").unwrap();

    assert_eq!(std::fs::read(&path).unwrap(), b"second");
    std::fs::remove_file(path).unwrap();

    std::fs::remove_dir(dir).unwrap();
}
