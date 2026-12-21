use iced::widget::{button, column, container, responsive, row, rule, space, text, text_input};
use iced::{Color, Element, Length};

use super::{Message, view::label_font};
use crate::invoice_details::{InvoiceView, Settlement};
use crate::invoices::InvoiceMetadata;

fn detail_item<'a>(label: &'static str, value: String, width: u16) -> Element<'a, Message> {
    column![
        text(label).size(16).font(label_font()),
        text(value).size(16)
    ]
    .spacing(5)
    .width(Length::FillPortion(width))
    .into()
}

fn copy_control<'a>(label: &str, value: &str, available: f32) -> Element<'a, Message> {
    const BUTTON: f32 = 65.0;
    const GAP: f32 = 8.0;
    let width = (value.chars().count() as f32 * 10.0 + 24.0)
        .clamp(80.0, 480.0)
        .min((available - BUTTON - GAP).max(0.0));

    column![
        text(label.to_owned()).size(16).font(label_font()),
        row![
            text_input("", value)
                .on_input(|_| Message::Ignore)
                .width(width),
            button("Kopiuj")
                .width(BUTTON)
                .on_press(Message::Copy(value.to_owned()))
        ]
        .spacing(GAP)
        .align_y(iced::Alignment::Center)
    ]
    .spacing(5)
    .into()
}

fn copy_field<'a>(label: impl Into<String>, value: String, portion: u16) -> Element<'a, Message> {
    let label = label.into();

    responsive(move |size| copy_control(&label, &value, size.width))
        .height(Length::Shrink)
        .width(Length::FillPortion(portion))
        .into()
}

pub(super) fn display_account(number: &str) -> &str {
    number.strip_prefix("PL").unwrap_or(number)
}

fn settlement_field<'a>(settlement: &Settlement) -> Element<'a, Message> {
    match settlement {
        Settlement::Unspecified => detail_item("Do zapłaty", "—".into(), 1),
        Settlement::Amount { label, value } => copy_field(label, value.clone(), 1),
        Settlement::Inconsistent => text("Niespójne dane rozliczenia. Sprawdź fakturę w PDF.")
            .size(16)
            .width(Length::FillPortion(1))
            .into(),
    }
}

fn account_row(
    value: String,
    bank: String,
    settlement: Option<&Settlement>,
) -> Element<'_, Message> {
    responsive(move |size| {
        let column_width = ((size.width - 48.0) / 3.0).max(0.0);
        let account_width = column_width + 24.0;
        let field = copy_control("Rachunek", &value, account_width - 8.0);

        let mut fields = row![
            container(field)
                .width(account_width)
                .padding(iced::Padding {
                    right: 8.0,
                    ..Default::default()
                }),
            detail_item("Bank", bank.clone(), 1)
        ];
        if let Some(settlement) = settlement {
            fields = fields
                .push(space().width(24))
                .push(settlement_field(settlement));
        }

        fields.into()
    })
    .height(Length::Shrink)
    .into()
}

