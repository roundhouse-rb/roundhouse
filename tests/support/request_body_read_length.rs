//! One `request.body.read(length)` contract for the Spinel runtime's
//! `ActionDispatch::RequestBody` (runtime/ruby/action_dispatch/request.rb),
//! shared by the CRuby check against `StringIO` and the native run.
//!
//! Rack's input is a `StringIO`, and Rails code reads it the way IO is
//! read: `read` / `read(nil)` for the rest ("" at the end), `read(n)` for
//! up to n BYTES (nil at the end), `read(0)` for "", and a negative length
//! raises ArgumentError. The runtime's reader took no length, so a gem
//! bounding a body with `request.body.read(max_bytes + 1)` raised
//! ArgumentError on the native binary. Each read is reported as its bytes,
//! so the answer does not depend on which encoding a target tags it with.

pub const SOURCE: &str = r#"class RequestBodyReadProbe
  def self.show(value)
    return "nil" if value.nil?
    value.bytes.map { |b| b.to_s }.join(".")
  end

  def self.negative(body)
    body.read(-1)
    "no error"
  rescue ArgumentError
    "ArgumentError"
  end

  def self.results(ascii, multi, empty)
    out = []
    out << show(ascii.read(4))
    out << show(ascii.read(0))
    out << show(ascii.read(100))
    out << show(ascii.read(4))
    out << show(ascii.read(0))
    out << show(ascii.read)
    out << show(ascii.read(nil))
    out << ascii.eof?.to_s
    out << ascii.rewind.to_s
    out << ascii.eof?.to_s
    out << show(ascii.read(nil))
    out << negative(ascii)
    out << show(multi.read(2))
    out << show(multi.read(3))
    out << multi.eof?.to_s
    out << show(multi.read)
    out << show(multi.read(1))
    out << multi.eof?.to_s
    multi.rewind
    out << show(multi.read(100))
    multi.rewind
    out << (multi.read == "añb€c").to_s
    out << show(empty.read(1))
    out << show(empty.read)
    out << show(empty.read(0))
    out << empty.eof?.to_s
    out
  end
end
"#;

/// What `StringIO` answers for the same reads, byte for byte.
pub const EXPECTED: &[&str] = &[
    "97.98.99.100",
    "",
    "101.102.103.104",
    "nil",
    "",
    "",
    "",
    "true",
    "0",
    "false",
    "97.98.99.100.101.102.103.104",
    "ArgumentError",
    "97.195",
    "177.98.226",
    "false",
    "130.172.99",
    "nil",
    "true",
    "97.195.177.98.226.130.172.99",
    "true",
    "nil",
    "",
    "",
    "true",
];

/// The script that runs the probe over three bodies built by `make` and
/// prints one line per read, then checks them against [`EXPECTED`].
pub fn assertions(make: &str) -> String {
    let expected = EXPECTED.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>().join(", ");
    format!(
        r#"actual = RequestBodyReadProbe.results({make}("abcdefgh"), {make}("añb€c"), {make}(""))
expected = [{expected}]
raise "read(length) parity: #{{actual.inspect}}" unless actual == expected
puts "request body read contract passed"
"#
    )
}
