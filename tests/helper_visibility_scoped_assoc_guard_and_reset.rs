//! Regressions for:
//!   1. Helper module private methods remain callable after promotion to
//!      module functions (both from ERB views and from sibling helpers).
//!   2. `scope_chain` by-name association lookup marks a `has_many` name
//!      ambiguous when any non-helper `LibraryClass` (`Data.define`, `Struct`,
//!      PORO) or other model defines an instance method of the same name.
//!   3. `has_many` `.reset` clears held/loaded association state without
//!      raising on a merged held Array, and `ActiveRecord::Relation#reset`
//!      unloads cached records.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn helper_visibility_scoped_assoc_guard_and_has_many_reset() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :teams do |t|
    t.string :name
  end
  create_table :columns do |t|
    t.integer :team_id
    t.string :label
  end
  create_table :connectors do |t|
    t.string :name
  end
  create_table :access_grants do |t|
    t.integer :connector_id
    t.string :email
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/trail", to: "trails#show"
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
            "app/models/team.rb",
            "class Team < ApplicationRecord\n  has_many :steps, class_name: \"Column\", foreign_key: :team_id\nend\n",
        )
        .write(
            "app/models/column.rb",
            "class Column < ApplicationRecord\n  belongs_to :team\nend\n",
        )
        .write(
            "app/models/connector.rb",
            r#"class Connector < ApplicationRecord
  has_many :access_grants

  def sync_grants(emails)
    access_grants.delete_all
    emails.each { |e| access_grants.create!(email: e) }
    access_grants.reset
  end
end
"#,
        )
        .write(
            "app/models/access_grant.rb",
            "class AccessGrant < ApplicationRecord\n  belongs_to :connector\nend\n",
        )
        .write(
            "app/models/trail.rb",
            r#"class Trail
  Stop = Data.define(:title, :steps)

  def self.sample
    [ Stop.new(title: "Dev", steps: [ "Build" ]), Stop.new(title: "QA", steps: [ "Verify", "Ship" ]) ]
  end
end
"#,
        )
        .write(
            "app/helpers/application_helper.rb",
            r#"module ApplicationHelper
  private

  def shared_secret_tag(text)
    "[#{text}]"
  end
end
"#,
        )
        .write(
            "app/helpers/shapes_helper.rb",
            r#"module ShapesHelper
  def shape_badge(text)
    shared_secret_tag(text)
  end
end
"#,
        )
        .write(
            "app/helpers/inbox_helper.rb",
            r#"module InboxHelper
  private

  def inbox_label(name)
    "inbox:#{name}"
  end
end
"#,
        )
        .write(
            "app/controllers/trails_controller.rb",
            r#"class TrailsController < ApplicationController
  def show
    @stops = Trail.sample
  end
end
"#,
        )
        .write(
            "app/views/trails/_trail.html.erb",
            r#"<%# locals: (stops:) %>
<% stops.each do |stop| %>
  <% steps = stop.steps %>
  <div class="stop"><%= inbox_label(stop.title) %>|<%= shape_badge(steps.one? ? steps.first : steps.size.to_s) %></div>
<% end %>
"#,
        )
        .write(
            "app/views/trails/show.html.erb",
            r#"<%= render "trails/trail", stops: @stops %>"#,
        )
        .write(
            "test/controllers/trails_controller_test.rb",
            r#"require "test_helper"

class TrailsControllerTest < ActionDispatch::IntegrationTest
  test "private helper methods work across views and sibling helpers, and untyped Data.define#steps is not rewritten to Team#steps" do
    get "/trail"
    assert_response :success
    assert_includes response.body, '<div class="stop">inbox:Dev|[Build]</div>'
    assert_includes response.body, '<div class="stop">inbox:QA|[2]</div>'
  end

  test "held has_many .reset clears held state and Relation#reset unloads cached rows" do
    conn = Connector.create!(name: "HubSpot")
    conn.sync_grants([ "a@example.com", "b@example.com" ])
    assert_equal [ "a@example.com", "b@example.com" ], conn.access_grants.order(:id).pluck(:email)

    rel = AccessGrant.where(connector_id: conn.id)
    assert_equal 2, rel.to_a.size
    AccessGrant.create!(connector_id: conn.id, email: "c@example.com")
    assert_equal 3, rel.reset.to_a.size
  end
end
"#,
        )
        .run_test("test/controllers/trails_controller_test.rb");

    run.assert_passes();
}