fn detail_card(content: Element<'_, Message>) -> Element<'_, Message> {
    container(content)
        .width(Length::Fill)
        .padding(18)
        .style(|_| container::Style {
            background: Some(Color::WHITE.into()),
            border: iced::border::rounded(8)
                .width(1)
                .color(Color::from_rgb8(182, 199, 220)),
            ..Default::default()
        })
        .into()
}

pub(super) fn invoice_details_panel<'a>(
    invoice: &InvoiceMetadata,
    details: Option<&'a Result<InvoiceView, String>>,
    sales: bool,
) -> Element<'a, Message> {
    let parsed = match details {
        Some(Ok(data)) => data,
        Some(Err(error)) => {
            return text(format!("Nie można odczytać danych faktury: {error}")).into();
        }
        None => return text("Wczytywanie danych faktury…").into(),
    };

    let (name, nip, role) = if sales {
        (&parsed.buyer_name, &parsed.buyer_nip, "Nabywca")
    } else {
        (&parsed.seller_name, &parsed.seller_nip, "Sprzedawca")
    };

    let number = invoice.invoice_number.clone().unwrap_or_else(|| "—".into());
    let date = invoice
        .issue_date
        .map_or_else(|| "—".into(), |date| date.to_string());

    // Reserve both column gaps in spanning rows so every row shares the same grid.
    let mut identity = column![
        row![
            detail_item(role, name.clone(), 2),
            space().width(48),
            detail_item("NIP", nip.clone(), 1)
        ],
        row![
            detail_item("Wystawiono", date, 1),
            detail_item("Sprzedaż", parsed.sale_date.clone(), 1),
            detail_item(
                "Rodzaj",
                parsed.invoice_type.clone().unwrap_or_else(|| invoice
                    .invoice_type
                    .as_deref()
                    .unwrap_or("—")
                    .to_string()),
                1
            )
        ]
        .spacing(24),
        row![
            copy_field("Nr faktury", number, 1),
            space().width(24),
            copy_field("Nr KSeF", invoice.ksef_number.clone(), 2),
            space().width(24)
        ],
    ]
    .spacing(14);

    if !parsed.corrected_numbers.is_empty() || parsed.correction_reason.is_some() {
        let original = if parsed.corrected_numbers.is_empty() {
            space().width(Length::FillPortion(1)).into()
        } else {
            detail_item("Korekta do", parsed.corrected_numbers.join(", "), 1)
        };
        let reason = match &parsed.correction_reason {
            Some(reason) => detail_item("Przyczyna korekty", reason.clone(), 2),
            None => space().width(Length::FillPortion(2)).into(),
        };

        identity = identity.push(row![original, space().width(24), reason, space().width(24)]);
    }

    let mut payment = column![
        row![
            detail_item("Płatność", parsed.payment_method.clone(), 1),
            detail_item("Termin", parsed.due_dates.clone(), 1),
            detail_item("Status", parsed.status.clone(), 1)
        ]
        .spacing(24),
    ]
    .spacing(14);

    if let Some(description) = &parsed.payment_description {
        payment = payment.push(detail_item("Opis płatności innej", description.clone(), 1));
    }

    if parsed.accounts.is_empty() {
        payment = payment.push(
            row![
                detail_item("Rachunek", "Brak w fakturze".into(), 1),
                space().width(Length::FillPortion(1)),
                settlement_field(&parsed.settlement)
            ]
            .spacing(24),
        );
    }

    for (index, account) in parsed.accounts.iter().enumerate() {
        payment = payment.push(account_row(
            display_account(&account.number).to_string(),
            account.bank_name.clone().unwrap_or_else(|| "—".into()),
            (index == 0).then_some(&parsed.settlement),
        ));
    }

    payment = payment.push(
        row![
            copy_field(
                "Netto",
                invoice
                    .net_amount
                    .map_or_else(|| "—".into(), |amount| format!("{amount:.2}")),
                1
            ),
            copy_field("VAT łącznie", parsed.vat.clone(), 1),
            copy_field("Brutto", parsed.total.clone(), 1)
        ]
        .spacing(24),
    );

    let details = column![detail_card(identity.into()), detail_card(payment.into())].spacing(10.5);

    let headings = [
        "Produkt / usługa",
        "Jedn.",
        "Ilość",
        if parsed.has_gross_prices {
            "Cena"
        } else {
            "Cena netto"
        },
        if parsed.has_gross_prices {
            "Wartość"
        } else {
            "Netto"
        },
        "VAT",
        "Stawka",
    ];
    let mut heading = row![].spacing(8);

    for (i, title) in headings.into_iter().enumerate() {
        heading = heading.push(
            text(title)
                .size(16)
                .font(label_font())
                .width(Length::FillPortion(if i == 0 { 3 } else { 1 })),
        );
    }

    let mut products = column![container(heading).padding([8, 0]), rule::horizontal(1)];

    for line in &parsed.lines {
        let mut item = row![].spacing(8);

        for (i, value) in line.cells().into_iter().enumerate() {
            item = item.push(text(value).size(16).width(Length::FillPortion(if i == 0 {
                3
            } else {
                1
            })));
        }

        products = products
            .push(container(item).padding([10, 0]))
            .push(rule::horizontal(1));
    }

    details.push(detail_card(products.into())).into()
}
