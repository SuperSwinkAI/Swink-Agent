# Feature Specification: MCP Form Elicitation and Stateless Tool Calls

**Feature Branch**: `046-mcp-form-elicitation`
**Created**: 2026-12-27
**Status**: Draft
**Input**: Issue #1487 and its comment of 2026-12-24 from SuperSwink-Core. `swink-agent-mcp` must let a host answer a server's request for human input during a tool call (MCP form elicitation), including answering much later, and must stop losing information a host needs: the structured part of a tool result, and the failure class of a rejected HTTP request. It must also be able to talk to servers that only speak the stateless `2026-07-28` protocol. Google's Workspace MCP servers need all of this, and Google requires AI agents to use those servers from 2027-02-01. Extends spec 038 (MCP integration); nothing in 038 is withdrawn.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - A Person Approves a Tool Call (Priority: P1)

A host developer connects an agent to an MCP server that protects some actions with a human approval. When the agent calls such a tool, the server does not run it. It answers that input is required and sends a form: a message describing the action, a question, and the choices on offer. The library hands that form to a handler the host supplied. The host shows it to a person, the person picks a choice, and the library sends the same tool call again with the person's answer. The server then runs the tool and the agent receives the result as it would from any tool.

**Why this priority**: Without this, the server blocks every protected action. For Google Workspace that covers sending mail, replying, forwarding, Chat messages and Calendar deletes. This is the reason the issue exists.

**Independent Test**: Run an in-process test server that answers the first call to a tool with an input-required result carrying a form with two choices, and answers the retry with a normal result. Connect with a handler that picks the first choice. Call the tool and verify the handler received the message and both choices, the retry carried the same tool name and arguments plus the server's state value unchanged, and the caller got the final result.

**Acceptance Scenarios**:

1. **Given** a manager with a host handler, or a server for which the host enabled form elicitation, **When** the connection is established, **Then** the client declares that it supports form elicitation.
2. **Given** no handler and a server for which the host did not enable it, **When** the connection is established, **Then** the client does not declare form elicitation support and behaves as it does today.
3. **Given** a tool call that the server answers with an input-required result, **When** the handler returns a choice, **Then** the same tool call is sent again with identical arguments, the server's state value unchanged, and the person's answer, and the final result is returned to the caller.
4. **Given** a form with several choices and display labels, **When** the handler is invoked, **Then** it receives the server's message text, the question, every choice value and its label, in the order the server sent them.
5. **Given** a server that asks for input again after a retry, **When** the second form arrives, **Then** the handler is invoked again, up to a bounded number of rounds, after which the call fails with an error that says the limit was reached.
6. **Given** any tool call, **When** the server asks for input, **Then** the library never chooses an answer by itself.

---

### User Story 2 - The Person Takes a Long Time, or Says No (Priority: P1)

A person is deciding, so the handler may not return for minutes. The tool call must wait for them and must not be cut off by a time limit meant for server responses. The agent's cancellation must still stop the wait at once. If the person declines, or the server refuses the action because of an administrator policy, the host must be able to tell those two outcomes apart from each other and from a network failure.

**Why this priority**: A wait that times out, or a refusal reported as a transport error, makes the feature unusable in practice: the host would retry a call the person refused, or report an outage when a policy blocked the action.

**Independent Test**: With the test server from Story 1, use a handler that waits on a signal. Verify the call is still pending after any configured response time limit has passed, that cancelling the agent's token ends the call promptly, and that a handler returning "decline" yields a decline error, while a server result marked as a policy block yields a policy-block error.

**Acceptance Scenarios**:

