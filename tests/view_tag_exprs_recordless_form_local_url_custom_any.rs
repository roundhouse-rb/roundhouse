//! View lowering fixes:
//! 1. Expression-position `tag.<el>(...)` (with nested tags and blocks) inside views.
//! 2. Recordless `form_with scope: :tag, url: ...` skipping field-error checks and
//!    propagating `recordless` into form-builder partials (plus `form.select` `selected:`).
//! 3. Local URL variables in `link_to label, path` not synthesizing nonexistent
//!    `RouteHelpers.<name>_path(<name>.id)`.
//! 4. Preserving `x.any?` in views when an app class or `Data.define` defines
//!    `def any?` without `def empty?`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const CONFIG: &str = "Rails.application.configure do\n  config.eager_load = false\nend\n";

const SCHEMA: &str = r#"ActiveRecord::Schema.define do
  create_table "tags" do |t|
    t.string "name"
    t.integer "team_id"
  end
end
"#;

const ROUTES: &str = r#"Rails.application.routes.draw do
  resources :tags, only: [:index, :create]
  get "/items", to: "items#index", as: :items
end
"#;

const TAG_MODEL: &str = r#"class Tag < ActiveRecord::Base
  validates :name, presence: true
end
"#;

const PEOPLE_DATA: &str = r#"class PeoplePair
  Pair = Data.define(:requester, :approver) do
    def any?
      requester.present? || approver.present?
    end
  end
end
"#;

const APPLICATION_CONTROLLER: &str = r#"class ApplicationController < ActionController::Base
end
"#;

const ITEMS_CONTROLLER: &str = r#"class ItemsController < ApplicationController
  def index
    @tabs = [[:items, "Items", "/items"], [:tags, "Tags", "/tags"]]
    @picks = ["a", "b"]
    @people_present = PeoplePair::Pair.new(requester: "alice@example.com", approver: nil)
    @people_empty = PeoplePair::Pair.new(requester: nil, approver: nil)
    @tag = Tag.new(name: "alpha")
    @tag_choices = [Tag.new(id: 1, name: "One"), Tag.new(id: 2, name: "Two")]
  end
end
"#;

const MODAL_PARTIAL: &str = r#"<%# locals: (title:, head: nil, foot: nil) -%>
<aside class="modal">
  <header>
    <h2><%= title %></h2>
    <%= head %>
  </header>
  <div class="body"><%= yield %></div>
  <%= foot %>
</aside>
"#;

const TEAM_SELECT_PARTIAL: &str = r#"<%# locals: (form:, id:) -%>
<%= form.label :team_id, "Team", for: id %>
<%= form.select :team_id, [["Core", "1"], ["Ops", "2"]], { selected: "2" }, id: id %>
"#;

const TAG_BADGE_PARTIAL: &str = r#"<%# locals: (tag:) -%>
<span class="tag-name"><%= tag.name %></span>
"#;

const ENTRY_PARTIAL: &str = r#"<%# locals: (people:) -%>
<% if people.any? %>
  <p class="people">Found: <%= people.requester %></p>
<% else %>
  <p class="people-none">None</p>
<% end %>
"#;

const INDEX_VIEW: &str = r#"<section class="page">
  <%= render layout: "items/modal", locals: {
        title: "Palette",
        head: tag.label(
          tag.span("Search", class: "visually-hidden") +
            tag.input(type: "text", class: "nav-input", placeholder: "Find"),
          class: "nav-field"
        ),
        foot: tag.footer(class: "nav-foot", aria: { hidden: true }) {
          safe_join([
            tag.span { tag.kbd("Up") + tag.kbd("Down") + " move" },
            tag.span { tag.kbd("Enter") + " open" }
          ])
        }
      } do %>
    <p>Inside modal</p>
  <% end %>

  <nav>
    <% @tabs.each do |key, label, path| %>
      <%= link_to tag.span(label, class: "control-label"), path, class: "tab", data: { key: key } %>
    <% end %>
    <%= link_to(tag.span { concat("Hello") }, "/items", class: "concat-link") %>
    <%= link_to(tag.div(class: "nested-concat") { concat(tag.span { concat("A") }); concat("B") }, "/items", class: "nested-link") %>
    <% mut_path = "/old" %>
    <%= link_to((mut_path = "/new"; "Mutated"), mut_path, class: "mut-link") %>
  </nav>

  <%= form_with url: tags_path, method: :post, scope: :tag do |f| %>
    <%= f.label :name, "Tag name", for: "new_tag_name" %>
    <%= f.text_field :name, id: "new_tag_name" %>
    <%= render "items/team_select", form: f, id: "new_tag_team" %>
    <%= f.select :name, ["a", "b"], { selected: @picks.shift }, id: "once_select" %>
    <%= f.select :team_id, [["One", 1], ["Two", 2]], { selected: nil }, multiple: true, id: "nil_multi" %>
    <%= f.select :team_id, [["One", 1], ["Two", 2]], { selected: [1, 2] }, multiple: true, id: "int_multi" %>
    <%= f.select :team_id, [["One", 1], ["Two", 2]], { selected: [2] }, id: "arr_single" %>
    <%= f.select :team_id, options_for_select([1, 2], 2), { selected: [1] }, id: "ofs_override" %>
    <%= f.select :team_id, options_for_select([1, 2], [2]), { selected: 1 }, id: "ofs_arr" %>
    <%= f.select :team_id, options_from_collection_for_select(@tag_choices, :id, :name, 2), { selected: [1] }, id: "ofc_override" %>
    <%= f.submit "Create" %>
  <% end %>
  <span class="picks-left"><%= @picks.join(",") %></span>

  <%= render "items/tag_badge", tag: @tag %>
  <%= render "items/entry", people: @people_present %>
  <%= render "items/entry", people: @people_empty %>
