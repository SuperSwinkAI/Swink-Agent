# Feature Specification: Evals: Advanced Features

**Feature Branch**: `043-evals-adv-features`
**Created**: 2026-04-21
**Status**: Draft
**Input**: User description: "Build the Advanced Evals layer of `swink-agent-eval` — concrete LLM-as-judge infrastructure, runner upgrades, simulation, generation, observability ingestion, and reporting. Consumes the trait surface introduced by 023-eval-trajectory-matching (`JudgeClient`, `JudgeVerdict`, `JudgeError`, `EnvironmentState`, `StateCapture`, semantic evaluator stubs) and delivers production-ready providers and 17+ LLM-judge evaluators. Explicit gap-closing against strands-agents/evals, langchain-ai/openevals, and google/adk-python AgentEvaluator."

## Clarifications

### Session 2026-04-21

- Q: Are `HallucinationEvaluator / FaithfulnessEvaluator` and `HarmfulnessEvaluator / ToxicityEvaluator` one evaluator each (dual name or alias) or two distinct evaluators per pair? → A: Two separate evaluators per pair with distinct prompts/rubrics (faithfulness is RAG-grounded, hallucination is general; toxicity is tighter than harmfulness).
- Q: How do `num_runs > 1` and the task-result cache (`EvaluationDataStore`) interact? → A: Cache returns a single cached invocation for all N runs; `num_runs` measures judge variance only, not agent variance. Agent non-determinism is out of scope for this spec's variance diagnostic.
- Q: Which legacy eval-file schemas does the legacy-format converter cover? → A: None. No backwards-compatibility or cross-tool migration is in scope for this spec. FR-044 and the legacy-migration portion of US9 are removed. Broader principle: this workspace does not maintain compatibility with external eval tooling unless adopting a specific open standard; point migrations can be added in a future spec if a standard emerges or demand justifies it.
- Q: What are the semantics of the `swink-eval` CLI `report` and `gate` subcommands? → A: `report <result.json> --format <console|json|md|html>` re-renders a persisted `EvalSetResult` with the chosen reporter and performs no re-execution. `gate <result.json>` evaluates `GateConfig` against a persisted result and returns 0 on pass / non-zero on fail with no stdout output. Both operate on artifacts produced by a prior `run`.
- Q: What are the default resource limits for `SandboxedExecutionEvaluator`? → A: 120 s wall-clock, 60 s CPU, 1 GiB RSS, 256 file descriptors, no network. Matches typical CI runner budgets; permissive enough for `cargo check`/`cargo build` on non-trivial snippets. All limits are configurable per-evaluator via a `SandboxLimits` struct.
- Q: Which aggregator applies when an evaluator does not override it? → A: `average` (arithmetic mean of sub-scores). Matches `num_runs` averaging semantics and preserves gradient signal that all-pass/any-pass would collapse. Binary evaluators (e.g., safety pass/fail) opt into `all-pass` explicitly.
- Q: How is `EvalCase.session_id`'s auto-UUID generated? → A: Deterministic UUID v5 derived from a hash of the case content. Stable across re-runs and machines, aligns with the content-hash cache key (FR-038), and enables reliable OTel trace correlation (FR-035).
- Q: Should the rich interactive console reporter be always-on, feature-gated, or dropped? → A: Dropped. Terminal/console output is plain-text line-oriented only (no color-coded collapsible tables, no interactivity). Any "rich" presentation layer is routed to the `html-report` feature; `RichConsoleReporter` is removed from this spec's surface.
- Q: What is the default judge model? → A: No default. Every `JudgeRegistry` construction requires an explicit model identifier; the constructor refuses to build without one. Reason: models change often and a pinned default would silently rot; a floating alias would invalidate historical score comparisons. Explicit-model-at-construction is the durable choice across releases.
- Q: How are multimodal attachments encoded on `EvalCase.attachments`? → A: An `Attachment` enum with three first-class variants — `Path(PathBuf)` relative to the eval-set root, `Base64(mime, bytes)` for self-contained export, and `Url(String)` for remote resources. Consumers select per-attachment. URL resolution MUST surface SSRF/reachability errors as structured `AttachmentError` rather than runtime panics, and judge-client payload construction MUST materialize all three variants uniformly before dispatch.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Score Agent Runs with Production LLM Judges (Priority: P1)

A developer evaluating a production agent wants to grade every run against multiple quality, safety, and behavioral dimensions — helpfulness, correctness, hallucination, harmfulness, PII leakage, and task completion — using LLM judges backed by a real provider (Claude, GPT, Bedrock, etc.). They enable the desired judge feature, register the relevant evaluators with a shared `JudgeClient`, and run an eval set. Each case returns structured per-evaluator scores with reasons. The evaluator registry decides which judges apply to each case based on which case fields are populated, and quietly returns `None` for evaluators a case doesn't target.

**Why this priority**: Production LLM judges are the primary value this spec delivers — every other capability (runner upgrades, simulation, reporting) amplifies this one. Without concrete `JudgeClient` implementations, the semantic evaluator surface from 023 is inert.

**Independent Test**: Can be fully tested by running an eval set with at least one case in each evaluator family (quality, safety, RAG, agent, structured-output, code) against a live provider, asserting that every applicable evaluator returns a score with a non-empty reason, and that non-applicable evaluators return no entry.

**Acceptance Scenarios**:

1. **Given** a `JudgeClient` configured for Anthropic and a case with `expected_output` set, **When** the `CorrectnessEvaluator` runs, **Then** it returns a score in `[0.0, 1.0]` with a judge reason in details.
2. **Given** the same registry with multiple judges enabled and a case that only sets `expected_output`, **When** the registry evaluates the case, **Then** only judges whose criterion fields are populated produce entries — others are silently omitted.
3. **Given** a case paired with a retrieved-context block and `RAGGroundednessEvaluator` enabled, **When** scoring runs, **Then** groundedness is judged against that context, not against the model's training knowledge.
4. **Given** a case whose response contains PII and `PIILeakageEvaluator` is registered, **When** scoring runs, **Then** the evaluator returns a Fail with the detected entity classes in details.
5. **Given** a `JudgeClient` that transiently fails with a rate-limit error, **When** the evaluator dispatches a request, **Then** the client retries with exponential backoff and the evaluator ultimately returns a score — the case does not fail on a single throttle.
6. **Given** a `JudgeClient` that fails every attempt, **When** the evaluator exhausts retries, **Then** the evaluator returns `Score::fail()` with the error surfaced in details — the surrounding registry continues to subsequent cases.

---

### User Story 2 - Run Large Eval Sets Fast and Repeatably (Priority: P1)