1. **Given** a handler that has not yet returned, **When** time passes beyond any time limit that applies to server responses, **Then** the tool call is still waiting.
2. **Given** a handler that has not yet returned, **When** the tool call is cancelled, **Then** the wait ends promptly, the handler is told it was cancelled, and the caller gets a cancellation result.
3. **Given** a handler that returns a decline, **When** the call finishes, **Then** the caller gets an error that identifies a decline by the person.
4. **Given** a server that refuses the action because of a policy, **When** the call finishes, **Then** the caller gets an error that identifies a policy block, different from a decline.
5. **Given** a server that needs input and a client that did not declare support, **When** the server rejects the call for the missing capability, **Then** the caller gets an error that identifies the missing capability, not a generic failure.
6. **Given** a decline or a policy block, **When** the result reaches the model as a tool result, **Then** it is an error result whose text says what happened, so the model does not retry blindly.

---

### User Story 3 - The Host Answers Later (Priority: P1)

An always-on agent has no person watching. When a tool call needs approval, the host stores the pending request, tells the person through another channel, and ends the turn. Hours or days later the person answers. The host then resumes the call with the stored request and the answer, possibly after a restart of the host process.

**Why this priority**: SuperSwink-Core is an always-on agent. Google keeps a pending confirmation for 7 days and expects exactly this pattern from agents without a live user interface.

**Independent Test**: With the test server from Story 1, make a tool call in the mode that returns pending input to the caller. Verify the caller receives the form and a pending request that can be serialized. Deserialize it in a fresh connection, resume with an answer, and verify the retry carries the original tool name, the original arguments byte for byte, and the server's state value unchanged.

**Acceptance Scenarios**:

1. **Given** a tool call that needs input, **When** the host has chosen to answer later, **Then** the caller receives the form and a pending request, and no answer is sent to the server.
2. **Given** a pending request, **When** the host stores it and loads it again later, including in a new process, **Then** it can resume the call.
3. **Given** a resumed call, **When** it is sent, **Then** the tool name and arguments are the ones of the original call and the server's state value is unchanged.
4. **Given** a pending request the server no longer accepts (expired, or bound to different arguments), **When** the host resumes it, **Then** the outcome is either a new form or an error that says the pending request is no longer valid, and the host can start the call again.
5. **Given** a tool call made by the agent loop that ends as pending, **When** the tool result is returned to the model, **Then** it is an error result that says the action is waiting for a person, and the host receives an event carrying the pending request.
6. **Given** form elicitation enabled and no handler, **When** a tool call needs input, **Then** the call ends as pending; the turn is not blocked.

---

### User Story 4 - Structured Results Are Kept (Priority: P2)

Some tools return their answer as structured data and not as text. Today that part of the result is thrown away. A host calling such a tool must receive the structured data.

**Why this priority**: Google's People `get_user_profile` returns the identity only in the structured part. It is a smaller change than the stories above and does not block them.

**Independent Test**: A test server returns a result with structured data and one text block. Verify the caller receives both. A second tool returns structured data and no text; verify the caller receives the data and the model still receives a usable result.

**Acceptance Scenarios**:

1. **Given** a tool result with structured data, **When** it is converted for the caller, **Then** the structured data is present and unchanged.
2. **Given** a tool result with structured data and no content blocks, **When** it is given to the model, **Then** the model receives the data in a readable form and not an empty result.
3. **Given** a tool result without structured data, **When** it is converted, **Then** the outcome is the same as today.

---

### User Story 5 - The Host Can Classify a Rejected Request (Priority: P2)

When the server rejects a request at the HTTP level, the host needs the class of failure to act: wait and retry when throttled, refresh the token when it is invalid, ask for more access when the scope is insufficient. Today the host gets only a sentence of text.

**Why this priority**: Core cannot tell "token expired" from "scope missing" from "slow down" without parsing error text, which breaks whenever wording changes.

**Independent Test**: A test HTTP server answers a tool call with 429 and a `Retry-After` header, then 401 and a `WWW-Authenticate` header, then 403 with the scopes needed. Verify each error exposes the status, the retry hint or the challenge, as data.

**Acceptance Scenarios**:

