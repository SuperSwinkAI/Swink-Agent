# Tasks: Prompt Caching for Conversation History

**Input**: Design documents from `/specs/047-history-prompt-caching/`
**Prerequisites**: plan.md (required), spec.md (required), research.md, data-model.md, contracts/public-api.md

**Tests**: Included and first. AGENTS.md requires a failing test before each change. Every implementation task names the test task it makes pass.

**Organization**: Tasks are grouped by user story. Each story can be implemented, tested and released without the later ones.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Can run in parallel (different files, no dependencies)
- **[Story]**: Which user story this task belongs to (US1 to US5)
- Builds, tests and lint share the cargo target directory: run them one at a time, also across worktrees

## Phase 1: Setup (Baseline Guard)

**Purpose**: Pin 0.17.0 request bytes before anything changes (FR-005, SC-004)

- [x] T001 Add a test in `adapters/src/anthropic_tests.rs` that builds a request with `CacheStrategy::None` from messages that carry `cache_hint: Some(CacheHint::Write { .. })` and asserts the serialized body contains no `cache_control` anywhere and equals the body built from the same messages without hints. It passes today and must keep passing after every later task.
  - Evidence: `anthropic::tests::history_cache::hints_are_ignored_when_caching_is_off` passes; `cargo test -p swink-agent-adapters --all-features` (0 failed)

**Checkpoint**: `cargo test -p swink-agent-adapters anthropic` passes

---

## Phase 2: Foundational (Blocking Prerequisites)

None. No story depends on shared new code; each story adds what it needs.

---

## Phase 3: User Story 1 - Conversation History Is Cached on Anthropic (Priority: P1) 🎯 MVP

**Goal**: Under `CacheStrategy::Auto`, Anthropic requests carry cache points on stored history.

**Independent Test**: `cargo test -p swink-agent cache_history` and `cargo test -p swink-agent-adapters anthropic`

### Tests for User Story 1

- [x] T002 [P] [US1] Add failing unit tests for `build_llm_messages` in `src/loop_/tests.rs`: (a) with `Auto`, the last stored message of the returned list carries `CacheHint::Write`; (b) the stored message just before the last assistant message carries it too, and no other message does; (c) with only one stored message, exactly one mark; (d) hints already present on stored messages are cleared on the copy except at the two boundaries; (e) with `CacheStrategy::None` the returned messages equal the input, hints included; (f) the dynamic prompt message never carries a mark; (g) the stored `context_messages` slice is not modified.
  - Evidence: 9 tests in `loop_::tests::history_cache`; red first (5 compile errors on the missing API), then pass
- [x] T003 [P] [US1] Add failing tests in `adapters/src/anthropic_tests.rs` for request building under `Auto`: (a) a marked user message gets `cache_control: {"type":"ephemeral"}` on its last block; (b) a marked tool result merged into a shared user message gets it on its own block; (c) a marked assistant message ending in a tool call gets it on the `tool_use` block; (d) a marked message that produces no output message, or whose content is empty, moves the point to the nearest earlier block; (e) with three marked messages only the last two get points; (f) tools, system and two history points together are exactly four; (g) unmarked messages serialize exactly as before.
  - Evidence: 7 tests in `anthropic::tests::history_cache`, plus wire test `auto_caching_sends_tool_system_and_two_history_cache_points` (exactly four points). Written before T006 but first compiled after it
- [x] T004 [US1] Add failing integration tests in new file `tests/suite/cache_history.rs` (add `mod cache_history;` to `tests/suite/main.rs`) using a recording mock `StreamFn`: a three-turn conversation with a tool call in turn two under `Auto`. Assert per call that (a) the newest mark is on the last stored message, (b) the second mark is where the previous call's newest mark was, (c) the stored history exposed through events and `agent.messages()` carries no hints, (d) with `CacheStrategy::None` no message in any call carries a hint.
  - Evidence: `cache_history::auto_moves_the_boundary_forward_and_keeps_the_previous_one` and `none_marks_nothing` pass

### Implementation for User Story 1

- [x] T005 [US1] In `src/loop_/turn.rs` `build_llm_messages`: when `config.stream_options.cache_strategy` is `Auto`, clear hints on the copied messages and mark the last stored message and the stored message before the last assistant message with `CacheHint::Write { ttl: 300s }`, before the dynamic message is added. Makes T002 and T004 pass.
  - Evidence: `mark_history_boundaries` in `src/loop_/turn.rs`; T002 and T004 pass
