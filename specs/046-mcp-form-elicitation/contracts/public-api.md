# Public API Contract: swink-agent-mcp (spec 046 additions)

Adds to `specs/038-mcp-integration/contracts/public-api.md`. Nothing there is removed or changed in signature.

## New Crate Re-exports (`lib.rs`)

| Symbol | Kind | Description |
|--------|------|-------------|
| `ElicitationHandler` | trait | Host callback that answers a form |
| `ElicitationRequest` | struct | One form: message, fields, raw schema |
| `ElicitationField` | struct | One field: name, title, required, choices |
| `ElicitationChoice` | struct | One choice: value, label |
| `ElicitationResponse` | enum | `Accept(map)`, `Decline`, `Cancel` |
| `PendingToolCall` | struct | A paused tool call; serializable |
| `ToolCallOutcome` | enum | `Complete(AgentToolResult)`, `InputRequired(PendingToolCall)` |
| `McpProtocol` | enum | `Legacy` (default), `Stateless`, `Auto` |
| `HttpFailure` | struct | `status`, `retry_after`, `www_authenticate` |

`ElicitationRequest`, `ElicitationField`, `ElicitationChoice`, `PendingToolCall` and `HttpFailure` are `#[non_exhaustive]`: a host reads and deserializes them and does not build them with a struct expression. `ElicitationResponse`, `ToolCallOutcome` and `McpProtocol` are `#[non_exhaustive]` enums: a `match` on one needs a wildcard arm.

## Configuration

```
McpServerConfig::with_form_elicitation(self, enabled: bool) -> Self
McpServerConfig::with_protocol(self, protocol: McpProtocol) -> Self
McpServerConfig::with_client_info(self, name: impl Into<String>, version: impl Into<String>) -> Self
```

New serde fields, all optional in input: `form_elicitation` (bool, default `false`), `protocol` (`"legacy"` | `"stateless"` | `"auto"`, default `"legacy"`), `client_name`, `client_version`.

Form elicitation is declared to a server only when `protocol` is `stateless`. With `legacy` or `auto` a handshake can happen, where a form would arrive as an `elicitation/create` request that `rmcp`'s default handler declines by itself; so nothing is declared, a `tracing::warn!` is logged, and the server does not ask.

A configuration file written for 0.17.0 deserializes to the same behavior as before.

## Connection

```
McpConnection::with_elicitation_handler(self, handler: Arc<dyn ElicitationHandler>) -> Self
McpConnection::call_tool(&self, tool_name: &str, arguments: Value) -> Result<AgentToolResult, McpError>          // unchanged signature
McpConnection::call_tool_once(&self, tool_name: &str, arguments: Value) -> Result<ToolCallOutcome, McpError>
McpConnection::resume_tool_call(&self, pending: &PendingToolCall, responses: HashMap<String, ElicitationResponse>) -> Result<ToolCallOutcome, McpError>
```

- `call_tool`: completes the call. If the server asks for input, uses the handler; without a handler returns `Err(McpError::InputRequired { pending })`.
- `call_tool_once`: one round. Never invokes the handler.
- `resume_tool_call`: `responses` is keyed by `ElicitationRequest::key`. Fails without sending anything if `pending.server_name` differs from the connection's server name, or if a key in `pending.requests` has no response. Responses under keys not in `pending.requests` are not sent. If any response is `Decline` or `Cancel`, the decline is sent to the server and the call returns `Err(McpError::ElicitationDeclined)` whatever the server replies.

## Manager

```
McpManager::with_elicitation_handler(self, handler: Arc<dyn ElicitationHandler>) -> Self
McpManager::resume_tool_call(&self, pending: &PendingToolCall, responses: HashMap<String, ElicitationResponse>) -> Result<ToolCallOutcome, McpError>
```

The handler is given to every connection the manager creates, and form elicitation is declared to every server it connects, whatever `form_elicitation` says. `resume_tool_call` routes by `pending.server_name`.

