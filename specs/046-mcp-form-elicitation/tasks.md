# Tasks: MCP Form Elicitation and Stateless Tool Calls

**Input**: Design documents from `/specs/046-mcp-form-elicitation/`
**Prerequisites**: plan.md, spec.md, research.md, data-model.md, contracts/public-api.md

**Tests**: Included and written first. AGENTS.md requires a failing test before each change.

**Organization**: Tasks are grouped by user story. Each story can ship alone after Phase 2.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: Can run in parallel (different files, no dependencies)
- **[Story]**: Which user story the task belongs to
- A test task is done when the test exists and fails for the expected reason. The implementation task after it is done when that test passes.

## Phase 1: Setup (Shared Infrastructure)

**Purpose**: Dependency floor and test scaffolding

- [x] T001 Raise the `rmcp` requirement from `"3.4.0"` to `"3.11.0"` in both `rmcp` lines of `mcp/Cargo.toml` (lines 16 and 33). 3.9.0 has `call_tool_once`, the lifecycle API and `HttpStatusError`; `ServiceError::auth_challenge` arrived in 3.11.0 (research §11). `Cargo.lock` stays at 3.12.1. Run `cargo check -p swink-agent-mcp`
  - Evidence: both lines read "3.11.0"; workspace builds against locked rmcp 3.12.1
- [x] T002 [P] Add to `mcp/tests/common/mod.rs` a test server whose tool answers the first call with an input-required result (one form with `enum`/`enumNames`, a `requestState`) and the retry with a normal result, and which records every request it receives (name, arguments, `requestState`, `inputResponses`). Add a helper that starts it in-process with the stateless lifecycle and returns an `McpServiceHandle`
  - Evidence: `PauseServer` in `mcp/tests/common/mod.rs`; used by 23 passing `elicitation_test` tests
- [x] T003 [P] Register `elicitation_test`, `http_failure_test` and `stateless_test` as `mod` lines in `mcp/tests/main.rs` and create the three empty files in `mcp/tests/`
  - Evidence: three modules registered; `integration` binary compiles

---

## Phase 2: Foundational (Blocking Prerequisites)

**Purpose**: The types and the single-round call every story uses

**⚠️ CRITICAL**: No user story work can begin until this phase is complete

- [x] T004 Write unit tests in `mcp/src/elicitation_tests.rs`: an `rmcp` form request with `enum` and `enumNames` converts to an `ElicitationRequest` with fields, titles, `required`, and choices in order; a missing `enumNames` uses the value as label; `PendingToolCall` and `ElicitationResponse` round-trip through JSON; `ElicitationResponse::Accept` / `Decline` / `Cancel` convert to the `rmcp` elicitation result JSON
  - Evidence: failed to compile before T005 (unresolved `pending_from_rmcp`); 5 `elicitation::tests` pass
- [x] T005 Create `mcp/src/elicitation.rs` with `ElicitationRequest`, `ElicitationField`, `ElicitationChoice`, `ElicitationResponse`, `ElicitationHandler`, `PendingToolCall`, `ToolCallOutcome` and the `pub(crate)` conversions from and to `rmcp` types, per data-model.md. Declare the module and re-export the public types in `mcp/src/lib.rs` (T004 passes)
  - Evidence: 5 `elicitation::tests` pass
- [x] T006 Write unit tests in `mcp/src/error_tests.rs` (new file, wired with `#[path]` in `mcp/src/error.rs`) for the `Display` text and `source()` of `InputRequired`, `ElicitationDeclined`, `PolicyBlocked`, `MissingClientCapability`, `UnsupportedInputRequest`, `InputRoundsExceeded`
  - Evidence: failed to compile before T007; `error::tests::new_variants_display_server_and_tool` passes
- [x] T007 Add those six variants to `McpError` in `mcp/src/error.rs` (T006 passes)
  - Evidence: `error::tests` passes