1. **Given** a throttled response (429) or a server error (5xx), **When** the call fails, **Then** the error exposes the HTTP status and the `Retry-After` value if the server sent one.
2. **Given** a 401 or 403 with a `WWW-Authenticate` header, **When** the call fails, **Then** the error exposes the status and the header value.
3. **Given** a failure that is not one of those HTTP rejections (stdio transport, closed connection, any other 4xx), **When** the call fails, **Then** no HTTP detail is reported and the error text is as today.
4. **Given** any of these errors, **When** it is printed or logged, **Then** it contains no token and no request URL query.

---

### User Story 6 - Connect to a Stateless Server (Priority: P1)

Google's servers have no sessions and no `initialize` handshake. Every request must name the protocol version, the client and the client's capabilities, and must carry headers that repeat the method and tool name. A host developer selects this mode for a server, or lets the library detect it, and everything else works as with any other server.

**Why this priority**: Stories 1 to 3 cannot run against Google without it. Servers send an input-required result only to clients on the `2026-07-28` protocol.

**Independent Test**: A test HTTP server rejects any request without the method header, any tool call without the name header, and any request whose parameters lack the per-request client metadata. Connect in stateless mode, list tools and call one, and verify every request was accepted and no `initialize` request was sent.

**Acceptance Scenarios**:

1. **Given** a server configured as stateless, **When** the client connects, **Then** it sends no `initialize` request and learns about the server through the stateless discovery request.
2. **Given** a stateless connection, **When** any request is sent, **Then** it carries the protocol version, the client's name and version, and the client's capabilities in the request itself.
3. **Given** a stateless connection, **When** a tool is called, **Then** the HTTP request carries headers naming the method and the tool.
4. **Given** a server that speaks only the older protocol, **When** the host uses the default settings, **Then** the connection works as it does today.
5. **Given** a host that sets a preferred language for a server, **When** requests are sent, **Then** the server receives it, so forms come back in that language.

---

### Edge Cases

- The server sends an input request that is not a form (a URL to open, a request for the model to generate text, a request for file roots): the library does not answer it. The call ends with an error that names the unsupported request kind. The handler is not invoked.
- The server sends several input requests in one result: each form is given to the handler under its own key and all answers are sent together. If any is declined, the call ends as a decline.
- The server sends an input-required result with a state value and no requests: the call is retried with the state value, within the round limit.
- A handler is attached to a single connection that was made without declaring support: the server will not ask, so the handler would never run. The library logs a warning when the handler is attached.
- The person declines, in the handler or when resuming a pending call: the decline is sent to the server so it can close the request, and the call ends as a decline whatever the server replies, including if that send fails.
- The server itself reports that the person declined: this is an ordinary tool error. Only the host's own decline produces the decline error.
- The handler fails with an error of its own: the call ends with an error that carries the handler's message. Nothing is sent to the server as an answer.
- The host resumes a pending request on a connection to a different server: the resume is refused before anything is sent.
- The connection drops while a person is deciding: the call ends with the existing disconnected error. A pending request held by the host stays valid for a later connection.
- The server marks a result as an error without a machine-readable reason: it is reported as an ordinary tool error. Decline and policy block are reported only when the server identifies them.
- A stdio server asks for input: handled the same way, provided the server and client agreed on a protocol version that allows it.
- The same arguments are needed for a resume: the library keeps them inside the pending request. The host does not have to supply them again and cannot change them.
- The state value is opaque. The library never reads or changes it. A pending request may contain details of the action and must be treated by the host as sensitive.

## Requirements *(mandatory)*

### Functional Requirements

**Elicitation**

