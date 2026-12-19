//! Integration test covering:
//! 1. `**nil` keyword splat desugar (`**({ ... } if cond)` / `**nil`)
//! 2. Expression-position `render("partial", ...)` inside views
//! 3. `turbo_stream_from *array_expr` splat unwrapping + Array stream signing
//! 4. Non-model String locals and PORO accessors in route helpers
//! 5. `Model.all` staying a `Relation` when paired with an unlifted `Relation` branch
//! 6. `has_many :x, -> { order(...) }` constructors (`self.x.create!`, `rec.x.create!`)
//! 7. `CONST.each { |k| belongs_to :"#{k}_connector", ... }` unrolling (local + aliased const)

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const CONFIG: &str = "Rails.application.configure do\n  config.eager_load = false\nend\n";

const SCHEMA: &str = r#"ActiveRecord::Schema.define do
  create_table "connectors" do |t|
    t.string "name"
  end

  create_table "loops" do |t|
    t.string "title"
    t.integer "github_connector_id"
    t.integer "slack_connector_id"
  end

  create_table "containers" do |t|
    t.string "name"
    t.integer "github_connector_id"
    t.integer "slack_connector_id"
  end

  create_table "configs" do |t|
    t.string "name"
  end

  create_table "config_versions" do |t|
    t.integer "config_id"
    t.integer "number"
    t.string "summary"
  end

  create_table "tags" do |t|
    t.string "name"
  end

  create_table "epics" do |t|
    t.integer "tag_id"
    t.string "title"
  end
end
"#;

const ROUTES: &str = r#"Rails.application.routes.draw do
  get "/workstreams/:tag", to: "workstreams#show", as: :workstream
  get "/configs/:id", to: "configs#show", as: :config
end
"#;

const CONNECTOR_MODEL: &str = r#"class Connector < ApplicationRecord
end
"#;

const LOOP_MODEL: &str = r##"class Loop < ApplicationRecord
  CONNECTOR_KINDS = %w[github slack].freeze

  CONNECTOR_KINDS.each do |kind|
    belongs_to :"#{kind}_connector", class_name: "Connector", optional: true
  end

  def self.stream_for(record)
    [record, :page]
  end

  def self.record!(title:, extra: nil)
    create!(title: title, **({ github_connector_id: extra } if extra))
  end

  def self.merge_probe(flag)
    { a: 1, **({ b: 2 } if flag), c: 3 }
  end
end
"##;

const CONTAINER_MODEL: &str = r##"class Container < ApplicationRecord
  CONNECTOR_KINDS = Loop::CONNECTOR_KINDS

  CONNECTOR_KINDS.each do |kind|
    belongs_to :"#{kind}_connector", class_name: "Connector", optional: true
  end
end
"##;

const CONFIG_MODEL: &str = r#"class Config < ApplicationRecord
  has_many :versions, -> { order(number: :desc) }, class_name: "ConfigVersion", dependent: :delete_all

  def record_initial_version
    versions.create!(number: 1, summary: "initial")
  end

  def self.add_version(cfg, number:, summary:)
    cfg.versions.create!(number: number, summary: summary)
  end
end
"#;

const CONFIG_VERSION_MODEL: &str = r#"class ConfigVersion < ApplicationRecord
  belongs_to :config
end
"#;

const TAG_MODEL: &str = r#"class Tag < ApplicationRecord
  def self.active_count(loops_rel)
    loops_rel.where.not(title: "skip").count
  end
end
"#;

const EPIC_MODEL: &str = r#"class Epic < ApplicationRecord
  belongs_to :tag, optional: true
end
"#;

const TAG_CARDS_PORO: &str = r#"class TagCards
  attr_reader :tag

  def initialize(tag)
    @tag = tag
  end
end
"#;

const WORKSTREAMS_CONTROLLER: &str = r#"class WorkstreamsController < ApplicationController
  def show
    @tag_name = params[:tag].to_s
    @cards = TagCards.new(@tag_name)
    @loop = Loop.first
    @count_all = Tag.active_count(visible_loops(true))
    @count_filtered = Tag.active_count(visible_loops(false))
  end

  private

  def visible_loops(admin)
    if admin
      case @tag_name
      when "none" then Loop.all
      else Loop.all
      end
    else
      Loop.where(id: Loop.where(title: "alpha").select(:id))
    end
  end
end
"#;

const CONFIGS_CONTROLLER: &str = r#"class ConfigsController < ApplicationController
  def show
    head :ok
  end
end
"#;

const WORKSTREAM_SHOW_VIEW: &str = r#"<%= turbo_stream_from *Loop.stream_for(@loop) %>
<%= render "workstreams/actions", tag_name: @tag_name %>
<%= render "workstreams/cards", cards: @cards %>
<%= render "workstreams/wrapper", slot: { inner: render("workstreams/badge", label: "nested") } %>
<div data-counts="<%= @count_all %>/<%= @count_filtered %>"></div>
"#;

const WORKSTREAM_ACTIONS_PARTIAL: &str = r#"<%# locals: (tag_name:) %>
<%= form_with url: workstream_path(tag_name), method: :get do %>
  <span><%= tag_name %></span>
