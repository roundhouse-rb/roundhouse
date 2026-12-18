//! Active Support's `Hash#extract!` on the Ruby target: the shared
//! contract (`tests/support/hash_extract_bang.rs`) runs on the emitted
//! tree, each call goes through `ActiveSupport.hash_extract!`, and the calls
//! that are other methods keep theirs: a value with its own `extract!`
//! reached through an untyped receiver, strong params' `extract!` and
//! Jbuilder's `json.extract!`. The native run is
//! `tests/hash_extract_bang_spinel.rs`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/hash_extract_bang.rs"]
mod contract;

use roundhouse::project::BuildTarget;

#[test]
fn emitted_extract_matches_rails() {
    let run = emit_and_run::real_blog()
        .write("app/models/extract_probe.rb", contract::SOURCE)
        .run_ruby(contract::CASES);
    run.assert_passes();
    assert_eq!(run.stdout, contract::EXPECTED);
    let emitted = std::fs::read_to_string(run.emitted.join("app/models/extract_probe.rb")).expect("emitted probe");
    contract::assert_lowered(&emitted);
}

/// The helper sends a receiver that is not a plain Hash its own method.
#[test]
fn another_receivers_extract_answers_through_the_helper() {
    let run = emit_and_run::real_blog()
        .write("app/models/extract_probe.rb", contract::SOURCE)
        .write(
            "app/models/own_extract.rb",
            "class OwnExtract\n  def extract!(*keys)\n    \"own \" + keys.join(\",\")\n  end\nend\n",
        )
        .run_ruby("puts ExtractProbe.untyped(OwnExtract.new, [\"k\", \"j\"])\n");
    run.assert_passes();
    assert_eq!(run.stdout, "own k,j\n");
}

/// A BasicObject has no `instance_of?`; the helper asks the class side
/// first, so one with its own `extract!` still answers it.
#[test]
fn a_basic_object_receiver_answers_its_own_extract() {
    let run = emit_and_run::real_blog()
        .write("app/models/extract_probe.rb", contract::SOURCE)
        .write(
            "app/models/bare_extract.rb",
            "class BareExtract < BasicObject\n  def extract!(*keys)\n    \"bare \" + keys.join(\",\")\n  end\nend\n",
        )
        .run_ruby("puts ExtractProbe.untyped(BareExtract.new, [\"k\"])\n");
    run.assert_passes();
    assert_eq!(run.stdout, "bare k\n");
}

/// Only the Ruby family and Spinel ship `ActiveSupport.hash_extract!`, so
/// a strict target reports the lowered call instead of writing a call to
/// a helper it does not have.
#[test]
fn strict_targets_report_the_missing_extract_helper() {
    let source = "class TypedExtractProbe\n  def self.pulled\n    h = { \"a\" => 1, \"b\" => 2 }\n    h.extract!(\"a\")\n  end\nend\n";
    for target in [BuildTarget::Rust, BuildTarget::Typescript] {
        let (_tree, errors) = emit_and_run::empty_app().write("app/models/typed_extract_probe.rb", source).emit(target);
        assert!(
            errors.iter().any(|e| e.contains("ActiveSupport.hash_extract! is only available on the ruby family and spinel")),
            "{target:?}: {errors:?}"
        );
    }
}

/// Strong params' `extract!` and Jbuilder's are not Active Support's.
#[test]
fn params_and_jbuilder_extract_keep_their_calls() {
    let (tree, errors) = emit_and_run::real_blog()
        .edit(
            "app/controllers/articles_controller.rb",
            "  private\n",
            "  def picked\n    @article = Article.first\n    picked = params.require(:article).extract!(:title)\n    render plain: picked.to_s\n  end\n\n  private\n",
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"picked\" => \"articles#picked\"\n",
        )
        .write("app/views/articles/picked.json.jbuilder", "json.extract! @article, :id, :title\n")
        .emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let controller = std::fs::read_to_string(tree.join("app/controllers/articles_controller.rb")).expect("emitted controller");
    assert!(controller.contains("def picked"), "{controller}");
    let views: Vec<std::path::PathBuf> =
        walk(&tree.join("app/views")).into_iter().filter(|p| p.to_string_lossy().contains("picked")).collect();
    assert!(!views.is_empty(), "the picked Jbuilder view is emitted");
    let mut sources = controller;
    for view in views {
        sources.push_str(&std::fs::read_to_string(view).expect("emitted view"));
    }
    assert!(!sources.contains("ActiveSupport.hash_extract!("), "{sources}");
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// The keys keep splat semantics, whatever the arguments look like: a
/// splat beside listed keys, a splat of nil (no keys) and a splat of a
/// String (one key). Each call is lowered, so none stays a `Hash#extract!`
/// that no compiled runtime defines.
#[test]
fn splatted_keys_keep_their_splat_semantics() {
    let source = r#"class SplatExtractProbe
  def self.mixed(fields)
    h = { "a" => 1, "b" => 2, "c" => 3 }
    h.extract!("a", *fields).keys.join(",") + "|" + h.keys.join(",")
  end

  def self.splatted(fields)
    h = { "a" => 1, "b" => 2, "c" => 3 }
    h.extract!(*fields).keys.join(",") + "|" + h.keys.join(",")
  end
end
"#;
    let run = emit_and_run::real_blog()
        .write("app/models/splat_extract_probe.rb", source)
        .run_ruby(
            "puts SplatExtractProbe.mixed([\"c\"])\nputs SplatExtractProbe.splatted(nil)\nputs SplatExtractProbe.splatted(\"b\")\nputs SplatExtractProbe.splatted([\"c\", \"a\"])\n",
        );
    run.assert_passes();
    assert_eq!(run.stdout, "a,c|b\n|a,b,c\nb|a,c\nc,a|b\n");
    let emitted = std::fs::read_to_string(run.emitted.join("app/models/splat_extract_probe.rb")).expect("emitted probe");
    assert!(!emitted.contains(".extract!("), "{emitted}");
}

/// `extract!(**opts)` passes no key when `opts` is empty and one Hash key
/// otherwise, which an Array of the arguments cannot say once the splat
/// is erased, so the call is left as written, and the analyzer does not
/// answer it as a Hash.
#[test]
fn a_keyword_splat_keeps_its_call() {
    let source = "class KeywordExtractProbe\n  def self.splatted(opts)\n    h = { \"a\" => 1 }\n    h.extract!(**opts)\n  end\nend\n";
    let (tree, _) = emit_and_run::real_blog()
        .write("app/models/keyword_extract_probe.rb", source)
        .emit(BuildTarget::Spinel);
    let emitted = std::fs::read_to_string(tree.join("app/models/keyword_extract_probe.rb")).expect("emitted probe");
    assert!(!emitted.contains("hash_extract!"), "{emitted}");
    assert!(emitted.contains(".extract!(**opts)"), "{emitted}");
}
