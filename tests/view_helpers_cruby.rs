//! The CRuby overlay's `action_view_helpers_cruby.rb` respells four
//! shared ViewHelpers methods (`boolean_attr?`, `needs_url_escape?`,
//! `xml_name_escape`, `render_attrs`) for speed. Its contract is the shared bodies' output,
//! byte for byte: this drives both over generated inputs (every boolean
//! attribute name and near misses, every escape character, attribute
//! names that are not XML names, nested data hashes, nil and "false"
//! values) and compares.

use std::path::Path;
use std::process::Command;

#[test]
fn cruby_view_helper_spellings_match_the_shared_bodies() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require_relative "runtime/ruby/action_view/view_helpers"
VH = ActionView::ViewHelpers
shared = {}
%i[boolean_attr? needs_url_escape? xml_name_escape render_attrs].each { |m| shared[m] = VH.method(m) }
# The shared render_attrs calls boolean_attr? and xml_name_escape by name; keep the shared ones
# reachable for it while the overlay's is installed.
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_helpers_cruby"
overlay = {}
%i[boolean_attr? needs_url_escape? xml_name_escape render_attrs].each { |m| overlay[m] = VH.method(m) }

names = VH::BOOLEAN_ATTRIBUTE_SET.keys + %w[class id href data aria hiddenx Hidden disable checkedd type value]
names.each do |n|
  a = shared[:boolean_attr?].call(n)
  b = overlay[:boolean_attr?].call(n)
  raise "boolean_attr?(#{n.inspect}) #{a} vs #{b}" unless a == b
end
raise "set lost an entry" unless VH::BOOLEAN_ATTRIBUTE_SET.size == 45

rng = Random.new(7)
alphabet = (32..126).map(&:chr) + ["\r", "\n", "\0", "é", "\t"]
2000.times do
  s = (0...rng.rand(0..12)).map { alphabet[rng.rand(alphabet.length)] }.join
  a = shared[:needs_url_escape?].call(s)
  b = overlay[:needs_url_escape?].call(s)
  raise "needs_url_escape?(#{s.inspect}) #{a} vs #{b}" unless a == b
end

name_alphabet = (32..126).map(&:chr) + ["\t", "\n", "\r", "é", "×", "·", "日"]
2000.times do
  s = (0...rng.rand(0..6)).map { name_alphabet[rng.rand(name_alphabet.length)] }.join
  a = shared[:xml_name_escape].call(s)
  b = overlay[:xml_name_escape].call(s)
  raise "xml_name_escape(#{s.inspect}) #{a.inspect} vs #{b.inspect}" unless a == b
end

values = [nil, true, false, "false", "x", "a\"b<c>&'", 0, 42, :sym, "", "é"]
keys = [:class, :id, :hidden, :disabled, :checked, :href, "title", :data_x, :open, "a b=c", :"1st", " ", "x\"y", "é"]
2000.times do
  attrs = {}
  rng.rand(0..5).times do
    k = keys[rng.rand(keys.length)]
    if rng.rand(5).zero?
      attrs[[:data, :aria][rng.rand(2)]] = (0...rng.rand(0..5)).to_h { |i| [[:foo_bar, :x, "y_z", :n, "x onmouseover=a z"][i], values[rng.rand(values.length)]] }
    else
      attrs[k] = values[rng.rand(values.length)]
    end
  end
  # Shared body, with the shared boolean_attr? (it calls by name).
  VH.define_singleton_method(:boolean_attr?, shared[:boolean_attr?])
  VH.define_singleton_method(:xml_name_escape, shared[:xml_name_escape])
  a = shared[:render_attrs].call(attrs)
  VH.define_singleton_method(:boolean_attr?, overlay[:boolean_attr?])
  VH.define_singleton_method(:xml_name_escape, overlay[:xml_name_escape])
  b = overlay[:render_attrs].call(attrs)
  raise "render_attrs(#{attrs.inspect})\n  #{a.inspect}\n  #{b.inspect}" unless a == b && a.encoding == b.encoding
end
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
        "view helper spellings diverged\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// `render_attrs` writes each attribute's name through `xml_name_escape`
