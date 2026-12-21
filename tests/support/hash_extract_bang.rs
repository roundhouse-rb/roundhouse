//! One Active Support `Hash#extract!` contract for the Ruby and Spinel
//! targets. `extract!` removes the named keys a Hash holds and answers
//! them as a new Hash, in the order the keys were passed; an absent key
//! is skipped and a repeated one taken once. No compiled runtime reopens
//! Hash, so the call goes through `ActiveSupport.hash_extract!`, on a receiver
//! typed as a Hash (`article.attributes`) and on one with no static type
//! (a record handed to a method, as a shared concern takes it). The
//! values are what Rails 8.1 answers for the same calls.

pub const SOURCE: &str = r#"class ExtractProbe
  def self.requested(text)
    text.to_s.split(",")
  end

  def self.picked_fields(model, text)
    model.attributes.extract!(*requested(text)).keys
  end

  def self.typed(article)
    attrs = article.attributes
    pulled = attrs.extract!("title", "body")
    pulled.keys.join(",") + "|" + pulled["title"].to_s + "|" + attrs.key?("title").to_s
  end

  def self.literal
    h = { "a" => 1, "b" => 2, "c" => 3 }
    out = h.extract!("c", "zz", "a", "c")
    out.keys.join(",") + "=" + out.values.map { |v| v.to_s }.join(",") + "|" + h.keys.join(",")
  end

  def self.untyped(h, keys)
    h.extract!(*keys)
  end

  def self.optional(h)
    h&.extract!("a")
  end
end
"#;

pub const CASES: &str = r#"article = Article.create!(title: "Extracted", body: "A body long enough for validation.")
puts ExtractProbe.picked_fields(article, "body,nope,title").join(",")
puts ExtractProbe.typed(article)
puts ExtractProbe.literal
h = { "x" => 1, "y" => 2 }
puts ExtractProbe.untyped(h, ["y", "y"]).keys.join(",") + "|" + h.keys.join(",")
puts ExtractProbe.optional(nil).nil?.to_s
puts ExtractProbe.optional({ "a" => 1, "b" => 2 }).keys.join(",")
"#;

pub const EXPECTED: &str = "body,title
title,body|Extracted|false
c,a=3,1|b
y|x
true
a
";

/// The emitted probe calls the helper at every site.
pub fn assert_lowered(emitted: &str) {
    let flat = emitted.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(!flat.contains(".extract!("), "every extract! is lowered:\n{emitted}");
    for lowered in [
        "ActiveSupport.hash_extract!(model.attributes, ",
        "ActiveSupport.hash_extract!(attrs, [\"title\", \"body\"])",
        "ActiveSupport.hash_extract!(h, [\"c\", \"zz\", \"a\", \"c\"])",
        "ActiveSupport.hash_extract!(h, [*keys])",
        "ActiveSupport.hash_extract!(h, [\"a\"])",
    ] {
        assert!(flat.contains(lowered), "{lowered}\n{emitted}");
    }
}
