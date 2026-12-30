# Feature Specification: Prompt Caching for Conversation History

**Feature Branch**: `047-history-prompt-caching`
**Created**: 2026-12-27
**Status**: Draft
**Input**: Issue #1492, from SuperSwink-Core (an always-on agent). With swink-agent 0.17.0 only the tool definitions and the system prompt can be cached at the provider. Conversation history is billed in full on every model call, including each step of a tool loop. Five things are wanted: (1) a cache point on conversation history for Anthropic, and the framework's cache annotations reaching the wire; (2) a placement for the dynamic system prompt that does not break the cached prefix; (3) a cache lifetime option; (4) caching support on Google, and a stable cache routing key for OpenAI Responses and Codex; (5) a sliding window that drops history in chunks so the prefix stays stable between drops.

**Relationship to spec 006 (context management)**: This spec completes spec 006 User Story 5 (explicit context caching) and corrects User Story 6 (static and dynamic instruction split). Spec 006 defined the cache annotations and their lifecycle in the core crate and marked the work complete, but no adapter was ever required to read them, so they have no effect on any request. Spec 006 also placed the dynamic prompt "immediately after" the system prompt, which is ahead of all history and therefore breaks history caching. Where this spec and spec 006 disagree, this spec wins. It supersedes spec 006 FR-013 (adapters translate the write/read annotations), FR-016 (the cached prefix is never compacted), FR-019 (cache-miss retry) and User Story 6 scenarios 1 and 3 (the dynamic prompt sits right after the system prompt and does not invalidate the cache).

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Conversation History Is Cached on Anthropic (Priority: P1)

A developer runs a long-lived agent on a Claude model with caching turned on. On each model call, everything the provider has already seen in this conversation (tools, system prompt and all earlier messages) is read from the provider's cache, and only the new content is billed at the full input rate. This holds between user turns and between the steps of a single tool loop.

**Why this priority**: This is the cost problem the issue reports. An always-on agent resends its whole history on every call. Without a cache point on history, the cost of each call grows with the length of the conversation.

**Independent Test**: Run a three-turn conversation with a tool call in the second turn against a recorded Anthropic endpoint with caching on. Inspect each request: a cache point sits on the last message that is stored in the conversation history, and the bytes before that point are identical to the bytes the previous request sent. Against the live API, the second and later calls report cache-read tokens covering the earlier history.

**Acceptance Scenarios**:

1. **Given** caching is on and the conversation has earlier messages, **When** a request is sent to Anthropic, **Then** the request carries a cache point at the end of the last message that is stored in the conversation history.
2. **Given** a tool loop of several model calls in one turn, **When** each call is sent, **Then** the cache point moves forward to cover the tool calls and tool results added by the previous step.
3. **Given** caching is on, **When** a request is sent, **Then** the existing cache points on the tool definitions and the system prompt are still present, and the request never carries more cache points than the provider allows.
4. **Given** caching is off (the default), **When** a request is sent, **Then** the request body is byte-identical to what 0.17.0 sends.
5. **Given** content that is sent on this call only and is not stored in history (the dynamic system prompt), **When** the cache point is placed, **Then** it is placed before that content, never on it or after it.
6. **Given** a single model call adds more history than the provider's cache lookup can bridge from the newest cache point, **When** the request is built, **Then** it also carries a cache point where the previous call's cache point was, so the earlier history is still read from cache.

---

### User Story 2 - The Dynamic System Prompt Does Not Break the Cached Prefix (Priority: P1)

A developer supplies a dynamic system prompt (current time, user state) that changes on every call. They choose a placement that puts it after all stored history. The text still reaches the model on every call, and the history before it stays byte-identical from one call to the next, so provider caching (explicit cache points on Anthropic, automatic prefix caching on OpenAI and Google) keeps working.

**Why this priority**: Today the dynamic prompt is inserted ahead of all history. Any change to it changes the request from the first message on, which defeats history caching on every provider. User Story 1 gives no benefit to an agent that uses a dynamic prompt until this is fixed.

