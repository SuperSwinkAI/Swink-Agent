# Quickstart: MCP Form Elicitation and Stateless Tool Calls

API as specified in [contracts/public-api.md](./contracts/public-api.md).

## Configure a Google Workspace server

```rust
use std::collections::HashMap;
use swink_agent_mcp::{McpProtocol, McpServerConfig, McpTransport, SseBearerAuth};

let config = McpServerConfig::new(
    "gmail",
    McpTransport::StreamableHttp {
        url: "https://gmailmcp.googleapis.com/mcp/v1".into(),
        bearer_token: None,
        bearer_auth: Some(bearer_auth),
        headers: HashMap::from([("Accept-Language".into(), "en-US".into())]),
    },
)
.with_protocol(McpProtocol::Stateless)
.with_form_elicitation(true)
.with_client_info("My Agent", "1.0.0");
```

Same in a configuration file:

```json
{
  "name": "gmail",
  "transport": { "...": "..." },
  "protocol": "stateless",
  "form_elicitation": true,
  "client_name": "My Agent",
  "client_version": "1.0.0"
}
```

## Answer in the moment (interactive host)

```rust
use std::{future::Future, pin::Pin, sync::Arc};
use swink_agent_mcp::{ElicitationHandler, ElicitationRequest, ElicitationResponse, McpManager};
use tokio_util::sync::CancellationToken;

struct AskUser;

impl ElicitationHandler for AskUser {
    fn elicit(
        &self,
        request: ElicitationRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ElicitationResponse, String>> + Send + '_>> {
        Box::pin(async move {
            let field = &request.fields[0];
            tokio::select! {
                choice = show_dialog(&request.message, field) => Ok(match choice {
                    Some(value) => ElicitationResponse::Accept(
                        [(field.name.clone(), value.into())].into_iter().collect(),
                    ),
                    None => ElicitationResponse::Decline,
                }),
                () = cancel.cancelled() => Ok(ElicitationResponse::Cancel),
            }
        })
    }
}

let mut mcp = McpManager::new(vec![config])
    .with_credential_resolver(resolver)
    .with_elicitation_handler(Arc::new(AskUser));
mcp.connect_all().await?;
```

Show every choice in `field.choices` with its `label`, in order. Do not hardcode values.

## Answer later (always-on host)

Enable `form_elicitation` on a server that uses the stateless protocol, and set no handler. The pending call is also in the error result's `details["pending_tool_call"]`. Listen for the event:

```rust
use swink_agent::AgentEvent;
use swink_agent_mcp::PendingToolCall;

if let AgentEvent::Custom(emission) = &event
    && emission.name == "mcp_input_required"
{
    let pending: PendingToolCall = serde_json::from_value(emission.payload.clone())?;
    store.save(&pending)?;
    notify_person(&pending.requests[0]);
}
```

The model receives an error tool result saying the action waits for a person. When the person answers, possibly after a restart:

```rust
use std::collections::HashMap;
use swink_agent_mcp::{ElicitationResponse, ToolCallOutcome};

let pending = store.load(id)?;
let key = pending.requests[0].key.clone();
let field = pending.requests[0].fields[0].name.clone();
let answer = ElicitationResponse::Accept([(field, "ALLOW_ONCE".into())].into_iter().collect());

match mcp.resume_tool_call(&pending, HashMap::from([(key, answer)])).await? {
    ToolCallOutcome::Complete(result) => report_to_agent(result),
    ToolCallOutcome::InputRequired(next) => store.save(&next)?,
    _ => {}
}
```

The arguments are inside `pending` and are sent unchanged.

`ToolCallOutcome` is `#[non_exhaustive]`, so a `match` on it needs a wildcard arm.

## Tell failures apart

```rust
use swink_agent_mcp::McpError;

match connection.call_tool("send_message", args).await {
    Ok(result) => { /* ... */ }
    Err(McpError::InputRequired { pending }) => { /* store and ask */ }
    Err(McpError::ElicitationDeclined { .. }) => { /* the person said no */ }
    Err(McpError::PolicyBlocked { message, .. }) => { /* administrator policy */ }
    Err(McpError::MissingClientCapability { .. }) => { /* enable form_elicitation */ }
    Err(error) => match error.http_failure() {
        Some(failure) if failure.status == 429 => { /* wait failure.retry_after */ }
        Some(failure) if failure.status == 401 => { /* refresh token; see failure.www_authenticate */ }
        Some(failure) if failure.status == 403 => { /* scopes in failure.www_authenticate */ }
        _ => { /* transport or protocol failure */ }
    },
}
```

## Read structured results

```rust
let result = connection.call_tool("get_user_profile", serde_json::json!({})).await?;
let profile = &result.details["structured_content"];
```

## Validate

```sh
cargo test -p swink-agent-mcp
cargo clippy -p swink-agent-mcp --all-targets -- -D warnings
```
