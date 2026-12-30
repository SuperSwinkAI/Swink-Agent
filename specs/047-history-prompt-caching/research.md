# Research: Prompt Caching for Conversation History

**Date**: 2026-12-27 | **Status**: Complete. The four points marked "Decided" were answered by the maintainer on 2026-12-27.

Sources: the working tree at `integration` (file:line below), the provider documentation read on 2026-12-27, and issue #1492. Nothing here was measured against a live provider.

Documentation read:

- Anthropic prompt caching: https://platform.claude.com/docs/en/build-with-claude/prompt-caching
- OpenAI prompt caching: https://developers.openai.com/api/docs/guides/prompt-caching.md
- Gemini context caching: https://ai.google.dev/gemini-api/docs/caching.md.txt

## What the code does today

| Fact | Evidence |
|---|---|
| `CacheStrategy` has two values, `None` (default) and `Auto` | `src/stream.rs:43-50` |
| Only the Anthropic adapter reads `CacheStrategy`. Under `Auto` it puts `cache_control: {type: "ephemeral"}` on the last tool definition and on the system block. Nothing is put on messages | `adapters/src/anthropic.rs:356-385` |
| Anthropic message content blocks have no `cache_control` field; only tool definitions and the system block do. `CacheControl` has no `ttl` | `adapters/src/anthropic.rs:58-88` |
| No adapter reads `LlmMessage::cache_hint` or `CacheConfig` | grep for `cache_hint`, `CacheHint`, `CacheConfig` in `adapters/src` and `local-llm/src`: no hits outside tests |
| The core does annotate. With `CacheConfig` set, each turn it advances `CacheState`, and marks every message of the prefix with `Write` or `Read`. On a `Write` turn the prefix is the whole current context | `src/loop_/turn.rs:183-232` |
| With `CacheConfig` set, the recorded prefix length is published to the sliding window, which uses `max(anchor, cached_prefix)` as its anchor | `src/loop_/turn.rs:81-99`, `src/context_transformer.rs:171-173` |
| The window never drops anchor messages, and returns without dropping when nothing after the anchor can be removed | `src/context.rs:230-261` |
| The dynamic system prompt is built once per model call as a user message and inserted at index 0, ahead of all history. It is not stored | `src/loop_/turn.rs:256-263`, `426-460` |
| The builder's doc comment says the dynamic prompt is injected "after the system prompt so it does not invalidate provider-side caches" | `src/agent_options.rs:660-663` |
| `CacheMiss` is produced only by matching error text ("cache miss", "cache not found", "cache_miss") | `src/loop_/mod.rs:430-435` |
| The sliding window drops the minimum needed: it keeps the anchor and as many recent messages as fit in the budget | `src/context.rs:213-285` |
| The default agent uses `SlidingWindowTransformer::new(100_000, 50_000, 2)` | `src/agent_options.rs:239` |
| The Codex adapter sends a `session_id` header with a fresh UUID on every request | `adapters/src/codex.rs:354-358` |
| `StreamOptions::session_id` exists ("provider-side session identifier for caching"). Only the proxy adapter reads it | `src/stream.rs:579-580`, `adapters/src/proxy.rs:277` |
| The Responses request has no `prompt_cache_key` field, but `ServingOptions::extra` is flattened into the body and that key is not reserved, so a host can send it today | `adapters/src/responses.rs:97-121`, `258-273` |
| The Anthropic body also merges `ServingOptions::extra` at the top level, and `cache_control` is not a reserved key, so a host can send top-level automatic caching today | `adapters/src/anthropic.rs:418-444` |
| The Gemini adapter reads `promptTokenCount`, `candidatesTokenCount` and `totalTokenCount` only. Cached tokens are dropped | `adapters/src/google.rs:181-188`, `771-776` |
| The Gemini adapter emits one content entry per message and does not merge adjacent user entries | `adapters/src/google.rs:496-530` |
| The Mistral adapter inserts an empty assistant message between a tool result and a following user message | `adapters/src/mistral.rs:258-281` |
| The Anthropic adapter merges consecutive tool results into one user message; other adjacent user messages are sent as separate messages | `adapters/src/anthropic.rs:764-776` |
| The Responses adapter reads `cached_tokens` into `usage.cache_read`. The Anthropic adapter reads `cache_read_input_tokens` and `cache_creation_input_tokens` | `adapters/src/responses.rs:392-415`, `adapters/src/anthropic.rs:929-939` |
| The Bedrock adapter has no caching code | grep `cache` in `adapters/src/bedrock.rs`: no hits |
| No adapter or local-llm test covers a dynamic prompt message or adjacent user messages | grep for `dynamic_system_prompt`, `consecutive user`, `leading user` in `adapters`, `local-llm`: no hits; only core tests and `tests/suite/loop_overflow.rs` |

