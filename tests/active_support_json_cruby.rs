//! The CRuby overlay's ActiveSupport::JSON fast path
//! (ruby_overlay/runtime/active_support_json_cruby.rb) writes the same
//! document as the shared encoder for every value: the C generator's
//! strict mode for JSON-native values, the shared `jsonable` walk for
//! everything strict mode refuses.

use std::path::Path;
use std::process::Command;

#[path = "support/prerequisite.rs"]
mod prerequisite;

#[test]
fn the_overlay_encoder_writes_the_shared_encoders_document() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require "json"
require_relative "runtime/ruby/json_builder"
require_relative "runtime/ruby/active_support_ext"
J = ActiveSupport::JSON
shared = J.method(:encode)
shared_plain = J.method(:encode_without_escape)
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_json_cruby"

class SafeText < String
  def to_json(*) = "\"SAFE\""
end
class Bag < Hash; end
bag = Bag.new; bag["k"] = "v"
values = [
  nil, true, 1, 2**70, 1.5, "<b>&</b> ", :sym, [], {},
  [{ "body" => "<div>x &amp; y</div>", "id" => 7, "n" => nil }, { a: :b }, [1, [2, [3]]]],
  { 1 => "integer key" }, [Float::NAN], [Float::INFINITY], [Time.utc(2026, 10, 22, 1, 2, 3, 456789)],
  [SafeText.new("<x>")], [bag],
]
values.each do |v|
  raise "encode differs for #{v.inspect}" unless J.encode(v) == shared.call(v)
  raise "encode_without_escape differs for #{v.inspect}" unless J.encode_without_escape(v) == shared_plain.call(v)
end
raise "escaping lost" unless J.encode(["<"]) == '["<"]'.gsub("<", "\\u003c")
raise "escape: false failed" unless J.encode(["<a>&"], escape: false) == '["<a>&"]'
raise "string key escape: false must keep Rails escaping" unless J.encode(["<"], { "escape" => false }) == '["\u003c"]'
raise "escape: true failed" unless J.encode(["<"], escape: true) == '["\u003c"]'
begin
  J.encode({ name: "Ada", secret: "x" }, only: [:name])
  raise "only: option should be rejected"
rescue ArgumentError
end
begin
  J.encode({ name: "Ada", secret: "x" }, except: [:secret])
  raise "except: option should be rejected"
rescue ArgumentError
end

# What neither path models still raises, the same error.
[Object.new, [Object.new]].each do |v|
  begin
    J.encode(v)
    raise "#{v.inspect} encoded"
  rescue ArgumentError
  end
end

# The fast path is taken: a native value never reaches the walk.
walks = 0
J.singleton_class.prepend(Module.new { define_method(:jsonable) { |x| walks += 1; super(x) } })
J.encode([{ "a" => "<b>", "n" => 1 }])
raise "a native value took the walk" unless walks == 0
J.encode([Time.utc(2026)])
raise "a Time skipped the walk" unless walks > 0
puts "ALL OK"
"##;
    let out = Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(root)
        .output()
        .expect("ruby is on PATH");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "overlay JSON encoder failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// A document with none of `<`, `>`, `&` in it is the answer as generated:
/// the escaping pass, which would copy it unchanged, is not run. What comes
/// back is still a String of the caller's own (unfrozen, another object at
/// every call) with the bytes and the encoding the escaping pass gives.
#[test]
fn a_document_with_nothing_to_escape_is_not_copied() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require "json"
require_relative "runtime/ruby/json_builder"
require_relative "runtime/ruby/active_support_ext"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_json_cruby"
J = ActiveSupport::JSON
# The answer as it was written: the generated document through the escaping pass, every time.
reference = ->(v) { JsonBuilder.escape_html_entities(J.encode_without_escape(v)) }
plain = [nil, true, false, 0, -7, 2**70, 1.5, "", "plain", "é ü 日本", "quote \" and \\ backslash", "line\nbreak", :sym, [], {},
         [1, "two", nil, [3.5, { "k" => "v" }]], { "id" => 7, "name" => "Ada", "tags" => %w[a b] }, { a: :b },
         [Time.utc(2026, 10, 22, 1, 2, 3)], [Float::NAN], "   "]
