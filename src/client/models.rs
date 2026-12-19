use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Serialize)]
pub enum InvoiceSubject {
    #[serde(rename = "Subject1")]
    Sales,
    #[serde(rename = "Subject2")]
    Purchases,
}

impl InvoiceSubject {
    pub const ALL: [Self; 2] = [Self::Sales, Self::Purchases];

    pub fn from_sales(sales: bool) -> Self {
        if sales { Self::Sales } else { Self::Purchases }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceMetadata {
    pub ksef_number: String,
    pub permanent_storage_date: chrono::DateTime<chrono::Utc>,

    pub invoice_number: Option<String>,
    pub invoice_type: Option<String>,
    pub issue_date: Option<chrono::NaiveDate>,

    pub seller: Option<InvoiceSeller>,
    pub buyer: Option<InvoiceBuyer>,

    pub net_amount: Option<f64>,
    pub vat_amount: Option<f64>,
    pub gross_amount: Option<f64>,
    pub currency: Option<String>,

    #[serde(skip)]
    pub cached_counterparty_name: Option<String>,
}

impl InvoiceMetadata {
    #[must_use]
    pub fn counterparty_name(&self, sales: bool) -> Option<&str> {
        if sales {
            self.buyer.as_ref()?.name.as_deref()
        } else {
            self.seller.as_ref()?.name.as_deref()
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InvoiceSeller {
    pub nip: Option<String>,
    pub name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InvoiceBuyer {
    pub name: Option<String>,
    pub identifier: Option<BuyerIdentifier>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BuyerIdentifier {
    pub value: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoicePage {
    pub has_more: bool,
    pub is_truncated: bool,
    pub invoices: Vec<InvoiceMetadata>,
}
