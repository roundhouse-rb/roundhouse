//! The native half of `support/constant_only_files.rs`: the Spinel tree
//! writes a file of constants alone as the CRuby tree does, and the
//! binary prints what CRuby prints for the same files
//! (`constant_only_files_run.rs`).

use super::constant_only_files_contract as constant_only_files;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn constant_only_files_run_natively_like_cruby() {
    let run = constant_only_files::app().run_spinel_with_rbs(constant_only_files::SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.lines().collect::<Vec<_>>(), constant_only_files::EXPECTED, "native:\n{}", run.stdout);
}

/// `constant_only_files_run.rs`'s load-order case, natively: `settings.rb`
/// requires `widget.rb` just before `Copy`, and `Widget`'s class body
/// reads `Settings`, which the line above has written. Spinel runs the
/// top-level writes in the order the requires load them, as CRuby does.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_value_s_class_loads_after_the_constants_above_it_natively() {
    let run = constant_only_files::files(&[
        ("app/models/settings.rb", "Settings = 1\nCopy = Widget::VALUE\n"),
        ("app/models/widget.rb", "class Widget\n  VALUE = Settings + 1\nend\n"),
    ])
    .run_spinel_with_rbs("p [Copy, Widget::VALUE]\n");
    run.assert_passes();
    assert_eq!(run.stdout.lines().last(), Some("[2, 2]"), "{}", run.stdout);
}

/// Aliases read and called (an app exception's alias raised, a module's
/// alias called, an alias of an alias), natively; the CRuby lane asserts
/// the same line.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn aliases_read_and_called_run_natively_like_cruby() {
    let run = constant_only_files::files(&constant_only_files::ACCEPTED).run_spinel_with_rbs(constant_only_files::ACCEPTED_SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.lines().last(), Some(constant_only_files::ACCEPTED_EXPECTED), "{}", run.stdout);
}
