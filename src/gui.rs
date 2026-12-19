mod details;
mod update;
mod view;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{Datelike, Utc};
use iced::{Task, Theme};
use serde::{Deserialize, Serialize};

use crate::config::{Config, Renderer};
use crate::invoice_details::InvoiceView;
use crate::invoices::{InvoiceMetadata, InvoiceService, invoice_period_start};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WindowState {
    size: (f32, f32),
    position: Option<(f32, f32)>,
    maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            size: (1280.0, 720.0),
            position: None,
            maximized: false,
        }
    }
}

impl WindowState {
    fn path() -> Option<std::path::PathBuf> {
        dirs::config_dir().map(|directory| directory.join("ksef").join("window.json"))
    }

    fn load() -> Self {
        Self::path()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|state| {
                state.size.0.is_finite()
                    && state.size.1.is_finite()
                    && state.size.0 >= 100.0
                    && state.size.1 >= 100.0
                    && state
                        .position
                        .is_none_or(|(x, y)| x.is_finite() && y.is_finite())
            })
            .unwrap_or_default()
    }

    fn settings(&self) -> iced::window::Settings {
        iced::window::Settings {
            size: iced::Size::new(self.size.0, self.size.1),
            position: self
                .position
                .map_or(iced::window::Position::Default, |(x, y)| {
                    iced::window::Position::Specific(iced::Point::new(x, y))
                }),
            maximized: self.maximized,
            exit_on_close_request: false,
            ..Default::default()
        }
    }

    fn save(&self) {
        let result = (|| -> anyhow::Result<()> {
            let path = Self::path()
                .ok_or_else(|| anyhow::anyhow!("Configuration directory unavailable"))?;
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, serde_json::to_vec(self)?)?;

            Ok(())
        })();

        if let Err(error) = result {
            log::warn!("Could not save window state: {error:#}");
        }
    }
}

struct App {
    service: Option<Arc<InvoiceService>>,
    invoice_days: String,
    draft: Config,
    config: Config,

    window_state: WindowState,
    screen: Screen,

    status: String,
    busy: bool,
    busy_ui: BusyUi,

    sales: bool,
    invoices: Vec<InvoiceMetadata>,
    invoices_generation: u64,

    expanded: Option<String>,
    details: Option<Result<InvoiceView, String>>,
    details_generation: u64,

    pdf_jobs: BTreeMap<(String, bool), PdfJob>,
    pdf_generation: u64,

    year: String,
    month: String,
    force_export_refresh: bool,
}

#[derive(Default)]
struct BusyUi {
    generation: u64,
    visible: bool,
    pending_status: Option<String>,
}

struct PdfJob {
    generation: u64,
    visible: bool,
}

#[derive(Clone, Copy)]
enum Screen {
    Invoices,
    Settings,
    Export,
}

#[derive(Clone, Copy, Debug)]
enum Field {
    Nip,
    AppDir,
    Certificate,
    Key,
    Password,
}

#[derive(Clone, Debug)]
struct LoadedDetails {
    invoice: InvoiceMetadata,
    xml: String,
    warning: Option<String>,
}

#[derive(Clone, Copy, Debug)]
enum LoadReason {
    Tab,
    Refresh,
    Export,
}

type TaskResult<T> = Result<T, String>;

#[derive(Clone, Debug)]
enum Message {
    WindowEvent(iced::window::Id, iced::window::Event),
    WindowChanged(iced::window::Event, bool),
    WindowClosing(iced::window::Id, bool),
    Settings,
    Back,
    Change(Field, String),
    Save,
    Refresh,
    Upgrade,
    OpenPdf(String),
    ToggleDetails(String),
    Details(u64, String, TaskResult<LoadedDetails>),
    Tab(bool),
    Copy(String),
    Ignore,
    Month(String),
    Year(String),
    InvoiceDays(String),
    ForceExportRefresh(bool),
    Export,
    OpenExport,
    Refreshed(TaskResult<()>),
    InvoicesLoaded(u64, LoadReason, TaskResult<Vec<InvoiceMetadata>>),
    ExportProgress(String),
    Exported(TaskResult<String>),
    Done(TaskResult<String>),
    BusyDelayElapsed(u64),
    PdfDelayElapsed(String, bool, u64),
    PdfDone(String, bool, u64, TaskResult<String>),
}

impl App {
    fn new(config: Config, mut status: String) -> (Self, Task<Message>) {
        let now = Utc::now();
        let previous_month = now
            .date_naive()
            .checked_sub_months(chrono::Months::new(1))
            .unwrap();

        let setup =
            config.nip.is_empty() || !config.crt_path.is_file() || !config.key_path.is_file();

        let mut service = None;
        let (invoices, refresh_due) = if setup {
            if status.is_empty() {
                status = "Podaj NIP i wskaż pliki certyfikatu oraz klucza.".into();
            }
            (Vec::new(), false)
        } else {
            match InvoiceService::new(&config).and_then(|new_service| {
                let service = service.insert(Arc::new(new_service));
                let from = invoice_period_start(now, config.invoice_days);

                Ok((
                    service.search_subject(from, now, false)?,
                    service.refresh_due(from, now)?,
                ))
            }) {
                Ok(result) => result,
                Err(error) => {
                    if status.is_empty() {
                        status =
                            format!("Nie można wczytać faktur z pamięci podręcznej: {error:#}");
                    }

                    (Vec::new(), false)
                }
            }
        };

        let refresh_due = refresh_due && status.is_empty();

        (
            Self {
                service,
                invoice_days: config.invoice_days.to_string(),
                draft: config.clone(),
                config,

                window_state: WindowState::load(),
                screen: if setup {
                    Screen::Settings
                } else {
                    Screen::Invoices
                },

                status,
                busy: false,
                busy_ui: BusyUi::default(),

                sales: false,
                invoices,
                invoices_generation: 0,

                expanded: None,
                details: None,
                details_generation: 0,

                pdf_jobs: BTreeMap::new(),
                pdf_generation: 0,

                year: previous_month.year().to_string(),
                month: previous_month.month().to_string(),
                force_export_refresh: false,
            },
            if refresh_due {
                Task::done(Message::Refresh)
            } else {
                Task::none()
            },
        )
    }
}

pub fn run() -> iced::Result {
    let (config, status) = match Config::new(None) {
        Ok(config) => (config, String::new()),
        Err(error) => (
            Config::default(),
            format!("Nie można wczytać ustawień: {error:#}"),
        ),
    };

    // This runs before Iced starts its runtime or creates any threads.
    unsafe {
        match config.renderer {
            Renderer::Software => std::env::set_var("ICED_BACKEND", "tiny-skia"),
            Renderer::Gpu => {
                // Avoid LLVM shader compilation failures on older Windows drivers.
                #[cfg(windows)]
                if std::env::var_os("WGPU_BACKEND").is_none() {
                    std::env::set_var("WGPU_BACKEND", "gl");
                }

                std::env::set_var("ICED_BACKEND", "wgpu,tiny-skia");
            }
        }
    }

    let window = WindowState::load().settings();

    iced::application(
        move || App::new(config.clone(), status.clone()),
        App::update,
        App::view,
    )
    .title("KSeF")
    .theme(|_: &App| Theme::Light)
    .window(window)
    .subscription(|_: &App| {
        iced::event::listen_with(|event, _, id| match event {
            iced::Event::Window(
                event @ (iced::window::Event::Moved(_)
                | iced::window::Event::Resized(_)
                | iced::window::Event::CloseRequested),
            ) => Some(Message::WindowEvent(id, event)),
            _ => None,
        })
    })
    .run()
}

#[cfg(test)]
mod tests;
