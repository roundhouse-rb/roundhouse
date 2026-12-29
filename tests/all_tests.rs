//! The complete integration suite for `bin/rh verify --all`.
//! The build script discovers every sibling Rust suite. Normal focused Cargo
//! commands keep their separate targets and do not compile these modules twice.
#![cfg(roundhouse_test_bundle)]
// Not a warning, which CI shows to nobody: a dropped `Run` is a program that may have failed.
#![deny(unused_must_use)]

#[path = "support/emit_and_run/harness.rs"]
mod shared_emit_and_run;

// Generated Rust refers to crate::param_value even when its test is a submodule.
#[path = "../runtime/rust/param_value.rs"]
mod param_value;

include!(concat!(env!("OUT_DIR"), "/integration_tests.rs"));
