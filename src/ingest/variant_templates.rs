//! Request variants: `show.html+phone.erb` beside `show.html.erb` is one template, `show`, whose text Rails picks by
//! `request.variant` each time it renders it (`ActionView::TemplateDetails`).
//!
//! As `locale_templates` does for `show.de.html.erb`, the variants of one name become ONE view, its body a `case` over the
//! first of the request's variants that has a template here, and the plain template otherwise. Every render site, partials
//! and layouts among them, sees one ordinary template.
//!
//! What is not modeled is an error, and the variant's view is left out: one with no plain template beside it (Rails raises
//! for a request without the variant), templates in different view paths, ones for locales beside them, and `locals:` headers that differ.

use crate::app::App;
use crate::det::HashMap;
use crate::dialect::View;
use crate::expr::{Arm, Expr, ExprNode, Literal, Pattern};
use crate::ident::Symbol;

/// The variant a view's format names, as ingest spells it: `html+phone`.
pub(super) fn variant_of(format: &str) -> Option<&str> {
    format.strip_prefix("html+").filter(|v| !v.is_empty() && v.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()))
}

pub(super) fn merge(app: &mut App) {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::default();
    for (index, view) in app.views.iter().enumerate() {
        if variant_of(view.format.as_str()).is_none() {
            continue;
        }
        let slot = *at.entry(view.name.as_str().to_string()).or_insert_with(|| {
            groups.push((view.name.as_str().to_string(), Vec::new()));
            groups.len() - 1
        });
        groups[slot].1.push(index);
    }
    if groups.is_empty() {
        return;
    }
    let mut merged: HashMap<usize, View> = HashMap::default();
    for (name, variants) in &groups {
        let plain = app.views.iter().position(|v| v.name.as_str() == name && v.format.as_str() == "html" && !v.jbuilder);
        let one = match plain {
            Some(plain) => together(&app.views, plain, variants).map(|view| (plain, view)),
            None => Err("there is no template without a variant beside it, which a request without one asks for".to_string()),
        };
        match one {
            Ok((plain, view)) => {
                merged.insert(plain, view);
            }
            Err(detail) => super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                app.views[variants[0]].body.span,
                None,
                "variant_template",
                format!("`{name}` has templates for request variants, which Rails picks by `request.variant`: {detail}"),
            )),
        }
    }
    let views = std::mem::take(&mut app.views);
    app.views = views
        .into_iter()
        .enumerate()
        .filter(|(_, view)| variant_of(view.format.as_str()).is_none())
        .map(|(i, view)| merged.remove(&i).unwrap_or(view))
        .collect();
}

fn together(views: &[View], plain: usize, variants: &[usize]) -> Result<View, String> {
    let base = &views[plain];
    if variants.iter().any(|&i| views[i].strict_locals != base.strict_locals) {
        return Err("their `locals:` headers differ".into());
    }
    let dir = |i: usize| {
        super::sources::path_of(views[i].body.span.file).map(|p| p.rsplit_once(['/', '\\']).map_or(String::new(), |(d, _)| d.to_string()))
    };
    if variants.iter().any(|&i| dir(i) != dir(plain)) {
        return Err("they are in different view paths, where Rails takes the first path with any match".into());
    }
    if super::locale_templates::picks_by_locale(base) {
        return Err("it also has templates for locales, one of which Rails takes before a variant's".into());
    }
    let span = base.body.span;
    let text = |value: &str| Expr::new(span, ExprNode::Lit { value: Literal::Str { value: value.to_string() } });
    let mut names = Vec::new();
    let mut arms = Vec::new();
    for &i in variants {
        let name = variant_of(views[i].format.as_str()).unwrap_or_default();
        names.push(text(name));
        arms.push(Arm {
            pattern: Pattern::Lit { value: Literal::Str { value: name.to_string() } },
            guard: None,
            body: super::locale_templates::inner(&views[i])?,
        });
    }
    arms.push(Arm { pattern: Pattern::Wildcard, guard: None, body: super::locale_templates::inner(base)? });
    let mut scrutinee = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")] })),
            method: Symbol::from("requested_variant"),
            args: vec![Expr::new(span, ExprNode::Array { elements: names, style: crate::expr::ArrayStyle::Brackets })],
            block: None,
            parenthesized: true,
        },
    );
    scrutinee.ty = Some(crate::ty::Ty::Str);
    let ExprNode::Seq { exprs } = &*base.body.node else { unreachable!("inner checked the shape") };
    let body = vec![exprs[0].clone(), Expr::new(span, ExprNode::Case { scrutinee, arms }), exprs[exprs.len() - 1].clone()];
    Ok(View { body: Expr::new(span, ExprNode::Seq { exprs: body }), ..base.clone() })
}
