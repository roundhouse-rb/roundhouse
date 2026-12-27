//! Regression tests for CRuby runtime overlay & test harness parity (Wave 18a):
//! - `RequestDispatch#env_key` prefixes single-word uppercase HTTP headers
//!   (`"ACCEPT"`, `"ORIGIN"`, etc.) with `"HTTP_"` while keeping CGI/Rack env vars.
//! - `run_controller` accepts `params: nil`.
//! - `assert_redirected_to` supports `Regexp`, optional failure-message Strings,
//!   and explicit `ActionResponse` second argument.
//! - `assert_error_reported` / `assert_no_error_reported`.
//! - `ActionCable::Connection::TestCase#connect` accepts `session:` / `headers:` / `params:`.
//! - `ActionView::Helpers::FormBuilder#collection_check_boxes` (including block
//!   options like `option.check_box(disabled: true, aria: { describedby: ... })`).
//! - `ActionView::ViewHelpers.link_to` block form.
//! - `Hash#to_query`, `Enumerable#many?`, `String#dasherize`, `Numeric#megabyte`/`kilobyte`,
//!   `Array#find_each`.
//! - `ActiveSupport::TimeZone#local`, `Time#time_zone`, `Date#in_time_zone`.
//! - `ActionController::Base#url_from` and `ActionDispatch::Request#if_none_match_etags`.
//! - `ActiveRecord::Relation#unscope(*parts, **kwargs)`, grouped `sum`/`sum_integer`,
//!   `first_or_create`, `first_or_create!`, and `find_each(batch_size:)`.
//! - `Arel::Attribute#sum` (and `.as(...)`).
//! - `ActiveRecord::Connection#{tables, open_transactions, current_transaction,
//!   update, insert, foreign_keys, alter_table, add_reference}` and
//!   `ActiveRecord::Migration.suppress_messages` / `#suppress_messages`.
//! - `ActiveStorage::Blob#open` and `UploadedTempfile#read(length, outbuf)`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const TEST_HELPER_SRC: &str = r##"ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

class ActiveSupport::TestCase
end
"##;

const INTEGRATION_TEST_SRC: &str = r##"require "test_helper"

class Wave18aDispatchControllerTest < ActionDispatch::IntegrationTest
  test "env_key maps uppercase ACCEPT to HTTP_ACCEPT, params: nil works, and assert_redirected_to supports Regexp and messages" do
    assert_equal "HTTP_ACCEPT", env_key("ACCEPT")
    assert_equal "HTTP_ORIGIN", env_key("ORIGIN")
    assert_equal "CONTENT_TYPE", env_key("CONTENT_TYPE")
    assert_equal "REMOTE_ADDR", env_key("REMOTE_ADDR")
    assert_equal "HTTP_USER_AGENT", env_key("HTTP_USER_AGENT")

    get "/articles", params: nil, headers: { "ACCEPT" => "text/vnd.turbo-stream.html" }
    assert_response :not_acceptable
    assert_equal "text/vnd.turbo-stream.html", request.env["HTTP_ACCEPT"]

    get "/articles", params: nil, headers: { "ACCEPT" => "text/html" }
    assert_response :success
    assert_equal "text/html", request.env["HTTP_ACCEPT"]

    post "/articles", params: { article: { title: "Wave 18a", body: "Enough content here" } }
    assert_redirected_to %r{/articles/\d+}
    assert_redirected_to %r{/articles/\d+}, "redirect should include numeric id"

    assert_no_error_reported do
      1 + 1
    end
    assert_error_reported(RuntimeError) do
      Rails.error.report(RuntimeError.new("boom"))
    end
  end
end
"##;