**Independent Test**: Configure a dynamic prompt that returns a different string on each call, choose the end placement, and run two turns. Compare the two message lists handed to the provider: the first is a strict prefix of the second up to the first one's dynamic message.

**Acceptance Scenarios**:

1. **Given** the end placement and a dynamic prompt, **When** messages are built for a call, **Then** the dynamic text is the last content of the request, after every stored message.
2. **Given** the end placement, **When** two consecutive calls are compared, **Then** every stored message appears at the same position with the same content in both, whatever the dynamic text was.
3. **Given** no placement is chosen, **When** messages are built, **Then** the dynamic prompt is placed at the start of the messages, as in 0.17.0.
4. **Given** the end placement and a call whose last stored message is a tool result, **When** the request is converted for each supported provider, **Then** the provider accepts it: the adapter merges or separates the adjacent user-role content as that provider requires.
5. **Given** the dynamic prompt returns an empty string, **When** messages are built, **Then** no dynamic message is added (unchanged from today).
6. **Given** the dynamic message, **When** the turn ends, **Then** it is not stored in the conversation history (unchanged from today).

---

### User Story 3 - Choose How Long the Cache Lives (Priority: P2)

A developer whose agent often waits more than five minutes between turns asks for the provider's longer cache lifetime. Requests then carry that lifetime on every cache point, and the usage reported back still accounts for cache writes.

**Why this priority**: With the default five-minute lifetime, an always-on agent that is idle for six minutes pays a full cache write for the whole history on its next turn. The longer lifetime costs more per write and is only worth it for this usage pattern, so it must be a choice.

**Independent Test**: Turn caching on with the extended lifetime, send a request to a recorded Anthropic endpoint, and verify that every cache point in the request carries the one-hour lifetime. With the lifetime left unset, verify that no lifetime field is sent.

**Acceptance Scenarios**:

1. **Given** caching is on and the extended lifetime is chosen, **When** a request is sent to Anthropic, **Then** every cache point in the request carries the provider's one-hour lifetime.
2. **Given** caching is on and no lifetime is chosen, **When** a request is sent, **Then** no lifetime is sent and the provider's default applies.
3. **Given** the extended lifetime is chosen and the provider has no such setting, **When** a request is sent, **Then** the setting is ignored and the request is otherwise unchanged.
4. **Given** caching is off, **When** a lifetime is chosen, **Then** it has no effect.

---

### User Story 4 - The Sliding Window Keeps the Prefix Stable Between Drops (Priority: P2)

A developer runs a conversation long enough to fill the context budget. Instead of removing a little history on every turn, the sliding window removes a larger chunk at once and then leaves the history alone for many turns. Between drops the stored history only grows at the end, so the cached prefix stays valid.

**Why this priority**: Once the budget is full, today's window removes the oldest unanchored messages on every turn. Each removal shifts every later message, so the request differs from the second message on and nothing after the anchor can be read from cache. A long conversation is exactly where caching matters most.

**Independent Test**: Configure a window with a budget and a lower target, feed it a growing conversation, and count the calls on which messages are removed. With the target at half the budget, removal happens on a small fraction of calls, and on every other call the earlier message list is a prefix of the later one.

**Acceptance Scenarios**:

1. **Given** a window configured with a lower target, **When** the history exceeds the budget, **Then** the window removes messages until the history is at or below the target.
2. **Given** the history is between the target and the budget, **When** the window runs, **Then** it removes nothing.
3. **Given** no lower target is configured, **When** the window runs, **Then** it removes the minimum needed to fit the budget, as in 0.17.0.
4. **Given** a chunked drop, **When** messages are removed, **Then** the anchor messages are kept and tool calls stay paired with their results, as today.
5. **Given** an overflow signal from the provider, **When** the window runs with its overflow budget, **Then** it compacts to the overflow budget as today.

---

### User Story 5 - Caching Works and Is Visible on Google, OpenAI Responses and Codex (Priority: P3)

A developer running the same agent on Gemini, on the OpenAI Responses API or on Codex gets the provider's own caching: the request prefix stays stable (User Stories 2 and 4), a stable routing key is sent where the provider uses one, and the tokens read from cache are reported in usage so the saving can be measured.