- [x] T006 [US1] In `adapters/src/anthropic.rs`: add an optional, skip-if-none `cache_control` to the `Text`, `ToolUse` and `ToolResult` variants of `AnthropicContentBlock`; in `convert_messages`, when caching is on, put it on the last block of each output message that came from a marked message, falling back to the nearest earlier block, and keep only the last two. Pass the caching flag from the call site at `adapters/src/anthropic.rs:350-356`. Makes T003 pass; T001 still passes.
  - Evidence: `cache_control` on text, tool_use and tool_result blocks; `mark_cache_point` falls back to the nearest earlier block; T003 passes
- [x] T007 [US1] Update the `CacheStrategy` doc comment in `src/stream.rs:36-50`: `Auto` on Anthropic caches tools, system prompt and conversation history; other providers per FR-018 and FR-019.
  - Evidence: doc comment rewritten; `cargo doc --no-deps --workspace` with `-D warnings` clean
- [x] T008 [US1] Add an `#[ignore]`d live test in `adapters/tests/suite/anthropic_live.rs`: two calls with a history above the model's minimum under `Auto`; assert the second reports `usage.cache_read > 0` (SC-001, SC-002). Skips without `ANTHROPIC_API_KEY`.
  - Evidence: `live_history_is_read_from_cache_on_the_second_call` added and compiles; NOT RUN: no live provider call was made

**Checkpoint**: History caching works on Anthropic. Shippable alone: hosts without a dynamic prompt get the full benefit.

---

## Phase 4: User Story 2 - The Dynamic System Prompt Does Not Break the Cached Prefix (Priority: P1)

**Goal**: An opt-in end placement for the dynamic prompt, accepted by every provider.

**Independent Test**: `cargo test -p swink-agent dynamic_prompt_placement` plus the adapter tests below

### Tests for User Story 2

- [x] T009 [US2] Add failing unit tests in `src/loop_/tests.rs`: (a) default placement puts the dynamic message at index 0; (b) `End` puts it last; (c) with `End` and a different dynamic text per call, the stored messages of call N are a prefix of call N+1; (d) an empty dynamic text adds no message under either placement; (e) `AgentOptions::with_dynamic_system_prompt_placement` reaches `AgentLoopConfig` (test in `src/agent_options.rs` test module or `tests/suite/agent.rs`).
  - Evidence: placement tests in `loop_::tests::history_cache`; (e) by `cache_history::end_placement_keeps_history_a_shared_prefix_and_the_dynamic_text_unmarked`
- [x] T010 [P] [US2] Adjacency tests in `adapters/src/anthropic_tests.rs`: a user text message (i) after a tool result, (ii) after a user message, (iii) after an assistant message, (iv) before a user message. Assert the produced message list: roles, order, and that no content is lost.
  - Evidence: `a_user_text_message_next_to_any_message_stays_its_own_user_turn` passes
- [x] T011 [P] [US2] The same four cases in `adapters/src/openai_compat_tests.rs` for the shared OpenAI-compatible conversion (covers OpenAI chat, Azure and xAI).
  - Evidence: `a_user_text_message_next_to_any_message_stays_its_own_user_message` passes
- [x] T012 [P] [US2] The same four cases in `adapters/src/responses_tests.rs` (covers Responses and Codex).
  - Evidence: `a_user_text_message_next_to_any_message_stays_its_own_input_item` passes
- [ ] T013 [P] [US2] The same four cases in `adapters/src/google_tests.rs`. Before writing the assertion for case (i), confirm from Google's documentation whether adjacent `user` contents are accepted; if not, the expected shape is one `user` content holding both parts.
  - Evidence: NOT DONE. The test `a_user_text_message_next_to_any_message_stays_its_own_user_content` pins the current shape, but Google's documentation does not say whether adjacent `user` contents are accepted. The adapter is unchanged. The same shapes are already sent today (dynamic prompt at `Start`, a steering message after a tool result)
- [x] T014 [P] [US2] The same four cases in `adapters/tests/suite/mistral.rs` at the wire level: case (i) keeps the synthetic assistant message between tool result and user text.
  - Evidence: wire test passes; after a tool result Mistral gets the existing synthetic assistant turn before the dynamic text
- [x] T015 [P] [US2] The same four cases in `adapters/src/ollama_tests.rs`.
  - Evidence: `a_user_text_message_next_to_any_message_stays_its_own_user_message` passes
