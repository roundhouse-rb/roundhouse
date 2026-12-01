//! activerecord-typedstore 1.6's `typed_store :col do |s| … end`, read and written as the gem does: a created record
//! stores every declared default but a nil one, a write casts through the declared type and stores the YAML the gem
//! dumps, and a NULL column reads the defaults and saves them. The expected values are the gem's, from Rails 8.1.4.

use super::typed_store_rails_contract::{SCRIPT, WANT, app};

#[test]
fn a_typed_store_reads_and_writes_as_the_gem_does() {
    app().run_ruby(&format!("{SCRIPT}raise \"got: #{{got.inspect}}\" unless got.inspect == {WANT:?}\nputs \"typed_store passed\"\n")).assert_passes();
}

