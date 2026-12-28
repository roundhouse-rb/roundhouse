//! Compile-time select-option rendering (`form_builder::
//! emit_select_options`) — replaces the runtime `select_options_for`
//! seam (a CRuby-overlay `is_a?`-walk, the shape the typed runtime
//! refuses) with per-shape expansion. Byte-contract matches the
//! overlay: options concatenated, `<option[ selected="selected"]
//! value="V">TEXT</option>`, to_s selection compare. Surfaced by
//! lobsters' hat pickers refusing under spinel AOT.

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::lower::lower_view_to_library_class;

fn lower_view(view_src: &str) -> String {
    let files: Vec<(&str, &str)> = vec![
        (
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\n  create_table :users do |t|\n    t.integer :mailing_list_mode\n  end\nend\n",
        ),
        ("app/models/user.rb", "class User < ApplicationRecord\nend\n"),
        ("app/views/settings/_form.html.erb", view_src),
    ];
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
fn literal_pairs_expand_to_static_options_with_selected_ternary() {
    let body = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ] %>
<% end %>
"#,
    );
    assert!(
        !body.contains("select_options_for"),
        "literal pairs must not use the runtime seam:\n{body}"
    );
    for expected in ["No e-mails", "Both", "selected=", "value=\\\"0\\\""] {
        assert!(
            body.contains(expected),
            "static option expansion missing {expected}:\n{body}"
        );
    }
}

#[test]
fn collection_form_expands_to_static_reader_loop() {
    let body = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select "hat_id", options_from_collection_for_select(user.wearable_hats, "id", "hat", user.mailing_list_mode), :include_blank => true %>
<% end %>
"#,
    );
    assert!(
        !body.contains("select_options_for"),
        "collection form must not use the runtime seam:\n{body}"
    );
    for expected in ["_options_hat_id", "each", "label="] {
        assert!(
            body.contains(expected),
            "collection loop missing {expected}:\n{body}"
        );
    }
    assert!(
        !body.contains("include_blank"),
        "include_blank is behavior, not an attribute:\n{body}"
    );
}

#[test]
fn hyphenated_html_option_key_binds_valid_local_identifier() {
    let body = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], {}, { disabled: user.locked?, "aria-describedby": (user.locked? ? "hint" : nil) } %>
<% end %>
"#,
    );
    assert!(
        !body.contains("rh_aria-describedby"),
        "hyphenated attribute key must not produce invalid local identifier:\n{body}"
    );
    assert!(
        body.contains("rh_aria_describedby_mailing_list_mode"),
        "sanitized local identifier expected:\n{body}"
    );
    assert!(
        body.contains("aria-describedby"),
        "HTML attribute name itself must remain hyphenated:\n{body}"
    );
}

#[test]
fn repeated_identical_option_key_reuses_binding_while_distinct_sanitized_keys_disambiguate() {
    let body = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], { selected: user.first_mode, selected: user.last_mode }, { "aria-label": user.label_a, aria_label: user.label_b } %>
<% end %>
"#,
    );
    assert!(
        !body.contains("rh_selected_mailing_list_mode_2"),
        "repeated identical keys must reuse the same local so last assignment wins:\n{body}"
    );
    assert!(
        body.contains("rh_aria_label_mailing_list_mode_2"),
        "distinct keys colliding after sanitization must disambiguate:\n{body}"
    );
}

#[test]
fn ternary_options_hash_third_arg_preserves_include_blank_and_prompt() {
    let body = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], (user.locked? ? { include_blank: "No owner" } : { prompt: "Pick one" }), required: !user.locked? %>
