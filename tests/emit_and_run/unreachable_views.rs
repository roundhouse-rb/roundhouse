//! A template no request reaches has its errors reported as warnings
//! (lobsters' `mod/notes/index`, whose ivars no action sets); it is still
//! emitted. One an action, a route, a render or an inheriting controller
//! reaches keeps its errors.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/controllers/notes_controller.rb", "class NotesController < ApplicationController\n  def create\n    head :ok\n  end\n\n  def shown\n    render :rendered\n  end\nend\n")
        .write("app/controllers/archived_notes_controller.rb", "class ArchivedNotesController < ::NotesController\n  def inherited\n  end\nend\n")
        .write("app/views/notes/orphan.html.erb", "<p><%= @missing.title %></p>\n")
        .write("app/views/notes/rendered.html.erb", "<p>rendered</p>\n")
        .write("app/views/notes/routed.html.erb", "<p>routed</p>\n")
        .write("app/views/notes/inherited.html.erb", "<p>inherited</p>\n")
        .edit("config/routes.rb", "Rails.application.routes.draw do\n", "Rails.application.routes.draw do\n  get \"notes/routed\", to: \"notes#routed\"\n")
}

#[test]
fn an_unreachable_template_s_errors_are_warnings() {
    let warnings = app().ingest_warnings();
    assert!(warnings.iter().any(|w| w.contains("`notes/orphan` is rendered by no action, route or render call")), "{warnings:#?}");
    for kept in ["notes/rendered", "notes/routed", "notes/inherited"] {
        assert!(!warnings.iter().any(|w| w.contains(&format!("`{kept}` is rendered by no action"))), "{kept}: {warnings:#?}");
    }
    let (_emitted, errors) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(!errors.iter().any(|e| e.contains("@missing")), "{errors:#?}");
    // The same read in a template an action renders stays an error.
    let (_emitted, errors) = app()
        .write("app/views/notes/rendered.html.erb", "<p><%= @missing.title %></p>\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("@missing")), "{errors:#?}");
}

#[test]
fn the_app_with_it_still_boots() {
    app().run_ruby("raise \"kept\" unless defined?(Views::Notes) && Views::Notes.respond_to?(:rendered) && Views::Notes.respond_to?(:orphan)\nputs \"boots\"\n").assert_passes();
}

/// maybe's `Notifiable`: an ancestor's `view_context.render(**notification)`
/// renders the partials its hashes name, not a template, when no hash the
/// controller builds holds `template:`/`action:`/`file:` (an attribute hash
/// passed to `create!` is not one), and `include Pagy::Backend` defines no
/// action of the template's name. A `template:` hash keeps the render open.
#[test]
fn a_splatted_partial_render_and_pagy_backend_reach_no_template() {
    let notifiable = "module Notifiable\n  extend ActiveSupport::Concern\n\n  private\n    def render_notices\n      notices.map { |n| view_context.render(**n) }\n    end\n\n    def notices\n      [{ partial: \"shared/notice\", locals: { message: \"hi\" } }]\n    end\n\n    def log_visit\n      Rails.logger.info(controller: controller_name, action: action_name)\n    end\nend\n";
    let base = |notifiable: &str| {
        app()
            .write("app/controllers/concerns/notifiable.rb", notifiable)
            .write("app/views/shared/_notice.html.erb", "<p><%= message %></p>\n")
            .edit("Gemfile.lock", "    debug (1.11.1)\n", "    pagy (9.3.5)\n    debug (1.11.1)\n")
            .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  pagy\n")
            .edit(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::Base\n",
                "class ApplicationController < ActionController::Base\n  include Notifiable\n  include Pagy::Backend\n",
            )
    };
    let warnings = base(notifiable).ingest_warnings();
    assert!(warnings.iter().any(|w| w.contains("`notes/orphan` is rendered by no action, route or render call")), "{warnings:#?}");
    for open in [
        notifiable.replace("{ partial: \"shared/notice\"", "{ template: \"notes/orphan\""),
        notifiable.replace("[{ partial: \"shared/notice\", locals: { message: \"hi\" } }]", "[{}.merge(template: \"notes/orphan\")]"),
        notifiable.replace("notices.map { |n| view_context.render(**n) }", "view_context.render(**params.permit(:template).to_h.symbolize_keys)"),
        notifiable.replace("notices.map { |n| view_context.render(**n) }", "view_context.render(**self.params.permit(:template).to_h.symbolize_keys)"),
        notifiable.replace("def render_notices\n      notices.map { |n| view_context.render(**n) }", "def render_notices(options = { template: \"notes/orphan\" })\n      view_context.render(**options)"),
    ] {
        let warnings = base(&open).ingest_warnings();
        assert!(!warnings.iter().any(|w| w.contains("`notes/orphan` is rendered by no action")), "{open}: {warnings:#?}");
    }
}

/// maybe's `EntryableResource` concern: `include ActionView::RecordIdentifier` in a controller's included block
/// is Rails' own module of dom id helpers, which defines no action, so `valuations/index` (no action, no route)
/// is still unreachable.
#[test]
fn rails_record_identifier_defines_no_action() {
    let warnings = app()
        .write("app/controllers/concerns/note_resource.rb", "module NoteResource\n  extend ActiveSupport::Concern\n\n  included do\n    include ActionView::RecordIdentifier\n  end\nend\n")
        .edit("app/controllers/notes_controller.rb", "class NotesController < ApplicationController\n", "class NotesController < ApplicationController\n  include NoteResource\n")
        .ingest_warnings();
    assert!(warnings.iter().any(|w| w.contains("`notes/orphan` is rendered by no action, route or render call")), "{warnings:#?}");
}

/// #1689: the guard left the template's body a synthetic span, so nothing matched its errors to the template.
#[test]
fn an_unreachable_jbuilder_template_with_a_leading_guard_has_warnings() {
    let orphan = |source: &str| emit_and_run::real_blog().write("app/views/articles/orphan.json.jbuilder", source);
    for source in [
        "json.x Nope.zap\njson.title \"orphan\"\n",
        "return if @skip\njson.x Nope.zap\njson.title \"orphan\"\n",
        "return if @skip\njson.x Nope.zap\n",
        "return unless @show\n\njson.x Nope.zap\njson.title \"orphan\"\n",
    ] {
        let errors = orphan(source).check_errors();
        assert!(errors.is_empty(), "{source}: {errors:#?}");
        let diagnostics = orphan(source).ingest_diagnostics();
        let unreached = diagnostics.iter().find(|d| d.message.contains("`articles/orphan` is rendered by no action")).expect("the warning");
        assert!(!unreached.span.is_synthetic(), "{source}: {unreached:?}");
        // The same template behind a route keeps its error.
        let errors = orphan(source)
            .edit("config/routes.rb", "Rails.application.routes.draw do\n", "Rails.application.routes.draw do\n  get \"orphan\", to: \"articles#orphan\"\n")
            .check_errors();
        assert!(errors.iter().any(|e| e.contains("zap")), "{source}: {errors:#?}");
    }
}

/// A target that compiles every file leaves out an unreachable template with an error in it (#1726): what it calls is
/// not there to compile against. One without an error is emitted, and the Ruby tree keeps both.
#[test]
fn a_compiled_target_leaves_out_an_unreachable_template_that_has_an_error() {
    let app = || {
        app()
            .write("app/views/notes/broken.json.jbuilder", "json.here Vendor::Thing.call\n")
            .write("app/views/notes/idle.json.jbuilder", "json.title \"an idle template\"\n")
    };
    fn mentions(dir: &std::path::Path, text: &str) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
            let path = entry.path();
            match path.is_dir() {
                true => mentions(&path, text),
                false => std::fs::read_to_string(&path).is_ok_and(|body| body.contains(text)),
            }
        })
    }
    for (target, broken) in [
        (roundhouse::project::BuildTarget::Rust, false),
        (roundhouse::project::BuildTarget::Go, false),
        (roundhouse::project::BuildTarget::Ruby, true),
    ] {
        let (emitted, errors) = app().emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:#?}");
        assert_eq!(mentions(&emitted, "Thing"), broken, "{target:?}");
        assert!(mentions(&emitted, "an idle template"), "{target:?}");
    }
}
