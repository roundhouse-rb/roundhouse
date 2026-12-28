//! A controller that defines `controller_name` or `action_name` itself. The answers are Rails 8.1.4's.
//! Shared by `emit_and_run::controller_reader_overrides` (ruby) and `spinel_toolchain::controller_reader_overrides`.

use super::emit_and_run;

const PAGES: &str = "class PagesController < ApplicationController\n  def show\n    render plain: \"#{controller_name} #{controller_path}\"\n  end\n\n  private\n\n  def controller_name\n    \"named #{params[:controller]}\"\n  end\nend\n";
const NOTES: &str = "class NotesController < ApplicationController\n  def show\n    render plain: \"#{action_name} #{params[:action]} #{controller_name}\"\n  end\n\n  def action_name\n    \"custom\"\n  end\nend\n";

pub const NAME_SCRIPT: &str = "require_relative \"app/controllers/pages_controller\"\nrequire_relative \"app/controllers/leaves_controller\"\npages = PagesController.new\npages.process_action(:show)\nputs pages.body\nleaves = LeavesController.new\nleaves.process_action(:show)\nputs leaves.body\n";
pub const NAME_ANSWERS: &str = "named pages pages\nnamed leaves leaves";

pub const ACTION_SCRIPT: &str = "require_relative \"app/controllers/notes_controller\"\nnotes = NotesController.new\nnotes.process_action(:show)\nputs notes.body\n";
pub const ACTION_ANSWERS: &str = "custom show notes";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/pages\", to: \"pages#show\"\n  get \"/leaves\", to: \"leaves#show\"\n  get \"/notes\", to: \"notes#show\"\nend\n")
        .write("app/controllers/pages_controller.rb", PAGES)
        .write("app/controllers/leaves_controller.rb", "class LeavesController < PagesController\nend\n")
        .write("app/controllers/notes_controller.rb", NOTES)
}
