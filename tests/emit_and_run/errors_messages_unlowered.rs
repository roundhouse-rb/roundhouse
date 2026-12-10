//! `record.errors.messages` read from code the compiler does not lower
//! (an RSpec spec run against the emitted app, a gem's helper) answers
//! Rails' Hash of each attribute's messages, with `[]` for an attribute
//! without errors. The CRuby accumulator answered only `[]`, so the read
//! raised NoMethodError. The script below runs as written, unlowered;
//! the expected values are ActiveRecord 8.1.4's answers.
//!
//! CRuby only: the accumulator's reader is the Ruby target's overlay, and
//! a Spinel program has no unlowered code to read it from (a lowered
//! `errors.messages` is `ActiveSupport.errors_messages` on every target).

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/memo.rb", r##"class Memo < ApplicationRecord
  validates :body, presence: true, length: { maximum: 5 }
  validate :heading_or_body

  def heading_or_body
    errors.add(:base, "needs a heading") if heading.to_s.empty?
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "memos", force: :cascade do |t|
    t.string "heading"
    t.string "body"
    t.datetime "updated_at"
  end
end
"##)
}

const SCRIPT: &str = "def check(label, ok)\n  raise \"#{label} differs from Rails\" unless ok\nend\nblank = Memo.new(body: \"\")\nblank.valid?\nlong = Memo.new(heading: \"h\", body: \"toolong\")\nlong.valid?\n# Rails: {body: [\"can't be blank\"], base: [\"needs a heading\"]}, [\"is too long (maximum is 5 characters)\"], [], true\ncheck(\"messages\", blank.errors.messages == { body: [\"can't be blank\"], base: [\"needs a heading\"] })\ncheck(\"messages dig\", long.errors.messages.dig(:body) == [\"is too long (maximum is 5 characters)\"])\ncheck(\"messages of a clean attribute\", long.errors.messages[:heading] == [])\ncheck(\"messages frozen\", long.errors.messages.frozen?)\ncheck(\"of_kind? symbol hit\", blank.errors.of_kind?(:body, :blank))\ncheck(\"of_kind? symbol miss\", !blank.errors.of_kind?(:body, :taken))\ncheck(\"of_kind? string hit\", blank.errors.of_kind?(:base, \"needs a heading\"))\ncheck(\"of_kind? string miss\", !blank.errors.of_kind?(:base, \"other\"))\ncheck(\"added? symbol hit\", blank.errors.added?(:body, :blank))\ncheck(\"added? string hit\", blank.errors.added?(:base, \"needs a heading\"))\ncheck(\"added? string hit with options\", long.errors.added?(:body, \"is too long (maximum is 5 characters)\"))\ncheck(\"added? with options is not optionless\", !long.errors.added?(:body, :too_long))\ncheck(\"of_kind? ignores options\", long.errors.of_kind?(:body, :too_long))\nputs \"probe passed\"\n";

#[test]
fn errors_messages_read_from_unlowered_code_answers_rails_hash() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

