//! A missing superclass is an error, as a model's `include` of a missing module is; not so these mixins, which the emit leaves out, so the class still loads.

use crate::app::App;
use crate::dialect::{ControllerBodyItem, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::diagnostic::{Diagnostic, Severity};

// Not resolved by name: the runtime and the lowerings stand in for these without a module of that name.
const RAILS: &[&str] = &[
    "AbstractController", "ActionCable", "ActionController", "ActionDispatch", "ActionMailbox", "ActionMailer", "ActionText",
    "ActionView", "ActiveJob", "ActiveModel", "ActiveRecord", "ActiveStorage", "ActiveSupport", "GlobalID", "Rails", "Turbo",
];

pub(super) fn diagnose(app: &App) -> Vec<Diagnostic> {
    let mut found: Vec<(&str, &Expr, String)> = Vec::new();
    let look = |class: &'_ str, expr: &'_ Expr, includes: bool| -> Vec<String> {
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return Vec::new() };
        if !(matches!(method.as_str(), "extend" | "prepend") || includes && method.as_str() == "include") {
            return Vec::new();
        }
        args.iter()
            .filter_map(|arg| match &*arg.node {
                ExprNode::Const { path } => Some(path.iter().map(|s| s.as_str()).collect::<Vec<_>>()),
                _ => None,
            })
            .filter(|path| !known(app, class, path))
            .map(|path| path.join("::"))
            .collect()
    };
    for controller in &app.controllers {
        for item in &controller.body {
            if let ControllerBodyItem::Unknown { expr, .. } = item {
                found.extend(look(controller.name.0.as_str(), expr, true).into_iter().map(|m| (controller.name.0.as_str(), expr, m)));
            }
        }
    }
    for model in &app.models {
        for item in &model.body {
            if let ModelBodyItem::Unknown { expr, .. } = item {
                found.extend(look(model.name.0.as_str(), expr, false).into_iter().map(|m| (model.name.0.as_str(), expr, m)));
            }
        }
    }
    for class in &app.library_classes {
        for expr in class.calls() {
            found.extend(look(class.name.0.as_str(), expr, false).into_iter().map(|m| (class.name.0.as_str(), expr, m)));
        }
    }
    let unknown_gem = app.gem_lock.as_ref().is_some_and(|lock| lock.dependencies.iter().any(|gem| crate::gems::fate_of(gem) == crate::gems::GemFate::Unknown));
    let superclasses = app.library_classes.iter().filter_map(|class| {
        let parent = class.parent.as_ref()?.0.as_str();
        let name = class.name.0.as_str();
        // Not the class itself: Ruby looks its superclass up before the class is open.
        let around = name.rsplit_once("::").map_or("", |(outer, _)| outer);
        // Not without a lockfile, where any gem may define it, nor a locked gem's, which has its own report.
        let lock = app.gem_lock.as_ref()?;
        let gems = candidates(around, parent).iter().any(|n| !crate::gems::lock_gems_owning_constant(lock, n).is_empty());
        if gems || known(app, around, &parent.split("::").collect::<Vec<_>>()) {
            return None;
        }
        let mut d = Diagnostic::unsupported(
            class.parent_span,
            None,
            "superclass",
            format!("`{name}` inherits from `{parent}`, and nothing known here defines it: neither the app, the runtime nor a gem of that name, so the class may not load"),
        );
        // A gem roundhouse does not know may define a class its own name does not tell (kt-paperclip's `Paperclip`).
        if unknown_gem {
            d.severity = Severity::Warning;
        }
        Some(d)
    });
    let mixins = found
        .into_iter()
        .map(|(class, expr, module)| {
            let ExprNode::Send { method, .. } = &*expr.node else { unreachable!() };
            crate::lower::residue_diagnostic(
                "unresolved_mixin",
                method.as_str(),
                expr.span,
                "no such module",
                format!("`{method} {module}` in `{class}`: neither the app nor the runtime has that module, so its methods are missing from `{class}`"),
            )
        });
    superclasses.chain(mixins).collect()
}

/// `name` as `class` may mean it: at the top level, and in each namespace around.
fn candidates(class: &str, name: &str) -> Vec<String> {
    let mut names = vec![name.to_string()];
    let mut scope = Some(class).filter(|c| !c.is_empty());
    while let Some(at) = scope {
        names.push(format!("{at}::{name}"));
        scope = at.rsplit_once("::").map(|(outer, _)| outer);
    }
    names
}

fn known(app: &App, class: &str, path: &[&str]) -> bool {
    let rooted = matches!(path.first(), Some(&"" | &"Object"));
    let path = &path[usize::from(rooted)..];
    let Some(root) = path.first() else { return true };
    let name = path.join("::");
    if RAILS.contains(root) || *root == "T" || crate::gems::is_stdlib_namespace(root) || crate::gems::is_core_constant(path)
        || crate::gems::is_runtime_class(&name) || crate::gems::ported_runtime_constants().contains(&name)
        || app.gem_lock.as_ref().is_some_and(|lock| {
            crate::gems::lock_gems_owning_constant(lock, &name).iter().any(|gem| crate::gems::fate_of(gem) != crate::gems::GemFate::Unknown)
        })
    {
        return true;
    }
    let names = candidates(if rooted { "" } else { class }, &name);
    // Not only an exact name: a directory's namespace is a module no file writes.
    app.library_classes.iter().map(|c| c.name.0.as_str()).chain(app.models.iter().map(|m| m.name.0.as_str())).chain(app.controllers.iter().map(|c| c.name.0.as_str()))
        .map(|c| c.strip_prefix("Object::").unwrap_or(c))
        .any(|c| names.iter().any(|n| c.strip_prefix(n.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))))
}
