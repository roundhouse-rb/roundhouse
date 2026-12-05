//! A form control's default `id` comes from its name through `sanitize_to_id`: "]" dropped, every
//! character outside [-a-zA-Z0-9:.] made "_". The shared body (view_helpers_ext.rb) walks the name
//! a character at a time and adds two new Strings per character; Campfire's POST of a message renders
//! controls whose names make about 220 of them. On CRuby it is Rails' own `delete("]").tr(...)`, and
//! the answer is the walk's: the same characters, in UTF-8.

use super::emit_and_run;

#[test]
fn a_control_id_is_written_without_a_string_per_character() {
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
V = ActionView::ViewHelpers
name = "message[attachment_attributes][0][body]"
V.sanitize_to_id(name)
empty = GC.stat(:total_allocated_objects)
100.times { nil }
empty = GC.stat(:total_allocated_objects) - empty
before = GC.stat(:total_allocated_objects)
100.times { V.sanitize_to_id(name) }
per = (GC.stat(:total_allocated_objects) - before - empty) / 100.0
raise "an id from a #{name.length}-character name allocates #{per} objects, want at most 3" if per > 3

walk = V.method(:sanitize_to_id_walk)
class SubString < String; end
samples = [
  name, "", "]", "]]]", "tags[foo]", "a b\tc", "dots.and:colons-dash_under", "café[☃]",
  "\xff\xfe[x]".dup.force_encoding(Encoding::UTF_8), "\xe9t\xe9[1]".dup.force_encoding(Encoding::ISO_8859_1),
  "bin\x00\x80]".b, "ascii[0]".b, "us[1]".dup.force_encoding(Encoding::US_ASCII),
  "wide[0]".encode(Encoding::UTF_16LE), SubString.new("sub[1]"), :symbol_name, "frozen[2]".freeze,
  (0..127).map(&:chr).join,
]
samples.each do |v|
  want = begin
    r = walk.call(v)
    [:ok, r, r.encoding, r.frozen?]
  rescue => e
    [:raise, e.class]
  end
  got = begin
    r = V.sanitize_to_id(v)
    [:ok, r, r.encoding, r.frozen?]
  rescue => e
    [:raise, e.class]
  end
  raise "sanitize_to_id(#{v.inspect}) answered #{got.inspect}, the walk #{want.inspect}" unless got == want
end
raise "a nil name" unless (begin; V.sanitize_to_id(nil); false; rescue NoMethodError; true; end)
puts "ok"
"##,
        )
        .assert_passes();
}
