use anyhow::Result;

fn payment_status(payment: Option<roxmltree::Node<'_, '_>>) -> &'static str {
    let Some(payment) = payment else {
        return "Brak informacji";
    };

    let field = |name| {
        payment
            .children()
            .find(|node| node.has_tag_name(name))
            .and_then(|node| node.text())
            .map(str::trim)
    };

    match (field("Zaplacono"), field("ZnacznikZaplatyCzesciowej")) {
        (Some("1"), _) => "Zapłacono",
        (_, Some("1")) => "Zapłacono w części",
        (_, Some("2")) => "Zapłacono całość w częściach",
        _ => "Brak informacji",
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct BankAccount {
    pub number: String,
    pub bank_name: Option<String>,
}

pub struct InvoiceView {
    pub invoice_type: Option<String>,
    pub sale_date: String,

    pub seller_name: String,
    pub seller_nip: String,
    pub buyer_name: String,
    pub buyer_nip: String,

    pub lines: Vec<[String; 7]>,
    pub vat: String,
    pub total: String,

    pub status: String,
    pub payment_method: String,
    pub payment_description: Option<String>,
    pub due_dates: String,
    pub accounts: Vec<BankAccount>,
}

fn child_text(node: roxmltree::Node<'_, '_>, name: &str) -> String {
    node.children()
        .find(|child| child.has_tag_name(name))
        .and_then(|child| child.text())
        .map_or_else(|| "—".to_string(), |value| value.trim().to_string())
}

fn payment_method(payment: Option<roxmltree::Node<'_, '_>>) -> (String, Option<String>) {
    let Some(payment) = payment else {
        return ("—".into(), None);
    };

    let method = child_text(payment, "FormaPlatnosci");
    let label = match method.as_str() {
        "1" => "Gotówka",
        "2" => "Karta",
        "3" => "Bon",
        "4" => "Czek",
        "5" => "Kredyt",
        "6" => "Przelew",
        "7" => "Mobilna",
        "—" => {
            let description = child_text(payment, "OpisPlatnosci");

            if !matches!(description.as_str(), "—" | "") {
                return ("Płatność inna".into(), Some(description));
            }
            "—"
        }
        other => other,
    };

    (label.to_string(), None)
}

fn bank_account(node: roxmltree::Node<'_, '_>) -> Option<BankAccount> {
    let number = node.text()?.trim();
    if number.is_empty() {
        return None;
    }

    let bank_name = node
        .parent()
        .and_then(|parent| {
            parent
                .children()
                .find(|child| child.has_tag_name("NazwaBanku"))
        })
        .and_then(|name| name.text())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);

    Some(BankAccount {
        number: number.to_string(),
        bank_name,
    })
}

fn vat_rate_label(code: &str) -> String {
    match code {
        "23" | "22" | "8" | "7" | "5" | "0" => format!("{code}%"),
        "0 KR" => "0% - KR".into(),
        "0 WDT" => "0% - WDT".into(),
        "0 EX" => "0% - EX".into(),
        _ => code.to_string(),
    }
}

fn sum_amounts(values: &[&str]) -> Option<String> {
    if values.is_empty() {
        return None;
    }

    let mut total = 0i128;

    for value in values {
        let value = value.trim();
        let negative = value.starts_with('-');
        let unsigned = value.strip_prefix('-').unwrap_or(value);
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));

        if fraction.len() > 2 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }

        let fraction = format!("{fraction:0<2}").parse::<i128>().ok()?;
        let amount = whole
            .parse::<i128>()
            .ok()?
            .checked_mul(100)?
            .checked_add(fraction)?;

        total = total.checked_add(if negative { -amount } else { amount })?;
    }

    Some(format!(
        "{}{}.{:02}",
        if total < 0 { "-" } else { "" },
        total.unsigned_abs() / 100,
        total.unsigned_abs() % 100
    ))
}

