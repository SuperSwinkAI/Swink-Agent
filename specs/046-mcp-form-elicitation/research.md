# Research: MCP Form Elicitation and Stateless Tool Calls

**Date**: 2026-12-27
**Issue**: #1487

Sources read:

- `rmcp` 3.12.1, the version in `Cargo.lock` (`Cargo.lock:4056-4057`), at `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/rmcp-3.12.1`. Paths below starting with `rmcp:` are relative to that directory.
- `mcp/src` of this repository at `90bb90e5`.
- Google's guide, fetched 2026-12-27 from `https://developers.google.com/workspace/guides/mcp-elicitation.md.txt` (HTTP 200, 1664 lines). Cited as `guide:<line>`.
- `specs/038-mcp-integration`.

Nothing was built or run. Nothing was tested against a live server.

## 1. Use what rmcp 3.12.1 already has; do not write protocol code

**Decision**: Build on `rmcp`'s existing support for input-required results, the stateless lifecycle and the standard headers. Raise the minimum `rmcp` version in `mcp/Cargo.toml` to the first one that has them all.

**Rationale**: All the wire-level parts exist:

- A tool call can return an input-required result to the caller. `Peer::call_tool_once` returns `CallToolResponse::{Complete, InputRequired, Task}` (`rmcp:src/service/client.rs:1583-1604`, `rmcp:src/model/mrtr.rs:104-114`).
- The retry fields exist on the request: `input_responses` and `request_state` (`rmcp:src/model.rs:4465-4482`).
- The input-required result carries `input_requests`, `request_state` and `_meta` (`rmcp:src/model/mrtr.rs:229-246`). An input request is one of sampling, elicitation or roots (`rmcp:src/model/mrtr.rs:64-72`).
- `RunningService::call_tool` drives the rounds through the local `ClientHandler`, with a cap of 10 rounds (`rmcp:src/service/client.rs:2417-2456`, `rmcp:src/model/mrtr.rs:53`), and fails with `ServiceError::InputRequiredRoundsExceeded` (`rmcp:src/service.rs:94-96`).
- `ClientHandler::create_elicitation` is the callback. Its default declines (`rmcp:src/handler/client.rs:179-191`).
- The elicitation capability types exist (`rmcp:src/model/capabilities.rs:86-130`, field at `:195`).
- The stateless lifecycle exists: `ClientLifecycleMode::{Initialize, Discover, Auto}` and `serve_with_lifecycle` (`rmcp:src/service/client.rs:748-778`). `Auto` probes with `server/discover` and falls back after 10 s (`:756-764`).
- The HTTP client adds `Mcp-Method` and `Mcp-Name` for protocol `2026-07-28` and newer (`rmcp:src/transport/streamable_http_client.rs:45-71`, `rmcp:src/transport/common/mcp_headers.rs:3-33`, `rmcp:src/model.rs:179`).
- Per-request client metadata keys exist (`rmcp:src/model/meta.rs:377-405`).

`mcp/Cargo.toml:16` asks for `rmcp = "3.4.0"`. A consumer resolving to an older 3.x would not compile.

**Alternatives**:

