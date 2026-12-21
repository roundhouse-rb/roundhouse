//! Regressions for three view/ingest lowering bugs:
//!   1. `ingest::built_send::devirtualize_param_sends` walks views and tests
//!      (not just models/controllers/library_classes) so a method like
//!      `LoopForm#container_value(key)` calling `record.public_send(key)` is
//!      not falsely closed to the subset of symbols passed inside Ruby classes.
//!   2. Form-builder inlining rewrites `<form>.object_name` to the bound
//!      model/scope name (both in `form_with` blocks and in form-bound partials)
//!      and binds a runtime `ActionView::Helpers::FormBuilder` when the builder
//!      local still escapes into helper calls after field inlining.
//!   3. `view_ivar_locals` renames an `@ivar` parameter whenever the template
//!      body assigns a local variable or binds a block parameter of the same
//!      name, preventing `account = @account.agent` from clobbering `@account`.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn built_send_views_form_builder_escape_and_ivar_shadowing() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :agents do |t|
    t.string :name
  end
  create_table :containers do |t|
    t.string :name
    t.integer :wip
    t.integer :agent_id
    t.integer :claude_config_id
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  resources :containers, only: %i[show new create]
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/models/agent.rb",
            "class Agent < ApplicationRecord\nend\n",
        )
        .write(
            "app/models/container.rb",
            r#"class Container < ApplicationRecord
  belongs_to :agent, optional: true

  def token_out?
    wip.to_i > 0
  end
end
"#,
        )
        .write(
            "app/models/container_form.rb",
            r#"class ContainerForm
  attr_reader :record

  def initialize(record)
    @record = record
  end

  def claude_summary
    container_value(:claude_config_id).to_s
  end

  def container_value(key)
    record.public_send(key)
  end
end
"#,
        )
        .write(
            "app/helpers/containers_helper.rb",
            r#"module ContainersHelper
  def extra_hidden_fields(form)
    form.hidden_field(:shape, value: "1", id: nil)
  end
end
"#,
        )
        .write(
            "app/controllers/containers_controller.rb",
            r#"class ContainersController < ApplicationController
  def show
    @account = Container.find(params.expect(:id))
    @form_object = ContainerForm.new(@account)
  end

  def new
    @container = Container.new(name: "Box", wip: 3)
  end

  def create
    render plain: "ok"
  end
end
"#,
        )
        .write(
            "app/views/containers/_access_field.html.erb",
            r#"<% param = form.object_name %>
<div data-param="<%= param %>"><%= form.text_field :name %></div>
"#,
        )
        .write(
            "app/views/containers/new.html.erb",
            r#"<%= form_with model: @container, url: containers_path do |form| %>
  <%= render "access_field", form: form, record: @container %>
  <%= extra_hidden_fields(form) %>
<% end %>
"#,
        )
        .write(
            "app/views/containers/show.html.erb",
            r#"<div data-wip="<%= @form_object.container_value(:wip) %>">
<% if (account = @account.agent) %>
  <span data-agent="<%= account.name %>"></span>
<% end %>
<% if @account.token_out? %>
  <span data-token-out="yes"><%= @account.name %></span>
<% end %>
</div>
"#,
        )
        .write(
            "test/controllers/containers_controller_test.rb",
            r#"require "test_helper"

class ContainersControllerTest < ActionDispatch::IntegrationTest
  test "view public_send calls, form.object_name, escaping form builder, and ivar shadowing" do
    agent = Agent.create!(name: "Codex")
    container = Container.create!(name: "Loop1", wip: 4, agent_id: agent.id, claude_config_id: 7)

    get "/containers/#{container.id}"
    assert_response :success
    assert_includes response.body, 'data-wip="4"'
    assert_includes response.body, 'data-agent="Codex"'
    assert_includes response.body, 'data-token-out="yes">Loop1<'

    get "/containers/new"
    assert_response :success
    assert_includes response.body, 'data-param="container"'
    assert_includes response.body, 'name="container[name]"'
    assert_includes response.body, 'name="container[shape]"'
    assert_includes response.body, 'value="1"'
  end
end
"#,
        )
        .run_test("test/controllers/containers_controller_test.rb");

    run.assert_passes();
}
