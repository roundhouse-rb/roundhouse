//! Options of `render` and `render_to_string` nothing here reads. Each is an error where it is written: dropped, `variants:`
//! renders another template than Rails does, and the rest raise when the action runs.

use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::dialect::ControllerBodyItem;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

pub(super) fn report(app: &App) {
    for controller in &app.controllers {
        for item in &controller.body {
            match item {
                ControllerBodyItem::Action { action, .. } => walk(&action.body),
                // A callback's block (`before_action { render … }`).
                ControllerBodyItem::Unknown { expr, .. } => walk(expr),
                _ => {}
            }
        }
    }
    for view in &app.views {
        walk(&view.body);
    }
}

fn walk(e: &Expr) {
    e.node.for_each_child(&mut |c| walk(c));
    let ExprNode::Send { recv: None, method, args, .. } = &*e.node else { return };
    let to_string = method.as_str() == "render_to_string";
    if !to_string && method.as_str() != "render" {
        return;
    }
    for arg in args {
        let entries = match &*arg.node {
            ExprNode::Hash { entries, kwargs: true } | ExprNode::ForwardKeywordsWithPairs { entries } => entries,
            ExprNode::KeywordSplat { value } => match &*value.node {
                ExprNode::Hash { entries, .. } => entries,
                _ => continue,
            },
            _ => continue,
        };
        // A string of its own (`body: "B"`) is `render_to_string`'s other half, which reads its options itself.
        let of_template = !entries.iter().any(|(key, _)| {
            matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "body" | "plain" | "html" | "json" | "xml"))
        });
        for (key, value) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: name } } = &*key.node else { continue };
            let detail = match name.as_str() {
                "variants" => "the template of a named variant is not picked; `request.variant =` before the render is",
                "inline" | "collection" if to_string => "it is rendered by `render` alone",
                "layout" if to_string && of_template && !matches!(&*value.node, ExprNode::Lit { .. }) => "a layout known only when the action runs is chosen by `render` alone",
                _ => continue,
            };
            super::prism::push(Diagnostic::unsupported(e.span, None, Symbol::from(format!("{} {}:", method.as_str(), name.as_str())), detail));
        }
    }
}