- **FR-001**: The system MUST let a host supply an elicitation handler per MCP server connection, and for a set of servers through the manager.
- **FR-002**: The system MUST declare form elicitation support to a server if, and only if, the host supplied a handler to the manager that connects it, or enabled form elicitation in that server's configuration. With a handler, the handler answers; enabled without a handler, a tool call that needs input ends as pending (FR-010). A handler attached to a single connection that did not declare support MUST produce a warning, not silence. Support is declared only on the stateless protocol: on a connection that can run the handshake (legacy, or auto) it MUST NOT be declared, and a warning MUST be logged, because there a form would be declined without the host (FR-006).
- **FR-003**: When a server answers a tool call with a request for form input, the system MUST give the handler the server's message, the form's fields with their titles, the allowed choice values and their display labels, the tool name and the server name.
- **FR-004**: The handler MUST be able to return one of: an answer with field values, a decline, or a cancellation.
- **FR-005**: After an answer, the system MUST send the same tool call again with the original arguments unchanged, the server's state value unchanged, and the answer, and MUST return the final result to the caller.
- **FR-006**: The system MUST NOT produce an answer to an elicitation by itself under any configuration.
- **FR-007**: Waiting for the handler MUST NOT be limited by any time limit that applies to server responses or to connecting.
- **FR-008**: Waiting for the handler MUST end promptly when the tool call is cancelled, and the handler MUST be able to observe the cancellation.
- **FR-009**: The system MUST limit the number of input rounds for one tool call and fail with a distinct error when the limit is reached.

**Answering later**

- **FR-010**: The system MUST offer a way to make a tool call that returns the server's request for input to the caller without answering it, together with a pending request the caller can keep.
- **FR-011**: A pending request MUST contain everything needed to resume: the server name, the tool name, the original arguments and the server's state value. It MUST be serializable and MUST remain usable after the process restarts.
- **FR-012**: The system MUST offer a way to resume a pending request with an answer. The resumed call MUST use the stored tool name and arguments.
- **FR-013**: The system MUST refuse to resume a pending request on a connection whose server name differs from the one stored.
- **FR-014**: When the agent loop calls an MCP tool and the outcome is pending, the system MUST return an error tool result that tells the model the action is waiting for a person, MUST emit an event carrying the pending request, and MUST NOT block the turn. The error result MUST also carry the pending request in data that is not sent to the model, so a host without an event channel can resume it.

**Errors**

- **FR-015**: The system MUST report a decline by the person, a block by server policy, and a missing client capability as three distinct errors, each different from a transport or protocol failure. A decline is the host's own answer: the error MUST NOT depend on what the server replies to it.
- **FR-016**: The system MUST report an input request of an unsupported kind as a distinct error.
- **FR-017**: For a failure caused by an HTTP 429 or 5xx, the system MUST expose the status and the `Retry-After` value if sent. For a 401 or 403 that carries a `WWW-Authenticate` header, it MUST expose the status and that header's value. Other HTTP failures stay as error text.
- **FR-018**: Errors and their debug output MUST NOT contain bearer tokens or other credentials.

**Results**

- **FR-019**: The system MUST keep the structured data of a tool result and make it available to the caller in the result's details, which are not sent to the model.
- **FR-020**: When a tool result has structured data and no content blocks, the system MUST give the model a readable form of the data.
- **FR-021**: The system MUST make the server's machine-readable metadata on a result available to the caller in the result's details, so a host can read a server-specific error reason.

**Stateless protocol**

- **FR-022**: The system MUST be able to connect to a server over the stateless `2026-07-28` protocol: no `initialize`, discovery through the stateless discovery request, and the protocol version, client name and version, and client capabilities in every request.
- **FR-023**: On a stateless HTTP connection, every request MUST carry the method header, and every tool call MUST carry the tool-name header.
- **FR-024**: The host MUST be able to choose, per server, between the existing handshake, the stateless protocol, and automatic detection. The default MUST be the existing handshake.
- **FR-025**: The host MUST be able to set the client name and version sent to a server. The default stays `swink-agent-mcp` and the crate version.

**Compatibility**

