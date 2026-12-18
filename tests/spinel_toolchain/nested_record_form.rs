//! The Spinel lane of `emit_and_run::nested_record_form`.

use super::nested_record_form_app::*;

const SPINEL: &str = r##"article = Article.create!(title: "Nested", body: "A body long enough to validate.")
comment = Comment.create!(article: article, commenter: "Alice", body: "Saved")
fresh = Views::Comments.form(Comment.new(article: article), nil, nil, article)
raise fresh unless fresh.include?("action=\"/articles/#{article.id}/comments\"")
raise fresh if fresh.include?("name=\"_method\"")
saved = Views::Comments.form(comment, nil, nil, article)
raise saved unless saved.include?("action=\"/articles/#{article.id}/comments/#{comment.id}\"")
raise saved unless saved.include?("name=\"_method\" value=\"patch\"")
raise saved unless saved.include?("name=\"comment[body]\"")
explicit = Views::Comments.url_form(comment, nil, nil, article)
raise explicit unless explicit.include?("action=\"/articles/#{article.id}\"")
raise explicit unless explicit.include?("name=\"_method\" value=\"patch\"")
ordered = Views::Comments.ordered_form(nil, nil, nil, article)
raise ordered unless ordered.start_with?("<form id=\"ordered-form\" class=\"ordered\" data-turbo=\"false\" title=\"t\" enctype=\"multipart/form-data\" action=\"/articles/#{article.id}\" accept-charset=\"UTF-8\" method=\"post\">")
puts "nested record form passed"
"##;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_nested_record_form_targets_the_nested_member_or_collection_on_spinel() {
    app().run_spinel_with_db(SPINEL).assert_passes();
}
