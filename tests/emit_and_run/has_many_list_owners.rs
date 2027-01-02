//! `support/has_many_list_owners_app.rs` on the Ruby target.

use super::has_many_list_owners_app::{APART, BLOCKS, EMPTIED, REFUSED, REPLACED, ROWS, SEEN, app, passes};

/// `clear` and `delete_all` let go of what waits on the list, also where its scope is `none` or has a condition.
#[test]
fn a_list_emptied_lets_go_of_what_waits_on_it() {
    passes(app().run_ruby(EMPTIED));
}

/// A create whose save raises leaves no record on the list; one that is not valid stays there.
#[test]
fn a_create_that_raises_leaves_nothing_on_the_list() {
    passes(app().run_ruby(REFUSED));
}

/// `create { … }` and `create! { … }`: the record is on the list once it is saved, or known not to be valid, a list kept in a name writes its join's row, and a part of it already read shows nothing new.
#[test]
fn a_record_created_with_a_block_is_its_list_s_once_saved() {
    passes(app().run_ruby(BLOCKS));
}

/// The `after_initialize` of a join's row takes off the list the record whose row was still to write.
#[test]
fn a_row_s_callback_takes_another_record_off_the_list() {
    passes(app().run_ruby(ROWS));
}

/// `inverse_of: false` on an `as:` list: the record has the owner's key and not the owner, which is not there before its save.
#[test]
fn a_polymorphic_list_with_no_inverse_gives_its_key_alone() {
    passes(app().run_ruby(APART));
}

/// The `after_initialize` of a record made on a list with a condition reads the list's owner, whatever the caller gave.
#[test]
fn a_record_s_after_initialize_reads_its_list_s_owner() {
    passes(app().run_ruby(SEEN));
}

/// A subclass may read the list by a method of its own, and a record found by the class above is of that subclass.
#[test]
fn a_list_the_class_below_replaces_is_asked_of_the_record() {
    passes(app().run_ruby(REPLACED));
}

/// The Ruby target's alone: on Spinel a saved owner's list with a condition is a relation of its rows, which knows no owner.
const SAVED_AND_SCOPED: &str = r##"Probe.clean
got = Shelf.scoped_cleared_kept
raise "a list with a condition, kept in a name and cleared: #{got.inspect}" unless got == [2, 1, 1]
Probe.clean
got = Shelf.scoped_cleared
raise "a list with a condition, cleared: #{got.inspect}" unless got == [1, 1]
Probe.clean
got = Shelf.invalid_waits
raise "a create that is not valid: #{got.inspect}" unless got == [1, 1, "red", true]
Probe.clean
got = Shelf.seen_kept
raise "a list kept in a name: #{got.inspect}" unless got == [true, true]
Probe.clean
got = Shelf.seen_created
raise "create_or_find_by!: #{got.inspect}" unless got == [true, true]
Probe.clean
got = Shelf.replaced_above
raise "that list of a record of the class above: #{got.inspect}" unless got == ["plum", true, 1]
Probe.clean
got = Shelf.block_on_list_read
raise "a create! with a block on a list with a condition already read, whose record has changed: #{got.inspect}" unless got == ["changed", "a"]
puts "probe passed"
"##;

/// A saved owner's list with a condition: emptied, with a record that is not valid, kept in a name, and read before a create with a block.
#[test]
fn a_saved_owner_s_list_with_a_condition_knows_its_owner() {
    passes(app().run_ruby(SAVED_AND_SCOPED));
}
