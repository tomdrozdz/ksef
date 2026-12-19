# KSeF

A read-only application for browsing and exporting KSeF invoices.

## Requirements

- A KSeF authentication certificate and its matching private key, both in PEM format, with access to the chosen NIP.
- Node.js and npm available on `PATH` for PDF generation. The app downloads and builds the PDF generator when needed.

## Setup

1. Start the app. **Ustawienia** (Settings) opens automatically on first launch.
2. Enter your **NIP**, the paths to the certificate (**Certyfikat**) and private key (**Klucz**), and the private key password (**Hasło klucza**).
3. Choose the app directory if needed, save with **Zapisz**, and refresh the invoices.

Settings are saved by default in `%USERPROFILE%\.ksef\config.toml`. The default certificate and key names are `client.crt` and `client.key` in the app directory.

The app saves the key password in Windows Credential Manager for the current Windows user, NIP and key path. To remove the saved password, clear **Hasło klucza** and click **Zapisz**.
