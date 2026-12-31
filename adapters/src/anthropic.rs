//! Native Anthropic Messages API adapter.
//!
//! Implements [`StreamFn`] for the Anthropic Messages API (`/v1/messages`).
//! Handles the Anthropic-specific SSE format, including thinking blocks and
//! tool use.

use std::collections::HashMap;
use std::pin::Pin;
use std::time::Duration;

use futures::stream::{self, Stream, StreamExt as _};
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, warn};

use swink_agent::ContentBlock;
use swink_agent::{
    AgentContext, AgentMessage, AssistantMessageEvent, CacheHint, CacheLifetime, CacheStrategy,
    Cost, LlmMessage, ModelSpec, ServingOptionSupport, StopReason, StreamFn, StreamOptions,
    ThinkingLevel, Usage,
};

use crate::base::AdapterBase;
use crate::convert::extract_tool_schemas;
use crate::sse::{SseAction, SseEvent, sse_paired_events_with_callback};
use swink_agent::stream_assembly::BlockAccumulator;

// ─── Request types ──────────────────────────────────────────────────────────

/// A content block in an Anthropic message.
#[derive(Debug, Serialize)]
#[serde(tag = "type")]
enum AnthropicContentBlock {
    #[serde(rename = "text")]
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "thinking")]
    Thinking { thinking: String, signature: String },
    #[serde(rename = "redacted_thinking")]
    RedactedThinking { data: String },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
}

impl AnthropicContentBlock {
    const fn is_thinking(&self) -> bool {
        matches!(self, Self::Thinking { .. } | Self::RedactedThinking { .. })
    }

    const fn cache_slot(&mut self) -> Option<&mut Option<CacheControl>> {
        match self {
            Self::Text {
                text,
                cache_control,
            } if !text.is_empty() => Some(cache_control),
            Self::ToolUse { cache_control, .. } | Self::ToolResult { cache_control, .. } => {
                Some(cache_control)
            }
            _ => None,
        }
    }
}

/// Message in Anthropic's format.
#[derive(Debug, Serialize)]
struct AnthropicMessage {
    role: String,
    content: Vec<AnthropicContentBlock>,
}

/// Tool definition in Anthropic's format.
#[derive(Debug, Serialize)]
struct AnthropicToolDef {
    name: String,
    description: String,
    input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

/// System prompt content block for Anthropic.
#[derive(Debug, Serialize)]
struct SystemBlock {
    r#type: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

/// Cache control marker for Anthropic.
#[derive(Debug, Clone, Serialize)]
struct CacheControl {
    r#type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl: Option<&'static str>,
}

impl CacheControl {
    const fn new(lifetime: CacheLifetime) -> Self {
        Self {
            r#type: "ephemeral",
            ttl: match lifetime {
                CacheLifetime::Extended => Some("1h"),
                _ => None,
            },
        }
    }
}

/// Thinking configuration.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AnthropicThinking {
    Enabled {
        budget_tokens: u64,
    },
    Adaptive {
        #[serde(skip_serializing_if = "Option::is_none")]
        block_binding: Option<BlockBinding>,
    },
    Disabled,
    BetweenTools,
}

/// What the API does with a replayed thinking block whose conversation changed.
#[derive(Debug, Serialize)]
struct BlockBinding {
    prefix_mismatch_behavior: &'static str,
}

/// Marks the signature of a [`ContentBlock::Thinking`] that holds the data of a
/// `redacted_thinking` block.
const REDACTED_THINKING_PREFIX: &str = "redacted_thinking:";

/// `output_config` of a `/v1/messages` request.
#[derive(Debug, Serialize)]
struct OutputConfig {
    effort: &'static str,
}

/// The thinking, effort and sampling fields of one request.
#[derive(Debug)]
struct RequestControls {
    thinking: Option<AnthropicThinking>,
    output_config: Option<OutputConfig>,
    temperature: Option<f64>,
    thinking_beta: Option<&'static str>,
}

/// Full request body for Anthropic `/v1/messages`.
#[derive(Debug, Serialize)]
struct AnthropicChatRequest {
    model: String,
    max_tokens: u64,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<Value>,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<AnthropicToolDef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<AnthropicThinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<OutputConfig>,
}

// ─── SSE event / block tracking ─────────────────────────────────────────────

/// The type of content block currently active at a given provider index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockType {
    Text,
    Thinking,
    ToolUse,
}

/// State machine tracking SSE streaming progress.
///
/// Block lifecycle (index allocation, open/close, drain) is delegated to
/// [`BlockAccumulator`].  The `provider_blocks` map translates Anthropic's
/// provider-side block indices to `(BlockType, harness content_index)` so
/// that `content_block_delta` and `content_block_stop` events can be routed
/// to the correct accumulator method.
struct SseStreamState {
    /// Shared block lifecycle accumulator.
    blocks: BlockAccumulator,
    /// Anthropic block index → `(BlockType, harness content_index)`.
    provider_blocks: HashMap<usize, (BlockType, usize)>,
    usage: Usage,
    stop_reason: Option<StopReason>,
    /// The refusal category, when the model declined the request.
    refusal: Option<String>,
}

