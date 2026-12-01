//! `OpenSearchTraceProvider` — pulls a session from an OpenSearch index
//! that stores OpenTelemetry spans and translates the hits into a
//! [`RawSession`] (spec 043 T128).
//!
//! Assumes a document-per-span layout where each hit carries at least:
//!
//! * `name`  — span name string.
//! * `start_time` / `end_time` — RFC 3339 timestamps (missing `end_time`
//!   means the span is still open and surfaces as
//!   [`TraceProviderError::SessionInProgress`]).
//! * A `span_id` / `parent_span_id` pair — opaque strings (hashed
//!   deterministically into OTel ids, matching `langfuse.rs`).
//! * An `attributes` object — every non-null scalar becomes an OTel
//!   `KeyValue`; the session-attribute value identifies membership.
//!
//! Transport: `POST {base_url}/{index}/_search` with a
//! match-by-session-attribute filter. `OPENSEARCH_API_KEY` authentication
//! is optional; when present it is forwarded as a Bearer token, matching
//! OpenSearch's HTTP API conventions. Other transports (AWS SigV4, Basic
//! auth, mTLS) are expected to be handled by the caller's reverse proxy
//! or a future builder method; this provider intentionally keeps a small
//! surface.

#![cfg(feature = "trace-opensearch")]

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use opentelemetry::trace::{SpanContext, SpanId, SpanKind, Status, TraceFlags, TraceState};
use opentelemetry::{InstrumentationScope, KeyValue};
use opentelemetry_sdk::trace::{SpanData, SpanEvents, SpanLinks};
use reqwest::Client;
use serde::Deserialize;

use crate::trace::provider::{RawSession, TraceProvider, TraceProviderError};
use crate::trace::util::{hash_to_span_id, hash_to_trace_id, json_to_otel_value, parse_rfc3339};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_SESSION_ATTRIBUTE: &str = "session.id";
const DEFAULT_HITS_LIMIT: usize = 10_000;

/// Trace provider backed by OpenSearch's `_search` HTTP endpoint.
///
/// Construct with a base URL + index; supply an optional bearer token
/// via [`Self::with_bearer`]. All spans sharing a `session.id`
/// attribute value are returned as one [`RawSession::OtelSpans`].
#[derive(Clone, Debug)]
pub struct OpenSearchTraceProvider {
    inner: Arc<Inner>,
}

#[derive(Clone)]
struct Inner {
    http: Client,
    base_url: String,
    index: String,
    bearer: Option<String>,
    session_attribute: String,
    hits_limit: usize,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner")
            .field("base_url", &self.base_url)
            .field("index", &self.index)
            .field("bearer", &self.bearer.as_ref().map(|_| "[REDACTED]"))
            .field("session_attribute", &self.session_attribute)
            .field("hits_limit", &self.hits_limit)
            .finish_non_exhaustive()
    }
}

impl OpenSearchTraceProvider {
    /// Build a provider targeting `base_url` against the given `index`.
    ///
    /// Trailing slashes on `base_url` are normalized away. The
    /// session-attribute defaults to `session.id` and the result
    /// hits-limit defaults to 10,000 (OpenSearch's default `size` cap —
    /// use [`Self::with_hits_limit`] to raise it if your sessions can
    /// exceed that).
    ///
    /// # Errors
    /// Surfaces `reqwest::Client::builder()` construction failures as
    /// [`TraceProviderError::BackendFailure`].
    pub fn new(
        base_url: impl Into<String>,
        index: impl Into<String>,
    ) -> Result<Self, TraceProviderError> {
        crate::ensure_default_crypto_provider();
        let http = Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .map_err(|err| TraceProviderError::BackendFailure {
                reason: format!("reqwest client build: {err}"),
            })?;
        Ok(Self {
            inner: Arc::new(Inner {
                http,
                base_url: base_url.into().trim_end_matches('/').to_string(),
                index: index.into(),
                bearer: None,
                session_attribute: DEFAULT_SESSION_ATTRIBUTE.to_string(),
                hits_limit: DEFAULT_HITS_LIMIT,
            }),
        })
    }

