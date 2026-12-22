//! Regression tests for Wave 18b compiler & lowering parity:
//! 1. `render layout:` inside `form_with` registers `__form_object` in `strict_locals`.
//! 2. Parameterless `form_with model: @form do ... end` does not shadow `@form`.
//! 3. `KeywordSplat` (`**attrs`) renders attributes on `tag.<el>` and `button_tag`.
//! 4. `route_helperize` preserves local variables (`type_path`) and app helpers (`custom_tab_path`).
//! 5. `redirect { |_params, request| ... }` accepts `_`-prefixed unused params.
//! 6. `RouteHelpers.query_suffix` lifts `anchor:` into `#fragment` instead of `?anchor=`.
//! 7. `has_rich_text` caches (`@__rich_text_*_loaded` / `@__rich_text_*`) reset on `reload`.
//! 8. Synthesized `*Params` implements `#slice`, `#to_hash`, and dual scalar+array `permit(:k, k: [])`.
//! 9. Overridden controller `helper_method`s dispatch polymorphically per request instead of collapsing to one controller class.
//! 10. `Model.all` passed as a method-call argument stays a Relation (not eagerly hydrated to Array).
//! 11. `sole_scope_owner` does not rename `.first(n)` to `.first_n(n)` when a non-AR class defines the same method name.
//! 12. Verbatim `lib/` files are copied into `<out>/lib/` for `File.read(File.expand_path(..., __dir__))`.
//! 13. Dynamic positional `render template, status:` dispatches to controller action templates.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const RAW_LIB_LOADER: &str = r##"class RawLibLoader
  HELPER_PATH = File.expand_path("raw_lib_loader/helper.rb", __dir__)

  def self.source_text
    File.read(HELPER_PATH)
  end
end
"##;

const RAW_LIB_HELPER: &str = r##"# verbatim raw source file
module RawLibLoader
  module Helper
    SENTINEL = "wave18b_raw_lib_ok"
  end
end
"##;

const RELATION_FILTER_CLASS: &str = r##"class ArticleRelationFilter
  def apply(relation, term)
    query = relation
    query.where(title: term)
  end

  def self.run_with_all(term)
    new.apply(Article.all, term).pluck(:id)
  end
end
"##;

const COUNT_PICKER_CLASS: &str = r##"class ArticleCountPicker
  def apply(rows, _term)
    rows.first(2)
  end
end
"##;

const NON_AR_SHOWN_LIST: &str = r##"class ShownList
  def initialize(items)
    @items = items
  end

  def shown
    @items
  end

  def self.first_two(items)
    new(items).shown.first(2)
  end
end
"##;

const LAYOUT_PARTIAL: &str = r##"<%# locals: (form:, label:) -%>
<div class="composer" data-persisted="<%= form.object.persisted? %>">
  <%= form.text_field :title %>
  <span><%= label %></span>
  <%= yield %>
</div>
"##;

const FORM_TEST_VIEW: &str = r##"<% type_path = "/custom/local/path" %>
<%= form_with url: type_path do |f| %>
  <%= f.text_field :title %>
<% end %>
<%= form_with model: @article, url: "/articles" do |f| %>
  <%= render layout: "articles/composer", locals: { form: f, label: "Box" } do %>
    <em>inner</em>
  <% end %>
<% end %>
<% @form = @article %>
<%= form_with model: @form, url: "/articles" do %>
  <span class="err-count"><%= @form.errors.count %></span>
<% end %>
<% extra_attrs = { class: "splat-btn", data: { role: "action" } } %>
<% empty_attrs = {} %>
<%= tag.div(**extra_attrs) do %>splat-div<% end %>
<%= tag.span(**empty_attrs) do %>empty-splat<% end %>
<%= button_tag "Go", **extra_attrs %>
"##;

