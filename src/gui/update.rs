use chrono::Utc;
use iced::{Task, futures::SinkExt};
use std::sync::Arc;

use super::{App, Field, LoadReason, LoadedDetails, Message, PdfJob, Screen};
use crate::invoices::{InvoiceService, SavedPdf, invoice_period_start};

impl App {
    pub(super) fn save_settings(&mut self, path: Option<std::path::PathBuf>) -> anyhow::Result<()> {
        let service = InvoiceService::new(&self.draft)?;
        let now = Utc::now();
        let from = invoice_period_start(now, self.draft.invoice_days);
        let invoices = service.search_subject(from, now, self.sales)?;

        self.draft.write(path)?;

        self.service = Some(Arc::new(service));
        self.config.clone_from(&self.draft);
        self.invoices_generation = self.invoices_generation.wrapping_add(1);
        self.invoices = invoices;
        self.expanded = None;
        self.details = None;
        self.details_generation = self.details_generation.wrapping_add(1);

        Ok(())
    }

    fn invoice_service(&self) -> anyhow::Result<Arc<InvoiceService>> {
        self.service
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Najpierw zapisz ustawienia KSeF"))
    }

    pub(super) fn load_invoices(
        &self,
        reason: LoadReason,
    ) -> impl Future<Output = Message> + use<> {
        let service = self.invoice_service();
        let days = self.config.invoice_days;
        let sales = self.sales;
        let generation = self.invoices_generation;

        async move {
            let result = tokio::task::spawn_blocking(move || {
                let now = Utc::now();
                let from = invoice_period_start(now, days);
                service?.search_subject(from, now, sales)
            })
            .await
            .map_err(anyhow::Error::from)
            .flatten()
            .map_err(|error| format!("{error:#}"));

            Message::InvoicesLoaded(generation, reason, result)
        }
    }

    fn reload_invoices(&mut self, reason: LoadReason) -> Task<Message> {
        self.invoices_generation = self.invoices_generation.wrapping_add(1);
        Task::perform(self.load_invoices(reason), std::convert::identity)
    }

    fn export_task(&self, year: i32, month: u32) -> Task<Message> {
        let Some(directory) = dirs::download_dir() else {
            return Task::done(Message::Exported(Err(
                "Nie znaleziono katalogu Pobrane".into()
            )));
        };
        let service = match self.invoice_service() {
            Ok(service) => service,
            Err(error) => return Task::done(Message::Exported(Err(format!("{error:#}")))),
        };
        let force_refresh = self.force_export_refresh;

        let messages = iced::stream::channel(100, async move |mut output| {
            let progress = |done, total| {
                let status = format!("Przygotowywanie PDF: {done}/{total}");
                let _ = output.try_send(Message::ExportProgress(status));
            };

            let result = service
                .export_month(year, month, &directory, force_refresh, progress)
                .await
                .map(|export| {
                    format!(
                        "Sprzedażowe: {}, zakupowe: {}. Archiwa zapisano w {}.",
                        export.sales_count,
                        export.purchase_count,
                        directory.display()
                    )
                })
                .map_err(|error| format!("{error:#}"));

            let _ = output.send(Message::Exported(result)).await;
        });

        Task::run(messages, std::convert::identity)
    }

