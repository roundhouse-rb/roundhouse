//! The Ruby half of `support/lockbox_app.rs`.

use super::lockbox_app::{LOCK, app, script};

#[test]
fn an_encrypted_attribute_answers_as_the_gem() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("lockbox passed"), "{}", run.stdout);
}

#[test]
fn an_option_that_is_not_modelled_is_reported() {
    for (options, why) in [
        (":secret, type: :integer", "`type:` is not modelled"),
        (":secret, migrating: true", "an option is not written out"),
        (":secret, previous_versions: [{ master_key: \"a\" }]", "an option is not written out"),
        (":pin", "has a column `pin` as well"),
        (":other", "no text column `other_ciphertext`"),
        (":secret, encrypted_attribute: \"level\"", "no text column `level`"),
    ] {
        let tree = [
            ("Gemfile.lock", LOCK.to_string()),
            ("db/schema.rb", include_str!("../support/lockbox/schema.rb").replace("t.integer :level", "t.integer :level; t.string :pin; t.text :pin_ciphertext")),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n".to_string()),
            ("app/models/account.rb", format!("class Account < ApplicationRecord\n  has_encrypted {options}\nend\n")),
        ];
        let tree = tree.into_iter().map(|(path, text)| (std::path::PathBuf::from(path), text.into_bytes())).collect();
        let refused = roundhouse::ingest::ingest_app_from_tree(tree).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(refused.contains(why), "{options}: {refused}");
    }
}