<% end %>
"#;

const WORKSTREAM_CARDS_PARTIAL: &str = r#"<%# locals: (cards:) %>
<% tag_name = cards.tag %>
<% empty = true ? render("workstreams/badge", label: tag_name) : "" %>
<%= link_to tag_name, workstream_path(tag_name) %>
<%= empty %>
"#;

const WORKSTREAM_WRAPPER_PARTIAL: &str = r#"<%# locals: (slot:) %>
<section><%= slot[:inner] %></section>
"#;

const WORKSTREAM_BADGE_PARTIAL: &str = r#"<%# locals: (label:) %>
<em class="badge"><%= label %></em>
"#;

const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end

# 1. **nil keyword splat desugar
gh = Connector.create!(name: "gh")
sl = Connector.create!(name: "sl")
l1 = Loop.record!(title: "alpha", extra: nil)
l2 = Loop.record!(title: "beta", extra: gh.id)
l3 = Loop.record!(title: "skip", extra: nil)
check("**nil omitted optional kwarg", l1.github_connector_id, nil)
check("**hash applied optional kwarg", l2.github_connector_id, gh.id)
check("merge_probe false", Loop.merge_probe(false), { a: 1, c: 3 })
check("merge_probe true", Loop.merge_probe(true), { a: 1, b: 2, c: 3 })

# 7. Unrolled belongs_to from local and cross-class aliased constant
l2.update!(slack_connector_id: sl.id)
check("Loop#github_connector", l2.github_connector&.name, "gh")
check("Loop#slack_connector", l2.slack_connector&.name, "sl")
c = Container.create!(name: "c1", github_connector_id: gh.id, slack_connector_id: sl.id)
check("Container#github_connector (aliased const)", c.github_connector&.name, "gh")
check("Container#slack_connector (aliased const)", c.slack_connector&.name, "sl")

# 6. Scoped has_many constructor (order-only scope is build-neutral)
cfg = Config.create!(name: "default")
v1 = cfg.record_initial_version
v2 = Config.add_version(cfg, number: 2, summary: "second")
check("self.versions.create! persisted", [v1.config_id, v1.number, v1.summary], [cfg.id, 1, "initial"])
check("cfg.versions.create! persisted", [v2.config_id, v2.number, v2.summary], [cfg.id, 2, "second"])

# 2, 3, 4, 5 via full Rack dispatch of GET /workstreams/roundhouse
status, _headers, body_enum = Main.run_rack({
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/workstreams/roundhouse",
  "QUERY_STRING" => "",
  "HTTP_HOST" => "example.org",
  "rack.url_scheme" => "http",
  "rack.input" => StringIO.new(""),
})
html = +""
body_enum.each { |chunk| html << chunk }
check("HTTP status", status, 200)
check("expression-position render in hash", html.include?('<em class="badge">nested</em>'), true)
check("expression-position render in ternary", html.include?('<em class="badge">roundhouse</em>'), true)
check("non-model String local form action", html.include?('action="/workstreams/roundhouse"'), true)
check("PORO cards.tag link href", html.include?('href="/workstreams/roundhouse"'), true)
check("mixed if Model.all stayed Relation (2 active, 1 filtered)", html.include?('data-counts="2/1"'), true)

m = html.match(/signed-stream-name="([^"]+)"/)
raise "missing turbo-cable-stream-source in: #{html}" unless m
decoded = Turbo::Streams::StreamName.verified(m[1])
check("turbo_stream_from *array verified stream name", decoded, "#{l1.to_gid_param}:page")

puts "all_seven_ok"
"##;

#[test]
fn kwsplat_nil_view_render_splat_stream_path_arg_all_assoc_loop_on_ruby() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write("config/routes.rb", ROUTES)
        .write("db/schema.rb", SCHEMA)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/connector.rb", CONNECTOR_MODEL)
        .write("app/models/loop.rb", LOOP_MODEL)
        .write("app/models/container.rb", CONTAINER_MODEL)
        .write("app/models/config.rb", CONFIG_MODEL)
        .write("app/models/config_version.rb", CONFIG_VERSION_MODEL)
        .write("app/models/tag.rb", TAG_MODEL)
        .write("app/models/epic.rb", EPIC_MODEL)
        .write("app/models/tag_cards.rb", TAG_CARDS_PORO)
        .write("app/controllers/workstreams_controller.rb", WORKSTREAMS_CONTROLLER)
        .write("app/controllers/configs_controller.rb", CONFIGS_CONTROLLER)
        .write("app/views/workstreams/show.html.erb", WORKSTREAM_SHOW_VIEW)
        .write("app/views/workstreams/_actions.html.erb", WORKSTREAM_ACTIONS_PARTIAL)
        .write("app/views/workstreams/_cards.html.erb", WORKSTREAM_CARDS_PARTIAL)
        .write("app/views/workstreams/_wrapper.html.erb", WORKSTREAM_WRAPPER_PARTIAL)
        .write("app/views/workstreams/_badge.html.erb", WORKSTREAM_BADGE_PARTIAL)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("all_seven_ok"), "{}", run.stdout);
}