pub fn invoice_view(xml: &str) -> Result<InvoiceView> {
    let doc = roxmltree::Document::parse(xml)?;
    let fa = doc
        .descendants()
        .find(|node| node.has_tag_name("Fa"))
        .ok_or_else(|| anyhow::anyhow!("Brak danych faktury"))?;

    let payment = fa.children().find(|node| node.has_tag_name("Platnosc"));
    let (payment_method, payment_description) = payment_method(payment);
    let status = payment_status(payment).to_string();

    let due_dates = payment
        .map(|p| {
            p.descendants()
                .filter(|n| {
                    n.has_tag_name("Termin")
                        && n.parent()
                            .is_some_and(|p| p.has_tag_name("TerminPlatnosci"))
                })
                .filter_map(|n| n.text())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "—".into());

    let accounts = payment
        .into_iter()
        .flat_map(|node| node.descendants())
        .filter(|node| node.has_tag_name("NrRB"))
        .filter_map(bank_account)
        .collect();

    let mut lines: Vec<[String; 7]> = fa
        .children()
        .filter(|n| n.has_tag_name("FaWiersz"))
        .map(|n| {
            [
                child_text(n, "P_7"),
                child_text(n, "P_8A"),
                child_text(n, "P_8B"),
                child_text(n, "P_9A"),
                child_text(n, "P_11"),
                child_text(n, "P_11Vat"),
                vat_rate_label(&child_text(n, "P_12")),
            ]
        })
        .collect();

    for order in fa.children().filter(|n| n.has_tag_name("Zamowienie")) {
        for line in order
            .children()
            .filter(|n| n.has_tag_name("ZamowienieWiersz"))
        {
            let label = if child_text(line, "StanPrzedZ") == "1" {
                "Zamówienie — przed korektą"
            } else {
                "Zamówienie"
            };

            lines.push([
                format!("{label}: {}", child_text(line, "P_7Z")),
                child_text(line, "P_8AZ"),
                child_text(line, "P_8BZ"),
                child_text(line, "P_9AZ"),
                child_text(line, "P_11NettoZ"),
                child_text(line, "P_11VatZ"),
                vat_rate_label(&child_text(line, "P_12Z")),
            ]);
        }
    }

    let vat_values: Vec<_> = fa
        .children()
        .filter(|n| {
            n.is_element()
                && matches!(
                    n.tag_name().name(),
                    "P_14_1" | "P_14_2" | "P_14_3" | "P_14_4" | "P_14_5"
                )
        })
        .filter_map(|n| n.text())
        .collect();

    let vat = sum_amounts(&vat_values).unwrap_or_else(|| "—".into());

    let party = |name| {
        doc.root_element()
            .children()
            .find(|n| n.has_tag_name(name))
            .and_then(|n| n.children().find(|n| n.has_tag_name("DaneIdentyfikacyjne")))
    };

    let seller = party("Podmiot1");
    let buyer = party("Podmiot2");

    let invoice_type = match child_text(fa, "RodzajFaktury").as_str() {
        "VAT" => Some("Faktura podstawowa"),
        "ZAL" => Some("Faktura zaliczkowa"),
        "ROZ" => Some("Faktura rozliczeniowa"),
        "KOR_ROZ" => Some("Faktura korygująca rozliczeniową"),
        "KOR_ZAL" => Some("Faktura korygująca zaliczkową"),
        "KOR"
            if fa
                .children()
                .any(|node| node.has_tag_name("OkresFaKorygowanej")) =>
        {
            Some("Faktura korygująca zbiorcza (rabat)")
        }
        "KOR" => Some("Faktura korygująca"),
        "UPR" => Some("Faktura uproszczona"),
        _ => None,
    }
    .map(str::to_string);

    Ok(InvoiceView {
        invoice_type,
        sale_date: child_text(fa, "P_6"),

        seller_name: seller.map_or_else(|| "—".into(), |n| child_text(n, "Nazwa")),
        seller_nip: seller.map_or_else(|| "—".into(), |n| child_text(n, "NIP")),
        buyer_name: buyer.map_or_else(|| "—".into(), |n| child_text(n, "Nazwa")),
        buyer_nip: buyer.map_or_else(|| "—".into(), |n| child_text(n, "NIP")),

        lines,
        vat,
        total: child_text(fa, "P_15"),

        status,
        payment_method,
        payment_description,
        due_dates,
        accounts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_order_lines_and_marks_values_before_correction() {
        let xml = r#"<Faktura xmlns="urn:test"><Fa><Zamowienie>
            <ZamowienieWiersz><P_7Z>Przykładowy produkt</P_7Z><P_8AZ>szt.</P_8AZ>
                <P_8BZ>10</P_8BZ><P_9AZ>5.00</P_9AZ>
                <P_11NettoZ>50.00</P_11NettoZ><P_11VatZ>11.50</P_11VatZ>
                <P_12Z>23</P_12Z><StanPrzedZ>1</StanPrzedZ></ZamowienieWiersz>
            <ZamowienieWiersz><P_7Z>Przykładowy produkt</P_7Z><P_8BZ>8</P_8BZ>
                </ZamowienieWiersz>
        </Zamowienie></Fa></Faktura>"#;
        let lines = invoice_view(xml).unwrap().lines;

        assert_eq!(
            lines[0],
            [
                "Zamówienie — przed korektą: Przykładowy produkt",
                "szt.",
                "10",
                "5.00",
                "50.00",
                "11.50",
                "23%"
            ]
        );
        assert_eq!(lines[1][0], "Zamówienie: Przykładowy produkt");
        assert_eq!(lines[1][2], "8");
    }

    #[test]
    fn payment_methods_match_pdf_generator_labels() {
        for (code, expected) in [
            ("1", "Gotówka"),
            ("2", "Karta"),
            ("3", "Bon"),
            ("4", "Czek"),
            ("5", "Kredyt"),
            ("6", "Przelew"),
            ("7", "Mobilna"),
            ("99", "99"),
        ] {
            let xml = format!(
                "<Faktura><Fa><Platnosc><FormaPlatnosci>{code}</FormaPlatnosci></Platnosc></Fa></Faktura>"
            );

            assert_eq!(invoice_view(&xml).unwrap().payment_method, expected);
        }

        let xml = "<Faktura><Fa><Platnosc>
            <OpisPlatnosci>Inny sposób</OpisPlatnosci>
        </Platnosc></Fa></Faktura>";
        let view = invoice_view(xml).unwrap();

        assert_eq!(view.payment_method, "Płatność inna");
        assert_eq!(view.payment_description.as_deref(), Some("Inny sposób"));
    }

    #[test]
    fn invoice_type_matches_pdf_generator_header() {
        for (code, expected) in [
            ("VAT", "Faktura podstawowa"),
            ("ZAL", "Faktura zaliczkowa"),
            ("ROZ", "Faktura rozliczeniowa"),
            ("KOR", "Faktura korygująca"),
            ("KOR_ZAL", "Faktura korygująca zaliczkową"),
            ("KOR_ROZ", "Faktura korygująca rozliczeniową"),
            ("UPR", "Faktura uproszczona"),
        ] {
            let xml = format!("<Faktura><Fa><RodzajFaktury>{code}</RodzajFaktury></Fa></Faktura>");

            assert_eq!(
                invoice_view(&xml).unwrap().invoice_type.as_deref(),
                Some(expected)
            );
        }
        let xml =
            "<Faktura><Fa><RodzajFaktury>KOR</RodzajFaktury><OkresFaKorygowanej/></Fa></Faktura>";

        assert_eq!(
            invoice_view(xml).unwrap().invoice_type.as_deref(),
            Some("Faktura korygująca zbiorcza (rabat)")
        );
    }

    #[test]
    fn preserves_original_account_numbers() {
        let xml = "<Faktura><Fa><Platnosc>
            <RachunekBankowy>
                <NrRB>PL123</NrRB>
                <NazwaBanku>Bank A</NazwaBanku>
            </RachunekBankowy>
            <RachunekBankowy><NrRB>DE456</NrRB></RachunekBankowy>
        </Platnosc></Fa></Faktura>";

        assert_eq!(
            invoice_view(xml).unwrap().accounts,
            [
                BankAccount {
                    number: "PL123".into(),
                    bank_name: Some("Bank A".into())
                },
                BankAccount {
                    number: "DE456".into(),
                    bank_name: None
                }
            ]
        );
    }

    #[test]
    fn sums_recorded_vat_without_floating_point_rounding() {
        assert_eq!(sum_amounts(&["10.10", "-0.20", "3"]), Some("12.90".into()));
        assert_eq!(sum_amounts(&["0.001"]), None);
        assert_eq!(sum_amounts(&[]), None);
    }

    #[test]
    fn vat_rate_labels_match_common_pdf_labels() {
        assert_eq!(vat_rate_label("23"), "23%");
        assert_eq!(vat_rate_label("0 WDT"), "0% - WDT");
        assert_eq!(vat_rate_label("zw"), "zw");
        assert_eq!(vat_rate_label("unknown"), "unknown");
    }

    #[test]
    fn distinguishes_payment_markers_and_does_not_infer_unpaid() {
        let xml = |payment| {
            format!("<Faktura xmlns=\"urn:test\"><Fa><Platnosc>{payment}</Platnosc></Fa></Faktura>")
        };
        let paid = invoice_view(&xml(
            "<Zaplacono>1</Zaplacono><RachunekBankowy><NrRB>123</NrRB></RachunekBankowy>",
        ))
        .unwrap();

        assert_eq!(paid.status, "Zapłacono");
        assert_eq!(paid.accounts[0].number, "123");
        assert_eq!(
            invoice_view(&xml(
                "<ZnacznikZaplatyCzesciowej>1</ZnacznikZaplatyCzesciowej>"
            ))
            .unwrap()
            .status,
            "Zapłacono w części"
        );

        assert_eq!(
            invoice_view(&xml(
                "<ZnacznikZaplatyCzesciowej>2</ZnacznikZaplatyCzesciowej>"
            ))
            .unwrap()
            .status,
            "Zapłacono całość w częściach"
        );

        assert_eq!(invoice_view(&xml("")).unwrap().status, "Brak informacji");
    }
}
