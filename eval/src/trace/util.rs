use std::time::{Duration, SystemTime, UNIX_EPOCH};

use opentelemetry::Value;
use opentelemetry::trace::{SpanId, TraceId};
use sha2::{Digest, Sha256};

/// Parse an RFC 3339 timestamp into a [`SystemTime`]. Returns `None` on
/// anything that does not parse or lies before the Unix epoch; callers fall
/// back to "now".
pub(crate) fn parse_rfc3339(s: &str) -> Option<SystemTime> {
    let dt = chrono::DateTime::parse_from_rfc3339(s).ok()?;
    let secs = u64::try_from(dt.timestamp()).ok()?;
    Some(UNIX_EPOCH + Duration::new(secs, dt.timestamp_subsec_nanos()))
}

pub(crate) fn json_to_otel_value(v: &serde_json::Value) -> Option<Value> {
    Some(match v {
        serde_json::Value::String(s) => Value::String(s.clone().into()),
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::I64(i)
            } else if let Some(u) = n.as_u64() {
                Value::I64(i64::try_from(u).unwrap_or(i64::MAX))
            } else if let Some(f) = n.as_f64() {
                Value::F64(f)
            } else {
                return None;
            }
        }
        serde_json::Value::Null => return None,
        other => Value::String(other.to_string().into()),
    })
}

pub(crate) fn hash_to_span_id(s: &str) -> SpanId {
    let digest = Sha256::digest(s.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    SpanId::from_bytes(bytes)
}

pub(crate) fn hash_to_trace_id(s: &str) -> TraceId {
    let digest = Sha256::digest(s.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    TraceId::from_bytes(bytes)
}
