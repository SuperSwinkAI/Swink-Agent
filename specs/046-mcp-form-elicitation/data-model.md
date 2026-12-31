# Data Model: MCP Form Elicitation and Stateless Tool Calls

All types live in `swink-agent-mcp`. None exposes an `rmcp` type.

## New types (`mcp/src/elicitation.rs`)

### ElicitationRequest (struct, `Serialize + Deserialize`, `#[non_exhaustive]`)

One form the server wants a person to fill in.

| Field | Type | Description |
|-------|------|-------------|
| `key` | `String` | The server's key for this request in its `inputRequests` map (Google: `approval_choice`) |
| `server_name` | `String` | Configured server name |
| `tool_name` | `String` | Tool name as the server knows it (no prefix) |
| `message` | `String` | Server's message, Markdown |
| `fields` | `Vec<ElicitationField>` | Fields in the server's order |
| `schema` | `serde_json::Value` | The server's `requestedSchema`, unchanged, for hosts that need more than `fields` |
| `result_meta` | `Option<serde_json::Value>` | Same value as `PendingToolCall.meta`, repeated for handlers |

### ElicitationField (struct, `Serialize + Deserialize`, `#[non_exhaustive]`)

| Field | Type | Description |
|-------|------|-------------|
| `name` | `String` | Property name in the schema |
| `title` | `Option<String>` | The question shown to the person |
| `required` | `bool` | Listed in the schema's `required` |
| `choices` | `Vec<ElicitationChoice>` | From `enum` and `enumNames`, in order; empty for a free-form field |

### ElicitationChoice (struct, `Serialize + Deserialize`)

| Field | Type | Description |
|-------|------|-------------|
| `value` | `String` | The `enum` value to send back |
| `label` | `String` | The matching `enumNames` entry, or `value` when the server sent none |

### ElicitationResponse (enum, `Serialize + Deserialize`)

| Variant | Description |
|---------|-------------|
| `Accept(serde_json::Map<String, Value>)` | Field name → chosen value |
| `Decline` | The person said no |
| `Cancel` | The person dismissed the form |

### ElicitationHandler (trait, `Send + Sync`)

```rust
fn elicit(
    &self,
    request: ElicitationRequest,
    cancel: CancellationToken,
) -> Pin<Box<dyn Future<Output = Result<ElicitationResponse, String>> + Send + '_>>;
```

- May take arbitrarily long. No timeout is applied.
- `cancel` fires when the tool call is cancelled. The future is also dropped then.
- `Err(message)` ends the call with `McpError::ToolCallFailed` carrying the message. Nothing is sent to the server.

### PendingToolCall (struct, `Serialize + Deserialize`, `#[non_exhaustive]`)

A tool call the server paused.

| Field | Type | Description |
|-------|------|-------------|
| `server_name` | `String` | Must equal the resuming connection's server name |
| `tool_name` | `String` | Tool name as the server knows it |
| `arguments` | `serde_json::Value` | The original arguments, resent unchanged |
| `request_state` | `Option<String>` | The server's opaque state. Never read or changed |
| `requests` | `Vec<ElicitationRequest>` | The forms to answer |
| `meta` | `Option<serde_json::Value>` | The result's `_meta`, unchanged; absent in calls stored by 0.18.0 |

Rules: not `Debug`-redacted, but documented as sensitive (it describes the action). No expiry field; the server decides.

### ToolCallOutcome (enum)

| Variant | Description |
|---------|-------------|
| `Complete(AgentToolResult)` | The tool ran |
| `InputRequired(PendingToolCall)` | The server paused the call |

### State transitions of one tool call

```text
call ──► Complete ──────────────────────────────► result
  │
  └──► InputRequired ──┬─ handler ─► Accept ─► resume ─► (Complete | InputRequired, ≤ 10 rounds)
                       │           ─► Decline/Cancel ─► resume(decline) ─► ElicitationDeclined
                       │           ─► Err ─► ToolCallFailed
                       ├─ no handler ─► McpError::InputRequired { pending } ─► host stores ─► resume_tool_call
                       └─ non-form request ─► UnsupportedInputRequest
cancellation at any point ─► existing cancelled result
```

## Changed types

### McpServerConfig (`mcp/src/config.rs`, already `#[non_exhaustive]`)

| New field | Type | Default | Description |
|-----------|------|---------|-------------|
| `form_elicitation` | `bool` | `false` | Declare form elicitation support to this server |
| `protocol` | `McpProtocol` | `Legacy` | Lifecycle used to connect |
| `client_name` | `Option<String>` | `None` → `swink-agent-mcp` | Client name sent to the server |
| `client_version` | `Option<String>` | `None` → crate version | Client version sent to the server |

All with `#[serde(default)]` and a `with_*` builder, like the existing fields.

### McpProtocol (enum, new, `Serialize + Deserialize`, `Default`, `Copy`)

| Variant | Description |
|---------|-------------|
| `Legacy` (default) | `initialize` handshake, as today |
| `Stateless` | `server/discover`, per-request metadata, `2026-07-28` |
| `Auto` | Probe stateless, fall back to `Legacy` |

### McpError (`mcp/src/error.rs`, already `#[non_exhaustive]`)

| New variant | Fields | When |
|-------------|--------|------|
| `InputRequired` | `pending: Box<PendingToolCall>` | The server paused the call and no handler is set |
| `ElicitationDeclined` | `server`, `tool` | The host answered `Decline` or `Cancel` |
| `PolicyBlocked` | `server`, `tool`, `message` | The server's result metadata names `AdminPolicyBlock` |
| `MissingClientCapability` | `server`, `tool`, `message` | JSON-RPC error `-32021` |
| `UnsupportedInputRequest` | `server`, `tool`, `kind` | The server asked for a URL, sampling or roots |
| `InputRoundsExceeded` | `server`, `tool`, `max_rounds` | More than 10 input rounds |

New method: `http_failure(&self) -> Option<HttpFailure>`.

### HttpFailure (struct, new, `Debug + Clone + PartialEq`, `#[non_exhaustive]`)

| Field | Type | Description |
|-------|------|-------------|
| `status` | `u16` | 429, 5xx, 401 or 403 |
| `retry_after` | `Option<String>` | Raw `Retry-After` value (429/5xx) |
| `www_authenticate` | `Option<String>` | Raw `WWW-Authenticate` value (401/403) |

### AgentToolResult from an MCP result (`mcp/src/convert.rs`)

| Server result | `content` | `details` |
|---------------|-----------|-----------|
| content only | blocks, as today | `Null`, as today |
| content + `structuredContent` | blocks | `{"structured_content": …}` |
| `structuredContent`, no content | one text block with the JSON | `{"structured_content": …}` |
| `_meta` present | unchanged | adds `"meta": …` |

### Event

`AgentEvent::Custom(Emission { name: "mcp_input_required", payload })`, where `payload` is the `PendingToolCall` as JSON. Emitted by `McpTool` on the connection's existing event channel.
