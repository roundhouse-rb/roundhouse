//! `deep_transform_*` on a Hash and on an indifferent one: what is written in place, what is left alone, and the class
//! that comes back. The expected values are ActiveSupport 8.1.4's own.

use super::emit_and_run;

const SCRIPT: &str = r##"check = ->(got, want) { raise "want #{want.inspect}, got #{got.inspect}" unless got == want }
hash = { a: { b: 1 }, l: [{ c: 2 }] }.with_indifferent_access
up = hash.deep_transform_keys(&:upcase)
check.(up, { "A" => { "B" => 1 }, "L" => [{ "C" => 2 }] })
check.(hash, { "a" => { "b" => 1 }, "l" => [{ "c" => 2 }] })
check.([up.class, up["A"].class], [ActiveSupport::HashWithIndifferentAccess] * 2)
copy = hash.deep_stringify_keys
copy["a"]["z"] = 1
check.(hash["a"], { "b" => 1 })
more = hash.deep_transform_values { |value| value + 1 }
check.([more[:a][:b], more.class, hash[:a][:b]], [2, ActiveSupport::HashWithIndifferentAccess, 1])
list = [1]
held = { a: list }
check.(held.deep_transform_values! { |value| value + 1 }.equal?(held), true)
check.(list, [2])
inner = { b: 1 }
held = { a: inner }
held.deep_transform_keys!(&:to_s)
check.([held, inner], [{ "a" => { "b" => 1 } }, { "b" => 1 }])
puts "deep transforms passed"
"##;

#[test]
fn a_deep_transform_writes_only_what_rails_writes() {
    let run = emit_and_run::real_blog().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("deep transforms passed"), "{}", run.stdout);
}
