//! `find_each` / `find_in_batches` walk the rows in primary-key order whatever order the scope gave, `order:` turning
//! it round and a limit kept, and `find_in_batches` hands them on `batch_size` at a time, as ActiveRecord 8.1.4's
//! `batches.rb` does. The expected values are Rails' own.

use super::batches_order_contract::{SCRIPT, app};

#[test]
fn batches_walk_the_primary_key_whatever_the_scope_orders() {
    app().run_ruby(SCRIPT).assert_passes();
}

