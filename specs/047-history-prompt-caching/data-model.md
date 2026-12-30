# Data Model: Prompt Caching for Conversation History

## New Types

### CacheLifetime (enum, `swink_agent`)

How long a provider should keep a cache entry. `#[non_exhaustive]`, `Debug, Clone, Copy, Default, PartialEq, Eq`.

| Variant | Meaning | Anthropic wire |
|---------|---------|----------------|
| `Default` (default) | The provider's default lifetime | no `ttl` field |
| `Extended` | The provider's longer lifetime | `"ttl": "1h"` on every cache point |

Ignored by adapters whose provider has no lifetime setting, and when the caching strategy is `None`.

### DynamicPromptPlacement (enum, `swink_agent`)

Where the per-call dynamic system prompt message goes in the message list. `#[non_exhaustive]`, `Debug, Clone, Copy, Default, PartialEq, Eq`.

| Variant | Meaning |
|---------|---------|
| `Start` (default) | Index 0, ahead of all stored history (0.17.0 behavior) |
| `End` | After every stored message |

## Changed Types

### StreamOptions (struct, `#[non_exhaustive]`)

| Field | Type | Change |
|-------|------|--------|
| `cache_lifetime` | `CacheLifetime` | new; default `Default` |
| `session_id` | `Option<String>` | unchanged type; now read by the Responses and Codex adapters |
| `cache_strategy` | `CacheStrategy` | unchanged type; `Auto` now also drives history cache points |

Method added: `with_cache_lifetime(CacheLifetime) -> Self`.

### AgentOptions (struct, `#[non_exhaustive]`)

| Field | Type | Change |
|-------|------|--------|
| `dynamic_prompt_placement` | `DynamicPromptPlacement` | new; default `Start` |
| `cache_config` | `Option<CacheConfig>` | deprecated |

Method added: `with_dynamic_system_prompt_placement(DynamicPromptPlacement) -> Self`. Method deprecated: `with_cache_config`.

### AgentLoopConfig (struct)

| Field | Type | Change |
|-------|------|--------|
| `dynamic_prompt_placement` | `DynamicPromptPlacement` | new; default `Start` |
| `cache_config`, `cache_state` | | deprecated |

`AgentLoopConfig` has a crate-private field, so hosts cannot build it with a struct literal and the new public field breaks no one, as with `live_stream_deltas` in 0.17.0.

### SlidingWindowTransformer (struct)

| Field | Type | Change |
|-------|------|--------|
| `compaction_target` | `Option<usize>` (private) | new; `None` by default |

Method added: `with_compaction_target(tokens: usize) -> Self`. Methods deprecated: `with_cached_prefix_len`, `set_cached_prefix_len`, `publish_cached_prefix`, `cached_prefix_len`.

Rule: with a target `t` below `normal_budget`, a non-overflow pass over a history above `normal_budget` compacts to `t`. In every other case behavior is unchanged.

### CacheHint (enum, unchanged shape)

`Write { ttl }` is now the history boundary mark on the per-call copy of a message. `Read` is deprecated. The serde form is unchanged.

## Derived Values (no stored state)

| Value | Derivation, over the stored messages of the current call |
|-------|------------|
| Newest history boundary | the last stored message |
| Previous history boundary | the stored message just before the last assistant message, if any and if different from the newest boundary |

Both are marked only when `cache_strategy` is `Auto`, and only on the per-call copy.

## Wire Fields by Adapter

| Adapter | Field | When |
|---------|-------|------|
| Anthropic | `cache_control: {"type":"ephemeral"}` on the last block of each marked message (at most two) | `Auto` |
| Anthropic | `"ttl":"1h"` inside every `cache_control` | `Auto` and `Extended` |
| Responses | `prompt_cache_key` | `session_id` set and the host did not set the key in `ServingOptions::extra` |
| Codex | `session_id` header = `session_id` | `session_id` set and a valid header value |
| Gemini | none added; reads `usageMetadata.cachedContentTokenCount` | always |

## Deprecated (kept, unchanged behavior)

`CacheConfig`, `CacheState`, `CacheHint::Read`, `CacheConfigData`, `AgentConfig::cache_config`, `AgentConfig::with_cache_config`, `AgentEvent::CacheAction`, `AgentError::CacheMiss`.