// NOTE: Event/data pairing is handled by `SseEvent` from `crate::sse::sse_paired_events`.

// ─── AnthropicStreamFn ──────────────────────────────────────────────────────

/// A [`StreamFn`] implementation for the Anthropic Messages API.
///
/// Connects to the Anthropic API (or a compatible endpoint) and streams
/// responses as `AssistantMessageEvent` values. Supports text, thinking,
/// and tool-use content blocks.
pub struct AnthropicStreamFn {
    base: AdapterBase,
    replay_thinking: bool,
}

impl AnthropicStreamFn {
    /// Create a new Anthropic stream function.
    ///
    /// # Arguments
    ///
    /// * `base_url` - API base URL (e.g. `https://api.anthropic.com`).
    /// * `api_key` - Anthropic API key for `x-api-key` header authentication.
    #[must_use]
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            base: AdapterBase::new(base_url, api_key),
            replay_thinking: false,
        }
    }

    /// Send Claude's earlier thinking blocks back in later turns, so it keeps
    /// its reasoning between turns and tool calls. Off by default.
    #[must_use]
    pub const fn with_thinking_replay(mut self) -> Self {
        self.replay_thinking = true;
        self
    }
}

impl std::fmt::Debug for AnthropicStreamFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicStreamFn")
            .field("base_url", &self.base.base_url)
            .field("api_key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl StreamFn for AnthropicStreamFn {
    // Only `extra` is merged into the request body; the typed serving
    // fields have no Anthropic-protocol equivalent.
    fn supported_serving_options(&self) -> ServingOptionSupport {
        ServingOptionSupport::none().with_extra(true)
    }

    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a AgentContext,
        options: &'a StreamOptions,
        cancellation_token: CancellationToken,
    ) -> Pin<Box<dyn Stream<Item = AssistantMessageEvent> + Send + 'a>> {
        Box::pin(anthropic_stream(
            self,
            model,
            context,
            options,
            cancellation_token,
        ))
    }
}

// ─── Stream implementation ──────────────────────────────────────────────────

fn anthropic_stream<'a>(
    anthropic: &'a AnthropicStreamFn,
    model: &'a ModelSpec,
    context: &'a AgentContext,
    options: &'a StreamOptions,
    cancellation_token: CancellationToken,
) -> impl Stream<Item = AssistantMessageEvent> + Send + 'a {
    stream::once(async move {
        let response = match swink_agent::race_pre_stream_cancellation(
            &cancellation_token,
            "operation cancelled",
            send_request(anthropic, model, context, options),
        )
        .await
        {
            Ok(resp) => resp,
            Err(event) => return stream::iter(crate::base::pre_stream_error(event)).left_stream(),
        };
        let response = match crate::base::check_response(
            response,
            &cancellation_token,
            "operation cancelled",
            options.on_rate_limit.as_ref(),
            |code, headers, body| {
                let retry_after = crate::classify::parse_retry_after(headers);
                warn!(status = code, ?retry_after, "Anthropic HTTP error");
                if let Some(event) = classify_anthropic_error_body(body) {
                    return event;
                }
                let event = crate::classify::error_event_from_status_with_overrides(
                    code,
                    body,
                    "Anthropic",
                    &[
                        (529, crate::classify::HttpErrorKind::Network),
                        (504, crate::classify::HttpErrorKind::Network),
                    ],
                );
                crate::classify::with_retry_after(event, retry_after)
            },
        )
        .await
        {
            Ok(resp) => resp,
            Err(event) => return stream::iter(crate::base::pre_stream_error(event)).left_stream(),
        };

        parse_sse_stream(response, cancellation_token, options.on_raw_payload.clone())
            .right_stream()
    })
    .flatten()
}

/// Classify an Anthropic HTTP error body by its structured `error.type`.
///
/// Anthropic reports context-window overflow as HTTP 400
/// `invalid_request_error` with a message like
/// `"prompt is too long: 210510 tokens > 200000 maximum"` — there is no
/// dedicated error type, so the adapter matches the documented wording
/// (scoped to `invalid_request_error`) and attaches the structured
/// `StreamErrorKind::ContextWindowExceeded`.
///
/// Returns `None` when the body doesn't identify a more specific condition,
/// so the caller falls through to HTTP-status classification.
fn classify_anthropic_error_body(body: &str) -> Option<AssistantMessageEvent> {
    let value: Value = serde_json::from_str(body).ok()?;
    let error_type = value.pointer("/error/type").and_then(Value::as_str)?;
    let message = value.pointer("/error/message").and_then(Value::as_str)?;
    (error_type == "invalid_request_error" && crate::classify::is_context_overflow_message(message))
        .then(|| {
            AssistantMessageEvent::error_context_overflow(format!(
                "Anthropic context window exceeded: {message}"
            ))
        })
}