- [x] T008 Write tests in `mcp/tests/elicitation_test.rs` using the T002 server through `McpConnection::from_service`: `call_tool_once` returns `ToolCallOutcome::InputRequired` with the form, tool name, original arguments and state value; `call_tool_once` on a tool that needs no input returns `Complete`; an input request that is not a form yields `McpError::UnsupportedInputRequest`
  - Evidence: failed to compile before T009 (unresolved `ToolCallOutcome`); `call_tool_once_*` and `without_a_handler_the_library_never_answers` pass
- [x] T009 Implement `McpConnection::call_tool_once` in `mcp/src/connection.rs` on `Peer::call_tool_once`, sharing argument preparation and the disconnected checks with `call_tool` (T008 passes). A `Task` reply stays an error
  - Evidence: `elicitation_test::call_tool_once_returns_the_paused_call` passes

**Checkpoint**: `cargo test -p swink-agent-mcp` passes; existing tests unchanged

---

## Phase 3: User Story 1 - A Person Approves a Tool Call (Priority: P1) 🎯 MVP

**Goal**: A host handler answers the server's form and the tool call completes.

**Independent Test**: T002 server + a handler that picks the first choice; the retry carries the same name and arguments, the state unchanged, and the answer.

### Tests for User Story 1

- [x] T010 [US1] Write tests in `mcp/tests/elicitation_test.rs`: with a handler, `call_tool` returns the final result; the handler received message, question, every choice and label in order; the server recorded identical arguments and the unchanged state on the retry; two forms in one result reach the handler under their own keys and are answered together; a result with a state value and no forms is retried with that state without invoking the handler; a server that always asks again ends with `McpError::InputRoundsExceeded` after 10 rounds; without a handler `call_tool` returns `McpError::InputRequired` and the server recorded no answer (FR-006)
  - Evidence: `handler_answers_and_the_call_completes`, `two_forms_are_answered_together`, `state_only_round_*`, `endless_input_rounds_are_bounded`, `handler_error_*`, `rejected_state_*` pass
- [x] T011 [P] [US1] Write tests in `mcp/src/config_tests.rs`: `form_elicitation` defaults to `false`; a 0.17.0 configuration JSON deserializes; `with_form_elicitation(true)` round-trips through serde
  - Evidence: `config::tests::config_from_0_17_deserializes_with_new_defaults`, `form_elicitation_round_trips` pass
- [x] T012 [P] [US1] Write a test in `mcp/src/connection_tests.rs`: `client_info` declares `elicitation.form` only when `form_elicitation` is set; `with_elicitation_handler` on a connection without the flag logs a warning
  - Evidence: `connection::tests::client_info_declares_form_elicitation_only_when_enabled` passes. The warning is in the code but not asserted: the crate has no log-capture dependency

### Implementation for User Story 1

- [x] T013 [US1] Add `form_elicitation` and `with_form_elicitation` to `McpServerConfig` in `mcp/src/config.rs` (T011 passes)
  - Evidence: T011 tests pass
- [x] T014 [US1] Make `client_info` in `mcp/src/connection.rs` take the config and declare the form elicitation capability when enabled; update its three callers (T012 passes)
  - Evidence: T012 test passes
- [x] T015 [US1] Implement `McpConnection::resume_tool_call` in `mcp/src/connection.rs`: refuse a different `server_name` or a missing response key before sending; rebuild the request from the pending call with `request_state` and `input_responses`
  - Evidence: `resume_on_another_server_is_refused_before_sending`, `resume_without_a_response_for_a_form_is_refused_before_sending`, `resume_with_a_decline_yields_declined` pass
- [x] T016 [US1] Add `McpConnection::with_elicitation_handler` and the round loop inside `call_tool` in `mcp/src/connection.rs` (plan decision 3), limited to 10 rounds; handler `Err` becomes `ToolCallFailed` and sends nothing (T010 passes)
  - Evidence: T010 tests pass; `state_only_round_is_retried_without_any_handler` shows a pause with no form is resent without a handler
- [x] T017 [US1] Add `McpManager::with_elicitation_handler` in `mcp/src/manager.rs`: sets `form_elicitation` on every configuration and gives the handler to each connection in `connect_all`; add a test in `mcp/tests/manager_test.rs`
  - Evidence: `stateless_test::manager_handler_turns_elicitation_on_and_answers` passes (placed in `stateless_test.rs`, which has the HTTP server, not `manager_test.rs`)

