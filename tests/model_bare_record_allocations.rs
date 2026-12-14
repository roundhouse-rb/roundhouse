//! Emitted-program regression (kept out of tests/emit_and_run.rs so
//! concurrent appends there do not conflict). Same harness.
//!
//! On the ruby family a record built bare, which is how every hydration
//! path starts one (`Model.new`, then a writer per column), allocates
//! itself alone: no error list, which CRuby makes when one is first read
//! (the overlay's `Base#initialize`), and no String per column: a column
//! that `attrs` does not name starts as a shared frozen `""`
//! (src/lower/lazy_model_state.rs), which the hydration writers then
//! replace. Those blanks were 120 of 3,258 objects per request on
//! campfire's room page.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn a_bare_record_makes_no_string_per_column() {
    // Measure the allocation contract independently of the constructor's shape.
    emit_and_run::real_blog()
        .run_ruby(
            r##"
3.times { Article.new }
before = GC.stat(:total_allocated_objects)
1000.times { Article.new }
per = (GC.stat(:total_allocated_objects) - before) / 1000.0
# The record alone: `errors` and `error_details` are made when one is first read.
raise "#{per} objects per Article.new, want 1" unless per.round == 1

bad = Article.new(title: "", body: "")
raise "an invalid record passed" if bad.valid?
raise "messages: #{bad.errors.inspect}" if bad.errors.empty?
raise "details: #{bad.error_details.inspect}" unless bad.error_details.length == bad.errors.length
raise "save of an invalid record" if bad.save

Article.delete_all
Article.create!(title: "Saved", body: "Long enough body")
loaded = Article.first
raise "loaded: #{loaded.errors.inspect}" unless loaded.errors.empty? && loaded.valid?
loaded.title = ""
raise "an emptied title passed" if loaded.valid?
raise "loaded messages" if loaded.errors.empty?
puts "bare"
"##,
        )
        .assert_passes();
}