/// Send the HTTP POST request to the Anthropic Messages API.
#[allow(clippy::too_many_lines)]
async fn send_request(
    anthropic: &AnthropicStreamFn,
    model: &ModelSpec,
    context: &AgentContext,
    options: &StreamOptions,
) -> Result<reqwest::Response, AssistantMessageEvent> {
    let url = format!("{}/v1/messages", anthropic.base.base_url);
    debug!(
        %url,
        model = %model.model_id,
        messages = context.messages.len(),
        "sending Anthropic request"
    );

    let max_tokens = options
        .max_tokens
        .unwrap_or_else(|| default_max_tokens(&model.model_id));
    let mut controls = request_controls(model, max_tokens, options.temperature);

    let replay_thinking =
        anthropic.replay_thinking && prepare_thinking_replay(&model.model_id, &mut controls);

    let cache = matches!(options.cache_strategy, CacheStrategy::Auto)
        .then(|| CacheControl::new(options.cache_lifetime));

    let (system_text, messages) = convert_messages(
        &context.messages,
        &context.system_prompt,
        replay_thinking.then_some(model.provider.as_str()),
        cache.as_ref(),
    );

    let mut tools: Vec<AnthropicToolDef> = extract_tool_schemas(&context.tools)
        .into_iter()
        .map(|s| AnthropicToolDef {
            name: s.name,
            description: s.description,
            input_schema: s.parameters,
            cache_control: None,
        })
        .collect();

    // Apply cache strategy: inject cache_control on system prompt and last tool def
    let system = if let Some(cache) = cache {
        if let Some(last) = tools.last_mut() {
            last.cache_control = Some(cache.clone());
        }
        system_text.map(|text| {
            serde_json::to_value(vec![SystemBlock {
                r#type: "text",
                text,
                cache_control: Some(cache),
            }])
            .unwrap_or(Value::Null)
        })
    } else {
        system_text.map(Value::String)
    };

    let body = AnthropicChatRequest {
        model: model.model_id.clone(),
        max_tokens,
        stream: true,
        system,
        messages,
        tools,
        temperature: controls.temperature,
        thinking: controls.thinking,
        output_config: controls.output_config,
    };

    let api_key = options
        .api_key
        .as_deref()
        .unwrap_or(&anthropic.base.api_key);

    let request = anthropic
        .base
        .client
        .post(&url)
        .header("x-api-key", crate::base::AuthHeader(api_key))
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json");
    let request = match controls.thinking_beta {
        Some(beta) => request.header("anthropic-beta", beta),
        None => request,
    };

    // `ServingOptions::extra` merges into the top level of the `/v1/messages`
    // body — that is where Anthropic's provider-native knobs live (`top_k`,
    // `stop_sequences`, `metadata`, `service_tier`, …). Typed fields win on
    // collision; a key the API doesn't know is rejected loudly with HTTP 400
    // rather than silently dropped. The empty-`extra` fast path serializes the
    // typed struct directly, keeping default request bytes untouched.
    let request = if options.serving.extra.is_empty() {
        request.json(&body)
    } else {
        const TYPED_KEYS: &[&str] = &[
            "model",
            "max_tokens",
            "stream",
            "system",
            "messages",
            "tools",
            "temperature",
            "thinking",
            "output_config",
        ];
        let mut value = serde_json::to_value(&body).map_err(|e| {
            AssistantMessageEvent::error_network(format!("Anthropic JSON error: {e}"))
        })?;
        if let Value::Object(map) = &mut value {
            crate::base::merge_extra(map, &options.serving.extra, TYPED_KEYS);
        }
        request.json(&value)
    };

    request.send().await.map_err(|e| {
        AssistantMessageEvent::error_network(format!("Anthropic connection error: {e}"))
    })
}

