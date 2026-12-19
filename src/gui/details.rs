use iced::widget::{button, column, container, responsive, row, rule, space, text, text_input};
use iced::{Color, Element, Length};

use super::{Message, view::label_font};
use crate::invoice_details::InvoiceView;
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

fn copy_field<'a>(label: &'static str, value: String, portion: u16) -> Element<'a, Message> {
    responsive(move |size| {
        let width = (value.chars().count() as f32 * 10.0 + 24.0)
            .clamp(80.0, 480.0)
            .min((size.width - 73.0).max(0.0));

        column![
            text(label).size(16).font(label_font()),
            row![
                text_input("", &value)
                    .on_input(|_| Message::Ignore)
                    .width(width),
                button("Kopiuj")
                    .width(65)
                    .on_press(Message::Copy(value.clone()))
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center)
        ]
        .spacing(5)
        .into()
    })
    .height(Length::Shrink)
    .width(Length::FillPortion(portion))
    .into()
}

pub(super) fn display_account(number: &str) -> &str {
    number.strip_prefix("PL").unwrap_or(number)
}

fn account_row<'a>(value: String, bank: String) -> Element<'a, Message> {
    responsive(move |size| {
        let column_width = ((size.width - 48.0) / 3.0).max(0.0);
        let account_width = column_width + 24.0;
        let input_width = (value.chars().count() as f32 * 10.0 + 24.0)
            .clamp(80.0, 480.0)
            .min((account_width - 81.0).max(0.0));

        let field = column![
            text("Rachunek").size(16).font(label_font()),
            row![
                text_input("", &value)
                    .on_input(|_| Message::Ignore)
                    .width(input_width),
                button("Kopiuj")
                    .width(65)
                    .on_press(Message::Copy(value.clone()))
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center)
        ]
        .spacing(5);
        row![
            container(field)
                .width(account_width)
                .padding(iced::Padding {
                    right: 8.0,
                    ..Default::default()
                }),
            detail_item("Bank", bank.clone(), 1)
        ]
        .into()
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
    let identity = column![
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
        payment = payment.push(detail_item("Rachunek", "Brak w fakturze".into(), 1));
    }

    for account in &parsed.accounts {
        payment = payment.push(account_row(
            display_account(&account.number).to_string(),
            account.bank_name.clone().unwrap_or_else(|| "—".into()),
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
        "Cena netto",
        "Netto",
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

        for (i, value) in line.iter().enumerate() {
            item = item.push(
                text(value.as_str())
                    .size(16)
                    .width(Length::FillPortion(if i == 0 { 3 } else { 1 })),
            );
        }

        products = products
            .push(container(item).padding([10, 0]))
            .push(rule::horizontal(1));
    }

    details.push(detail_card(products.into())).into()
}
