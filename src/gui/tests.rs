use super::details::display_account;
use super::*;

fn test_app() -> App {
    App {
        service: None,
        invoice_days: String::new(),
        draft: Config::default(),
        config: Config::default(),

        window_state: WindowState::default(),
        screen: Screen::Invoices,

        status: String::new(),
        busy: false,
        busy_ui: BusyUi::default(),

        sales: false,
        invoices: Vec::new(),
        invoices_generation: 0,

        expanded: None,
        details: None,
        details_generation: 0,

        pdf_jobs: BTreeMap::new(),
        pdf_generation: 0,

        year: String::new(),
        month: String::new(),
        force_export_refresh: false,
    }
}

fn test_invoice(number: &str) -> InvoiceMetadata {
    serde_json::from_value(serde_json::json!({
        "ksefNumber": number,
        "issueDate": "2026-01-01",
        "permanentStorageDate": "2026-01-01T10:00:00Z"
    }))
    .unwrap()
}

#[tokio::test]
async fn failed_tab_load_leaves_the_new_tab_empty() {
    let mut app = test_app();
    app.invoices.push(test_invoice("purchase"));
    app.expanded = Some("purchase".into());
    app.details = Some(Err("old details".into()));

    let _ = app.update(Message::Tab(true));

    assert!(app.sales);
    assert!(app.invoices.is_empty());
    assert!(app.expanded.is_none());
    assert!(app.details.is_none());
    let result = app.load_invoices(LoadReason::Tab).await;
    let _ = app.update(result);
    assert!(app.status.starts_with("Błąd"));
}

#[test]
fn back_discards_settings_edits() {
    let mut app = test_app();
    let _ = app.update(Message::Settings);
    let _ = app.update(Message::Change(Field::Nip, "9876543210".into()));
    let _ = app.update(Message::Change(Field::Password, "draft".into()));
    let _ = app.update(Message::InvoiceDays("12".into()));
    let _ = app.update(Message::Back);

    assert_eq!(app.config.nip, Config::default().nip);
    assert!(app.config.key_password.is_empty());
    let _ = app.update(Message::Settings);

    assert_eq!(app.draft.nip, app.config.nip);
    assert!(app.draft.key_password.is_empty());
    assert_eq!(app.invoice_days, app.config.invoice_days.to_string());
}