/// A Claude model's family and version, read from its model ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClaudeModel {
    family: ClaudeFamily,
    version: (u32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeFamily {
    Opus,
    Sonnet,
    Haiku,
    Fable,
    Mythos,
    Other,
}

impl ClaudeModel {
    /// Reads `claude-<family>-<major>[-<minor>]` anywhere in `model_id`, so
    /// Bedrock and Vertex forms match too. Older `claude-<major>-<minor>-<family>`
    /// IDs and anything unrecognised read as version 0.
    fn parse(model_id: &str) -> Self {
        let tail = model_id
            .find("claude-")
            .map_or("", |at| &model_id[at + "claude-".len()..]);
        let mut parts = tail.split(['-', '.', '@', ':']);
        let family = match parts.next() {
            Some("opus") => ClaudeFamily::Opus,
            Some("sonnet") => ClaudeFamily::Sonnet,
            Some("haiku") => ClaudeFamily::Haiku,
            Some("fable") => ClaudeFamily::Fable,
            Some("mythos") => ClaudeFamily::Mythos,
            _ => {
                return Self {
                    family: ClaudeFamily::Other,
                    version: (0, 0),
                };
            }
        };
        let mut number = || {
            parts
                .next()
                .filter(|part| part.len() <= 2)
                .and_then(|part| part.parse::<u32>().ok())
        };
        let major = number().unwrap_or(0);
        let minor = number().unwrap_or(0);
        Self {
            family,
            version: (major, minor),
        }
    }

    fn at_least(self, major: u32, minor: u32) -> bool {
        self.version >= (major, minor)
    }

    fn thinks_adaptively(self) -> bool {
        matches!(self.family, ClaudeFamily::Fable | ClaudeFamily::Mythos) || self.at_least(4, 6)
    }

    fn binds_thinking(self) -> bool {
        match self.family {
            ClaudeFamily::Fable | ClaudeFamily::Mythos => self.at_least(5, 1),
            _ => self.at_least(5, 5),
        }
    }

    fn accepts_sampling(self) -> bool {
        !self.thinks_adaptively() || self.version == (4, 6)
    }

    fn has_xhigh_effort(self) -> bool {
        self.thinks_adaptively() && self.version != (4, 6)
    }

    fn thinking_off(self) -> (Option<AnthropicThinking>, Option<OutputConfig>) {
        match self.family {
            ClaudeFamily::Fable | ClaudeFamily::Mythos => {
                (None, Some(OutputConfig { effort: "low" }))
            }
            ClaudeFamily::Opus if self.at_least(5, 5) => {
                (None, Some(OutputConfig { effort: "low" }))
            }
            ClaudeFamily::Sonnet if self.version == (5, 5) => {
                (Some(AnthropicThinking::BetweenTools), None)
            }
            ClaudeFamily::Sonnet if self.at_least(5, 6) => (
                Some(AnthropicThinking::Adaptive {
                    block_binding: None,
                }),
                Some(OutputConfig { effort: "low" }),
            ),
            _ if self.version == (4, 6) => (None, None),
            _ => (Some(AnthropicThinking::Disabled), None),
        }
    }
}

/// The output limit of a request that sets none. Thinking counts towards it,
/// so models that think adaptively get more room.
fn default_max_tokens(model_id: &str) -> u64 {
    if ClaudeModel::parse(model_id).thinks_adaptively() {
        64_000
    } else {
        4096
    }
}

/// The thinking, effort and temperature fields for `model` at its thinking
/// level. Models before the 4.6 generation take a thinking budget; later ones
/// think adaptively, at an effort, and refuse sampling parameters (4.6 still
/// takes a temperature with thinking off). Turning thinking off follows each
/// model's rules: Opus 5.5 and later, Sonnet 5.6 and later and the Fable and
/// Mythos models cannot disable it and run at low effort, and Sonnet 5.5
/// thinks only between tool calls.
fn request_controls(
    model: &ModelSpec,
    max_tokens: u64,
    temperature: Option<f64>,
) -> RequestControls {
    let claude = ClaudeModel::parse(&model.model_id);

    if !claude.thinks_adaptively() {
        let thinking = budget_thinking(model, max_tokens);
        return RequestControls {
            temperature: if thinking.is_some() {
                None
            } else {
                temperature
            },
            thinking,
            output_config: None,
            thinking_beta: None,
        };
    }

    if model.thinking_level == ThinkingLevel::Off {
        let (thinking, output_config) = claude.thinking_off();
        return RequestControls {
            temperature: if claude.accepts_sampling() && thinking.is_none() {
                temperature
            } else {
                None
            },
            thinking,
            output_config,
            thinking_beta: None,
        };
    }

    let effort = match model.thinking_level {
        ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
        ThinkingLevel::ExtraHigh if claude.has_xhigh_effort() => "xhigh",
        ThinkingLevel::High | ThinkingLevel::ExtraHigh => "high",
        _ => "medium",
    };
    RequestControls {
        thinking: Some(AnthropicThinking::Adaptive {
            block_binding: None,
        }),
        output_config: Some(OutputConfig { effort }),
        temperature: None,
        thinking_beta: None,
    }
}

/// Whether a request with these controls can carry earlier thinking blocks.
/// Where the model ties blocks to their conversation, also asks the API to drop
/// stale ones instead of rejecting the request.
fn prepare_thinking_replay(model_id: &str, controls: &mut RequestControls) -> bool {
    let claude = ClaudeModel::parse(model_id);
    if claude.family == ClaudeFamily::Other {
        return false;
    }
    match &mut controls.thinking {
        Some(AnthropicThinking::Adaptive { block_binding }) => {
            if claude.binds_thinking() {
                *block_binding = Some(BlockBinding {
                    prefix_mismatch_behavior: "drop_block",
                });
                controls.thinking_beta = Some("thinking-binding-controls-2026-08-01");
            }
            true
        }
        Some(AnthropicThinking::Enabled { .. }) => true,
        _ => false,
    }
}

/// The `budget_tokens` thinking configuration of a model before the 4.6
/// generation, or `None` with thinking off.
fn budget_thinking(model: &ModelSpec, max_tokens: u64) -> Option<AnthropicThinking> {
    if model.thinking_level == ThinkingLevel::Off {
        return None;
    }

    let budget = model
        .thinking_budgets
        .as_ref()
        .and_then(|b| b.get(&model.thinking_level))
        .unwrap_or(match model.thinking_level {
            ThinkingLevel::Minimal => 1024,
            ThinkingLevel::Low => 2048,
            ThinkingLevel::High => 10_000,
            ThinkingLevel::ExtraHigh => 20_000,
            _ => 5000,
        });

    Some(AnthropicThinking::Enabled {
        budget_tokens: budget.min(max_tokens.saturating_sub(1)),
    })
}

fn replayed_thinking(thinking: &str, signature: &str) -> AnthropicContentBlock {
    match signature.strip_prefix(REDACTED_THINKING_PREFIX) {
        Some(data) => AnthropicContentBlock::RedactedThinking {
            data: data.to_string(),
        },
        None => AnthropicContentBlock::Thinking {
            thinking: thinking.to_string(),
            signature: signature.to_string(),
        },
    }
}

/// Convert harness messages to Anthropic message format.
///
/// This function uses a bespoke conversion instead of the shared
/// [`MessageConverter`](super::convert::MessageConverter) trait because
/// the Anthropic API requires the system prompt as a separate top-level
/// field rather than as a message, and thinking blocks are sent back only
/// for messages of the provider named by `replay_thinking_from`.
///
/// Returns `(system, messages)` — the system prompt is a top-level field in
/// Anthropic's API, not a message.
fn convert_messages(
    messages: &[AgentMessage],
    system_prompt: &str,
    replay_thinking_from: Option<&str>,
    cache: Option<&CacheControl>,
) -> (Option<String>, Vec<AnthropicMessage>) {
    let system = if system_prompt.is_empty() {
        None
    } else {
        Some(system_prompt.to_string())
    };

    let mut result: Vec<AnthropicMessage> = Vec::new();
    let mut cache_points: Vec<(usize, usize, CacheControl)> = Vec::new();

    for msg in messages {
        let AgentMessage::Llm(llm) = msg else {
            continue;
        };
        match llm {
            LlmMessage::User(user) => {
                let text = ContentBlock::extract_text(&user.content);
                result.push(AnthropicMessage {
                    role: "user".to_string(),
                    content: vec![AnthropicContentBlock::Text {
                        text,
                        cache_control: None,
                    }],
                });
            }
            LlmMessage::Assistant(assistant) => {
                let replay = replay_thinking_from == Some(assistant.provider.as_str())
                    && ClaudeModel::parse(&assistant.model_id).family != ClaudeFamily::Other;
                let content = assistant_blocks(assistant, replay);
                if !content.is_empty() {
                    result.push(AnthropicMessage {
                        role: "assistant".to_string(),
                        content,
                    });
                }
            }
            LlmMessage::ToolResult(tool_result) => {
                let text = ContentBlock::extract_text(&tool_result.content);
                let block = AnthropicContentBlock::ToolResult {
                    tool_use_id: tool_result.tool_call_id.clone(),
                    content: text,
                    cache_control: None,
                };

                // Combine consecutive tool results into a single user message.
                if let Some(last) = result.last_mut()
                    && last.role == "user"
                    && last
                        .content
                        .iter()
                        .all(|b| matches!(b, AnthropicContentBlock::ToolResult { .. }))
                {
                    last.content.push(block);
                } else {
                    result.push(AnthropicMessage {
                        role: "user".to_string(),
                        content: vec![block],
                    });
                }
            }
            // Unknown future LlmMessage variant: nothing sensible to send to
            // Anthropic, so drop it — same as messages skipped elsewhere in
            // this loop (e.g. non-LLM AgentMessage variants).
            &_ => {}
        }
        if let Some(cache) = cache
            && let Some(CacheHint::Write { ttl }) = msg.cache_hint()
            && let Some(last) = result.last()
        {
            let control = if *ttl < Duration::from_hours(1) {
                CacheControl::new(CacheLifetime::Default)
            } else {
                cache.clone()
            };
            cache_points.push((result.len() - 1, last.content.len() - 1, control));
        }
    }

    for (message, block, control) in cache_points.into_iter().rev().take(2) {
        mark_cache_point(&mut result, message, block, control);
    }

    (system, result)
}

/// The blocks of one assistant turn, without trailing thinking blocks.
fn assistant_blocks(
    assistant: &swink_agent::AssistantMessage,
    replay: bool,
) -> Vec<AnthropicContentBlock> {
    let mut content = Vec::new();
    for block in &assistant.content {
        match block {
            ContentBlock::Thinking {
                thinking,
                signature: Some(signature),
            } if replay => {
                content.push(replayed_thinking(thinking, signature));
            }
            ContentBlock::Text { text } if !text.is_empty() => {
                content.push(AnthropicContentBlock::Text {
                    text: text.clone(),
                    cache_control: None,
                });
            }
            ContentBlock::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                // Issue #619: loop-level scrub coerces incomplete tool-use
                // blocks into object-typed arguments before reaching here.
                // Debug builds assert the invariant to catch regressions.
                debug_assert!(
                    arguments.is_object(),
                    "anthropic adapter: tool_use arguments must be a JSON object (got {arguments:?}); loop-level sanitize_incomplete_tool_calls should have coerced this before dispatch"
                );
                content.push(AnthropicContentBlock::ToolUse {
                    id: id.clone(),
                    name: name.clone(),
                    input: arguments.clone(),
                    cache_control: None,
                });
            }
            _ => {}
        }
    }
    while content
        .last()
        .is_some_and(AnthropicContentBlock::is_thinking)
    {
        content.pop();
    }
    content
}

