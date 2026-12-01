//! Tests for `otlp`.
#![cfg(test)]

use super::*;

#[test]
fn otlp_provider_debug_redacts_bearer_token() {
    let provider = OtlpHttpTraceProvider::new("https://otlp.example")
        .expect("provider builds")
        .with_bearer_token("otlp-secret-token");

    let debug = format!("{provider:?}");

    assert!(
        !debug.contains("otlp-secret-token"),
        "Debug leaks OTLP bearer"
    );
    assert!(debug.contains("[REDACTED]"));
    assert!(debug.contains("https://otlp.example"));
}

#[test]
fn nanos_to_systime_monotonic() {
    let a = nanos_to_systime(1_700_000_000_000_000_000);
    let b = nanos_to_systime(1_700_000_000_000_001_000);
    assert!(b > a);
}
