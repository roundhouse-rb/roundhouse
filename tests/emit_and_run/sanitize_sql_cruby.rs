//! `sanitize_sql([sql, *binds])` writes each bind where a `?` outside a quoted literal stands.
//! The shared body walks the statement one character at a time in the shape every target
//! lowers (`out = out + c`): two new Strings per character. Campfire's search builds a
//! 230-character statement per request that way, 460 objects of the search page's 6,500.
//! On CRuby a statement in ASCII is copied in pieces between its placeholders, and the
//! answer is the shared body's: the same text, encoding and frozenness, the same error.

use super::emit_and_run;

#[test]
fn a_statement_is_written_without_a_string_per_character() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby(
            r##"
# Campfire's search statement (Message.search), 230 characters and two binds.
search = "SELECT m.id, mm.user_id IS NOT NULL FROM message_search_index idx\nJOIN messages m ON m.id = idx.rowid\nLEFT JOIN memberships mm ON mm.room_id = m.room_id AND mm.user_id = ?\nWHERE idx.body MATCH ? ORDER BY idx.rowid DESC LIMIT 1000\n"
st = [search, 7, "\"coffee\"*"]
Widget.sanitize_sql(st)
empty = GC.stat(:total_allocated_objects)
100.times { nil }
empty = GC.stat(:total_allocated_objects) - empty
before = GC.stat(:total_allocated_objects)
100.times { Widget.sanitize_sql(st) }
per = (GC.stat(:total_allocated_objects) - before - empty) / 100.0
# The pieces between the placeholders, the two binds' text and the answer, not one per character.
raise "sanitizing a #{search.length}-character statement allocates #{per} objects, want at most 12" if per > 12

shared = Widget.method(:_shared_sanitize_sql)
iso = "caf\xE9".dup.force_encoding(Encoding::ISO_8859_1)
statements = [
  st,
  [search],
  [search, 1, 2, 3],
  [""],
  [nil],
  ["?"],
  ["??", 1],
  ["?", nil],
  ["? ?", true, false],
  ["x = ?", 1.5],
  ["x = ? AND y = ?", "it's", Time.utc(2026, 1, 2, 3, 4, 5)],
  ["a = 'it''s ?' AND b = ?", 1],
  ["a = \"q?\" AND b = ? AND c = '?", 2, 3],
  ["'unclosed ? quote", 1],
  ["\"unclosed ? double", 1],
  ["no placeholders at all"],
  ["? at the start and the end ?", "a", "b"],
  ["mixed 'a\"b' \"c'd\" ?", "x"],
  ["text ?", iso],
  ["text ? and ?", "é", iso],
  ["café = ?", 1],
  ["café = '?' ?", "x"],
  ["binary = ?".b, "x"],
  ["us-ascii = ?".dup.force_encoding(Encoding::US_ASCII), "é"],
  ["sym = ?".to_sym, 1],
  "a string statement ? x",
]
statements.each do |s|
  want = begin
    r = shared.call(s)
    [:ok, r, r.encoding, r.frozen?]
  rescue => e
    [:raise, e.class, e.message]
  end
  got = begin
    r = Widget.sanitize_sql(s)
    [:ok, r, r.encoding, r.frozen?]
  rescue => e
    [:raise, e.class, e.message]
  end
  raise "sanitize_sql(#{s.inspect}) answered #{got.inspect}, the shared body #{want.inspect}" unless got == want
end
raise "sanitize_sql_array took another path" unless Widget.sanitize_sql_array(st) == shared.call(st)
puts "ok"
"##,
        )
        .assert_passes();
}
