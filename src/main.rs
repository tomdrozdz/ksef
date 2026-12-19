use std::path::PathBuf;

use anyhow::Result;
use chrono::Utc;
use clap::{Args, Parser, Subcommand};
use ksef::{
    config::Config,
    invoices::{InvoiceService, SavedPdf, invoice_period_start},
};

enum InvoiceAction<'a> {
    Show,
    Pdf(Option<&'a PathBuf>),
}

async fn run_invoices(action: InvoiceAction<'_>) -> Result<()> {
    let config = Config::new(None)?;
    let service = InvoiceService::new(&config)?;
    let to = Utc::now();
    let from = invoice_period_start(to, config.invoice_days);
    service.sync(from, to).await?;
    let invoices = service.search(from, to)?;

    for invoice in &invoices {
        let number = &invoice.ksef_number;

        match &action {
            InvoiceAction::Show => {
                let xml = service.xml(number).await?;
                println!("Invoice {number}\n{xml}\n");
            }
            InvoiceAction::Pdf(output) => {
                let directory = match output {
                    Some(directory) => (*directory).clone(),
                    None => service.default_invoice_directory(invoice)?,
                };

                match service.save_pdf(number, &directory).await? {
                    SavedPdf::Created(path) => println!("Saved PDF: {}", path.display()),
                    SavedPdf::AlreadyExists(_) => {
                        println!("PDF already exists for invoice {number}");
                    }
                }
            }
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
        run_invoices(InvoiceAction::Pdf(self.output.as_ref())).await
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
    match Cli::parse().command.unwrap_or(Command::Gui) {
        Command::Gui => ksef::gui::run().map_err(|error| anyhow::anyhow!(error.to_string())),
        command => run_cli(command),
    }
}
