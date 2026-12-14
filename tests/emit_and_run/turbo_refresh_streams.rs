use super::emit_and_run;

/// An app that keeps its pages live with Turbo refreshes, the way an
/// auction house does (`Broadcasts.refresh(*streamables)` over
/// `Turbo::StreamsChannel.broadcast_refresh_to`), and the fixture idiom
/// such an app's tests rely on.
///
/// - `<%= 2.days.ago.to_fs(:db) %>` in a fixture is grounded like the
///   same call in a test body. It was left as `to_fs`, which no runtime
///   defines, and every test that loaded the fixtures raised. The text is
///   UTC, as `TimeWithZone#to_fs(:db)` writes it, so in a Central Time
///   app the fixture still loads as that time rather than hours off.
///   `Date.today.to_fs(:db)` on a date column is the date alone, also
///   through a preamble local (`<% launch = Date.today %>`), which no
///   analysis types; a local rebound to a time (`stamp`) is a time again.
/// - `turbo_refresh_method_tag` / `turbo_refresh_scroll_tag` write the
///   `<meta>` elements turbo-rails writes. Unlowered, every page the
///   layout wraps raised.
/// - `turbo_stream_from` names a stream from a constant Symbol and from
///   a record known only by its type (`Article.first`), not its name.
///   Both used to stay unlowered calls. A nil record is an empty
///   segment, as in turbo-rails, not a NoMethodError.
/// - `broadcast_refresh_to(*streamables)` with the streamables in a
///   variable builds the name at run time, by the same rule the page
///   used, and sends turbo-rails' `<turbo-stream action="refresh">`.
/// - `capture_turbo_stream_broadcasts` answers elements whose
///   `["action"]` is the attribute, and takes no block, as in turbo-rails.
#[test]
fn turbo_refreshes_reach_the_streams_their_pages_subscribe_to() {
    turbo_refresh_app().run_test(TEST).assert_passes();
}

/// The same, compiled by Spinel: the harness's turbo helpers and the
/// runtime's `stream_name_from` over a mixed Array of records and Symbols.
#[test]
#[ignore = "requires the Spinel toolchain"]
fn turbo_refreshes_reach_the_streams_their_pages_subscribe_to_on_spinel() {
    turbo_refresh_app().run_spin_test(TEST).assert_passes();
}

const TEST: &str = "test/controllers/live_updates_controller_test.rb";

