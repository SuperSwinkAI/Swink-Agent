//! `CloudWatchTraceProvider` — turns CloudWatch Logs events into a
//! [`RawSession`] (spec 043 T129).
//!
//! CloudWatch Logs is accessed via AWS APIs that require SigV4 signing
//! and the `aws-sdk-cloudwatchlogs` crate, which we deliberately do not
//! pull into the eval workspace (SC-009 keeps the default dep graph
//! minimal and Ring/tonic pulls already dominate `all-features`). The
//! provider therefore consumes a caller-supplied
//! [`CloudWatchLogsFetcher`] trait implementation — downstream users
//! plug in their own AWS SDK or signing layer, and this crate stays
//! dependency-light.
//!
//! Each fetched event is expected to be a JSON document representing one
//! OTel span (the shape the CloudWatch Logs → OpenTelemetry Collector
//! pipeline emits). Missing `end_time` surfaces as
//! [`TraceProviderError::SessionInProgress`]. All parsing logic mirrors
//! [`crate::trace::opensearch`] so replay semantics are stable across
//! backends.

#![cfg(feature = "trace-cloudwatch")]

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use opentelemetry::trace::{SpanContext, SpanId, SpanKind, Status, TraceFlags, TraceState};
use opentelemetry::{InstrumentationScope, KeyValue};
use opentelemetry_sdk::trace::{SpanData, SpanEvents, SpanLinks};
use serde::Deserialize;

use crate::trace::provider::{RawSession, TraceProvider, TraceProviderError};
use crate::trace::util::{hash_to_span_id, hash_to_trace_id, json_to_otel_value, parse_rfc3339};

const DEFAULT_SESSION_ATTRIBUTE: &str = "session.id";

/// Caller-supplied fetcher that drops a thin AWS-SDK layer under the
/// provider (spec 043 T129).
///
/// Implementations issue a `StartQuery` + `GetQueryResults` pair
/// against CloudWatch Logs Insights (or any equivalent mechanism) and
/// return one JSON document per span. The provider is agnostic to how
/// the events were filtered as long as every returned event shares the
/// requested `session_id`.
///
/// Implementations SHOULD surface transport / auth failures as
/// [`TraceProviderError::BackendFailure`]; empty results SHOULD return
/// [`TraceProviderError::SessionNotFound`] directly or an empty vector
/// (the provider converts empty to `SessionNotFound`).
pub trait CloudWatchLogsFetcher: Send + Sync {
    /// Fetch the raw JSON documents for `session_id`.
    ///
    /// The documents themselves are not yet OTel spans — the provider
    /// parses them into [`SpanData`].
    fn fetch_events<'a>(&'a self, session_id: &'a str) -> CloudWatchFetchFuture<'a>;
}

type CloudWatchFetchFuture<'a> = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<Vec<serde_json::Value>, TraceProviderError>>
            + Send
            + 'a,
    >,
>;

/// Trace provider backed by a caller-supplied [`CloudWatchLogsFetcher`].
///
/// Swap the fetcher in tests for an in-memory implementation; supply a
/// SigV4-aware fetcher in production.
#[derive(Clone)]
pub struct CloudWatchTraceProvider {
    fetcher: Arc<dyn CloudWatchLogsFetcher>,
    session_attribute: Arc<str>,
}

impl std::fmt::Debug for CloudWatchTraceProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudWatchTraceProvider")
            .field("session_attribute", &self.session_attribute)
            .finish_non_exhaustive()
    }
}

impl CloudWatchTraceProvider {
    /// Build a provider backed by the supplied fetcher.
    #[must_use]
    pub fn new(fetcher: Arc<dyn CloudWatchLogsFetcher>) -> Self {
        Self {
            fetcher,
            session_attribute: Arc::from(DEFAULT_SESSION_ATTRIBUTE),
        }
    }

    /// Override the attribute key treated as session identity in the
    /// emitted spans.
    #[must_use]
    pub fn with_session_attribute(mut self, attribute: impl Into<String>) -> Self {
        self.session_attribute = Arc::from(attribute.into());
        self
    }