#[test]
fn settings_only_take_effect_after_successful_write() {
    let mut app = test_app();
    app.invoices.push(test_invoice("old"));
    app.expanded = Some("old".into());
    app.details = Some(Err("old details".into()));
    let dir = std::env::temp_dir().join(format!("ksef-settings-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    app.draft.app_dir = dir.clone();
    app.draft.nip = "9876543210".into();

    assert!(app.save_settings(Some(dir.clone())).is_err());
    assert_eq!(app.config.nip, Config::default().nip);
    assert_eq!(app.invoices.len(), 1);
    assert!(matches!(&app.details, Some(Err(error)) if error == "old details"));

    let path = dir.join("config.toml");
    app.save_settings(Some(path.clone())).unwrap();

    assert_eq!(app.config.nip, "9876543210");
    assert_eq!(Config::new(Some(path)).unwrap().nip, app.config.nip);
    assert!(app.invoices.is_empty());
    assert!(app.expanded.is_none());
    assert!(app.details.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn window_state_keeps_normal_geometry_when_maximized() {
    let mut app = test_app();
    let _ = app.update(Message::WindowChanged(
        iced::window::Event::Moved(iced::Point::new(-200.0, 100.0)),
        false,
    ));
    let _ = app.update(Message::WindowChanged(
        iced::window::Event::Resized(iced::Size::new(1500.0, 900.0)),
        false,
    ));
    let _ = app.update(Message::WindowChanged(
        iced::window::Event::Resized(iced::Size::new(1920.0, 1080.0)),
        true,
    ));
    app.window_state.maximized = true;
    let json = serde_json::to_string(&app.window_state).unwrap();
    let restored: WindowState = serde_json::from_str(&json).unwrap();

    assert_eq!(restored.size, (1500.0, 900.0));
    assert_eq!(restored.position, Some((-200.0, 100.0)));
    assert!(restored.settings().maximized);
    assert_eq!(WindowState::default().size, (1280.0, 720.0));
}

#[test]
fn busy_indicator_is_delayed_and_ignores_old_timers() {
    let mut app = test_app();
    let _task = app.update(Message::Refresh);

    assert!(app.busy);
    assert!(!app.busy_ui.visible);
    assert!(app.status.is_empty());
    let first = app.busy_ui.generation;
    let _task = app.update(Message::Refreshed(Ok(())));
    let _task = app.update(Message::Refresh);
    let second = app.busy_ui.generation;
    let _task = app.update(Message::BusyDelayElapsed(first));

    assert!(!app.busy_ui.visible);
    assert!(app.status.is_empty());
    let _task = app.update(Message::BusyDelayElapsed(second));

    assert!(app.busy_ui.visible);
    assert_eq!(app.status, "Pobieranie faktur…");
    let _task = app.update(Message::Refreshed(Ok(())));

    assert!(!app.busy_ui.visible);
}

#[test]
fn detail_results_for_a_previously_expanded_invoice_are_ignored() {
    let mut app = test_app();
    app.invoices = vec![test_invoice("123-a"), test_invoice("123-b")];
    let _task = app.update(Message::ToggleDetails("123-a".into()));
    let first = app.details_generation;
    let _task = app.update(Message::ToggleDetails("123-b".into()));
    let second = app.details_generation;
    let _task = app.update(Message::Details(
        first,
        "123-a".into(),
        Ok(LoadedDetails {
            invoice: test_invoice("123-a"),
            xml: "old".into(),
            warning: None,
        }),
    ));

    assert!(app.details.is_none());
    let _task = app.update(Message::Details(
        second,
        "123-b".into(),
        Ok(LoadedDetails {
            invoice: test_invoice("123-b"),
            xml: "<Faktura><Fa><P_15>123</P_15></Fa></Faktura>".into(),
            warning: None,
        }),
    ));

    assert!(matches!(&app.details, Some(Ok(view)) if view.total == "123.00"));
    assert!(!app.busy);
}

#[test]
fn pdf_jobs_are_independent_of_each_other_and_refresh() {
    let mut app = test_app();
    app.invoices = vec![test_invoice("123-a"), test_invoice("123-b")];
    let _task = app.update(Message::Refresh);
    let _task = app.update(Message::OpenPdf("123-a".into()));
    let _task = app.update(Message::OpenPdf("123-b".into()));
    let first = app
        .pdf_jobs
        .get(&("123-a".into(), false))
        .unwrap()
        .generation;
    let second = app
        .pdf_jobs
        .get(&("123-b".into(), false))
        .unwrap()
        .generation;

    assert_ne!(first, second);
    let _task = app.update(Message::PdfDone(
        "123-a".into(),
        false,
        first,
        Ok("done".into()),
    ));

    assert!(app.busy);
    assert!(!app.pdf_jobs.contains_key(&("123-a".into(), false)));
    assert!(app.pdf_jobs.contains_key(&("123-b".into(), false)));
    let _task = app.update(Message::PdfDelayElapsed("123-a".into(), false, first));

    assert!(!app.pdf_jobs.get(&("123-b".into(), false)).unwrap().visible);
    let _task = app.update(Message::PdfDone(
        "123-b".into(),
        false,
        second,
        Ok("done".into()),
    ));

    assert!(app.pdf_jobs.is_empty());
}

#[test]
fn old_tab_results_cannot_replace_newer_invoices_or_status() {
    let mut app = test_app();
    let _ = app.update(Message::Tab(true));
    let old = app.invoices_generation;
    let _ = app.update(Message::Tab(false));
    let _ = app.update(Message::Tab(true));
    let current = app.invoices_generation;

    let _ = app.update(Message::InvoicesLoaded(
        current,
        LoadReason::Tab,
        Ok(vec![test_invoice("new")]),
    ));
    let _ = app.update(Message::InvoicesLoaded(
        old,
        LoadReason::Tab,
        Ok(vec![test_invoice("old")]),
    ));
    let _ = app.update(Message::InvoicesLoaded(
        old,
        LoadReason::Tab,
        Err("stale".into()),
    ));

    assert_eq!(app.invoices[0].ksef_number, "new");
    assert!(app.status.is_empty());
}

#[tokio::test]
async fn refresh_completion_keeps_the_current_tab() {
    let directory =
        std::env::temp_dir().join(format!("ksef-refresh-tab-test-{}", std::process::id()));
    let mut app = test_app();
    app.config.app_dir = directory.clone();
    app.config.nip = "1234567890".into();
    app.service = Some(Arc::new(InvoiceService::new(&app.config).unwrap()));
    let now = Utc::now();
    let invoice: InvoiceMetadata = serde_json::from_value(serde_json::json!({
        "ksefNumber": "123-purchase", "issueDate": now.date_naive(),
        "permanentStorageDate": now
    }))
    .unwrap();
    let db =
        rusqlite::Connection::open(directory.join("invoices/1234567890/cache.sqlite")).unwrap();
    db.execute(
        "INSERT INTO invoices(role, number, issue_date, data) VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![
            "purchases",
            invoice.ksef_number,
            now.date_naive().to_string(),
            serde_json::to_string(&invoice).unwrap()
        ],
    )
    .unwrap();
    drop(db);

    let _task = app.update(Message::Refresh);
    let _task = app.update(Message::Tab(true));
    let _task = app.update(Message::Tab(false));
    let _task = app.update(Message::Tab(true));
    let old = app.invoices_generation;
    let _task = app.update(Message::Refreshed(Ok(())));
    let result = app.load_invoices(LoadReason::Refresh).await;
    let _ = app.update(result);
    let _ = app.update(Message::InvoicesLoaded(
        old,
        LoadReason::Tab,
        Ok(vec![test_invoice("123-stale")]),
    ));

    assert!(app.sales);
    assert!(app.invoices.is_empty());
    let _task = app.update(Message::Tab(false));

    let result = app.load_invoices(LoadReason::Tab).await;
    let _ = app.update(result);
    assert_eq!(app.invoices[0].ksef_number, "123-purchase");
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn displays_polish_account_without_country_prefix() {
    assert_eq!(display_account("PL123"), "123");
    assert_eq!(display_account("DE456"), "DE456");
}

#[test]
fn first_launch_opens_settings_without_refreshing() {
    let (app, task) = App::new(Config::default(), String::new());
    assert!(matches!(app.screen, Screen::Settings));
    assert_eq!(task.units(), 0);
}