**Why this priority**: These providers cache request prefixes automatically, so most of the benefit comes from User Stories 2 and 4. What is missing is small: the routing key, and on Google the cache figures in usage. The documentation for the caching option also promises Google support that does not exist.

**Independent Test**: With a session identifier set, send two requests through the Responses adapter and through the Codex adapter and verify that both requests of each pair carry the same routing key. Feed the Gemini adapter a recorded response whose usage reports cached tokens and verify that the usage record carries them.

**Acceptance Scenarios**:

1. **Given** a session identifier on the stream options, **When** a request is sent through the OpenAI Responses adapter, **Then** the request carries that identifier as the provider's cache routing key.
2. **Given** a session identifier on the stream options, **When** requests are sent through the Codex adapter, **Then** every request carries that identifier as its session identifier instead of a fresh one.
3. **Given** no session identifier, **When** requests are sent through either adapter, **Then** they are unchanged from 0.17.0 (no routing key on Responses; a fresh session identifier per request on Codex).
4. **Given** a Gemini response whose usage reports tokens read from cache, **When** the adapter builds the usage record, **Then** the cache-read count is set and the total is unchanged.
5. **Given** caching is on for a Gemini model, **When** a request is sent, **Then** no explicit cache resource is created and no cache field is added to the request; the provider's automatic caching applies.
6. **Given** the host sets the provider's cache routing key itself through the pass-through serving options, **When** a session identifier is also set, **Then** the host's explicit value wins.

---

### Edge Cases

- What happens when the history is shorter than the provider's minimum cacheable length — the cache point is still sent; the provider does not cache and reports zero cache-write tokens. No error, no retry.
- What happens when the provider's cache has expired — the provider writes a new entry and reports cache-write tokens. Anthropic does not return an error for a missed cache, so no retry happens.
- What happens when the tool list or the system prompt changes between calls — the provider's cache for everything after the change is lost for that call. The framework does not detect or prevent this; it is the host's responsibility to keep them stable.
- What happens when a context transformer or the sliding window removes or rewrites earlier messages — the cached prefix ends at the first changed message. The next call writes a new entry. This is correct and expected; User Story 4 makes it rare.
- What happens when the dynamic prompt is at the end and the last stored message is an assistant message (a continued turn) — the dynamic message follows it as a user-role message; this is a normal user turn for every provider.
- What happens when the last stored message cannot carry a cache point (for example an assistant message that ends in a thinking block, or an empty message) — the cache point goes on the nearest earlier content that can carry one.
- What happens when a request already has the maximum number of cache points — the request is built so that the total never exceeds the provider's limit. The tool point, the system point and the newest history point are kept; the previous history point is the one left out.
- What happens when a provider that requires strict user/assistant alternation receives a user-role dynamic message after a tool result — the adapter applies the same normalization it already applies to a user message after a tool result.
- What happens with a custom context transformer instead of the built-in sliding window — the cache point placement is unaffected; chunked dropping is a property of the built-in window only.
- What happens on Amazon Bedrock — the Bedrock adapter does not cache today and is out of scope; requests through it are unchanged.

## Clarifications

### Session 2026-12-27

- Q: Two caching controls exist, `CacheStrategy` (works) and `CacheConfig` (no adapter reads it). Which remains? → A: `CacheStrategy` only. `CacheConfig`, its write/read lifecycle, the compaction pin and the cache-miss retry are deprecated, not removed.
- Q: Should `CacheStrategy::Auto` cache conversation history on Anthropic, or should that be a new strategy value? → A: `Auto` includes history.
- Q: Which dynamic system prompt placement is the default? → A: Start stays the default; end is opt-in.
- Q: Should the sliding window's chunked drop be the default? → A: No. Opt-in.

## Requirements *(mandatory)*

### Functional Requirements

**History cache point (User Story 1)**

