//! The templates of `variant_templates_app`.

use super::variant_templates_app;

#[test]
fn a_request_variant_picks_the_template() {
    variant_templates_app::app().run_test(variant_templates_app::TEST).assert_passes();
}

/// Only the Ruby family's request has a variant.
#[test]
fn a_strict_target_reports_the_variant() {
    let (_emitted, errors) = variant_templates_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("request variant template")), "{errors:?}");
    assert!(errors.iter().any(|e| e.contains("ActionDispatch::Request reader")), "{errors:?}");
}

#[test]
fn an_arm_registered_under_a_condition_is_reported() {
    let (_emitted, errors) = variant_templates_app::app()
        .edit(
            "app/controllers/portals_controller.rb",
            "    @who = \"ann\"\n",
            "    @who = \"ann\"\n    respond_to do |format|\n      format.html do |html|\n        html.plain { head :ok } if params[:q]\n      end\n      format.json { head :ok }\n    end\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("per request variant")), "{errors:?}");
}

#[test]
fn a_variant_without_the_plain_template_is_reported() {
    let errors =
        variant_templates_app::app().write("app/views/portals/only.html+plain.erb", "<p>only</p>").check_errors();
    assert!(errors.iter().any(|e| e.contains("`portals/only` has templates for request variants")), "{errors:?}");
}

/// Rails takes the first view path with any match, whichever variant it is.
#[test]
fn variants_in_different_view_paths_are_reported() {
    let errors = variant_templates_app::app()
        .edit("app/controllers/portals_controller.rb", "  before_action :pick\n", "  before_action :pick\n  prepend_view_path \"app/other\"\n")
        .write("app/other/portals/named.html+plain.erb", "<p>other</p>")
        .write("app/views/portals/named.html.erb", "<p>named</p>")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("different view paths")), "{errors:?}");
}

/// Rails sorts a locale's template before a variant's.
#[test]
fn variants_beside_locale_templates_are_reported() {
    let errors = variant_templates_app::app()
        .write("config/locales/de.yml", "de:\n  hello: hallo\n")
        .write("app/views/portals/show.de.html.erb", "<p>de</p>")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("templates for locales")), "{errors:?}");
}
