//! `ActionDispatch::RequestBody#read(length)` answers what `StringIO`
//! (Rack's input) answers, read for read, on ASCII, multibyte and empty
//! bodies. Run under CRuby against the runtime file itself, so the
//! contract is checked twice: once on `StringIO`, which proves the
//! expected values, and once on the runtime class. The native run is
//! `tests/request_body_read_length_spinel.rs`.

#[path = "support/request_body_read_length.rs"]
mod contract;

use std::path::Path;
use std::process::Command;

fn run(make: &str) -> std::process::Output {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = format!(
        "# encoding: utf-8\nrequire \"stringio\"\nrequire {:?}\n{}\n{}",
        root.join("runtime/ruby/action_dispatch/request.rb").display().to_string(),
        contract::SOURCE,
        contract::assertions(make)
    );
    Command::new("ruby").arg("-e").arg(script).output().expect("ruby is on PATH")
}

fn assert_contract(make: &str) {
    let out = run(make);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("request body read contract passed"),
        "{make}:\n=== stdout ===\n{stdout}\n=== stderr ===\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn string_io_answers_the_expected_reads() {
    assert_contract("StringIO.new");
}

#[test]
fn the_runtime_request_body_reads_as_string_io_does() {
    assert_contract("ActionDispatch::RequestBody.new");
}

/// `StringIO` tags a bounded read (`read(n)`, `read(0)`) ASCII-8BIT and
/// an unbounded one with the body's own encoding. The contract above
/// compares bytes only, so the tags are checked here: a bounded read can
/// end inside a character, and a UTF-8 tag on that fragment makes it an
/// invalid String that a regex match raises on. None of them is frozen.
#[test]
fn bounded_reads_are_tagged_binary_as_string_io_tags_them() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = format!(
        r#"# encoding: utf-8
require "stringio"
require {:?}
def tags(body)
  [body.read(2), body.read(0), body.read(nil), body.read(0), body.read].map {{ |s| s.encoding.to_s + (s.frozen? ? " frozen" : "") }}
end
expected = tags(StringIO.new("añb€c"))
actual = tags(ActionDispatch::RequestBody.new("añb€c"))
raise "tags #{{actual.inspect}}, StringIO #{{expected.inspect}}" unless actual == expected
raise "StringIO tags #{{expected.inspect}}" unless expected == ["ASCII-8BIT", "ASCII-8BIT", "UTF-8", "ASCII-8BIT", "UTF-8"]
puts "tags match"
"#,
        root.join("runtime/ruby/action_dispatch/request.rb").display().to_string()
    );
    let out = Command::new("ruby").arg("-e").arg(script).output().expect("ruby is on PATH");
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("tags match"),
        "=== stdout ===\n{}\n=== stderr ===\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
