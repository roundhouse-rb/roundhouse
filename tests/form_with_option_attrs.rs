//! form_with's steering options (`method:`, `scope:`) must NOT leak into
//! the open `<form>` tag as HTML attributes. Left in `opts_entries` they
//! rendered `method="#{html_escape(:post)}"` / `scope="#{html_escape(
//! :keybase_proof)}"` — a Symbol into `html_escape`'s String param, which
//! crashes under spinel AOT (`sp_sym` → `const char *`). `method:` is
//! consumed as the form verb (feeds the `_method` override); `scope:` is a
//! field-name prefix option that we drop (fields name bare either way).
//! Regression cover for the two lobsters #2457 sym-attr sites
//! (users/show `form_with model:, method: :post`; keybase
//! `form_with scope: :keybase_proof, url: ...`).

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::lower::lower_view_to_library_class;

fn lower_view(files: Vec<(&str, &str)>) -> String {
    let tree = files
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let app = ingest_app_from_tree(tree).expect("ingest tree");
    let view = app.views.first().expect("view ingested");
    let lc = lower_view_to_library_class(view, &app);
    format!("{:?}", lc.methods().next().expect("view method").body)
}

#[test]
fn explicit_method_does_not_leak_as_a_form_attribute() {
    let body = lower_view(vec![
        (
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\n  create_table :comments do |t|\n    t.text :comment\n  end\nend\n",
        ),
        (
            "app/models/comment.rb",
            "class Comment < ApplicationRecord\nend\n",
        ),
        (
            "app/views/comments/_form.html.erb",
            "<%= form_with model: comment, method: :post do |f| %>\n<% end %>\n",
        ),
    ]);
    // The open tag carries the builder's single hard-coded `method="post"`
    // (folded into the accept-charset text) and no second attribute.
    assert_eq!(
        body.matches("method=").count(),
        1,
        "explicit `method:` must not render a second `method=` attribute:\n{body}"
    );
    // An explicit `method: :post` wins over the persisted?-derived default
    // — no PATCH ternary feeds the `_method` override.
    assert!(
        !body.contains("patch"),
        "explicit `method: :post` must override the persisted? PATCH default:\n{body}"
    );
}

#[test]
fn scope_option_does_not_leak_as_a_form_attribute() {
    let body = lower_view(vec![(
        "app/views/keybase_proofs/new.html.erb",
        "<%= form_with scope: :keybase_proof, url: keybase_proofs_path do |f| %>\n<% end %>\n",
    )]);
    assert!(
        !body.contains("scope="),
        "`scope:` must not render as a `scope=\"...\"` HTML attribute:\n{body}"
    );
    // And its Symbol value must never reach html_escape (the `:keybase_proof`
    // Sym literal is dropped, not spliced as an attribute value). The route
    // helper `keybase_proofs_path` shares the stem, so match the Sym node.
    assert!(
        !body.contains("Sym { value: Symbol(\"keybase_proof\")"),
        "the `scope:` Symbol value must be dropped, not html_escaped:\n{body}"
    );
}

#[test]
fn explicit_authenticity_token_uses_csrf_token_hidden_input_with() {
    let body = lower_view(vec![(
        "app/views/deploys/_modal.html.erb",
        "<%= form_with url: \"/tokens\", authenticity_token: form_authenticity_token do |f| %>\n<% end %>\n",
    )]);
    assert!(
        body.contains("csrf_token_hidden_input_with"),
        "explicit authenticity_token must emit csrf_token_hidden_input_with:\n{body}"
    );
    assert!(
        body.contains("path: [Symbol(\"ActionView\"), Symbol(\"ViewHelpers\")]")
            && body.contains("method: Symbol(\"form_authenticity_token\"), args: []"),
        "form_authenticity_token must lower to a zero-arg call on ActionView::ViewHelpers:\n{body}"
    );
    assert!(
        !body.contains("csrf_token_hidden_input_for"),
        "explicit form_authenticity_token must not fall back to per-form token:\n{body}"
    );
}

#[test]
fn dynamic_authenticity_token_evaluates_once_and_uses_option_helper() {
    let body = lower_view(vec![(
        "app/views/deploys/_modal.html.erb",
        "<% token = \"custom-token\" %>\n<%= form_with url: \"/tokens\", method: dyn_method, authenticity_token: maybe_token do |f| %>\n<% end %>\n",
    )]);
    assert!(
        body.contains("csrf_token_hidden_input_option"),
        "dynamic authenticity_token must route through csrf_token_hidden_input_option:\n{body}"
    );
    assert_eq!(
        body.matches("maybe_token").count(),
        1,
        "dynamic authenticity_token expression must be evaluated exactly once:\n{body}"
    );
    assert!(
        !body.contains("Bool { value: true }") && !body.contains("Bool { value: false }"),
        "dynamic authenticity_token must not emit inline String-vs-Bool comparisons:\n{body}"
    );
    assert!(
        body.contains("downcase") && body.contains("\"get\""),
        "dynamic method: in form_with must guard token rendering against runtime GET:\n{body}"
    );
}

#[test]
fn dynamic_authenticity_token_does_not_clobber_user_locals_or_re_evaluate_in_builder() {
    let body = lower_view(vec![(
        "app/views/deploys/_modal.html.erb",
        "<% rh_auth_token = \"keep\" %>\n<%= form_with url: \"/tokens\", builder: CustomBuilder, authenticity_token: next_token do |f| %>\n<%= f.custom_widget %>\n<%= rh_auth_token %>\n<% end %>\n",
    )]);
    assert_eq!(
        body.matches("next_token").count(),
        1,
        "authenticity_token must be evaluated once across hidden input and custom builder:\n{body}"
    );
    assert!(
        body.contains("__rh_auth_token_"),
        "token temporary must use collision-free __rh_auth_token_* prefix:\n{body}"
    );
}
