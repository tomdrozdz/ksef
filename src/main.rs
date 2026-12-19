#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::{Path, PathBuf};

use anyhow::Result;
use chrono::Utc;
use clap::{Args, Parser, Subcommand};
use ksef::{
    config::Config,
    invoices::{InvoiceService, SavedPdf, invoice_period_start},
};

enum InvoiceAction<'a> {
    Show,
    Pdf(Option<&'a Path>),
}

async fn run_invoices(action: InvoiceAction<'_>) -> Result<()> {
    let config = Config::new(None)?;
    let service = InvoiceService::new(&config)?;
    let to = Utc::now();
    let from = invoice_period_start(to, config.invoice_days);
    service.sync(from, to).await?;
    let invoices = service.search(from, to)?;

    match action {
        InvoiceAction::Show => {
            for invoice in &invoices {
                let number = &invoice.ksef_number;
                let xml = service.xml(number).await?;
                println!("Invoice {number}\n{xml}\n");
            }
        }
        InvoiceAction::Pdf(output) => {
            service
                .save_pdfs(&invoices, output, |number, result| match result {
                    SavedPdf::Created(path) => println!("Saved PDF: {}", path.display()),
                    SavedPdf::AlreadyExists(_) => {
                        println!("PDF already exists for invoice {number}");
                    }
                })
                .await?;
        }
    }

    if invoices.is_empty() {
        println!(
            "No issued or received invoices found since {}.",
            from.date_naive()
        );
    }

    Ok(())
}

#[derive(Args)]
struct PdfCommand {
    /// Save PDFs to this directory instead of the default invoice directories
    #[arg(long, value_name = "OUTPUT_DIRECTORY")]
    output: Option<PathBuf>,
}

impl PdfCommand {
    async fn run(&self) -> Result<()> {
        run_invoices(InvoiceAction::Pdf(self.output.as_deref())).await
    }
}

#[derive(Args)]
struct ShowCommand {}

impl ShowCommand {
    async fn run(&self) -> Result<()> {
        run_invoices(InvoiceAction::Show).await
    }
}

#[derive(Args)]
struct UpgradePdfCommand {}

impl UpgradePdfCommand {
    async fn run(&self) -> Result<()> {
        if let Some(release) = ksef::setup_pdf(&Config::app_dir()?, true).await? {
            println!("Installed PDF generator release {release}");
        }

        Ok(())
    }
}

#[derive(Subcommand)]
enum Command {
    /// Open the graphical interface
    Gui,
    /// Save invoices as PDFs
    Pdf(PdfCommand),
    /// Show invoice XML in the terminal
    Show(ShowCommand),
    /// Upgrade the PDF generator
    UpgradePdf(UpgradePdfCommand),
}

#[derive(Parser)]
#[command(version, about = "Browse and export KSeF invoices")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[tokio::main]
async fn run_cli(command: Command) -> Result<()> {
    match command {
        Command::Gui => ksef::gui::run().map_err(|error| anyhow::anyhow!(error.to_string())),
        Command::Pdf(command) => command.run().await,
        Command::Show(command) => command.run().await,
        Command::UpgradePdf(command) => command.run().await,
    }
}

fn main() -> Result<()> {
    #[cfg(windows)]
    if std::env::args_os().len() > 1 {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

        // CLI commands and clap diagnostics can reuse a terminal without creating one.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    match Cli::parse().command.unwrap_or(Command::Gui) {
        Command::Gui => ksef::gui::run().map_err(|error| anyhow::anyhow!(error.to_string())),
        command => run_cli(command),
    }
}
