//! An installed gem with a C extension the app names is carried in the Spinel tree as a spin path package, its
//! `lib/` and `ext/` as installed, and Spinel's C extension layer builds the C: the gem's Ruby and its C answer as
//! under CRuby (`Dicer.roll_twice(21)` is `"42!"` there). A gem whose extension is not C keeps the unknown-gem error.

use super::extension_gem_package_app::*;
use roundhouse::project::BuildTarget;

#[test]
fn a_c_extension_gem_is_carried_as_a_spin_package() {
    let (tree, errors) = app("dicer_native.c", C).emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("unknown gem")), "{errors:#?}");
    let package = tree.join("vendor/cext/dicer");
    for file in ["dicer.rb", "dicer/version.rb", "ext/dicer_native/extconf.rb", "ext/dicer_native/dicer_native.c", "spin.toml"] {
        assert!(package.join(file).is_file(), "missing vendor/cext/dicer/{file}");
    }
    assert!(!package.join("ext/dicer_native/Makefile").exists(), "CRuby's build output is not a source");
    let manifest = std::fs::read_to_string(tree.join("spin.toml")).unwrap();
    assert!(manifest.contains("dicer = { path = \"vendor/cext/dicer\" }"), "{manifest}");
    let model = std::fs::read_to_string(tree.join("app/models/article.rb")).unwrap();
    assert!(model.contains("require \"dicer\""), "{model}");
}

#[test]
fn a_cpp_extension_gem_keeps_the_unknown_gem_error() {
    let (tree, errors) = app("dicer_native.cc", C).emit(BuildTarget::Spinel);
    assert!(errors.iter().any(|e| e.contains("constant of an unknown gem") && e.contains("dicer")), "{errors:#?}");
    assert!(!tree.join("vendor/cext/dicer").exists());
}

#[test]
fn a_source_no_extconf_builds_does_not_count_against_the_gem() {
    let (tree, errors) = app("dicer_native.c", C)
        .write(&format!("{GEM_DIR}/ext/dicer_jruby/Helper.cc"), "int helper(void) { return 0; }\n")
        .emit(BuildTarget::Spinel);
    assert!(!errors.iter().any(|e| e.contains("unknown gem")), "{errors:#?}");
    assert!(tree.join("vendor/cext/dicer/ext/dicer_native/dicer_native.c").is_file());
}
