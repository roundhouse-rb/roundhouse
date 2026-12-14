//! The native half of `emit_and_run::gem_method_require`.

use super::gem_method_require_contract as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_gems_method_body_require_of_an_absent_library_runs_natively() {
    let run = contract::app().run_spinel(contract::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("gem method require passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_gem_class_its_constructor_never_makes_falls_back_natively() {
    let run = contract::app_with_sources().run_spinel(contract::SOURCES_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("unconstructible source passed"), "{}", run.stdout);
}

/// Run the emitted gem with and without a file supplied only at compile time.
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_locked_feature_missing_at_emit_time_is_still_a_real_require() {
    let (tree, errors) = contract::optional_features().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let driver = r#"require_relative ".roundhouse/source_gems/shelf-1.0.0/lib/shelf"
puts [Shelf::Box.kind, Shelf::Box.parser_name].join(" / ")
p Shelf::Box.runner_available?
box = Shelf::Box.new
begin
  puts box.decoder
rescue Shelf::KitError => e
  puts e.message
end
begin
  puts box.storage
rescue Shelf::KitError => e
  puts e.message
end
begin
  puts box.driver
rescue LoadError => e
  puts e.message
end
puts "ready"
if ARGV.first
  begin
    puts box.upload
  rescue ::LoadError => e
    puts e.class.name, e.message, e.path
  end
end
"#;
    std::fs::write(tree.join("driver.rb"), driver).unwrap();
    std::fs::create_dir_all(tree.join("extra/faraday")).unwrap();
    std::fs::write(tree.join("extra/faraday/multipart.rb"), "puts \"loaded\"\n").unwrap();
    let common = "box / none\nfalse\naws-eventstream\naws-sdk-s3\ninstall websocket/driver\nready\n";
    for (flags, called) in [
        (&[][..], "LoadError\ncannot load such file -- faraday/multipart\nfaraday/multipart\n"),
        (&["-I", "extra"][..], "loaded\nupload\n"),
    ] {
        let compiled = std::process::Command::new(std::env::var("SPINEL").unwrap_or("spinel".into()))
            .arg("--strict-require").args(flags).args(["driver.rb", "-o", "driver"])
            .current_dir(&tree).output().unwrap();
        assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
        for (arg, suffix) in [(None, ""), (Some("go"), called)] {
            let out = std::process::Command::new(tree.join("driver")).args(arg).current_dir(&tree).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{common}{suffix}"));
        }
    }
}
