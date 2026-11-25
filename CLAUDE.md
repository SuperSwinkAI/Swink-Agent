# Agent Instructions

**IMPORTANT**: DO NOT USE INLINE CODE COMMENTS

**IMPORTANT**: DO NOT ADD COMMENTS TO JUSTIFY CODING DECISIONS

## General Rules

- Do not create, modify, or trigger GitHub Actions workflows. Use local validation instead.
- Do not commit, push, merge, or run remote sync unless explicitly requested by the user.
- Serialize builds, tests, and lint runs that share caches or output directories across agents and worktrees.

Read [AGENTS.md](AGENTS.md) for the shared rules and helper instructions.

## SpecKit

- Follow the applicable SpecKit workflow: specify, clarify, plan, tasks, analyze, checklist, implement.
- Read the relevant spec and its available plan, tasks, and contracts before implementation.
- Keep completed tasks and verification evidence current in the owning spec's `tasks.md`.
- Keep the same branch across SpecKit phases unless instructed otherwise.

## Project Skills

Prefer the applicable skills in `.claude/skills/` (`issue_pickup`, `prune`, `qa`, `speckit-status-report-show`) over ad hoc equivalents.

## graphify

- For complex cross-file exploration, architecture, or dependency questions, if `graphify-out/graph.json` exists, start with `graphify query "<question>" --budget 1500`. Include this scoped workflow in delegated exploration prompts. Use `graphify path "<A>" "<B>"` for dependency paths, `graphify explain "<concept>"` for one component, and `graphify section "docs/file.md#Heading"` for Markdown context.
- For a single-file edit, a known file or symbol, or a small repository task, use direct reads and targeted search. If the graph is absent, stale, or unhelpful, inspect the working tree and use focused search; graph availability must not block the task. Read `graphify-out/GRAPH_REPORT.md` only for broad architecture review or when scoped queries are insufficient.
- Treat graph nodes and inferred edges as navigation leads. Verify the actual files and current working tree before editing or claiming behavior. No callers in the graph is not proof of dead code. Use an LSP or language-aware refactoring tool for symbol renames; use an Explore agent or planning mode, when available, after narrowing the relevant paths.
- After a batch of code or Markdown edits, run `graphify update .` from the repo root. This is a local AST/structural refresh with no LLM API cost. Preserve existing Git hooks; the native `post-commit`, `post-checkout`, `post-merge`, and `post-rewrite` hooks also maintain the graph. Investigate refresh failures rather than silently treating a stale graph as current.
- Keep source, tests, `docs/`, specs, and schemas indexable; honor `.graphifyignore` and `.gitignore`. Markdown headings and links are structural context, not a complete semantic interpretation of the documentation. Reserve a targeted `/graphify` semantic pass over docs/PDFs/media for an explicit request; it uses the assistant/model and can cost tokens. Keep generated `graphify-out/` artifacts local and ignored.

Setup and maintenance: [docs/GRAPHIFY.md](docs/GRAPHIFY.md).