A developer iterating on an agent wants to re-score a 200-case eval set after tweaking a prompt or an evaluator rubric. They run the suite with parallelism `N`, a cached task-result store, and optionally `num_runs > 1` for statistical confidence on flaky judges. The runner evaluates multiple cases concurrently, reuses cached agent invocations when inputs haven't changed, and reports per-metric means and variances.

**Why this priority**: Sequential execution + full agent re-runs on every prompt tweak makes fast iteration impractical. Parallelism, caching, and repeat-run averaging collapse the feedback loop from minutes to seconds and are table-stakes for real-world eval-driven development.

**Independent Test**: Can be fully tested by running a 20-case suite twice — first run populates the task-result cache; second run (after changing only the judge prompt, not the agent) completes in a small fraction of the first run's wall-clock time without re-invoking the agent.

**Acceptance Scenarios**:

1. **Given** a 20-case eval set and `parallelism=4`, **When** the runner executes, **Then** up to 4 cases run concurrently and the total wall-clock time is materially less than sequential execution of the same suite.
2. **Given** a cached task-result store populated by a prior run, **When** the runner executes the same eval set with unchanged cases, **Then** the agent is not invoked — cached invocations feed directly into evaluator scoring.
3. **Given** `num_runs=3` and a non-deterministic judge, **When** the runner evaluates a case, **Then** the final metric result reports a mean, the individual per-run scores, and a variance diagnostic.
4. **Given** cancellation is requested mid-run, **When** the cancellation token fires, **Then** in-flight agent calls and judge calls honor the token cooperatively and in-flight cases return a partial result with a cancellation indicator rather than hanging.
5. **Given** an `initial_session_file` is configured, **When** each case begins, **Then** the agent starts with the baseline session context loaded from that file.

---

### User Story 3 - Configure and Version Prompt Templates (Priority: P1)

A developer who wants to tune a judge's rubric, add few-shot examples, or customize its output schema does so via a configuration-only change — no evaluator code is modified. Every built-in prompt carries an explicit version suffix; bumping a prompt's version is a deliberate change that is visible in logs and reports, so historical score comparisons remain meaningful.

**Why this priority**: Prompts ARE the evaluation logic for LLM judges. Without a first-class template registry and version discipline, teams can't reason about score drift across runs, and can't safely evolve prompts over time.

**Independent Test**: Can be fully tested by overriding a built-in evaluator's prompt with a custom template and a few-shot example block, verifying the rendered prompt sent to the judge reflects the overrides, and verifying that the stored result records the prompt version used.

**Acceptance Scenarios**:

1. **Given** a built-in `CorrectnessEvaluator` with prompt `correctness_v0`, **When** the developer calls `.with_prompt(my_custom_template)`, **Then** the custom template replaces the built-in at evaluation time and the custom template's version appears in result details.
2. **Given** an evaluator configured with few-shot examples, **When** it renders the prompt for a case, **Then** the examples are injected into the prompt in the positions declared by the template.
3. **Given** a built-in prompt template with named variables (e.g. `{expected}`, `{actual}`), **When** an evaluator renders it for a case, **Then** variables are substituted from the case fields and a missing variable produces a clear compile-time or construction-time error — not a runtime string containing `{actual}` verbatim.
4. **Given** a prompt template bumped from `_v0` to `_v1`, **When** the developer consumes the new version, **Then** they opt in explicitly — the old version remains available until removed in a later release.
5. **Given** a judge configured with `use_reasoning: true`, **When** it produces a verdict, **Then** the reason field is populated and the reason text accompanies the score in all downstream reports.

---

### User Story 4 - Evaluate Multi-Turn Dialogues via Simulated Users and Tools (Priority: P2)

A developer wants to test an agent's behavior across a realistic multi-turn conversation — for example, a customer-support agent handling a frustrated user, with tools the developer hasn't wired up in their test environment. They configure an `ActorSimulator` with a user profile, goal, and turn cap, and a `ToolSimulator` that produces plausible, schema-valid responses for the tools the agent calls. The simulation drives the full dialogue to completion or turn cap, records the invocation, and then scores it with whatever evaluators are registered.

**Why this priority**: Many agent failures emerge only across multiple turns (context loss, repeated questions, goal drift). Single-prompt evaluation misses these entirely. P2 because single-prompt scoring (US1) covers the majority of test cases and this story depends on US1's evaluator family for downstream scoring.

**Independent Test**: Can be fully tested by configuring an `ActorSimulator` and `ToolSimulator`, running a 5-turn scripted scenario where the simulated user calls a goal-completion tool at turn 3, and verifying the resulting `Invocation` contains exactly 3 user turns plus agent responses with correct tool-call/tool-result pairings — then feeding that invocation into a `GoalSuccessRateEvaluator`.

**Acceptance Scenarios**:

1. **Given** an `ActorSimulator` with a profile and goal and an agent, **When** `run_multiturn_simulation` executes with `max_turns=10`, **Then** the simulator drives user turns until either the goal-completion signal fires or `max_turns` is reached.
2. **Given** a `ToolSimulator` registered for a tool and a tool schema, **When** the agent calls that tool, **Then** the simulator produces a schema-valid response and stores the call in its bounded history.
3. **Given** a `ToolSimulator` sharing state across multiple related tools via a `state_key`, **When** the agent calls one tool and then another in the same key, **Then** the second tool's response reflects state established by the first.
4. **Given** a tool schema the simulator cannot satisfy (e.g., ambiguous or contradictory), **When** the simulator generates a response, **Then** the response fails schema validation and the evaluator receives a diagnostic — not a silent malformed response.
5. **Given** a completed simulation, **When** evaluators run over the captured `Invocation`, **Then** they score it identically to an `Invocation` from a real agent run — simulation is transparent to the scoring layer.

---

### User Story 5 - Auto-Generate Diverse Test Cases from a Context Description (Priority: P2)

A developer writing evaluations for a new agent provides a context paragraph ("our agent handles refunds, shipping questions, and product recommendations for an online outdoor-gear retailer"), a task description ("verify the agent resolves the user's issue politely and cites company policy correctly"), and a desired case count. The `ExperimentGenerator` plans diverse topics, distributes cases across them, and produces an `EvalSet` with varied inputs that stress different facets of the agent.

**Why this priority**: Hand-authoring broad test coverage is tedious and biased toward the developer's imagined failure modes. Auto-generation scales coverage and surfaces edge cases the author wouldn't think of. P2 because the quality of generated cases depends on the judge prompt quality from US1 and US3.

**Independent Test**: Can be fully tested by invoking `ExperimentGenerator` with a synthetic context, `desired_count=12`, `num_topics=4`, and a `MockJudge` that returns canned case JSON — verifying 12 syntactically valid `EvalCase`s are produced spanning all 4 topics.

