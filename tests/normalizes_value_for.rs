//! `normalizes … apply_to_nil: true` and `normalize_value_for`
//! (activerecord 8.1.4, oracle `normalizes.rb`): with `apply_to_nil`,
//! an assigned nil is normalized too (`->(t) { t.to_s }` makes it "");
//! `Model.normalize_value_for(:attr, value)` applies the attribute's
//! normalization, called on the model, from its class methods and
//! scopes, or as `self.class.` in an instance method.
//!
//! The value is cast by the column's type first (`normalizes2.rb`):
//! `title: 123` normalizes "123", `true` / `false` are "t" / "f", and an
//! Integer column's "21" is 21. nil stays nil, so `apply_to_nil`'s
//! lambda gets nil (`n || "n/a"` is "n/a").
//!
//! `apply_to_nil: true` left the declaration unapplied, and
//! `normalize_value_for` had no lowering ("no known method").

#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const ARTICLE: &str = "  has_many :comments, dependent: :destroy\n  normalizes :score, with: ->(score) { score * 2 }\n  normalizes :note, with: ->(note) { note || \"n/a\" }, apply_to_nil: true\n  normalizes :title, with: ->(title) { title.strip.delete_prefix(\"@\") }\n  normalizes :body, with: ->(body) { body.to_s.squish }, apply_to_nil: true\n\n  scope :titled, ->(raw) { where(title: normalize_value_for(:title, raw)) }\n\n  def self.normalized_title(raw)\n    normalize_value_for(:title, raw)\n  end\n\n  def self.by_title(raw)\n    find_by(title: raw)\n  end\n\n  def same_title?(raw)\n    self.class.normalize_value_for(:title, raw) == title\n  end\n";

const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end
check("assignment", Article.new(title: "  @hello ").title, "hello")
check("apply_to_nil normalizes nil", Article.new(body: nil).body, "")
check("apply_to_nil keeps squishing", Article.new(body: "  a   b ").body, "a b")
check("apply_to_nil hands the lambda nil", Article.new(note: nil).note, "n/a")
check("apply_to_nil, a value", Article.new(note: "x").note, "x")
check("from a class method", Article.normalized_title(" @y "), "y")
a = Article.create!(title: "z", body: "A body long enough to validate.")
check("from an instance method", a.same_title?(" @z "), true)
check("in a scope", Article.titled(" @z ").count, 1)
puts "normalizes passed"
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.integer \"score\"\n    t.string \"note\"\n")
        .edit("app/models/article.rb", "  has_many :comments, dependent: :destroy\n", ARTICLE)
}

// A non-String value, which a typed (Spinel) program doesn't pass: CRuby only.
const CAST_SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end
check("an Integer to a String column", Article.new(title: 123).title, "123")
check("normalize_value_for casts", Article.normalized_title(123), "123")
check("a String to an Integer column", Article.new(score: "21").score, 42)
a = Article.new
a.title = true
check("true to a String column", a.title, "t")
a.title = false
check("false to a String column", a.title, "f")
check("normalize_value_for(true)", Article.normalized_title(true), "t")
t = Article.create!(title: "t", body: "A body long enough to validate.")
check("a finder keyword casts true", Article.by_title(true)&.id, t.id)
a = Article.create!(title: "123", body: "A body long enough to validate.")
check("a finder keyword casts", Article.titled(123).count, 1)
puts "cast passed"
"##;

#[test]
fn the_value_is_cast_by_the_column_type_first_on_ruby() {
    let run = app().run_ruby(CAST_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("cast passed"), "{}", run.stdout);
}

#[test]
fn apply_to_nil_and_normalize_value_for_on_ruby() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("normalizes passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn apply_to_nil_and_normalize_value_for_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("normalizes passed"), "{}", run.stdout);
}