    /// Attribute key this provider stamps on each span.
    #[must_use]
    pub fn session_attribute(&self) -> &str {
        &self.session_attribute
    }
}

impl TraceProvider for CloudWatchTraceProvider {
    fn fetch_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> crate::trace::provider::TraceProviderFuture<'a> {
        Box::pin(async move {
            let events = self.fetcher.fetch_events(session_id).await?;
            if events.is_empty() {
                return Err(TraceProviderError::SessionNotFound {
                    session_id: session_id.to_string(),
                });
            }

            let mut docs: Vec<SourceDoc> = Vec::with_capacity(events.len());
            for value in events {
                let doc: SourceDoc = serde_json::from_value(value).map_err(|err| {
                    TraceProviderError::BackendFailure {
                        reason: format!("cloudwatch event parse: {err}"),
                    }
                })?;
                docs.push(doc);
            }

            let open = docs.iter().filter(|d| d.end_time.is_none()).count();
            if open > 0 {
                return Err(TraceProviderError::SessionInProgress {
                    session_id: session_id.to_string(),
                    open_spans: open,
                });
            }

            let spans = docs
                .into_iter()
                .map(|d| doc_to_span_data(d, session_id, &self.session_attribute))
                .collect();

            Ok(RawSession::OtelSpans {
                session_id: session_id.to_string(),
                spans,
            })
        })
    }
}

// ─── Wire / parsing types ──────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct SourceDoc {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    span_id: Option<String>,
    #[serde(default)]
    parent_span_id: Option<String>,
    #[serde(default)]
    start_time: Option<String>,
    #[serde(default)]
    end_time: Option<String>,
    #[serde(default)]
    attributes: Option<serde_json::Value>,
    #[serde(default)]
    kind: Option<String>,
}

fn doc_to_span_data(doc: SourceDoc, session_id: &str, session_attr: &str) -> SpanData {
    let name = doc.name.unwrap_or_else(|| "cloudwatch.span".to_string());
    let start = doc
        .start_time
        .as_deref()
        .and_then(parse_rfc3339)
        .unwrap_or_else(SystemTime::now);
    let end = doc
        .end_time
        .as_deref()
        .and_then(parse_rfc3339)
        .unwrap_or(start + Duration::from_millis(1));

    let span_id = doc
        .span_id
        .as_deref()
        .map_or(SpanId::INVALID, hash_to_span_id);
    let parent_span_id = doc
        .parent_span_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .map_or(SpanId::INVALID, hash_to_span_id);
    let trace_id = hash_to_trace_id(session_id);

    let span_context = SpanContext::new(
        trace_id,
        span_id,
        TraceFlags::default(),
        false,
        TraceState::default(),
    );
    let span_kind = match doc.kind.as_deref() {
        Some("client" | "CLIENT") => SpanKind::Client,
        Some("server" | "SERVER") => SpanKind::Server,
        Some("producer" | "PRODUCER") => SpanKind::Producer,
        Some("consumer" | "CONSUMER") => SpanKind::Consumer,
        _ => SpanKind::Internal,
    };

    let mut attributes: Vec<KeyValue> = Vec::new();
    attributes.push(KeyValue::new(
        session_attr.to_string(),
        session_id.to_string(),
    ));
    if let Some(attrs) = doc.attributes
        && let Some(map) = attrs.as_object()
    {
        for (k, v) in map {
            if k == session_attr {
                continue;
            }
            if let Some(value) = json_to_otel_value(v) {
                attributes.push(KeyValue::new(k.clone(), value));
            }
        }
    }

    SpanData {
        span_context,
        parent_span_id,
        parent_span_is_remote: false,
        span_kind,
        name: Cow::Owned(name),
        start_time: start,
        end_time: end,
        attributes,
        dropped_attributes_count: 0,
        events: SpanEvents::default(),
        links: SpanLinks::default(),
        status: Status::Unset,
        instrumentation_scope: InstrumentationScope::builder("cloudwatch").build(),
    }
}

#[cfg(test)]
#[path = "cloudwatch_tests.rs"]
mod tests;