</section>
"#;

#[test]
fn view_tag_exprs_recordless_form_local_url_and_custom_any_render_in_ruby() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", ROUTES)
        .write("app/models/tag.rb", TAG_MODEL)
        .write("app/models/people_pair.rb", PEOPLE_DATA)
        .write("app/controllers/application_controller.rb", APPLICATION_CONTROLLER)
        .write("app/controllers/items_controller.rb", ITEMS_CONTROLLER)
        .write("app/views/items/_modal.html.erb", MODAL_PARTIAL)
        .write("app/views/items/_team_select.html.erb", TEAM_SELECT_PARTIAL)
        .write("app/views/items/_tag_badge.html.erb", TAG_BADGE_PARTIAL)
        .write("app/views/items/_entry.html.erb", ENTRY_PARTIAL)
        .write("app/views/items/index.html.erb", INDEX_VIEW)
        .run_ruby(
            r#"
require "stringio"
require_relative "main"

status, _headers, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/items",
  "QUERY_STRING" => "",
  "rack.input" => StringIO.new("")
)
html = +""
body.each { |chunk| html << chunk }
raise "expected 200, got #{status}: #{html}" unless status == 200
puts html
"#,
        );
    run.assert_passes();
    let html = &run.stdout;

    // 1. Expression-position tag builder (nested + block + safe_join) renders unescaped HTML.
    assert!(
        html.contains(r#"<label class="nav-field"><span class="visually-hidden">Search</span><input type="text" class="nav-input" placeholder="Find"></label>"#),
        "expected unescaped head tag builder markup, got:\n{html}"
    );
    assert!(
        html.contains(r#"<footer class="nav-foot" aria-hidden="true"><span><kbd>Up</kbd><kbd>Down</kbd> move</span><span><kbd>Enter</kbd> open</span></footer>"#),
        "expected unescaped foot tag builder block markup, got:\n{html}"
    );
    // Partial with param named `tag` still reads `tag.name`.
    assert!(
        html.contains(r#"<span class="tag-name">alpha</span>"#),
        "expected tag param read preserved, got:\n{html}"
    );

    // 2. Local URL variable `path` and inline `tag.span` label inside `link_to`.
    assert!(
        html.contains(r#"href="/items"><span class="control-label">Items</span></a>"#),
        "expected local URL link_to with tag.span label, got:\n{html}"
    );
    assert!(
        html.contains(r#"href="/tags"><span class="control-label">Tags</span></a>"#),
        "expected second local URL link_to, got:\n{html}"
    );

    // 3. Recordless `form_with scope: :tag` and its form partial render without nil errors
    //    or bogus `<select selected=...>` attributes.
    assert!(
        html.contains(r#"name="tag[name]""#) && html.contains(r#"name="tag[team_id]""#),
        "expected recordless scope: :tag inputs, got:\n{html}"
    );
    assert!(
        !html.contains(r#"<select name="tag[team_id]" selected="#),
        "selected: option must not leak onto <select>, got:\n{html}"
    );
    assert!(
        html.contains(r#"<option selected="selected" value="2">Ops</option>"#),
        "expected selected: option to mark matching <option>, got:\n{html}"
    );

    // 4. Custom `Data.define#any?` without `#empty?`.
    assert!(
        html.contains(r#"<p class="people">Found: alice@example.com</p>"#),
        "expected truthy custom any? branch, got:\n{html}"
    );
    assert!(
        html.contains(r#"<p class="people-none">None</p>"#),
        "expected falsy custom any? branch, got:\n{html}"
    );

    // 5. Capture concat normalization in expression-position tag blocks (flat + nested).
    assert!(
        html.contains(r#"class="concat-link" href="/items"><span>Hello</span></a>"#)
            || html.contains(r#"href="/items" class="concat-link"><span>Hello</span></a>"#),
        "expected concat inside tag.span capture, got:\n{html}"
    );
    assert!(
        html.contains(r#"<div class="nested-concat"><span>A</span>B</div>"#),
        "expected nested concat captures without _cap shadowing, got:\n{html}"
    );

    // 6. Label-first evaluation order when label mutates a local URL variable.
    assert!(
        html.contains(r#"class="mut-link" href="/new">Mutated</a>"#)
            || html.contains(r#"href="/new" class="mut-link">Mutated</a>"#),
        "expected label-first evaluation to pick updated /new URL, got:\n{html}"
    );

    // 7. `selected:` evaluated once, `selected: nil` on multiple, and array normalization.
    assert!(
        html.contains(r#"<span class="picks-left">b</span>"#),
        "expected selected: @picks.shift to run once leaving 'b', got:\n{html}"
    );
    assert!(
        html.contains(r#"id="once_select"><option selected="selected" value="a">a</option><option value="b">b</option></select>"#),
        "expected only 'a' selected when picks.shift runs once, got:\n{html}"
    );
    assert!(
        html.contains(r#"multiple="multiple" id="nil_multi"><option value="1">One</option><option value="2">Two</option></select>"#),
        "expected nil selected on multiple select to select nothing without raising, got:\n{html}"
    );
    assert!(
        html.contains(r#"multiple="multiple" id="int_multi"><option selected="selected" value="1">One</option><option selected="selected" value="2">Two</option></select>"#),
        "expected integer array selected: [1, 2] to select both options, got:\n{html}"
    );
    assert!(
        html.contains(r#"id="arr_single"><option value="1">One</option><option selected="selected" value="2">Two</option></select>"#),
        "expected array selected: [2] on single select to select option 2, got:\n{html}"
    );
    assert!(
        html.contains(r#"id="ofs_override"><option value="1">1</option><option selected="selected" value="2">2</option></select>"#),
        "expected options_for_select scalar selection to ignore outer selected: [1], got:\n{html}"
    );
    assert!(
        html.contains(r#"id="ofs_arr"><option value="1">1</option><option selected="selected" value="2">2</option></select>"#),
        "expected options_for_select array selection [2] to ignore outer selected: 1, got:\n{html}"
    );
    assert!(
        html.contains(r#"id="ofc_override"><option value="1">One</option><option selected="selected" value="2">Two</option></select>"#),
        "expected options_from_collection_for_select scalar selection to ignore outer selected: [1], got:\n{html}"
    );
}

#[test]
fn nested_tag_builder_in_view_stays_unescaped_without_form_with_entry() {
    // Non-Ruby targets (e.g. TypeScript) construct `ViewLowerCtx::new` with
    // `form_with_entry = false`. Nested `tag.label(tag.span("Search"))` must
    // still avoid escaping the inner tag element.
    let dir = std::env::temp_dir().join(format!(
        "roundhouse-nested-tag-ts-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app/views/items")).unwrap();
    std::fs::write(
        dir.join("app/views/items/show.html.erb"),
        r#"<%= link_to tag.label(tag.span("Search")), "/items" %>"#,
    )
    .unwrap();
    let app = roundhouse::ingest::ingest_app(&dir).expect("ingest");
    let _ = std::fs::remove_dir_all(&dir);

    let vctx = roundhouse::lower::ViewLowerCtx::new(&app);
    let view_lcs = roundhouse::lower::preliminary_view_classes(&app.views, &vctx);
    let debug = format!("{:#?}", view_lcs);
    // Only the innermost literal string "Search" should be passed to html_escape —
    // neither `<label>` nor `<span>` should be wrapped in html_escape or `.html_safe`.
    assert_eq!(
        debug.matches("\"html_escape\"").count(),
        1,
        "only the inner text literal should be html_escaped when form_with_entry=false:\n{debug}"
    );
    assert!(
        !debug.contains("\"html_safe\""),
        "no synthetic .html_safe should remain when form_with_entry=false:\n{debug}"
    );
}