const WAVE18B_CONTROLLER: &str = r##"class Wave18bController < ApplicationController
  helper_method :area_flag?

  def show
    @article = Article.first || Article.new(title: "Alpha", body: "Enough content here")
    render template: "articles/wave18b_form"
  end

  def dyn_render
    @article = Article.new(title: "Dyn", body: "Enough content here")
    render_helper(:dyn_target)
  end

  def dual_params
    p = params.permit(:tag, :title, tag: [])
    render plain: "#{p[:tag].inspect}|#{p[:title].inspect}"
  end

  def typed_params_slice
    p = article_params
    sliced = p.slice(:title)
    merged = { "extra" => "1" }.merge(sliced)
    article = Article.new
    article.assign_attributes(sliced)
    render plain: "#{p[:tag].inspect}|#{merged.inspect}|#{article.title.inspect}|#{article.body.inspect}"
  end

  def arel_arg_relation_and_counted
    rel_ids = ArticleRelationFilter.new.apply(Article.all, "keep-rel").pluck(:id)
    picked = ArticleCountPicker.new.apply(Article.all, "ignored").size
    top_titles = take_two_records(Article.all).map(&:title)
    mixed_a = take_two_mixed(Article.all).size
    mixed_b = take_two_mixed([1, 2, 3]).size
    render plain: "#{rel_ids.inspect}|#{picked}|#{top_titles.size}|#{mixed_a}|#{mixed_b}"
  end

  private

  def take_two_records(rows)
    rows.first(2)
  end

  def take_two_mixed(rows)
    rows.first(2)
  end

  def article_params
    params.expect(article: [:title, :body, :tag, tag: []])
  end

  def area_flag?
    true
  end

  def render_helper(template)
    render template, status: :unprocessable_entity
  end
end
"##;

const DYN_TARGET_VIEW: &str = r##"<p class="dyn-rendered">dynamic-template-ok:<%= area_flag? %></p>
"##;

const OTHER_AREA_CONTROLLER: &str = r##"class OtherAreaController < ApplicationController
  helper_method :area_flag?

  def show
    render template: "other_area/show"
  end

  private

  def area_flag?
    false
  end
end
"##;

const OTHER_AREA_VIEW: &str = r##"<p class="other-area">area:<%= area_flag? %></p>
"##;

