//! A view whose namespace shadows a top-level app class.
//!
//! Views emit as `module Views\n  module <Dir>`, so an unqualified
//! `Stats.get_cached_graph(:users)` inside `app/views/stats/index.html.erb`
//! resolves LEXICALLY to `Views::Stats` — the view module itself — rather
//! than the top-level `Stats` class the template meant. Ruby finds the
//! inner constant first, so the call raises `NoMethodError: undefined
//! method 'get_cached_graph' for module Views::Stats`.
//!
//! This bit the CRuby target as much as the AOT one (GET /stats on
//! lobsters); the spinel lane just surfaced it at compile time instead
//! of at request time.

use roundhouse::emit::ruby::emit_lowered_views;
use roundhouse::ingest::ingest_app_from_tree;

fn emit_views(files: Vec<(&str, &str)>) -> String {
    let tree = files
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let app = ingest_app_from_tree(tree).expect("ingest tree");
    emit_lowered_views(&app)
        .into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rb"))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n")
}

const SCHEMA: &str = "ActiveRecord::Schema.define(version: 1) do\n  create_table :stories do |t|\n    t.string :title\n  end\nend\n";

#[test]
fn a_shadowed_class_reference_is_rooted() {
    let out = emit_views(vec![
        ("db/schema.rb", SCHEMA),
        (
            "app/models/stats.rb",
            "class Stats\n  def self.cached_graph(name)\n    name.to_s\n  end\nend\n",
        ),
        (
            "app/views/stats/index.html.erb",
            "<%= Stats.cached_graph(:users) %>\n",
        ),
    ]);
    assert!(
        out.contains("::Stats.cached_graph"),
        "the view's own namespace shadows Stats, so the reference must be rooted:\n{out}"
    );
}

#[test]
fn an_unshadowed_class_reference_is_left_alone() {
    // `Story` doesn't collide with the `Views::Stats` namespace, so
    // nothing about it needs rooting — the rewrite must stay narrow
    // rather than blanket-rooting every constant in every view.
    let out = emit_views(vec![
        ("db/schema.rb", SCHEMA),
        (
            "app/models/story.rb",
            "class Story < ApplicationRecord\n  def self.newest_title\n    \"t\"\n  end\nend\n",
        ),
        (
            "app/views/stats/index.html.erb",
            "<%= Story.newest_title %>\n",
        ),
    ]);
    assert!(
        out.contains("Story.newest_title"),
        "expected the call to survive:\n{out}"
    );
    assert!(
        !out.contains("::Story"),
        "an unshadowed constant must not be rooted:\n{out}"
    );
}

#[test]
fn a_view_directory_with_no_matching_class_roots_nothing() {
    // `Views::Home` shadows nothing (there is no `Home` class), so a
    // reference to some other class stays exactly as written.
    let out = emit_views(vec![
        ("db/schema.rb", SCHEMA),
        (
            "app/models/stats.rb",
            "class Stats\n  def self.cached_graph(name)\n    name.to_s\n  end\nend\n",
        ),
        (
            "app/views/home/index.html.erb",
            "<%= Stats.cached_graph(:users) %>\n",
        ),
    ]);
    assert!(
        out.contains("Stats.cached_graph"),
        "expected the call to survive:\n{out}"
    );
    assert!(
        !out.contains("::Stats"),
        "no shadowing here, so nothing should be rooted:\n{out}"
    );
}

#[test]
fn a_reference_shadowed_by_a_nested_view_module_is_rooted() {
    // `app/views/accounts/users/` makes a `Views::Accounts::Users`
    // module, so inside `Views::Accounts` an unqualified
    // `Users::ProfilesHelper` resolves to
    // `Views::Accounts::Users::ProfilesHelper` (campfire's account page:
    // uninitialized constant). The template has no lexical scope in the
    // source; the nesting is the emit's, so the reference is rooted.
    // There is no top-level `app/views/users/` here: the nested module
    // alone has to be enough.
    let out = emit_views(vec![
        ("db/schema.rb", SCHEMA),
        (
            "app/helpers/users/profiles_helper.rb",
            "module Users::ProfilesHelper\n  def share_label\n    \"share\"\n  end\nend\n",
        ),
        ("app/views/accounts/_invite.html.erb", "<%= share_label %>\n"),
        ("app/views/accounts/users/_user.html.erb", "<p>user</p>\n"),
    ]);
    assert!(
        out.contains("::Users::ProfilesHelper.share_label"),
        "Views::Accounts::Users shadows Users, so the reference must be rooted:\n{out}"
    );
}

/// The whole Ruby tree's view files, html and jbuilder alike, through
/// the per-app pipeline (`emit_spinel`), which lowers both formats
/// together.
fn emit_tree_views(files: Vec<(&str, &str)>) -> String {
    let tree = files
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let app = ingest_app_from_tree(tree).expect("ingest tree");
    roundhouse::emit::ruby::emit_spinel(&app)
        .into_iter()
        .filter(|f| f.path.starts_with("app/views") && f.path.extension().is_some_and(|e| e == "rb"))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n")
}