fn turbo_refresh_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("test/fixtures/articles.yml", "one:\n", "<% launch = Date.today %>\n<% stamp = Date.today %>\n<% stamp = 2.days.ago %>\none:\n")
        .edit(
            "config/application.rb",
            "    # config.time_zone = \"Central Time (US & Canada)\"\n",
            "    config.time_zone = \"Central Time (US & Canada)\"\n",
        )
        .edit(
            "test/fixtures/articles.yml",
            "  title: Getting Started with Rails\n",
            "  title: Getting Started with Rails\n  created_at: <%= stamp.to_fs(:db) %>\n  published_on: <%= launch.to_fs(:db) %>\n",
        )
        .edit(
            "db/schema.rb",
            "    t.text \"body\"\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"comments\"",
            "    t.text \"body\"\n    t.date \"published_on\"\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"comments\"",
        )
        .edit(
            "app/views/layouts/application.html.erb",
            "    <%= csp_meta_tag %>\n",
            "    <%= csp_meta_tag %>\n    <%= h(turbo_refresh_method_tag(:morph)) %>\n    <%= turbo_refresh_scroll_tag :preserve %>\n",
        )
        .edit(
            "app/views/articles/index.html.erb",
            "<%= turbo_stream_from \"articles\" %>\n",
            "<%= turbo_stream_from \"articles\" %>\n<%= turbo_stream_from LiveUpdates::INDEX %>\n<%= turbo_stream_from Article.first, :comments %>\n",
        )
        .write(
            "app/models/live_updates.rb",
            r#"module LiveUpdates
  INDEX = :articles_index

  extend self

  def article_changed(article)
    refresh article, :comments
    [ [ INDEX ] ].each { |streamables| refresh(*streamables) }
  end

  private
    def refresh(*streamables)
      Turbo::StreamsChannel.broadcast_refresh_to(*streamables)
    end
end
"#,
        )
        .write(
            "test/controllers/live_updates_controller_test.rb",
            r##"require "test_helper"

class LiveUpdatesControllerTest < ActionDispatch::IntegrationTest
  include Turbo::Streams::StreamName

  test "a fixture time formatted with to_fs(:db) loads as that time" do
    assert (articles(:one).created_at.to_i - 2.days.ago.to_i).abs < 120
    assert_equal Date.today, articles(:one).published_on
  end

  test "a refresh goes to the stream its streamables name" do
    article = articles(:one)
    broadcasts = capture_turbo_stream_broadcasts([ article, :comments ]) { LiveUpdates.article_changed(article) }
    assert_equal [ "refresh" ], broadcasts.map { |stream| stream["action"] }
    assert_nil broadcasts.first["target"]
    assert_equal [ "refresh" ], capture_turbo_stream_broadcasts(:articles_index).map { |stream| stream["action"] }
    assert_equal "#{article.to_gid_param}:comments", stream_name_from([ article, :comments ])
    # An attribute keyword is turbo-rails' `**attributes`, not a streamable.
    refreshed = capture_turbo_stream_broadcasts([ article, :drafts ]) do
      Turbo::StreamsChannel.broadcast_refresh_to(article, :drafts, request_id: "r1")
    end
    assert_equal 1, refreshed.size
    # An app's own Action Cable broadcast of stream markup is read back
    # as its elements, every one of them, as turbo-rails parses it.
    raw = capture_turbo_stream_broadcasts(:raw_events) do
      ActionCable.server.broadcast "raw_events", %(<turbo-stream action="replace" target="a"><template>x</template></turbo-stream><turbo-stream action="remove" target="b"></turbo-stream>)
    end
    assert_equal [ [ "replace", "a" ], [ "remove", "b" ] ], raw.map { |stream| [ stream["action"], stream["target"] ] }
    # Any attribute form HTML allows, and a quoted `>` inside one.
    quoted = capture_turbo_stream_broadcasts(:quoted_events) do
      ActionCable.server.broadcast "quoted_events", %(<turbo-stream data-note="a>b" action='remove' target=row_1></turbo-stream>)
    end
    assert_equal [ [ "remove", "row_1" ] ], quoted.map { |stream| [ stream["action"], stream["target"] ] }
    # A commented-out element is text; a value's references are decoded.
    commented = capture_turbo_stream_broadcasts(:commented_events) do
      ActionCable.server.broadcast "commented_events", %(<turbo-stream action="append" target="row&amp;1"><template><!-- <turbo-stream action="remove"> --></template></turbo-stream>)
    end
    assert_equal [ [ "append", "row&1" ] ], commented.map { |stream| [ stream["action"], stream["target"] ] }
    # A comment marker inside another tag's quoted value is text too.
    noted = capture_turbo_stream_broadcasts(:noted_events) do
      ActionCable.server.broadcast "noted_events", %(<turbo-stream action="append" target="a"><template><div data-note="<!--">x</div></template></turbo-stream><turbo-stream action="remove" target="b"></turbo-stream>)
    end
    assert_equal [ [ "append", "a" ], [ "remove", "b" ] ], noted.map { |stream| [ stream["action"], stream["target"] ] }
    # A tag name in any case; a script's text is not markup.
    scripted = capture_turbo_stream_broadcasts(:scripted_events) do
      ActionCable.server.broadcast "scripted_events", %(<TURBO-STREAM action="append" target="a"><template><script>const x = '<turbo-stream action="remove">';</script></template></Turbo-Stream>)
    end
    assert_equal [ [ "append", "a" ] ], scripted.map { |stream| [ stream["action"], stream["target"] ] }
  end

  test "the page subscribes to those streams and asks for morphing refreshes" do
    get articles_url
    assert_select "meta[name='turbo-refresh-method'][content='morph']"
    assert_select "meta[name='turbo-refresh-scroll'][content='preserve']"
    assert_select "turbo-cable-stream-source[signed-stream-name='#{signed_stream_name(:articles_index)}']"
    assert_select "turbo-cable-stream-source[signed-stream-name='#{signed_stream_name([ Article.first, :comments ])}']"
  end

  test "with no record to name, the segment is empty" do
    Comment.delete_all
    Article.delete_all
    get articles_url
    assert_select "turbo-cable-stream-source[signed-stream-name='#{signed_stream_name(":comments")}']"
  end
end
"##,
        )
}

