//! A `where` on a `serialize … coder:` column compares what the coder dumps the value to, as Rails' serialized type
//! casts it for the database: a scalar is the dumped text (nil is `IS NULL`), an Array of several an `IN` list of each
//! dumped, and a one-element Array that element's predicate; for a value in a local and a literal in a model method,
//! with `where.not`, `find_by` and `exists?`. The expected values are Rails 8.1.4's.

use super::serialize_coder_where_contract::{app, script};

#[test]
fn a_where_on_a_coded_column_compares_the_dumped_value() {
    app().run_ruby(&script()).assert_passes();
}