const AUDIT_SCORE: &str = "module Audit\n  class Score\n    def self.public_fields(x)\n      x.to_s\n    end\n  end\nend\n";

#[test]
fn a_namespace_a_deeper_view_directory_opens_is_a_shadow() {
    // #2494, html only. `app/views/api/v1/audit/events/` makes the view
    // module `Views::Api::V1::Audit::Events`, and on the way the
    // namespace `Views::Api::V1::Audit`, though no template is named
    // after it. Inside `Views::Api::V1::Widgets`, Ruby's lexical lookup
    // of `Audit` walks out through `Views::Api::V1` and stops at that
    // namespace, which has no `Score`: uninitialized constant
    // Views::Api::V1::Audit::Score. Rails reads `Audit::Score` from the
    // top level.
    let out = emit_views(vec![
        ("db/schema.rb", SCHEMA),
        ("app/services/audit/score.rb", AUDIT_SCORE),
        ("app/views/api/v1/audit/events/index.html.erb", "<p>events</p>\n"),
        (
            "app/views/api/v1/widgets/show.html.erb",
            "<%= Audit::Score.public_fields(1) %>\n",
        ),
    ]);
    assert!(
        out.contains("::Audit::Score.public_fields"),
        "Views::Api::V1::Audit shadows Audit, so the reference must be rooted:\n{out}"
    );
}

#[test]
fn a_jbuilder_partial_is_rooted_against_a_jbuilder_directory() {
    // #2494 as reported: both sides are jbuilder. A jbuilder view nests
    // in `Views::…` exactly as an ERB view does, so it needs the same
    // rooting, and the shadowing namespace comes from another jbuilder
    // directory.
    let out = emit_tree_views(vec![
        ("db/schema.rb", SCHEMA),
        ("app/services/audit/score.rb", AUDIT_SCORE),
        ("app/views/api/v1/audit/events/index.json.jbuilder", "json.total 0\n"),
        (
            "app/views/api/v1/widgets/_widget.json.jbuilder",
            "json.score Audit::Score.public_fields(widget)\n",
        ),
        (
            "app/views/api/v1/widgets/show.json.jbuilder",
            "json.partial! \"api/v1/widgets/widget\", widget: 1\n",
        ),
    ]);
    assert!(
        out.contains("::Audit::Score.public_fields"),
        "Views::Api::V1::Audit shadows Audit in the jbuilder partial too:\n{out}"
    );
}

#[test]
fn a_reference_whose_full_path_also_names_a_view_is_rooted() {
    // The same shadow when the inner reading DOES have a target:
    // `Views::Api::V1::Audit::Events` is a view module and the top-level
    // `Audit::Events` the template means is a class. Ruby would bind the
    // view module; Rails binds the class.
    let out = emit_views(vec![
        ("db/schema.rb", SCHEMA),
        (
            "app/services/audit/events.rb",
            "module Audit\n  class Events\n    def self.recent_count\n      3\n    end\n  end\nend\n",
        ),
        ("app/views/api/v1/audit/events/index.html.erb", "<p>events</p>\n"),
        (
            "app/views/api/v1/widgets/show.html.erb",
            "<%= Audit::Events.recent_count %>\n",
        ),
    ]);
    assert!(
        out.contains("::Audit::Events.recent_count"),
        "the top-level Audit::Events is the template's meaning:\n{out}"
    );
}

#[test]
fn a_namespace_the_app_opens_only_through_a_nested_class_is_rooted() {
    // The app has no record for `Audit::Events`: it only opens that
    // namespace on the way to `Audit::Events::Item`. A sibling view
    // directory makes `Views::Api::V1::Audit::Events`, so the inner
    // reading of the template's `Audit::Events` has a target, and the
    // top-level one has to count as present too, or `.name` answers
    // "Views::Api::V1::Audit::Events". Both declaration forms.
    for svc in [
        "class Audit::Events::Item\n  def self.label\n    \"i\"\n  end\nend\n",
        "module Audit\n  module Events\n    class Item\n      def self.label\n        \"i\"\n      end\n    end\n  end\nend\n",
    ] {
        let out = emit_views(vec![
            ("db/schema.rb", SCHEMA),
            ("app/services/audit/events/item.rb", svc),
            ("app/views/api/v1/audit/events/index.html.erb", "<p>events</p>\n"),
            (
                "app/views/api/v1/widgets/show.html.erb",
                "<%= Audit::Events::Item.label %>|<%= Audit::Events.name %>\n",
            ),
        ]);
        assert!(
            out.contains("::Audit::Events::Item.label") && out.contains("::Audit::Events.name"),
            "the top-level Audit::Events namespace is the template's meaning:\n{out}"
        );
    }
}
