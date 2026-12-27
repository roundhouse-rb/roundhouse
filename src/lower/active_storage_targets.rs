//! Drops the `ActiveStorage::Attachment` model a schema brings, and refuses each use of Active Storage, on a target with no runtime for it (#1707).

use crate::App;
use crate::build_target::BuildTarget;
use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::span::Span;

const ROOT: &str = "ActiveStorage";

fn has_runtime(target: BuildTarget) -> bool {
    matches!(
        target,
        BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel | BuildTarget::Blog | BuildTarget::Futamura
    )
}

fn under_root(name: &str) -> bool {
    name == ROOT || name.starts_with("ActiveStorage::")
}

fn macro_name(item: &ModelBodyItem, embeds: bool) -> Option<(&'static str, Span)> {
    let ModelBodyItem::Unknown { expr, .. } = item else { return None };
    let ExprNode::Send { recv: None, method, .. } = &*expr.node else { return None };
    match method.as_str() {
        "has_one_attached" => Some(("has_one_attached", expr.span)),
        "has_many_attached" => Some(("has_many_attached", expr.span)),
        // Its record keeps the blobs a body embeds as attachments (`lower::rich_text`).
        "has_rich_text" if embeds => Some(("has_rich_text", expr.span)),
        _ => None,
    }
}

/// `ledgered` names the constants another report of the emit already refuses (`project::report_unsupported_bundled_constants`).
pub fn without_active_storage(app: &App, target: BuildTarget, ledgered: impl Fn(&str) -> bool) -> Option<App> {
    if has_runtime(target) {
        return None;
    }
    let own: crate::det::HashSet<&str> = app.library_classes.iter().map(|lc| lc.name.0.as_str()).collect();
    let lacks = |name: &str| under_root(name) && !own.contains(name) && !ledgered(name);
    let mut named: Vec<(Span, String)> = Vec::new();
    crate::lower::for_each_emit_body_ref(app, &mut |body| constants(body, &mut named));
    for lc in &app.library_classes {
        named.extend(lc.parent.iter().map(|p| (lc.parent_span, p.0.as_str().to_string())));
        let place = |at: usize| lc.include_spans.get(at).copied().unwrap_or_default();
        named.extend(lc.includes.iter().enumerate().map(|(at, i)| (place(at), i.0.as_str().to_string())));
    }
    for controller in &app.controllers {
        named.extend(controller.parent.iter().map(|p| (controller.parent_span, p.0.as_str().to_string())));
    }
    for model in &app.models {
        let attached: Vec<Span> = model.body.iter().filter_map(|i| macro_name(i, true)).map(|(_, span)| span).collect();
        // Not the association a `has_one_attached` brings, which is reported as that.
        named.extend(model.body.iter().filter(|i| !i.span().is_synthetic() && !attached.contains(&i.span())).filter_map(|i| {
            let ModelBodyItem::Association { assoc, .. } = i else { return None };
            Some((i.span(), assoc.target()?.0.as_str().trim_start_matches("::").to_string()))
        }));
    }
    named.retain(|(_, name)| lacks(name));
    let embeds = crate::lower::rich_text::embeds_modeled(&app.schema);
    let model_uses = |m: &Model| under_root(m.name.0.as_str()) || m.body.iter().any(|i| macro_name(i, embeds).is_some());
    // A file blob's row is `project::reject_file_blob_fixtures`' to refuse.
    let fixture_uses = |f: &crate::dialect::Fixture| f.file_blobs.is_empty() && under_root(f.class_id().0.as_str());
    if named.is_empty() && !app.models.iter().any(model_uses) && !app.fixtures.iter().any(fixture_uses) {
        return None;
    }
    let why = "is Active Storage's, which only the ruby, jruby and spinel trees ship a runtime for";
    for (span, name) in named {
        report(span, target, ROOT, format!("`{name}` {why}"));
    }
    let mut app = app.clone();
    app.models.retain(|m| {
        if !under_root(m.name.0.as_str()) {
            return true;
        }
        if !m.span.is_synthetic() {
            report(m.span, target, ROOT, format!("`{}` {why}", m.name.0.as_str()));
        }
        false
    });
    for model in &mut app.models {
        model.body.retain(|item| {
            let Some((name, span)) = macro_name(item, embeds) else { return true };
            let what = if name == "has_rich_text" {
                "`has_rich_text`'s `embeds` attachment".to_string()
            } else {
                format!("`{name}`")
            };
            // The record `has_rich_text` brings declares its `embeds` with no place in the source.
            if !span.is_synthetic() {
                report(span, target, name, format!("{what} {why}"));
            }
            // The Roda conversion keeps the declaration, as a comment to convert.
            target == BuildTarget::Roda
        });
    }
    app.fixtures.retain(|f| {
        if !fixture_uses(f) {
            return true;
        }
        report(Span::synthetic(), target, ROOT, format!("the fixture `test/fixtures/{}.yml` {why}", f.path.as_str()));
        false
    });
    Some(app)
}

fn constants(e: &Expr, out: &mut Vec<(Span, String)>) {
    if let ExprNode::Const { path } = &*e.node {
        let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
        out.push((e.span, name));
    }
    e.node.for_each_child(&mut |c| constants(c, out));
}

fn report(span: Span, target: BuildTarget, construct: &str, detail: String) {
    crate::emit::diagnostics::report_unsupported(span, target.as_str(), construct, detail);
}