## Issue #1492 claims

| Claim | Verdict |
|---|---|
| Under 0.17.0 only tools and the system prefix can be cached | Confirmed for what the adapter sends by itself. A host can add top-level `cache_control` through `ServingOptions::extra` today; the issue does not mention this |
| No adapter reads `cache_hint` or `CacheConfig`; `with_cache_config` has no effect on the wire | Confirmed. It is not without effect inside the core: it annotates messages, emits `CacheAction` events and pins the annotated prefix against compaction |
| `build_llm_messages` inserts the dynamic prompt at index 0, which breaks history caching whenever the text changes | Confirmed |
| Mistral, local llama.cpp templates and Gemini have no test coverage for an extra leading or adjacent user message | Confirmed; Ollama and Bedrock have none either |
| `CacheStrategy::Auto` on Google is documented but not implemented | Confirmed: the doc comment at `src/stream.rs:47-49` names Google; `adapters/src/google.rs` has no cache code |
| The Codex adapter sends a fresh `session_id` per request | Confirmed |
| `SlidingWindowTransformer` anchors the first messages and drops from just after them, shifting the prefix every turn once full | Confirmed. The issue says "anchors message 1"; the default anchor is 2 messages |
| Anthropic offers a one-hour lifetime | Confirmed in the Anthropic documentation |
| Suggested placement of the dynamic prompt "just before the final user message" | Works less well than the issue assumes; see "Dynamic prompt placement" |

## What spec 006 promised and the code does not deliver

- Spec 006 FR-013 says the annotations allow "adapters to translate to provider-specific cache control". No task in `specs/006-context-management/tasks.md` (T047 to T076) touches an adapter, and no adapter does it. Tasks T068 and T069 are checked off for the core annotation only.
- Spec 006 FR-012 says the cacheable prefix is the static system prompt and tool descriptions, and the suffix is conversation history. The implementation annotates conversation messages instead (`src/loop_/turn.rs:201-220`), since the system prompt and tools are not messages.
- Spec 006 User Story 6, scenario 3, says the dynamic prompt does not invalidate the cached prefix. That holds for tools and system prompt only. With the insert at index 0 it invalidates everything in `messages`.
- Spec 006 FR-019 and its edge case describe a retryable cache-miss error from the provider. Anthropic documents no such error: a missed or expired cache is silent and shows as cache-write tokens. Gemini's explicit cache resources can expire, but no adapter uses them. The retry path is reachable only through text matching.
- Spec 006 FR-016 (never compact the cached prefix) combined with "prefix is the whole context on a write turn" means that with `CacheConfig` set, every message present at a write turn becomes anchor. The window can then only drop messages added since the last write, so a long conversation cannot be brought under budget. Not observed in a running agent; derived from `src/loop_/turn.rs:201-221`, `src/context_transformer.rs:171-173` and `src/context.rs:230-261`.
- Specs 012 (Anthropic) and 015 (Gemini) contain no caching requirements beyond reading cache token counts on Anthropic (`specs/012-adapter-anthropic/tasks.md:203`).