// A `normalizes` this lowering applies is claimed, so it isn't also
// reported "not lowered"; one it doesn't apply still is: a `with:` that
// isn't a one-parameter lambda, or an attribute that isn't a column.
fn not_lowered_warnings(decls: &str) -> Vec<String> {
    static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = RUN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let root = scratch::dir(&format!("roundhouse-normalizes-claim-{n}"));
    let source = root.join("app");
    std::fs::create_dir_all(&root).unwrap();
    assert!(std::process::Command::new("cp").args(["-a"]).arg(roundhouse::fixtures::real_blog()).arg(&source).status().unwrap().success());
    let model = std::fs::read_to_string(source.join("app/models/article.rb")).unwrap().replacen(
        "  has_many :comments, dependent: :destroy\n",
        &format!("  has_many :comments, dependent: :destroy\n{decls}"),
        1,
    );
    std::fs::write(source.join("app/models/article.rb"), model).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(["--target", "ruby", "--allow-unsupported", "-o"])
        .arg(root.join("out"))
        .arg(&source)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&root);
    // A run that fails before reporting anything must not read as "no warning".
    assert!(out.status.success(), "roundhouse failed:\n{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|l| l.contains("normalizes not supported") && (l.contains("not lowered") || l.contains("is not modelled")))
        .map(str::to_string)
        .collect()
}

#[test]
fn a_lowered_normalizes_is_not_reported() {
    let warnings = not_lowered_warnings("  normalizes :title, with: ->(title) { title.squish }\n");
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn a_normalizes_this_lowering_skips_is_still_reported() {
    let warnings = not_lowered_warnings(
        "  attr_accessor :slug\n  normalizes :title, with: :squish_it\n  normalizes :slug, with: ->(slug) { slug.strip }\n",
    );
    assert_eq!(warnings.len(), 2, "{warnings:?}");
}

// Top-level `next` in a `normalizes` lambda returns from the lambda (and must
// lower to `return` inside the synthesized `_normalize_<attr>` method, while
// leaving `next` inside nested blocks alone). A JSON column keeps its Ruby
// value (Array/Hash) instead of being coerced to a String before normalizing.
const JSON_AND_NEXT_ARTICLE: &str = r##"  has_many :comments, dependent: :destroy
  has_json :settings, greeting: "hello"
  normalizes :tags, with: ->(items) {
    next items unless items.is_a?(Array)
    items.filter_map { |item|
      s = item.to_s.strip
      next if s.empty?
      s.downcase
    }.uniq
  }
  normalizes :settings, with: ->(h) {
    next h unless h.is_a?(Hash)
    out = {}
    h.each { |k, v| out[k] = v.is_a?(String) ? v.strip : v }
    out
  }
  normalizes :title, with: ->(title) {
    i = 0
    while (i += 1; next if i == 1; i < 3)
    end
    next "empty" if title.strip.empty?
    title.strip
  }
"##;

const JSON_AND_NEXT_SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end
a = Article.new(title: "   ", tags: ["  Alpha ", "", "ALPHA", "Beta"], settings: { "greeting" => "  hi  " })
check("string top-level next lowers to return", a.title, "empty")
check("json column keeps Array and preserves nested block next", a.tags, ["alpha", "beta"])
check("has_json normalizes Hash before serialization on new", a.settings_greeting, "hi")
a.settings = { "greeting" => "  yo  " }
check("has_json normalizes Hash before serialization on writer", a.settings_greeting, "yo")
b = Article.new(title: "  Hi  ", tags: { "keep" => 1 })
check("string normal path with while-predicate next", b.title, "Hi")
check("json column top-level next passes non-Array through", b.tags, { "keep" => 1 })
a.body = "A body long enough to validate."
a.save!
check("json normalized value round-trips through DB", Article.find(a.id).tags, ["alpha", "beta"])
check("has_json normalized value round-trips through DB", Article.find(a.id).settings_greeting, "yo")
a.update!(settings: { "greeting" => "  updated  " })
check("has_json normalizes Hash before serialization on update!", Article.find(a.id).settings_greeting, "updated")
puts "json_and_next passed"
"##;

#[test]
fn normalizes_top_level_next_and_json_column_on_ruby() {
    let run = emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.json \"tags\"\n    t.text \"settings\"\n")
        .edit("app/models/article.rb", "  has_many :comments, dependent: :destroy\n", JSON_AND_NEXT_ARTICLE)
        .run_ruby(JSON_AND_NEXT_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("json_and_next passed"), "{}", run.stdout);
}

#[test]
fn normalizes_with_next_in_nested_lambda_default_is_reported_unsupported() {
    let warnings = not_lowered_warnings(
        "  normalizes :title, with: ->(v) { f = ->(x = (next \"early\" if true; 1)) { x }; f.call; v }\n",
    );
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}
