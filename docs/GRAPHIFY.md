# Graphify in Swink-Agent

Graphify provides a local navigation graph for this Rust agent framework. The repository configuration targets Graphify **0.9.119** with SQL parsing and PDF text support. Use `docs/architecture/`, `docs/getting_started.md`, and the owning `specs/` documents alongside the Rust workspace crates.

## Setup

Run from the repository root:

```sh
uv tool install --python 3.12 'graphifyy[sql,pdf]==0.9.119'
graphify install --project --platform claude
graphify hook install
graphify update .
graphify hook status
```

If Graphify is already managed by `uv`, use `uv tool upgrade graphifyy` only when intentionally upgrading, then verify the version and hook behavior. Ensure `uv`'s tool binary directory is on `PATH` in Claude Code. Restart the Claude Code session after changing hooks.

The installer replaces its `## graphify` instructions with upstream defaults. Preserve the tailored section in `CLAUDE.md` before reinstalling and restore the workflow below afterward. Project skill files live under `.claude/skills/graphify/`; settings use the portable `graphify` command. This setup covers the primary checkout. Git hooks are local installation state, so run `graphify hook install` in each new clone. Native Graphify Git hooks deliberately skip linked worktrees; run `graphify update .` explicitly from the linked worktree root after edits to build or refresh its own local graph. The installer honors `core.hooksPath` and preserves other hooks, including Beads; check `graphify hook status` after another hook manager updates them.

## Workflow

- For complex cross-file exploration, architecture, or dependency questions, if `graphify-out/graph.json` exists, start with `graphify query "<question>" --budget 1500`. Include this scoped workflow in delegated exploration prompts. Use `graphify path "<A>" "<B>"` for dependency paths, `graphify explain "<concept>"` for one component, and `graphify section "docs/file.md#Heading"` for Markdown context.
- For a single-file edit, a known file or symbol, or a small repository task, use direct reads and targeted search. If the graph is absent, stale, or unhelpful, inspect the working tree and use focused search; graph availability must not block the task. Read `graphify-out/GRAPH_REPORT.md` only for broad architecture review or when scoped queries are insufficient.
- Treat graph nodes and inferred edges as navigation leads. Verify the actual files and current working tree before editing or claiming behavior. No callers in the graph is not proof of dead code. Use an LSP or language-aware refactoring tool for symbol renames; use an Explore agent or planning mode, when available, after narrowing the relevant paths.
- After a batch of code or Markdown edits, run `graphify update .` from the repo root. This is a local AST/structural refresh with no LLM API cost. Preserve existing Git hooks; the native `post-commit`, `post-checkout`, `post-merge`, and `post-rewrite` hooks also maintain the graph. Investigate refresh failures rather than silently treating a stale graph as current.
- Keep source, tests, `docs/`, specs, and schemas indexable; honor `.graphifyignore` and `.gitignore`. Markdown headings and links are structural context, not a complete semantic interpretation of the documentation. Reserve a targeted `/graphify` semantic pass over docs/PDFs/media for an explicit request; it uses the assistant/model and can cost tokens. Keep generated `graphify-out/` artifacts local and ignored.

Try a scoped query for this repository:

```sh
graphify query "agent loop tools memory" --budget 1500
```

## Corpus and freshness

`.graphifyignore` removes credentials, local agent state, worktrees, dependencies, lockfiles, caches, build output, and generated reports. `.gitignore` also applies. Keep source code, tests, Markdown design docs/specs, and schemas available so a query can locate both implementation and design decisions. Review exclusions before indexing new directories; do not remove secret exclusions to increase graph coverage.

`graphify update .` bootstraps a missing graph and refreshes local code plus Markdown structure without an API key. PDF text support enables corpus detection and future semantic passes; routine updates do not create new PDF graph nodes. The update does not perform a new semantic analysis of prose or media; a retained semantic layer can become stale after design changes. For a requested deeper pass, choose the relevant documentation subfolder and follow the installed skill's corpus check rather than indexing all media automatically. Inspect actual files to confirm design decisions regardless of graph coverage.

The native Claude hooks give bounded advisory nudges before broad searches and reads. They do not force graph queries for every small edit. Git hooks refresh after commits, checkouts, merges, and rewrites; an uncommitted editing session still needs the explicit update command above. Do not bypass unrelated hooks or authorize commits merely to refresh the graph.

`.graphifyrc` sets a 1,500-token query budget, depth 2, and a 5,000-node visualization limit. `graphify-out/graph.json`, `GRAPH_REPORT.md`, caches, and optional visualizations remain ignored local artifacts. The graph can still be queried when too large for an HTML visualization. Use the graph's version metadata and source files to assess freshness; a successful query alone does not establish it.

See the [Graphify project](https://github.com/Graphify-Labs/graphify) for upstream behavior; repository workflow and current source files take precedence over stale examples.