/// A `turbo_refresh_*_tag` the lowering can't fold to its element is
/// refused, not left as a call no runtime defines: an option Rails
/// rejects with ArgumentError, and one only the request knows.
#[test]
fn a_refresh_tag_it_cannot_write_is_refused() {
    let layout = "app/views/layouts/application.html.erb";
    let anchor = "    <%= csp_meta_tag %>\n";
    for (tag, refused) in [
        ("<%= turbo_refresh_method_tag :morph %>", false),
        ("<%= turbo_refresh_scroll_tag %>", false),
        ("<%= turbo_refresh_method_tag :bogus %>", true),
        ("<%= turbo_refresh_scroll_tag @article.title %>", true),
    ] {
        let errors = emit_and_run::real_blog()
            .edit(layout, anchor, &format!("{anchor}    {tag}\n"))
            .check_errors();
        let hits: Vec<_> = errors.iter().filter(|e| e.contains("turbo_refresh")).collect();
        assert_eq!(hits.len(), usize::from(refused), "{tag}: {errors:?}");
    }
}

/// A markup helper whose emission declines is not recursed into, with
/// `h(…)` or without: `check` finishes. It used to recurse unboundedly
/// once `h(markup_helper)` learned to write the element.
#[test]
fn a_declined_markup_helper_under_h_terminates() {
    for markup in ["<%= turbo_stream_from 123, :events %>\n", "<%= h(turbo_stream_from 123, :events) %>\n"] {
        let anchor = "<%= turbo_stream_from \"articles\" %>\n";
        emit_and_run::real_blog()
            .edit("app/views/articles/index.html.erb", anchor, &format!("{anchor}{markup}"))
            .check_errors();
    }
}

/// An app's own `turbo_refresh_method_tag` is the one its templates
/// call, as in Rails, not the folded turbo-rails element.
#[test]
fn an_app_defined_refresh_tag_is_the_one_called() {
    emit_and_run::real_blog()
        .write(
            "app/helpers/application_helper.rb",
            "module ApplicationHelper\n  def turbo_refresh_method_tag(method = :replace)\n    \"<meta name=\\\"app-refresh\\\" content=\\\"#{method}\\\">\".html_safe\n  end\nend\n",
        )
        .edit(
            "app/views/layouts/application.html.erb",
            "    <%= csp_meta_tag %>\n",
            "    <%= csp_meta_tag %>\n    <%= turbo_refresh_method_tag :morph %>\n",
        )
        .write(
            "test/controllers/app_refresh_tags_controller_test.rb",
            "require \"test_helper\"\n\nclass AppRefreshTagsControllerTest < ActionDispatch::IntegrationTest\n  test \"the app's helper writes the tag\" do\n    get articles_url\n    assert_select \"meta[name='app-refresh'][content='morph']\"\n    assert_select \"meta[name='turbo-refresh-method']\", count: 0\n  end\nend\n",
        )
        .run_test("test/controllers/app_refresh_tags_controller_test.rb")
        .assert_passes();
}
