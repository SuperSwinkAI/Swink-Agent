# Platform Support

Swink Agent builds and runs on Linux, macOS and Windows. A few features depend
on POSIX-only primitives and are compiled out on Windows. This page records
which ones, why, and what happens if you call them anyway.

## Support matrix

| Feature | Linux | macOS | Windows | Notes |
| --- | --- | --- | --- | --- |
| Core agent loop (`swink-agent`) | ✅ | ✅ | ✅ | |
| Providers, memory, tools, plugins | ✅ | ✅ | ✅ | |
| Local TUI (`swink-agent-tui`) | ✅ | ✅ | ✅ | External editor defaults to `notepad` on Windows |
| Script tools (`ScriptTool`) | ✅ | ✅ | ✅ | `sh -c` on Unix, `cmd /C` on Windows |
| Web browse plugin | ✅ | ✅ | ✅ | Node lookup uses `which` on Unix, `where` on Windows |
| Sandboxed execution evaluator | ✅ | ✅ | ❌ | `/bin/sh` plus POSIX `setrlimit` |

Everything marked ❌ still compiles on Windows. Only the entry points are
unavailable, so a Windows build of the workspace is a normal, warning-free
build.

## Sandboxed execution evaluator

`SandboxedExecutionEvaluator` runs an extracted code snippet under resource
limits. The default runner writes a shell script and invokes `/bin/sh`, and the
limits (CPU time, address space, file size) are applied with POSIX `setrlimit`
in the child between `fork` and `exec`. Windows job objects express similar
limits, but through an unrelated API and with different semantics.

The evaluator is gated behind `#[cfg(target_family = "unix")]`, as is its test
module in `eval/tests/suite/main.rs`. On Windows the type is not compiled, so
the failure is a name-resolution error at build time rather than a runtime
surprise. Every other evaluator is cross-platform.

## Windows CI coverage

Pull requests target `integration`. The Windows job that runs on pull requests
is compile-only; the full Windows test suite runs on push to `main`. Windows
test regressions can therefore reach `integration` without a red check. Treat a
green pull request as evidence that Windows compiles, not that it passes.