- [ ] T016 [P] [US2] The same four cases in `adapters/src/bedrock_tests.rs`. Before writing the assertion for case (i), confirm from the Converse API documentation whether consecutive `user` messages are accepted; if not, the expected shape is one merged message.
  - Evidence: NOT DONE. The test pins the current shape, but the Converse API reference does not say whether consecutive `user` messages are accepted. The adapter is unchanged; the same shapes are already sent today
- [x] T017 [P] [US2] The same four cases in `local-llm/src/convert_tests.rs` for `LocalConverter` and `Gemma4LocalConverter`, asserting the rendered role sequence.
  - Evidence: conversion test passes (`cargo test --workspace`); how each model's chat template renders adjacent user turns was not checked

### Implementation for User Story 2

- [x] T018 [US2] Add `DynamicPromptPlacement { Start, End }` (`#[non_exhaustive]`, default `Start`) and the `dynamic_prompt_placement` field to `AgentLoopConfig` in `src/loop_/config.rs`; add the field and `with_dynamic_system_prompt_placement` to `AgentOptions` in `src/agent_options.rs`; carry it through `src/agent.rs` and `src/agent/invoke.rs` next to `dynamic_system_prompt`; re-export from `src/lib.rs`; in `src/loop_/turn.rs` `build_llm_messages` insert at 0 for `Start` and push for `End`. Correct the doc comment at `src/agent_options.rs:660-663`. Makes T009 pass.
  - Evidence: type, field, builder, wiring through `Agent` and re-export; T009 passes
- [x] T019 [US2] For each of T010 to T017 that fails, change that adapter's conversion so the provider receives a valid request (merge adjacent user content, or separate it as Mistral does). An adapter whose test passes is not touched.
  - Evidence: no adjacency test failed, so no adapter conversion was changed
- [x] T020 [US2] Update `tests/suite/public_api.rs` for the new re-export if it enumerates the root items.
  - Evidence: `public_api::history_caching_options_are_re_exported` passes

**Checkpoint**: With US1 and US2, an agent with a changing dynamic prompt keeps its history cached (SC-003).

---

## Phase 5: User Story 3 - Choose How Long the Cache Lives (Priority: P2)

**Goal**: `CacheLifetime::Extended` sends the one-hour lifetime on Anthropic.

**Independent Test**: `cargo test -p swink-agent-adapters anthropic` and `cargo test -p swink-agent cache_lifetime`

### Tests for User Story 3

- [x] T021 [P] [US3] Add failing tests in `adapters/src/anthropic_tests.rs`: (a) `Auto` with `Extended` puts `"ttl":"1h"` in every `cache_control` of the body (tool, system, history); (b) `Auto` with `Default` sends no `ttl` key; (c) `None` with `Extended` sends no `cache_control`.
  - Evidence: `the_extended_lifetime_sends_a_one_hour_ttl` and wire tests `the_extended_lifetime_applies_to_every_cache_point`, `without_a_cache_strategy_no_cache_point_is_sent` pass
- [x] T022 [P] [US3] Add failing tests in `src/loop_/tests.rs`: `StreamOptions::default().cache_lifetime` is `Default`; with `Extended` the boundary mark from `build_llm_messages` carries a 3,600-second ttl, with `Default` 300 seconds.
  - Evidence: `the_boundary_ttl_follows_the_cache_lifetime` passes
- [x] T023 [P] [US3] Add a test in `adapters/src/responses_tests.rs` and one in `adapters/src/google_tests.rs` that the request body is identical with `Default` and `Extended` (FR-014).
  - Evidence: `the_cache_lifetime_and_strategy_do_not_change_the_request` (Responses) and `the_cache_strategy_and_lifetime_do_not_change_the_request` (Gemini) pass

### Implementation for User Story 3

- [x] T024 [US3] Add `CacheLifetime` (`#[non_exhaustive]`, default `Default`), the `cache_lifetime` field, `with_cache_lifetime` and the `Debug` line to `StreamOptions` in `src/stream.rs`; re-export from `src/lib.rs`; set the mark's ttl from it in `src/loop_/turn.rs`. Makes T022 pass.
  - Evidence: `CacheLifetime`, field, builder, `Debug` line, re-export; T022 passes