## Provider facts (verified in documentation)

**Anthropic**

- The cache is a prefix match over `tools`, then `system`, then `messages`. Any change invalidates everything after it.
- Two ways to opt in: a `cache_control` field on individual blocks (explicit cache points), or one top-level `cache_control` on the request (automatic caching), which places the point on the last cacheable block and moves it forward as the conversation grows. The automatic point uses one of the four slots. With four explicit points already present the API returns 400.
- At most 4 cache points per request.
- Each point looks back at most 20 positions for an entry written by an earlier request, counting the point itself. On the Claude API a run of consecutive `tool_use` blocks counts as one position, and so does a run of `tool_result` blocks. Writes happen only at points; the lookback does not find stable content behind a point whose own block changed.
- Lifetime: `{"type": "ephemeral"}` is 5 minutes; `{"type": "ephemeral", "ttl": "1h"}` is one hour. No other values. In one request a longer-lived point must come before shorter-lived ones.
- Price: 5-minute writes 1.25 times base input, 1-hour writes 2 times, reads 0.1 times (0.05 on Opus 5.6/5.5 and Sonnet 5.6/5.5, 0.025 on Fable/Mythos 5.1 and 5.2).
- Minimum cacheable prefix by model: 512 tokens (Fable/Mythos 5.x, Opus 5.x, Sonnet 5.5/5.6, Haiku 5.5), 1,024 (Opus 4.8, Sonnet 5, Sonnet 4.6), 2,048 (Opus 4.7), 4,096 (Opus 4.6, Opus 4.5, Haiku 4.5). Below the minimum nothing is cached and no error is returned.
- Thinking blocks cannot carry `cache_control` but are cached as part of the prefix.
- Automatic caching is available on every platform except Amazon Bedrock `bedrock-runtime`, where a top-level `cache_control` returns 400.
- Usage reports `cache_read_input_tokens`, `cache_creation_input_tokens`, and a breakdown by lifetime.

**OpenAI**

- Caching is automatic. `prompt_cache_key` groups requests and helps routing on models before GPT-5.6; on GPT-5.6 and later routing is automatic and the key only separates cache accounting.
- Lifetime control differs by model generation: `prompt_cache_options.ttl` (`"30m"` default, `"12h"` on the Responses API) on the newest models, `prompt_cache_retention` (`"in_memory"`, `"24h"`) on earlier ones.
- Usage reports `input_tokens_details.cached_tokens`, and `cache_write_tokens` where available.

**Gemini**

- Implicit caching is on by default on Gemini 2.5 and later. All Gemini 4 models support implicit caching only; explicit `cachedContents` resources exist for older models.
- Minimum for Gemini 4 models is 4,096 input tokens. Entries are best-effort with no guaranteed retention.
- From 2027-01-12 cache writes on Gemini 4 cost 1.25 times base input with a default 5-minute minimum lifetime; an opt-out exists.
- On `generateContent`, cached tokens are reported as `usageMetadata.cachedContentTokenCount`.

**Not verified**

- Whether the Codex backend uses the `session_id` header for cache routing. There is no public documentation for that endpoint.
- Whether Gemini accepts two adjacent `user` contents (a function response followed by text). The adapter sends them unmerged today for any user message after a tool result, so the case already occurs; no test pins it.
- How each local llama.cpp chat template renders a user message directly after a tool message.
- Any cost figure. No request was sent.

## Decisions

### History cache point on Anthropic: explicit point, placed by the core

**Decision**: The core marks the last stored message of the request with the existing per-message cache annotation. The Anthropic adapter puts `cache_control` on the last block of the last annotated message that can carry one. The tool and system points stay.

**Rationale**: The dynamic prompt is sent on every call and never stored. If the cache point sits on or after it, each call writes an entry whose key includes that call's dynamic text, and no later call can read it (the documentation's timestamp example describes exactly this). Only the core knows which messages are stored, so the core must name the boundary; the adapter only translates. This is the use the annotation was designed for in spec 006 and it finally gives adapters a reason to read it.