/// (a regexp, a `to_s`), and a nested `data:`/`aria:` name through three
/// Strings more. An app writes the same few names on every row (Campfire's
/// sidebar: 25 tags a request), so the overlay keeps each escaped name and
/// runs the shared rule only for a name it has not seen. The attributes text
/// is the shared body's, for a name seen once, twice, or past the cap.
#[test]
fn cruby_render_attrs_escapes_an_attribute_name_once() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require_relative "runtime/ruby/action_view/view_helpers"
VH = ActionView::ViewHelpers
shared = { render_attrs: VH.method(:render_attrs), xml_name_escape: VH.method(:xml_name_escape), boolean_attr?: VH.method(:boolean_attr?) }
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_helpers_cruby"
overlay = { render_attrs: VH.method(:render_attrs), xml_name_escape: VH.method(:xml_name_escape), boolean_attr?: VH.method(:boolean_attr?) }

def with(impl)
  VH.define_singleton_method(:xml_name_escape, impl[:xml_name_escape])
  VH.define_singleton_method(:boolean_attr?, impl[:boolean_attr?])
  impl[:render_attrs].call(yield)
end

cases = [
  -> { { "aria-hidden": "true", class: "avatar", src: "/u/1" } },
  -> { { aria: { x: 1 }, data: { x: 1 } } },
  -> { { data: { user_id: 1, "x onmouseover=a z": "v" }, "a b=c": "w", " " => "blank" } },
  -> { { "title" => "t", title: "s", hidden: true, open: "false" } },
  -> { { "é" => "e", :"日" => "j", "x\"y" => "q" } },
]
count = 0
3.times do
  cases.each do |c|
    a = with(shared) { c.() }
    b = with(overlay) { c.() }
    raise "render_attrs(#{c.().inspect})\n  #{a.inspect}\n  #{b.inspect}" unless a == b && a.encoding == b.encoding
    count += 1
  end
