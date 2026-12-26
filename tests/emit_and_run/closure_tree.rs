//! The Ruby half of `support/closure_tree_app.rs`.

use super::closure_tree_app::{LOCK, app, script};

#[test]
fn a_closure_tree_answers_as_the_gem() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("closure trees passed"), "{}", run.stdout);
}

/// What the expansion does not stand for is refused, not left out.
#[test]
fn an_option_that_is_not_modelled_is_reported() {
    for (options, why) in [
        ("order: \"name\", numeric_order: true", "`numeric_order:` is not modelled"),
        ("scope: :name", "`scope:` is not modelled"),
        ("dependent: :adopt", "`dependent:` is other than"),
        ("hierarchy_table_name: \"none\"", "no table `none`"),
        ("parent_column_name: \"none\"", "has no column `none`"),
        ("order: \"name\"\n  self.primary_key = \"name\"", "its primary key is not `id`"),
    ] {
        let model = include_str!("../support/closure_tree/region.rb").replace("has_closure_tree order: \"name\"", &format!("has_closure_tree {options}"));
        let tree = [
            ("Gemfile.lock", LOCK.to_string()),
            ("db/schema.rb", include_str!("../support/closure_tree/schema.rb").to_string()),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n".to_string()),
            ("app/models/region.rb", model),
        ];
        let tree = tree.into_iter().map(|(path, text)| (std::path::PathBuf::from(path), text.into_bytes())).collect();
        let refused = roundhouse::ingest::ingest_app_from_tree(tree).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(refused.contains(why), "{options}: {refused}");
    }
}
