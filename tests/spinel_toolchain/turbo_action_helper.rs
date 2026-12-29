//! `Turbo::Streams::ActionHelper` and the key `dom_id` names a record by, compiled natively. The answers are those of
//! `emit_and_run/turbo_action_helper.rs`, the CRuby twin.

use super::emit_and_run;

const SCRIPT: &str = r##"
writer = StreamWriter.new
made = Article.new(id: 7, title: "t", body: "long enough")
gone = Article.create!(title: "gone", body: "long enough")
gone_id = gone.id
gone.destroy
puts writer.turbo_stream_action_tag("append", target: made)
puts writer.turbo_stream_action_tag("append", target: [made, :special])
puts writer.turbo_stream_action_tag("append", target: [made, nil])
puts writer.turbo_stream_action_tag("replace", targets: made, template: "<p>x</p>")
puts writer.turbo_stream_action_tag("remove", target: "a")
puts writer.turbo_stream_action_tag("update", targets: ".a", foo: nil, hello: "w")
puts writer.turbo_stream_refresh_tag(request_id: "r")
puts writer.turbo_stream_refresh_tag
puts ActionView::RecordIdentifier.dom_id(Keyless.new(id: 7, title: "t", body: "long enough"))
puts ActionView::RecordIdentifier.dom_id(made)
puts ActionView::RecordIdentifier.dom_id(gone) == "article_#{gone_id}"
puts ActionView::RecordIdentifier.dom_id(Article.new)
puts ActionView::RecordIdentifier.dom_id(Article.new, :edit)
"##;

const EXPECTED: &str = r##"<turbo-stream action="append" target="article_7"><template></template></turbo-stream>
<turbo-stream action="append" target="special_article_7"><template></template></turbo-stream>
<turbo-stream action="append" target="article_7"><template></template></turbo-stream>
<turbo-stream action="replace" targets="#article_7"><template><p>x</p></template></turbo-stream>
<turbo-stream action="remove" target="a"></turbo-stream>
<turbo-stream hello="w" action="update" targets=".a"><template></template></turbo-stream>
<turbo-stream request-id="r" action="refresh"></turbo-stream>
<turbo-stream action="refresh"></turbo-stream>
new_keyless
article_7
true
new_article
edit_article
"##;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_class_that_includes_the_action_helper_writes_its_tags_natively() {
    let run = emit_and_run::real_blog()
        .write("app/models/stream_writer.rb", "class StreamWriter\n  include Turbo::Streams::ActionHelper\nend\n")
        .write("app/models/keyless.rb", "class Keyless < ApplicationRecord\n  self.table_name = \"articles\"\n\n  def to_key\n    persisted? ? [id] : nil\n  end\nend\n")
        .run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout, EXPECTED, "stderr:\n{}", run.stderr);
}
