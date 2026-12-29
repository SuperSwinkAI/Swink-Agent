# Implementation Plan: MCP Form Elicitation and Stateless Tool Calls

**Branch**: `046-mcp-form-elicitation` | **Date**: 2026-12-27 | **Spec**: [spec.md](./spec.md)
**Input**: Feature specification from `/specs/046-mcp-form-elicitation/spec.md`

## Summary

`swink-agent-mcp` learns to handle a tool call that the server pauses for human input. A host either supplies a handler that is awaited inside the call, or receives a storable pending call and resumes it later. The crate also keeps `structuredContent` and result metadata, exposes the HTTP failure detail `rmcp` retains, and can connect over the stateless `2026-07-28` protocol per server.

All wire work is already in `rmcp` (research §1). The change is confined to `mcp/`: one new module, edits to five existing ones, no change to the core crate.

## Technical Context

**Language/Version**: Rust latest stable (edition 2024)
**Primary Dependencies**: `rmcp` (minimum raised from 3.4.0 to 3.11.0; locked at 3.12.1), `swink-agent` (`AgentToolResult`, `AgentEvent::Custom`, `Emission`, `AgentTool`), `tokio`, `tokio-util` (`CancellationToken`), `serde`/`serde_json`. No new dependency.
**Storage**: N/A. A pending call is a serializable value the host stores.
**Testing**: `cargo test -p swink-agent-mcp`. In-process `rmcp` test servers (existing `mcp/tests/common/mod.rs`) and `axum` (existing dev-dependency) for HTTP-level tests.
**Target Platform**: Same as `swink-agent-mcp` today.
**Project Type**: Existing library crate.
**Performance Goals**: No added cost on calls that need no input: one `match` on the response.
**Constraints**: `#![forbid(unsafe_code)]`; no `rmcp` type in a new public signature (spec 038 contract); no behavior change with default configuration (FR-026).
**Scale/Scope**: One new module (~200 lines), edits in `config.rs`, `connection.rs`, `convert.rs`, `error.rs`, `tool.rs`, `manager.rs`, `lib.rs`.

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

| Principle | Status | Notes |
|-----------|--------|-------|
| I. Library-First | PASS | No new crate. All changes inside `swink-agent-mcp`, which stays independently compilable. |
| II. Test-Driven Development | PASS | Every story starts with failing tests against an in-process or `axum` test server (tasks.md). |
| III. Efficiency & Performance | PASS | No extra round trip, allocation or task for calls that complete at once. |
| IV. Leverage the Ecosystem | PASS | Uses `rmcp`'s `call_tool_once`, lifecycle modes, standard headers and error types. No protocol code written here. |
| V. Provider Agnosticism | PASS | Generic MCP. The one server-specific piece is reading the reason in `_meta["google.com/error"]`, isolated in one function (research §5). |
| VI. Safety & Correctness | PASS | The library never answers an elicitation. The opaque state value is never read. Errors carry no credentials. Local approval still applies (FR-028). |

## Design

### Decisions

