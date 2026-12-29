//! Single integration-test binary for this crate.
//!
//! Every `tests/*.rs` file is a module here rather than its own executable:
//! each separate test binary statically links the whole dependency graph,
//! and dozens of them across the workspace were most of a 100+ GB `target/`.
//! New test files must be added as a `mod` line below (autotests is off).

mod common;
mod config_test;
mod connection_test;
mod elicitation_test;
mod filter_test;
mod http_failure_test;
mod lifecycle_test;
mod manager_test;
mod policy_test;
mod stateless_test;
mod tool_test;
