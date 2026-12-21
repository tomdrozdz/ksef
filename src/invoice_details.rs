use anyhow::Result;
use roxmltree::Node;

#[derive(Debug, PartialEq, Eq)]
pub struct BankAccount {
    pub number: String,
    pub bank_name: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Settlement {
    Unspecified,
    Amount { label: String, value: String },
    Inconsistent,
}

pub struct ProductLine {
    pub name: String,
    pub unit: String,
    pub quantity: String,
    pub unit_price: String,
    pub value: String,
    pub vat: String,
    pub rate: String,
}

impl ProductLine {
    pub fn cells(&self) -> [&str; 7] {
        [
            &self.name,
            &self.unit,
            &self.quantity,
            &self.unit_price,
            &self.value,
            &self.vat,
            &self.rate,
        ]
    }
}

pub struct InvoiceView {
    pub invoice_type: Option<String>,
    pub corrected_numbers: Vec<String>,
    pub correction_reason: Option<String>,
    pub sale_date: String,

    pub seller_name: String,
    pub seller_nip: String,
    pub buyer_name: String,
    pub buyer_nip: String,

    pub lines: Vec<ProductLine>,
    pub has_gross_prices: bool,
    pub vat: String,
    pub total: String,
    pub settlement: Settlement,

    pub status: String,
    pub payment_method: String,
    pub payment_description: Option<String>,
    pub due_dates: String,
    pub accounts: Vec<BankAccount>,
}

fn optional_text<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.children()
        .find(|child| child.has_tag_name(name))
        .and_then(|child| child.text())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn child_text(node: Node<'_, '_>, name: &str) -> String {
    optional_text(node, name).unwrap_or("—").to_string()
}

fn payment_method(fa: Node<'_, '_>, payment: Option<Node<'_, '_>>) -> (String, Option<String>) {
    let code = payment.and_then(|p| optional_text(p, "FormaPlatnosci"));
    let description = match code {
        None | Some("—") => payment
            .and_then(|p| optional_text(p, "OpisPlatnosci"))
            .filter(|v| *v != "—"),
        _ => None,
    };
    let label = match code.unwrap_or("—") {
        "1" => "Gotówka",
        "2" => "Karta",
        "3" => "Bon",
        "4" => "Czek",
        "5" => "Kredyt",
        "6" => "Przelew",
        "7" => "Mobilna",
        "—" if description.is_some() => "Płatność inna",
        other => other,
    };

    let split = fa
        .children()
        .any(|n| n.has_tag_name("Adnotacje") && optional_text(n, "P_18A") == Some("1"));
    let method = match (split, label) {
        (true, "—") => "MPP".into(),
        (true, method) => format!("{method} (MPP)"),
        (false, method) => method.to_owned(),
    };

    (method, description.map(str::to_owned))
}

fn bank_account(node: Node<'_, '_>) -> Option<BankAccount> {
    let number = node.text()?.trim();
    if number.is_empty() {
        return None;
    }

    let bank_name = optional_text(node.parent()?, "NazwaBanku").map(str::to_owned);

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

#[derive(Clone, Copy)]
enum Precision {
    Exact,
    Display,
}

// Round for display only. Calculations and comparisons require exact cents.
fn parse_cents(value: &str, precision: Precision) -> Option<i128> {
    let value = value.trim();
    let unsigned = value.strip_prefix(['-', '+']).unwrap_or(value);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));

    if !whole
        .bytes()
        .chain(fraction.bytes())
        .all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let mut digits = fraction.bytes().map(|b| i128::from(b - b'0'));
    let tenths = digits.next().unwrap_or(0);
    let hundredths = digits.next().unwrap_or(0);
    let rounding = match precision {
        Precision::Exact => {
            if digits.any(|d| d != 0) {
                return None;
            }
            0
        }
        Precision::Display => i128::from(digits.next().unwrap_or(0) >= 5),
    };

    let amount = whole
        .parse::<i128>()
        .ok()?
        .checked_mul(100)?
        .checked_add(tenths * 10 + hundredths + rounding)?;

    Some(if value.starts_with('-') {
        -amount
    } else {
        amount
    })
}

fn cents(value: &str) -> Option<i128> {
    parse_cents(value, Precision::Exact)
}