**Checkpoint**: A handler completes a paused tool call end to end

---

## Phase 4: User Story 2 - The Person Takes a Long Time, or Says No (Priority: P1)

**Goal**: The wait has no time limit, cancellation ends it, and decline, policy block and missing capability are distinct errors.

**Independent Test**: A handler that waits on a signal; paused clock; cancellation; decline; a server result marked as a policy block.

### Tests for User Story 2

- [x] T018 [US2] Write tests in `mcp/tests/elicitation_test.rs`: with `tokio::time::pause`, a call whose handler has not returned is still pending after 10 minutes; cancelling the tool's token ends `McpTool::execute` within 1 second and the handler's token is cancelled; a handler `Decline` and a handler `Cancel` each send the decline to the server and return `McpError::ElicitationDeclined` whatever the server replies; `resume_tool_call` with a `Decline` does the same
  - Evidence: `waiting_for_a_person_has_no_time_limit`, `cancelling_the_tool_call_ends_the_wait_and_tells_the_handler`, `handler_decline_and_cancel_yield_declined_whatever_the_server_replies` pass
- [x] T019 [P] [US2] Extend the T002 server in `mcp/tests/common/mod.rs` with tools that return: a completed error result with `_meta["google.com/error"]` reason `AdminPolicyBlock`; one with reason `UserDeniedAction`; a JSON-RPC error `-32021`; a plain error result without metadata
  - Evidence: tools `policy`, `denied`, `missing_cap`, `plain_error` in `PauseServer`
- [x] T020 [US2] Write tests in `mcp/tests/elicitation_test.rs` using T019: they map to `PolicyBlocked`, an ordinary error result (server-reported denial is not `ElicitationDeclined`), `MissingClientCapability` and an ordinary error result; through `McpTool::execute` `PolicyBlocked` and `MissingClientCapability` give an error tool result whose text names the outcome
  - Evidence: `server_results_are_classified`, `refusals_reach_the_model_as_error_results_that_name_the_outcome` pass

### Implementation for User Story 2

- [x] T021 [US2] Thread the tool call's `CancellationToken` from `McpTool::execute` in `mcp/src/tool.rs` into the round loop in `mcp/src/connection.rs` and on to the handler (`pub(crate)` variant of `call_tool`; the public `call_tool` uses a fresh token). Send a `Decline`/`Cancel` (handler or resume) to the server, ignore the reply, and return `ElicitationDeclined` (T018 passes)
  - Evidence: T018 cancellation test passes
- [x] T022 [US2] Classify results in `mcp/src/connection.rs`: one function that reads the reason `AdminPolicyBlock` from result metadata, and maps JSON-RPC code `-32021` to `MissingClientCapability` (T020 passes)
  - Evidence: T020 tests pass

**Checkpoint**: US1 and US2 work together; no timeout exists on the handler wait

---

## Phase 5: User Story 3 - The Host Answers Later (Priority: P1)

**Goal**: With no handler, the host receives a storable pending call and resumes it later.

**Independent Test**: Pending call serialized, deserialized in a new connection, resumed; arguments equal the originals.

### Tests for User Story 3

- [x] T023 [US3] Write tests in `mcp/tests/elicitation_test.rs`: a `PendingToolCall` from `call_tool_once` is serialized to JSON, deserialized, and resumed on a second connection to the same test server, and the server recorded the original name and arguments and the unchanged state; resuming on a connection with another server name fails and the server recorded nothing; a server that rejects the state returns a new form or an error, and a fresh `call_tool_once` then works
  - Evidence: `pending_call_survives_storage_and_resumes_on_a_new_connection` passes
- [x] T024 [US3] Write tests in `mcp/tests/tool_test.rs`: `McpTool::execute` on a paused call with no handler returns an error result whose text says the action waits for a person; the event channel receives `AgentEvent::Custom` named `mcp_input_required` whose payload deserializes to the `PendingToolCall`; `McpToolCallCompleted { is_error: true }` follows; the call returns without waiting
  - Evidence: failed to compile before T025; `tool_test::paused_call_without_handler_returns_error_result_and_emits_pending_event` passes