1. **No `ClientHandler` implementation.** The connection keeps using `ClientConfig` as the `rmcp` handler and drives input rounds itself with `Peer::call_tool_once`. Consequences: `McpServiceHandle::from_rmcp` keeps its signature; the tool call's own cancellation token reaches the host handler; one code path serves both the handler and the pending mode (research §3, §12).
2. **Capability.** `McpServerConfig::form_elicitation` (default `false`) makes `client_info()` declare `elicitation.form`. `McpManager::with_elicitation_handler` sets that flag on every configuration before connecting, so a handler on the manager needs no flag. `McpConnection::with_elicitation_handler` on a connection whose configuration lacks the flag logs a `tracing::warn!` (FR-001, FR-002). A host that uses `from_service` declares the capability in the `ClientConfig` it builds.
3. **One round loop.** `call_tool` = `call_tool_once` + loop:
   - `Complete` → convert and return.
   - `InputRequired`, handler present → ask the handler per form, resume; at most 10 rounds (`rmcp`'s `DEFAULT_MRTR_MAX_ROUNDS`), then `McpError::InputRoundsExceeded`.
   - `InputRequired`, no handler → `McpError::InputRequired { pending }`.
   - An input request that is not a form → `McpError::UnsupportedInputRequest`.
4. **Pending call is plain data.** `PendingToolCall { server_name, tool_name, arguments, request_state, requests }`, `Serialize + Deserialize`. `resume_tool_call` rebuilds the request from it and refuses a different `server_name` (FR-013).
5. **Agent-loop path.** `McpTool::execute` maps `McpError::InputRequired` to `AgentToolResult::error("…waiting for a person…")` and emits `AgentEvent::Custom(Emission::new("mcp_input_required", pending_as_json))` on the existing event channel. No new core event variant (research §13).
6. **Decline.** A `Decline` or `Cancel` from the handler, or passed to `resume_tool_call`, is sent to the server as the form's response; the reply and any send failure are ignored and the call returns `McpError::ElicitationDeclined`. A completed error result whose metadata names `AdminPolicyBlock` becomes `PolicyBlocked` (Google-specific, guide only). A server-reported `UserDeniedAction` stays an ordinary tool error. JSON-RPC error `-32021` becomes `MissingClientCapability`.
7. **HTTP detail is a method, not a variant.** `McpError::http_failure() -> Option<HttpFailure>` walks the stored source chain for `rmcp`'s `HttpStatusError`, `AuthRequiredError` (401) and `InsufficientScopeError` (403). Existing variants and `Display` text are unchanged.
8. **Structured content.** `call_result_to_agent_result` sets `details` to `{"structured_content": …, "meta": …}` (keys present only when the server sent them; `details` stays `Null` otherwise). With no content blocks and structured data present, the content is one text block holding the JSON.
9. **Protocol mode.** `McpServerConfig::protocol: McpProtocol { Legacy (default), Stateless, Auto }` selects `serve` or `serve_with_lifecycle(Discover | Auto)` in the three connect paths. `client_name` / `client_version` override the defaults. `Accept-Language` uses the existing `headers` map.
10. **Timeouts.** None is added. The handler wait is raced only against the cancellation token.

### Not built

- URL elicitation, sampling and roots answers (refused, FR-016).
- A handler timeout, pending-call storage, expiry tracking (host's work).
- A custom HTTP client for other 4xx statuses (clarification 4).
- A new `AgentEvent` variant or any change in the core crate.

## Complexity Tracking

No constitution violation.

## Project Structure

### Documentation (this feature)

```text
specs/046-mcp-form-elicitation/
├── plan.md
├── spec.md
├── research.md
├── data-model.md
├── quickstart.md
├── tasks.md
├── contracts/
│   └── public-api.md
└── checklists/
    └── requirements.md
```

### Source Code (repository root)

```text
mcp/
├── Cargo.toml                    # rmcp minimum 3.11.0
├── src/
│   ├── lib.rs                    # mod elicitation; new re-exports
│   ├── elicitation.rs            # NEW: request/response/handler/pending/outcome types, rmcp conversions
│   ├── elicitation_tests.rs      # NEW
│   ├── config.rs                 # form_elicitation, protocol, client_name, client_version
│   ├── connection.rs             # call_tool_once, resume_tool_call, round loop, lifecycle switch, client_info
│   ├── convert.rs                # structured content, meta, text fallback
│   ├── error.rs                  # new variants, HttpFailure, http_failure()
│   ├── error_tests.rs            # NEW
│   ├── manager.rs                # with_elicitation_handler
│   └── tool.rs                   # pending → error result + event; pass cancellation token
└── tests/
    ├── main.rs                   # register new modules
    ├── common/mod.rs             # test server that pauses a tool for input
    ├── elicitation_test.rs       # NEW: US1, US2, US3
    ├── http_failure_test.rs      # NEW: US5
    └── stateless_test.rs         # NEW: US6
```

**Structure Decision**: Follows the crate's existing layout: one module per concern, unit tests in `*_tests.rs` beside the source, integration tests as modules of the single `tests/main.rs` binary.

## Verification to do during implementation

- `rmcp`'s `Discover` mode puts protocol version, client info and client capabilities in `params._meta` of `tools/list` and `tools/call` (research §8, not traced). `stateless_test.rs` asserts it. If `rmcp` does not, this plan needs a correction before US6 continues.
- `ResolverBackedSseHttpClient` (`mcp/src/connection.rs:135`) passes `rmcp`'s per-request headers through and its error type keeps `HttpStatusError` / auth errors reachable in the source chain.
- An in-process service started with the `Discover` lifecycle delivers `InputRequired` to `call_tool_once` (needed by the US1–US3 tests, which use `from_service`).