`McpConnection::with_elicitation_handler` on a connection made from a configuration without `form_elicitation` logs a `tracing::warn!`: the server was not told and will not ask. (A connection made with `from_service` declares the capability in the host's own `ClientConfig`; set `form_elicitation` on its `McpServerConfig` too, to state that.)

## Handler

```rust
pub trait ElicitationHandler: Send + Sync {
    fn elicit(
        &self,
        request: ElicitationRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ElicitationResponse, String>> + Send + '_>>;
}
```

Guarantees:

- Invoked only for form requests, once per form per round. After the first `Decline` or `Cancel` in a round the remaining forms are not asked; only the answers given so far are sent.
- No timeout is applied to the returned future.
- `cancel` is the tool call's cancellation token.
- The library never constructs an `ElicitationResponse` itself.

## Errors

New `McpError` variants (`McpError` is `#[non_exhaustive]`):

| Variant | Meaning | Host action |
|---------|---------|-------------|
| `InputRequired { pending }` | Paused, no handler | Store `pending`, ask the person, `resume_tool_call` |
| `ElicitationDeclined { server, tool }` | The host answered `Decline` or `Cancel`. Never derived from a server reply | Do not retry |
| `PolicyBlocked { server, tool, message, meta }` | The server's result names `AdminPolicyBlock` in `_meta["google.com/error"]`. Google-specific, from Google's guide, not verified live | Do not retry; tell the person |
| `MissingClientCapability { server, tool, message, data }` | JSON-RPC `-32021`: the server needs a capability the client did not declare. `message` and `data` (`requiredCapabilities`) are the server's | For elicitation, enable `form_elicitation` with the stateless protocol |
| `UnsupportedInputRequest { server, tool, kind }` | Server asked for URL, sampling or roots | Not supported |
| `InputRoundsExceeded { server, tool, max_rounds }` | More than 10 rounds | Report |

```
McpError::http_failure(&self) -> Option<HttpFailure>
```

Returns `Some` for a tool call, discovery or handshake that failed with HTTP 429 or 5xx (status, `retry_after`), or with 401 / 403 carrying `WWW-Authenticate` (status, `www_authenticate`). `None` otherwise, including other 4xx.

`PolicyBlocked.meta` is the result's whole `_meta` object. `Debug` of `PendingToolCall` (and so of `McpError::InputRequired`) prints the server, tool and request keys, not the arguments or the server state.

`Display` text of existing variants is unchanged, with one exception: the reason text of a 429 or 5xx on a connection that uses a credential resolver is now `rmcp`'s HTTP status error text.

`McpManager::with_elicitation_handler` after `McpManager::from_connections` logs a warning: those connections are already built and do not get the handler.

## Tool Results

`AgentToolResult` returned for an MCP tool:

| Field | Contract |
|-------|----------|
| `content` | The server's content blocks. If there are none and the server sent `structuredContent`, one text block with that JSON |
| `details` | `Null`, or an object with `structured_content` and/or `meta` when the server sent them |
| `is_error` | As today |

## Agent-loop Behavior (`McpTool`)

When a tool call ends as `McpError::InputRequired`:

- The result's `details` is `{"pending_tool_call": <PendingToolCall>}`, so a host without an event channel still gets it. `details` is not sent to the model.
- The tool result is an error whose text says the action is waiting for a person's approval and must not be retried until the host reports the outcome.
- `AgentEvent::Custom(Emission { name: "mcp_input_required", payload })` is sent on the connection's event channel. `payload` is the `PendingToolCall` as JSON.
- `McpToolCallCompleted { is_error: true }` is still emitted.

`swink_agent_mcp::event::INPUT_REQUIRED` holds the event name and `swink_agent_mcp::event::input_required(&PendingToolCall)` builds the event.

A pause that carries no form (server state only) is resent at once, with or without a handler; `InputRequired` is returned only when there is a form to answer.

## rmcp Insulation

Unchanged. No `rmcp` type appears in the signatures above. `McpServiceHandle::from_rmcp` keeps its 0.17.0 signature. A host that uses it and wants elicitation declares the capability in the `ClientConfig` it builds and starts the service with the stateless lifecycle.

## Compatibility

- No existing public item is removed or changes signature.
- `mcp/Cargo.toml` requires `rmcp >= 3.11.0` (was 3.4.0). A consumer pinned below that must update.
- Observable change with default configuration: an MCP result that carries `structuredContent` or `_meta` now has non-null `details`; one with `structuredContent` and no content now has a text block instead of an empty string.