### Implementation for User Story 3

- [x] T025 [US3] In `mcp/src/tool.rs`, map `McpError::InputRequired` to the error result and emit the event through `connection::emit_event` (T024 passes). T023 passes with T009 and T015 already in place; fix any gap it finds
  - Evidence: T024 test passes
- [x] T026 [US3] Add `McpManager::resume_tool_call` in `mcp/src/manager.rs`, routing by `pending.server_name`, with a test in `mcp/tests/manager_test.rs` for a known and an unknown server name
  - Evidence: `manager_test::manager_resumes_a_pending_call_by_server_name` passes

**Checkpoint**: An always-on host can pause, store, and resume

---

## Phase 6: User Story 6 - Connect to a Stateless Server (Priority: P1)

**Goal**: Per-server choice of lifecycle; stateless requests carry the required headers and metadata.

**Independent Test**: An `axum` server that rejects requests lacking the method header, the tool-name header on `tools/call`, or the per-request client metadata.

### Tests for User Story 6

- [x] T027 [US6] Write tests in `mcp/tests/stateless_test.rs` with an `axum` server that records every request and rejects any `initialize`: with `McpProtocol::Stateless`, connect, list and call succeed; every request has `Mcp-Method`; `tools/call` has `Mcp-Name`; `params._meta` has protocol version `2026-07-28`, client name, client version and, with `form_elicitation`, the elicitation capability; a configured `Accept-Language` header arrives; `with_client_info` changes the name sent; the same checks pass with bearer auth through a credential resolver
  - Evidence: `stateless_connection_sends_headers_and_per_request_metadata` and `..._through_a_credential_resolver_sends_the_same` pass; they assert no `initialize` was sent, the three `_meta` keys, `Mcp-Method`, `Mcp-Name`, `Mcp-Protocol-Version`
- [x] T028 [P] [US6] Write tests in `mcp/src/config_tests.rs`: `protocol` defaults to `Legacy`; `"stateless"` and `"auto"` deserialize; `client_name` / `client_version` default to `None`
  - Evidence: `config::tests::protocol_and_client_info_deserialize` passes
- [x] T029 [P] [US6] Write a test in `mcp/tests/stateless_test.rs`: with `McpProtocol::Auto`, a legacy-only server connects through `initialize`, and a stateless server connects without it
  - Evidence: `auto_falls_back_to_the_handshake_on_a_legacy_server`, `auto_uses_the_stateless_protocol_when_the_server_speaks_it` pass

### Implementation for User Story 6

- [x] T030 [US6] Add `McpProtocol`, the `protocol`, `client_name`, `client_version` fields and `with_protocol` / `with_client_info` to `mcp/src/config.rs`; re-export `McpProtocol` in `mcp/src/lib.rs` (T028 passes)
  - Evidence: T028 test passes
- [x] T031 [US6] In `mcp/src/connection.rs`, select `serve` or `serve_with_lifecycle` from `config.protocol` in `connect_stdio`, `connect_sse` and `connect_sse_with_resolver`, and use `client_name` / `client_version` in `client_info`. Confirm `ResolverBackedSseHttpClient` forwards the per-request headers (T027 and T029 pass). If `rmcp` does not send the `_meta` keys T027 expects, stop and correct plan.md before continuing
  - Evidence: T027 and T029 tests pass; `connection::tests::client_info_uses_configured_name_and_version` passes

**Checkpoint**: Stories 1 to 3 run over HTTP against a stateless server

---

## Phase 7: User Story 4 - Structured Results Are Kept (Priority: P2)

**Goal**: `structuredContent` and result metadata reach the host.

**Independent Test**: Results with structured data and text, with structured data only, and with neither.

- [x] T032 [US4] Write tests in `mcp/src/convert_tests.rs`: content plus structured data gives the same content and `details["structured_content"]`; structured data without content gives one text block with the JSON and the same `details`; `_meta` appears as `details["meta"]`; a result with neither has `details == Null` and content as today; an explicit `null` structured value with no content does not produce a text block
  - Evidence: failed before T033; 5 `convert::tests` for structured content and meta pass
