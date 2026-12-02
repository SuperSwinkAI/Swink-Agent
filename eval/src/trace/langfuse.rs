//! `LangfuseTraceProvider` — pulls a trace (session) from the Langfuse
//! REST API and translates it into a [`RawSession`] (spec 043 T127).
//!
//! Langfuse stores *traces* (sessions) with a tree of *observations* —
//! each observation is typed (`SPAN`, `GENERATION`, `EVENT`) and carries
//! a `metadata` bag keyed by convention. Rather than invent a
//! Langfuse-specific [`crate::trace::mapper::SessionMapper`] variant, we
//! emit each observation as a generic OTel [`SpanData`] so any of the
//! three existing mappers (OpenInference / LangChain / OTel GenAI) can
//! consume the result — consumers decide which vocabulary their
//! instrumentation emits by populating `metadata` accordingly.
//!
//! Transport: `GET {base_url}/api/public/traces/{id}` with HTTP Basic
//! auth (public key : secret key), per the Langfuse public-API spec.
//! A 404 surfaces as [`TraceProviderError::SessionNotFound`]; any
//! observation with `endTime == null` (still in-flight) surfaces as
//! [`TraceProviderError::SessionInProgress`]. Other non-2xx responses
//! map to [`TraceProviderError::BackendFailure`].

#![cfg(feature = "trace-langfuse")]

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
const LANGFUSE_SESSION_ATTRIBUTE: &str = "session.id";

/// Trace provider backed by the Langfuse public REST API.
///
/// Configure once with the deployment's `base_url` (e.g.
/// `https://cloud.langfuse.com`) plus the `public_key` / `secret_key`
/// pair. `fetch_session` treats `session_id` as a Langfuse *trace id*
/// and issues `GET {base}/api/public/traces/{id}`.
#[derive(Clone, Debug)]
pub struct LangfuseTraceProvider {
    inner: Arc<Inner>,
}

struct Inner {
    http: Client,
    base_url: String,
    public_key: String,
    secret_key: String,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner")
            .field("base_url", &self.base_url)
            .field("public_key", &"[REDACTED]")
            .field("secret_key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl LangfuseTraceProvider {
    /// Build a provider targeting `base_url` authenticated with the
    /// supplied public/secret key pair.
    ///
    /// Trailing slashes on `base_url` are normalized away.
    ///
    /// # Errors
    /// Surfaces any `reqwest::Client::builder()` construction failure
    /// (e.g. TLS backend init) as [`TraceProviderError::BackendFailure`].
    pub fn new(
        base_url: impl Into<String>,
        public_key: impl Into<String>,
        secret_key: impl Into<String>,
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
                public_key: public_key.into(),
                secret_key: secret_key.into(),
            }),
        })
    }

    /// Base URL the provider targets (debug/introspection helper).
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.inner.base_url
    }
}

