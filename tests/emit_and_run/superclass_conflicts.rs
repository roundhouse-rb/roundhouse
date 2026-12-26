//! Two `lib/` files that declare one class with different superclasses (#1464): Ruby loads the one the app requires.
//! With the app's own requires, Rails 8.1.4 answers `Imaging::Processor` and "fast".

use super::emit_and_run;
use roundhouse::build_target::BuildTarget;

const AUTOLOAD: &str = "    config.autoload_lib(ignore: %w[assets tasks])\n";

fn app(autoload: &str, requires: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/application.rb", AUTOLOAD, autoload)
        .edit(
            "config/application.rb",
            "Bundler.require(*Rails.groups)\n",
            &format!(
                "Bundler.require(*Rails.groups)\nrequire_relative \"../lib/imaging/processor\"\nrequire_relative \"../lib/imaging/legacy_processor\"\n{requires}"
            ),
        )
        .write("lib/imaging/processor.rb", "module Imaging\n  class Processor\n  end\nend\n")
        .write("lib/imaging/legacy_processor.rb", "module Imaging\n  class LegacyProcessor\n  end\nend\n")
        .write(
            "lib/imaging/fast_thumbnail.rb",
            "module Imaging\n  class Thumbnail < Imaging::Processor\n    def kind\n      \"fast\"\n    end\n  end\nend\n",
        )
        .write(
            "lib/imaging/thumbnail.rb",
            "module Imaging\n  class Thumbnail < Imaging::LegacyProcessor\n    def kind\n      \"legacy\"\n    end\n\n    def legacy?\n      true\n    end\n  end\nend\n",
        )
}

const FAST: &str = "require_relative \"../lib/imaging/fast_thumbnail\"\n";
const SCRIPT: &str = "t = Imaging::Thumbnail.new\nputs \"#{Imaging::Thumbnail.superclass} #{t.kind} #{t.respond_to?(:legacy?)}\"\n";

#[test]
fn the_declaration_nothing_loads_is_left_out() {
    let run = app("", FAST).run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("Imaging::Processor fast false"), "{}", run.stdout);
}

#[test]
fn a_file_required_from_a_required_file_is_loaded() {
    let run = app("", "require_relative \"../lib/imaging\"\n")
        .write("lib/imaging.rb", "require \"imaging/thumbnail\"\n\nmodule Imaging\nend\n")
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("Imaging::LegacyProcessor legacy true"), "{}", run.stdout);
}

/// `config.ru` runs too, and a loader is the same called on `self` or on `::Kernel`.
#[test]
fn every_way_an_app_loads_a_file_is_read() {
    for requires in ["self.require_relative \"../lib/imaging/fast_thumbnail\"\n", "::Kernel.require_relative \"../lib/imaging/fast_thumbnail\"\n"] {
        let errors = app("", requires).check_errors();
        assert!(errors.is_empty(), "{requires}: {errors:#?}");
    }
    let errors = app("", "")
        .write("config.ru", "require_relative \"lib/imaging/fast_thumbnail\"\nrequire_relative \"config/environment\"\nrun Rails.application\n")
        .check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}

/// `load` runs the file it names, whatever its extension.
#[test]
fn a_loaded_file_keeps_its_extension() {
    let errors = app("", FAST)
        .write("config.ru", "load \"lib/boot.rake\"\n")
        .write("lib/boot.rake", "require_relative \"imaging/thumbnail\"\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("declared with two superclasses")), "{errors:#?}");
}

/// A changed load path decides which file a `require` finds.
#[test]
fn a_changed_load_path_leaves_the_conflict_an_error() {
    let errors = app("", &format!("$LOAD_PATH.unshift File.expand_path(\"../lib/a\", __dir__)\n{FAST}")).check_errors();
    assert!(errors.iter().any(|e| e.contains("declared with two superclasses")), "{errors:#?}");
}

/// Where both load, or the app's Ruby does not say which does, the class is refused: the tree would not load.
#[test]
fn a_conflict_between_files_that_may_both_load_is_an_error() {
    let both = format!("{FAST}require_relative \"../lib/imaging/thumbnail\"\n");
    let glob = format!("{FAST}Dir[File.expand_path(\"../lib/imaging/*.rb\", __dir__)].each {{ |file| require file }}\n");
    for (autoload, requires) in [("", both.as_str()), ("", glob.as_str()), (AUTOLOAD, FAST),
        ("    config.autoload_paths << Rails.root.join(\"lib\")\n", FAST),
        ("    config.autoload_paths << Rails.root.join(\"config\", \"..\", \"lib\")\n", FAST),
        ("    config.autoload_paths += [\"extras\", \"lib\"]\n", FAST),
        ("    config.autoload_paths += [\"extras\", 'lib']\n", FAST),
    ] {
        let errors = app(autoload, requires).check_errors();
        assert!(
            errors.iter().any(|e| {
                e.contains("`Imaging::Thumbnail` is declared with two superclasses")
                    && e.contains("lib/imaging/fast_thumbnail.rb:2")
                    && e.contains("lib/imaging/thumbnail.rb:2")
            }),
            "{autoload}{requires}: {errors:#?}"
        );
    }
}

/// One superclass written three ways is not a conflict, nor is a reopening that names none.
#[test]
fn two_spellings_of_one_superclass_are_not_a_conflict() {
    let app = || {
        app(AUTOLOAD, FAST)
            .write(
                "lib/imaging/thumbnail.rb",
                "module Imaging\n  class Thumbnail < Processor\n    def size\n      1\n    end\n  end\nend\n",
            )
            .write("lib/imaging/thumbnail_name.rb", "class Imaging::Thumbnail < ::Imaging::Processor\n  def name\n    \"n\"\n  end\nend\n")
            .write("lib/imaging/thumbnail_more.rb", "module Imaging\n  class Thumbnail\n    def more\n      2\n    end\n  end\nend\n")
    };
    assert!(app().check_errors().is_empty(), "{:#?}", app().check_errors());
    let run = app().run_ruby("t = Imaging::Thumbnail.new\nputs [t.kind, t.size, t.name, t.more].inspect\n");
    run.assert_passes();
    assert!(run.stdout.contains("[\"fast\", 1, \"n\", 2]"), "{}", run.stdout);
}

/// Not the Ruby family alone: one `class` line per name is what every target writes.
#[test]
fn the_other_targets_get_the_loaded_declaration() {
    fn read(dir: &std::path::Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).expect("the emitted tree").flatten() {
            let path = entry.path();
            if path.is_dir() {
                read(&path, out);
            } else if path.extension().is_some_and(|e| e == "ts") {
                out.push_str(&std::fs::read_to_string(&path).expect("a source"));
            }
        }
    }
    let (tree, errors) = app("", FAST).emit(BuildTarget::Typescript);
    assert!(errors.is_empty(), "{errors:#?}");
    let mut text = String::new();
    read(&tree, &mut text);
    assert!(text.contains("\"fast\"") && !text.contains("\"legacy\""));
}
