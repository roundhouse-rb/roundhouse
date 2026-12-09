//! Bare `pluralize(count, word)` and `pluralize(count, singular, plural)`
//! in a helper body ground to `Inflector.pluralize_formatted` /
//! `Inflector.pluralize_formatted_with` — the same count-labeling home the
//! view pipeline's classifier uses (spinel-blog convention), via
//! `apply_helper_lowering`'s framework-call rewrite. Keyword-option variants
//! like `locale:` stay verbatim (honest residue) rather than mis-bind the
//! runtime's arity.
//! Surfaced by lobsters' ApplicationHelper#errors_for
//! (`pluralize(object.errors.count, "error")`) refusing under spinel
//! AOT as an unresolvable bare call.

use roundhouse::ingest::ingest_app_from_tree;

fn emit_helper(src: &str) -> String {
    let files: Vec<(&str, &str)> = vec![("app/helpers/application_helper.rb", src)];
    let tree = files
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let app = ingest_app_from_tree(tree).expect("ingest tree");
    roundhouse::emit::ruby::emit_library(&app)
        .into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rb"))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn two_arg_pluralize_grounds_to_inflector() {
    let out = emit_helper(
        r##"module ApplicationHelper
  def error_heading(errors)
    "#{pluralize(errors.count, "error")} prohibited this"
  end
end
"##,
    );
    assert!(
        out.contains("Inflector.pluralize_formatted(errors.count.to_s, \"error\")"),
        "bare 2-arg pluralize must ground to Inflector:\n{out}"
    );
}

#[test]
fn three_arg_pluralize_grounds_to_inflector_with_plural() {
    let out = emit_helper(
        r#"module ApplicationHelper
  def custom(n)
    pluralize(n, "person", "people")
  end
end
"#,
    );
    assert!(
        out.contains("Inflector.pluralize_formatted_with(Inflector.pluralize_count_label(n), \"person\", \"people\")"),
        "3-arg pluralize must ground to Inflector.pluralize_formatted_with:\n{out}"
    );
}

#[test]
fn plural_keyword_pluralize_grounds_to_inflector_with_plural() {
    let out = emit_helper(
        r#"module ApplicationHelper
  def repos(n)
    pluralize(n, "repositório", plural: "repositórios")
  end
end
"#,
    );
    assert!(
        out.contains("Inflector.pluralize_formatted_with(Inflector.pluralize_count_label(n), \"repositório\", \"repositórios\")"),
        "plural: keyword pluralize must ground to Inflector.pluralize_formatted_with:\n{out}"
    );
}

#[test]
fn keyword_option_pluralize_stays_verbatim() {
    let out = emit_helper(
        r#"module ApplicationHelper
  def localized(n)
    pluralize(n, "person", locale: :en)
  end
  def localized_with_plural(n)
    pluralize(n, "person", plural: "people", locale: :en)
  end
  def splatted_count
    pluralize(*[2], "person", plural: "people")
  end
end
"#,
    );
    assert!(
        !out.contains("Inflector.pluralize_formatted"),
        "locale: keyword and splatted-count pluralize must stay verbatim:\n{out}"
    );
}

#[test]
fn plural_keyword_pluralize_in_view_lowers_to_inflector_with_plural() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/repos\", to: \"repos#index\"\nend\n",
        ),
        (
            "app/controllers/repos_controller.rb",
            "class ReposController < ApplicationController\n  def index\n    @total = 3\n  end\nend\n",
        ),
        (
            "app/views/repos/index.html.erb",
            "<%= pluralize(@total, \"repositório\", plural: \"repositórios\") %>\n",
        ),
    ];
    let tree = files
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let app = ingest_app_from_tree(tree).expect("ingest tree");
    let view_lcs = roundhouse::lower::lower_views_to_library_classes(&app.views, &app, Vec::new());
    let rendered = view_lcs
        .iter()
        .map(|lc| format!("{lc:?}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("pluralize_formatted_with"),
        "view pluralize(count, singular, plural: ...) must lower to pluralize_formatted_with:\n{rendered}"
    );
    assert!(
        !rendered.contains("\"plural\""),
        "plural: keyword hash must be unwrapped, not passed verbatim:\n{rendered}"
    );
}

#[test]
fn three_arg_pluralize_in_view_rewrites_helpers_in_count_and_word() {
    let files: Vec<(&str, &str)> = vec![
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/people\", to: \"people#index\"\nend\n",
        ),
        (
            "app/controllers/people_controller.rb",
            "class PeopleController < ApplicationController\n  def index\n    @count = \"2\"\n    @word = \"\"\n  end\nend\n",
        ),
        (
            "app/views/people/index.html.erb",
            "<%= pluralize(@count.presence || \"0\", @word.presence || \"person\", \"people\") %>\n<%= \"#{pluralize(@count.presence || \"0\", @word.presence || \"person\", \"people\")}\" %>\n",
        ),
    ];
    let tree = files
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let app = ingest_app_from_tree(tree).expect("ingest tree");
    let view_lcs = roundhouse::lower::lower_views_to_library_classes(&app.views, &app, Vec::new());
    let emitted = roundhouse::emit::ruby::emit_library(&roundhouse::App {
        library_classes: view_lcs,
        ..Default::default()
    })
    .into_iter()
    .map(|f| f.content)
    .collect::<Vec<_>>()
    .join("\n");
    assert_eq!(
        emitted.matches("ActiveSupport.presence").count(),
        4,
        "both top-level and nested 3-arg pluralize must rewrite helpers in count and word:\n{emitted}"
    );
    assert!(
        !emitted.contains("count.presence") && !emitted.contains("word.presence"),
        "raw receiver .presence call must not remain in emitted view:\n{emitted}"
    );
}
