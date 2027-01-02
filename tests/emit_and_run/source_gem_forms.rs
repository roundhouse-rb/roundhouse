//! Gems compiled from their source on Spinel where they are installed, and themselves on the ruby family.

use roundhouse::build_target::BuildTarget;

use super::source_gem_forms_app::{app, assert_answers, assertions};

#[test]
fn the_ruby_tree_answers_as_the_gems_do() {
    let Some(app) = app() else { return };
    let run = app.run_ruby(&assertions());
    run.assert_passes();
    assert_answers(&run.stdout);
}

#[test]
fn the_spinel_tree_compiles_the_gems_in_place_of_a_package() {
    let Some(app) = app() else { return };
    let (tree, errors) = app.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let read = |path: &str| std::fs::read_to_string(tree.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
    let math = read("app/models/rqrcode_core/qrmath.rb");
    assert!(math.contains("EXP_TABLE = ") && math.contains("LOG_TABLE = "), "{math}");
    assert!(!read("spin.toml").contains("rqrcode"));
    // Reached through `as_png`, which a module of the gem's defines and the gem catalog types too.
    assert!(read("app/models/chunky_png/canvas.rb").contains("def to_data_url"));
    assert!(!read("runtime/rqrcode_facade.rb").contains("require"));
    let entities = read("app/models/htmlentities.rb");
    assert!(entities.contains("\"html4\" => {") && !entities.contains("instance_eval"), "{entities}");
}

#[test]
fn a_counted_loop_answers_the_number_it_starts_at() {
    let (tree, errors) = super::emit_and_run::empty_app()
        .write(
            "app/models/counted.rb",
            "class Counted\n  def up = 3.upto(5) { |n| n }\n  def down = 5.downto(3) { |n| n }\n  def by = 1.step(9, 2) { |n| n }\n  def chained = 1.upto(3).map { |n| n * 2 }\nend\n",
        )
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let rbs = std::fs::read_to_string(tree.join("app/models/counted.rbs")).unwrap();
    for method in ["up", "down", "by"] {
        assert!(rbs.contains(&format!("def {method}: () -> Integer\n")), "{rbs}");
    }
    assert!(rbs.contains("def chained: () -> Array[Integer]"), "{rbs}");
}
