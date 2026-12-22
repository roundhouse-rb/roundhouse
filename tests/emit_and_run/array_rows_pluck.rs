//! ActiveSupport's `Enumerable#pluck` over an Array of Arrays (`pairs.pluck(0)`): `map { |row| row[0] }`, nil for
//! a row shorter than the index.

use super::emit_and_run;

const PAIRS: &str = r##"class Pairs
  def self.firsts(rows)
    rows.pluck(0)
  end

  def self.seconds
    [["a", "b"], ["c", "d"], ["e"]].pluck(1)
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/pairs.rb", PAIRS)
}

const ASSERTIONS: &str = r##"got = [Pairs.firsts([["x", "y"], ["z", "w"]]), Pairs.seconds]
raise got.inspect unless got == [["x", "z"], ["b", "d", nil]]
puts "rows pluck passed"
"##;

#[test]
fn rows_pluck_runs() {
    let run = app().run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("rows pluck passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn rows_pluck_runs_on_spinel() {
    let run = app().run_spinel(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("rows pluck passed"), "{}", run.stdout);
}