- **FR-001**: When caching is on, a request to Anthropic MUST carry a cache point at the end of the last message that is stored in the conversation history, in addition to the existing cache points on the tool definitions and the system prompt.
- **FR-002**: The cache point MUST NOT be placed on or after content that is sent for the current call only (the dynamic system prompt). The core crate, which knows which messages are stored, MUST identify the boundary; the adapter MUST translate it to the wire. The existing per-message cache annotation is the channel for this. While a dynamic system prompt is set with the `Start` placement, all history follows it, so no history cache point is placed; tools and system prompt are still cached. Without a dynamic prompt, or with the `End` placement, history points apply.
- **FR-003**: The number of cache points in one request MUST NOT exceed the provider's limit (four on Anthropic): one on the tool definitions, one on the system prompt and at most two on history.
- **FR-004**: So that the earlier entry is found even when one call adds more history than the provider's cache lookup window can bridge (twenty positions on Anthropic), the request MUST also carry a cache point where the previous call's history cache point was: on the stored message just before the last assistant message. This second point is always sent when such a message exists; it adds no cost.
- **FR-005**: When caching is off, every request MUST be byte-identical to what 0.17.0 sends. Caching is off by default.
- **FR-006**: The caching strategy on the stream options MUST be the only switch for provider-side caching. When it is on, the core derives the history boundary itself; the host sets nothing else. `CacheConfig` and everything that exists only to serve it MUST be marked deprecated with a note naming the replacement, and MUST keep working unchanged for this release: the write/read lifecycle (`CacheState`, the `Read` annotation), the `CacheAction` event, the compaction pin on the sliding window, the `CacheMiss` error and its retry, and the serializable `CacheConfigData`. Nothing is removed in this release. When a `CacheConfig` is set, the hints it writes reach the `StreamFn` and the policies untouched and the core does not add history boundary marks, whatever the caching strategy.
- **FR-007**: The existing `Auto` strategy MUST include history caching on Anthropic. No new strategy value is added. A host that uses `Auto` today gets history cache points on upgrade.

**Dynamic system prompt placement (User Story 2)**

- **FR-008**: A host MUST be able to choose where the dynamic system prompt is placed: at the start of the messages or at the end, after every stored message. The start placement MUST be the default, so requests of existing users are unchanged. The end placement is opt-in and is the one to use with caching.
- **FR-009**: With the end placement, the message list of one call MUST be a prefix of the message list of the next call up to the dynamic message, as long as no transformer removed history in between.
- **FR-010**: Every adapter MUST produce a request its provider accepts when the dynamic message follows a tool result, a user message or an assistant message, and when it precedes a user message (start placement). Each adapter MUST have a test for these cases. Providers without coverage today: Mistral, Gemini, the local llama.cpp templates, Ollama and Bedrock.
- **FR-011**: The dynamic message MUST NOT be stored in history and MUST NOT carry a cache point (unchanged).

**Cache lifetime (User Story 3)**

- **FR-012**: A host MUST be able to choose between the provider's default cache lifetime and its extended lifetime. The choice is two-valued; arbitrary durations are not offered because no supported provider accepts them.
- **FR-013**: On Anthropic the extended lifetime MUST be sent as the one-hour lifetime on every cache point of the request, so that no longer-lived point follows a shorter-lived one. A history point whose annotation asks for less than one hour is sent with the default lifetime; the core always asks for the lifetime of the stream options.
- **FR-014**: With the default lifetime, no lifetime field MUST be sent. Adapters whose provider has no lifetime setting MUST ignore the choice.

**Other providers (User Story 5)**

- **FR-015**: When the stream options carry a session identifier, the OpenAI Responses adapter MUST send it as the provider's cache routing key, unless the host set that key itself through the pass-through serving options.
- **FR-016**: When the stream options carry a session identifier, the Codex adapter MUST send it as the request's session identifier. Without one it MUST keep sending a fresh identifier per request.
- **FR-017**: The Gemini adapter MUST report the tokens the provider read from cache in the usage record.
- **FR-018**: Caching on Gemini MUST rely on the provider's automatic caching. The framework MUST NOT create, refresh or delete provider-side cache resources. The description of the caching option MUST say this instead of promising Google-specific behavior.
- **FR-019**: Adapters for providers with no host-controlled caching (Mistral, xAI, Ollama, Azure, Bedrock, the proxy, local models) MUST ignore the caching strategy, the lifetime and the per-message annotation, as today. The proxy forwards core messages as they are, so under the `Auto` strategy it removes the annotation from the messages it sends; with the strategy off its body is unchanged.