<% end %>
"#,
    );
    assert!(
        body.contains("No owner"),
        "ternary select options must preserve include_blank text:\n{body}"
    );
    assert!(
        body.contains("Pick one"),
        "ternary select options must preserve prompt text:\n{body}"
    );
    assert!(
        body.contains("rh_select_opts_cond"),
        "non-trivial ternary condition should be evaluated once into a local:\n{body}"
    );
    // `user.locked?` appears once in the `rh_select_opts_cond` bind and once in
    // `required: !user.locked?` — never duplicated per expanded option key.
    assert_eq!(
        body.matches("Symbol(\"locked?\")").count(),
        2,
        "ternary condition must not be re-evaluated per expanded option key:\n{body}"
    );
    assert!(
        body.matches("Var { id: VarId(0), name: Symbol(\"rh_select_opts_cond\") }").count() >= 2,
        "expanded option branches must read the bound rh_select_opts_cond local:\n{body}"
    );
}

#[test]
fn ternary_options_preserves_one_sided_selected_and_rejects_disabled() {
    let body_disabled = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], (user.locked? ? { disabled: [0] } : {}) %>
<% end %>
"#,
    );
    assert!(
        !body_disabled.contains("disabled="),
        "option-level disabled in ternary third arg must not leak onto <select> attributes:\n{body_disabled}"
    );

    let body_selected = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], (user.locked? ? { selected: 0 } : {}) %>
<% end %>
"#,
    );
    assert!(
        body_selected.contains("Symbol(\"rh_selected_mailing_list_mode\")"),
        "one-sided selected in ternary third arg must bind the conditional selected expression:\n{body_selected}"
    );
    assert!(
        body_selected.contains("then_branch: Expr {") && body_selected.contains("Int { value: 0 }"),
        "explicit branch must preserve selected: 0:\n{body_selected}"
    );
    assert!(
        body_selected.contains("else_branch: Expr {")
            && body_selected.contains("Sym { value: Symbol(\"mailing_list_mode\") }"),
        "absent branch must fall back to the record's mailing_list_mode value:\n{body_selected}"
    );
    let select_tag_head = body_selected
        .split("<option")
        .next()
        .expect("select tag head before <option>");
    assert!(
        !select_tag_head.contains("selected="),
        "selected option must not leak as a <select> HTML attribute:\n{select_tag_head}"
    );

    let body_selected_nil = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], (user.locked? ? { selected: nil } : {}) %>
<% end %>
"#,
    );
    assert!(
        body_selected_nil.contains("Symbol(\"rh_selected_mailing_list_mode\")")
            && body_selected_nil.contains("Lit { value: Nil }")
            && body_selected_nil.contains("Sym { value: Symbol(\"mailing_list_mode\") }"),
        "explicit selected: nil branch must remain distinct from absent branch reading the record:\n{body_selected_nil}"
    );
}

#[test]
fn ternary_options_snapshots_mutable_local_condition_and_keeps_required_placeholder() {
    let body_local = lower_view(
        r#"<% flag = true %><%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], (flag ? { include_blank: "A", prompt: "B" } : {}) %>
<% end %>
"#,
    );
    assert!(
        body_local.contains("rh_select_opts_cond"),
        "mutable local condition used by multiple expanded keys must be snapshotted once:\n{body_local}"
    );

    let body_req = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], (user.locked? ? { include_blank: "None" } : {}), required: true %>
<% end %>
"#,
    );
    let body_not_req = lower_view(
        r#"<%= form_with model: user do |f| %>
  <%= f.select :mailing_list_mode, [ [ "No e-mails", 0 ], [ "Both", 1 ] ], (user.locked? ? { include_blank: "None" } : {}), required: false %>
<% end %>
"#,
    );
    assert!(
        body_req.contains("Symbol(\"nil?\")") && body_req.matches("label=\\\" \\\"").count() >= 2,
        "required select with conditional include_blank must emit a nil?-guarded blank placeholder in addition to the include_blank==true branch:\n{body_req}"
    );
    assert!(
        body_not_req.matches("label=\\\" \\\"").count() == 1,
        "non-required select should not emit the extra nil-fallback blank placeholder:\n{body_not_req}"
    );
}
