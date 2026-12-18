//! `f.selet` as Rails' `Tags::Select` renders it: a container of pairs typed as such (a Hash's `to_a`, lobsters'
//! `User::AVATAR_SOURCES.to_a`) gives each option its first as text and last as value, and a `required: true` select
//! of one row with no `prompt:` gets the blank `<option value="" label=" ">` (`placeholder_required?`). `f.check_box`
//! takes its third and fourth arguments as the checked and unchecked values, a `checked:` option over the record, and
//! carries `disabled` and `form` to its hidden field, which `include_hidden: false` drops. Shared by
//! `emit_and_run::select_pairs_required` (ruby) and `spinel_toolchain::select_pairs_required` (the Spinel lane).

use super::emit_and_run;

pub const TEST: &str = "test/controllers/select_probes_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  SOURCES = { Gravatar: \"g\", GitHub: \"h\" }\n\n  def tag_list\n    [\"x\"].first(0)\n  end\n",
        )
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/select_probe\", to: \"select_probes#show\"\n",
        )
        .write(
            "app/controllers/select_probes_controller.rb",
            "class SelectProbesController < ApplicationController\n  def show\n    @article = Article.new(title: \"h\", body: \"s\")\n  end\nend\n",
        )
        .write(
            "app/views/select_probes/show.html.erb",
            "<%= form_with model: @article, url: \"/select_probe\" do |f| %>\n<p id=\"pairs\"><%= f.select :title, Article::SOURCES.to_a %></p>\n<p id=\"required\"><%= f.select :body, [ [ \"None\", \"n\" ], [ \"Some\", \"s\" ] ], required: true %></p>\n<p id=\"sized\"><%= f.select :body, [ [ \"None\", \"n\" ] ], required: true, size: 3 %></p>\n<p id=\"one_row\"><%= f.select :body, [ [ \"None\", \"n\" ] ], required: true, size: \"1\" %></p>\n<p id=\"no_prompt\"><%= f.select :body, [ [ \"None\", \"n\" ] ], prompt: nil, required: true %></p>\n<p id=\"custom\"><%= f.check_box :title, {}, \"h\", \"no\" %></p>\n<p id=\"forced\"><%= f.check_box :body, { disabled: true, checked: true }, aria: { describedby: \"hint\" } %></p>\n<p id=\"bare\"><%= f.check_box :body, { form: \"other\", include_hidden: false } %></p>\n<p id=\"unforced\"><%= f.check_box :title, { checked: false } %></p>\n<p id=\"runtime_value\"><%= f.check_box :title, {}, @article.title, \"no\" %></p>\n<p id=\"nil_hidden\"><%= f.check_box :body, { include_hidden: nil } %></p>\n<p id=\"runtime_checked\"><%= f.check_box :body, { checked: @article.new_record? } %></p>\n<p id=\"runtime_required\"><%= f.select :body, [ [ \"None\", \"n\" ] ], required: @article.new_record? %></p>\n<p id=\"multi\"><%= f.select :title, options_for_select([ [ \"One\", \"1\" ] ].map { |t| [ t[0], t[1], { \"data-title\" => ERB::Util.html_escape(\"<b>\" + t[0] + \"</b>\") } ] }, []), {}, { multiple: true } %></p>\n<p id=\"padded_size\"><%= f.select :body, [ [ \"None\", \"n\" ] ], required: true, size: \"01\" %></p>\n<p id=\"multi_disabled\"><%= f.select :body, [ [ \"None\", \"n\" ] ], {}, { multiple: true, disabled: true } %></p>\n<p id=\"multi_named\"><%= f.select :body, [ [ \"None\", \"n\" ] ], {}, { multiple: true, name: \"tags[]\" } %></p>\n<p id=\"multi_flag\"><%= f.select :body, [ [ \"None\", \"n\" ] ], { include_hidden: @article.persisted? }, { multiple: true } %></p>\n<p id=\"foreign_util\"><%= f.select :title, options_for_select([ [ \"One\", \"1\" ] ].map { |t| [ t[0], t[1], { \"data-x\" => Reports::Util.html_escape(\"\\\"\" + t[0]) } ] }, []) %></p>\n<p id=\"blank_text\"><%= f.select :title, [ [ \"G\", \"g\" ], [ \"H\", \"h\" ] ], include_blank: \"Pick one\" %></p>\n<p id=\"prompt_set\"><%= f.select :title, [ [ \"G\", \"g\" ] ], prompt: \"Choose\" %></p>\n<p id=\"explicit_multi\"><%= f.select :title, options_for_select([ [ \"GitHub\", \"h\" ], [ \"Gravatar\", \"g\" ] ], [ \"h\" ]), {}, { multiple: true } %></p>\n<% show_hidden = false %>\n<p id=\"setup_first\"><%= f.select :body, [ \"n\" ].map { |x| show_hidden = true; [ x, x ] }, { include_hidden: show_hidden }, { multiple: true } %></p>\n<% needed = true %>\n<p id=\"opt_order\"><%= f.select :body, [ [ \"None\", \"n\" ] ], {}, { class: [ needed = false, \"picker\" ].last, required: needed } %></p>\n<% picks = [ \"h\", \"g\" ] %>\n<p id=\"option_once\"><%= f.select :title, [ [ \"Next\", picks.shift ] ] %></p>\n<p id=\"empty_list\"><%= f.select :tag_list, [ [ \"X\", \"x\" ] ], { prompt: \"Choose tags\" } %></p>\n<p id=\"triple\"><%= f.select :title, options_for_select([ [ \"One\", \"1\", { \"data-x\" => \"y\" } ], [ @article.title, \"h\" ] ], \"h\") %></p>\n<% end %>\n<%= form_with model: Comment.new(article_id: 1), url: \"/select_probe\" do |c| %>\n<p id=\"int_padded\"><%= c.check_box :article_id, {}, \"01\", \"0\" %></p>\n<p id=\"prompt_blank\"><%= c.select :commenter, [ [ \"G\", \"g\" ] ], { prompt: true, include_blank: true } %></p>\n<p id=\"prompt_text\"><%= c.select :body, [ [ \"G\", \"g\" ] ], { prompt: \"Choose\" }, { class: \"c\" } %></p>\n<% flag_on = true %>\n<p id=\"prompt_runtime_true\"><%= c.select :commenter, [ [ \"G\", \"g\" ] ], { prompt: flag_on } %></p>\n<% flag_off = false %>\n<p id=\"prompt_runtime_false\"><%= c.select :commenter, [ [ \"G\", \"g\" ] ], { prompt: flag_off } %></p>\n<p id=\"int_runtime\"><%= c.check_box :article_id, {}, @article.title.length.to_s, \"0\" %></p>\n<% end %>\n<% bad = Article.new(title: \"\", body: \"long enough body\") %>\n<% bad.valid? %>\n<%= form_with model: bad, url: \"/select_probe\" do |b| %>\n<p id=\"multi_err\"><%= b.select :title, [ [ \"One\", \"1\" ] ], {}, { multiple: true } %></p>\n<p id=\"multi_runtime_disabled\"><%= b.select :body, [ [ \"None\", \"n\" ] ], {}, { multiple: true, disabled: bad.new_record? } %></p>\n<p id=\"multi_err_kept\"><%= b.select :title, [ [ \"One\", \"1\" ] ], { include_hidden: bad.new_record? }, { multiple: true } %></p>\n<p id=\"multi_err_dropped\"><%= b.select :title, [ [ \"One\", \"1\" ] ], { include_hidden: bad.persisted? }, { multiple: true } %></p>\n<% end %>\n",
        )
        .write("app/models/reports/util.rb", "module Reports\n  module Util\n    def self.html_escape(text)\n      text\n    end\n  end\nend\n")
        .write(
            TEST,
            r#"require "test_helper"

class SelectProbesControllerTest < ActionDispatch::IntegrationTest
  test "select options are Rails'" do
    get "/select_probe"
    assert_response :success
    assert_equal %(<p id="pairs"><select name="article[title]" id="article_title"><option value="g">Gravatar</option><option selected="selected" value="h">GitHub</option></select></p>), response.body[%r{<p id="pairs">.*?</p>}]
    assert_equal %(<p id="required"><select name="article[body]" id="article_body" required="required"><option value="" label=" "></option><option value="n">None</option><option selected="selected" value="s">Some</option></select></p>), response.body[%r{<p id="required">.*?</p>}]
    assert_equal %(<p id="one_row"><select name="article[body]" id="article_body" required="required" size="1"><option value="" label=" "></option><option value="n">None</option></select></p>), response.body[%r{<p id="one_row">.*?</p>}]
    assert_equal %(<p id="no_prompt"><select name="article[body]" id="article_body" required="required"><option value="" label=" "></option><option value="n">None</option></select></p>), response.body[%r{<p id="no_prompt">.*?</p>}]
    multi = response.body[%r{<p id="multi">.*?</p>}]
    assert_includes multi, %(<p id="multi"><input name="article[title][]" type="hidden" value="" /><select name="article[title][]" id="article_title" multiple="multiple">)
    assert_includes multi, %(data-title="&lt;b&gt;One&lt;/b&gt;")
    assert_equal %(<p id="runtime_value"><input name="article[title]" type="hidden" value="no" /><input type="checkbox" value="h" checked="checked" name="article[title]" id="article_title" /></p>), response.body[%r{<p id="runtime_value">.*?</p>}]
    assert_equal %(<p id="nil_hidden"><input type="checkbox" value="1" name="article[body]" id="article_body" /></p>), response.body[%r{<p id="nil_hidden">.*?</p>}]
    assert_equal %(<p id="runtime_checked"><input name="article[body]" type="hidden" value="0" /><input type="checkbox" value="1" checked="checked" name="article[body]" id="article_body" /></p>), response.body[%r{<p id="runtime_checked">.*?</p>}]
    assert_equal %(<p id="runtime_required"><select name="article[body]" id="article_body" required="required"><option value="" label=" "></option><option value="n">None</option></select></p>), response.body[%r{<p id="runtime_required">.*?</p>}]
    assert_equal %(<p id="padded_size"><select name="article[body]" id="article_body" required="required" size="01"><option value="" label=" "></option><option value="n">None</option></select></p>), response.body[%r{<p id="padded_size">.*?</p>}]
    assert_equal %(<p id="custom"><input name="article[title]" type="hidden" value="no" /><input type="checkbox" value="h" checked="checked" name="article[title]" id="article_title" /></p>), response.body[%r{<p id="custom">.*?</p>}]
    assert_equal %(<p id="forced"><input name="article[body]" disabled="disabled" type="hidden" value="0" /><input disabled="disabled" type="checkbox" value="aria {describedby: &quot;hint&quot;}" checked="checked" name="article[body]" id="article_body" /></p>), response.body[%r{<p id="forced">.*?</p>}]
    assert_equal %(<p id="bare"><input form="other" type="checkbox" value="1" name="article[body]" id="article_body" /></p>), response.body[%r{<p id="bare">.*?</p>}]
    assert_equal %(<p id="unforced"><input name="article[title]" type="hidden" value="0" /><input type="checkbox" value="1" name="article[title]" id="article_title" /></p>), response.body[%r{<p id="unforced">.*?</p>}]
    assert_equal %(<p id="sized"><select name="article[body]" id="article_body" required="required" size="3"><option value="n">None</option></select></p>), response.body[%r{<p id="sized">.*?</p>}]
    flunk "int_padded: #{response.body[%r{<p id="int_padded">.*?</p>}]}" unless response.body[%r{<p id="int_padded">.*?</p>}].to_s.include?(%(<input type="checkbox" value="01" checked="checked" name="comment[article_id]" id="comment_article_id" />))
    flunk "int_runtime: #{response.body[%r{<p id="int_runtime">.*?</p>}]}" unless response.body[%r{<p id="int_runtime">.*?</p>}].to_s.include?(%(<input type="checkbox" value="1" checked="checked" name="comment[article_id]" id="comment_article_id" />))
    flunk "multi_err: #{response.body[%r{<p id="multi_err">.*?</p>}]}" unless response.body[%r{<p id="multi_err">.*?</p>}] == %(<p id="multi_err"><div class="field_with_errors"><input name="article[title][]" type="hidden" value="" /></div><div class="field_with_errors"><select name="article[title][]" id="article_title" multiple="multiple"><option value="1">One</option></select></div></p>)
    flunk "multi_runtime_disabled: #{response.body[%r{<p id="multi_runtime_disabled">.*?</p>}]}" unless response.body[%r{<p id="multi_runtime_disabled">.*?</p>}] == %(<p id="multi_runtime_disabled"><input disabled="disabled" name="article[body][]" type="hidden" value="" /><select name="article[body][]" id="article_body" multiple="multiple" disabled="disabled"><option value="n">None</option></select></p>)
    assert_equal %(<p id="blank_text"><select name="article[title]" id="article_title"><option value="">Pick one</option><option value="g">G</option><option selected="selected" value="h">H</option></select></p>), response.body[%r{<p id="blank_text">.*?</p>}]
    assert_equal %(<p id="prompt_set"><select name="article[title]" id="article_title"><option value="g">G</option></select></p>), response.body[%r{<p id="prompt_set">.*?</p>}]
    assert_equal %(<p id="prompt_blank"><select name="comment[commenter]" id="comment_commenter"><option value="">Please select</option><option value="" label=" "></option><option value="g">G</option></select></p>), response.body[%r{<p id="prompt_blank">.*?</p>}]
    assert_equal %(<p id="prompt_runtime_true"><select name="comment[commenter]" id="comment_commenter"><option value="">Please select</option><option value="g">G</option></select></p>), response.body[%r{<p id="prompt_runtime_true">.*?</p>}]
    assert_equal %(<p id="prompt_runtime_false"><select name="comment[commenter]" id="comment_commenter"><option value="g">G</option></select></p>), response.body[%r{<p id="prompt_runtime_false">.*?</p>}]
    assert_equal %(<p id="option_once"><select name="article[title]" id="article_title"><option selected="selected" value="h">Next</option></select></p>), response.body[%r{<p id="option_once">.*?</p>}]
    assert_equal %(<p id="empty_list"><select name="article[tag_list]" id="article_tag_list"><option value="">Choose tags</option><option value="x">X</option></select></p>), response.body[%r{<p id="empty_list">.*?</p>}]
    assert_equal %(<p id="prompt_text"><select name="comment[body]" id="comment_body" class="c"><option value="">Choose</option><option value="g">G</option></select></p>), response.body[%r{<p id="prompt_text">.*?</p>}]
    assert_equal %(<p id="triple"><select name="article[title]" id="article_title"><option value="1" data-x="y">One</option><option selected="selected" value="h">h</option></select></p>), response.body[%r{<p id="triple">.*?</p>}]
    assert_equal %(<p id="multi_disabled"><input disabled="disabled" name="article[body][]" type="hidden" value="" /><select name="article[body][]" id="article_body" multiple="multiple" disabled="disabled"><option value="n">None</option></select></p>), response.body[%r{<p id="multi_disabled">.*?</p>}]
    assert_equal %(<p id="multi_named"><input name="tags[]" type="hidden" value="" /><select id="article_body" multiple="multiple" name="tags[]"><option value="n">None</option></select></p>), response.body[%r{<p id="multi_named">.*?</p>}]
    assert_equal %(<p id="multi_flag"><select name="article[body][]" id="article_body" multiple="multiple"><option value="n">None</option></select></p>), response.body[%r{<p id="multi_flag">.*?</p>}]
    flunk "explicit_multi: #{response.body[%r{<p id="explicit_multi">.*?</p>}]}" unless response.body[%r{<p id="explicit_multi">.*?</p>}] == %(<p id="explicit_multi"><input name="article[title][]" type="hidden" value="" /><select name="article[title][]" id="article_title" multiple="multiple"><option selected="selected" value="h">GitHub</option><option value="g">Gravatar</option></select></p>)
    flunk "setup_first: #{response.body[%r{<p id="setup_first">.*?</p>}]}" unless response.body[%r{<p id="setup_first">.*?</p>}] == %(<p id="setup_first"><input name="article[body][]" type="hidden" value="" /><select name="article[body][]" id="article_body" multiple="multiple"><option value="n">n</option></select></p>)
    flunk "opt_order: #{response.body[%r{<p id="opt_order">.*?</p>}]}" unless response.body[%r{<p id="opt_order">.*?</p>}] == %(<p id="opt_order"><select name="article[body]" id="article_body" class="picker"><option value="n">None</option></select></p>)
    flunk "multi_err_kept: #{response.body[%r{<p id="multi_err_kept">.*?</p>}]}" unless response.body[%r{<p id="multi_err_kept">.*?</p>}] == %(<p id="multi_err_kept"><div class="field_with_errors"><input name="article[title][]" type="hidden" value="" /></div><div class="field_with_errors"><select name="article[title][]" id="article_title" multiple="multiple"><option value="1">One</option></select></div></p>)
    flunk "multi_err_dropped: #{response.body[%r{<p id="multi_err_dropped">.*?</p>}]}" unless response.body[%r{<p id="multi_err_dropped">.*?</p>}] == %(<p id="multi_err_dropped"><div class="field_with_errors"><select name="article[title][]" id="article_title" multiple="multiple"><option value="1">One</option></select></div></p>)
    assert_includes response.body[%r{<p id="foreign_util">.*?</p>}], %(data-x="&quot;One")
  end
end
"#,
        )
}
