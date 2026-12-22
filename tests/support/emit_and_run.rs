//! Emit-and-run: the half of a claim that a diagnostic count cannot make.
//!
//! A change that makes an error diagnostic go away is a claim that the
//! construct is now *supported*, and supported means the emitted program
//! runs, not merely that `check` is quiet. `Model.human_attribute_name`
//! (#139) is the example that motivated this file: typing it as a String
//! took `check` to 0 errors while the emitted view raised
//! `undefined method 'human_attribute_name' for class Article`, because
//! no runtime defined it. Before the change it was an error, which this
//! project reads as "not supported yet"; after, it was silently broken.
//!
//! This harness takes the real-blog fixture, applies a few edits (an
//! overlay), and then does what a user of the output would: runs
//! `check`'s error gate, emits the Ruby target, and runs one of the
//! emitted test files with CRuby.
//!
//! ```ignore
//! #[path = "support/emit_and_run.rs"]
//! mod emit_and_run;
//!
//! emit_and_run::real_blog()
//!     .edit(
//!         "app/views/articles/_form.html.erb",
//!         "<%= form.label :title %>",
//!         "<%= Article.human_attribute_name(:title) %>",
//!     )
//!     .run_test("test/controllers/articles_controller_test.rb")
//!     .assert_passes();
//! ```
//!
//! The real-blog controller tests render every page, so an edit to a
//! view, a controller, or a model is exercised by
//! `articles_controller_test.rb` with no new test to write. When the
//! construct needs a probe of its own, `run_ruby` boots the emitted app
//! (`main.rb`, SQLite in memory) and runs a script against it.
//!
//! Requires `ruby` with the `sqlite3` gem, the same prerequisite as
//! generating the fixture. It does not skip when they are absent: a
//! harness that skips is a test that passes, and the CI unit job ran
//! `tests/relation_runtime_cruby.rs` that way, printing "skipping" into
//! captured output, until the job installed the gem.

#![allow(dead_code, unused_imports)]

// Not the harness itself: 909 suites declare this module, and `all_tests` compiled a copy for each.
#[cfg(roundhouse_test_bundle)]
pub use crate::shared_emit_and_run::*;

#[cfg(not(roundhouse_test_bundle))]
#[path = "emit_and_run/harness.rs"]
mod harness;
#[cfg(not(roundhouse_test_bundle))]
pub use harness::*;