escaped = ["<", ">", "&", "<b>&</b>", ["a<b"], { "k" => "x & y" }, { "<k>" => 1 }, "é<", [Time.utc(2026), "<"], :"a&b"]
count = 0
(plain + escaped).each do |v|
  want = reference.(v)
  got = J.encode(v)
  raise "FAILED: #{v.inspect} encodes as #{got.inspect}, was #{want.inspect}" unless got == want
  raise "FAILED: #{v.inspect} comes back in #{got.encoding}, was #{want.encoding}" unless got.encoding == want.encoding
  raise "FAILED: #{v.inspect} comes back frozen" if got.frozen?
  raise "FAILED: #{v.inspect} comes back as the same object twice" if got.equal?(J.encode(v))
  got << "!" # the caller's own String: a write to it reaches nothing else
  raise "FAILED: #{v.inspect} was changed by a write to an earlier answer" unless J.encode(v) == want
  count += 1
end
escaped.each do |v|
  raise "FAILED: #{v.inspect} kept a character to escape" if J.encode(v).match?(/[<>&]/)
  count += 1
end
# Fewer objects per call when there is nothing to escape (the copy, and what `gsub` allocates to make
# it: two on Ruby 3.4 and 4.0). When there is, the split's own: for each character the document holds,
# its pieces, their Array and the joined String, and nothing for a character it does not hold. That is
# not always fewer than the shared `gsub` makes (on Ruby 4.0 one fewer for `{"k":"x & y"}`, two more for
# `"<b>"`, five more for `"<b>&</b>"`): the split and join are kept for their time, a fifth of the gsub's.
per_call = lambda do |encoder, v|
  200.times { encoder.(v) }
  before = GC.stat(:total_allocated_objects)
  1000.times { encoder.(v) }
  (GC.stat(:total_allocated_objects) - before).fdiv(1000)
end
now = ->(v) { J.encode(v) }
generated = ->(v) { J.encode_without_escape(v) }
[{ "id" => 7, "name" => "Ada" }, "plain", [1, 2, 3]].each do |v|
  saved = per_call.(reference, v) - per_call.(now, v)
  raise "FAILED: #{v.inspect} saves #{saved} objects per call, want at least 1" unless saved > 0.8
  count += 1
end
[{ "k" => "x & y" }, "<b>", "<b>&</b>", "<<<"].each do |v|
  doc = J.encode_without_escape(v)
  want = ["<", ">", "&"].sum { |c| doc.include?(c) ? doc.count(c) + 1 + 2 : 0 }
  extra = per_call.(now, v) - per_call.(generated, v)
  raise "FAILED: escaping #{v.inspect} costs #{extra} objects per call, want #{want}" unless (extra - want).abs < 0.2
  count += 1
end
puts "ALL OK #{count}"
"##;
    let Some(output) = prerequisite::output_of(Command::new("ruby").args(["-e", script]).current_dir(root)) else {
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
    assert!(stdout.contains("ALL OK 48"), "{stdout}");
}

/// The overlay looks for `<`, `>` and `&` without a regexp. The shared
/// pattern is an ASCII regexp, and CRuby builds it again for a document in
/// another encoding: once a fragment key's document held a non-ASCII
/// character, every encode paid that (1.6 us for a 515-byte document, where
/// three `include?` take 0.09). The answer is still the escaping pass's, for
/// each of the three characters in a value, a key and a nested element.
#[test]
fn the_overlay_encoder_finds_the_characters_to_escape_without_a_regexp() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require "json"
require_relative "runtime/ruby/json_builder"
require_relative "runtime/ruby/active_support_ext"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_json_cruby"
J = ActiveSupport::JSON
reference = ->(v) { JsonBuilder.escape_html_entities(J.encode_without_escape(v)) }
count = 0
values = []
["<", ">", "&"].each do |c|
  values << "a#{c}b" << { "k#{c}" => 1 } << [1, ["x#{c}"]] << { "é" => "Zoë #{c}" } << "日本#{c}"
