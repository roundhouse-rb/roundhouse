//! The Ruby lane of `support/attribute_column_type_app.rs`.

use super::attribute_column_type_app::{SCRIPT, app};

#[test]
fn a_declared_attribute_type_replaces_the_columns() {
    app().run_ruby(SCRIPT).assert_passes();
}

fn errors(app: super::emit_and_run::Overlay) -> Vec<String> {
    let (_emitted, errors) = app.emit(roundhouse::project::BuildTarget::Ruby);
    errors.into_iter().filter(|e| e.contains("the column's type is kept")).collect()
}

/// An STI subclass alone declares it: Rails scopes the type to that class, and the table's other models read the
/// column's own, which one schema column cannot hold.
#[test]
fn a_type_only_one_model_of_the_table_declares_is_reported() {
    let app = app()
        .write("app/models/party.rb", "class Party < ApplicationRecord\nend\n")
        .write("app/models/venue.rb", "class Venue < ApplicationRecord\n  self.table_name = \"parties\"\n  attribute :level, :integer\nend\n");
    let found = errors(app);
    assert!(found.iter().any(|e| e.contains("`attribute :level, :integer` over a string column")), "{found:#?}");
}

/// PostgreSQL casts the value to the column's own type, so the row would not answer what was assigned.
#[test]
fn a_type_over_a_postgresql_column_is_reported() {
    let app = app().write("config/database.yml", "test:\n  adapter: postgresql\n  database: items_test\n");
    let found = errors(app);
    assert!(found.iter().any(|e| e.contains("`attribute :b_s, :string` over a boolean column")), "{found:#?}");
}