/// Puts `cache` on the block at (`message`, `block`), or on the nearest
/// earlier block that can carry a cache point.
fn mark_cache_point(
    messages: &mut [AnthropicMessage],
    message: usize,
    block: usize,
    cache: CacheControl,
) {
    let slot = messages[..=message]
        .iter_mut()
        .rev()
        .enumerate()
        .flat_map(|(depth, entry)| {
            let end = if depth == 0 {
                block + 1
            } else {
                entry.content.len()
            };
            entry.content[..end].iter_mut().rev()
        })
        .find_map(AnthropicContentBlock::cache_slot);
    if let Some(slot) = slot {
        *slot = Some(cache);
    }
}

/// Parse Anthropic's SSE streaming response into `AssistantMessageEvent` values.
#[allow(clippy::too_many_lines)]
fn parse_sse_stream(
    response: reqwest::Response,
    cancellation_token: CancellationToken,
    on_raw_payload: Option<swink_agent::OnRawPayload>,
) -> impl Stream<Item = AssistantMessageEvent> + Send {
    let line_stream = sse_paired_events_with_callback(response.bytes_stream(), on_raw_payload);

    let state = SseStreamState {
        blocks: BlockAccumulator::default(),
        provider_blocks: HashMap::new(),
        usage: Usage::default(),
        stop_reason: None,
        refusal: None,
    };

    crate::sse::sse_adapter_stream(
        line_stream,
        cancellation_token,
        state,
        "operation cancelled",
        |item, state| match item {
            None => {
                let mut events = swink_agent::stream_assembly::finalize_blocks(state);
                events.push(AssistantMessageEvent::error_network(
                    "Anthropic stream ended unexpectedly",
                ));
                SseAction::Done(events)
            }
            Some(SseEvent { event_type, data })
                if event_type == crate::sse::SSE_TRANSPORT_ERROR_EVENT =>
            {
                let mut events = swink_agent::stream_assembly::finalize_blocks(state);
                events.push(AssistantMessageEvent::error_network(format!(
                    "Anthropic {data}",
                )));
                SseAction::Done(events)
            }
            Some(SseEvent { event_type, data })
                if event_type == crate::sse::SSE_PROTOCOL_ERROR_EVENT =>
            {
                let mut events = swink_agent::stream_assembly::finalize_blocks(state);
                events.push(AssistantMessageEvent::error(format!("Anthropic {data}")));
                SseAction::Done(events)
            }
            Some(SseEvent { event_type, data }) => {
                let mut done = false;
                let events = process_sse_event(&event_type, &data, state, &mut done);
                if done {
                    SseAction::Done(events)
                } else {
                    SseAction::Continue(events)
                }
            }
        },
    )
}