- [x] T033 [US4] Implement in `call_result_to_agent_result` in `mcp/src/convert.rs` (T032 passes)
  - Evidence: T032 tests pass

---

## Phase 8: User Story 5 - The Host Can Classify a Rejected Request (Priority: P2)

**Goal**: HTTP failure detail as data.

**Independent Test**: An `axum` server answering 429 with `Retry-After`, 503, 401 and 403 with `WWW-Authenticate`, and 400.

- [x] T034 [US5] Write tests in `mcp/tests/http_failure_test.rs`: for each of those responses to a tool call, `McpError::http_failure()` returns status and `retry_after` (429, 503), status and `www_authenticate` (401, 403), and `None` (400, and a stdio failure); the same through a credential-resolver connection; `Display` and `Debug` of the errors contain neither the bearer token nor a URL query
  - Evidence: 3 `http_failure_test` tests pass on the plain and the resolver-backed connection
- [x] T035 [US5] Add `HttpFailure` and `McpError::http_failure` to `mcp/src/error.rs`, walking the stored source chain for `rmcp`'s `HttpStatusError`, `AuthRequiredError` and `InsufficientScopeError`; re-export `HttpFailure` in `mcp/src/lib.rs`. If the resolver-backed client's error type hides them, expose them through its `source()` in `mcp/src/connection.rs` (T034 passes)
  - Evidence: T034 passes, and `rejected_connect_exposes_http_detail` covers a 401 and a 429 on `server/discover` for both connection kinds. Removing the `HttpStatus` arm from `map_reqwest_streamable_http_error` makes `throttled_and_server_errors_expose_status_and_retry_after` fail, so the arm is what keeps 429/5xx detail on the resolver path

---

## Phase 9: Polish & Cross-Cutting Concerns

- [x] T036 [P] Update the crate docs in `mcp/src/lib.rs` (elicitation, pending calls, protocol mode) and add the new items to `specs/038-mcp-integration/contracts/public-api.md` with a pointer to this spec
  - Evidence: section added to `mcp/src/lib.rs`; pointer added to the 038 contract
- [x] T037 [P] Add a `CHANGELOG.md` entry: new API, `rmcp >= 3.11.0`, the `details` change for results with structured content
  - Evidence: entry under Unreleased
- [x] T038 Check every code block in `specs/046-mcp-form-elicitation/quickstart.md` against the implemented API
  - Evidence: read against the code; added the wildcard arm that `#[non_exhaustive]` `ToolCallOutcome` needs. Blocks were not compiled
- [x] T039 Run, one after another: `cargo fmt --check`, `cargo clippy -p swink-agent-mcp --all-targets -- -D warnings`, `cargo test -p swink-agent-mcp`, `cargo test --workspace`. Confirm no test in `mcp/tests` from before this spec changed its expectations (SC-007). Record the results here
  - Evidence: `cargo fmt --check` clean; clippy clean; `cargo test -p swink-agent-mcp` 26 + 92 + 1 passed, 0 failed, 1 ignored; `cargo test --workspace` 3305 passed, 0 failed, 62 ignored
- [x] T040 Run `graphify update .` and update `specs/spec-status.md`
  - Evidence: `graphify update .` reported the graph updated; row and marker added to `specs/spec-status.md`

---

## Dependencies & Execution Order

### Phase Dependencies

- **Setup (Phase 1)**: none
- **Foundational (Phase 2)**: needs Phase 1. Blocks every story
- **US1 (Phase 3)**: needs Phase 2
- **US2 (Phase 4)**: needs US1 (the round loop and handler)
- **US3 (Phase 5)**: needs Phase 2 and T015 from US1 (`resume_tool_call`). If US3 ships before US1, do T015 first
- **US6 (Phase 6)**: needs Phase 2 only. T014 and T031 both edit `client_info`; do them in sequence
- **US4 (Phase 7)**, **US5 (Phase 8)**: need Phase 1 only
- **Polish (Phase 9)**: after the stories being shipped

### Requirement Coverage

