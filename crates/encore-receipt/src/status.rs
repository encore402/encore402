use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::ReceiptError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    PendingSettle,
    UnknownDoNotRepay,
    Paid,
    Escalated,
    Expired,
}

impl ReceiptStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PendingSettle => "pending_settle",
            Self::UnknownDoNotRepay => "unknown_do_not_repay",
            Self::Paid => "paid",
            Self::Escalated => "escalated",
            Self::Expired => "expired",
        }
    }
}

impl fmt::Display for ReceiptStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReceiptStatus {
    type Err = ReceiptError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending_settle" => Ok(Self::PendingSettle),
            "unknown_do_not_repay" => Ok(Self::UnknownDoNotRepay),
            "paid" => Ok(Self::Paid),
            "escalated" => Ok(Self::Escalated),
            "expired" => Ok(Self::Expired),
            _ => Err(ReceiptError::InvalidStatus),
        }
    }
}
