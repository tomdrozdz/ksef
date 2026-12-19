use iced::widget::{
    button, checkbox, column, container, mouse_area, row, rule, scrollable, space, text, text_input,
};
use iced::{Color, Element, Length};

use super::details::invoice_details_panel;
use super::{App, Field, Message, Screen};

fn visual_button_status(
    status: iced::widget::button::Status,
    show_busy: bool,
) -> iced::widget::button::Status {
    if matches!(status, iced::widget::button::Status::Disabled) && !show_busy {
        iced::widget::button::Status::Active
    } else {
        status
    }
}

pub(super) fn label_font() -> iced::Font {
    iced::Font {
        weight: iced::font::Weight::Semibold,
        ..iced::Font::default()
    }
}

fn tab(
    label: &'static str,
    sales: bool,
    selected: bool,
    (busy, show_busy): (bool, bool),
) -> Element<'static, Message> {
    let active = sales == selected;
    let mut control = button(text(label).size(16).font(label_font()))
        .width(145)
        .padding([10, 14])
        .style(move |theme, status| {
            iced::widget::button::text(theme, visual_button_status(status, show_busy))
        });

    if !busy {
        control = control.on_press(Message::Tab(sales));
    }

    let color = if active {
        Color::from_rgb8(79, 91, 220)
    } else {
        Color::from_rgb8(225, 229, 236)
    };
    column![
        control,
        container(text(""))
            .width(145)
            .height(3)
            .style(move |_| container::Style {
                background: Some(color.into()),
                ..Default::default()
            })
    ]
    .into()
}

fn action(
    label: &str,
    message: Message,
    (busy, show_busy): (bool, bool),
) -> iced::widget::Button<'_, Message> {
    let button = button(label).style(move |theme, status| {
        iced::widget::button::primary(theme, visual_button_status(status, show_busy))
    });

    if busy {
        button
    } else {
        button.on_press(message)
    }
}

impl App {
    fn settings_view(&self) -> Element<'_, Message> {
        let status = text(&self.status);
        let busy_state = (self.busy, self.busy_ui.visible);

