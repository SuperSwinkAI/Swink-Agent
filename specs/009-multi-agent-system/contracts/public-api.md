# Public API Contract: Multi-Agent System

**Feature**: 009-multi-agent-system | **Date**: 2026-03-20

## AgentId

```rust
// Construction (crate-internal only)
AgentId::next() -> AgentId          // pub(crate), monotonic atomic counter

// Traits
impl Display for AgentId             // "AgentId(N)"
impl Debug, Clone, Copy, PartialEq, Eq, Hash
```

## AgentRef

```rust
pub type AgentRef = Arc<tokio::sync::Mutex<Agent>>;
```

## AgentRegistry

```rust
// Constructor
AgentRegistry::new() -> AgentRegistry
AgentRegistry::default() -> AgentRegistry

// Registration
registry.register(name, agent) -> AgentRef     // replaces on duplicate name

// Lookup
registry.get(name) -> Option<AgentRef>

// Removal
registry.remove(name) -> Option<AgentRef>

// Inspection
registry.names() -> Vec<String>
registry.len() -> usize
registry.is_empty() -> bool
```

## AgentMailbox / send_to

REMOVED 2026-11-28 (ponytail audit): `AgentMailbox`, `send_to` — unused over-engineering, removed in ponytail audit; no in-repo consumers.

## SubAgent

```rust
// Constructors
SubAgent::new(name, label, description) -> SubAgent
SubAgent::simple(name, label, description, system_prompt, model, stream_fn) -> SubAgent

// Builder methods (all return Self)
.with_schema(schema: Value) -> Self
.with_requires_approval(requires: bool) -> Self
.with_options(factory: impl Fn() -> AgentOptions) -> Self
.with_map_result(f: impl Fn(AgentResult) -> AgentToolResult) -> Self
```

### AgentTool implementation

```rust
fn name() -> &str
fn label() -> &str
fn description() -> &str
fn parameters_schema() -> &Value
fn requires_approval() -> bool
fn execute(tool_call_id, params, cancellation_token, on_update) -> Future<AgentToolResult>
```

Default parameter schema:
```json
{
  "type": "object",
  "properties": {
    "prompt": { "type": "string", "description": "The prompt to send to the sub-agent" }
  },
  "required": ["prompt"]
}
```

## AgentOrchestrator

REMOVED 2026-11-28 (ponytail audit): `AgentOrchestrator`, `OrchestratedHandle`, `AgentRequest`, `SupervisorPolicy`, `DefaultSupervisor`, `SupervisorAction` — unused over-engineering, removed in ponytail audit; no in-repo consumers.

## AgentStatus

| Variant | Description |
|---------|-------------|
| `Running` | Agent task is executing |
| `Completed` | Completed successfully |
| `Failed` | Failed with an error |
| `Cancelled` | Cancelled via token |

## Error Variants Used

| Error | Trigger |
|-------|---------|
| `AgentError::Aborted` | Agent cancelled via CancellationToken |
