//! What Rails 8.1.4's production exceptions app answers for an error the app does not rescue: its own page under public/, an
//! empty body without one, and a JSON document to a JSON request.

use super::emit_and_run;

/// path, Accept, status, content type, body
pub const ANSWERS: &[(&str, &str, u16, &str, &str)] = &[
    ("/notes/9", "text/html", 404, "text/html; charset=UTF-8", "the app's 404\n"),
    ("/nope", "text/html", 404, "text/html; charset=UTF-8", "the app's 404\n"),
    ("/notes/9", "application/json", 404, "application/json; charset=UTF-8", "{\"status\":404,\"error\":\"Not Found\"}"),
    ("/invalid", "text/html", 422, "text/html; charset=UTF-8", "the app's 422\n"),
    ("/invalid", "application/json", 422, "application/json; charset=UTF-8", "{\"status\":422,\"error\":\"Unprocessable Content\"}"),
    ("/missing", "text/html", 400, "text/html; charset=UTF-8", ""),
    ("/missing.json", "", 400, "application/json; charset=UTF-8", "{\"status\":400,\"error\":\"Bad Request\"}"),
    ("/missing.html", "application/json", 400, "text/html; charset=UTF-8", ""),
    ("/missing.html?x=%ZZ", "application/json", 400, "text/html; charset=UTF-8", ""),
    ("/stale", "text/html", 409, "text/html; charset=UTF-8", ""),
];

/// A POST with no token: Accept, content type, body
pub const FORGED: &[(&str, &str, &str)] = &[
    ("text/html", "text/html; charset=UTF-8", "the app's 422\n"),
    ("application/json", "application/json; charset=UTF-8", "{\"status\":422,\"error\":\"Unprocessable Content\"}"),
];

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"notes\", force: :cascade do |t|\n    t.string \"title\"\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/note.rb", "class Note < ApplicationRecord\n  validates :title, presence: true\nend\n")
        .write(
            "app/controllers/notes_controller.rb",
            "class NotesController < ActionController::Base\n  protect_from_forgery with: :exception\n\n  def show\n    @note = Note.find(params[:id])\n    render plain: @note.title\n  end\n\n  def invalid\n    Note.create!(title: \"\")\n    head :ok\n  end\n\n  def missing\n    params.require(:note)\n    head :ok\n  end\n\n  def stale\n    raise ActiveRecord::StaleObjectError\n  end\nend\n",
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  resources :notes, only: :show\n  get \"/invalid\", to: \"notes#invalid\"\n  get \"/missing\", to: \"notes#missing\"\n  post \"/forged\", to: \"notes#stale\"\n  get \"/stale\", to: \"notes#stale\"\nend\n",
        )
        .write("public/404.html", "the app's 404\n")
        .write("public/422.html", "the app's 422\n")
}
