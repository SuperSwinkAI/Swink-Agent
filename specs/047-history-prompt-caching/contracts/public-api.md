# Public API Contract: Prompt Caching for Conversation History

Crates: `swink-agent`, `swink-agent-adapters`. Target release: 0.18.0.

## Added (`swink-agent`)

| Symbol | Kind | Contract |
|--------|------|----------|
| `CacheLifetime` | enum, `#[non_exhaustive]` | `Default` (default), `Extended`. Re-exported from the crate root |
| `StreamOptions::cache_lifetime` | field | `CacheLifetime`, default `Default` |
| `StreamOptions::with_cache_lifetime` | builder | sets the field |
| `DynamicPromptPlacement` | enum, `#[non_exhaustive]` | `Start` (default), `End`. Re-exported from the crate root |
| `AgentOptions::dynamic_prompt_placement` | field | default `Start` |
| `AgentOptions::with_dynamic_system_prompt_placement` | builder | sets the field |
| `AgentLoopConfig::dynamic_prompt_placement` | field | default `Start` |
| `testing::adjacent_user_message_cases` | function (`testkit`) | fixture shared by the adapter adjacency tests |
| Gemini presets | catalog data | cache-read rates for 3.8 Flash, 3.5 Flash-Lite, 3.1 Pro Preview, 3 Flash Preview |
| Catalog pricing | behavior | cached tokens of a preset without a cache-read rate are priced at the input rate instead of zero |
| `SlidingWindowTransformer::with_compaction_target` | builder | `usize` tokens; a value at or above the normal budget has no effect |

## Changed behavior

| Surface | 0.17.0 | 0.18.0 | Who is affected |
|---------|--------|--------|-----------------|
| `CacheStrategy::Auto` on Anthropic | `cache_control` on the last tool and the system block | the same, plus `cache_control` on up to two history messages | every host that sets `Auto` |
| `StreamOptions::session_id` on OpenAI Responses | ignored | sent as `prompt_cache_key` unless the host set that key in `ServingOptions::extra` | hosts that set `session_id` |
| `StreamOptions::session_id` on Codex | ignored; fresh UUID per request | sent as the `session_id` header | hosts that set `session_id` |
| Gemini `Usage` | `cache_read` always 0; `input` is the full prompt count | `cache_read` is the cached count; `input` excludes it; `total` unchanged | hosts that read Gemini usage or price from it |

## Guarantees

- `CacheStrategy::None` (the default), no `session_id`, `CacheLifetime::Default`, `DynamicPromptPlacement::Start` and no compaction target: every adapter's request body is byte-identical to 0.17.0.
- A request to Anthropic never carries more than four `cache_control` points.
- No `cache_control` is placed on or after the dynamic system prompt message. With a dynamic prompt at `Start`, that means no history cache point at all.
- With a `CacheConfig` set, the core adds no history boundary marks and passes the `CacheConfig` hints through unchanged. The Anthropic adapter then places history points on the last two messages that carry `CacheHint::Write`; `CacheHint::Read` places none.
- A history `cache_control` is `"1h"` only when both the lifetime is `Extended` and the message's `CacheHint::Write { ttl }` is at least one hour. The loop always sets the ttl from the lifetime.
- The proxy body never carries `cache_hint` under `CacheStrategy::Auto`. With `None` it is as in 0.17.0.
- A compaction target never removes the newest turn that the budget alone would keep: when anchors plus the newest message exceed the target, that pass uses the budget.
- A catalog preset with no cache-read rate prices cached tokens at its input rate. Host `ModelRates` are unchanged: an unset rate there is documented as free.
- With `Extended`, every `cache_control` in the request carries `"ttl": "1h"`. With `Default`, none carries `ttl`.
- With `DynamicPromptPlacement::End`, the stored messages of call N appear at the same positions with the same content in call N+1, unless a transformer removed history in between.
- The dynamic message is never stored in history.
- The serde form of `LlmMessage` and `CacheHint` is unchanged.
- The framework never creates, refreshes or deletes provider-side cache resources.

## Deprecated (`#[deprecated(since = "0.18.0")]`, still functional)

| Symbol | Replacement named in the note |
|--------|-------------------------------|
| `CacheConfig`, `AgentOptions::cache_config`, `AgentOptions::with_cache_config` | `StreamOptions::with_cache_strategy(CacheStrategy::Auto)` and `with_cache_lifetime` |
| `CacheConfigData`, `AgentConfig::cache_config`, `AgentConfig::with_cache_config` | none; the caching strategy is set in code |
| `CacheState`, `AgentLoopConfig::cache_config`, `AgentLoopConfig::cache_state` | none; providers decide writes and reads |
| `CacheHint::Read` | none; `Write` marks a history boundary |
| `AgentEvent::CacheAction` | `Usage::cache_read` and `Usage::cache_write` on each assistant message |
| `AgentError::CacheMiss` | none; no supported provider reports a cache miss as an error |
| `SlidingWindowTransformer::{with_cached_prefix_len, set_cached_prefix_len, publish_cached_prefix, cached_prefix_len}` | `with_compaction_target` |

## Not provided

- Cache lifetime for OpenAI models. Set `prompt_cache_retention` or `prompt_cache_options` through `ServingOptions::extra`.
- Explicit Gemini cache resources.
- Caching on the Bedrock adapter.
- `cache_lifetime` in the serializable `StreamOptionsConfig`.