    /// Attach a bearer token forwarded as `Authorization: Bearer <token>`.
    #[must_use]
    pub fn with_bearer(mut self, token: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.inner).bearer = Some(token.into());
        self
    }

    /// Override the attribute key used to match session membership.
    #[must_use]
    pub fn with_session_attribute(mut self, attribute: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.inner).session_attribute = attribute.into();
        self
    }

    /// Override the `size` parameter passed on the search body.
    #[must_use]
    pub fn with_hits_limit(mut self, limit: usize) -> Self {
        Arc::make_mut(&mut self.inner).hits_limit = limit;
        self
    }

    /// Base URL the provider targets.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }

    /// Index the provider queries.
    #[must_use]
    pub fn index(&self) -> &str {
        &self.inner.index
    }

    /// Attribute key matched on `session_id`.
    #[must_use]
    pub fn session_attribute(&self) -> &str {
        &self.inner.session_attribute
    }
}

impl TraceProvider for OpenSearchTraceProvider {
    fn fetch_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> crate::trace::provider::TraceProviderFuture<'a> {
        Box::pin(async move {
            let url = format!("{}/{}/_search", self.inner.base_url, self.inner.index);
            let body = serde_json::json!({
                "size": self.inner.hits_limit,
                "query": {
                    "term": {
                        format!("attributes.{}.keyword", self.inner.session_attribute): session_id,
                    }
                }
            });
            let mut req = self.inner.http.post(&url).json(&body);
            if let Some(token) = &self.inner.bearer {
                req = req.bearer_auth(token);
            }
            let resp = req
                .send()
                .await
                .map_err(|err| TraceProviderError::BackendFailure {
                    reason: format!("opensearch POST {url}: {err}"),
                })?;

            let status = resp.status();
            if status == reqwest::StatusCode::NOT_FOUND {
                return Err(TraceProviderError::SessionNotFound {
                    session_id: session_id.to_string(),
                });
            }
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(TraceProviderError::BackendFailure {
                    reason: format!("opensearch http {}: {}", status.as_u16(), truncate(&body)),
                });
            }

            let body: SearchBody =
                resp.json()
                    .await
                    .map_err(|err| TraceProviderError::BackendFailure {
                        reason: format!("opensearch body parse: {err}"),
                    })?;
            let hits = body.hits.hits;
            if hits.is_empty() {
                return Err(TraceProviderError::SessionNotFound {
                    session_id: session_id.to_string(),
                });
            }

            let open: usize = hits.iter().filter(|h| h.source.end_time.is_none()).count();
            if open > 0 {
                return Err(TraceProviderError::SessionInProgress {
                    session_id: session_id.to_string(),
                    open_spans: open,
                });
            }

            let spans = hits
                .into_iter()
                .map(|h| hit_to_span_data(h.source, session_id, &self.inner.session_attribute))
                .collect();

            Ok(RawSession::OtelSpans {
                session_id: session_id.to_string(),
                spans,
            })
        })
    }
}

fn truncate(s: &str) -> String {
    const LIMIT: usize = 512;
    if s.len() <= LIMIT {
        s.to_string()
    } else {
        let mut out = s[..LIMIT].to_string();
        out.push_str("...<truncated>");
        out
    }
}

// ─── Wire types ─────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct SearchBody {
    hits: Hits,
}

#[derive(Debug, Deserialize)]
struct Hits {
    hits: Vec<Hit>,
}

#[derive(Debug, Deserialize)]
struct Hit {
    #[serde(rename = "_source")]
    source: SourceDoc,
}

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

fn hit_to_span_data(doc: SourceDoc, session_id: &str, session_attr: &str) -> SpanData {
    let name = doc.name.unwrap_or_else(|| "opensearch.span".to_string());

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

    // Seed attributes with the session id so downstream mappers recognise it.
    let mut attributes: Vec<KeyValue> = Vec::new();
    attributes.push(KeyValue::new(
        session_attr.to_string(),
        session_id.to_string(),
    ));
    if let Some(attrs) = doc.attributes
        && let Some(map) = attrs.as_object()
    {
        for (k, v) in map {
            // Skip the session attribute we already inserted above (avoid dupes).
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
        instrumentation_scope: InstrumentationScope::builder("opensearch").build(),
    }
}

#[cfg(test)]
#[path = "opensearch_tests.rs"]
mod tests;