- [x] T025 [US3] In `adapters/src/anthropic.rs` add an optional, skip-if-none `ttl` to `CacheControl` and set `"1h"` on every point when `options.cache_lifetime` is `Extended`. Makes T021 pass.
  - Evidence: `CacheControl::new(lifetime)` used for tools, system and history; T021 passes

**Checkpoint**: Lifetime works alone on the tool and system points, and on history when US1 is present.

---

## Phase 6: User Story 4 - The Sliding Window Keeps the Prefix Stable Between Drops (Priority: P2)

**Goal**: An opt-in lower target for the built-in window.

**Independent Test**: `cargo test -p swink-agent context_transformer`

### Tests for User Story 4

- [x] T026 [US4] Add failing tests in `src/context_transformer_tests.rs`: (a) with a target, a history over the budget is compacted to at or below the target; (b) a history between target and budget is untouched and `transform` returns `None`; (c) without a target the result equals today's for the same input; (d) anchors are kept and no tool call is separated from its result; (e) the report's `dropped_count`, `tokens_before`, `tokens_after` and `dropped_messages` describe the chunk; (f) with `overflow = true` the overflow budget is used and the target is ignored; (g) a target at or above the budget behaves as no target; (h) growing a conversation by a fixed amount for 200 turns with target at half the budget removes messages on fewer than one call in ten after the first drop, and between drops each list is a prefix of the next (SC-005).
  - Evidence: 7 tests in `context_transformer::tests` (target, untouched band, no target or target at budget, overflow, anchors and tool pairs, 200-turn growth, custom counter); red first (`with_compaction_target` missing)
- [x] T027 [US4] Add a test in `tests/suite/context_compaction.rs`: with `CacheStrategy::Auto`, no `CacheConfig` and a small window budget, the window still removes history that is over budget (FR-023).
  - Evidence: placed in `tests/suite/cache_history.rs` instead: `the_sliding_window_still_drops_history_with_caching_on` passes

### Implementation for User Story 4

- [x] T028 [US4] In `src/context_transformer.rs` add the private `compaction_target: Option<usize>` field and `with_compaction_target`; in `transform`, when a target below the normal budget is set, the pass is not an overflow pass and the counted history exceeds the normal budget, call `compact_sliding_window_with` with the target as the budget. Makes T026 pass. `src/context.rs` is not changed.
  - Evidence: `with_compaction_target` and `normal_pass_budget`; `src/context.rs` unchanged; T026 passes

**Checkpoint**: Chunked dropping works alone, with or without caching.

---

## Phase 7: User Story 5 - Caching Works and Is Visible on Google, OpenAI Responses and Codex (Priority: P3)

**Goal**: Stable routing key on Responses and Codex; cached tokens reported on Gemini.

**Independent Test**: `cargo test -p swink-agent-adapters responses codex google` (one filter per run)

### Tests for User Story 5

- [x] T029 [P] [US5] Add failing tests in `adapters/src/responses_tests.rs`: (a) `session_id` set gives `prompt_cache_key` with that value; (b) `prompt_cache_key` in `ServingOptions::extra` wins over `session_id`; (c) no `session_id` gives a body without the key, identical to today.
  - Evidence: `the_session_id_is_sent_as_the_prompt_cache_key` and `a_host_supplied_prompt_cache_key_wins_over_the_session_id` pass
- [x] T030 [P] [US5] Add failing tests in `adapters/src/codex_tests.rs` or `adapters/tests/suite/codex.rs` (where the header is observable): (a) two requests with the same `session_id` carry it as the `session_id` header; (b) without one, the two headers differ and are UUIDs; (c) a `session_id` that is not a valid header value falls back to a fresh UUID.
  - Evidence: `codex::a_session_id_from_the_stream_options_is_sent_on_every_request` passes; (b) is the existing fresh-UUID test, still passing
- [x] T031 [P] [US5] Add failing tests in `adapters/src/google_tests.rs`: (a) a chunk with `usageMetadata.cachedContentTokenCount` sets `usage.cache_read` to it, `usage.input` to `promptTokenCount` minus it, and leaves `total` as reported; (b) without the field, usage equals today's; (c) a cached count above the prompt count is clamped; (d) the request body under `CacheStrategy::Auto` equals the body under `None`. Before (a), confirm in Google's documentation that `promptTokenCount` includes the cached tokens; if it does not, `input` stays as reported.
  - Evidence: 3 usage tests pass. Confirmed first: ai.google.dev/api/generate-content says `promptTokenCount` includes the cached tokens

