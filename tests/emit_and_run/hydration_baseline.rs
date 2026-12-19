//! A record read from the database notes its Dirty baseline once per row
//! (`_note_hydrated`), and a page reads many rows: Campfire's room page
//! hydrates about 130. The baseline is the snapshot of `attributes` (its
//! own Hash, each Array value copied) with the typed_store text written
//! into it; a model with no typed_store column adds nothing. So two Hashes
//! per row (the one `attributes` builds and the snapshot), where an empty
//! typed_store Hash and the merge of the two made four.

use super::emit_and_run;

#[test]
fn a_loaded_record_notes_its_baseline_in_the_hash_attributes_builds() {
    emit_and_run::real_blog()
        .run_ruby(
            r##"
a = Article.create!(title: "first", body: "body number one is long enough")
r = Article.find(a.id)
r.send(:_note_hydrated)
# The empty loop's own objects (the measuring itself) are subtracted.
empty = GC.stat(:total_allocated_objects)
100.times { nil }
empty = GC.stat(:total_allocated_objects) - empty
before = GC.stat(:total_allocated_objects)
100.times { r.send(:_note_hydrated) }
per = (GC.stat(:total_allocated_objects) - before - empty) / 100.0
raise "noting a loaded Article's baseline allocates #{per} objects, want at most 2 (attributes and the snapshot)" if per > 2

baseline = r.instance_variable_get(:@__last_saved_attributes)
raise "the baseline #{baseline.inspect} is not the record's attributes" unless baseline == r.attributes
r.title = "second"
r.save!
raise "a change after the load was not saved" unless Article.find(a.id).title == "second"
puts "ok"
"##,
        )
        .assert_passes();
}

/// On CRuby and JRuby the snapshot is `attributes` copied as a table: no
/// column is stored into a new Hash one key at a time (each store hashes
/// and compares the key again), which on Campfire's room page was ~130
/// rows of it. What it answers is the shared body's copy for every shape an
/// `attributes` can answer: a plain Hash, each Array its own, every other
/// value the same object, also for an identity or an indifferent Hash.
#[test]
fn the_baseline_snapshot_copies_attributes_without_a_store_per_column() {
    emit_and_run::real_blog()
        .run_ruby(
            r##"
a = Article.create!(title: "first", body: "body number one is long enough")
r = Article.find(a.id)

# A key hashed again is a key stored again: these keys count it.
$hashed = 0
Key = Struct.new(:name) do
  def hash
    $hashed += 1
    super
  end
end
held = { Key.new("id") => 1, Key.new("title") => "t", Key.new("body") => "b" }
r.define_singleton_method(:attributes) { held }
$hashed = 0
snap = r.send(:_attributes_snapshot)
raise "the snapshot hashed its keys #{$hashed} times, want 0" unless $hashed == 0
r.singleton_class.send(:remove_method, :attributes)

own = r.send(:_attributes_snapshot)
raise "the snapshot #{own.inspect} is not the shared body's" unless own == r.send(:_shared_attributes_snapshot) && own.instance_of?(Hash)
raise "the snapshot is the record's own Hash" if own.equal?(r.attributes)

raise "no ActiveSupport::HashWithIndifferentAccess in the emitted runtime" unless defined?(ActiveSupport::HashWithIndifferentAccess)
tags = ["a"]
shapes = {
  "counting keys" => held,
  "a kept Hash with an Array" => { "id" => 1, "tags" => tags, "title" => "t" },
  "an identity Hash" => {}.compare_by_identity.merge!("id" => 1, "tags" => tags, "title" => "t"),
  "an indifferent Hash" => ActiveSupport::HashWithIndifferentAccess.new("id" => 1, "tags" => tags, "title" => "t"),
  "a Hash with a default" => Hash.new(5).merge!("id" => 1, "title" => "t"),
}
shapes.each do |name, h|
  r.define_singleton_method(:attributes) { h }
  got = r.send(:_attributes_snapshot)
  want = r.send(:_shared_attributes_snapshot)
  same = got == want && got.class == want.class && got.keys == want.keys && got.default == want.default &&
         got.compare_by_identity? == want.compare_by_identity? && !got.equal?(h)
  raise "#{name}: the snapshot #{got.inspect} is not the shared body's #{want.inspect}" unless same
  h.each do |k, v|
    g = got[k]
    raise "#{name}: #{k.inspect}'s Array is the attributes' own" if v.is_a?(Array) && (g.equal?(v) || g != v)
    raise "#{name}: #{k.inspect} was copied" if !v.is_a?(Array) && !g.equal?(v)
  end
end
puts "ok"
"##,
        )
        .assert_passes();
}

/// A record built from a row notes the columns the row's `select` left
/// out (`_note_unloaded`), and every `instantiate` does it: Campfire's
/// session and user on each signed-in request. On CRuby and JRuby that
/// costs no String per column (a Symbol's `to_s` builds one each call;
/// its `name` is its frozen String) and no list for a whole row; what it
/// notes is the shared body's answer for every row shape.
#[test]
fn noting_a_rows_missing_columns_allocates_no_string_per_column() {
    emit_and_run::real_blog()
        .run_ruby(
            r##"
a = Article.create!(title: "first", body: "body number one is long enough")
r = Article.find(a.id)
# A row as the database answers it: every column, by name, its stored text (the timestamps' raw text).
whole = r.attributes
raise "the whole row is #{whole.inspect}" unless whole.is_a?(Hash) && whole.keys.sort == Article.schema_columns.map(&:to_s).sort

empty = GC.stat(:total_allocated_objects)
1000.times { nil }
empty = GC.stat(:total_allocated_objects) - empty
before = GC.stat(:total_allocated_objects)
1000.times { r._note_unloaded(whole) }
# Rounded: one object of the GC's own in a thousand calls is not the method's.
per = ((GC.stat(:total_allocated_objects) - before - empty) / 1000.0).round(1)
# One: the Array of column names `schema_columns` answers.
raise "noting a whole Article row allocates #{per} objects, want at most 1" if per > 1

rows = {
  "whole" => whole,
  "no body" => whole.reject { |k, _| k == "body" },
  "no title or body" => whole.reject { |k, _| k == "title" || k == "body" },
  "no id" => whole.reject { |k, _| k == "id" },
  "id alone" => { "id" => whole["id"] },
  "empty" => {},
}
rows.each do |name, row|
  own = Article.allocate
  own._note_unloaded(row)
  shared = Article.allocate
  shared._shared_note_unloaded(row)
  got = own.instance_variable_get(:@__unloaded_columns)
  want = shared.instance_variable_get(:@__unloaded_columns)
  raise "#{name}: noted #{got.inspect}, the shared body notes #{want.inspect}" unless got == want
end
# A record that already noted a narrowed row keeps the note across a whole one, as the shared body does.
own = Article.allocate
own._note_unloaded(rows["no body"])
own._note_unloaded(whole)
shared = Article.allocate
shared._shared_note_unloaded(rows["no body"])
shared._shared_note_unloaded(whole)
raise "a reused record noted #{own.instance_variable_get(:@__unloaded_columns).inspect}, the shared body #{shared.instance_variable_get(:@__unloaded_columns).inspect}" unless own.instance_variable_get(:@__unloaded_columns) == shared.instance_variable_get(:@__unloaded_columns)
partial = Article.instantiate(rows["no body"])
raise "a row without body answers has_attribute?(:body) true" if partial.has_attribute?(:body)
raise "a row without body answers has_attribute?(:title) false" unless partial.has_attribute?(:title)
puts "ok"
"##,
        )
        .assert_passes();
}