end
values += ["Zoë", { "name" => "Zoë" }, "plain", [1, "日本"], "", "&&&", "<>"]
J.encode("é")
values.each do |v|
  want = reference.(v)
  got = J.encode(v)
  raise "FAILED: #{v.inspect} encodes as #{got.inspect}, was #{want.inspect}" unless got == want && got.encoding == want.encoding
  count += 1
end
# Any use of a regexp counts: a Regexp's own methods, and a String method handed a Regexp (index, scan, gsub, …).
$regexp_uses = 0
$counting = false
module CountRegexpArgs
  %i[match? =~ match index rindex scan gsub gsub! sub sub! split partition rpartition slice [] start_with? end_with?].each do |m|
    define_method(m) do |*args, **kw, &blk|
      $regexp_uses += 1 if $counting && args.any? { |a| a.is_a?(Regexp) }
      kw.empty? ? super(*args, &blk) : super(*args, **kw, &blk)
    end
  end
end
String.prepend(CountRegexpArgs)
tp = TracePoint.new(:c_call) { |t| $regexp_uses += 1 if t.defined_class == Regexp }
$counting = true
tp.enable { [{ "name" => "Zoë" }, "plain", [1, "日本"], { "id" => 7 }].each { |v| J.encode(v) } }
$counting = false
matches = $regexp_uses
raise "FAILED: encoding four plain documents used a regexp #{matches} times, want 0" unless matches.zero?
count += 1
puts "ALL OK #{count}"
"##;
    let Some(output) = prerequisite::output_of(Command::new("ruby").args(["-e", script]).current_dir(root)) else {
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
    assert!(stdout.contains("ALL OK 23"), "{stdout}");
}

/// A document with `<`, `>` or `&` in it is cut at each of the three it
/// holds and joined back with that character's escape: one `split` per
/// character present, no `gsub`. The shared pass is a `gsub` with a Hash,
/// which builds and looks up a String at every match: the nine fragment-key
/// documents a campfire room page escapes (about 570 bytes, four tags each)
/// took 27-34 us that way and 6 split and joined (Ruby 4.0.9). The answer is
/// still the escaping pass's, for each character alone, all three, repeated,
/// at either end of a String, beside non-ASCII text, in keys and in values,
/// and at the very end of the document, where a String subclass's own
/// `to_json` can leave one (a split that drops trailing empty pieces would
/// lose it there).
#[test]
fn a_document_to_escape_is_split_at_each_character_it_holds() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require "json"
require_relative "runtime/ruby/json_builder"
require_relative "runtime/ruby/active_support_ext"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_json_cruby"
J = ActiveSupport::JSON
reference = ->(v) { JsonBuilder.escape_html_entities(J.encode_without_escape(v)) }
count = 0
values = ["<", ">", "&", "<<", ">>", "&&", "<>&", "&><", "a<b", "a>b", "a&b", "<b>&</b>", "x & y", "é<ü>日&本",
          { "<k>" => "&" }, { "k" => "<div>x &amp; y</div>", "id" => 7 }, [1, ["<x>"], { "&" => [">"] }],
          "<p>Zoë & co</p>", "plain", "é", ""]
values += ["<", ">", "&"].map { |c| Class.new(String) { define_method(:to_json) { |*| "\"t\"#{c}" } }.new("t") }
values.each do |v|
  want = reference.(v)
  got = J.encode(v)
  raise "FAILED: #{v.inspect} encodes as #{got.inspect}, was #{want.inspect}" unless got == want
  raise "FAILED: #{v.inspect} comes back in #{got.encoding}, was #{want.encoding}" unless got.encoding == want.encoding
  raise "FAILED: #{v.inspect} comes back frozen" if got.frozen?
  raise "FAILED: #{v.inspect} comes back as the same object twice" if got.equal?(J.encode(v))
  count += 1