**Sliding window (User Story 4)**

- **FR-020**: The built-in sliding window MUST support a lower target: when the history exceeds the budget, messages are removed until it is at or below the target, and nothing is removed while the history is between the target and the budget. The target is opt-in. Without one, and in the default agent, the window behaves as in 0.17.0. A pass in which the anchor messages and the newest message do not fit in the target compacts to the budget instead, so the target never removes a newer turn than the budget alone would.
- **FR-021**: A chunked drop MUST keep the anchor messages and MUST keep tool calls together with their results, as the window does today. The compaction report MUST describe the chunk that was removed.
- **FR-022**: The overflow budget MUST keep its meaning: after an overflow signal the window compacts to the overflow budget.
- **FR-023**: Turning caching on through the caching strategy MUST NOT stop the sliding window from removing history that is over budget. The rule in spec 006 FR-016 that the cached prefix is never compacted is withdrawn; it remains in effect only for hosts that still set the deprecated `CacheConfig`.

**Observability**

- **FR-024**: Cache-read and cache-write token counts reported by Anthropic, OpenAI Responses and Gemini MUST be present in the usage record of each assistant message, so a host can compute the share of input served from cache.

### Key Entities

- **Caching strategy**: The host's switch for provider-side caching on the stream options. Off by default.
- **Cache lifetime**: A two-valued choice (provider default, extended) that accompanies the caching strategy.
- **History cache boundary**: The last stored message of the request. Identified by the core, carried on the message as the existing cache annotation, translated by the adapter into a provider cache point.
- **Dynamic system prompt placement**: Where the per-call dynamic text is put in the message list: start or end.
- **Session identifier**: The existing optional identifier on the stream options, used as the cache routing key where a provider has one.
- **Sliding window target**: The token level the built-in window compacts down to when the budget is exceeded.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: In a ten-turn conversation on Anthropic with caching on and no history removed, from the second model call on at least 90% of the input tokens of each call are reported as read from cache.
- **SC-002**: In a single turn with five tool-loop steps on Anthropic, each step after the first reports as cache-read at least the input tokens of the previous step.
- **SC-003**: With a dynamic prompt that changes on every call and the end placement, SC-001 still holds.
- **SC-004**: With caching off and no new option set, the request bodies of every adapter are byte-identical to those of 0.17.0 for the existing adapter test fixtures.
- **SC-005**: With a sliding window whose target is half its budget, a conversation that grows by a fixed amount per turn has history removed on fewer than one call in ten once the budget is first reached.
- **SC-006**: Every adapter has a passing test for a dynamic message after a tool result and before a user message.
- **SC-007**: Two consecutive requests through the Responses adapter and through the Codex adapter with a session identifier set carry the same key.

## Assumptions

- Provider behavior is taken from the providers' documentation as read on 2026-12-27 and recorded in `research.md`. Nothing in this spec has been measured against a live provider yet; the success criteria that need a live provider (SC-001 to SC-003) are verified with live tests that are skipped without credentials.
- The effect of the Codex session identifier on caching is not documented publicly. FR-016 is specified because the issue asks for it and because a stable identifier is harmless; no saving is promised.
- The Anthropic adapter talks to the Claude API. Top-level automatic caching is rejected on one Amazon Bedrock endpoint, which is a reason this spec uses explicit cache points; the Bedrock adapter itself is out of scope.
- Hosts keep their tool list and system prompt stable between calls. The framework does not check this.
- The cache lifetime for OpenAI models (retention settings that differ by model generation) is out of scope. A host can set those fields today through the pass-through serving options.
- Explicit cache resources on Gemini are out of scope: the current Gemini models support automatic caching only.
- Reporting cache-read tokens for OpenAI-compatible chat completions adapters is out of scope.
