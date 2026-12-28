//! `check_box_tag` with `id: nil` must omit the `id` attribute rather than
//! rendering `id=""` (which produces duplicate empty IDs when checkboxes are
//! rendered in a loop), and a dynamic `id:` option must delegate to `tag_attr`
//! so a runtime `nil` also omits the attribute.

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::lower::lower_view_to_library_class;

fn lower_view(template: &str) -> String {
    let tree = [(
        std::path::PathBuf::from("app/views/choices/_list.html.erb"),
        template.as_bytes().to_vec(),
    )]
    .into_iter()
    .collect();
    let app = ingest_app_from_tree(tree).expect("ingest tree");
    let view = app.views.first().expect("view ingested");
    let lc = lower_view_to_library_class(view, &app);
    format!("{:?}", lc.methods().next().expect("view method").body)
}

#[test]
fn check_box_tag_omits_id_when_explicitly_nil() {
    let body = lower_view(
        r#"<%= check_box_tag "choices[]", "a", false, id: nil %>"#,
    );
    assert!(
        !body.contains(" id="),
        "explicit `id: nil` must omit the `id` attribute:\n{body}"
    );
    assert!(
        body.contains("name=\\\"choices[]\\\"") && body.contains(" value=\\\"a\\\""),
        "name and value attributes must remain intact:\n{body}"
    );
}

#[test]
fn check_box_tag_dynamic_id_uses_tag_attr() {
    let body = lower_view(
        r#"<%= check_box_tag "choices[]", "a", false, id: maybe_id %>"#,
    );
    assert!(
        body.contains("tag_attr"),
        "dynamic `id:` option must delegate to `tag_attr` so runtime nil omits the attribute:\n{body}"
    );
    assert!(
        !body.contains("\" id=\""),
        "dynamic `id:` must not emit an unconditional `id=\"\"` prefix:\n{body}"
    );
}

#[test]
fn check_box_tag_default_and_literal_string_id_preserved() {
    let default_body = lower_view(r#"<%= check_box_tag "choices[]", "a", false %>"#);
    assert!(
        default_body.contains(" id=\\\"choices_\\\""),
        "default sanitized id must be preserved:\n{default_body}"
    );
    let explicit_body = lower_view(r#"<%= check_box_tag "choices[]", "a", false, id: "custom_box" %>"#);
    assert!(
        explicit_body.contains(" id=\\\"custom_box\\\""),
        "explicit string id must be preserved:\n{explicit_body}"
    );
}
