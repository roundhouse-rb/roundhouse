//! What a record answers before its first save (#1478), as Rails 8.1.4 does: no id, and equal to no other.

use super::emit_and_run;

const SCRIPT: &str = r##"a = Article.new(title: "t", body: "long enough body")
b = Article.new(title: "t", body: "long enough body")
shown = [a.id.nil?, a.new_record?, a.persisted?, a.to_param.nil?, a.as_json["id"].nil?, a == b, [a, b].uniq.size]
raise shown.inspect unless shown == [true, true, false, true, true, false, 2]
begin
  RouteHelpers.article_path(a.to_param)
  raise "a path without an id"
rescue ActionController::UrlGenerationError
end
a.save!
raise a.to_param.inspect unless a.to_param == a.id.to_s && RouteHelpers.article_path(a.to_param) == "/articles/#{a.id}"
raise "equality" unless a == Article.find(a.id)
puts "unsaved records passed"
"##;

#[test]
fn an_unsaved_record_has_no_id() {
    emit_and_run::real_blog().run_ruby(SCRIPT).assert_passes();
}