**Alternatives considered**:

- Top-level automatic caching. One field, no bookkeeping, and recommended by Anthropic for multi-turn conversations. Rejected as the mechanism because it places the point on the last block, which is the dynamic message under the end placement, and because it is rejected on one Bedrock endpoint. A host with no dynamic prompt can already use it through `ServingOptions::extra`.
- Adapter puts the point on the last message unconditionally. Same defect as automatic caching whenever a dynamic message is last.
- Mid-conversation system messages for the dynamic text. Keeps the prefix intact without moving the text, but exists only on some Claude models and on no other provider.

### Cache point budget and lookback

**Decision**: At most four points: last tool, system, newest history boundary, and the previous call's history boundary. The previous boundary is always sent, with no distance check. It is found without state: at the previous call the last assistant message did not exist yet, so that call's boundary was the stored message just before it.

**Rationale**: A tool-loop step adds one assistant message and one or more tool results, which is two or three positions since runs of tool calls and of tool results each count once. That is well inside 20, so one history point is normally enough. A user message with many content blocks, or several injected messages, could exceed it; the previous boundary covers that case and stays within four. Sending it always is simpler than counting positions and costs nothing: cache writes are billed on tokens, and an extra point on already-cached content is a read.

**Alternatives considered**: A point every 15 positions (the documentation's suggestion for long turns) needs more slots than are free. Dropping the tool point to free a slot loses the tools-only read point when the system prompt changes.

### One control for caching (Decided)

**Decision**: `CacheStrategy` is the single host switch. When it is on, the core derives the boundary annotation itself. `CacheConfig`, the write/read lifecycle in `CacheState`, the `CacheAction` event, the compaction pin and the `CacheMiss` retry are deprecated in this release (`#[deprecated]` with a note) and keep working. Removal is a later release, which is how 0.17.0 handled its deprecations (#1475 deprecated, #1476 removed).

**Rationale**: The write/read lifecycle models a provider where the client decides when to write and when to read. Anthropic, OpenAI and Gemini all decide that themselves from the prefix. `cache_intervals` and `min_tokens` duplicate what providers enforce. The compaction pin is harmful (see above). Two switches that must both be set is a trap: Core set `CacheStrategy::Auto` and reasonably expected `with_cache_config` to matter.

**Alternatives considered**: Keep both and make adapters honor `Write`/`Read` literally. `Read` has no wire meaning on any supported provider, so adapters would treat both the same, and the lifecycle would only decide on which turns the boundary moves, which costs cache hits.

### Whether `Auto` includes history (Decided)

**Decision**: `Auto` includes history caching.

**Rationale**: `Auto` is documented as "adapter determines optimal cache points". For any conversation with more than one model call, a history point is a saving: the tail is written once at 1.25 times and read afterwards at a tenth or less. The cost is on single-call use, where the tail is written and never read.

**Alternatives considered**: A new strategy value for history, leaving `Auto` byte-identical. Safer for existing `Auto` users, but leaves the obvious setting doing the less useful thing.

### Dynamic prompt placement: end of the message list

**Decision**: Offer two placements, start (today) and end. End means after every stored message.

**Rationale**: Compare what two consecutive calls send. With the issue's suggestion (just before the final user message), call N sends `[history, D, U_n, ...]` and call N+1 sends `[history, U_n, A_n, D', U_n+1]`. The two diverge at the position of `D`, so `U_n` and everything the turn produced is billed in full again on the next turn, and inside a tool loop any change in the dynamic text invalidates every step after `U_n`. With the end placement, call N sends `[history, U_n, ..., D]` and call N+1 sends `[history, U_n, ..., A_n, U_n+1, D']`: all stored messages keep their position and content, so the whole stored history is a shared prefix. The end placement also puts the freshest context nearest to the model's answer.

**Alternatives considered**: Just before the final user message (issue #1492): rejected for the reason above. Appending the dynamic text to the system prompt: invalidates everything.

**Risk**: After a tool result the dynamic message makes two adjacent user-role entries. Anthropic accepts consecutive user messages. Mistral already gets a synthetic assistant message between a tool result and a user message. Gemini and the local templates are unverified, hence FR-010's per-adapter tests.

### Default placement (Decided)

**Decision**: Keep start as the default in this release and document end as the recommended setting with caching.

**Rationale**: Changing the default changes the requests of every existing user of a dynamic prompt, on providers where adjacent user content is not yet proven. Once FR-010's tests exist for every adapter the default can move in a later release.

**Alternatives considered**: End as the default now. Gives every user the benefit without a setting, at the risk above.

### Cache lifetime: two values

**Decision**: A two-valued lifetime (provider default, extended) next to the caching strategy. On Anthropic extended is `ttl: "1h"` on every point of the request.

**Rationale**: Anthropic accepts exactly two lifetimes. A `Duration`, as `CacheConfig::ttl` is today, invites values no provider can honor. Putting the same lifetime on all points satisfies the rule that longer-lived points come first.

**Alternatives considered**: One-hour on tools and system and five-minute on history. Cheaper writes on history, but an always-on agent with turns more than five minutes apart would rewrite all history each turn, which is the case the issue raises. Mapping the extended value to OpenAI's retention fields: the field name and values depend on the model generation; left to the pass-through options.

### Google: rely on implicit caching, report cached tokens

**Decision**: No request change for Gemini. Read `cachedContentTokenCount` into the usage record. Correct the `CacheStrategy` documentation.

**Rationale**: Implicit caching is on by default and is the only kind Gemini 4 models support. What the framework owes Gemini users is a stable prefix (placement and chunked drop) and visibility of the result.

**Alternatives considered**: Explicit `cachedContents` resources. They need create, refresh and delete calls, carry a storage fee, and are not available on current models.

### OpenAI Responses and Codex: reuse `StreamOptions::session_id`

**Decision**: When set, the Responses adapter sends it as `prompt_cache_key` (an explicit host value in the pass-through options wins) and the Codex adapter sends it as the `session_id` header. Unset means no change.

**Rationale**: The field already exists for this purpose and only the proxy adapter reads it. No new option is needed. Leaving it unset keeps 0.17.0 requests byte-identical.

**Alternatives considered**: The agent generates a stable identifier by itself. Changes every existing request; deferred.

### Sliding window: lower target

**Decision**: An optional target below the budget. Over budget, drop to the target; between target and budget, drop nothing.

**Rationale**: Dropping the minimum each turn shifts every message after the anchor on every turn once the budget is reached. Dropping to a target makes drops rare, and between drops the history only grows at the end, which is what prefix caching needs on every provider. It needs one number and no new state.

**Alternatives considered**: Drop a fixed number of turns at a time (the issue's wording): turns vary in size, so the number of calls between drops is unpredictable. Summarizing instead of dropping: a separate feature.

### Default for the lower target (Decided)

**Decision**: Opt-in; the default window is unchanged.

**Rationale**: A default target would make existing agents lose more history at once than they do today. That is a behavior change in what the model remembers, separate from cost.

**Alternatives considered**: Give the default window a target (for example three quarters of its budget) so caching works out of the box in long conversations.

## Not verified against a provider

- **Bedrock Converse, consecutive user messages**: the adjacency test in `adapters/src/bedrock_tests.rs` pins today's conversion (a tool-result user message followed by a text user message stay two messages). The Converse API reference does not say whether consecutive `user` messages are accepted, and no request was sent to Bedrock. The adapter is unchanged.
- **Gemini, adjacent `user` contents**: the same: today's shape is pinned, acceptance is not documented and was not tried.
- **Local chat templates**: the SmolLM and Gemma 4 conversions are pinned; other GGUF-embedded templates were not rendered.