fn malformed_event_parse_error(
    state: &mut SseStreamState,
    event_type: &str,
    error: &serde_json::Error,
) -> Vec<AssistantMessageEvent> {
    error!(event_type, error = %error, "Anthropic SSE JSON parse error");
    let mut events = swink_agent::stream_assembly::finalize_blocks(state);
    events.push(AssistantMessageEvent::error(format!(
        "Anthropic {event_type} JSON parse error: {error}",
    )));
    events
}

fn malformed_event_protocol_error(
    state: &mut SseStreamState,
    event_type: &str,
    message: impl std::fmt::Display,
) -> Vec<AssistantMessageEvent> {
    error!(event_type, error = %message, "Anthropic SSE protocol error");
    let mut events = swink_agent::stream_assembly::finalize_blocks(state);
    events.push(AssistantMessageEvent::error(format!(
        "Anthropic {event_type} protocol error: {message}",
    )));
    events
}

fn required_index(parsed: &Value) -> Result<usize, String> {
    let Some(index) = parsed.get("index") else {
        return Err("missing required field `index`".to_string());
    };
    let Some(index) = index.as_u64() else {
        return Err("required field `index` must be a non-negative integer".to_string());
    };
    index
        .try_into()
        .map_err(|_| "required field `index` exceeds platform usize".to_string())
}

fn required_non_empty_str<'a>(parsed: &'a Value, pointer: &str) -> Result<&'a str, String> {
    let Some(value) = parsed.pointer(pointer).and_then(Value::as_str) else {
        return Err(format!("missing required field `{pointer}`"));
    };
    if value.is_empty() {
        return Err(format!("required field `{pointer}` must not be empty"));
    }
    Ok(value)
}

