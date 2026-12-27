//! Webhook signatures: `Falcore-Signature: t=<unix>,v1=<hex HMAC-SHA256 of "<t>.<body>">`. Works for request webhooks and the account webhook.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

use crate::error::{Error, Result};

/// Check the signature against the raw body and return the decoded event. `tolerance_seconds` is 300 (5 minutes) unless you choose.
pub fn verify_webhook(payload: &[u8], signature: &str, secret: &str, tolerance_seconds: Option<u64>) -> Result<Value> {
    verify_at(
        payload,
        signature,
        secret,
        tolerance_seconds.unwrap_or(300),
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0),
    )
}

pub fn verify_at(payload: &[u8], signature: &str, secret: &str, tolerance: u64, now: i64) -> Result<Value> {
    let mut t: Option<i64> = None;
    let mut sigs: Vec<&str> = Vec::new();
    for piece in signature.split(',') {
        if let Some((k, v)) = piece.trim().split_once('=') {
            match k {
                "t" if t.is_none() => t = v.parse().ok(),
                "v1" => sigs.push(v),
                _ => {}
            }
        }
    }
    let t = t.ok_or(Error::WebhookVerification("the signature header has no valid timestamp (t=)"))?;
    if sigs.is_empty() {
        return Err(Error::WebhookVerification("the signature header has no v1 signature"));
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| Error::WebhookVerification("the secret is not usable"))?;
    mac.update(format!("{t}.").as_bytes());
    mac.update(payload);
    let ok = sigs
        .iter()
        .any(|s| hex::decode(s).map(|bytes| mac.clone().verify_slice(&bytes).is_ok()).unwrap_or(false));
    if !ok {
        return Err(Error::WebhookVerification("the signature does not match"));
    }
    if (now - t).unsigned_abs() > tolerance {
        return Err(Error::WebhookVerification("the timestamp is outside the tolerance window"));
    }
    let event: Value = serde_json::from_slice(payload).map_err(|_| Error::WebhookVerification("the body is not JSON"))?;
    Ok(if event.is_object() { event } else { serde_json::json!({ "data": event }) })
}
