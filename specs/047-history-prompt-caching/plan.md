# Implementation Plan: Prompt Caching for Conversation History

**Branch**: `047-history-prompt-caching` | **Date**: 2026-12-27 | **Spec**: [spec.md](./spec.md)
**Input**: Feature specification from `/specs/047-history-prompt-caching/spec.md`

## Summary

Make provider-side caching cover conversation history. The core marks the last stored message of each request, and the stored message just before the last assistant message, with the existing `CacheHint` annotation when `CacheStrategy::Auto` is set; the Anthropic adapter turns those marks into `cache_control` on message blocks. A new placement option puts the dynamic system prompt after stored history. A two-valued cache lifetime maps to Anthropic's one-hour `ttl`. The sliding window gets an optional lower target. The Responses and Codex adapters use the existing `StreamOptions::session_id` as the cache routing key, and the Gemini adapter reports cached tokens. `CacheConfig` and what serves it are deprecated, not removed.

No new crate, module, trait or dependency. Three small public additions: two enums and one builder method each on `StreamOptions`, `AgentOptions` and `SlidingWindowTransformer`.

## Technical Context

**Language/Version**: Rust latest stable (edition 2024)
**Primary Dependencies**: none added. `swink-agent` (core), `swink-agent-adapters`, `swink-agent-local-llm` (tests only)
**Storage**: N/A. No state is added: both history boundaries are derived from the message list of the current call
**Testing**: unit tests beside the code (`*_tests.rs`), core integration tests in `tests/suite/`, adapter wire tests in `adapters/tests/suite/` (wiremock), live tests `#[ignore]`d and skipped without credentials
**Target Platform**: all platforms the workspace builds on
**Project Type**: library changes in three existing crates
**Performance Goals**: no extra pass over history beyond one clone-time walk of the per-call message list, which already exists
**Constraints**: with caching off and no new option set, every adapter's request body is byte-identical to 0.17.0 (SC-004). No inline code comments (CLAUDE.md). `#[forbid(unsafe_code)]`
**Scale/Scope**: about 150 lines of non-test Rust across 9 files, plus tests

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

| Principle | Status | Notes |
|-----------|--------|-------|
| I. Library-First | PASS | Changes stay inside existing crates and their public APIs. No service, no new crate. |
| II. Test-Driven Development | PASS | Every implementation task in `tasks.md` follows a task that adds its failing test. Byte-identity with 0.17.0 is guarded by a test written first (T001). |
| III. Efficiency & Performance | PASS | Boundaries are computed in the function that already builds the per-call message list. No new allocation per message; no state. |
| IV. Leverage the Ecosystem | PASS | Uses the providers' own caching. No client-side cache, no provider cache resources. |
| V. Provider Agnosticism | PASS | The core emits a provider-neutral mark (`CacheHint`) and a neutral lifetime. Only adapters know `cache_control`, `ttl`, `prompt_cache_key`, `session_id`, `cachedContentTokenCount`. Adapters without host-controlled caching ignore all of it. |
| VI. Safety & Correctness | PASS | Off by default. The cache point is never placed on per-call content, so a cache entry can never be keyed on the dynamic prompt. Cache point count is bounded at four by construction. |

**Post-design re-check**: PASS. The design adds no abstraction: no trait, no builder type, no state struct.

## Complexity Tracking

No violations. One judgement call recorded:

| Choice | Why | Simpler alternative rejected because |
|--------|-----|--------------------------------------|
| Reuse `CacheHint::Write { ttl }` as the boundary mark although `CacheConfig` is deprecated | The field already exists on every `LlmMessage`, is part of the frozen serde form, and adapters receive it with the message | A new marker field on `LlmMessage` would change the frozen wire format; passing indices through `StreamOptions` would duplicate what the message already carries |

## Design

### Core: history boundaries (FR-001 to FR-005, FR-007)

`build_llm_messages` (`src/loop_/turn.rs`) already produces the per-call copy of the message list. When `config.stream_options.cache_strategy` is `Auto`, it:

1. clears `cache_hint` on every copied message (so marks left by the deprecated `CacheConfig` path never reach an adapter as boundaries);
2. sets `CacheHint::Write { ttl }` on the last stored message;
3. sets the same on the stored message just before the last assistant message, if there is one and it is not the same message.

`ttl` is 300 seconds for `CacheLifetime::Default` and 3,600 seconds for `Extended`. It is informational; the adapter takes the lifetime from `StreamOptions`.

This happens before the dynamic message is added, so the dynamic message never carries a mark (FR-002, FR-011). Stored history is not touched, so events, checkpoints and the pause snapshot are unchanged. With `CacheStrategy::None` the function does none of this (FR-005).

### Anthropic adapter (FR-001, FR-003, FR-013, FR-014)