impl TraceProvider for LangfuseTraceProvider {
    fn fetch_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> crate::trace::provider::TraceProviderFuture<'a> {
        Box::pin(async move {
            let url = format!("{}/api/public/traces/{}", self.inner.base_url, session_id);
            let resp = self
                .inner
                .http
                .get(&url)
                .basic_auth(&self.inner.public_key, Some(&self.inner.secret_key))
                .send()
                .await
                .map_err(|err| TraceProviderError::BackendFailure {
                    reason: format!("langfuse GET {url}: {err}"),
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
                    reason: format!("langfuse http {}: {}", status.as_u16(), truncate(&body)),
                });
            }

            let trace: LangfuseTrace =
                resp.json()
                    .await
                    .map_err(|err| TraceProviderError::BackendFailure {
                        reason: format!("langfuse body parse: {err}"),
                    })?;

            let observations = trace.observations.unwrap_or_default();
            if observations.is_empty() {
                return Err(TraceProviderError::SessionNotFound {
                    session_id: session_id.to_string(),
                });
            }

            let open: usize = observations.iter().filter(|o| o.end_time.is_none()).count();
            if open > 0 {
                return Err(TraceProviderError::SessionInProgress {
                    session_id: session_id.to_string(),
                    open_spans: open,
                });
            }

            let spans = observations
                .into_iter()
                .map(|o| observation_to_span_data(o, session_id, trace.name.as_deref()))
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

// ─── Langfuse wire types ────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct LangfuseTrace {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    observations: Option<Vec<LangfuseObservation>>,
}

#[derive(Debug, Deserialize)]
struct LangfuseObservation {
    #[serde(default)]
    id: Option<String>,
    #[serde(default, rename = "parentObservationId")]
    parent_observation_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// `SPAN` | `GENERATION` | `EVENT`. We only use this hint to choose
    /// `SpanKind` — unrecognized types map to `Internal`.
    #[serde(default, rename = "type")]
    obs_type: Option<String>,
    #[serde(default, rename = "startTime")]
    start_time: Option<String>,
    #[serde(default, rename = "endTime")]
    end_time: Option<String>,
    /// Free-form user-supplied metadata. Each key is promoted to an OTel
    /// attribute on the emitted span so downstream mappers can consume it.
    #[serde(default)]
    metadata: Option<serde_json::Value>,
    /// Langfuse-native fields a mapper may consult directly; surfaced as
    /// OTel attrs under a `langfuse.*` prefix so mappers that don't care
    /// can ignore them.
    #[serde(default)]
    model: Option<String>,
    #[serde(default, rename = "promptTokens")]
    prompt_tokens: Option<u64>,
    #[serde(default, rename = "completionTokens")]
    completion_tokens: Option<u64>,
    #[serde(default, rename = "totalTokens")]
    total_tokens: Option<u64>,
    #[serde(default)]
    output: Option<serde_json::Value>,
}

fn observation_to_span_data(
    obs: LangfuseObservation,
    session_id: &str,
    trace_name: Option<&str>,
) -> SpanData {
    let name = obs
        .name
        .or_else(|| trace_name.map(str::to_string))
        .unwrap_or_else(|| "langfuse.observation".to_string());

    let start = obs
        .start_time
        .as_deref()
        .and_then(parse_rfc3339)
        .unwrap_or_else(SystemTime::now);
    let end = obs
        .end_time
        .as_deref()
        .and_then(parse_rfc3339)
        .unwrap_or(start + Duration::from_millis(1));

    let span_id = obs.id.as_deref().map_or(SpanId::INVALID, hash_to_span_id);
    let parent_span_id = obs
        .parent_observation_id
        .as_deref()
        .map_or(SpanId::INVALID, hash_to_span_id);
    let trace_id = hash_to_trace_id(session_id);

    let span_context = SpanContext::new(
        trace_id,
        span_id,
        TraceFlags::default(),
        false,
        TraceState::default(),
    );

    let span_kind = match obs.obs_type.as_deref() {
        Some("GENERATION") => SpanKind::Client,
        _ => SpanKind::Internal,
    };

    let mut attributes: Vec<KeyValue> = Vec::new();
    attributes.push(KeyValue::new(
        LANGFUSE_SESSION_ATTRIBUTE,
        session_id.to_string(),
    ));
    if let Some(model) = obs.model {
        attributes.push(KeyValue::new("langfuse.model", model));
    }
    if let Some(t) = obs.prompt_tokens {
        attributes.push(KeyValue::new(
            "langfuse.usage.prompt_tokens",
            i64::try_from(t).unwrap_or(i64::MAX),
        ));
    }
    if let Some(t) = obs.completion_tokens {
        attributes.push(KeyValue::new(
            "langfuse.usage.completion_tokens",
            i64::try_from(t).unwrap_or(i64::MAX),
        ));
    }
    if let Some(t) = obs.total_tokens {
        attributes.push(KeyValue::new(
            "langfuse.usage.total_tokens",
            i64::try_from(t).unwrap_or(i64::MAX),
        ));
    }
    if let Some(out) = &obs.output
        && let Some(text) = output_text(out)
    {
        attributes.push(KeyValue::new("langfuse.output.text", text));
    }
    if let Some(meta) = obs.metadata
        && let Some(map) = meta.as_object()
    {
        for (k, v) in map {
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
        instrumentation_scope: InstrumentationScope::builder("langfuse").build(),
    }
}

fn output_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => Some(v.to_string()),
        _ => None,
    }
}

#[cfg(test)]
#[path = "langfuse_tests.rs"]
mod tests;