| Requirement | Tasks |
|-------------|-------|
| FR-001 | T016, T017 |
| FR-002 | T012–T014 |
| FR-003, FR-004 | T004, T005, T010 |
| FR-005 | T010, T015, T016 |
| FR-006 | T010 (no answer without a handler) |
| FR-007, FR-008 | T018, T021 |
| FR-009 | T010, T016 |
| FR-010, FR-011 | T008, T009, T023 |
| FR-012, FR-013 | T015, T023, T026 |
| FR-014 | T024, T025 |
| FR-015 | T019–T022 |
| FR-016 | T008, T009 |
| FR-017, FR-018 | T034, T035 |
| FR-019–FR-021 | T032, T033 |
| FR-022–FR-025 | T027–T031 |
| FR-026 | T011, T028, T039 |
| FR-027 | T005, T036 (contract review) |
| FR-028 | Unchanged code path; existing `mcp/tests/policy_test.rs` in T039 |

### Parallel Opportunities

- T002 and T003
- T011 and T012; T028 and T029
- US4 and US5 with each other and with any P1 story (different files: `convert.rs`, `error.rs`)
- US6 with US2 or US3, except for `client_info`

---

## Implementation Strategy

### MVP First

1. Phases 1 and 2
2. US1 → a handler completes a paused call
3. **STOP and VALIDATE** with the in-process server

### Incremental Delivery

1. Setup + Foundational
2. US1 → interactive hosts
3. US2 → safe waiting and distinct refusals
4. US3 → always-on hosts
5. US6 → Google's servers reachable; validate with Core against a live server
6. US4, US5 → data hosts were losing
7. Polish

---

## Notes

- Builds, tests and lint runs share the cargo target directory: run them one at a time across agents and worktrees
- No inline code comments (CLAUDE.md)
- Nothing here has been run against a live Google server; the first live test is Core's, after US6

## Review fixes (2026-12-29)

- [x] R01 Declare form elicitation only with `McpProtocol::Stateless`; warn otherwise
  - Evidence: `a_handshake_connection_never_lets_the_library_answer_a_form` failed with `asked: Ok(ElicitResult { action: Decline .. })`, now passes for Legacy and Auto; `client_info_never_declares_form_elicitation_where_a_handshake_can_happen` passes
- [x] R02 Pending call in the error result's `details`
  - Evidence: `tool_test::paused_call_without_handler_returns_error_result_and_emits_pending_event` failed, now passes
- [x] R03 Multi-select choices from `items.enum` / `items.anyOf`
  - Evidence: `elicitation::tests::multi_select_choices_are_read_from_items` failed, now passes
- [x] R04 `PolicyBlocked.meta`; R05 `MissingClientCapability.data` and general text
  - Evidence: `server_results_are_classified` asserts both
- [x] R06 Resume sends only requested keys; R07 stop at the first decline
  - Evidence: `resume_sends_only_the_responses_the_server_asked_for` and `the_first_decline_ends_the_round_without_asking_further_forms` failed, now pass
- [x] R08 `Debug` of a pending call hides arguments and state
  - Evidence: `elicitation::tests::pending_call_debug_hides_arguments_and_state` failed, now passes
- [x] R09 Decline when the server rejects the retry
  - Evidence: `a_decline_is_reported_as_declined_when_the_server_rejects_the_retry` passes (it passed before any fix: a test gap, not a bug)
- [x] R10 Plain handler loop; `ErrorCode::MISSING_REQUIRED_CLIENT_CAPABILITY`; const out of the `use` block
  - Evidence: clippy clean

## Follow-up from a live Google run (#1502, 2026-12-31)

- [x] F01 Keep the result `_meta` on `PendingToolCall.meta` and `ElicitationRequest.result_meta`
  - Evidence: `elicitation::tests::result_meta_is_kept_on_the_pending_call_and_each_request` and `a_pending_call_stored_before_result_meta_existed_still_loads` pass
- [x] F02 Document `call_tool_once` + `resume_tool_call` for per-call context and per-round timeouts, and that servers may show the client name to a person
  - Evidence: rustdoc on `ElicitationHandler`, `call_tool_once`, `with_form_elicitation`, both `with_elicitation_handler` methods and `client_name`
