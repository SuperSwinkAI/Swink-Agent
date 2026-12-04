//! Single integration-test binary for this crate.
//!
//! Every `tests/*.rs` file is a module here rather than its own executable:
//! each separate test binary statically links the whole dependency graph,
//! and dozens of them across the workspace were most of a 100+ GB `target/`.
//! New test files must be added as a `mod` line below (autotests is off).
#![allow(deprecated)]

mod fs_store;
mod fs_store_delete;
mod fs_store_session_id;
mod memory_store;
mod streaming;