        let field = |label: &'static str, value: String, kind| {
            column![
                text(label),
                text_input(label, &value).on_input(move |value| Message::Change(kind, value))
            ]
            .spacing(3)
        };

        let fields = column![
            text("Ustawienia").size(28),
            field("NIP", self.draft.nip.clone(), Field::Nip),
            field(
                "Certyfikat",
                self.draft.crt_path.display().to_string(),
                Field::Certificate
            ),
            field(
                "Klucz",
                self.draft.key_path.display().to_string(),
                Field::Key
            ),
            text("Hasło klucza"),
            text_input("Hasło klucza", &self.draft.key_password)
                .secure(true)
                .on_input(|value| Message::Change(Field::Password, value)),
            field(
                "Katalog aplikacji",
                self.draft.app_dir.display().to_string(),
                Field::AppDir
            ),
            text("Liczba dni wyświetlanych faktur"),
            text_input("45", &self.invoice_days).on_input(Message::InvoiceDays),
            row![
                button("Zapisz").on_press(Message::Save),
                action("Wróć", Message::Back, (false, false)),
                action("Aktualizuj generator PDF", Message::Upgrade, busy_state)
            ]
            .spacing(10),
            status,
        ]
        .spacing(10)
        .padding(20);
        scrollable(fields).into()
    }

    fn export_view(&self) -> Element<'_, Message> {
        let status = text(&self.status);
        let busy_state = (self.busy, self.busy_ui.visible);

        column![
            text("Eksport faktur").size(28),
            text("Wybierz miesiąc wystawienia faktur.").size(16),
            row![
                column![
                    text("Miesiąc"),
                    text_input("MM", &self.month)
                        .on_input(Message::Month)
                        .width(90)
                ]
                .spacing(6),
                column![
                    text("Rok"),
                    text_input("RRRR", &self.year)
                        .on_input(Message::Year)
                        .width(110)
                ]
                .spacing(6),
            ]
            .spacing(12),
            checkbox(self.force_export_refresh)
                .label("Sprawdź ponownie w KSeF")
                .on_toggle(Message::ForceExportRefresh),
            row![
                action("Eksportuj ZIP", Message::Export, busy_state),
                action("Wróć", Message::Back, (false, false))
            ]
            .spacing(10),
            status,
        ]
        .spacing(18)
        .padding(24)
        .into()
    }

    fn invoice_table(&self) -> Element<'_, Message> {
        let mut list = column![
            container(
                row![
                    text(if self.sales { "Nabywca" } else { "Sprzedawca" })
                        .size(16)
                        .font(label_font())
                        .width(Length::FillPortion(4)),
                    text("Numer faktury")
                        .size(16)
                        .font(label_font())
                        .width(Length::FillPortion(2)),
                    text("Data wysłania do KSeF")
                        .size(16)
                        .font(label_font())
                        .width(Length::FillPortion(2)),
                    text("Kwota brutto")
                        .size(16)
                        .font(label_font())
                        .width(Length::FillPortion(2)),
                    text("").width(112)
                ]
                .spacing(12)
            )
            .padding([12, 14]),
            rule::horizontal(1),
        ];

        for invoice in &self.invoices {
            let number = invoice
                .invoice_number
                .as_deref()
                .unwrap_or(&invoice.ksef_number);
            let date = invoice
                .permanent_storage_date
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string();
            let amount = invoice.gross_amount.map_or_else(
                || "—".into(),
                |amount| format!("{amount:.2} {}", invoice.currency.as_deref().unwrap_or("")),
            );

            let expanded = self.expanded.as_deref() == Some(&invoice.ksef_number);
            let pdf_job = self
                .pdf_jobs
                .get(&(invoice.ksef_number.clone(), self.sales));
            let pdf_busy = (pdf_job.is_some(), pdf_job.is_some_and(|job| job.visible));

            let party = invoice
                .counterparty_name(self.sales)
                .or(invoice.cached_counterparty_name.as_deref())
                .unwrap_or("—");

            let invoice_row = row![
                text(party).width(Length::FillPortion(4)),
                text(number).width(Length::FillPortion(2)),
                text(date).width(Length::FillPortion(2)),
                text(amount).width(Length::FillPortion(2)),
                text(if expanded { "▴" } else { "▾" }).width(12),
                action(
                    "PDF",
                    Message::OpenPdf(invoice.ksef_number.clone()),
                    pdf_busy
                )
                .width(88)
            ]
            .spacing(12)
            .align_y(iced::Alignment::Center);

            let row_container = container(invoice_row)
                .width(Length::Fill)
                .padding([10, 14])
                .style(move |_| container::Style {
                    background: expanded.then_some(Color::from_rgb8(207, 225, 247).into()),
                    ..Default::default()
                });

            let clickable = mouse_area(row_container)
                .on_press(Message::ToggleDetails(invoice.ksef_number.clone()))
                .interaction(iced::mouse::Interaction::Pointer);

            if expanded {
                let details = invoice_details_panel(invoice, self.details.as_ref(), self.sales);
                list = list.push(
                    container(column![
                        clickable,
                        container(details)
                            .width(Length::Fill)
                            .padding([16, 20])
                            .style(|_| container::Style {
                                background: Some(Color::from_rgb8(235, 242, 251).into()),
                                ..Default::default()
                            }),
                    ])
                    .width(Length::Fill)
                    .padding(3)
                    .style(|_| container::Style {
                        background: Some(Color::from_rgb8(45, 93, 157).into()),
                        border: iced::border::rounded(4)
                            .width(3)
                            .color(Color::from_rgb8(45, 93, 157)),
                        ..Default::default()
                    }),
                );
            } else {
                list = list.push(container(clickable).width(Length::Fill).padding(3));
            }
            list = list.push(rule::horizontal(1));
        }

        if self.invoices.is_empty() {
            list = list.push(
                container(text("Brak faktur. Kliknij Odśwież, aby pobrać dane.")).padding(20),
            );
        }

        // Iced hides its scrollbar when the content fits. Keep a track
        // behind it and reserve its width so the list never shifts.
        let scrollbar_track = row![
            space().width(Length::Fill),
            container(space().width(10).height(Length::Fill))
                .height(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Color::from_rgb8(225, 230, 238).into()),
                    ..Default::default()
                })
        ]
        .height(Length::Fill);

        let padded_list = container(list).width(Length::Fill).padding(iced::Padding {
            right: 14.0,
            ..iced::Padding::ZERO
        });

        let table_content = iced::widget::Stack::new()
            .push(scrollable(padded_list).height(Length::Fill))
            .push_under(scrollbar_track);

        container(table_content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Color::WHITE.into()),
                border: iced::border::rounded(8)
                    .width(1.5)
                    .color(Color::from_rgb8(135, 151, 174)),
                ..Default::default()
            })
            .into()
    }

    fn invoices_view(&self) -> Element<'_, Message> {
        let status = text(&self.status);
        let busy_state = (self.busy, self.busy_ui.visible);
        let table = self.invoice_table();

        let mut content = column![
            row![
                container(
                    row![
                        tab("Zakupowe", false, self.sales, (false, false)),
                        tab("Sprzedażowe", true, self.sales, (false, false))
                    ]
                    .spacing(8)
                )
                .width(Length::Fill),
                action("Odśwież", Message::Refresh, busy_state),
                action("Eksport", Message::OpenExport, (false, false)),
                action("Ustawienia", Message::Settings, busy_state)
            ]
            .spacing(12)
            .align_y(iced::Alignment::Center),
            table
        ]
        .spacing(12)
        .padding(iced::Padding {
            top: 12.0,
            right: 24.0,
            bottom: 24.0,
            left: 24.0,
        });

        if !self.status.is_empty() {
            content =
                content.push(container(scrollable(status).height(Length::Shrink)).max_height(72));
        }

        content.into()
    }

    pub(super) fn view(&self) -> Element<'_, Message> {
        let content = match self.screen {
            Screen::Settings => self.settings_view(),
            Screen::Export => self.export_view(),
            Screen::Invoices => self.invoices_view(),
        };

        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}