fn format_amount(total: i128) -> String {
    format!(
        "{}{}.{:02}",
        if total < 0 { "-" } else { "" },
        total.unsigned_abs() / 100,
        total.unsigned_abs() % 100
    )
}

fn display_amount(value: &str) -> String {
    parse_cents(value, Precision::Display).map_or_else(|| "—".into(), format_amount)
}

fn amount_field(node: Node<'_, '_>, name: &str) -> String {
    optional_text(node, name).map_or_else(|| "—".into(), display_amount)
}

fn sum_amounts(values: &[&str]) -> Option<String> {
    if values.is_empty() {
        return None;
    }

    values
        .iter()
        .try_fold(0i128, |sum, value| sum.checked_add(cents(value)?))
        .map(format_amount)
}

fn installment_total(payment: Node<'_, '_>) -> Option<String> {
    // Missing amounts must not result in a misleading partial sum.
    let amounts: Option<Vec<_>> = payment
        .children()
        .filter(|node| node.has_tag_name("ZaplataCzesciowa"))
        .map(|node| optional_text(node, "KwotaZaplatyCzesciowej"))
        .collect();

    sum_amounts(&amounts?)
}

fn payment_status(payment: Option<Node<'_, '_>>, currency: Option<&str>) -> String {
    let Some(payment) = payment else {
        return "Brak informacji".into();
    };

    if optional_text(payment, "Zaplacono") == Some("1") {
        return match optional_text(payment, "DataZaplaty") {
            Some(date) => format!("Zapłacono ({date})"),
            None => "Zapłacono".into(),
        };
    }

    let status = match optional_text(payment, "ZnacznikZaplatyCzesciowej") {
        Some("1") => "Zapłacono w części",
        Some("2") => "Zapłacono całość w częściach",
        _ => return "Brak informacji".into(),
    };

    match (installment_total(payment), currency) {
        (Some(total), Some(code)) => format!("{status} ({total} {code})"),
        (Some(total), None) => format!("{status} ({total})"),
        (None, _) => status.into(),
    }
}

fn adjustment(node: Node<'_, '_>, entry: &str, subtotal: &str) -> Option<i128> {
    let mut entries = node.children().filter(|n| n.has_tag_name(entry)).peekable();
    let reported = optional_text(node, subtotal);

    if entries.peek().is_none() {
        return cents(reported.unwrap_or("0"));
    }

    let sum = entries.try_fold(0i128, |sum, item| {
        sum.checked_add(cents(optional_text(item, "Kwota")?)?)
    })?;

    if let Some(value) = reported
        && cents(value)? != sum
    {
        return None;
    }

    Some(sum)
}

// P_15 already includes advances and corrections. Do not subtract payment history again.
fn settlement_balance(fa: Node<'_, '_>, node: Node<'_, '_>) -> Option<i128> {
    let gross = cents(optional_text(fa, "P_15")?)?;
    let charges = adjustment(node, "Obciazenia", "SumaObciazen")?;
    let deductions = adjustment(node, "Odliczenia", "SumaOdliczen")?;

    gross.checked_add(charges)?.checked_sub(deductions)
}

fn settlement(fa: Node<'_, '_>) -> Settlement {
    let Some(node) = fa.children().find(|n| n.has_tag_name("Rozliczenie")) else {
        return Settlement::Unspecified;
    };

    if !node.children().any(|n| n.is_element()) {
        return Settlement::Unspecified;
    }

    let Some(balance) = settlement_balance(fa, node) else {
        return Settlement::Inconsistent;
    };

    let due = optional_text(node, "DoZaplaty");
    let refund = optional_text(node, "DoRozliczenia");
    let (label, amount) = match (due, refund) {
        (Some(due), None) if balance >= 0 && cents(due) == Some(balance) => ("Do zapłaty", balance),
        // A refund may be recorded as the signed balance or its positive magnitude.
        (None, Some(credit))
            if balance <= 0
                && cents(credit).map(i128::unsigned_abs) == Some(balance.unsigned_abs()) =>
        {
            ("Do rozliczenia / zwrotu", -balance)
        }
        (None, None) => ("Po obciążeniach i odliczeniach", balance),
        _ => return Settlement::Inconsistent,
    };

    let label = match optional_text(fa, "KodWaluty") {
        Some(currency) if currency != "PLN" => format!("{label} ({currency})"),
        _ => label.to_owned(),
    };

    Settlement::Amount {
        label,
        value: format_amount(amount),
    }
}

