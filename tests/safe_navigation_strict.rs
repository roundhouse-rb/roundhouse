//! `&.` a strict target has no form for is an error of its emit, not a file that does not build (#938).

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/safe_navigation_app.rs"]
mod safe_navigation_app;

use roundhouse::project::BuildTarget;

const TARGETS: &[BuildTarget] = &[
    BuildTarget::Rust,
    BuildTarget::Go,
    BuildTarget::Python,
    BuildTarget::Crystal,
    BuildTarget::Elixir,
    BuildTarget::Kotlin,
    BuildTarget::Swift,
    BuildTarget::CSharp,
];

fn refusals(app: emit_and_run::Overlay, target: BuildTarget) -> Vec<String> {
    let (_, errors) = app.emit(target);
    errors.into_iter().filter(|e| e.contains("safe navigation not supported")).collect()
}

#[test]
fn every_strict_target_takes_the_supported_forms() {
    for &target in TARGETS {
        let (_, errors) = safe_navigation_app::app().emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:?}");
    }
}

#[test]
fn a_write_is_refused_where_the_receiver_is_a_copy() {
    for &target in TARGETS {
        let refused = refusals(safe_navigation_app::writes_app(), target).len();
        let copies = matches!(target, BuildTarget::Rust | BuildTarget::Go | BuildTarget::Elixir);
        assert_eq!(refused, if copies { 3 } else { 0 }, "{target:?}");
    }
}

#[test]
fn a_receiver_of_no_known_type_and_a_write_read_as_a_value_are_refused() {
    for &target in TARGETS {
        let refused = refusals(safe_navigation_app::unwritable_app(), target);
        let asks_the_value = matches!(target, BuildTarget::Python | BuildTarget::Crystal | BuildTarget::Elixir);
        assert_eq!(refused.iter().any(|e| e.contains("type is not known")), !asks_the_value, "{target:?}: {refused:?}");
        assert!(refused.iter().any(|e| e.contains("its value is read")), "{target:?}: {refused:?}");
    }
}

#[test]
fn an_element_read_with_no_nil_for_a_missing_one_is_refused() {
    let errors = |target| safe_navigation_app::element_app().emit(target).1;
    let rust = errors(BuildTarget::Rust);
    assert_eq!(rust.iter().filter(|e| e.contains("safe navigation not supported")).count(), 3, "{rust:?}");
    assert!(rust.iter().any(|e| e.contains("no nil past its end")), "{rust:?}");
    let go = errors(BuildTarget::Go);
    assert!(go.iter().any(|e| e.contains("an empty Array answers 0 or false")), "{go:?}");
    assert!(!go.iter().any(|e| e.contains("safe navigation not supported")), "{go:?}");
}
