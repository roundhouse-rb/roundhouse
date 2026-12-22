//! `Float#rationalize` / `Integer#rationalize` / `#to_r` answer CRuby's and Spinel's own Rational, which the
//! Ruby family carries through arithmetic and back with `to_f`; strict targets report the call.

use super::emit_and_run;

const STOCK: &str = r##"class Stock
  def self.moved(from, to)
    (to.to_f.rationalize - from.rationalize).to_f
  end

  def self.sum(a, b)
    (a.to_r + b.rationalize).to_f
  end

  def self.mixed(a)
    (a.to_r + 0.5).round(2)
  end

  def self.ops(a)
    r = a.to_r
    "#{(-r).to_s} #{(r ** 2).to_s} #{(r % 1).to_s} #{(r % 0.75).round(2)}"
  end

  def self.again(a)
    a.rationalize.rationalize.to_s
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/stock.rb", STOCK)
}

const ASSERTIONS: &str = r##"got = [Stock.moved(0.1, 0.3), Stock.sum(1.5, 2), 0.1.rationalize.to_s, Stock.mixed(1), Stock.again(0.5), Stock.ops(2)]
raise got.inspect unless got == [0.2, 3.5, "1/10", 1.5, "1/2", "-2/1 4/1 0/1 0.5"]
puts "rationalize passed"
"##;

#[test]
fn rationalize_runs() {
    let run = app().run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("rationalize passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn rationalize_runs_on_spinel() {
    let run = app().run_spinel(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("rationalize passed"), "{}", run.stdout);
}

#[test]
fn rationalize_is_reported_on_a_strict_target() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("Numeric#rationalize")), "{errors:#?}");
}
