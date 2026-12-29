//! Integration test verifying that Action Cable handshake identification
//! (`Cable.identify`) restores `request.session` from the Rails encrypted
//! session cookie before calling `ApplicationCable::Connection#connect`,
//! matching `Main.run_rack`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_cable_identify_restores_request_session_from_cookie() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\n  create_table :boards do |t|\n    t.string :name\n  end\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/board.rb",
            "class Board < ApplicationRecord\n  broadcasts_refreshes\nend\n",
        )
        .write("config/cable.yml", "development:\n  adapter: async\nproduction:\n  adapter: async\n")
        .write(
            "app/channels/application_cable/channel.rb",
            "module ApplicationCable\n  class Channel < ActionCable::Channel::Base\n  end\nend\n",
        )
        .write(
            "app/channels/updates_channel.rb",
            "class UpdatesChannel < ApplicationCable::Channel\n  def subscribed\n    stream_from \"updates\"\n  end\nend\n",
        )
        .write(
            "app/channels/application_cable/connection.rb",
            "module ApplicationCable\n  class Connection < ActionCable::Connection::Base\n    identified_by :current_email\n\n    def connect\n      self.current_email = request.session[:user_email].presence || reject_unauthorized_connection\n    end\n  end\nend\n",
        )
        .run_ruby(
            r##"require "cgi"
%w[nio websocket/driver].each { |feature| $LOADED_FEATURES << (feature + ".rb") }
module NIO; end
module WebSocket; end
require File.expand_path("cable", Dir.pwd)

Rails.secret_key_base = "a" * 64
key = Rails.application.session_cookie_key
sess = ActionDispatch::Session.new({ "user_email" => "alice@example.com" })
raw = CGI.escape(ActionDispatch::CookieStore.cookie_value(sess, key))

# Valid encrypted session cookie authorizes via request.session[:user_email]
env_ok = { "REQUEST_METHOD" => "GET", "PATH_INFO" => "/cable", "QUERY_STRING" => "",
           "HTTP_COOKIE" => "#{key}=#{raw}" }
conn = Cable.identify(env_ok)
raise "expected accepted connection, got nil" if conn.nil?
raise "wrong email: #{conn.current_email.inspect}" unless conn.current_email == "alice@example.com"
raise "request.session[:user_email] mismatch" unless conn.request.session[:user_email] == "alice@example.com"
raise "env['rack.session'] not populated" unless env_ok["rack.session"].is_a?(ActionDispatch::Session)

# Missing cookie is rejected (returns nil -> HTTP 401)
env_none = { "REQUEST_METHOD" => "GET", "PATH_INFO" => "/cable", "QUERY_STRING" => "" }
raise "expected nil without cookie" unless Cable.identify(env_none).nil?

# Tampered cookie is rejected (returns nil -> HTTP 401)
tampered = (raw[0] == "A" ? "B" : "A") + raw[1..]
env_bad = { "REQUEST_METHOD" => "GET", "PATH_INFO" => "/cable", "QUERY_STRING" => "",
            "HTTP_COOKIE" => "#{key}=#{tampered}" }
raise "expected nil with tampered cookie" unless Cable.identify(env_bad).nil?

puts "cable_session_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "cable_session_ok\n", "{}", run.stderr);
}
