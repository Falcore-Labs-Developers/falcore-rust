//! Checks that run before a request leaves your machine, so a typo is a clear local error instead of a round trip.
//!
//! Every limit is the live API's own (`GET /v1/openapi.json` and the Catalyst constants). If the server ever allows more, the
//! server is still the judge: these checks only stop requests it would refuse.

use serde_json::json;

use crate::error::{ApiError, Error, ErrorKind};

pub const WAVE_MODEL: &str = "wave-apex-v1";
pub const WAVE_MODELS: &[&str] = &[WAVE_MODEL];
/// Spellings people reasonably type; they are sent as the real name.
pub const WAVE_MODEL_ALIASES: &[(&str, &str)] = &[("wave-apex", WAVE_MODEL), ("wave-apex-1", WAVE_MODEL), ("wave_apex_v1", WAVE_MODEL)];
pub const COMPOSER_MODEL: &str = "composer-omni-2.5";
pub const COMPOSER_MODELS: &[&str] = &["composer-omni-2.5", "composer-omni-2.0", "wave-composer-omni-v1", "wave-composer-pulse-v1"];
pub const COMPOSER_MODEL_ALIASES: &[(&str, &str)] = &[
    ("composer-omni-25", COMPOSER_MODEL),
    ("composer-omni", COMPOSER_MODEL),
    ("composer-omni-2", "composer-omni-2.0"),
];
pub const EFFORTS: &[&str] = &["low", "medium"];
pub const DOWNLOAD_FORMATS: &[&str] = &["mp3", "wav", "flac", "ogg", "mid", "midi", "mp4"];
pub const DISPOSITIONS: &[&str] = &["attachment", "inline"];
pub const STEPS: (u32, u32) = (10, 50);
pub const GUIDANCE_SCALE: (f64, f64) = (1.0, 10.0);
pub const MAX_DURATION: f64 = 300.0;
pub const MAX_PROMPT: usize = 8000;
pub const MAX_PROMPTS: usize = 50;
pub const MAX_EXPIRES_IN: u64 = 365 * 24 * 3600;

/// A local `InvalidRequest` error (status 422, code `INVALID_REQUEST`) whose `details` name the field and say `client_side: true`.
pub fn bad(field: &str, message: impl Into<String>) -> Error {
    let message = message.into();
    Error::Api(Box::new(ApiError {
        kind: ErrorKind::InvalidRequest,
        status: Some(422),
        code: Some("INVALID_REQUEST".into()),
        message: format!("{field}: {message}"),
        retryable: false,
        request_id: None,
        details: Some(json!([{"field": field, "message": message, "client_side": true}])),
        retry_after: None,
    }))
}

pub(crate) fn model(value: &str, valid: &[&str], aliases: &[(&str, &str)]) -> Result<String, Error> {
    let key = value.trim().to_lowercase();
    let key = aliases.iter().find(|(a, _)| *a == key).map(|(_, r)| r.to_string()).unwrap_or(key);
    if valid.contains(&key.as_str()) {
        Ok(key)
    } else {
        Err(bad("model", format!("unknown model {value:?}. Use one of: {}.", valid.join(", "))))
    }
}

pub(crate) fn effort(value: Option<&str>) -> Result<Option<String>, Error> {
    let Some(v) = value else { return Ok(None) };
    let key = v.trim().to_lowercase();
    let key = if key == "mid" { "medium".to_string() } else { key };
    if EFFORTS.contains(&key.as_str()) {
        Ok(Some(key))
    } else {
        Err(bad("effort", format!("unknown effort {v:?}. Use 'low' or 'medium' ('mid' also works).")))
    }
}

pub(crate) fn range_f64(field: &str, value: Option<f64>, low: f64, high: f64, exclusive_low: bool) -> Result<(), Error> {
    let Some(v) = value else { return Ok(()) };
    if !v.is_finite() || (if exclusive_low { v <= low } else { v < low }) || v > high {
        let lo = if exclusive_low {
            format!("more than {low}")
        } else {
            format!("at least {low}")
        };
        return Err(bad(field, format!("must be {lo} and at most {high}, got {v}.")));
    }
    Ok(())
}

pub(crate) fn steps(value: Option<u32>) -> Result<(), Error> {
    match value {
        Some(v) if v < STEPS.0 || v > STEPS.1 => Err(bad("steps", format!("must be at least {} and at most {}, got {v}.", STEPS.0, STEPS.1))),
        _ => Ok(()),
    }
}

pub(crate) fn prompt(field: &str, value: &str) -> Result<(), Error> {
    if value.trim().is_empty() {
        return Err(bad(field, "must be a non-empty string."));
    }
    if value.chars().count() > MAX_PROMPT {
        return Err(bad(field, format!("is {} characters; the limit is {MAX_PROMPT}.", value.chars().count())));
    }
    Ok(())
}

pub(crate) fn prompts(values: &[String]) -> Result<(), Error> {
    if values.is_empty() || values.len() > MAX_PROMPTS {
        return Err(bad("prompts", format!("needs 1 to {MAX_PROMPTS} prompts, got {}.", values.len())));
    }
    for (i, p) in values.iter().enumerate() {
        prompt(&format!("prompts[{i}]"), p)?;
    }
    Ok(())
}

/// `^[A-Za-z0-9][A-Za-z0-9._:-]{0,159}$`
pub fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && s.len() <= 160
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-'))
}

pub(crate) fn identifier(field: &str, value: &str) -> Result<(), Error> {
    if is_identifier(value) {
        Ok(())
    } else {
        Err(bad(
            field,
            "must start with a letter or digit and use only letters, digits, '.', '_', ':' and '-' (max 160 characters).",
        ))
    }
}

pub(crate) fn format(value: &str) -> Result<String, Error> {
    let key = value.trim().trim_start_matches('.').to_lowercase();
    if DOWNLOAD_FORMATS.contains(&key.as_str()) {
        Ok(key)
    } else {
        Err(bad(
            "format",
            format!("unsupported format {value:?}. Use one of: {}.", DOWNLOAD_FORMATS.join(", ")),
        ))
    }
}

pub(crate) fn link_options(expires_in: Option<u64>, disposition: Option<&str>) -> Result<(), Error> {
    if let Some(e) = expires_in {
        if e == 0 || e > MAX_EXPIRES_IN {
            return Err(bad("expires_in", format!("must be above 0 and at most {MAX_EXPIRES_IN} seconds, got {e}.")));
        }
    }
    if let Some(d) = disposition {
        if !DISPOSITIONS.contains(&d) {
            return Err(bad("disposition", "must be 'attachment' or 'inline'."));
        }
    }
    Ok(())
}
