//! The complete integration suite for `bin/rh verify --all`.
//! The build script discovers every sibling Rust suite. Normal focused Cargo
//! commands keep their separate targets and do not compile these modules twice.
#![cfg(roundhouse_test_bundle)]

#[path = "support/emit_and_run/harness.rs"]
mod shared_emit_and_run;

include!(concat!(env!("OUT_DIR"), "/integration_tests.rs"));