#[test]
fn record_invalid_errors_of_kind_lowers_and_runs_in_emitted_code() {
    let run = app()
        .write(
            "app/services/memo_saver.rb",
            r##"class MemoSaver
  def self.save_blank_kind
    Memo.create!(heading: "ok", body: "")
    "saved"
  rescue ActiveRecord::RecordInvalid => e
    e.record.errors.of_kind?(:body, :blank) ? "blank" : "other"
  end

  def self.encode_unescaped
    rows = [ { "tag" => "<b>&</b>" } ]
    rows.to_json(escape: false)
  end

  def self.encode_untyped(value)
    value.to_json(escape: false)
  end

  def self.encode_nan_hash
    h = { x: Float::NAN, y: 1.5 }
    h.to_json(escape: false)
  end

  def self.encode_nan_nested_union
    xs = [[Float::NAN], nil]
    xs.to_json(escape: false)
  end

  def self.encode_time_hash
    h = { at: Time.utc(2026, 1, 2, 3, 4, 5) }
    h.to_json(escape: false)
  end

  def self.update_string_keys_with_touch(memo)
    memo.update_columns({ "body" => "new!" }.merge(touch: true))
    memo.update_column("heading", "fresh")
  end
end
"##,
        )
        .run_ruby(
            r##"kind = MemoSaver.save_blank_kind
raise "expected blank, got #{kind.inspect}" unless kind == "blank"
json = MemoSaver.encode_unescaped
raise "expected unescaped json, got #{json.inspect}" unless json == '[{"tag":"<b>&</b>"}]'
untyped_json = MemoSaver.encode_untyped([{ "html" => "<a>&</a>" }])
raise "expected untyped unescaped json, got #{untyped_json.inspect}" unless untyped_json == '[{"html":"<a>&</a>"}]'
custom_obj = Class.new { def ==(_); true; end; def to_json(*); '{"custom":true}'; end }.new
custom_json = MemoSaver.encode_untyped(custom_obj)
raise "expected custom to_json, got #{custom_json.inspect}" unless custom_json == '{"custom":true}'
nested_custom_json = MemoSaver.encode_untyped([custom_obj, Float::NAN])
raise "expected nested custom to_json, got #{nested_custom_json.inspect}" unless nested_custom_json == '[{"custom":true},null]'
zero_arg_obj = Class.new { def to_json; '{"zero":1}'; end }.new
raise "expected zero-arg custom to_json" unless MemoSaver.encode_untyped(zero_arg_obj) == '{"zero":1}'
raising_calls = 0
raising_obj = Class.new do
  define_method(:to_json) { |*| raising_calls += 1; raise ArgumentError, "inner boom" }
end.new
begin
  MemoSaver.encode_untyped(raising_obj)
  raise "expected inner ArgumentError to propagate"
rescue ArgumentError => e
  raise "wrong error: #{e.message}" unless e.message == "inner boom" && raising_calls == 1
end
nan_json = MemoSaver.encode_nan_hash
raise "expected null for NaN, got #{nan_json.inspect}" unless nan_json == '{"x":null,"y":1.5}'
union_json = MemoSaver.encode_nan_nested_union
raise "expected [[null],null], got #{union_json.inspect}" unless union_json == '[[null],null]'
time_json = MemoSaver.encode_time_hash
raise "expected ISO-8601 time json, got #{time_json.inspect}" unless time_json.include?("2026-01-02T03:04:05")
r_pipe, w_pipe = IO.pipe
w_pipe.write("pipe-body")
w_pipe.close
pipe_req = ActionDispatch::Request.new("rack.input" => r_pipe)
raise "expected pipe raw_post, got #{pipe_req.raw_post.inspect}" unless pipe_req.raw_post == "pipe-body"
raise "expected cached body after pipe raw_post, got #{pipe_req.body.read.inspect}" unless pipe_req.body.read == "pipe-body"
r_pipe.close
memo = Memo.create!(heading: "old", body: "init")
memo.update_columns(updated_at: "2020-01-01 00:00:00")
MemoSaver.update_string_keys_with_touch(memo)
raise "expected in-memory string-key body update, got #{memo.body.inspect}" unless memo.body == "new!"
raise "expected in-memory string-key heading update, got #{memo.heading.inspect}" unless memo.heading == "fresh"
reloaded = Memo.find(memo.id)
raise "expected persisted body, got #{reloaded.body.inspect}" unless reloaded.body == "new!"
raise "expected persisted heading, got #{reloaded.heading.inspect}" unless reloaded.heading == "fresh"
raise "expected non-empty updated_at to be touched, got #{reloaded.updated_at.inspect}" if reloaded.updated_at.nil? || reloaded.updated_at.to_s.empty? || reloaded.updated_at.to_s.start_with?("2020-01-01")
puts "record_invalid and to_json(escape: false) passed"
"##,
        );
    run.assert_passes();
    assert!(
        run.stdout.contains("record_invalid and to_json(escape: false) passed"),
        "{}",
        run.stdout
    );
}
