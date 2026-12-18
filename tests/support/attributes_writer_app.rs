//! `record.attributes = hash` is Rails' alias of `assign_attributes` (ActiveModel::AttributeAssignment): a Symbol- or
//! String-keyed Hash, or another record's `attributes`, assigns each key through its writer, and an unknown key raises.
//! Shared by `emit_and_run::attributes_writer` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write(
        "app/models/attributes_probe.rb",
        r#"class AttributesProbe
  def self.run
    first = Article.new
    first.attributes = { title: "First", body: "a body long enough" }
    out = [first.title]
    renamed = { "title" => "Second" }
    first.attributes = renamed
    out << first.title << first.body
    first.save!
    copy = Article.new
    copy.attributes = first.attributes.except("id", "created_at", "updated_at")
    out << copy.title << copy.body
    begin
      copy.attributes = { headline: "none" }
    rescue ActiveModel::UnknownAttributeError
      out << "unknown"
    end
    comment = Comment.new
    comment.attributes = { article: first, commenter: "Ann", body: "Nice" }
    out << (comment.article_id == first.id)
    out
  end
end
"#,
    )
}

/// What ActiveRecord 8.1.4.1 answers for the same model.
pub const SCRIPT: &str = r#"got = AttributesProbe.run
want = ["First", "Second", "a body long enough", "Second", "a body long enough", "unknown", true]
raise "got #{got.inspect}" unless got == want
puts "attributes writer passed"
"#;