#[test]
fn cruby_wave18a_runtime_overlay_methods() {
    let run = emit_and_run::real_blog().run_ruby(
        r##"
# 1. Core extensions: Hash#to_query, Enumerable#many?, String#dasherize, Numeric bytes, Array#find_each
raise "to_query failed" unless { b: 2, a: [1, 3] }.to_query == "a%5B%5D=1&a%5B%5D=3&b=2"
raise "to_query ns failed" unless { x: 1 }.to_query("filter") == "filter%5Bx%5D=1"
raise "many? empty" if [].many?
raise "many? one" if [1].many?
raise "many? two" unless [1, 2].many?
raise "many? block" unless [1, 2, 3].many? { |x| x > 1 }
raise "many? block false" if [1, 2].many? { |x| x > 1 }
raise "dasherize failed" unless "board_template_sync".dasherize == "board-template-sync"
raise "byte helpers failed" unless 2.kilobytes == 2048 && 1.megabyte == 1_048_576 && 1.gigabyte == 1_073_741_824
seen = []
[10, 20].find_each(batch_size: 1) { |x| seen << x }
raise "Array#find_each failed" unless seen == [10, 20]

# 2. TimeZone#local, Time#time_zone, Date#in_time_zone
t = Time.utc(2026, 6, 15, 15, 30, 0).in_time_zone("America/Sao_Paulo")
raise "time_zone name failed: #{t.time_zone.name}" unless t.time_zone.name == "America/Sao_Paulo"
local_start = t.time_zone.local(2026, 6, 15, 9, 0, 0)
raise "TimeZone#local failed: #{local_start.iso8601}" unless local_start.hour == 9 && local_start.utc_offset == -10_800
d_zoned = Date.new(2026, 6, 15).in_time_zone("America/Sao_Paulo")
raise "Date#in_time_zone failed: #{d_zoned.iso8601}" unless d_zoned.year == 2026 && d_zoned.month == 6 && d_zoned.day == 15 && d_zoned.hour == 0 && d_zoned.utc_offset == -10_800

# 3. ActionController::Base#url_from and ActionDispatch::Request#if_none_match_etags
require_relative "app/controllers/articles_controller"
req = ActionDispatch::Request.new({ "HTTP_HOST" => "app.example.com", "HTTP_IF_NONE_MATCH" => 'W/"a,b", "def"' }, {})
raise "if_none_match_etags failed: #{req.if_none_match_etags.inspect}" unless req.if_none_match_etags == ['W/"a,b"', '"def"']
ctrl = ArticlesController.new
ctrl.request = req
raise "url_from relative failed" unless ctrl.url_from("/cards/1?q=2") == "/cards/1?q=2"
raise "url_from same host failed" unless ctrl.url_from("http://app.example.com/cards/1") == "http://app.example.com/cards/1"
raise "url_from evil host should be nil" unless ctrl.url_from("https://evil.example/x").nil?
raise "url_from protocol-relative should be nil" unless ctrl.url_from("//evil.example/x").nil?
raise "url_from javascript should be nil" unless ctrl.url_from("javascript:alert(1)").nil?
raise "url_from with userinfo stays on this host" unless ctrl.url_from("http://evil@app.example.com/x") == "http://evil@app.example.com/x"

# 4. FormBuilder#collection_check_boxes & ViewHelpers.link_to block form
Item = Struct.new(:id, :label, :locked)
Host = Struct.new(:item_ids)
host = Host.new([2])
items = [Item.new(1, "Todo", false), Item.new(2, "Done", true)]
fb = ActionView::Helpers::FormBuilder.new("board", host, ActionView::Base.new, {})
html = fb.collection_check_boxes(:item_ids, items, :id, :label) do |opt|
  extra = opt.object.locked ? { disabled: true, aria: { describedby: "done-hint" } } : {}
  opt.label { opt.checkbox(extra) + " ".html_safe + opt.text }
end
raise "collection_check_boxes should be html_safe" unless html.html_safe?
raise "missing hidden input: #{html}" unless html.include?('type="hidden" name="board[item_ids][]"')
raise "missing checked+disabled: #{html}" unless html.include?('checked="checked"') && html.include?('disabled="disabled"') && html.include?('aria-describedby="done-hint"')
# Untrusted plain string returned from block must be HTML-escaped before html_safe
xss_items = [Item.new(1, "<img src=x onerror=alert(1)>", false)]
xss_html = fb.collection_check_boxes(:item_ids, xss_items, :id, :label) { |opt| opt.text }
raise "XSS not escaped: #{xss_html}" if xss_html.include?("<img")
raise "escaped text missing: #{xss_html}" unless xss_html.include?("&lt;img")
link_html = ActionView::ViewHelpers.link_to("/cards/1", class: "pill") { "Open & Go" }
raise "block link_to failed: #{link_html}" unless link_html == '<a class="pill" href="/cards/1">Open &amp; Go</a>' && link_html.html_safe?
quoted_href = ActionView::ViewHelpers.link_to('/x" onmouseover="alert(1)'.html_safe) { "Open" }
raise "block link_to left a quote in href: #{quoted_href}" unless quoted_href == '<a href="/x&quot; onmouseover=&quot;alert(1)">Open</a>'

# 5. Relation#unscope, grouped sum / sum_integer, first_or_create, first_or_create!, find_each(batch_size:)
a1 = Article.create!(title: "grp-a", body: "body one longer")
a2 = Article.create!(title: "grp-a", body: "body two longer")
a3 = Article.create!(title: "grp-b", body: "body three longer")
unscoped_ids = Article.where(title: "grp-a").order(id: :desc).limit(1).unscope(:order, :limit).pluck(:id).sort
raise "unscope(:order, :limit) failed: #{unscoped_ids}" unless unscoped_ids == [a1.id, a2.id].sort
all_after_where = Article.where(title: "grp-a").unscope(where: :title).count
raise "unscope(where: :title) failed: #{all_after_where}" unless all_after_where == 3
grouped_sums = Article.group(:title).sum(:id)
raise "grouped sum failed: #{grouped_sums.inspect}" unless grouped_sums == { "grp-a" => a1.id + a2.id, "grp-b" => a3.id }
grouped_int_sums = Article.group(:title).sum_integer(:id)
raise "grouped sum_integer failed: #{grouped_int_sums.inspect}" unless grouped_int_sums == { "grp-a" => a1.id + a2.id, "grp-b" => a3.id }
raise "none grouped sum failed" unless Article.none.group(:title).sum(:id) == {}
created = Article.where(title: "grp-c").first_or_create!(body: "created body here")
found_again = Article.where(title: "grp-c").first_or_create!(body: "should not overwrite")
raise "first_or_create! failed" unless created.id == found_again.id && found_again.body == "created body here"
batched = []
Article.order(:id).find_each(batch_size: 2) { |a| batched << a.id }
raise "find_each(batch_size:) failed" unless batched.size == 4
bounded = []
Article.find_each(start: a2.id, finish: a2.id) { |a| bounded << a.id }
raise "find_each(start:, finish:) failed: #{bounded.inspect}" unless bounded == [a2.id]
bounded_enum = Article.find_each(start: a2.id, finish: a3.id).map(&:id)
raise "find_each enum bounds failed: #{bounded_enum.inspect}" unless bounded_enum == [a2.id, a3.id]
block_created = Article.where(title: "grp-d").first_or_create! { |a| a.body = "from block before save" }
raise "first_or_create! block failed: #{block_created.body.inspect}" unless block_created.body == "from block before save" && block_created.persisted?
soft = Article.where(title: "grp-e").first_or_create(body: "created body here")
soft_again = Article.where(title: "grp-e").first_or_create(body: "should not overwrite")
raise "first_or_create failed" unless soft.persisted? && soft.id == soft_again.id && soft_again.body == "created body here"
refused = Article.where(title: "grp-f").first_or_create { |a| a.body = "short" }
raise "first_or_create of a record not valid failed: #{refused.body.inspect}" unless refused.new_record? && refused.body == "short"
from_block = Article.where(title: "grp-g").first_or_create { |a| a.body = "from block before save" }
raise "first_or_create block failed: #{from_block.body.inspect}" unless from_block.persisted? && from_block.body == "from block before save"
renamed = Article.where(title: "grp-h").first_or_create(title: "grp-i", body: "attributes win over the scope")
raise "first_or_create attributes failed: #{renamed.title.inspect}" unless renamed.title == "grp-i"
comment = soft.comments.where(commenter: "ann").first_or_create(body: "hi")
raise "first_or_create on a list failed" unless comment.persisted? && comment.article_id == soft.id
begin
  Article.new.comments.where(commenter: "ann").first_or_create(body: "hi")
  raise "first_or_create on the list of an owner not saved created a comment"
rescue ActiveRecord::RecordNotSaved
  nil
end

# 6. Arel::Attribute#sum
sum_node = Article.arel_table[:id].sum
raise "Arel::Attribute#sum failed: #{sum_node}" unless sum_node.to_sql == "articles.id".then { |q| "SUM(#{q})" }
raise "Arel::Attribute#sum.as failed" unless sum_node.as("total").to_sql == "SUM(articles.id) AS total"

# 7. Connection helpers & Migration.suppress_messages
conn = ActiveRecord::Base.connection
raise "connection.tables failed" unless conn.tables.include?("articles")
raise "open_transactions failed" unless conn.open_transactions == 0
Article.transaction do
  raise "open_transactions inside txn failed" unless conn.open_transactions == 1
  raise "current_transaction.joinable? failed" unless conn.current_transaction.joinable?
end
rows_updated = conn.update("UPDATE articles SET title = 'grp-c-updated' WHERE id = #{created.id}")
raise "connection.update failed: #{rows_updated.inspect}" unless rows_updated == 1 && Article.find(created.id).title == "grp-c-updated"
conn.execute("CREATE TABLE fk_parents (id INTEGER PRIMARY KEY)")
conn.execute("CREATE TABLE fk_children (id INTEGER PRIMARY KEY)")
conn.add_reference(:fk_children, :fk_parent, foreign_key: { to_table: :fk_parents, on_delete: :nullify })
fks = conn.foreign_keys(:fk_children)
raise "add_reference foreign_key not created: #{fks.inspect}" unless fks.size == 1 && fks.first.to_table == "fk_parents" && fks.first.column == "fk_parent_id" && fks.first.on_delete == :nullify
conn.execute("CREATE TABLE ref_rows (id INTEGER PRIMARY KEY)")
conn.add_reference(:ref_rows, :owner, default: 7, null: false, index: { unique: true })
conn.add_reference(:ref_rows, :subject, polymorphic: true)
conn.add_reference(:ref_rows, :plain, index: { name: "by_plain" })
conn.execute("INSERT INTO ref_rows (id) VALUES (1)")
owner_id = conn.select_value("SELECT owner_id FROM ref_rows")
raise "add_reference dropped default: #{owner_id.inspect}" unless owner_id.to_i == 7
ref_indexes = conn.select_rows("PRAGMA index_list('ref_rows')").map { |r| [r[1].to_s, r[2].to_i] }.sort
expected = [["by_plain", 0], ["index_ref_rows_on_owner_id", 1], ["index_ref_rows_on_subject", 0]]
raise "add_reference indexes: #{ref_indexes.inspect}" unless ref_indexes == expected
conn.execute("INSERT INTO fk_parents (id) VALUES (7)")
fk_setting = conn.select_value("PRAGMA foreign_keys").to_i
conn.execute("PRAGMA foreign_keys = ON")
conn.add_reference(:ref_rows, :fk_parent, default: 7, foreign_key: true)
raise "add_reference left foreign keys off" unless conn.select_value("PRAGMA foreign_keys").to_i == 1
raise "add_reference default with a foreign key" unless conn.select_value("SELECT fk_parent_id FROM ref_rows").to_i == 7
raise "add_reference lost the foreign key" unless conn.foreign_keys(:ref_rows).size == 1
conn.execute("PRAGMA foreign_keys = #{fk_setting}")
called = false
ActiveRecord::Migration.suppress_messages { called = true }
raise "Migration.suppress_messages failed" unless called

# 8. UploadedTempfile#read(len, outbuf) & ActiveStorage::Blob#open
tf = ActionDispatch::Http::UploadedTempfile.new("hello world", "sample.txt")
frozen_buf = "".freeze
begin
  tf.read(2, frozen_buf)
  raise "expected FrozenError"
rescue FrozenError
  # @pos must stay at 0
end
buf = +""
raise "read 2-arg after FrozenError failed" unless tf.read(5, buf) == "hello" && buf == "hello"
tf.rewind
dest = StringIO.new
IO.copy_stream(tf, dest)
raise "IO.copy_stream failed: #{dest.string.inspect}" unless dest.string == "hello world"
tf.close
tf.unlink

# Blob#open
ActiveRecord.adapter.execute_ddl(<<~SQL)
  CREATE TABLE IF NOT EXISTS active_storage_blobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    key TEXT NOT NULL,
    filename TEXT NOT NULL,
    content_type TEXT,
    metadata TEXT,
    service_name TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    checksum TEXT,
    created_at TEXT NOT NULL
  )
SQL
blob = ActiveStorage::Blob.create_and_upload!("binary-bytes", "bin.dat", "application/octet-stream")
opened = nil
blob.open { |f| opened = f.read }
raise "Blob#open failed: #{opened.inspect}" unless opened == "binary-bytes"

puts "wave18a_runtime_ok"
"##,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "wave18a_runtime_ok\n");
}

#[test]
fn cruby_wave18a_dispatch_and_assertions() {
    let run = emit_and_run::real_blog()
        .write("test/test_helper.rb", TEST_HELPER_SRC)
        .write("test/controllers/wave18a_dispatch_controller_test.rb", INTEGRATION_TEST_SRC)
        .run_test("test/controllers/wave18a_dispatch_controller_test.rb");
    run.assert_passes();
}