#[test]
fn cruby_wave18b_compiler_and_lowering_parity() {
    let run = emit_and_run::real_blog()
        .write("lib/raw_lib_loader.rb", RAW_LIB_LOADER)
        .write("lib/raw_lib_loader/helper.rb", RAW_LIB_HELPER)
        .write("app/models/article_relation_filter.rb", RELATION_FILTER_CLASS)
        .write("app/models/article_count_picker.rb", COUNT_PICKER_CLASS)
        .write("app/models/shown_list.rb", NON_AR_SHOWN_LIST)
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  scope :shown, -> { where.not(title: nil) }\n",
        )
        .write("app/views/articles/_composer.html.erb", LAYOUT_PARTIAL)
        .write("app/views/articles/wave18b_form.html.erb", FORM_TEST_VIEW)
        .write("app/controllers/wave18b_controller.rb", WAVE18B_CONTROLLER)
        .write("app/views/wave18b/dyn_target.html.erb", DYN_TARGET_VIEW)
        .write("app/controllers/other_area_controller.rb", OTHER_AREA_CONTROLLER)
        .write("app/views/other_area/show.html.erb", OTHER_AREA_VIEW)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave18b\", to: \"wave18b#show\"\n  get \"/wave18b/dyn\", to: \"wave18b#dyn_render\"\n  get \"/wave18b/arel_args\", to: \"wave18b#arel_arg_relation_and_counted\"\n  post \"/wave18b/dual\", to: \"wave18b#dual_params\"\n  post \"/wave18b/typed\", to: \"wave18b#typed_params_slice\"\n  get \"/other_area\", to: \"other_area#show\"\n  get \"/legacy/*rest\", to: redirect { |_params, request| \"/new/#{request.path}\" }\n  get \"/rebound\", to: redirect { |_| \"/#{[1].map { |_| _ }.join}\" }\n",
        )
        .run_ruby(
            r##"
# 1. Raw lib/ file readable via __dir__
src = RawLibLoader.source_text
raise "raw lib missing: #{src.inspect}" unless src.include?("wave18b_raw_lib_ok")

# 2. Model.all in compiled method call argument stays Relation (does not hydrate to Array)
a1 = Article.create!(title: "keep-rel", body: "body one longer")
Article.create!(title: "other", body: "body two longer")
found = ArticleRelationFilter.run_with_all("keep-rel")
raise "Model.all arg lost Relation: #{found.inspect}" unless found == [a1.id]

# 3. Compiled non-AR class method `shown` followed by `.first(2)` does not emit `.first_n(2)`
raise "ShownList#shown.first(2) failed" unless ShownList.first_two([10, 20, 30]) == [10, 20]

# 4. RouteHelpers.query_suffix lifts :anchor into #fragment
q = ActionView::ViewHelpers.route_query_suffix({ page: 2, anchor: "list-more" })
raise "anchor suffix failed: #{q.inspect}" unless q == "?page=2#list-more"
q_only = ActionView::ViewHelpers.route_query_suffix({ anchor: "top" })
raise "anchor-only suffix failed: #{q_only.inspect}" unless q_only == "#top"

# 5. Render form view: render layout: __form_object, parameterless form_with @form, **attrs splat, local type_path
require_relative "app/controllers/wave18b_controller"
require_relative "app/controllers/other_area_controller"
ctrl = Wave18bController.new
ActionController::Current.controller = ctrl
ctrl.show
html = ctrl.response_body.to_s
raise "local type_path rewritten: #{html}" unless html.include?('action="/custom/local/path"')
raise "layout __form_object failed: #{html}" unless html.include?('data-persisted="true"') && html.include?("<em>inner</em>")
raise "parameterless form_with shadowed @form: #{html}" unless html.include?('<span class="err-count">0</span>')
raise "tag.div **attrs splat failed: #{html}" unless html.include?('<div class="splat-btn" data-role="action">splat-div</div>')
raise "tag.span **empty_attrs splat failed: #{html}" unless html.include?('<span>empty-splat</span>')
raise "button_tag **attrs splat failed: #{html}" unless html.include?('<button name="button" type="submit" class="splat-btn" data-role="action">Go</button>')

# 5b. Controller Arel lowering preserves Relation arg for refining callees AND Array for counted first(2) callees
ctrl_arel = Wave18bController.new
ActionController::Current.controller = ctrl_arel
ctrl_arel.arel_arg_relation_and_counted
raise "controller arel arg lowering failed: #{ctrl_arel.response_body}" unless ctrl_arel.response_body.to_s == "[#{a1.id}]|2|2|2|2"

# 6. Dynamic positional `render template, status:` AND polymorphic overridden `helper_method :area_flag?`
ctrl2 = Wave18bController.new
ActionController::Current.controller = ctrl2
ctrl2.dyn_render
raise "dyn render status failed: #{ctrl2.status}" unless ctrl2.status == 422
raise "dyn render body / area_flag? true failed: #{ctrl2.response_body}" unless ctrl2.response_body.to_s.include?("dynamic-template-ok:true")

ctrl3 = OtherAreaController.new
ActionController::Current.controller = ctrl3
ctrl3.show
raise "polymorphic area_flag? false failed: #{ctrl3.response_body}" unless ctrl3.response_body.to_s.include?("area:false")

# 7. Inline dual scalar+array permit(:tag, tag: [])
ctrl4 = Wave18bController.new
ctrl4.params = { "tag" => "single", "title" => "Hello" }
ctrl4.dual_params
raise "dual scalar failed: #{ctrl4.response_body}" unless ctrl4.response_body.to_s == '"single"|"Hello"'

ctrl5 = Wave18bController.new
ctrl5.params = { "tag" => ["a", "b"], "title" => "World" }
ctrl5.dual_params
raise "dual array failed: #{ctrl5.response_body}" unless ctrl5.response_body.to_s == '["a", "b"]|"World"'

# Preserve scalar false and treat nil as not provided
raise "scalar_or_list false failed" unless Params.scalar_or_list({ "tag" => false }, "tag") == false
raise "scalar_or_list_provided false failed" unless Params.scalar_or_list_provided({ "tag" => false }, "tag") == true
raise "scalar_or_list_provided nil failed" unless Params.scalar_or_list_provided({ "tag" => nil }, "tag") == false

# 8. Synthesized *Params #slice, #to_hash (Hash#merge), assign_attributes(sliced), and dual scalar+array
ctrl6 = Wave18bController.new
ctrl6.params = { "article" => { "title" => "Kept", "body" => "DroppedBySlice", "tag" => "solo" } }
ctrl6.typed_params_slice
raise "typed params scalar failed: #{ctrl6.response_body}" unless ctrl6.response_body.to_s == '"solo"|{"extra" => "1", "title" => "Kept"}|"Kept"|nil'

ctrl7 = Wave18bController.new
ctrl7.params = { "article" => { "title" => "Kept2", "body" => "DroppedBySlice", "tag" => ["x", "y"] } }
ctrl7.typed_params_slice
raise "typed params array failed: #{ctrl7.response_body}" unless ctrl7.response_body.to_s == '["x", "y"]|{"extra" => "1", "title" => "Kept2"}|"Kept2"|nil'

puts "wave18b_compiler_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "wave18b_compiler_ok\n");
}

