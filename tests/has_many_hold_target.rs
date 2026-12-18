//! A model that calls `create!`, `build`, `<<` or `update` on its own
//! has_many (#2722). The hold methods ingest adds for the association
//! (`ingest::has_many_hold`) read the loaded records, and they read them
//! through `<name>_target`, a reader the lowering adds only after
//! analysis. The analyzer could not type that call, so each such app
//! printed `unresolved_type` warnings for `comments_target`, `loaded` and
//! `c` (no file or line) for code the app did not write.
//!
//! The hold methods now read the association's cache ivar, which the
//! analyzer types; the lazy cache pass still turns the read into its
//! getter. The records each call leaves behind are unchanged.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const DECL: &str = "  has_many :comments, dependent: :destroy\n";

fn with(method: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit("app/models/article.rb", DECL, &format!("{DECL}\n{method}"))
}

const CREATE: &str = "  def add_created(who)\n    comments.create!(commenter: who, body: \"Nice\")\n  end\n";
const BUILD: &str = "  def add_built(who)\n    comments.build(commenter: who, body: \"Nice\")\n  end\n";
const PUSH: &str = "  def add_pushed(comment)\n    comments << comment\n  end\n";
const UPDATE: &str = "  def rename_all(body)\n    comments.update(body: body)\n  end\n";

/// The `unresolved_type` warnings analysis reports that name the
/// association's hold machinery (`comments_target`, its `loaded` and `c`).
fn hold_warnings(overlay: emit_and_run::Overlay, target: BuildTarget) -> Vec<String> {
    let mut found: Vec<String> = overlay
        .analyze_warnings(target)
        .into_iter()
        .map(|d| d.message)
        .filter(|m| m.contains("unresolved type"))
        .filter(|m| m.contains("_target") || m.contains("`loaded`") || m.contains("`c`"))
        .collect();
    found.dedup();
    found
}

#[test]
fn a_has_many_hold_reports_no_unresolved_type_for_its_own_reads() {
    let mut reported = Vec::new();
    for (label, method) in [("create!", CREATE), ("build", BUILD), ("<<", PUSH), ("update", UPDATE)] {
        for target in [BuildTarget::Spinel, BuildTarget::Ruby] {
            let warnings = hold_warnings(with(method), target);
            if !warnings.is_empty() {
                reported.push(format!("{label} on {target:?}: {warnings:?}"));
            }
        }
    }
    assert!(reported.is_empty(), "{}", reported.join("\n"));
}

const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end
body = "A body long enough to validate."
a = Article.create!(title: "t", body: body)
a.comments.to_a
made = a.add_created("ann")
check("create!: saved with the key", [made.persisted?, made.article_id == a.id], [true, true])
check("create!: a loaded reader shows it", a.comments.to_a.map(&:commenter), ["ann"])
b = Article.new(title: "t", body: body)
b.add_built("bo")
check("build: held, then saved with the owner", [b.comments.to_a.size, b.save, Comment.where(article_id: b.id).count], [1, true, 1])
c = Article.create!(title: "t", body: body)
pushed = Comment.new(commenter: "cy", body: "yo")
c.add_pushed(pushed)
check("<<: a persisted owner saves it", [pushed.persisted?, pushed.article_id == c.id], [true, true])
c.add_pushed(Comment.new(commenter: "di", body: "yo"))
c.rename_all("all the same")
check("update: every record", Comment.where(article_id: c.id).order(:id).pluck(:body), ["all the same", "all the same"])
puts "has_many hold target passed"
"##;

fn all() -> emit_and_run::Overlay {
    with(&format!("{CREATE}\n{BUILD}\n{PUSH}\n{UPDATE}"))
}

#[test]
fn a_has_many_hold_keeps_what_each_call_leaves_on_ruby() {
    let run = all().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("has_many hold target passed"), "{}", run.stdout);
}
