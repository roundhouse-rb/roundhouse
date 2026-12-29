//! `Turbo::Streams::ActionHelper` in a class of the app's own, and the `dom_id` it names a record by. The answers are
//! turbo-rails 2.0.23's under Rails 8.1.4.

use super::emit_and_run;

#[test]
fn a_class_that_includes_the_action_helper_writes_its_tags() {
    emit_and_run::real_blog()
        .write(
            "app/models/stream_writer.rb",
            r##"class StreamWriter
  include Turbo::Streams::ActionHelper
end
"##,
        )
        .write("app/models/keyless.rb", "class Keyless < ApplicationRecord\n  self.table_name = \"articles\"\n\n  def to_key\n    persisted? ? [id] : nil\n  end\nend\n")
        .write("app/models/halved.rb", "class Halved < ApplicationRecord\n  self.table_name = \"articles\"\n\n  def to_key\n    [id, nil]\n  end\nend\n")
        .run_ruby(
            r##"
writer = StreamWriter.new
made = Article.new(id: 7, title: "t", body: "long enough")
gone = Article.create!(title: "gone", body: "long enough")
gone_id = gone.id
gone.destroy
pairs = [
  [writer.turbo_stream_action_tag("append", target: made), %(<turbo-stream action="append" target="article_7"><template></template></turbo-stream>)],
  [writer.turbo_stream_action_tag("append", target: Article), %(<turbo-stream action="append" target="new_article"><template></template></turbo-stream>)],
  [writer.turbo_stream_action_tag("append", target: [made, :special]), %(<turbo-stream action="append" target="special_article_7"><template></template></turbo-stream>)],
  [writer.turbo_stream_action_tag("replace", targets: made, template: "<p>x</p>"), %(<turbo-stream action="replace" targets="#article_7"><template><p>x</p></template></turbo-stream>)],
  [writer.turbo_stream_action_tag("remove", target: "a"), %(<turbo-stream action="remove" target="a"></turbo-stream>)],
  [writer.turbo_stream_action_tag("update", targets: ".a", foo: nil, hello: "w"), %(<turbo-stream hello="w" action="update" targets=".a"><template></template></turbo-stream>)],
  [writer.turbo_stream_refresh_tag(request_id: "r"), %(<turbo-stream request-id="r" action="refresh"></turbo-stream>)],
  [writer.turbo_stream_refresh_tag, %(<turbo-stream action="refresh"></turbo-stream>)],
  [writer.turbo_stream_refresh_tag(request_id: false), %(<turbo-stream action="refresh"></turbo-stream>)],
  [writer.turbo_stream_refresh_tag(request_id: "\u00A0 "), %(<turbo-stream action="refresh"></turbo-stream>)],
  [writer.turbo_stream_refresh_tag(request_id: "r").html_safe?, true],
  [ActionView::RecordIdentifier.dom_id(Keyless.new(id: 7, title: "t", body: "long enough")), "new_keyless"],
  [ActionView::RecordIdentifier.dom_id(Halved.new(id: 7, title: "t", body: "long enough")), "new_halved"],
  [ActionView::RecordIdentifier.dom_id(Halved.create!(title: "t", body: "long enough")), "new_halved"],
  [ActionView::RecordIdentifier.dom_id(Article.new(id: 0)), "article_0"],
  [ActionView::RecordIdentifier.dom_id(gone), "article_#{gone_id}"],
  [ActionView::RecordIdentifier.dom_id(Article.new), "new_article"],
  [ActionView::RecordIdentifier.dom_id(Article.new, :edit), "edit_article"],
]
wrong = pairs.reject { |got, want| got == want }
raise wrong.inspect unless wrong.empty?
"##,
        )
        .assert_passes();
}
