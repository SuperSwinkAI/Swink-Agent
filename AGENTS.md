# Agent Instructions

**IMPORTANT**: DO NOT USE INLINE CODE COMMENTS

**IMPORTANT**: DO NOT ADD COMMENTS TO JUSTIFY CODING DECISIONS

## General Rules

- Do not create, modify, or trigger GitHub Actions workflows. Use local validation instead.
- Use test-driven design: write a failing test for the intended behavior, then implement the change. Add a regression test before fixing a bug.
- Run the relevant tests, lint, and build checks before committing or opening a PR. Do not submit changes with known failures in the affected area.
- Serialize builds, tests, and lint runs that share caches or output directories across agents and worktrees.
- Check the relevant `docs/` or `doc/` folder and specs for product decisions before making changes or asking the user.

## Context7

Use Context7 for library and API documentation before web research. Verify interfaces against current documentation or installed dependency sources before implementing.

## Graphify workflow

Follow the scoped [Graphify workflow](docs/GRAPHIFY.md#workflow) for cross-file exploration and graph maintenance.
