//! A job argument's String is written into its payload as JSON text (`ActiveJob::Arguments.str`):
//! the shared body (runtime/spinel/active_job_serialization.rb) walks it a byte at a time and
//! appends each with `Integer#chr`, a new String per byte. Campfire's POST of a message enqueues its
//! broadcast and push jobs, whose payloads write record ids, class names and the rendered partials'
//! locals: about 280 Strings per POST. On CRuby the bytes the walk would escape are replaced in one
//! pass, with the escapes read off the walk itself; the text is the walk's, byte for byte.

use super::emit_and_run;

#[test]
fn a_job_argument_string_is_written_without_a_string_per_byte() {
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
A = ActiveJob::Arguments
gid = "gid://campfire/Message/123456"
A.str(gid)
empty = GC.stat(:total_allocated_objects)
100.times { nil }
empty = GC.stat(:total_allocated_objects) - empty
before = GC.stat(:total_allocated_objects)
100.times { A.str(gid) }
per = (GC.stat(:total_allocated_objects) - before - empty) / 100.0
raise "writing a #{gid.bytesize}-byte argument allocates #{per} objects, want at most 2" if per > 2

walk = A.method(:str_walk)
samples = [
  "", "plain", gid, "say \"hi\"", "back\\slash", "tab\tnew\nline\rret", "\b\f\u0001\u001f\u007f",
  "café ☃ \u{1F600}", "<b>&amp;</b>", "\xff\xfe broken".dup.force_encoding(Encoding::UTF_8),
  "\xe9t\xe9".dup.force_encoding(Encoding::ISO_8859_1), "bin\x00\x80".b, "ascii".b,
  "us".dup.force_encoding(Encoding::US_ASCII), :symbol, 42, 1.5, nil, Time.utc(2026, 1, 2).iso8601(9),
  (0..255).map(&:chr).join.b,
]
samples.each do |v|
  want = walk.call(v)
  got = A.str(v)
  raise "str(#{v.inspect}) wrote #{got.inspect} (#{got.encoding}), the walk #{want.inspect} (#{want.encoding})" unless got.bytes == want.bytes && got.encoding == want.encoding
  raise "str(#{v.inspect}) answered a frozen String" if got.frozen? != want.frozen?
end
payload = ActiveJob::Payload.build("TouchJob", "default", A.list([A.str("he said \"ok\"\n"), A.str(gid)]))
raise "the payload does not read back: #{payload}" unless JSON.parse(payload)["arguments"] == ["he said \"ok\"\n", gid]
puts "ok"
"##,
        )
        .assert_passes();
}
