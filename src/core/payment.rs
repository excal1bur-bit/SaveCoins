//! Payment requests and confirmation policy for wallets and merchants.
//!
//! A payment request is a human- and machine-readable string that binds a
//! destination address to an optional amount, label and note. Wallets must
//! never infer settlement from a node's balance response alone: a payment is
//! settled only when the transaction is locally SPV-verified in a validated
//! proof-of-work header and has enough confirmations for its amount.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::core::tx::{COIN, MAX_SUPPLY, is_valid_address};

/// Conservative early-beta confirmation thresholds by transferred amount.
/// These are defaults, not a guarantee: a merchant may require more.
pub const SMALL_PAYMENT_UNITS: u64 = 100 * COIN;
pub const MEDIUM_PAYMENT_UNITS: u64 = 1_000 * COIN;

/// Minimum confirmations before a wallet should treat an incoming payment as
/// settled for a given amount (in base units).
pub fn required_confirmations(amount_units: u64) -> u32 {
    if amount_units <= SMALL_PAYMENT_UNITS {
        1
    } else if amount_units <= MEDIUM_PAYMENT_UNITS {
        3
    } else {
        6
    }
}

/// Structured payment request. `amount` is in base units (1 SVC = 100,000,000).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PaymentRequest {
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<u64>,
}

impl PaymentRequest {
    pub fn new(address: impl Into<String>) -> Result<Self> {
        let address = address.into().trim().to_lowercase();
        if !is_valid_address(&address) {
            bail!("invalid SaveCoins address");
        }
        Ok(Self {
            address,
            ..Self::default()
        })
    }

    /// Canonical payment URI: `svc:<address>?amount=<units>&label=...&note=...`.
    /// Fields are emitted in fixed order and percent-encoded for query values.
    pub fn to_uri(&self) -> String {
        let mut uri = format!("svc:{}", self.address);
        let mut params = Vec::new();
        if let Some(amount) = self.amount {
            params.push(format!("amount={amount}"));
        }
        if let Some(label) = &self.label {
            params.push(format!("label={}", encode_query(label)));
        }
        if let Some(note) = &self.note {
            params.push(format!("note={}", encode_query(note)));
        }
        if let Some(created_at) = self.created_at {
            params.push(format!("created_at={created_at}"));
        }
        if !params.is_empty() {
            uri.push('?');
            uri.push_str(&params.join("&"));
        }
        uri
    }

    /// Parse a plain address, a `svc:` URI, or a JSON payment request.
    pub fn parse(input: &str) -> Result<Self> {
        let value = input.trim();
        if value.is_empty() {
            bail!("empty payment request");
        }
        if value.starts_with('{') {
            let request: Self = serde_json::from_str(value)?;
            request.validate()?;
            return Ok(request);
        }
        let without_scheme = value
            .strip_prefix("svc://")
            .or_else(|| value.strip_prefix("svc:"))
            .unwrap_or(value);
        let (address_part, query) = match without_scheme.split_once('?') {
            Some((address, query)) => (address, Some(query)),
            None => (without_scheme, None),
        };
        let address = address_part.trim().trim_start_matches("//").to_lowercase();
        let mut request = Self::new(address)?;
        if let Some(query) = query {
            for pair in query.split('&') {
                let (key, raw_value) = pair
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("malformed query parameter"))?;
                let decoded = decode_query(raw_value)?;
                match key {
                    "amount" => {
                        let amount: u64 = decoded
                            .parse()
                            .map_err(|_| anyhow::anyhow!("invalid amount"))?;
                        request.amount = Some(amount);
                    }
                    "label" => request.label = Some(decoded),
                    "note" => request.note = Some(decoded),
                    "created_at" => {
                        request.created_at = Some(
                            decoded
                                .parse()
                                .map_err(|_| anyhow::anyhow!("invalid created_at"))?,
                        );
                    }
                    _ => bail!("unknown payment parameter: {key}"),
                }
            }
        }
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&self) -> Result<()> {
        if !is_valid_address(&self.address) {
            bail!("invalid SaveCoins address");
        }
        if let Some(amount) = self.amount
            && (amount == 0 || amount > MAX_SUPPLY)
        {
            bail!("amount outside the allowed supply range");
        }
        for text in [&self.label, &self.note] {
            if let Some(text) = text
                && (text.len() > 128 || text.chars().any(|c| c.is_control()))
            {
                bail!("label or note is too long or contains control characters");
            }
        }
        Ok(())
    }

    /// Whether a locally verified payment may be treated as settled.
    pub fn is_settled(&self, confirmations: u32, spv_verified: bool) -> bool {
        if !spv_verified {
            return false;
        }
        confirmations >= required_confirmations(self.amount.unwrap_or(SMALL_PAYMENT_UNITS))
    }
}

fn encode_query(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode_query(value: &str) -> Result<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                if index + 2 >= bytes.len() {
                    bail!("truncated percent encoding");
                }
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3])?;
                out.push(u8::from_str_radix(hex, 16)?);
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    Ok(String::from_utf8(out)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tx::genesis_address;

    #[test]
    fn payment_request_round_trips_through_uri_and_json() {
        let address = genesis_address();
        let request = PaymentRequest {
            address: address.clone(),
            amount: Some(3 * COIN),
            label: Some("Coffee & cake".into()),
            note: Some("order #42".into()),
            created_at: Some(1_797_000_000),
        };
        let uri = request.to_uri();
        assert_eq!(PaymentRequest::parse(&uri).unwrap(), request);
        assert_eq!(
            PaymentRequest::parse(&serde_json::to_string(&request).unwrap()).unwrap(),
            request
        );
        assert_eq!(PaymentRequest::parse(&address).unwrap().address, address);
    }

    #[test]
    fn malformed_requests_are_rejected() {
        let address = genesis_address();
        assert!(PaymentRequest::parse("").is_err());
        assert!(PaymentRequest::parse("svc:not-an-address?amount=1").is_err());
        assert!(PaymentRequest::parse(&format!("svc:{address}?amount=0")).is_err());
        assert!(PaymentRequest::parse(&format!("svc:{address}?evil=1")).is_err());
        assert!(PaymentRequest::parse(&format!("svc:{address}?amount=abc")).is_err());
        assert!(PaymentRequest::parse(&format!("svc:{address}?note=%ZZ")).is_err());
    }

    #[test]
    fn settlement_requires_spv_and_amount_appropriate_confirmations() {
        let small = PaymentRequest {
            address: genesis_address(),
            amount: Some(10 * COIN),
            ..Default::default()
        };
        let large = PaymentRequest {
            address: genesis_address(),
            amount: Some(2_000 * COIN),
            ..Default::default()
        };
        assert_eq!(required_confirmations(small.amount.unwrap()), 1);
        assert_eq!(required_confirmations(10_000 * COIN), 6);
        assert!(!small.is_settled(1, false));
        assert!(small.is_settled(1, true));
        assert!(!large.is_settled(3, true));
        assert!(large.is_settled(6, true));
    }
}
