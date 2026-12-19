//! A string literal the emitted app only compares, searches with, or
//! concatenates onto is frozen in the Ruby emit (`emit::ruby::frozen_literals`),
//! so a model's `title == "Draft"` allocates nothing per call; a literal the
//! app can get hold of (returned, handed to a method, `fetch`'s key through
//! its block or its KeyError, a key a default proc receives, the receiver
//! `lines(nil)` or `split` with a block answers, the argument of an untyped
//! or non-scalar receiver's `==`) stays the fresh mutable String Ruby gives
//! a file without `# frozen_string_literal: true`.

use roundhouse::project::BuildTarget;

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "  validates :body, presence: true, length: { minimum: 10 }\n",
        r#"  validates :body, presence: true, length: { minimum: 10 }

  def draft_title?
    title == "Draft"
  end

  def heading_title?
    title.start_with?("Heading")
  end

  def title_label
    "Title: " + title.to_s
  end

  def title_label_frozen
    "Title: ".freeze + title.to_s
  end

  def kept_title
    { "title" => title, "body" => body }.slice("title")
  end

  def kept_title_frozen
    { "title" => title, "body" => body }.slice("title".freeze)
  end

  def plain_label
    "draft"
  end

  def label_itself
    "draft".to_s
  end

  def shout_label
    shout("draft")
  end

  def shout(word)
    word << "!"
  end

  def fetched_default
    { "k" => "v" }.fetch("missing", "fallback")
  end

  def compares_untyped(other)
    other == "draft"
  end

  def literal_first(other)
    "draft" == other
  end

  def fetched_by_block
    { "k" => "v" }.fetch("live") { |key| key }
  end

  def missing_key
    { "k" => "v" }.fetch("gone")
  end

  def defaulted_value
    Hash.new { |hash, name| name }.values_at("red").first
  end

  def literal_lines
    "a\nb".lines(nil).first
  end

  def split_by_block
    "a b".split(" ") { |word| word }
  end

  def compares_itself?
    self == "draft"
  end

  def letter_known?
    ["a", "b"].include?("c")
  end

  def record_known?
    [self].include?("c")
  end
"#,
    )
}

const SCRIPT: &str = r#"
def allocations
  GC.disable
  before = GC.stat(:total_allocated_objects)
  1000.times { yield }
  after = GC.stat(:total_allocated_objects)
  GC.enable
  (after - before) / 1000.0
end
# The loop's own objects, taken out of every count below.
EMPTY = allocations {}
def per_call(&block) = allocations(&block) - EMPTY

article = Article.new(title: "Draft", body: "A body long enough")
raise "draft_title? answered false" unless article.draft_title?
raise "heading_title? answered true" if article.heading_title?
raise "title_label answered #{article.title_label.inspect}" unless article.title_label == "Title: Draft"

n = per_call { article.draft_title? }
raise "title == \"Draft\" allocates #{n} objects per call, want 0" unless n.round(2) == 0
n = per_call { article.heading_title? }
raise "title.start_with?(\"Heading\") allocates #{n} objects per call, want 0" unless n.round(2) == 0
n = per_call { article.title_label }
want = per_call { article.title_label_frozen }
raise "\"Title: \" + title allocates #{n} objects per call, want #{want} (the frozen literal's)" unless n.round(2) == want.round(2)
n = per_call { article.kept_title }
want = per_call { article.kept_title_frozen }
raise "slice(\"title\") allocates #{n} objects per call, want #{want} (the frozen literal's)" unless n.round(2) == want.round(2)

# Literals the app can get hold of stay fresh and mutable.
raise "a returned literal is frozen" if article.plain_label.frozen?
raise "a returned literal is the same object twice" if article.plain_label.equal?(article.plain_label)
raise "the literal to_s answers is frozen" if article.label_itself.frozen?
raise "a literal handed to a method could not be appended to" unless article.shout_label == "draft!"
raise "a fetch default is frozen" if article.fetched_default.frozen?
spy = Object.new
def spy.==(other) = other.frozen?
raise "an untyped receiver's == was handed a frozen literal" if article.compares_untyped(spy)
str_spy = Object.new
def str_spy.to_str = "draft"
def str_spy.==(other) = other.frozen?
raise "a literal's == handed a frozen literal to its argument's ==" if article.literal_first(str_spy)
# Core methods that hand a literal argument or receiver back: a block, an exception, a default proc, an Array.
raise "fetch's block was handed a frozen key" unless (article.fetched_by_block << "!") == "live!"
key = begin
  article.missing_key
rescue KeyError => e
  e.key
end
raise "a KeyError's key is frozen" if key.frozen?
raise "values_at's default proc was handed a frozen key" if article.defaulted_value.frozen?
raise "lines(nil) answered a frozen receiver" if article.literal_lines.frozen?
raise "split with a block answered a frozen receiver" if article.split_by_block.frozen?
raise "letter_known? answered true" if article.letter_known?
raise "record_known? answered true" if article.record_known?
puts "frozen-compared-literals ok"
"#;

#[test]
fn compared_literals_allocate_nothing_and_escaping_ones_stay_mutable() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("frozen-compared-literals ok"), "{}", run.stdout);
}

#[test]
fn compared_literals_are_frozen_in_the_emitted_model_and_escaping_ones_are_not() {
    let (out, errors) = app().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let model = std::fs::read_to_string(out.join("app/models/article.rb")).expect("app/models/article.rb");
    for frozen in [
        r#"self.title == "Draft".freeze"#,
        r#"self.title.start_with?("Heading".freeze)"#,
        r#""Title: ".freeze + self.title.to_s"#,
        r#".slice("title".freeze)"#,
        r#"include?("c".freeze)"#,
    ] {
        assert!(model.contains(frozen), "expected `{frozen}` in the emitted model:\n{model}");
    }
    for kept in [
        r#"shout("draft")"#,
        r#"fetch("missing", "fallback")"#,
        r#"fetch("live")"#,
        r#"fetch("gone")"#,
        r#"values_at("red")"#,
        r#"other == "draft""#,
        r#""draft" == other"#,
        r#"self == "draft""#,
        r#"[self].include?("c")"#,
    ] {
        assert!(model.contains(kept), "expected `{kept}` left as written in the emitted model:\n{model}");
    }
    for bare in [r#""a\nb".lines(nil)"#, r#""a b".split(" ")"#] {
        assert!(model.contains(bare), "expected `{bare}` with a bare receiver in the emitted model:\n{model}");
    }
    assert!(
        model.lines().any(|l| l.trim() == r#""draft""#),
        "expected the returned literal left bare in the emitted model:\n{model}"
    );

    // Spinel freezes every bare literal already: its tree is emitted as before.
    let (spinel, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let model = std::fs::read_to_string(spinel.join("app/models/article.rb")).expect("spinel app/models/article.rb");
    assert!(model.contains(r#""Draft""#), "expected the compared literal in the Spinel model:\n{model}");
    assert!(!model.contains(r#""Draft".freeze"#), "expected no `\"Draft\".freeze` in the Spinel model:\n{model}");
}