end
calls = Hash.new(0)
tp = TracePoint.new(:c_call) { |t| calls[t.method_id] += 1 }
# [value, the characters its document holds]
[["a<b", 1], [{ "k" => "x & y" }, 1], ["<b>", 2], ["<<<", 1], ["<b>&</b>", 3], [{ "<k>" => "&" }, 3], ["plain", 0]].each do |v, held|
  calls.clear
  tp.enable { J.encode(v) }
  gsubs = calls[:gsub] + calls[:gsub!] + calls[:sub] + calls[:sub!]
  raise "FAILED: #{v.inspect} ran gsub/sub #{gsubs} times, want 0" unless gsubs.zero?
  raise "FAILED: #{v.inspect} was split #{calls[:split]} times, want #{held}" unless calls[:split] == held
  raise "FAILED: #{v.inspect} was joined #{calls[:join]} times, want #{held}" unless calls[:join] == held
  count += 1
end
puts "ALL OK #{count}"
"##;
    let Some(output) = prerequisite::output_of(Command::new("ruby").args(["-e", script]).current_dir(root)) else {
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
    assert!(stdout.contains("ALL OK 31"), "{stdout}");
}

/// The strict generate's options are one frozen Hash, not a new one per
/// call: `JSON.generate` copies an options Hash that is not frozen, so a
/// literal `strict: true` cost two Hashes every time. Campfire's room page
/// encodes 43 fragment-key documents. The document is the same either way.
#[test]
fn a_native_document_is_generated_without_an_options_hash_per_call() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require "json"
require_relative "runtime/ruby/json_builder"
require_relative "runtime/ruby/active_support_ext"
J = ActiveSupport::JSON
shared_plain = J.method(:encode_without_escape)
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_json_cruby"
per_call = lambda do |v|
  200.times { J.encode_without_escape(v) }
  empty = GC.stat(:total_allocated_objects)
  1000.times { nil }
  empty = GC.stat(:total_allocated_objects) - empty
  before = GC.stat(:total_allocated_objects)
  1000.times { J.encode_without_escape(v) }
  (GC.stat(:total_allocated_objects) - before - empty).fdiv(1000)
end
count = 0
[{ "id" => 7, "name" => "Ada" }, "plain", [1, 2, 3], nil].each do |v|
  raise "FAILED: #{v.inspect} encodes differently" unless J.encode_without_escape(v) == shared_plain.(v)
  n = per_call.(v)
  raise "FAILED: generating #{v.inspect} allocates #{n} objects per call, want 1 (the document)" unless n < 1.2
  count += 1
end
# What strict mode refuses still takes the shared walk, with the same answer.
[[Time.utc(2026, 10, 22, 1, 2, 3)], [Float::NAN], { 1 => "integer key" }].each do |v|
  raise "FAILED: #{v.inspect} encodes differently" unless J.encode_without_escape(v) == shared_plain.(v)
  count += 1
end
# json 3 copies options that are not frozen (json 2 does not, so the count above cannot tell): the options it gets are.
given = []
JSON.singleton_class.prepend(Module.new { define_method(:generate) { |obj, opts = nil| given << opts; super(obj, opts) } })
J.encode_without_escape({ "a" => 1 })
J.encode_without_escape({ "a" => 1 })
raise "FAILED: JSON.generate gets #{given.inspect}, want one frozen options Hash" unless given.size == 2 && given.all?(&:frozen?) && given[0].equal?(given[1])
count += 1
puts "ALL OK #{count}"
"##;
    let Some(output) = prerequisite::output_of(Command::new("ruby").args(["-e", script]).current_dir(root)) else {
        return;
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
    assert!(stdout.contains("ALL OK 8"), "{stdout}");
}