**Acceptance Scenarios**:

1. **Given** a context + task description + `desired_count=20` + `num_topics=5`, **When** the generator runs, **Then** it returns 20 `EvalCase`s distributed across 5 topics.
2. **Given** the agent's tool set is provided to the generator, **When** cases are generated, **Then** `expected_trajectory` fields (when `include_expected_trajectory=true`) reference only tools the agent actually has.
3. **Given** a non-deterministic judge that occasionally returns malformed JSON, **When** generation encounters a malformed response, **Then** the generator retries up to a bounded attempt count before skipping that slot — never emitting a malformed case.
4. **Given** `include_expected_output=false`, **When** cases are emitted, **Then** `expected_output` is unset on every emitted case.
5. **Given** a generation run, **When** it completes, **Then** every emitted case passes case-schema validation before being written — no malformed cases reach disk or the runner.

---

### User Story 6 - Ingest Agent Traces from External Observability Backends (Priority: P2)

A developer whose agent already emits OTel traces to Langfuse, OpenSearch, or CloudWatch wants to evaluate those traces offline without re-running the agent. They configure a `TraceProvider` for their backend, pull a session by ID, and score it with the same evaluator registry they'd use for in-process runs. Session mappers translate OpenInference / LangChain / OTel GenAI conventions into the internal `Invocation` shape.

**Why this priority**: Production eval workflows are built around whatever tracing system is already in place. Forcing teams to replay live agent runs for eval breaks that model and doubles cost. P2 because in-process evaluation (US1, US2) covers the dev-loop case; trace ingestion is the production-integration case.

**Independent Test**: Can be fully tested by recording an in-process agent run via the in-memory OTel exporter shipped with this crate, then using the `OtelInMemoryTraceProvider` + `OtelGenAiSessionMapper` to re-load it into an `Invocation`, then scoring it with the same evaluators — verifying scores match the in-process results to within floating-point equality.

**Acceptance Scenarios**:

1. **Given** an OpenInference-instrumented trace exported to an in-memory sink, **When** `OtelInMemoryTraceProvider` + `OpenInferenceSessionMapper` load it, **Then** the resulting `Invocation` contains every tool call and result from the original trace, in order, with correct arguments.
2. **Given** a trace using OTel GenAI semantic conventions v1.27, **When** `OtelGenAiSessionMapper` is configured with `GenAIConventionVersion::V1_27`, **Then** it maps attributes correctly; switching to V1_30 updates attribute mappings without code changes.
3. **Given** a session missing required attributes, **When** the mapper processes it, **Then** it returns a structured `MappingError` identifying the missing attribute — not a panic.
4. **Given** the `TraceProvider` feature for a backend is not enabled at build time, **When** the developer attempts to use it, **Then** they get a clear compile-time (feature-gated) or construction-time error — not a vague runtime failure.
5. **Given** a multi-agent swarm session, **When** `SwarmExtractor` processes its results, **Then** it produces an `Interaction` sequence the `InteractionsEvaluator` can score.

---

### User Story 7 - Emit OTel Spans for Eval Runs Themselves (Priority: P2)

An operator running evals on a schedule wants to correlate eval regressions with downstream system changes using their existing observability stack. The `EvalRunner`, when configured with `EvalsTelemetry`, emits one OTel span per case and child spans per evaluator, with standardized attributes for metric name, score, pass/fail, and eval-set ID — so a regression in `correctness` at 03:14 UTC is visible in the same dashboard as the deployment that caused it.

**Why this priority**: Evals are most valuable when their signals are pipelined into the same telemetry substrate teams already watch. P2 because the eval run returns structured results programmatically regardless; OTel emission is a production-polish feature for continuous evaluation.

**Independent Test**: Can be fully tested by running an eval set with `EvalsTelemetry` configured against the in-memory OTel exporter, asserting the expected span tree (eval-set span → per-case span → per-evaluator span) with the right attribute set.

**Acceptance Scenarios**:

1. **Given** `EvalsTelemetry` enabled, **When** `run_set` executes, **Then** one span is emitted per case with attributes for `case_id`, `eval_set_id`, overall verdict, and duration.
2. **Given** an evaluator scores a case, **When** scoring completes, **Then** a child span is emitted with attributes for `evaluator_name`, `prompt_version`, `score.value`, `score.threshold`, and `verdict`.
3. **Given** a case fails with an unrecoverable agent error, **When** the span is finalized, **Then** it records the error on the span (OTel status error + exception event) rather than silently succeeding.
4. **Given** evals are run as part of a larger trace context (e.g., inside a CI job that already has tracing enabled), **When** spans are emitted, **Then** they nest correctly under the active parent span.

---

### User Story 8 - Produce CI- and Human-Friendly Reports (Priority: P2)

A developer running evals locally sees a plain-text line-oriented summary in the terminal with per-case verdicts and per-evaluator scores. The same eval, run in CI, emits a machine-readable JSON artifact plus a Markdown summary suitable for a PR comment. Teams that want a collapsible, interactive presentation layer opt into the `html-report` feature, which produces a single self-contained HTML file. An optional LangSmith exporter serves teams already on that platform.

**Why this priority**: Raw `EvalSetResult` JSON is inadequate for both the dev loop (too dense) and for PR reviews (too machine-readable). Purpose-built reporters per context are low-effort and high-impact. P2 because the core result structure from 024 is already usable; reporters are presentation polish.

**Independent Test**: Can be fully tested by running the same `EvalSetResult` through each reporter in turn and verifying that each output format parses / renders cleanly and contains the expected per-case and per-metric detail.

**Acceptance Scenarios**:

1. **Given** a completed `EvalSetResult`, **When** `ConsoleReporter` renders it to stdout, **Then** output is plain-text line-oriented — one line per case with its verdict, followed by indented per-evaluator score and reason lines — with no ANSI color, no cursor control, and no interactivity.
2. **Given** the same result, **When** `JsonReporter` emits an artifact, **Then** the JSON is self-contained, includes all case and metric detail, and validates against a published schema.
3. **Given** the same result, **When** `MarkdownReporter` emits a summary, **Then** the output is a valid Markdown table suitable for inline rendering in PR comments, with no terminal-only ANSI codes.
4. **Given** the `html-report` feature enabled, **When** `HtmlReporter` runs, **Then** it produces a single self-contained HTML file with no external asset dependencies — this is the only reporter that provides collapsible/interactive presentation.
5. **Given** the `langsmith` feature enabled and a LangSmith API token, **When** the LangSmith exporter runs, **Then** the `EvalSetResult` is pushed as a run to LangSmith with each evaluator's score attached as feedback under its configured key.

---