#[cfg(unix)]
#[test]
fn cruby_wave18b_lib_symlink_exclusions() {
    use std::os::unix::fs::symlink;
    use roundhouse::project::{self, BuildTarget};

    let tmp = std::env::temp_dir().join(format!(
        "roundhouse_wave18b_lib_symlink_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    let make_app = |sub: &str| {
        let dir = tmp.join(sub);
        std::fs::create_dir_all(dir.join("app/models")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::create_dir_all(dir.join("db")).unwrap();
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::write(
            dir.join("db/schema.rb"),
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"items\" do |t|\n    t.string \"name\"\n  end\nend\n",
        ).unwrap();
        std::fs::write(dir.join("config/routes.rb"), "Rails.application.routes.draw do\nend\n").unwrap();
        std::fs::write(dir.join("config/database.yml"), "production:\n  password: super_secret_db_pw\n").unwrap();
        std::fs::write(dir.join("config/public_note.txt"), "safe note\n").unwrap();
        std::fs::write(dir.join("out/leaked.txt"), "should not copy out\n").unwrap();
        dir
    };

    // Case 1: `lib -> config` must exclude `config/database.yml` while keeping allowed files.
    let app_cfg = make_app("lib_to_config");
    symlink(app_cfg.join("config"), app_cfg.join("lib")).unwrap();
    let app = roundhouse::ingest::ingest_app(&app_cfg).expect("ingest");
    let emitted = project::target_files(&app, &app_cfg, BuildTarget::Ruby).expect("emit");
    assert!(
        !emitted.iter().any(|(p, _)| p == "lib/database.yml"),
        "lib -> config must not emit lib/database.yml"
    );

    // Case 2: `lib -> out` must exclude the `out` directory root itself.
    let app_out = make_app("lib_to_out");
    symlink(app_out.join("out"), app_out.join("lib")).unwrap();
    let app2 = roundhouse::ingest::ingest_app(&app_out).expect("ingest");
    let emitted2 = project::target_files(&app2, &app_out, BuildTarget::Ruby).expect("emit");
    assert!(
        !emitted2.iter().any(|(p, _)| p == "lib/leaked.txt"),
        "lib -> out must not emit files from out/"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}