/// Process a single SSE event and return the resulting harness events.
#[allow(clippy::too_many_lines)]
fn process_sse_event(
    event_type: &str,
    data: &str,
    state: &mut SseStreamState,
    done: &mut bool,
) -> Vec<AssistantMessageEvent> {
    let mut events = Vec::new();

    match event_type {
        "message_start" => {
            // Extract input token usage from message_start
            let parsed = match serde_json::from_str::<Value>(data) {
                Ok(parsed) => parsed,
                Err(parse_error) => {
                    *done = true;
                    return malformed_event_parse_error(state, event_type, &parse_error);
                }
            };
            if let Some(model_id) = parsed.pointer("/message/model").and_then(Value::as_str) {
                events.push(AssistantMessageEvent::ModelServed {
                    model_id: model_id.to_owned(),
                });
            }
            if let Some(input) = parsed
                .pointer("/message/usage/input_tokens")
                .and_then(Value::as_u64)
            {
                state.usage.input = input;
            }
            if let Some(cache_read) = parsed
                .pointer("/message/usage/cache_read_input_tokens")
                .and_then(Value::as_u64)
            {
                state.usage.cache_read = cache_read;
            }
            if let Some(cache_write) = parsed
                .pointer("/message/usage/cache_creation_input_tokens")
                .and_then(Value::as_u64)
            {
                state.usage.cache_write = cache_write;
            }
        }

        "content_block_start" => {
            let parsed = match serde_json::from_str::<Value>(data) {
                Ok(parsed) => parsed,
                Err(parse_error) => {
                    *done = true;
                    return malformed_event_parse_error(state, event_type, &parse_error);
                }
            };
            let index = match required_index(&parsed) {
                Ok(index) => index,
                Err(error) => {
                    *done = true;
                    return malformed_event_protocol_error(state, event_type, error);
                }
            };
            let block_type = parsed
                .pointer("/content_block/type")
                .and_then(Value::as_str)
                .unwrap_or("");

            match block_type {
                "text" => {
                    events.extend(state.blocks.ensure_text_open());
                    // Always register the provider→harness index mapping so
                    // subsequent content_block_delta events can route by
                    // provider index.  ensure_text_open is idempotent, but
                    // the provider may use a fresh index for the same block.
                    if let Some(content_index) = state.blocks.text_index() {
                        state
                            .provider_blocks
                            .insert(index, (BlockType::Text, content_index));
                    }
                }
                "thinking" => {
                    events.extend(state.blocks.ensure_thinking_open());
                    if let Some(content_index) = state.blocks.thinking_index() {
                        state
                            .provider_blocks
                            .insert(index, (BlockType::Thinking, content_index));
                    }
                }
                "redacted_thinking" => {
                    events.extend(state.blocks.ensure_thinking_open());
                    if let Some(data) = parsed
                        .pointer("/content_block/data")
                        .and_then(Value::as_str)
                    {
                        state
                            .blocks
                            .set_thinking_signature(format!("{REDACTED_THINKING_PREFIX}{data}"));
                    }
                    if let Some(content_index) = state.blocks.thinking_index() {
                        state
                            .provider_blocks
                            .insert(index, (BlockType::Thinking, content_index));
                    }
                }
                "tool_use" => {
                    let id = match required_non_empty_str(&parsed, "/content_block/id") {
                        Ok(id) => id.to_string(),
                        Err(error) => {
                            *done = true;
                            return malformed_event_protocol_error(state, event_type, error);
                        }
                    };
                    let name = match required_non_empty_str(&parsed, "/content_block/name") {
                        Ok(name) => name.to_string(),
                        Err(error) => {
                            *done = true;
                            return malformed_event_protocol_error(state, event_type, error);
                        }
                    };
                    let (content_index, start_ev) = state.blocks.open_tool_call(id, name);
                    state
                        .provider_blocks
                        .insert(index, (BlockType::ToolUse, content_index));
                    events.push(start_ev);
                }
                _ => {}
            }
        }

        "content_block_delta" => {
            let parsed = match serde_json::from_str::<Value>(data) {
                Ok(parsed) => parsed,
                Err(parse_error) => {
                    *done = true;
                    return malformed_event_parse_error(state, event_type, &parse_error);
                }
            };
            let index = match required_index(&parsed) {
                Ok(index) => index,
                Err(error) => {
                    *done = true;
                    return malformed_event_protocol_error(state, event_type, error);
                }
            };
            let delta_type = parsed
                .pointer("/delta/type")
                .and_then(Value::as_str)
                .unwrap_or("");

            if let Some(&(block_type, content_index)) = state.provider_blocks.get(&index) {
                match delta_type {
                    "text_delta" => {
                        debug_assert!(
                            matches!(block_type, BlockType::Text),
                            "text_delta on non-text provider block"
                        );
                        if let Some(text) = parsed.pointer("/delta/text").and_then(Value::as_str) {
                            // Use the provider-mapped content_index so the
                            // event always carries the index registered at
                            // content_block_start — matching pre-migration
                            // behaviour exactly.
                            events.push(AssistantMessageEvent::TextDelta {
                                content_index,
                                delta: text.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        debug_assert!(
                            matches!(block_type, BlockType::Thinking),
                            "thinking_delta on non-thinking provider block"
                        );
                        if let Some(thinking) =
                            parsed.pointer("/delta/thinking").and_then(Value::as_str)
                        {
                            events.push(AssistantMessageEvent::ThinkingDelta {
                                content_index,
                                delta: thinking.to_string(),
                            });
                        }
                    }
                    "signature_delta" => {
                        debug_assert!(
                            matches!(block_type, BlockType::Thinking),
                            "signature_delta on non-thinking provider block"
                        );
                        if matches!(block_type, BlockType::Thinking)
                            && let Some(signature) =
                                parsed.pointer("/delta/signature").and_then(Value::as_str)
                        {
                            state.blocks.set_thinking_signature(signature.to_string());
                        }
                    }
                    "input_json_delta" => {
                        if let Some(json) = parsed
                            .pointer("/delta/partial_json")
                            .and_then(Value::as_str)
                        {
                            events.push(BlockAccumulator::tool_call_delta(
                                content_index,
                                json.to_string(),
                            ));
                        }
                    }
                    _ => {}
                }
            }
        }

        "content_block_stop" => {
            let parsed = match serde_json::from_str::<Value>(data) {
                Ok(parsed) => parsed,
                Err(parse_error) => {
                    *done = true;
                    return malformed_event_parse_error(state, event_type, &parse_error);
                }
            };
            let index = match required_index(&parsed) {
                Ok(index) => index,
                Err(error) => {
                    *done = true;
                    return malformed_event_protocol_error(state, event_type, error);
                }
            };

            if let Some((block_type, content_index)) = state.provider_blocks.remove(&index) {
                match block_type {
                    BlockType::Text => {
                        events.extend(state.blocks.close_text());
                    }
                    BlockType::Thinking => {
                        let signature = parsed
                            .pointer("/signature")
                            .and_then(Value::as_str)
                            .map(String::from);
                        events.extend(state.blocks.close_thinking(signature));
                    }
                    BlockType::ToolUse => {
                        events.extend(state.blocks.close_tool_call(content_index));
                    }
                }
            }
        }

        "message_delta" => {
            let parsed = match serde_json::from_str::<Value>(data) {
                Ok(parsed) => parsed,
                Err(parse_error) => {
                    *done = true;
                    return malformed_event_parse_error(state, event_type, &parse_error);
                }
            };
            // Extract stop reason
            if let Some(reason) = parsed.pointer("/delta/stop_reason").and_then(Value::as_str) {
                if reason == "refusal" {
                    state.refusal = Some(
                        parsed
                            .pointer("/delta/stop_details/category")
                            .and_then(Value::as_str)
                            .unwrap_or("unspecified")
                            .to_owned(),
                    );
                }
                state.stop_reason = Some(match reason {
                    "tool_use" => StopReason::ToolUse,
                    "max_tokens" => StopReason::Length,
                    _ => StopReason::Stop,
                });
            }

            // Extract output token usage
            if let Some(output) = parsed
                .pointer("/usage/output_tokens")
                .and_then(Value::as_u64)
            {
                state.usage.output = output;
            }
        }

        "message_stop" => {
            *done = true;
            events.extend(swink_agent::stream_assembly::finalize_blocks(state));

            if let Some(category) = state.refusal.take() {
                events.push(AssistantMessageEvent::error_content_filtered(format!(
                    "Anthropic declined the request (refusal category: {category})"
                )));
                return events;
            }

            let stop_reason = state.stop_reason.unwrap_or(StopReason::Stop);
            state.usage.total = state.usage.input
                + state.usage.output
                + state.usage.cache_read
                + state.usage.cache_write;

            events.push(AssistantMessageEvent::Done {
                stop_reason,
                usage: state.usage.clone(),
                cost: Cost::default(),
            });
        }

        "error" => {
            *done = true;
            let parsed = match serde_json::from_str::<Value>(data) {
                Ok(parsed) => Some(parsed),
                Err(parse_error) => {
                    return malformed_event_parse_error(state, event_type, &parse_error);
                }
            };
            events.extend(swink_agent::stream_assembly::finalize_blocks(state));
            let msg = parsed
                .as_ref()
                .and_then(|v| {
                    v.pointer("/error/message")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .unwrap_or_else(|| format!("Anthropic stream error: {data}"));
            let error_type = parsed
                .as_ref()
                .and_then(|v| v.pointer("/error/type").and_then(Value::as_str));
            let msg = match error_type {
                Some(kind @ ("authentication_error" | "permission_error")) => {
                    format!("Anthropic auth error: {kind}")
                }
                _ => msg,
            };

            error!(error = %msg, "Anthropic stream error");

            let event = match error_type {
                Some("authentication_error" | "permission_error") => {
                    AssistantMessageEvent::error_auth(&msg)
                }
                Some("rate_limit_error") => AssistantMessageEvent::error_throttled(&msg),
                Some("invalid_request_error") => {
                    if crate::classify::is_context_overflow_message(&msg) {
                        // "prompt is too long: X tokens > Y maximum"
                        AssistantMessageEvent::error_context_overflow(&msg)
                    } else {
                        // Deterministic client error — not a retryable
                        // network fault.
                        AssistantMessageEvent::error(&msg)
                    }
                }
                Some("overloaded_error" | "api_error" | "server_error") => {
                    AssistantMessageEvent::error_network(&msg)
                }
                _ => AssistantMessageEvent::error(&msg),
            };
            events.push(event);
        }

        // Ignore ping and other unknown event types
        _ => {}
    }

    events
}

impl swink_agent::stream_assembly::StreamFinalize for SseStreamState {
    fn drain_open_blocks(&mut self) -> Vec<swink_agent::stream_assembly::OpenBlock> {
        self.provider_blocks.clear();
        swink_agent::stream_assembly::StreamFinalize::drain_open_blocks(&mut self.blocks)
    }
}

// Event/data pairing is now handled by `crate::sse::sse_paired_events`.

// ─── Compile-time assertions ────────────────────────────────────────────────

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AnthropicStreamFn>();
};

// ─── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "anthropic_tests.rs"]
mod tests;
