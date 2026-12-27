//! The Ruby lane of `support/untyped_query_option_app.rs` (#1652), and the sidecar Spinel is given.

use roundhouse::project::BuildTarget;

use super::untyped_query_option_app::{SCRIPT, app};

#[test]
fn a_query_option_takes_what_the_calls_pass() {
    let (tree, _errors) = app().emit(BuildTarget::Spinel);
    let text = std::fs::read_to_string(tree.join("app/route_helpers.rbs")).expect("route helpers sidecar");
    for line in [
        "?article_id: (Integer | String | nil)",
        "?article_ids: Array[Integer]?",
        "?page: untyped",
        "?per: String?",
        "?tags: Array[untyped]?",
        "def self.article_path: (Integer id)",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
}

#[test]
fn a_request_param_is_text_unless_its_default_is_not() {
    let (tree, _errors) = app()
        .edit(
            "app/controllers/articles_controller.rb",
            "  def show\n",
            "  def show\n    response.headers[\"Link\"] = articles_path(q: params[:q], from: params[:from] || \"x\", at: params.fetch(:at, 1))\n",
        )
        .emit(BuildTarget::Spinel);
    let text = std::fs::read_to_string(tree.join("app/route_helpers.rbs")).expect("route helpers sidecar");
    for option in ["?at: (Integer | String | nil)", "?from: String?", "?q: String?"] {
        assert!(text.contains(option), "{option}: {text}");
    }
}

#[test]
fn a_query_option_nobody_typed_renders_as_rails_does() {
    app().run_ruby(SCRIPT).assert_passes();
}