### Implementation for User Story 5

- [x] T032 [US5] In `adapters/src/responses.rs` `build_request`: after `merge_extra`, insert `prompt_cache_key` from `options.session_id` when `extra` has none. Makes T029 pass.
  - Evidence: `prompt_cache_key` from `session_id` unless `extra` has the key; T029 passes
- [x] T033 [US5] In `adapters/src/codex.rs:354-358`: use `options.session_id` for the header when it is a valid header value, otherwise a fresh UUID; update the module doc at `adapters/src/codex.rs:41`. Makes T030 pass.
  - Evidence: header from `session_id`, fresh UUID otherwise; T030 passes. The header name stays `session_id`; OpenAI's open-source client sends `session-id`
- [x] T034 [US5] In `adapters/src/google.rs`: add `cached_content_token_count` to `GeminiUsageMetadata` and use it at `adapters/src/google.rs:771-776`. Makes T031 pass.
  - Evidence: `cached_content_token_count`; `cache_read` clamped to the prompt count; T031 passes. Cache-read rates added to four Gemini presets from Google's pricing page so cost stays right

**Checkpoint**: All five stories done.

---

## Phase 8: Deprecations (FR-006)

**Purpose**: One caching switch. Nothing removed; deprecated paths behave as before.

- [x] T035 Add a test in `tests/suite/cache_prefix_tracking.rs` (under `#![allow(deprecated)]`) that a host setting both `CacheConfig` and `CacheStrategy::Auto` still gets `CacheAction` events and exactly the two boundary marks on the per-call messages.
  - Evidence: `cache_config_with_the_auto_strategy_keeps_events_and_sends_only_boundary_marks` passes
- [x] T036 Add `#[deprecated(since = "0.18.0", note = "...")]` with the replacement from `contracts/public-api.md` to: `CacheConfig`, `CacheState`, `CacheHint::Read` (`src/context_cache.rs`); `AgentOptions::cache_config` and `with_cache_config` (`src/agent_options.rs`); `CacheConfigData`, `AgentConfig::cache_config` and `with_cache_config` (`src/config.rs`); `AgentLoopConfig::cache_config` and `cache_state` (`src/loop_/config.rs`); `AgentEvent::CacheAction` (`src/loop_/event.rs`); `AgentError::CacheMiss` (`src/error.rs`); `SlidingWindowTransformer::{with_cached_prefix_len, set_cached_prefix_len, publish_cached_prefix, cached_prefix_len}` (`src/context_transformer.rs`). Use the release's actual version in `since`.
  - Evidence: attributes added with `since = "0.18.0"` (assumed next version; workspace version not bumped)
- [x] T037 Add `#[allow(deprecated)]` at the narrowest scope to the internal uses and existing tests so the workspace builds without warnings: `src/lib.rs`, `src/agent.rs`, `src/agent/invoke.rs`, `src/loop_/turn.rs`, `src/loop_/stream.rs`, `src/loop_/mod.rs`, `src/testing.rs`, `src/context_cache_tests.rs`, `src/config_tests.rs`, `src/context_transformer_tests.rs`, `src/loop_/tests.rs`, `tests/suite/{ac_resilience,cache_prefix_tracking,error,pause_resume,retry}.rs`. Check the other workspace crates (`tui`, `policies`, `memory`, `eval`) for uses with `cargo check --workspace --all-targets`.
  - Evidence: module-level allow in `src/config.rs`, `src/context_cache.rs` (serde derive output needs it) and three test files, item-level elsewhere; both clippy runs clean

**Checkpoint**: `cargo clippy --workspace --all-targets -- -D warnings` is clean

---

## Phase 9: Polish & Cross-Cutting Concerns

- [x] T038 [P] Add the release notes to `CHANGELOG.md` under `[Unreleased]`: Added (the three options), Changed (the four rows of "Changed behavior" in `contracts/public-api.md`), Deprecated (the list from T036 with replacements).
  - Evidence: `CHANGELOG.md` `[Unreleased]`: Added, Changed, Deprecated
- [x] T039 [P] Update `docs/architecture/error-handling/README.md` where it describes `CacheMiss`, and `specs/006-context-management/quickstart.md` with a pointer to this spec's quickstart.
  - Evidence: both files updated
- [x] T040 Check every snippet in `specs/047-history-prompt-caching/quickstart.md` against the implemented API.
  - Evidence: every builder in the quickstart exists with that signature; checked by reading, and `public_api` and `cache_history` tests call them