fn price_cell(show_basis: bool, net: Option<&str>, gross: Option<&str>) -> String {
    match (net.map(display_amount), gross.map(display_amount)) {
        (Some(n), Some(g)) => format!("{n} netto\n{g} brutto"),
        (None, Some(g)) => format!("{g} brutto"),
        (Some(n), None) if show_basis => format!("{n} netto"),
        (Some(n), None) => n,
        _ => "—".into(),
    }
}

// Only mark a replacement when its numbered original is present in the same section.
fn numbered_lines<'a, 'input: 'a>(
    parent: Node<'a, 'input>,
    row: &'static str,
    number: &'static str,
    marker: &'static str,
    product: &'static str,
) -> impl Iterator<Item = (Node<'a, 'input>, String)> {
    let items = parent.children().filter(move |n| n.has_tag_name(row));
    let originals: std::collections::HashSet<_> = items
        .clone()
        .filter(|n| optional_text(*n, marker) == Some("1"))
        .filter_map(|n| optional_text(n, number))
        .collect();

    items.map(move |line| {
        let name = child_text(line, product);
        let description = if optional_text(line, marker) == Some("1") {
            format!("Przed korektą: {name}")
        } else if optional_text(line, number).is_some_and(|id| originals.contains(id)) {
            format!("Po korekcie: {name}")
        } else {
            name
        };

        (line, description)
    })
}

fn product_lines(fa: Node<'_, '_>) -> (Vec<ProductLine>, bool) {
    let has_gross = fa
        .children()
        .filter(|n| n.has_tag_name("FaWiersz"))
        .any(|n| optional_text(n, "P_9B").is_some() || optional_text(n, "P_11A").is_some());
    let mut lines = Vec::new();

    for (line, name) in numbered_lines(fa, "FaWiersz", "NrWierszaFa", "StanPrzed", "P_7") {
        lines.push(ProductLine {
            name,
            unit: child_text(line, "P_8A"),
            quantity: child_text(line, "P_8B"),
            unit_price: price_cell(
                has_gross,
                optional_text(line, "P_9A"),
                optional_text(line, "P_9B"),
            ),
            value: price_cell(
                has_gross,
                optional_text(line, "P_11"),
                optional_text(line, "P_11A"),
            ),
            vat: amount_field(line, "P_11Vat"),
            rate: vat_rate_label(&child_text(line, "P_12")),
        });
    }

    for order in fa.children().filter(|n| n.has_tag_name("Zamowienie")) {
        for (line, name) in numbered_lines(
            order,
            "ZamowienieWiersz",
            "NrWierszaZam",
            "StanPrzedZ",
            "P_7Z",
        ) {
            lines.push(ProductLine {
                name,
                unit: child_text(line, "P_8AZ"),
                quantity: child_text(line, "P_8BZ"),
                unit_price: price_cell(has_gross, optional_text(line, "P_9AZ"), None),
                value: price_cell(has_gross, optional_text(line, "P_11NettoZ"), None),
                vat: amount_field(line, "P_11VatZ"),
                rate: vat_rate_label(&child_text(line, "P_12Z")),
            });
        }
    }

    (lines, has_gross)
}

fn invoice_type(fa: Node<'_, '_>) -> Option<String> {
    let collective = fa.children().any(|n| n.has_tag_name("OkresFaKorygowanej"));

    match optional_text(fa, "RodzajFaktury")? {
        "VAT" => Some("Faktura podstawowa"),
        "ZAL" => Some("Faktura zaliczkowa"),
        "ROZ" => Some("Faktura rozliczeniowa"),
        "KOR_ROZ" => Some("Faktura korygująca rozliczeniową"),
        "KOR_ZAL" => Some("Faktura korygująca zaliczkową"),
        "KOR" if collective => Some("Faktura korygująca zbiorcza (rabat)"),
        "KOR" => Some("Faktura korygująca"),
        "UPR" => Some("Faktura uproszczona"),
        _ => None,
    }
    .map(str::to_string)
}

