//! Url helpers only the Ruby family's trees define, reported on every other target (#2023).

use crate::App;
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::span::Span;

// Not read from the runtime file when it compiles: the test below holds the two together.
const ACTIVE_STORAGE: &[&str] = &["rails_blob", "rails_direct_uploads", "rails_storage_proxy", "rails_storage_redirect", "rails_representation"];

fn active_storage_helper(name: &str) -> bool {
    name.strip_suffix("_path").or_else(|| name.strip_suffix("_url")).is_some_and(|stem| ACTIVE_STORAGE.contains(&stem))
}

pub(crate) fn refuse(app: &App, target: &str) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = app
        .generated_route_helper_calls
        .iter()
        .map(|&span| {
            Diagnostic::unsupported(
                span,
                Some(Symbol::from(target)),
                "devise_for",
                "Devise is compiled for the ruby, jruby and spinel trees only: this target has neither its sign-in nor the url helpers it generates (`new_session_path(resource_or_scope)` and the rest)",
            )
        })
        .collect();
    let mut calls: Vec<(Span, Symbol)> = Vec::new();
    crate::lower::for_each_emit_body_ref(app, &mut |body| active_storage_calls(body, &mut calls));
    if calls.is_empty() {
        return out;
    }
    let own = own_methods(app);
    let mut seen: crate::det::HashSet<(Span, Symbol)> = Default::default();
    for (span, name) in calls {
        if own.contains(&name) || !seen.insert((span, name.clone())) {
            continue;
        }
        out.push(Diagnostic::unsupported(
            span,
            Some(Symbol::from(target)),
            "Active Storage url helper",
            format!("`{name}` is Active Storage's, which only the ruby, jruby and spinel trees ship a runtime for"),
        ));
    }
    out
}

fn active_storage_calls(e: &Expr, out: &mut Vec<(Span, Symbol)>) {
    if let ExprNode::Send { recv, method, .. } = &*e.node
        && active_storage_helper(method.as_str())
        && recv.as_ref().is_none_or(names_url_helpers)
    {
        out.push((e.span, method.clone()));
    }
    e.node.for_each_child(&mut |c| active_storage_calls(c, out));
}

fn names_url_helpers(recv: &Expr) -> bool {
    match &*recv.node {
        ExprNode::SelfRef => true,
        ExprNode::Const { path } => matches!(path.as_slice(), [only] if only.as_str() == "RouteHelpers"),
        ExprNode::Send { method, args, .. } => args.is_empty() && matches!(method.as_str(), "url_helpers" | "helpers" | "main_app"),
        _ => false,
    }
}

fn own_methods(app: &App) -> crate::det::HashSet<Symbol> {
    let mut own: crate::det::HashSet<Symbol> = crate::lower::routes::helper_id_segments(app)
        .into_keys()
        .flat_map(|path| {
            let url = path.strip_suffix("_path").map(|stem| Symbol::from(format!("{stem}_url")));
            std::iter::once(Symbol::from(path.as_str())).chain(url)
        })
        .collect();
    crate::lower::for_each_method_name(app, &mut |name, _| {
        own.insert(name.clone());
    });
    own
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_list_is_the_runtimes_own() {
        let runtime = include_str!("../../runtime/ruby/active_storage.rb");
        let module = runtime.split("\nmodule RouteHelpers\n").nth(1).expect("module RouteHelpers").split("\nend\n").next().unwrap();
        let mut defined: Vec<&str> = module.lines().filter_map(|l| l.strip_prefix("  def self.")?.split(['(', ' ']).next()).filter(|n| n.ends_with("_path") || n.ends_with("_url")).collect();
        defined.sort_unstable();
        let mut listed: Vec<String> = super::ACTIVE_STORAGE.iter().flat_map(|s| [format!("{s}_path"), format!("{s}_url")]).collect();
        listed.sort_unstable();
        assert_eq!(defined, listed);
    }
}