- [x] T041 Run, one at a time: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo test -p swink-agent --no-default-features`. Record the results under "Verification Summary" below.
  - Evidence: see Verification Summary
- [x] T042 Run `graphify update .` from the repository root.
  - Evidence: see Verification Summary

---

## Dependencies & Execution Order

### Phase Dependencies

- **Setup (Phase 1)**: none. T001 first.
- **User stories (Phases 3 to 7)**: each depends only on Phase 1.
- **Deprecations (Phase 8)**: T035 needs US1 (T005). T036 and T037 can be done at any point after Phase 1; doing them last keeps the story diffs free of `allow` lines.
- **Polish (Phase 9)**: after everything that is being released.

### User Story Dependencies

- **US1 (P1)**: none. MVP.
- **US2 (P1)**: none. Shares `build_llm_messages` with US1; do them one after the other. With both, the mark is placed before the dynamic message under either placement (T002 f).
- **US3 (P2)**: none. T022's ttl assertion on the boundary mark needs T005; without US1 the lifetime still applies to the tool and system points.
- **US4 (P2)**: none.
- **US5 (P3)**: none.

### Within Each User Story

Tests first and failing, then the implementation task that names them.

### Parallel Opportunities

- T002 and T003 (different crates' test files, no build in parallel: write in parallel, run one at a time).
- T010 to T017: eight adapters, eight files.
- T021, T022, T023.
- T029, T030, T031.
- T038, T039.

---

## Parallel Example: User Story 2

```text
Write together (different files):
T010 adapters/src/anthropic_tests.rs
T011 adapters/src/openai_compat_tests.rs
T012 adapters/src/responses_tests.rs
T013 adapters/src/google_tests.rs
T014 adapters/tests/suite/mistral.rs
T015 adapters/src/ollama_tests.rs
T016 adapters/src/bedrock_tests.rs
T017 local-llm/src/convert_tests.rs