Under `Auto`, `convert_messages` puts `cache_control` on the last block of each output message that came from a marked `LlmMessage`. The `Text`, `ToolUse` and `ToolResult` block variants gain an optional `cache_control` that is skipped when absent, so unmarked requests serialize as before. If a marked message produces no output message or no block that can carry a point, the mark moves to the nearest earlier output block. At most the last two marks are honored. `CacheControl` gains an optional `ttl`, set to `"1h"` on every point (tools, system, history) when `options.cache_lifetime` is `Extended`.

### Dynamic prompt placement (FR-008 to FR-011)

`DynamicPromptPlacement { Start, End }`, default `Start`, lives next to `AgentLoopConfig` and is carried on `AgentOptions` and `AgentLoopConfig`. `build_llm_messages` inserts at index 0 for `Start` and pushes for `End`. Per-adapter tests pin what each provider receives when a user-role message follows a tool result, a user message or an assistant message, and when it precedes a user message. An adapter is changed only if its test shows the provider would reject the request.

### Cache lifetime (FR-012 to FR-014)

`CacheLifetime { Default, Extended }`, default `Default`, on `StreamOptions` with `with_cache_lifetime`. Not added to the serializable `StreamOptionsConfig`, which does not carry the caching strategy either.

### Sliding window target (FR-020 to FR-023)

`SlidingWindowTransformer::with_compaction_target(tokens)`. In `transform`, when a target is set, the call is not an overflow call and the history is over the normal budget, the window calls the existing `compact_sliding_window_with` with the target as its budget. Otherwise the code path is today's. `compact_sliding_window_with` itself is unchanged, so anchors, tool pairing and the report need no new code. A target at or above the budget is treated as no target.

FR-023 holds without a code change: the compaction pin is only ever set by the deprecated `CacheConfig` path.

### Other providers (FR-015 to FR-019)

- Responses: when `options.session_id` is set and the pass-through `extra` has no `prompt_cache_key`, insert it into `extra`. Not a typed key, so a host value wins.
- Codex: use `options.session_id` for the `session_id` header when set and a valid header value; otherwise a fresh UUID as today.
- Gemini: read `cachedContentTokenCount`; set `usage.cache_read` and subtract it from `input`, the same treatment `responses.rs` gives `cached_tokens`. No request change.
- `CacheStrategy` doc comment: say what `Auto` does per provider.

### Deprecations (FR-006)

`#[deprecated(since = "0.18.0", note = "...")]`, nothing removed, following #1475/#1476. Items: `CacheConfig`, `CacheState`, `CacheHint::Read`, `CacheConfigData`, `AgentOptions::cache_config` and `with_cache_config`, `AgentConfig::cache_config` and `with_cache_config`, `AgentLoopConfig::cache_config` and `cache_state`, `AgentEvent::CacheAction`, `AgentError::CacheMiss`, and `SlidingWindowTransformer::{with_cached_prefix_len, set_cached_prefix_len, publish_cached_prefix, cached_prefix_len}`. Internal uses and their existing tests get `#[allow(deprecated)]`. Behavior of the deprecated path is unchanged.

## Project Structure

### Documentation (this feature)

```text
specs/047-history-prompt-caching/
├── plan.md              # This file
├── spec.md              # Feature specification
├── research.md          # Phase 0 output
├── data-model.md        # Phase 1 output
├── quickstart.md        # Phase 1 output
├── contracts/
│   └── public-api.md    # Phase 1 output
├── checklists/
│   └── requirements.md  # Spec quality checklist
└── tasks.md             # Phase 2 output
```

### Source Code (repository root)

```text
src/
├── stream.rs                     # CacheLifetime, StreamOptions::cache_lifetime, CacheStrategy docs
├── loop_/config.rs               # DynamicPromptPlacement, AgentLoopConfig field
├── loop_/turn.rs                 # build_llm_messages: boundaries and placement
├── loop_/tests.rs                # unit tests for the above
├── agent_options.rs              # placement field and builder; deprecations
├── agent.rs, agent/invoke.rs     # carry the placement into the loop config
├── context_transformer.rs        # with_compaction_target; deprecations
├── context_transformer_tests.rs
├── context_cache.rs, config.rs, error.rs, loop_/event.rs   # deprecations
└── lib.rs                        # re-exports

adapters/src/
├── anthropic.rs, anthropic_tests.rs     # history cache points, ttl
├── responses.rs, responses_tests.rs     # prompt_cache_key
├── codex.rs, codex_tests.rs             # stable session_id
├── google.rs, google_tests.rs           # cached tokens; adjacency
├── openai_compat_tests.rs, ollama_tests.rs, bedrock_tests.rs   # adjacency tests
adapters/tests/suite/
├── mistral.rs                    # adjacency test
└── anthropic_live.rs             # live cache-read test, ignored

local-llm/src/convert_tests.rs    # adjacency test

tests/suite/
├── cache_history.rs              # new: boundaries across turns and tool loops
├── context_compaction.rs         # window still drops with Auto
└── main.rs                       # mod line for the new file
```

**Structure Decision**: Changes land in the files that already own each behavior. One new test file in the core suite; no new source file.
