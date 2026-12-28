//! `value.is_a?(ActiveSupport::Cache::Store)`, `when ActiveSupport::Cache::Store` and the name as a declared type (#2642).

use super::cache_store_name_app::{RAILS_LINE, SCRIPT, app};
use super::emit_and_run::real_blog;
use roundhouse::project::BuildTarget;

#[test]
fn every_store_of_the_runtime_is_a_cache_store() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(RAILS_LINE), "{}", run.stdout);
}

/// The runtime has the name only: a store of the app's own, or an abstract one built, stays an error, and so does the
/// name on a target with no store.
#[test]
fn a_use_the_name_does_not_carry_is_an_error() {
    let own = "class OwnStore < ActiveSupport::Cache::Store\n  def read_entry(key)\n    nil\n  end\nend\n";
    let built = "class Built\n  def self.run = ActiveSupport::Cache::Store.new\nend\n";
    for (path, source) in [("app/services/own_store.rb", own), ("app/services/built.rb", built)] {
        let (_, errors) = real_blog().write(path, source).emit(BuildTarget::Ruby);
        assert!(!errors.is_empty(), "{source}");
    }
    for target in [BuildTarget::Rust, BuildTarget::Go] {
        let (_, errors) = app().emit(target);
        assert!(errors.iter().any(|e| e.contains("ActiveSupport::Cache::Store")), "{target:?}: {errors:#?}");
    }
}

#[test]
fn an_app_that_does_not_name_it_has_no_such_class() {
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let (emitted, _) = real_blog().emit(target);
        let cache = std::fs::read_to_string(emitted.join("runtime/active_support_cache.rb")).unwrap();
        assert!(!cache.contains("Store = ") && !cache.contains("module Store"), "{target:?}");
    }
}
