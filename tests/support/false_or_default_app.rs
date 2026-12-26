use super::emit_and_run;

const METHODS: &str = r#"
  def self.label(flag)
    flag || "none"
  end

  def self.maybe(n)
    if n.to_i > 1
      "x"
    elsif n.to_i == 1
      false
    end
  end

  def self.pick(n)
    maybe(n) || "d"
  end

  def self.tri(n)
    n.to_i == 0 ? nil : n.to_i > 1
  end

  def self.tri_or_true(n)
    tri(n) || true
  end

  def self.bool_or_text(n)
    n.to_i > 1 || "d"
  end

  def self.both(a, b)
    maybe(a) || maybe(b) || "last"
  end

  def self.keep(n)
    v = maybe(n)
    v ||= "filled"
    v
  end

  def self.plain(n)
    n.to_i > 1 || n.to_i == 0
  end

  def self.or_answers
    [label(false), label(nil), label(true), label("s"), label(0), pick(0), pick(1), pick(2),
     tri_or_true(0), tri_or_true(1), tri_or_true(2), bool_or_text(1), bool_or_text(2),
     both(1, 0), both(1, 2), both(2, 1), keep(1), keep(2), plain(0), plain(1)]
  end
"#;

#[allow(dead_code)]
pub const ANSWERS: &str = r#"["none", "none", true, "s", 0, "d", "d", "x", true, true, true, "d", true, "last", "x", "x", "filled", "x", true, false]"#;

pub fn probe_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "length: { minimum: 10 }\n",
        &format!("length: {{ minimum: 10 }}\n{METHODS}"),
    )
}