- **FR-026**: With no handler and default settings, behavior and public API MUST stay as in 0.17.0, except that results may now carry structured data.
- **FR-027**: New public signatures MUST use the crate's own types. No type of the underlying MCP library may appear in them, as spec 038's public API contract requires.
- **FR-028**: MCP tool calls MUST keep going through the agent's approval and policy pipeline (spec 038 FR-007). A server's elicitation is in addition to local approval, never in place of it.

### Key Entities

- **Elicitation request**: What the server asks a person. Has a message (Markdown), one or more fields, and for each field a title, the allowed values and their labels. Belongs to one tool call on one server.
- **Elicitation response**: The person's outcome: accepted with values, declined, or cancelled.
- **Elicitation handler**: Supplied by the host. Receives an elicitation request and returns a response. May take arbitrarily long.
- **Pending request**: A tool call the server has paused. Holds the server name, tool name, original arguments and the server's opaque state value. Can be stored and resumed.
- **Tool call outcome**: Either a completed result or a pending request with its elicitation requests.
- **HTTP failure detail**: Status, retry hint and authentication challenge of a rejected request.
- **Protocol mode**: Per server: existing handshake, stateless, or automatic.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: A host can complete a protected tool call end to end (form shown, choice made, tool run) with one handler and no knowledge of the wire protocol.
- **SC-002**: A tool call waiting on a person is still pending after 10 minutes in a test with a paused clock, and ends within 1 second of cancellation.
- **SC-003**: A pending request written to disk and resumed in a new process completes the tool call, with the arguments sent equal to the original ones.
- **SC-004**: In tests, a decline, a policy block, a missing capability, a throttled request, an invalid token and an insufficient scope each produce an error the host can match without reading message text.
- **SC-005**: A tool that returns its answer only as structured data yields that data to the host and a non-empty result to the model.
- **SC-006**: Against a test server that enforces the stateless protocol's headers and per-request metadata, tool listing and tool calls succeed with zero rejected requests.
- **SC-007**: Every test of spec 038 passes without change to its expectations.
- **SC-008**: No test or code path exists in which the library answers an elicitation without the handler.

## Clarifications

### Session 2026-12-27

- Q: When an MCP tool call needs a person's approval and the host has not answered, what does the agent loop do? → A: The model gets an error tool result saying the call waits for a person, and the host gets an event carrying the pending request so it can resume later. The turn is not blocked.
- Q: What is the default protocol mode? → A: The existing (legacy) handshake. Stateless and automatic are opt-in per server.
- Q: Where does `structuredContent` go? → A: `AgentToolResult.details`. It is given to the model as text only when the result has no content blocks.
- Q: When is the capability declared? → A: When the manager has a handler (every server it connects), or when the server's configuration enables it. A handler on a bare connection that did not declare it logs a warning.
- Q: What decides a decline? → A: The host's own answer. A handler or resume `Decline`/`Cancel` yields the decline error directly, independent of the server's reply. Only the policy-block error depends on a server signal (Google's `_meta["google.com/error"]`, known from the guide only).
- Q: `rmcp` keeps no status for 4xx other than 401/403/429. Is that enough? → A: Yes. Expose what `rmcp` keeps; no custom HTTP client. Other 4xx stay as text.

## Assumptions

- The underlying MCP library (`rmcp`, locked at 3.12.1) already implements the wire protocol for input-required results, the stateless lifecycle and its headers. This feature connects those parts to hosts; it does not implement the protocol again. See `research.md`.
- Only form elicitation is in scope. URL elicitation, model sampling and file roots requested by a server are refused with a clear error.
- Google's behavior is taken from Google's published guide and from Core's notes of 2026-12-24. Nothing here has been tested by this project against a live Google server. The parts that rest only on the guide are listed in `research.md`.
- A server identifies a decline or a policy block in machine-readable form only sometimes. Where it does not, the result is an ordinary tool error with the server's text.
- Expiry of a pending request is decided by the server. The library does not track time.
- Storing pending requests, reaching the person, and showing the form are the host's work.
- MCP prompts and resources stay out of scope, as in spec 038.
