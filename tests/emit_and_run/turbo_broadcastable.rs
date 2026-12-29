//! What a broadcast says of its target and renders where the call leaves them out, for a record and for a class of the app's
//! own that includes `Turbo::Broadcastable`. The answers are turbo-rails 2.0.23's under Rails 8.1.4.

use super::emit_and_run;
use super::turbo_sender_contract as contract;

#[test]
fn a_broadcast_takes_the_gems_defaults() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"notes\", force: :cascade do |t|\n    t.string \"text\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/note.rb", "class Note < ApplicationRecord\nend\n")
        .write(
            "app/models/badge.rb",
            "class Badge\n  include ActiveModel::Model\n  include Turbo::Broadcastable\n\n  attr_accessor :id, :name\n\n  def to_param\n    \"badge:#{id}\"\n  end\n\n  def to_partial_path\n    \"badges/badge\"\n  end\nend\n",
        )
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/notes_controller.rb", "class NotesController < ApplicationController\n  def index\n    @notes = Note.all\n    @badge = Badge.new(id: 1, name: \"b\")\n  end\nend\n")
        .write("app/views/notes/index.html.erb", "<% @notes.each do |note| %><%= render \"notes/note\", note: note %><% end %><%= render \"badges/badge\", badge: @badge %>\n")
        .write("app/views/notes/_note.html.erb", "<p><%= note.text %></p>\n")
        .write("app/views/badges/_badge.html.erb", "<b><%= badge.name %></b>\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :notes, only: %i[index]\nend\n")
        .write(
            "test/channels/broadcast_defaults_test.rb",
            r##"require "test_helper"

class BroadcastDefaultsTest < ActionCable::Channel::TestCase
  def sent(stream, markup, &block)
    assert_broadcast_on(stream, markup, &block)
  end

  test "a record's broadcasts" do
    note = Note.new(id: 7, text: "hi")
    body = "<template><p>hi</p>\n</template>"
    sent("s", %(<turbo-stream action="remove" target="note_7"></turbo-stream>)) { note.broadcast_remove_to "s" }
    sent("s", %(<turbo-stream action="replace" target="note_7">#{body}</turbo-stream>)) { note.broadcast_replace_to "s" }
    sent("s", %(<turbo-stream action="append" target="notes">#{body}</turbo-stream>)) { note.broadcast_append_to "s" }
    sent("s", %(<turbo-stream action="prepend" targets=".n">#{body}</turbo-stream>)) { note.broadcast_prepend_to "s", targets: ".n" }
    sent("s", %(<turbo-stream action="update" target="x"><template>text</template></turbo-stream>)) { note.broadcast_update_to "s", target: "x", html: "text" }
    sent("s", %(<turbo-stream data-a="1" action="flash" target="notes">#{body}</turbo-stream>)) { note.broadcast_action_to "s", action: "flash", attributes: { "data-a": 1 } }
    sent(note.to_gid_param, %(<turbo-stream action="append" target="notes">#{body}</turbo-stream>)) { note.broadcast_append }
    sent("x", %(<turbo-stream action="remove" target="note_7"></turbo-stream>)) { note.broadcast_remove_to [nil], "", "x" }
  end

  test "a class that includes the module" do
    badge = Badge.new(id: 3, name: "gold")
    sent("badge:3", %(<turbo-stream action="replace" target="badge_3"><template><b>gold</b>\n</template></turbo-stream>)) { badge.broadcast_replace }
    sent("s", %(<turbo-stream action="remove" target="badge_3"></turbo-stream>)) { badge.broadcast_remove_to "s" }
  end

  test "nil content and a broadcast that is not sent" do
    note = Note.new(id: 7, text: "hi")
    sent("s", %(<turbo-stream action="append" target="notes"><template><p>hi</p>\n</template></turbo-stream>)) { note.broadcast_append_to "s", content: nil }
    def note.to_partial_path = raise("not asked")
    Note.suppressing_turbo_broadcasts do
      assert note.suppressed_turbo_broadcasts?
      assert_no_broadcasts("q") { note.broadcast_append_to "q" }
    end
    assert_not Note.suppressed_turbo_broadcasts?
  end

  test "text that is no markup is compared as text" do
    assert_raises(StandardError, Minitest::Assertion) do
      sent("s", "hello") { ActionCable.server.broadcast("s", { "a" => 1 }) }
    end
  end
end
"##,
        )
        .run_tests(&["test/channels/broadcast_defaults_test.rb"])
        .assert_passes();
}

#[test]
fn a_service_broadcasts_for_a_record() {
    contract::overlay().run_test(contract::TEST).assert_passes();
    contract::overlay().run_test(contract::CONTROLLER_TEST).assert_passes();
}

/// turbo-rails asks such a class for its `model_name`, and raises NameError.
#[test]
fn a_class_without_a_name_broadcasts_nothing_but_a_refresh_on_spinel() {
    let (_tree, errors) = emit_and_run::real_blog()
        .write("app/models/bell.rb", "class Bell\n  include Turbo::Broadcastable\n\n  def ring\n    broadcast_refresh_to \"s\"\n  end\n\n  def stop\n    broadcast_remove_to \"s\"\n  end\nend\n")
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.iter().any(|e| e.contains("broadcast_remove_to")), "{errors:?}");
    assert!(!errors.iter().any(|e| e.contains("broadcast_refresh_to")), "{errors:?}");
}

#[test]
fn a_strict_target_reports_the_module() {
    let (_tree, errors) = emit_and_run::real_blog()
        .write("app/models/bell.rb", "class Bell\n  include Turbo::Broadcastable\nend\n")
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("only the Ruby family's trees carry")), "{errors:?}");
}

#[test]
fn a_receiver_of_no_known_class_is_reported_on_spinel() {
    let (_tree, errors) = emit_and_run::real_blog()
        .write("app/services/teller.rb", "class Teller\n  def self.run(thing)\n    thing.broadcast_remove_to \"s\"\n  end\nend\n")
        .emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.iter().any(|e| e.contains("broadcast_remove_to")), "{errors:?}");
}