- Hand-written JSON-RPC for the stateless calls (what Core's spike did): duplicates `rmcp` and its header rules.
- Wait for a later `rmcp`: nothing needed is missing.

The minimum is settled in §11.

## 2. What swink-agent-mcp lacks today

**Decision**: The work is in this crate, in five places.

**Rationale** (each verified):

1. The client handler is fixed to `ClientConfig`, which cannot answer. `client_info()` builds `ClientConfig::default()` and sets only the name (`mcp/src/connection.rs:885-889`). `ClientConfig` implements `ClientHandler` with only `get_info` (`rmcp:src/handler/client.rs:330-334`), so `create_elicitation` declines by default and no capability is declared. `McpServiceHandle` and `from_rmcp` are typed `RunningService<RoleClient, ClientConfig>` (`mcp/src/connection.rs:40-57`).
2. All three connect paths call `.serve(transport)` (`mcp/src/connection.rs:457`, `:487`, `:570`), which is the legacy `initialize` lifecycle (`rmcp:src/service/client.rs:746`). `rmcp` only lets an input-required result reach a peer that negotiated `2026-07-28` or newer (`rmcp:src/model/mrtr.rs:19-20`). So today no server can send one to this crate.
3. `call_tool` uses `Peer::call_tool` (`mcp/src/connection.rs:627`), which turns an input-required result into `ServiceError::UnexpectedResponse` (`rmcp:src/service/client.rs:1831-1840`). The `RunningService` that could drive rounds is moved into the monitor task (`spawn_monitor`, `mcp/src/connection.rs:898-905`); the connection keeps only a `Peer`.
4. `call_result_to_agent_result` reads `is_error` and `content` only (`mcp/src/convert.rs:47-59`). `structured_content` and `_meta` exist on the `rmcp` result (`rmcp:src/model.rs:4195-4209`) and are dropped.
5. Errors are text. `McpError::ToolCallFailed` holds `reason: source.to_string()` and a boxed source (`mcp/src/connection.rs:630-635`, `mcp/src/error.rs:27-32`), and `McpTool::execute` flattens that to `AgentToolResult::error(e.to_string())` (`mcp/src/tool.rs:136-138`).

**Alternatives**: none; these are findings.

## 3. Two ways to answer: a handler, and a pending result

**Decision**: Offer both. (a) A host handler that is awaited inside the tool call. (b) A call that returns the input request and a storable pending request, plus a resume call.

**Rationale**: The issue asks for a callback. The issue comment, and Google's guide for agents without a live interface (`guide:405-413`), need the host to hold `requestState`, the tool name and the arguments and replay days later; pending confirmations last 7 days (`guide:413`). A callback alone cannot outlive the process. A pending result alone forces every interactive host to write the retry loop.

(b) maps to `call_tool_once` and `with_input_responses` / `request_state`. (a) can be built on (b), which also keeps the round limit and cancellation in this crate.

The arguments must be stored inside the pending request, not supplied again by the host: Google binds `requestState` to the exact arguments and rejects or re-prompts on any change (`guide:244`, `guide:533-540`).

**Alternatives**:

- Implement a `ClientHandler` and let `RunningService::call_tool` drive rounds: covers (a) only, and its `RequestContext` gets a fresh cancellation token not tied to the tool call (`rmcp:src/service/client.rs:2646-2661`), so cancelling the tool call would not reach the handler.
- Generic `from_rmcp<H: ClientHandler>`: puts more `rmcp` types in the public API, against `mcp/src/lib.rs:30-37` and `specs/038-mcp-integration/contracts/public-api.md` ("rmcp Insulation").

## 4. No call timeout exists today; the requirement is to not add one around the handler

**Decision**: Keep the wait on the handler outside any timeout. If a per-request timeout is added later it must cover each server round, not the whole call.

**Rationale**: The issue says the callback "must not be subject to the normal call timeout". This crate has timeouts only for connect and discovery (`mcp/src/config.rs:174-183`, `mcp/src/connection.rs:383-384`, `:688`) and a 30 s limit on resolving a bearer credential (`mcp/src/connection.rs:721`). `call_tool` has none, and `rmcp` requests default to no timeout (`rmcp:src/service.rs:832-841`, `:908-909`). `McpTool::execute` already races the call against the cancellation token (`mcp/src/tool.rs:135-142`), which covers the handler wait if the handler is awaited inside `call_tool`. The handler must also be told, so it can close its dialog.

**Alternatives**: a configurable handler timeout. Not asked for; a host can do it in its handler.

## 5. Decline, policy block, missing capability

**Decision**: Three new error kinds, plus one for an unsupported input request. Detect decline and policy block from the server's machine-readable metadata when present; otherwise report an ordinary tool error.

**Rationale**: Per Google's guide (not verified live):

- Decline and policy block arrive as a completed result with `isError: true` and text, and sometimes `result._meta["google.com/error"]` with `reason` `UserDeniedAction` or `AdminPolicyBlock` (`guide:456-506`). The metadata "is gated per service and environment" (`guide:461-465`), so it may be absent.
- A missing capability is a JSON-RPC error with code `-32021` and `data.requiredCapabilities` (`guide:507-531`). Core observed `-32021` live (issue comment).

A decline chosen in the host's handler is known locally without the server. `google.com/error` is server-specific, so the generic library should expose result metadata (spec FR-021) and recognise the reason through a small, documented mapping, not hard-code Google everywhere. Matching on English message text is rejected: messages are localized (`guide:459`).

`McpError` is `#[non_exhaustive]` (`mcp/src/error.rs:6`), so new variants are not a breaking change.

**Alternatives**: report all as `ToolCallFailed` with text (today's behavior; the issue rejects it).

## 6. HTTP status, Retry-After, WWW-Authenticate

**Decision**: Read them from the `rmcp` error's source chain and expose them as owned data on the error.

**Rationale**: `rmcp` keeps:

- status and raw `Retry-After` for 429 and 5xx only (`rmcp:src/transport/streamable_http_client.rs:184-199`, `rmcp:src/transport/common/reqwest/streamable_http_client.rs:83-93`);
- the `WWW-Authenticate` value for a 401 or 403 that has that header, as `AuthRequiredError` / `InsufficientScopeError` (`rmcp:src/transport/streamable_http_client.rs:139-158`, reqwest client `:147-175`, `:288-310`), reachable through `ServiceError::auth_challenge` (`rmcp:src/service.rs:100-126`).

Limits found:

- For other 4xx statuses `rmcp` keeps no status. Core saw HTTP 400 with `-32020` "Header mismatch"; that surfaces as a JSON-RPC error or as unexpected-response text, without the number 400.
- A 401/403 without `WWW-Authenticate` is not classified as an auth error.
- Core reports that Google sends 401/403 with a JSON-RPC *result* marked `isError` in the body. `rmcp` returns the auth error and does not parse that body (`rmcp:src/transport/common/reqwest/streamable_http_client.rs:379-386`). The header is enough to classify; the body text is lost.

This crate uses its own HTTP client wrapper for resolver-backed bearer auth (`ResolverBackedSseHttpClient`, `mcp/src/connection.rs:563-566`). The plan must check that the wrapper preserves these errors.

**Alternatives**: a custom HTTP client that records every status. More code; only needed if the 4xx gap matters to Core.

## 7. Structured content

**Decision**: Keep `structuredContent` on the converted result. Give it to the model as text only when the result has no content blocks.

**Rationale**: `AgentToolResult` has `content` (sent to the model) and `details` ("structured data for logging and display; not sent to the LLM", `src/tool.rs:37-47`). `details` is the existing place for data the host reads. MCP servers usually repeat structured data as text for older clients; where they do not (Core reports Google People `get_user_profile`), the model would otherwise see an empty string (`mcp/src/convert.rs:51-56`).

**Open**: the shape inside `details`, and whether `_meta` goes there too. See question 3 in the report.

**Alternatives**: always append the JSON as a text block (doubles tokens when the server already sent text); a new field on `AgentToolResult` (a core type change for one crate).

## 8. Stateless protocol and per-server mode

**Decision**: Add a per-server protocol mode: existing handshake (default), stateless, automatic. Add a per-server client name and version.

**Rationale**: Google's servers "don't maintain stateful `initialize` sessions" and want `server/discover`, `MCP-Protocol-Version: 2026-07-28`, and `params._meta` with protocol version, client info and client capabilities on every `tools/list` and `tools/call` (`guide:428-446`). Core observed live that a missing `Mcp-Method` or `Mcp-Name` gets HTTP 400 / `-32020`, and that `tools/call` works without `initialize` (issue comment). The guide does not mention `Mcp-Method` or `Mcp-Name`; that requirement rests on Core's observation and on the `2026-07-28` specification as implemented by `rmcp`.

Default stays the existing handshake because `Auto` can add up to 10 s to connecting to a server that ignores the probe (`rmcp:src/service/client.rs:756-764`), and spec 038 behavior must not change (FR-026).

The server puts the client's name into the question shown to the person (`guide:679`), so a host needs to set it. Today it is fixed (`mcp/src/connection.rs:887`).

`Accept-Language` localizes the form (`guide:439`). The existing per-server `headers` map (`mcp/src/config.rs:55`) already covers it; no new setting.

**Not verified**: that `rmcp`'s `Discover` mode puts exactly the three `_meta` keys Google expects on `tools/list` and `tools/call`. The keys exist in `rmcp` (`rmcp:src/model/meta.rs:377-405`); the stamping code path was not traced. The plan phase must confirm with a test server.

**Alternatives**: `Auto` as default (risk above); a global switch (servers differ).

## 9. Scope limits

**Decision**: Form elicitation only. URL elicitation, sampling and roots requests inside an input-required result are refused with a distinct error. The MCP tasks reply (`CallToolResponse::Task`) stays an error.

**Rationale**: The issue asks for form mode. Google uses only `mode: "form"` (`guide:106`). Answering sampling would mean running the model from inside this crate.

## 10. Spec 038 decisions that still hold

- Tool calls go through the agent's approval pipeline (038 FR-007, `specs/038-mcp-integration/spec.md:133`). Elicitation is additional. Google's guide says the same of host-side policies (`guide:128-130`).
- Cancellation is respected while waiting (038 FR-013, `spec.md:139`).
- No `rmcp` types in public signatures except `McpServiceHandle::from_rmcp` (`contracts/public-api.md`, "rmcp Insulation").
- Prompts and resources stay out of scope (`spec.md:169`).
- Lifecycle events go through the agent event system (038 FR-016, `spec.md:142`); the pending-approval event (046 FR-014) follows that pattern (`mcp/src/event.rs`).

## 11. Minimum rmcp version: 3.11.0

**Decision**: Require `rmcp = "3.11.0"`.

**Rationale**: Checked in the three versions present in the local registry (3.9.0, 3.12.0, 3.12.1) and in `rmcp:CHANGELOG.md`:

- 3.9.0 already has `call_tool_once`, `ClientLifecycleMode`, `serve_with_lifecycle`, `HttpStatusError`, `InsufficientScopeError` and `DEFAULT_MRTR_MAX_ROUNDS` (grep of `rmcp-3.9.0/src`). MRTR and the lifecycle modes date from 3.0.0-beta.1 (`rmcp:CHANGELOG.md:413`, `:419`); body-free HTTP status errors from 3.8.0 (`rmcp:CHANGELOG.md:133`).
- `ServiceError::auth_challenge` was added in 3.11.0 (`rmcp:CHANGELOG.md:61`, under the 3.11.0 heading at `:52`).

`Cargo.lock` is at 3.12.1, so the floor only affects consumers who pin lower.

**Alternatives**: 3.9.0, walking the source chain for the auth error types without `auth_challenge`. Saves nothing: the plan walks the chain anyway for `HttpStatusError`, but 3.10 and 3.11 also carry fixes to this area. Not checked: 3.10.0 and 3.11.0 sources are not in the local registry; the changelog is the evidence.

## 12. Keep `ClientConfig` as the rmcp handler

**Decision**: Do not implement `rmcp::ClientHandler`. Declare the capability in the `ClientConfig` and drive input rounds in `McpConnection` with `Peer::call_tool_once`.

**Rationale**: The connection holds a `Peer`, and `Peer::call_tool_once` needs nothing else. `McpServiceHandle::from_rmcp` keeps its type (`mcp/src/connection.rs:55`), so there is no public API break. The tool call's cancellation token can be passed to the host handler directly, which `rmcp`'s own round driver cannot do (§3).

**Alternatives**: a handler type implementing `ClientHandler` (changes `from_rmcp`'s signature, two code paths).

## 13. The pending-approval event is an `AgentEvent::Custom`

**Decision**: Emit `AgentEvent::Custom(Emission::new("mcp_input_required", payload))`.

**Rationale**: `Emission { name, payload }` exists for this (`src/emit.rs:4-12`, `src/loop_/event.rs:240`). A new `AgentEvent` variant would change the core crate and its serialized event format for one optional crate, and the payload type (`PendingToolCall`) lives in `swink-agent-mcp`, which core cannot name.

**Alternatives**: `AgentEvent::McpInputRequired { server_name, tool_name, pending: Value }` in core, next to the existing `Mcp*` variants (`src/loop_/event.rs:181-203`). More discoverable; costs a core change. Can be added later without breaking the `Custom` form.

## Claims from Google's guide not verified against a live server

- The exact JSON of the input-required result, including the key `approval_choice` and `enumNames` (`guide:630-668`).
- The retry payload shape for `inputResponses` (`guide:684-738`).
- `UserDeniedAction` / `AdminPolicyBlock` in `_meta["google.com/error"]` (`guide:456-506`).
- 7-day expiry of pending confirmations (`guide:413`).
- Acceptance of both `{"elicitation": {"form": {}}}` and `{"elicitation": {}}` (`guide:448`).
- Behavior on changed arguments (`guide:533-540`).

Observed live by Core on 2026-12-24 (issue comment), not by this project: `-32021` for a missing capability, HTTP 400 / `-32020` for missing `Mcp-Method` / `Mcp-Name`, no sessions, 401/403 with `WWW-Authenticate`.