fn vat_total(fa: Node<'_, '_>) -> String {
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

    sum_amounts(&vat_values).unwrap_or_else(|| "—".into())
}

pub fn invoice_view(xml: &str) -> Result<InvoiceView> {
    let doc = roxmltree::Document::parse(xml)?;
    let fa = doc
        .descendants()
        .find(|node| node.has_tag_name("Fa"))
        .ok_or_else(|| anyhow::anyhow!("Brak danych faktury"))?;

    let payment = fa.children().find(|node| node.has_tag_name("Platnosc"));
    let (payment_method, payment_description) = payment_method(fa, payment);

    let corrected_numbers = fa
        .children()
        .filter(|node| node.has_tag_name("DaneFaKorygowanej"))
        .filter_map(|node| optional_text(node, "NrFaKorygowanej"))
        .map(str::to_owned)
        .collect();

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

    let (lines, has_gross_prices) = product_lines(fa);

    let party = |name| {
        doc.root_element()
            .children()
            .find(|n| n.has_tag_name(name))
            .and_then(|n| n.children().find(|n| n.has_tag_name("DaneIdentyfikacyjne")))
    };

    let seller = party("Podmiot1");
    let buyer = party("Podmiot2");

    Ok(InvoiceView {
        invoice_type: invoice_type(fa),
        corrected_numbers,
        correction_reason: optional_text(fa, "PrzyczynaKorekty").map(str::to_owned),
        sale_date: child_text(fa, "P_6"),

        seller_name: seller.map_or_else(|| "—".into(), |n| child_text(n, "Nazwa")),
        seller_nip: seller.map_or_else(|| "—".into(), |n| child_text(n, "NIP")),
        buyer_name: buyer.map_or_else(|| "—".into(), |n| child_text(n, "Nazwa")),
        buyer_nip: buyer.map_or_else(|| "—".into(), |n| child_text(n, "NIP")),

        lines,
        has_gross_prices,
        vat: vat_total(fa),
        total: amount_field(fa, "P_15"),
        settlement: settlement(fa),

        status: payment_status(payment, optional_text(fa, "KodWaluty")),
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
    fn sums_only_complete_installment_amounts() {
        let status = |marker, amount: &str| {
            invoice_view(&format!("<Faktura><Fa>
            <KodWaluty>PLN</KodWaluty><Platnosc>
            <ZnacznikZaplatyCzesciowej>{marker}</ZnacznikZaplatyCzesciowej>
            <ZaplataCzesciowa><KwotaZaplatyCzesciowej>100.10</KwotaZaplatyCzesciowej></ZaplataCzesciowa>
            <ZaplataCzesciowa><KwotaZaplatyCzesciowej>{amount}</KwotaZaplatyCzesciowej></ZaplataCzesciowa>
            </Platnosc></Fa></Faktura>")).unwrap().status
        };

        assert_eq!(status(1, "20.20"), "Zapłacono w części (120.30 PLN)");
        assert_eq!(
            status(2, "20.20"),
            "Zapłacono całość w częściach (120.30 PLN)"
        );
        assert_eq!(status(1, ""), "Zapłacono w części");
        assert_eq!(status(1, "bad"), "Zapłacono w części");
    }

    #[test]
    fn rounds_prices_for_display_only() {
        assert_eq!(display_amount("1.005"), "1.01");
        assert_eq!(display_amount("-9.99999999"), "-10.00");
        assert_eq!(display_amount("-0.004"), "0.00");
        assert_eq!(display_amount("9007199254740993.1"), "9007199254740993.10");
        assert_eq!(cents("1.005"), None);

        let view = invoice_view("<Faktura><Fa><P_15>3.01</P_15>
            <FaWiersz><P_8B>3</P_8B><P_9A>0.835</P_9A><P_11>2.51</P_11><P_11Vat>0.5</P_11Vat></FaWiersz>
            <Zamowienie><ZamowienieWiersz><P_9AZ>2</P_9AZ><P_11NettoZ>4</P_11NettoZ><P_11VatZ>0</P_11VatZ></ZamowienieWiersz></Zamowienie>
            </Fa></Faktura>").unwrap();

        assert_eq!(view.total, "3.01");
        assert_eq!(view.lines[0].cells()[2..6], ["3", "0.84", "2.51", "0.50"]);
        assert_eq!(view.lines[1].cells()[3..6], ["2.00", "4.00", "0.00"]);
    }

    #[test]
    fn gross_lines_do_not_replace_the_correction_amount() {
        let view = invoice_view("<Faktura><Fa><P_15>-754.00</P_15><P_15ZK>35099.98</P_15ZK>
            <FaWiersz><NrWierszaFa>1</NrWierszaFa><P_7>A</P_7><P_9B>1.23456789</P_9B><P_11A>123</P_11A><StanPrzed>1</StanPrzed></FaWiersz>
            <FaWiersz><NrWierszaFa>1</NrWierszaFa><P_7>B</P_7><P_11>-100</P_11><P_11A>-123</P_11A></FaWiersz>
            </Fa></Faktura>").unwrap();

        assert_eq!(view.total, "-754.00");
        assert_eq!(view.settlement, Settlement::Unspecified);
        assert!(view.has_gross_prices);
        assert_eq!(view.lines[0].name, "Przed korektą: A");
        assert_eq!(view.lines[0].unit_price, "1.23 brutto");
        assert_eq!(view.lines[0].value, "123.00 brutto");
        assert_eq!(view.lines[1].name, "Po korekcie: B");
        assert_eq!(view.lines[1].value, "-100.00 netto\n-123.00 brutto");
    }

    #[test]
    fn ministry_overpayment_example_shows_a_positive_refund() {
        let view = invoice_view(
            "<Faktura><Fa><P_15>246</P_15><Rozliczenie>
            <Obciazenia><Kwota>17</Kwota></Obciazenia><SumaObciazen>17</SumaObciazen>
            <Odliczenia><Kwota>300</Kwota></Odliczenia><SumaOdliczen>300</SumaOdliczen>
            <DoRozliczenia>37</DoRozliczenia></Rozliczenie></Fa></Faktura>",
        )
        .unwrap();

        assert_eq!(
            view.settlement,
            Settlement::Amount {
                label: "Do rozliczenia / zwrotu".into(),
                value: "37.00".into(),
            }
        );
    }

    #[test]
    fn shows_settlements_that_repeat_gross() {
        for fields in [
            "<DoZaplaty>100.1</DoZaplaty>",
            "<SumaObciazen>5</SumaObciazen><SumaOdliczen>5</SumaOdliczen>",
        ] {
            let xml = format!(
                "<Faktura><Fa><P_15>100.10</P_15><Rozliczenie>{fields}</Rozliczenie></Fa></Faktura>"
            );
            assert!(matches!(invoice_view(&xml).unwrap().settlement,
                Settlement::Amount { value, .. } if value == "100.10"));
        }
    }

    #[test]
    fn checks_settlement_without_double_counting_subtotals_or_payments() {
        let result = |fields: &str| {
            invoice_view(&format!("<Faktura><Fa><KodWaluty>PLN</KodWaluty>
            <P_15>100.10</P_15><Rozliczenie>{fields}</Rozliczenie>
            <Platnosc><ZaplataCzesciowa><KwotaZaplatyCzesciowej>25</KwotaZaplatyCzesciowej></ZaplataCzesciowa></Platnosc>
            </Fa></Faktura>")).unwrap().settlement
        };

        let entries =
            "<Obciazenia><Kwota>0.20</Kwota></Obciazenia><SumaObciazen>0.20</SumaObciazen>
            <Odliczenia><Kwota>20</Kwota></Odliczenia><Odliczenia><Kwota>5</Kwota></Odliczenia>";
        assert_eq!(
            result(entries),
            Settlement::Amount {
                label: "Po obciążeniach i odliczeniach".into(),
                value: "75.30".into()
            }
        );
        assert_eq!(
            result(&format!("{entries}<DoZaplaty>75.30</DoZaplaty>")),
            Settlement::Amount {
                label: "Do zapłaty".into(),
                value: "75.30".into()
            }
        );
        assert_eq!(
            result("<SumaOdliczen>110</SumaOdliczen><DoRozliczenia>9.90</DoRozliczenia>"),
            Settlement::Amount {
                label: "Do rozliczenia / zwrotu".into(),
                value: "9.90".into()
            }
        );
        assert_eq!(
            result("<SumaOdliczen>110</SumaOdliczen><DoRozliczenia>-9.90</DoRozliczenia>"),
            result("<SumaOdliczen>110</SumaOdliczen><DoRozliczenia>9.90</DoRozliczenia>")
        );

        for invalid in [
            "<DoZaplaty>100.11</DoZaplaty>",
            "<SumaOdliczen>110</SumaOdliczen><DoRozliczenia>-9.91</DoRozliczenia>",
            "<DoRozliczenia>100.10</DoRozliczenia>",
            "<SumaOdliczen>110</SumaOdliczen><DoZaplaty>-9.90</DoZaplaty>",
            "<Obciazenia><Kwota>2</Kwota></Obciazenia><SumaObciazen>3</SumaObciazen>",
            "<Odliczenia/>",
            "<SumaObciazen>0.001</SumaObciazen>",
        ] {
            assert_eq!(result(invalid), Settlement::Inconsistent);
        }
    }

    #[test]
    fn displays_order_lines_and_marks_values_before_correction() {
        let xml = r#"<Faktura xmlns="urn:test"><Fa><Zamowienie>
            <ZamowienieWiersz><NrWierszaZam>1</NrWierszaZam><P_7Z>Przykładowy produkt</P_7Z><P_8AZ>szt.</P_8AZ>
                <P_8BZ>10</P_8BZ><P_9AZ>5.00</P_9AZ>
                <P_11NettoZ>50.00</P_11NettoZ><P_11VatZ>11.50</P_11VatZ>
                <P_12Z>23</P_12Z><StanPrzedZ>1</StanPrzedZ></ZamowienieWiersz>
            <ZamowienieWiersz><NrWierszaZam>1</NrWierszaZam><P_7Z>Przykładowy produkt</P_7Z><P_8BZ>8</P_8BZ>
                </ZamowienieWiersz>
            <ZamowienieWiersz><NrWierszaZam>2</NrWierszaZam><P_7Z>Inny produkt</P_7Z></ZamowienieWiersz>
        </Zamowienie></Fa></Faktura>"#;
        let lines = invoice_view(xml).unwrap().lines;

        assert_eq!(
            lines[0].cells(),
            [
                "Przed korektą: Przykładowy produkt",
                "szt.",
                "10",
                "5.00",
                "50.00",
                "11.50",
                "23%"
            ]
        );
        assert_eq!(lines[1].name, "Po korekcie: Przykładowy produkt");
        assert_eq!(lines[2].name, "Inny produkt");
        assert_eq!(lines[1].quantity, "8");
    }

    #[test]
    fn displays_payment_and_correction_details() {
        let view = invoice_view(
            "<Faktura><Fa>
            <Adnotacje><P_18A>1</P_18A></Adnotacje>
            <RodzajFaktury>KOR</RodzajFaktury>
            <PrzyczynaKorekty>Zwrot</PrzyczynaKorekty>
            <DaneFaKorygowanej><NrFaKorygowanej>A</NrFaKorygowanej></DaneFaKorygowanej>
            <DaneFaKorygowanej><NrFaKorygowanej>B</NrFaKorygowanej></DaneFaKorygowanej>
            <Platnosc><Zaplacono>1</Zaplacono><DataZaplaty>2026-12-18</DataZaplaty>
            <FormaPlatnosci>6</FormaPlatnosci></Platnosc>
        </Fa></Faktura>",
        )
        .unwrap();

        assert_eq!(view.status, "Zapłacono (2026-12-18)");
        assert_eq!(view.payment_method, "Przelew (MPP)");
        assert_eq!(view.corrected_numbers, ["A", "B"]);
        assert_eq!(view.correction_reason.as_deref(), Some("Zwrot"));

        let plain =
            invoice_view("<Faktura><Fa><Adnotacje><P_18A>2</P_18A></Adnotacje></Fa></Faktura>")
                .unwrap();
        assert_eq!(plain.payment_method, "—");
        assert!(plain.corrected_numbers.is_empty());
        assert!(plain.correction_reason.is_none());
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