end
key = +"mutable"
first = with(overlay) { { key => "1" } }
key << "-changed"
again = with(overlay) { { key => "1" } }
raise "a String key changed after its first use kept its old name: #{again.inspect}" unless again == with(shared) { { key => "1" } }
600.times { |i| n = with(overlay) { { "k#{i}": i } }; raise "past the cap: #{n.inspect}" unless n == %( k#{i}="#{i}") }
600.times { |i| with(overlay) { { data: { "n#{i}": i } } } }
kept = VH.instance_variable_get(:@rh_attribute_names)
nested = VH.instance_variable_get(:@rh_nested_attribute_names)
raise "the name memo kept #{kept.size} names, past its cap of 512" unless kept.size <= 512 && kept.frozen?
raise "the nested name memo kept #{nested[:data].size} names, past its cap of 512" unless nested[:data].size <= 512 && nested.frozen?
count += 1
# A String subclass equal to a kept key is a Hash hit by content; its own `to_s` names it, as in the shared body.
# The memos start empty here: the loops above filled them to the cap, where no new key is kept.
class Renamed < String
  def to_s = "renamed"
end
VH.instance_variable_set(:@rh_attribute_names, nil)
VH.instance_variable_set(:@rh_nested_attribute_names, nil)
with(overlay) { { "plain" => "1", data: { "inner" => 1 }, "outer" => { "x" => 1 } } }
kept = VH.instance_variable_get(:@rh_attribute_names)
nested = VH.instance_variable_get(:@rh_nested_attribute_names)
raise "the names to look up were not kept" unless kept.key?("plain") && kept.key?("outer") && nested[:data].key?("inner") && nested["outer"].key?("x")
[
  -> { { Renamed.new("plain") => "1" } },
  -> { { data: { Renamed.new("inner") => 1 } } },
  -> { { Renamed.new("outer") => { "x" => 1 } } },
].each do |c|
  a = with(shared) { c.() }
  b = with(overlay) { c.() }
  raise "a String subclass key took a kept key's name: render_attrs(#{c.().inspect})\n  #{a.inspect}\n  #{b.inspect}" unless a == b
end

escapes = 0
counting = overlay.merge(xml_name_escape: ->(n) { escapes += 1; overlay[:xml_name_escape].call(n) })
with(counting) { cases[0].() }
with(counting) { cases[1].() }
escapes = 0
with(counting) { cases[0].() }
with(counting) { cases[1].() }
raise "names already written were escaped again #{escapes} times, want 0" unless escapes.zero?
puts "ALL OK #{count}"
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
        stdout.contains("ALL OK 16"),
        "render_attrs diverged or escaped a seen name again\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// `escape_segment` writes every path param of a route helper (Campfire's
/// avatar path, once per rendered message). The shared body builds its
/// answer a byte at a time; the overlay's must answer the same String
/// (value, encoding, frozen?) on any bytes, and copy a segment with
/// nothing to escape in one allocation instead of three per byte.
#[test]
fn cruby_escape_segment_matches_the_shared_body_and_copies_a_plain_segment_once() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require_relative "runtime/ruby/action_view/view_helpers"
VH = ActionView::ViewHelpers
shared = VH.method(:escape_segment)
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_helpers_cruby"
overlay = VH.method(:escape_segment)

def same!(input, a, b)
  ok = a == b && a.encoding == b.encoding && a.frozen? == b.frozen? && a.class == b.class
  raise "escape_segment(#{input.inspect}) #{a.inspect}/#{a.encoding}/#{a.frozen?}/#{a.class} vs #{b.inspect}/#{b.encoding}/#{b.frozen?}/#{b.class}" unless ok
end
# A String subclass in (an html_safe buffer, say) is a plain String out, as from the shared body: an answer that kept
# the subclass would keep its html_safe flag and skip the escaping the view gives a URL.
class SegmentSub < String; end

rng = Random.new(11)
alphabet = (0..255).map { |b| b.chr(Encoding::BINARY) }
fixed = ["", "a", "a/b", "a b", "@:!$&'()*+,;=", "-._~", "%", "é", "日本", "\xff\xfe".b,
         "eyJfcmFpbHMiOnsiZGF0YSI6MX19--0123456789abcdef0123456789abcdef01234567"]
fixed += fixed.map { |s| s.dup.force_encoding(Encoding::US_ASCII) }
fixed += fixed.map { |s| s.dup.force_encoding(Encoding::BINARY) }
fixed += ["a", "a&b", "a b", "é"].map { |s| SegmentSub.new(s) }
fixed += fixed.map(&:freeze)
inputs = fixed + (1..3000).map { (0...rng.rand(0..20)).map { alphabet[rng.rand(256)] }.join.force_encoding(Encoding::UTF_8) }
inputs.each { |s| same!(s, shared.call(s), overlay.call(s)) }

plain = "eyJfcmFpbHMiOnsiZGF0YSI6MX19--0123456789abcdef0123456789abcdef01234567".freeze
out = overlay.call(plain)
raise "a plain segment came back as the caller's own String" if out.equal?(plain)
out << "x"
raise "appending to the answer changed the caller's String" unless plain.end_with?("567")
overlay.call(plain)
# The empty loop's own objects (the measuring itself) are subtracted.
empty = GC.stat(:total_allocated_objects)
100.times { nil }
empty = GC.stat(:total_allocated_objects) - empty
before = GC.stat(:total_allocated_objects)
100.times { overlay.call(plain) }
per_call = (GC.stat(:total_allocated_objects) - before - empty) / 100.0
raise "a plain #{plain.bytesize}-byte segment allocates #{per_call} objects per call, want at most 1" if per_call > 1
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
        "escape_segment diverged or allocated per byte\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// The overlay's `submit_tag` and `form_tag` (action_view_form_builder_extras.rb)
/// write option names through `xml_name_escape`, as Rails' `tag_option`
/// does. The attribute texts are MEASURED against actionview 8.1.4
/// (`submit_tag("Go", data: { "x onmouseover=alert(1) z": "v" }, "a b=c":
/// "w")`, `form_tag("/s", "a b=c": "w")`); each is checked on its own.
#[test]
fn cruby_submit_tag_and_form_tag_escape_attribute_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require_relative "runtime/ruby/action_view/view_helpers"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_helpers_cruby"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_form_builder_extras"
VH = ActionView::ViewHelpers
# form_tag's CSRF input reads the controller layer, which is not loaded here.
VH.define_singleton_method(:csrf_token_hidden_input) { "" }
VH.define_singleton_method(:csrf_token_hidden_input_for) { |_action, _method| "" }

def expect(out, want)
  raise "missing #{want.inspect} in\n  #{out}" unless out.include?(want)
end

submit = VH.submit_tag("Go", data: { "x onmouseover=alert(1) z": "v" }, "a b=c": "w")
expect(submit, %( data-x_onmouseover_alert_1__z="v"))
expect(submit, %( a_b_c="w"))
form = VH.form_tag("/s", "a b=c": "w")
expect(form, %( a_b_c="w"))

# A name that escapes to "" is no attribute: ` ="foo onmouseover=…"`
# would read as attributes of its own.
def refute(out, bad)
  raise "unexpected #{bad.inspect} in\n  #{out}" if out.include?(bad)
end
refute(VH.submit_tag("Go", " ": "foo onmouseover=alert(1) x"), %( ="))
refute(VH.form_tag("/s", " ": "foo onmouseover=alert(1) x"), %( ="))
raise "render_attrs kept a blank name" unless VH.render_attrs({ " ": "v" }) == ""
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
        "attribute names were not escaped\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// The overlay's `form_tag` lays its attributes out as Rails'
/// `html_options_for_form` does: the caller's options as given, `multipart`
/// as a trailing `enctype`, `action` and `accept-charset` in the caller's
/// slot when named (their values replaced), then `method`. A GET form carries
/// no token; PATCH rides `_method` ahead of it. Open tags MEASURED against
/// actionview 8.1.4.1 with the same calls.
#[test]
fn cruby_form_tag_orders_and_overrides_its_attributes_as_rails_does() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require_relative "runtime/ruby/action_view/view_helpers"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_helpers_cruby"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_form_builder_extras"
VH = ActionView::ViewHelpers
VH.define_singleton_method(:csrf_token_hidden_input_for) { |action, method| "<token #{action} #{method}>" }

def expect_start(out, want)
  raise "#{out.inspect} does not start with #{want.inspect}" unless out.start_with?(want)
end

get = VH.form_tag("/x", method: :get, class: "c")
raise get unless get == %(<form class="c" action="/x" accept-charset="UTF-8" method="get"></form>)
patch = VH.form_tag("/x", class: "c", action: "/y", method: :patch)
expect_start(patch, %(<form class="c" action="/x" accept-charset="UTF-8" method="post"><input type="hidden" name="_method" value="patch"))
raise patch unless patch.end_with?("><token /x patch></form>")
multi = VH.form_tag("/x", id: "i", enctype: "text/plain", multipart: true, "accept-charset": "x")
expect_start(multi, %(<form id="i" enctype="multipart/form-data" accept-charset="UTF-8" action="/x" method="post"><token /x post>))
# Rails' method_tag writes the verb through tag(), escaped.
quoted = VH.form_tag("/x", method: %(pa"tch))
raise quoted unless quoted.include?(%(name="_method" value="pa&quot;tch"))
# The action is fixed before the block runs; the token reads the same copy.
url = +"/before"
held = VH.form_tag(url) { url.replace("/after"); "" }
raise held unless held == %(<form action="/before" accept-charset="UTF-8" method="post"><token /before post></form>)
puts "ALL OK"
"##;
    let out = Command::new("ruby").arg("-e").arg(script).current_dir(root).output().expect("ruby is on PATH");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("ALL OK"), "=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}");
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// `image_tag(src, <literal options>)` with a per-call src is lowered to
/// `image_tag_around(HEAD, src, TAIL)`, its halves built once per process by
/// `image_tag_head` / `image_tag_tail` (`hoist_constants::split_image_tag`).
/// The halves are `image_tag`'s own answer cut at a marked src, so the whole
/// tag is `image_tag`'s, byte for byte, class and encoding: for an `alt` with
/// every character to escape, `size:` as "16x16", "16" and 16, `size:` beside
/// a given `width:`, a `src:` option (it keeps its place), `data:` and `aria:`
/// keys, a nil and a boolean option, no option; for srcs to escape, relative,
/// absolute and html_safe (which the CRuby escape leaves alone). Per call the
/// split makes two Strings, the escaped src and the tag, where `image_tag`
/// makes its attribute Hash and every attribute again.
#[test]
fn cruby_image_tag_around_its_constant_halves_is_image_tags_tag() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require "cgi"
require_relative "runtime/ruby/action_view/view_helpers"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_core_ext"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_safe_buffer"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_helpers_cruby"
VH = ActionView::ViewHelpers
options = [
  { alt: %q('"<>&) }, { size: "16x16" }, { size: "16" }, { size: 16 }, { size: 20, aria: { hidden: "true" } },
  { aria: { hidden: "true", label: %q(Ban <b> & "y") }, data: { upload_preview_target: "image", user_id: 7 } },
  { class: "avatar", src: "/given.png", alt: "a" }, { width: 10, size: "16x24", height: 5 }, { size: "16x24", width: 10 },
  { "data-x": "1", style: "view-transition-name: avatar-1" }, { hidden: true, alt: nil }, { "src" => "s", role: "presentation" }, {},
  { data: { fallback: "/x/fallback.png" }, alt: "/" },
]
srcs = ["/users/1/avatar?v=20261204&x=1", "logo.png", "https://cdn.example.com/a b.png", %q(/x"<y>&'z), "é.png",
        SafeString.new(%q(/safe"<b>&)), SafeString.new("plain.png")]
count = 0
# The cut is at the one text the lowering refuses in options (`hoist_constants::IMAGE_TAG_SRC_MARK`), never at a
# path an option holds.
raise "FAILED: the runtime cuts at #{VH::IMAGE_TAG_SRC_MARK.inspect}" unless VH::IMAGE_TAG_SRC_MARK == "/roundhouse-image-tag-src"
count += 1
options.each do |opts|
  head = VH.image_tag_head(opts)
  tail = VH.image_tag_tail(opts)
  raise "FAILED: the halves of #{opts.inspect} are not Strings" unless head.is_a?(String) && tail.is_a?(String)
  srcs.each do |src|
    want = VH.image_tag(src, opts)
    got = VH.image_tag_around(head, src, tail)
    raise "FAILED: image_tag(#{src.inspect}, #{opts.inspect})\n  want #{want.inspect}\n  got  #{got.inspect}" unless got == want
    raise "FAILED: #{src.inspect} #{opts.inspect} comes back #{got.class} in #{got.encoding}, was #{want.class} in #{want.encoding}" unless got.class == want.class && got.encoding == want.encoding
    count += 1
  end
end
head = VH.image_tag_head({ size: 20, aria: { hidden: "true" } })
tail = VH.image_tag_tail({ size: 20, aria: { hidden: "true" } })
src = "/users/1/avatar?v=20261204"
per_call = lambda do |&blk|
  200.times(&blk)
  before = GC.stat(:total_allocated_objects)
  1000.times(&blk)
  (GC.stat(:total_allocated_objects) - before).fdiv(1000)
end
around = per_call.() { VH.image_tag_around(head, src, tail) }
# The escaped src and the tag: two Strings per call.
raise "FAILED: image_tag_around makes #{around} objects per call, want 2" unless (around - 2).abs < 0.05
whole = per_call.() { VH.image_tag(src, { size: 20, aria: { hidden: "true" } }) }
raise "FAILED: image_tag makes #{whole} objects per call, the split #{around}" unless whole - around > 4
count += 1
puts "ALL OK #{count}"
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
        stdout.contains("ALL OK 100"),
        "image_tag's halves did not make its tag\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

/// The same halves through the shared bodies alone, without the CRuby overlay's
/// `render_attrs` and `escape_segment`: what Spinel runs, since the split is
/// emitted for every ruby-family target. The tag is `image_tag`'s, byte for byte.
#[test]
fn shared_image_tag_around_its_constant_halves_is_image_tags_tag() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require "cgi"
require_relative "runtime/ruby/action_view/view_helpers"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/active_support_core_ext"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/action_view_safe_buffer"
VH = ActionView::ViewHelpers
raise "FAILED: the CRuby overlay is loaded" if VH.const_defined?(:ATTRIBUTE_NAMES_CAP)
options = [
  { alt: %q('"<>&) }, { size: "16x16" }, { size: "16" }, { size: 16 }, { size: 20, aria: { hidden: "true" } },
  { aria: { hidden: "true", label: %q(Ban <b> & "y") }, data: { upload_preview_target: "image", user_id: 7 } },
  { class: "avatar", src: "/given.png", alt: "a" }, { width: 10, size: "16x24", height: 5 }, { size: "16x24", width: 10 },
  { "data-x": "1", style: "view-transition-name: avatar-1" }, { hidden: true, alt: nil }, { "src" => "s", role: "presentation" }, {},
]
srcs = ["/users/1/avatar?v=20261204&x=1", "logo.png", "https://cdn.example.com/a b.png", %q(/x"<y>&'z), "é.png",
        SafeString.new(%q(/safe"<b>&)), SafeString.new("plain.png")]
count = 0
options.each do |opts|
  head = VH.image_tag_head(opts)
  tail = VH.image_tag_tail(opts)
  srcs.each do |src|
    want = VH.image_tag(src, opts)
    got = VH.image_tag_around(head, src, tail)
    raise "FAILED: image_tag(#{src.inspect}, #{opts.inspect})\n  want #{want.inspect}\n  got  #{got.inspect}" unless got == want
    raise "FAILED: #{src.inspect} #{opts.inspect} comes back #{got.class} in #{got.encoding}, was #{want.class} in #{want.encoding}" unless got.class == want.class && got.encoding == want.encoding
    count += 1
  end
end
puts "ALL OK #{count}"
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
        stdout.contains("ALL OK 91"),
        "image_tag's halves did not make its tag through the shared bodies\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}