    fn update_inner(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::WindowEvent(id, iced::window::Event::CloseRequested) => {
                return iced::window::is_maximized(id)
                    .map(move |maximized| Message::WindowClosing(id, maximized));
            }
            Message::WindowEvent(id, event) => {
                return iced::window::is_maximized(id)
                    .map(move |maximized| Message::WindowChanged(event.clone(), maximized));
            }
            Message::WindowChanged(event, false) => match event {
                iced::window::Event::Moved(point) => {
                    self.window_state.position = Some((point.x, point.y));
                }
                iced::window::Event::Resized(size) if size.width > 0.0 && size.height > 0.0 => {
                    self.window_state.size = (size.width, size.height);
                }
                _ => {}
            },
            Message::WindowClosing(id, maximized) => {
                self.window_state.maximized = maximized;
                self.window_state.save();

                return iced::window::close(id);
            }
            Message::BusyDelayElapsed(generation) => {
                if self.busy && generation == self.busy_ui.generation {
                    self.busy_ui.visible = true;

                    if let Some(status) = self.busy_ui.pending_status.take() {
                        self.status = status;
                    }
                }
            }
            Message::PdfDelayElapsed(number, sales, generation) => {
                if let Some(job) = self.pdf_jobs.get_mut(&(number, sales))
                    && job.generation == generation
                {
                    job.visible = true;
                }
            }
            Message::PdfDone(number, sales, generation, result) => {
                let key = (number, sales);

                if self
                    .pdf_jobs
                    .get(&key)
                    .is_some_and(|job| job.generation == generation)
                {
                    self.pdf_jobs.remove(&key);
                    self.status = result.unwrap_or_else(|error| format!("Błąd: {error}"));
                }
            }
            Message::Settings => {
                self.draft.clone_from(&self.config);
                self.invoice_days = self.config.invoice_days.to_string();

                self.screen = Screen::Settings;
                self.status.clear();
            }
            Message::Back => {
                self.screen = Screen::Invoices;
                self.status.clear();
            }
            Message::OpenExport => {
                self.screen = Screen::Export;
                self.status.clear();
            }
            Message::Copy(value) => return iced::clipboard::write(value),
            Message::Ignore | Message::WindowChanged(_, true) => {}
            Message::Tab(sales) => {
                self.invoices.clear();
                self.expanded = None;
                self.details = None;
                self.details_generation = self.details_generation.wrapping_add(1);

                self.sales = sales;
                return self.reload_invoices(LoadReason::Tab);
            }
            Message::ToggleDetails(number) => {
                self.details_generation = self.details_generation.wrapping_add(1);
                let generation = self.details_generation;

                if self.expanded.as_deref() == Some(&number) {
                    self.expanded = None;
                } else {
                    self.expanded = Some(number.clone());
                    self.details = None;

                    if let Some(invoice) = self
                        .invoices
                        .iter()
                        .find(|invoice| invoice.ksef_number == number)
                        .cloned()
                    {
                        let service = self.invoice_service();
                        let requested_number = number;

                        return Task::perform(
                            async move {
                                let result: anyhow::Result<_> = async {
                                    let service = service?;
                                    let xml = service.xml(&invoice.ksef_number).await?;
                                    let (invoice, warning) =
                                        match service.details(invoice.clone()).await {
                                            Ok(details) => (details, None),
                                            Err(error) => (
                                                invoice,
                                                Some(format!(
                                                    "Nie udało się odświeżyć metadanych: {error:#}"
                                                )),
                                            ),
                                        };

                                    Ok(LoadedDetails {
                                        invoice,
                                        xml,
                                        warning,
                                    })
                                }
                                .await;

                                result.map_err(|error| format!("{error:#}"))
                            },
                            move |result| {
                                Message::Details(generation, requested_number.clone(), result)
                            },
                        );
                    }
                }
            }
            Message::Details(generation, number, result) => {
                if generation != self.details_generation
                    || self.expanded.as_deref() != Some(number.as_str())
                {
                    return Task::none();
                }

                match result {
                    Ok(LoadedDetails {
                        invoice,
                        xml,
                        warning,
                    }) => {
                        self.details = Some(
                            crate::invoice_details::invoice_view(&xml)
                                .map_err(|error| error.to_string()),
                        );

                        if let Some(existing) = self
                            .invoices
                            .iter_mut()
                            .find(|item| item.ksef_number == invoice.ksef_number)
                        {
                            *existing = invoice;
                        }

                        if let Some(warning) = warning {
                            self.status = warning;
                        } else if !self.busy {
                            self.status.clear();
                        }
                    }
                    Err(error) => {
                        self.status = format!("Błąd pobierania szczegółów: {error}");
                        self.details = Some(Err(error));
                    }
                }
            }
            Message::Month(value) => self.month = value,
            Message::Year(value) => self.year = value,
            Message::InvoiceDays(value) => self.invoice_days = value,
            Message::ForceExportRefresh(value) => self.force_export_refresh = value,
            Message::Export => {
                let (Ok(month), Ok(year)) = (self.month.parse::<u32>(), self.year.parse::<i32>())
                else {
                    self.status = "Podaj poprawny miesiąc i rok".into();
                    return Task::none();
                };

                self.busy = true;
                self.status = "Eksportowanie faktur…".into();

                return self.export_task(year, month);
            }
            Message::Change(field, value) => match field {
                Field::Nip => self.draft.nip = value,
                Field::AppDir => self.draft.app_dir = value.into(),
                Field::Certificate => self.draft.crt_path = value.into(),
                Field::Key => self.draft.key_path = value.into(),
                Field::Password => self.draft.key_password = value,
            },
            Message::Save => {
                let days = match self.invoice_days.parse::<u16>() {
                    Ok(days) if days > 0 => days,
                    _ => {
                        self.status = "Liczba dni musi być liczbą od 1 do 65535".into();
                        return Task::none();
                    }
                };

                self.draft.invoice_days = days;

                self.status = match self.save_settings(None) {
                    Ok(()) => {
                        "Zapisano ustawienia. Odśwież faktury, aby pobrać brakujące dane.".into()
                    }
                    Err(error) => format!("Błąd zapisu ustawień: {error:#}"),
                };
            }
            Message::Refresh => {
                let days = self.config.invoice_days;
                self.busy = true;
                self.status = "Pobieranie faktur…".into();
                let service = self.invoice_service();

                return Task::perform(
                    async move {
                        let result: anyhow::Result<_> = async {
                            let service = service?;
                            let now = Utc::now();
                            let from = invoice_period_start(now, days);

                            if let Some(last) = service.recent_refresh(from, now)? {
                                let time = last.with_timezone(&chrono::Local);
                                return Ok(Message::Done(Ok(format!(
                                    "Ostatnie odświeżenie: {}",
                                    time.format("%H:%M")
                                ))));
                            }

                            service.sync(from, now).await?;
                            Ok(Message::Refreshed(Ok(())))
                        }
                        .await;

                        result.unwrap_or_else(|error| Message::Refreshed(Err(format!("{error:#}"))))
                    },
                    std::convert::identity,
                );
            }
            Message::Upgrade => {
                self.busy = true;
                self.status = "Aktualizacja generatora PDF…".into();
                let app_dir = self.config.app_dir.clone();

                return Task::perform(
                    async move {
                        let result: anyhow::Result<String> = async {
                            let release = crate::setup_pdf(&app_dir, true).await?;

                            Ok(format!(
                                "Zainstalowano generator PDF {}",
                                release.unwrap_or_default()
                            ))
                        }
                        .await;

                        result.map_err(|error| format!("{error:#}"))
                    },
                    Message::Done,
                );
            }
            Message::OpenPdf(number) => {
                let Some(invoice) = self
                    .invoices
                    .iter()
                    .find(|invoice| invoice.ksef_number == number)
                    .cloned()
                else {
                    self.status = "Nie znaleziono faktury".into();
                    return Task::none();
                };

                let sales = self.sales;
                let key = (number.clone(), sales);

                if self.pdf_jobs.contains_key(&key) {
                    return Task::none();
                }

                self.pdf_generation = self.pdf_generation.wrapping_add(1);
                let generation = self.pdf_generation;
                self.pdf_jobs.insert(
                    key,
                    PdfJob {
                        generation,
                        visible: false,
                    },
                );

                let service = self.invoice_service();
                let number_for_result = number.clone();

                return Task::batch([
                    Task::perform(
                        async move {
                            let result: anyhow::Result<String> = async {
                                let service = service?;
                                let directory = service.invoice_directory(&invoice, sales)?;
                                let path = match service
                                    .save_pdf(&invoice.ksef_number, &directory)
                                    .await?
                                {
                                    SavedPdf::Created(path) | SavedPdf::AlreadyExists(path) => path,
                                };

                                crate::pdf::open(&path).await?;

                                Ok(format!("Otworzono {}", path.display()))
                            }
                            .await;

                            result.map_err(|error| format!("{error:#}"))
                        },
                        move |result| {
                            Message::PdfDone(number_for_result.clone(), sales, generation, result)
                        },
                    ),
                    Task::perform(
                        async move {
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            number
                        },
                        move |number| Message::PdfDelayElapsed(number, sales, generation),
                    ),
                ]);
            }
            Message::Refreshed(result) => {
                self.busy = false;
                match result {
                    Ok(()) => {
                        self.status.clear();
                        return self.reload_invoices(LoadReason::Refresh);
                    }
                    Err(error) => self.status = format!("Błąd: {error}"),
                }
            }
            Message::ExportProgress(status) => {
                if self.busy_ui.visible {
                    self.status = status;
                } else {
                    self.busy_ui.pending_status = Some(status);
                }
            }
            Message::Exported(result) => {
                self.busy = false;
                self.status = result.unwrap_or_else(|error| format!("Błąd: {error}"));
                return self.reload_invoices(LoadReason::Export);
            }
            Message::InvoicesLoaded(generation, reason, result) => {
                if generation != self.invoices_generation {
                    return Task::none();
                }

                match result {
                    Ok(invoices) => {
                        self.invoices = invoices;
                        if matches!(reason, LoadReason::Refresh) {
                            self.status = format!("Pobrano {} faktur", self.invoices.len());
                        }
                    }
                    Err(error) if matches!(reason, LoadReason::Export) => {
                        self.status = format!("{} Błąd odczytu faktur: {error}", self.status);
                    }
                    Err(error) => self.status = format!("Błąd: {error}"),
                }
            }
            Message::Done(result) => {
                self.busy = false;
                self.status = result.unwrap_or_else(|error| format!("Błąd: {error}"));
            }
        }
        Task::none()
    }

    pub(super) fn update(&mut self, message: Message) -> Task<Message> {
        let was_busy = self.busy;
        let task = self.update_inner(message);

        if !was_busy && self.busy {
            self.busy_ui.generation = self.busy_ui.generation.wrapping_add(1);
            self.busy_ui.visible = false;
            self.busy_ui.pending_status = Some(std::mem::take(&mut self.status));
            let generation = self.busy_ui.generation;

            return Task::batch([
                task,
                Task::perform(
                    async move {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        generation
                    },
                    Message::BusyDelayElapsed,
                ),
            ]);
        }

        if was_busy && !self.busy {
            self.busy_ui.visible = false;
            self.busy_ui.pending_status = None;
        }

        task
    }
}
