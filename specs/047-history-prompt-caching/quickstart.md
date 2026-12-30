# Quickstart: Prompt Caching for Conversation History

## Cache history on Anthropic

```rust
use swink_agent::{CacheStrategy, StreamOptions};

let stream_options = StreamOptions::default().with_cache_strategy(CacheStrategy::Auto);
let options = options.with_stream_options(stream_options);
```

Each request now carries cache points on the tools, the system prompt and the conversation history. Read the result from the usage of each assistant message: `usage.cache_read` and `usage.cache_write`.

## Keep the cache for an hour

For an agent whose turns are often more than five minutes apart:

```rust
use swink_agent::{CacheLifetime, CacheStrategy, StreamOptions};

let stream_options = StreamOptions::default()
    .with_cache_strategy(CacheStrategy::Auto)
    .with_cache_lifetime(CacheLifetime::Extended);
```

Writes cost twice the input rate instead of 1.25 times, so use this only when turns are that far apart.

## Dynamic system prompt that does not break the cache

```rust
use swink_agent::DynamicPromptPlacement;

let options = options
    .with_dynamic_system_prompt(|| format!("Current time: {}", now()))
    .with_dynamic_system_prompt_placement(DynamicPromptPlacement::End);
```

The default placement is `Start`, which puts the text ahead of all history: any change to it changes the request from the first message on. Use `End` whenever caching is on and the text changes between calls.

## Drop history in chunks

```rust
use swink_agent::SlidingWindowTransformer;

let window = SlidingWindowTransformer::new(100_000, 50_000, 2).with_compaction_target(60_000);
let options = options.with_transform_context(window);
```

When history passes 100,000 tokens the window compacts to 60,000 and then leaves it alone until it reaches 100,000 again. Between drops the history only grows at the end, so the cached prefix stays valid.

## OpenAI Responses and Codex

```rust
let stream_options = StreamOptions::default().with_session_id("agent-main");
```

The Responses adapter sends it as `prompt_cache_key`; the Codex adapter sends it as the `session_id` header on every request. Caching itself is automatic on these providers.

## Gemini

Nothing to set. Gemini caches matching prefixes by itself. The cached share shows in `usage.cache_read`.

## Moving off `CacheConfig`

```rust
let options = options.with_cache_config(CacheConfig::new(ttl, min_tokens, intervals));
```

becomes

```rust
let options = options.with_stream_options(
    StreamOptions::default().with_cache_strategy(CacheStrategy::Auto),
);
```

`CacheConfig` never changed what was sent to a provider. Its minimum-token threshold and refresh interval have no replacement: providers enforce their own minimum and refresh entries on every read.

## Check that it works

1. Run two turns with caching on.
2. On the second turn's assistant message, `usage.cache_read` should be close to the input size of the first turn.
3. If it stays at zero, something in the prefix changes between calls: the tool list, the system prompt, or a dynamic prompt placed at `Start`.
