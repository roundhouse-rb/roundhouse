//! A record read from the database notes its Dirty baseline once per row
//! (`_note_hydrated`), and a page reads many rows: Campfire's room page
//! hydrates about 130. The baseline is the snapshot of `attributes` (its
//! own Hash, each Array value copied) with the typed_store text written
//! into it; a model with no typed_store column adds nothing. An Article
//! (synthesized `attributes`, no array column) snapshots the Hash its
//! `attributes` builds: one Hash per row, where the copy, an empty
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
raise "noting a loaded Article's baseline allocates #{per} objects, want at most 1 (the Hash attributes builds)" if per > 1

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