Then run once: cargo test -p swink-agent-adapters, then cargo test -p swink-agent-local-llm
```

---

## Implementation Strategy

### MVP First (User Story 1 Only)

1. T001
2. T002 to T008
3. **Stop and validate**: history cache points appear on Anthropic requests; caching off is byte-identical

### Incremental Delivery

1. US1: history cached on Anthropic
2. US2: dynamic prompt no longer defeats it
3. US3: one-hour lifetime
4. US4: chunked drop
5. US5: Responses, Codex, Gemini
6. Deprecations, then polish

SuperSwink-Core needs US1, US2 and US3 to see the saving the issue asks for; US4 once its history reaches the window budget.

---

## Requirement Coverage

| Requirement | Tasks |
|-------------|-------|
| FR-001 | T002, T003, T004, T005, T006 |
| FR-002 | T002 (f), T004, T005 |
| FR-003 | T003 (e, f), T006 |
| FR-004 | T002 (b), T004 (b), T005 |
| FR-005 | T001, T002 (e), T004 (d) |
| FR-006 | T035, T036, T037 |
| FR-007 | T003, T006, T007 |
| FR-008 | T009, T018 |
| FR-009 | T009 (c) |
| FR-010 | T010 to T017, T019 |
| FR-011 | T002 (f), T009 |
| FR-012 | T022, T024 |
| FR-013 | T021, T025 |
| FR-014 | T021 (b), T023 |
| FR-015 | T029, T032 |
| FR-016 | T030, T033 |
| FR-017 | T031, T034 |
| FR-018 | T031 (d), T007 |
| FR-019 | T023, T010 to T017 (no cache fields asserted) |
| FR-020 | T026, T028 |
| FR-021 | T026 (d, e) |
| FR-022 | T026 (f) |
| FR-023 | T027 |
| FR-024 | T031, T034 (Gemini); already met on Anthropic and Responses |
| SC-001, SC-002 | T008 (live) |
| SC-003 | T009 (c) with T004 |
| SC-004 | T001, T023, T029 (c), T031 (d) |
| SC-005 | T026 (h) |
| SC-006 | T010 to T017 |
| SC-007 | T029, T030 |

## Review Fixes (2026-12-29)

An independent review found seven problems. Each was confirmed against the code, then fixed test-first.

- [x] R1 Compaction target dropped the newest turn when it did not fit in the target. `normal_pass_budget` now uses the budget for that pass.
  - Evidence: `a_chunked_drop_keeps_the_newest_turn_the_plain_budget_keeps`, red then green
- [x] R2 `Start` placement with a dynamic prompt marked history after the dynamic message. No history marks in that case.
  - Evidence: `the_dynamic_message_is_never_marked_and_nothing_after_it_is`, red then green; `start_placement_without_a_dynamic_message_still_marks_history`
- [x] R3 Cached tokens of a catalog preset without a cache-read rate were priced at zero. `cost_from_preset` falls back to the input rate. Host `ModelRates` not changed: an unset rate there is documented as free.
  - Evidence: `cached_tokens_without_a_cache_read_rate_are_priced_as_input`, red then green
- [x] R4 `Auto` added `cache_hint` to proxy bodies. The proxy strips it under `Auto`.
  - Evidence: `proxy_http::the_cache_strategy_does_not_change_the_request_body` passes; not seen red, because the red run stopped at the core failures
- [x] R5 `Auto` cleared `CacheConfig` hints. With a `CacheConfig` set, history marking does not run.
  - Evidence: `a_cache_config_keeps_its_own_hints_and_stops_history_marking`, red then green; `cache_config_with_the_auto_strategy_keeps_its_events_and_hints`
- [x] R6 Nothing read `CacheHint::Write { ttl }`. The Anthropic adapter marks only `Write` hints and sends a history point as one hour only if the ttl is at least one hour.
  - Evidence: `a_history_point_is_never_kept_longer_than_its_hint_asks`, `a_read_hint_places_no_cache_point`
- [x] R7 Tests: `anthropic::each_request_in_a_tool_loop_reuses_the_previous_requests_last_cache_point` (agent, tool loop, three requests); `a_user_text_message_next_to_any_message_stays_its_own_gemma4_turn` (`cargo test -p swink-agent-local-llm --features gemma4 --lib convert`: 16 passed); Bedrock statement in `research.md` and `CHANGELOG.md`.

## Unresolved

- **Gemini and Bedrock adjacency** (T013, T016): the provider documentation does not say whether adjacent user-role entries are accepted. Both adapters are unchanged. `End` placement adds no shape they do not already send: `Start` already sends the dynamic message next to the first user message, and a steering message already follows a tool result.
- **Codex header name**: the adapter sends `session_id`; OpenAI's open-source client sends `session-id` and a comment there says cache affinity comes from that header. The name was not changed.
- **`since` version**: written as 0.18.0, an assumption. The workspace version is still 0.17.0 and was not bumped. `cargo-semver-checks` is not installed locally and was not run; the changes are additions and deprecations only.
- **Deprecated preset `gemini-3.1-flash-lite-preview`**: no cache-read rate was added, because the catalog's input rate does not match Google's pricing page. Its cached tokens are priced at the input rate (R3).
- **Host `ModelRates` on Gemini**: a host table with no cache-read rate prices cached Gemini tokens at zero, so its reported cost drops. Not changed, because `ModelRates` documents an unset rate as free.
- **`CacheConfig` with `Auto` on the proxy**: the proxy strips hints under `Auto`, so this deprecated combination no longer forwards `CacheConfig` hints to the proxy.
- **Live figures**: SC-001 and SC-002 are checked only by the ignored live test T008, which was not run.

## Verification Summary

Run on 2026-12-29, one at a time.

| Command | Result |
|---------|--------|
| `cargo fmt --all --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo clippy --workspace --all-features --exclude swink-agent-local-llm --all-targets -- -D warnings` (the CI form) | clean |
| `cargo test --workspace` | 3307 passed, 0 failed, 63 ignored (after the review fixes). An earlier run hung in `swink-agent-memory` `list_checkpoints_does_not_block_current_thread_runtime`, a crate this change does not touch; it passed alone and on the rerun |
| `cargo test --workspace --all-features --exclude swink-agent-local-llm` | 3806 passed, 0 failed, 80 ignored (after the review fixes) |
| `cargo test -p swink-agent --no-default-features` | 0 failed |
| `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace` | clean |
| `graphify update .` | rebuilt: 20382 nodes, 43854 edges |

## Notes

- [P] tasks = different files, no dependencies
- No inline code comments in any Rust added (CLAUDE.md)
- The proxy adapter forwards core messages unchanged, so it has no adjacency test; the provider behind the proxy is the far side's concern
- `src/context.rs` (`compact_sliding_window_with`) is deliberately unchanged
