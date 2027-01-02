//! Shared app for boolean predicate-alias narrowing (exercised on CRuby in
//! `emit_and_run::predicate_alias_narrowing` and natively on Spinel in
//! `spinel_toolchain::predicate_alias_narrowing`).

use super::emit_and_run::{Overlay, empty_app};

pub const TEST: &str = "test/controllers/catalog_controller_test.rb";

pub fn app() -> Overlay {
    empty_app()
        .write("db/schema.rb", SCHEMA)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/track.rb", TRACK)
        .write("app/models/playlist.rb", PLAYLIST)
        .write("app/models/member.rb", MEMBER)
        .write("app/models/admin.rb", ADMIN)
        .write("app/models/catalog_summary.rb", CATALOG_SUMMARY)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("app/controllers/catalog_controller.rb", CONTROLLER)
        .write("app/views/catalog/index.html.erb", INDEX_VIEW)
        .write("app/views/catalog/_card.html.erb", CARD_PARTIAL)
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/catalog\", to: \"catalog#index\"\nend\n",
        )
        .write(TEST, TEST_BODY)
}

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
end
"##;

const TRACK: &str = r##"class Track
  def initialize(title, audio)
    @title = title
    @audio = audio
  end

  def title
    @title
  end

  def has_audio?
    @audio
  end
end
"##;

const PLAYLIST: &str = r##"class Playlist
  def initialize(title, tracks_count)
    @title = title
    @tracks_count = tracks_count
  end

  def title
    @title
  end

  def tracks_count
    @tracks_count
  end
end
"##;

const MEMBER: &str = r##"class Member
  def initialize(name)
    @name = name
  end

  def name
    @name
  end

  def member_panel
    "member:#{@name}"
  end
end
"##;

const ADMIN: &str = r##"class Admin
  def initialize(name)
    @name = name
  end

  def name
    @name
  end

  def admin_panel
    "admin:#{@name}"
  end
end
"##;

const CATALOG_SUMMARY: &str = r##"class CatalogSummary
  def self.playable?(record)
    playlist = record.is_a?(Playlist)
    playlist || record.has_audio?
  end

  def self.display_name(member)
    missing = member.nil?
    return "guest" if missing
    member.name.upcase
  end

  def self.panel_for(account)
    is_admin = account.is_a?(Admin)
    not_admin = !is_admin
    if is_admin
      account.admin_panel
    elsif not_admin
      account.member_panel
    else
      "none"
    end
  end

  def self.ensure_hash(child)
    is_hash = child.is_a?(Hash)
    child = { kind: "fallback" } unless is_hash
    child[:kind] || "default"
  end

  def self.exercise_all
    t_audio = Track.new("Intro", true)
    t_silent = Track.new("Notes", false)
    pl = Playlist.new("Favorites", 4)
    m = Member.new("alice")
    a = Admin.new("root")
    [
      playable?(t_audio),
      playable?(t_silent),
      playable?(pl),
      display_name(m),
      display_name(nil),
      panel_for(a),
      panel_for(m),
      ensure_hash({ kind: "custom" }),
      ensure_hash("not-a-hash")
    ]
  end
end
"##;

const CONTROLLER: &str = r##"class CatalogController < ApplicationController
  def index
    @records = [
      Track.new("Intro", true),
      Track.new("Notes", false),
      Playlist.new("Favorites", 4)
    ]
  end
end
"##;

const INDEX_VIEW: &str = r##"<% @records.each do |record| %><%= render "catalog/card", record: record, card: true %><% end %>"##;

const CARD_PARTIAL: &str = r##"<%# locals: (record:, card: false) -%><% playlist = record.is_a?(Playlist) %><% if playlist || record.has_audio? %><div class="<%= card ? "card" : "row" %>"><% if playlist %><%= record.title %> (<%= record.tracks_count %>)<% else %><%= record.title %> [audio]<% end %></div><% else %><div class="silent"><%= record.title %></div><% end %>"##;

const TEST_BODY: &str = r##"require "test_helper"

class CatalogControllerTest < ActionDispatch::IntegrationTest
  test "predicate aliases narrow locals across models, guards, joins, and ERB partials" do
    assert_equal(
      [true, false, true, "ALICE", "guest", "admin:root", "member:alice", "custom", "fallback"],
      CatalogSummary.exercise_all
    )

    get "/catalog"
    body = response.body.gsub(/\s+/, " ").strip
    assert_includes body, "<div class=\"card\">Intro [audio]</div>"
    assert_includes body, "<div class=\"silent\">Notes</div>"
    assert_includes body, "<div class=\"card\">Favorites (4)</div>"
  end
end
"##;