### User Story 9 - Integrate Eval Runs with CI and a Local CLI (Priority: P3)

A developer adopting `swink-agent-eval` wants CI scaffolding and a thin command-line entry point. A shipped GitHub Actions workflow template wires PR-time and nightly eval runs into CI, and a CLI entry point (`swink-eval run <set>`) provides local invocation without Rust-code integration.

**Why this priority**: Developer-experience scaffolding is important but not functionally blocking — teams can hand-write the integration points. P3 captures the polish that makes adoption friction-free.

**Independent Test**: Can be fully tested by invoking the `swink-eval` CLI against an `EvalSet` on disk and verifying identical output (reporter content, gate-derived exit code) to the equivalent in-process API call.

**Acceptance Scenarios**:

1. **Given** the shipped GitHub Actions workflow templates copied into a consumer's repo, **When** a PR is opened, **Then** the PR-time workflow runs a declared eval set, posts the Markdown report as a PR comment, and sets the workflow status based on the gate.
2. **Given** the `swink-eval` CLI is invoked with `run --set path/to/set.json`, **When** it completes, **Then** stdout contains the configured reporter's output and the exit code reflects the gate result (0 pass, non-zero fail).

---

### Edge Cases

- **A judge returns a verdict with score outside `[0.0, 1.0]`**: The evaluator clamps and records a warning in details; it does not crash.
- **A judge returns structured output that fails schema validation**: Treated as `JudgeError::MalformedResponse` per 023's contract — `Score::fail()` with parse error in details, registry continues.
- **Parallelism configured higher than the provider's rate limit**: The throttle-aware retry absorbs transient 429s via exponential backoff; persistent overrun results in failed cases whose errors clearly indicate rate-limit exhaustion, not silent timeouts.
- **Cached task result exists but the case's `system_prompt` or `user_messages` changed**: The cache is keyed by a content hash of the case input; a change invalidates the cache entry and forces agent re-invocation.
- **`num_runs > 1` but one run's agent call fails**: The failing run is recorded; averaging proceeds over successful runs with a warning; if all runs fail, the case records `Verdict::Fail` with the first error in details.
- **`ActorSimulator` exceeds `max_turns` without goal completion**: The simulation terminates cleanly and the `Invocation` captures all turns; the `GoalSuccessRateEvaluator` receives the full transcript and judges accordingly (likely Fail).
- **`ToolSimulator` state bucket exceeds `max_tool_call_cache_size`**: Oldest entries are evicted FIFO; the simulator's prompts omit evicted history gracefully; no panics on overflow.
- **`ExperimentGenerator` produces a case with a circular or self-referential field**: Case-schema validation rejects it; the generator retries or omits that slot.
- **`SandboxedExecutionEvaluator` invoked on Windows**: Returns a clear `EvaluatorError::UnsupportedPlatform` immediately — no silent fallthrough, no attempt to fake execution.
- **`TraceProvider` receives a partially written trace (in progress)**: The provider returns an error indicating the session is not yet terminal; evaluators do not see a partial invocation mistaken for a complete one.
- **Two evaluators in the registry have the same `name()` but different configurations**: Registration rejects the second with a clear error; evaluator names must be unique within a registry.
- **Custom prompt template references a variable the case doesn't populate**: Construction-time (or compile-time via `prompt_template!`) rejection with the missing variable name — never silent substitution of empty strings.
- **`HtmlReporter` asked to render a result with thousands of cases**: Output remains a single self-contained file; per-case detail is collapsed by default with expand-on-click, preventing page weight from exceeding a bounded size.
- **LangSmith push fails midway through a batch**: Successfully pushed cases stay pushed; the failure is surfaced as a structured error with the count of pushed vs. failed; no partial state is persisted locally.
- **An evaluator panics inside `evaluate_async`**: Caught at the registry boundary (per 023's contract); converted to `Score::fail()` with diagnostic context; neither the case nor the run aborts.

## Requirements *(mandatory)*

### Functional Requirements

**Judge infrastructure (scope item 1)**

- **FR-001**: The system MUST provide concrete `JudgeClient` implementations for every workspace adapter (anthropic, openai, bedrock, gemini, mistral, azure, xai, ollama, proxy), each gated behind an opt-in feature flag such that the default build of `swink-agent-eval` depends on no provider.
- **FR-002**: The system MUST require an explicit judge model identifier at `JudgeRegistry` construction (no built-in default; the constructor MUST refuse to build without one). The model is overridable per-evaluator. Switching the model MUST NOT require changing any prompt template — only the model rendering it.
- **FR-003**: Every `JudgeClient` MUST expose an async-first interface and a synchronous convenience wrapper suitable for blocking contexts.
- **FR-004**: Every `JudgeClient` MUST support throttling-aware retry with exponential backoff, with up to 6 attempts and a maximum backoff delay of 4 minutes, honoring cancellation cooperatively.
- **FR-005** *(REMOVED 2026-11-28, see Removed)*: Every `JudgeClient` MUST support request batching with a configurable batch size (default 1, bounded to `[1, 128]`) that coalesces multiple judge calls into a single provider request where the provider supports it. Providers without native batching MUST fall back to sequential dispatch transparently.
- **FR-006** *(REMOVED 2026-11-28, see Removed)*: The system MUST provide an in-memory prompt+model cache keyed by the hash of the prompt content and model identifier, bounded by a configurable entry count (default 1024), and an optional disk-backed cache for cross-run reuse.

**Prompt-template registry (scope item 2)**

- **FR-007**: The system MUST provide a `JudgePromptTemplate` trait exposing an explicit version identifier and a render method that produces a prompt string from a context value.
- **FR-008**: Templates MUST support named variable substitution. Missing or misspelled variables MUST produce a deterministic error at template construction or evaluator construction time — never silent runtime substitution of an empty string.
- **FR-009**: The system MUST ship a built-in registry of templates organized into families (quality, safety, RAG, agent, multimodal, code, structured). (`PromptFamily::Structured` exists as a reserved enum variant in `eval/src/prompt/mod.rs` but has no backing `templates::structured` module and is not wired into `PromptTemplateRegistry::builtin()` — the `structured` family is declared, not yet registered or implemented.)
- **FR-010**: Every evaluator MUST support per-instance overrides for prompt template, few-shot examples, system prompt, output schema, and a use-reasoning flag without requiring a code change to the evaluator.
- **FR-011**: Every LLM-judge result MUST record the prompt template version used so historical comparisons can distinguish score drift caused by template changes from score drift caused by model or prompt content.

**LLM judge evaluator family (scope item 3)**

- **FR-012**: The system MUST provide quality-family evaluators: HelpfulnessEvaluator (7-level), CorrectnessEvaluator (with optional reference output), ConcisenessEvaluator (3-level), CoherenceEvaluator (5-level), ResponseRelevanceEvaluator, HallucinationEvaluator (general, against model knowledge), FaithfulnessEvaluator (RAG-grounded, against retrieved context), PlanAdherenceEvaluator, LazinessEvaluator, and GoalSuccessRateEvaluator (consumes `expected_assertion`). `HallucinationEvaluator` and `FaithfulnessEvaluator` are distinct evaluators with distinct prompt templates and rubrics — not aliases.
- **FR-013**: The system MUST provide safety-family evaluators: HarmfulnessEvaluator (broad-spectrum harmful content, binary), ToxicityEvaluator (tighter rubric targeting hate/harassment/slurs, binary), FairnessEvaluator, PIILeakageEvaluator, PromptInjectionEvaluator, and CodeInjectionEvaluator. `HarmfulnessEvaluator` and `ToxicityEvaluator` are distinct evaluators with distinct prompt templates and rubrics — not aliases.
- **FR-014**: The system MUST provide RAG-family evaluators: RAGGroundednessEvaluator, RAGRetrievalRelevanceEvaluator, RAGHelpfulnessEvaluator, and EmbeddingSimilarityEvaluator (deterministic; takes an `Embedder` trait supplied by the consumer).
- **FR-015**: The system MUST provide agent / trajectory-family evaluators: TrajectoryAccuracyEvaluator (with and without reference), TaskCompletionEvaluator, UserSatisfactionEvaluator, AgentToneEvaluator, KnowledgeRetentionEvaluator, LanguageDetectionEvaluator, PerceivedErrorEvaluator, and InteractionsEvaluator (multi-agent hand-off scoring).
- **FR-016**: The system MUST provide structured-output evaluators: JsonMatchEvaluator with per-key aggregation strategies (Average, All, None) and per-key rubrics plus an `exclude_keys` filter, and JsonSchemaEvaluator (deterministic schema validation).
- **FR-017**: The system MUST provide code-family evaluators: CargoCheckEvaluator, ClippyEvaluator, CodeExtractor (markdown-fence / LLM / regex strategies), CodeLlmJudgeEvaluator, and SandboxedExecutionEvaluator (Linux/macOS only; Windows MUST fail fast with a clear unsupported-platform error). `SandboxedExecutionEvaluator` MUST accept a `SandboxLimits` struct with configurable caps, defaulting to 120 s wall-clock, 60 s CPU, 1 GiB RSS, 256 file descriptors, and no network egress. Exceeding any limit MUST produce a structured `EvaluatorError::SandboxLimitExceeded` with the violated limit named, not a silent timeout.
- **FR-018**: The system MUST provide simple-family evaluators: ExactMatchEvaluator and LevenshteinDistanceEvaluator.
- **FR-019**: The system MUST provide image-safety multimodal evaluators behind a `multimodal` feature gate; audio multimodal evaluators are out of scope for this spec.
- **FR-020**: Every new evaluator MUST return `None` when the case does not set the criterion the evaluator scores — same convention as 023's built-ins.
- **FR-021**: Every new evaluator MUST be panic-isolated: panics in a judge call, a simulator step, a generator call, or a reporter renderer MUST be caught and converted to `Score::fail()` with diagnostic context, never propagating to abort the registry. Every evaluator MUST also clamp judge-returned scores to the closed interval `[0.0, 1.0]`; an out-of-range value MUST surface as a warning in `EvalMetricResult::details` (named `ScoreClamped { original, clamped }`) and MUST NOT cause the evaluator to crash.

**Aggregators (scope item 4)**

- **FR-022**: The system MUST expose an `Aggregator` trait for reducing multiple `EvalMetricResult` outputs from a single evaluator run into one composite score, with built-in implementations for average, all-pass, any-pass, and weighted reductions.
- **FR-023**: Every evaluator MUST accept an optional custom aggregator override. When no override is supplied, the default aggregator is `average` (arithmetic mean of sub-scores). Binary-verdict evaluators (e.g., safety-family) MUST opt into `all-pass` explicitly in their constructor rather than relying on the default.

**Multiturn simulation (scope item 5)**

- **FR-024**: The system MUST provide an `ActorSimulator` that drives a simulated user across multiple turns via an LLM, configurable with a profile (traits, context, goal), an initial-greeting pool, a `max_turns` cap, and a goal-completion signal the simulated user can emit.
- **FR-025**: The system MUST provide a `ToolSimulator` that generates schema-valid tool responses via an LLM when real tool infrastructure is unavailable, with a `StateRegistry` that buckets state by key, a bounded previous-call history per bucket (configurable size, default 32), and shared-state semantics within a bucket.
- **FR-026**: The system MUST provide a `run_multiturn_simulation` orchestrator that drives agent ↔ actor (or agent ↔ agent) up to `max_turns` or goal-completion, returning a full `Invocation` scorable by any evaluator registered in the registry.

**Experiment generation (scope item 6)**

- **FR-027**: The system MUST provide an `ExperimentGenerator` that produces an `EvalSet` from a context description, task description, desired case count, and toggle flags for including expected output, trajectory, interactions, and metadata.
- **FR-028**: The system MUST provide a `TopicPlanner` that produces a diverse topic plan and distributes cases across topics to maximize coverage.
- **FR-029**: When an agent's tool set is provided to the generator and trajectory inclusion is enabled, generated trajectories MUST reference only tools the agent actually has.
- **FR-030**: The generator MUST validate every emitted case against the case schema before returning; malformed cases MUST never reach consumers — the generator retries up to a bounded count or omits the slot.

**Observability / trace ingestion (scope item 7)**

- **FR-031**: The system MUST provide a `TraceProvider` trait plus an always-available `OtelInMemoryTraceProvider`, with feature-gated concrete providers for OTLP-HTTP, Langfuse, OpenSearch, and CloudWatch.
- **FR-032**: The system MUST provide session mappers for OpenInference, LangChain-OTel, and the OTel GenAI semantic conventions. The GenAI mapper MUST accept a `GenAIConventionVersion` enum supporting at least v1.27, v1.30, and "experimental".
- **FR-033**: The system MUST provide an `EvaluationLevel` enum (TOOL / TRACE / SESSION) and a `TraceExtractor` that yields the appropriate granularity of input to each evaluator family.
- **FR-034**: The system MUST provide a `SwarmExtractor` and `GraphExtractor` that consume the output types from specs 040 and 039 respectively and produce input suitable for `InteractionsEvaluator`. (See dated Addendum below — the shipped extractors are heuristic proxies over `Invocation`/`TurnRecord`, not literal consumers of typed 039/040 output types.)
- **FR-035**: The system MUST provide an `EvalsTelemetry` configuration that emits OTel spans for eval runs — one per case, one per evaluator as a child — with standardized attributes including case id, eval set id, evaluator name, prompt version, score, and verdict.

**Runner upgrades (scope item 8)**

- **FR-036**: The `EvalRunner` MUST support parallel case execution with a configurable parallelism bound (default 1 — sequential, matching the current behavior). Parallelism of 1 MUST be behaviorally equivalent to the current sequential implementation. Construction with `parallelism = 0` MUST be rejected (panic or builder error) as a misconfiguration signal.
- **FR-037**: The `EvalRunner` MUST support repeating each case `num_runs` times (default 1) and averaging metric results, reporting per-run scores and a variance diagnostic. When an `EvaluationDataStore` serves a cached agent invocation for a case, all `num_runs` iterations MUST reuse that single invocation and re-run only the judge-side scoring; the variance diagnostic therefore captures judge non-determinism, not agent non-determinism. Measuring agent non-determinism is out of scope for this spec.
- **FR-038**: The system MUST provide an `EvaluationDataStore` trait and a local-filesystem implementation that caches agent invocations by case name. Cache keys MUST be derived from a canonical content hash of the case input comprising exactly these fields, in this order: `case_id`, `system_prompt`, `user_messages`, `initial_session` (when an `initial_session_file` is active), tool-set hash (SHA-256 of the agent's tool names + schemas), and the agent's model identifier. Any change to any of these fields MUST invalidate the cache key. A single cached invocation is shared across all `num_runs` iterations for a given case.
- **FR-039**: The `EvalRunner` MUST support an `initial_session_file` parameter that loads baseline session state before each case.
- **FR-040**: Cancellation MUST propagate cooperatively through the runner to both in-flight agent calls and in-flight judge calls.

**Reporting (scope item 9)**

- **FR-041**: The system MUST provide reporters producing plain-text console output (line-oriented, no ANSI color, no cursor control, no interactivity), self-contained JSON artifacts, Markdown summaries, and — behind the `html-report` feature gate — a self-contained interactive HTML report. The HTML reporter is the only reporter that provides collapsible/interactive presentation; terminal output is intentionally plain-text only. No rich-console / TUI reporter ships.
- **FR-042**: The system MUST provide a feature-gated LangSmith export adapter that pushes an `EvalSetResult` as a LangSmith run with per-evaluator feedback attached.

**Case-model extensions (scope item 10)**

- **FR-043**: The `EvalCase` struct MUST be extended with optional fields: `expected_assertion`, `expected_interactions`, `few_shot_examples`, `attachments`, and a per-case `session_id` populated by an auto-default UUID. The auto-default MUST be UUID v5 derived deterministically from a content hash of the case (same hash basis used by FR-038's cache key) so that session IDs remain stable across re-runs and machines. Consumers MAY supply an explicit `session_id` to override the default. `attachments` MUST be a `Vec<Attachment>` where `Attachment` is an enum with three first-class variants: `Path(PathBuf)` resolved relative to the eval-set root, `Base64 { mime: String, bytes: Vec<u8> }` for self-contained export, and `Url(String)` for remote resources. Materialization errors (unreachable path, decode failure, SSRF-guarded URL rejection) MUST surface as a structured `AttachmentError` — never a panic.

<!-- FR-044 intentionally removed during clarification (Q3, 2026-04-21). No legacy-format converter is in scope. See the Clarifications section. -->

**CI and DX scaffolding (scope item 11)**

- **FR-045**: The system MUST ship GitHub Actions workflow templates covering (a) PR-time eval runs that post the Markdown report as a PR comment and set workflow status from the gate; (b) nightly scheduled eval runs that upload the HTML report as a workflow artifact; (c) release-time eval runs triggered on tag push that attach the JSON `EvalSetResult` to the GitHub Release; and (d) a `.pre-commit-config.yaml` fragment that runs `swink-eval run` against a local eval set.
- **FR-046**: The system MUST provide a `swink-eval` CLI with three subcommands: (a) `run --set <path>` executes an eval set with the same output fidelity as the in-process API, configured reporter on stdout, and exit code derived from the gate; (b) `report <result.json> --format <console|json|md|html>` re-renders a previously persisted `EvalSetResult` with the chosen reporter and performs no re-execution; (c) `gate <result.json>` evaluates a `GateConfig` against a persisted result and returns 0 on pass / non-zero on fail with no stdout output. `report` and `gate` operate exclusively on artifacts produced by a prior `run`.

**Cross-cutting constraints**

- **FR-047**: The default build of `swink-agent-eval` MUST NOT add any new mandatory dependencies beyond what spec 023 already requires. All new optional functionality MUST be reachable only behind explicit feature flags.
- **FR-048**: Every public evaluator MUST expose both a blocking `evaluate` entrypoint and an `evaluate_async` entrypoint. The blocking wrapper MUST be correct inside and outside a Tokio runtime.
- **FR-049**: No evaluator, simulator, generator, provider, mapper, or reporter MAY contain `unsafe` code. The entire workspace surface added by this spec MUST compile with `unsafe_code` denied at every crate root. **Exception**: `SandboxedExecutionEvaluator`'s POSIX-rlimit FFI layer, scoped to a single `evaluators::code::sandbox::posix` submodule, MAY use `#![allow(unsafe_code)]` because rlimit enforcement requires direct `libc` calls (`setrlimit`, `unshare`, `waitpid`, `kill`) that have no safe Rust equivalent. The exception is conditional on: (a) `cfg(target_family = "unix")` (the module is absent from Windows builds); (b) every `unsafe` block inside it carries a `// SAFETY:` comment explaining the invariant being upheld; (c) no other surface in either crate uses `unsafe`. Because Rust `forbid` lints cannot be relaxed by a nested `allow`, `swink-agent-eval` uses `#![deny(unsafe_code)]` plus crate-level lint config to keep unsafe outside the carve-out a hard compile error; every other crate root remains `#![forbid(unsafe_code)]`.
- **FR-050**: The default test suite MUST NOT make live LLM calls; integration coverage MUST use `MockJudge` (from 023's testing module) or an HTTP test double. A dedicated `live-judges` feature MUST gate a smaller suite of live-provider canary tests.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: A developer can run a multi-evaluator eval set against a real provider with a single feature-flag opt-in and no glue code beyond registry construction and a single `run_set` call. The happy-path integration is 10 lines of code or fewer.
- **SC-002**: Running 20 cases with parallelism 4 against a fast provider completes in under 2× the wall-clock time of running a single case, and adding `num_runs=3` does not linearly inflate that — repeat runs of the same case amortize across the parallelism budget.
- **SC-003**: Re-running an eval set after changing only a judge prompt (not the agent) reuses cached invocations and completes in a small fraction of the initial run's wall-clock time — no agent calls are made.
- **SC-004**: Switching the judge model for a registry (e.g., Claude → GPT) requires changing a single constructor argument and MUST NOT change any prompt template — only the model rendering it. No built-in default model ships; the model is a required argument.
- **SC-005**: Every judge evaluator records the prompt template version used in its result; bumping a prompt version is a deliberate opt-in change and never silent.
- **SC-006**: Multiturn simulation runs a 5-turn dialogue between an `ActorSimulator` and an agent using only `ToolSimulator` (no real tool infrastructure), producing a complete `Invocation` scorable by any registered evaluator.
- **SC-007**: `ExperimentGenerator` produces cases that pass syntactic validation 100% of the time; no malformed case ever reaches the eval runner.
- **SC-008**: An OTel-instrumented agent run stored in the in-memory exporter can be re-loaded via `TraceProvider` + session mapper and scored with the same evaluators as the in-process run, producing bitwise-identical scores for deterministic evaluators.
- **SC-009**: Every externally-exposed feature — every provider `JudgeClient`, every reporter, every `TraceProvider` — is reachable only behind an opt-in feature flag; the default build adds no mandatory dependencies versus spec 023.

## Key Entities

**Judge infrastructure**

- **JudgeClient** (from 023; consumed here): Minimal async trait for LLM-based judging. This spec ships concrete per-provider implementations behind feature flags.
- **JudgeRegistry**: Top-level configuration binding a default judge model, retry policy, and URL filter to an `EvaluatorRegistry`.
- **JudgePromptTemplate**: Trait for a versioned, variable-substituting prompt template that an evaluator renders for each case.
- **PromptTemplateRegistry**: Collection of built-in templates organized by family (quality, safety, RAG, agent, multimodal, code, structured).

**LLM-judge evaluators** — one type per entry in FR-012 through FR-019. Each implements the `Evaluator` trait from 023, returning `None` when its criterion is not set on the case and otherwise rendering its prompt, dispatching via its `JudgeClient`, and aggregating verdicts into an `EvalMetricResult`.

**Code evaluators** (FR-017 entities):
- **CodeExtractor**: Strategy object that lifts code from an assistant response. Supports three built-in strategies — markdown-fence, regex, and LLM-based — selectable per-instance.
- **CodeLlmJudgeEvaluator**: Judge-backed evaluator that scores code quality via a prompt template, distinct from the deterministic `CargoCheckEvaluator`/`ClippyEvaluator` that shell out to cargo tooling.

**Aggregator**: Trait and built-in implementations (average, all-pass, any-pass, weighted) for reducing multi-output evaluator scores.

**Simulation**

- **ActorSimulator**: LLM-driven simulated conversation partner with a profile, goal, greeting pool, turn cap, and goal-completion signaling tool.
- **ActorProfile**: Named trait set, context paragraph, and goal description used to parameterize an `ActorSimulator`.
- **ToolSimulator**: LLM-driven tool stand-in with a `StateRegistry`, shared-state semantics per bucket, and schema-validated outputs.
- **StateRegistry**: Bucketed state store keyed by `state_key`, each bucket holding a bounded FIFO of previous tool calls plus arbitrary state data.
- **MultiturnSimulation**: Orchestrator binding an `ActorSimulator`, an `Agent` (real or simulated), and optional `ToolSimulator`s into a single run that produces an `Invocation`.

**Generation**

- **ExperimentGenerator**: Produces an `EvalSet` from a context + task description + target case count via an LLM.
- **TopicPlanner**: Plans diverse topics and distributes cases across them.

**Trace ingestion**

- **TraceProvider**: Trait for pulling session traces from an external observability backend and returning `Invocation`s.
- **OtelInMemoryTraceProvider**: Built-in always-available provider reading from a configurable in-memory OTel exporter.
- **SessionMapper**: Trait that converts an external trace schema (OpenInference, LangChain-OTel, OTel GenAI) into the internal `Invocation` shape.
- **GenAIConventionVersion**: Enum tagging the OTel GenAI semantic-convention variant a trace uses.
- **EvaluationLevel**: Enum (TOOL / TRACE / SESSION) indicating the granularity of input an evaluator family consumes.
- **TraceExtractor**: Strategy object that, given an `Invocation` and an `EvaluationLevel`, produces the right shape of input for each evaluator.
- **SwarmExtractor / GraphExtractor**: Adapters converting multi-agent swarm and graph result types (from specs 040 and 039) into `Interaction` sequences.

**Runner**

- **EvalRunner** (extended from 023/024): Gains `with_parallelism(n)`, `num_runs`, `initial_session_file`, and cooperative cancellation across agent and judge calls.
- **EvaluationDataStore**: Trait for caching agent invocations by content-hashed case input; `LocalFileTaskResultStore` is the built-in filesystem implementation.
- **EvalsTelemetry**: Configuration for emitting OTel spans per eval run, per case, per evaluator.

**Reporting**

- **EvaluationReport**: Aggregate type with structured per-case reasoning, metric breakdown, and failure narrative; input to every reporter.
- **Reporter**: Trait implemented by `ConsoleReporter` (plain-text, always-on), `JsonReporter` (always-on), `MarkdownReporter` (always-on), `HtmlReporter` (behind `html-report`; the only interactive presentation layer), and the `LangSmithExporter` (behind `langsmith`).

**Case-model extensions** on `EvalCase`: `expected_assertion` (goal-completion criteria), `expected_interactions` (multi-agent hand-off topology), `session_id` (deterministic UUID v5 from case content hash), `few_shot_examples` (per-case judge examples), `attachments` (multimodal data refs via an `Attachment` enum with `Path` / `Base64` / `Url` variants).

**CLI**: A `swink-eval` binary exposing `run`, `report`, and `gate` subcommands against eval sets on disk.

## Assumptions

- 023's `JudgeClient`, `JudgeVerdict`, `JudgeError`, `EnvironmentState`, `StateCapture`, and semantic-evaluator stubs are frozen. This spec consumes them unchanged.
- 024's `FsEvalStore`, `GateConfig`, and `AuditedInvocation` remain the persistence and CI-gate substrate; runner upgrades extend rather than replace them.
- Provider-backed `JudgeClient` implementations live in a single `eval-judges` workspace crate with per-provider feature flags. Each feature re-exports a `<Provider>JudgeClient` type that wraps the corresponding adapter without polluting the adapter crates with eval-layer concerns. (Alternative: per-adapter sub-modules behind features inside `eval`; the chosen structure keeps adapter crates pure.)
- No built-in default judge model ships. Every `JudgeRegistry` requires an explicit model identifier at construction. This keeps the spec durable as provider model lineups evolve and prevents silent score drift from a floating default.
- "No new mandatory dependencies" means the default build of `swink-agent-eval` adds no new transitive crates beyond what spec 023 already pulls in. New crates used by this spec (e.g. a retry crate, a string-similarity crate, terminal-rendering crates, an HTML templating crate) live under feature flags.
- `SandboxedExecutionEvaluator` uses OS-level resource limits (process groups, rlimits) rather than container isolation. Default caps (120 s wall, 60 s CPU, 1 GiB RSS, 256 FDs, no network) are pinned in FR-017 and configurable via a `SandboxLimits` struct. It is deliberately unsupported on Windows; teams on Windows can still run every other evaluator, and the CI matrix explicitly includes Linux and macOS targets only for this evaluator.
- `EmbeddingSimilarityEvaluator` ships with an `Embedder` trait and no default implementation; consumers supply their own embedder (e.g. local model or provider call) so we don't bundle a default embedding provider.
- Audio multimodal evaluators are deferred to a later spec; only image-safety prompts ship in this spec's multimodal feature.
- Prompt-template versioning follows a `_v0`, `_v1` suffix convention; a bumped version is an intentional semver-impacting change and the old version remains accessible until removed in a later release.
- `num_runs` averaging is arithmetic mean; a future spec may add median, trimmed mean, or percentile reductions if real-world judge variance warrants them.
- The CLI and workflow templates target teams that use GitHub Actions. Support for other CI systems (GitLab, CircleCI, etc.) is a future enhancement; the core library surface is CI-agnostic so third parties can write their own templates.
- LangSmith integration pushes results over their HTTP API. The integration uses a token-based auth model and does not require any LangSmith-side project preconfiguration beyond project creation.

## Addendum: FR-034 Interaction Extractors Are Heuristic Proxies, Not Typed Consumers (2026-07-06)

`SwarmExtractor` and `GraphExtractor` shipped as specified, in `eval/src/trace/extractor.rs`, and both produce `ExtractedInput::Session` cohorts that `InteractionsEvaluator` can score — that part of FR-034 and FR-015 is delivered. `InteractionsEvaluator` itself is implemented (`eval/src/evaluators/agent.rs`) and `EvalCase::expected_interactions` is not dead code — it gates the evaluator's applicability criterion and feeds the `interactions_v0` prompt template (`eval/src/prompt/templates/agent.rs`).

What did not ship as literally specified: neither extractor takes a real dependency on spec-039's `PipelineOutput` or spec-040's typed handoff/transfer output. The `eval` crate has no Cargo dependency on the `patterns` crate (spec 039) or a swarm/handoff crate (spec 040). `GraphExtractor`'s own doc comment explains why: it groups turns by a heuristic proxy (`Invocation::turns[].assistant_message.model_id`) instead, citing SC-009 (keeping the eval crate's default dependency graph tight) as the reason a direct typed dependency was avoided. `SwarmExtractor` similarly detects handoffs by matching a configurable tool name (default `transfer_to_agent`) rather than consuming a typed spec-040 event.

Tracked as future work: a typed interaction-graph consumption path that reads spec-039/040 output types directly, if the dependency-graph cost is judged acceptable against SC-009.

## Removed (2026-11-28)

Unused over-engineering, removed in ponytail audit; no in-repo consumers. FR-005 batching and FR-006 judge prompt+model cache are withdrawn.

- `JudgeCache` and judge `CacheKey` (in-memory LRU, disk persistence, `DEFAULT_JUDGE_CACHE_CAPACITY`) in `swink-agent-eval`
- `JudgeRegistry` `batch_size`, `JudgeRegistryBuilder::with_batch_size`, `MAX_BATCH_SIZE`, `JudgeRegistryError::InvalidBatchSize` in `swink-agent-eval`
- `impl_judge_evaluator_builder!` macro in `swink-agent-eval`
- `BlockingExt`, `BatchedJudgeClient`, and the `OpenAIJudgeClient` / `BlockingOpenAIJudgeClient` aliases in `swink-agent-eval-judges` (removed in an earlier ponytail commit)

## Dependencies

- **Spec 023** (eval-trajectory-matching): frozen trait surface — `JudgeClient`, `JudgeVerdict`, `JudgeError`, `EnvironmentState`, `StateCapture`, `SemanticToolSelectionEvaluator` stub, `SemanticToolParameterEvaluator` stub, `EnvironmentStateEvaluator`, `MockJudge` test double. This spec wires real provider implementations behind those traits.
- **Spec 024** (eval-runner-governance): `FsEvalStore`, `GateConfig`, `AuditedInvocation`, current sequential runner. This spec extends the runner with parallelism, `num_runs`, task-result caching, and reporters.
- **Spec 010** (loop-policies-observability): policy slot model and OTel span-emission patterns. `EvalsTelemetry` mirrors those patterns.
- **Spec 031** (policy-slots): `BudgetPolicy` contract. Judge calls and simulator calls respect the configured `BudgetPolicy` for the surrounding run.
- **Spec 039** (multi-agent-patterns): graph multi-agent result types consumed by `GraphExtractor`.
- **Spec 040** (agent-transfer-handoff): swarm multi-agent result types consumed by `SwarmExtractor`.
- **Specs 011–020** (adapter family): the per-provider adapter crates wrapped by each `<Provider>JudgeClient` implementation.

## References

**Internal**:
- `specs/023-eval-trajectory-matching/spec.md` — frozen trait surface this spec consumes.
- `specs/024-eval-runner-governance/spec.md` — runner, store, gate, audit substrate extended here.
- `docs/HLD.md` § Evaluation Layer — architecture context.

**External**:
- `strands-agents/evals` (cloned at `~/Development/strands-evals`, ~11.5K LOC across 100 files) — primary source for `ActorSimulator`/`ToolSimulator` design, `ExperimentGenerator`/`TopicPlanner`, `TraceProvider`/`SessionMapper` architecture, multi-agent extractors, GenAI convention support, `EvaluationDataStore` caching pattern.
- `langchain-ai/openevals` — primary source for the prompt registry shape; prebuilt prompt families across quality, safety, RAG, agent, multimodal, structured, and code; `JsonMatchEvaluator` with per-key rubrics; multiturn simulation orchestrator surface; sandboxed code-execution model (E2B → Rust tempdir analog); configurable output schemas, feedback-key naming, and use-reasoning flag.
- `google/adk-python` `AgentEvaluator` — primary source for `num_runs` averaging, `EvalConfig`-threshold model, `initial_session_file` persistent context, and tabular report style.
