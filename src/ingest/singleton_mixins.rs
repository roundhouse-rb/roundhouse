//! Not `extend` for a prepended module: it comes ahead of the class's own class methods.

use crate::App;
use crate::det::HashSet;
use crate::dialect::{ControllerBodyItem, MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

pub(crate) fn mixed_in(expr: &Expr) -> Option<(bool, &[Expr])> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else { return None };
    let ExprNode::Send { recv: of, method: singleton, args: none, block: None, .. } = &*recv.node else { return None };
    if singleton.as_str() != "singleton_class" || !none.is_empty() || !of.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) {
        return None;
    }
    let (verb, modules) = match (method.as_str(), args.split_first()) {
        ("send" | "public_send" | "__send__", Some((name, modules))) => match &*name.node {
            ExprNode::Lit { value: Literal::Sym { value } } => (value.as_str(), modules),
            _ => return None,
        },
        (verb, _) => (verb, args.as_slice()),
    };
    let prepends = match verb {
        "include" => false,
        "prepend" => true,
        _ => return None,
    };
    (!modules.is_empty() && modules.iter().all(|m| matches!(&*m.node, ExprNode::Const { .. }))).then_some((prepends, modules))
}

pub(super) fn on_singleton_class(mut expr: Expr) -> Expr {
    let span = expr.span;
    if let ExprNode::Send { recv, .. } = &mut *expr.node {
        *recv = Some(singleton_class(span));
    }
    expr
}

fn singleton_class(span: crate::span::Span) -> Expr {
    Expr::new(span, ExprNode::Send { recv: None, method: Symbol::from("singleton_class"), args: Vec::new(), block: None, parenthesized: false })
}

struct Modules {
    known: HashSet<String>,
    hooked: HashSet<String>,
}

impl Modules {
    fn of(app: &App) -> Self {
        let modules = || app.library_classes.iter().filter(|lc| lc.is_module);
        let known: HashSet<String> = modules().map(|lc| lc.name.0.as_str().to_string()).collect();
        let hook = |name: &str| matches!(name, "included" | "extended" | "prepended" | "append_features" | "extend_object" | "prepend_features");
        let mut out = Modules { known, hooked: HashSet::default() };
        for lc in modules() {
            let own = app.concern_model_items.get(&lc.name).is_some_and(|items| !items.is_empty())
                || lc.methods.iter().any(|m| {
                    (m.receiver == MethodReceiver::Class && hook(m.name.as_str())) || app.concern_class_side_spans.contains(&m.name_span)
                })
                || lc.calls().any(|e| matches!(&*e.node, ExprNode::Send { recv: None, method, block: Some(_), .. } if hook(method.as_str())));
            if own {
                out.hooked.insert(lc.name.0.as_str().to_string());
            }
        }
        let hooks: HashSet<String> = modules()
            .filter(|lc| lc.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && hook(m.name.as_str())))
            .map(|lc| lc.name.0.as_str().to_string())
            .collect();
        for lc in modules() {
            let owner = lc.name.0.as_str();
            // `extend Hooks`: its instance methods answer on the module itself.
            let extended = lc.calls().filter_map(|e| match &*e.node {
                ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "extend" => Some(args),
                _ => None,
            });
            let given = extended.flatten().any(|m| match &*m.node {
                ExprNode::Const { path } => out.resolve(&path.iter().map(Symbol::as_str).collect::<Vec<_>>().join("::"), owner).is_some_and(|m| hooks.contains(&m)),
                _ => false,
            });
            if given {
                out.hooked.insert(owner.to_string());
            }
        }
        loop {
            let before = out.hooked.len();
            for lc in modules() {
                let owner = lc.name.0.as_str();
                if lc.includes.iter().filter_map(|i| out.resolve(i.0.as_str(), owner)).any(|m| out.hooked.contains(&m)) {
                    out.hooked.insert(owner.to_string());
                }
            }
            if out.hooked.len() == before {
                return out;
            }
        }
    }

    fn resolve(&self, written: &str, scope: &str) -> Option<String> {
        if let Some(rooted) = written.strip_prefix("::") {
            return self.known.contains(rooted).then(|| rooted.to_string());
        }
        let mut scope = Some(scope);
        while let Some(outer) = scope {
            let nested = format!("{outer}::{written}");
            if self.known.contains(&nested) {
                return Some(nested);
            }
            scope = outer.rsplit_once("::").map(|(outer, _)| outer);
        }
        self.known.contains(written).then(|| written.to_string())
    }

    // Not only the nearest: `class N::C` does not look in `N`, and its name here does not say how it was written.
    fn any_hooked(&self, written: &str, scope: &str) -> Option<String> {
        if let Some(rooted) = written.strip_prefix("::") {
            return self.hooked.contains(rooted).then(|| rooted.to_string());
        }
        std::iter::successors(Some(scope), |outer| outer.rsplit_once("::").map(|(outer, _)| outer))
            .map(|outer| format!("{outer}::{written}"))
            .chain([written.to_string()])
            .find(|name| self.hooked.contains(name))
    }

    fn settle(&self, expr: &mut Expr, owner: &str, carries_prepend: bool) -> Result<(), String> {
        let Some((prepends, modules)) = mixed_in(expr) else { return Ok(()) };
        for module in modules {
            let ExprNode::Const { path } = &*module.node else { continue };
            let written = path.iter().map(Symbol::as_str).collect::<Vec<_>>().join("::");
            match self.resolve(&written, owner) {
                Some(_) if let Some(found) = self.any_hooked(&written, owner) => return Err(format!("`{found}` has a hook that runs as it is mixed in")),
                None if prepends => return Err(format!("`{written}` is not a module of the app")),
                _ => {}
            }
        }
        if prepends && !carries_prepend {
            return Err("a prepended module comes ahead of the class's own methods".into());
        }
        let args = modules.to_vec();
        let span = expr.span;
        let (recv, method) = if prepends { (Some(singleton_class(span)), "prepend") } else { (None, "extend") };
        *expr.node = ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: true };
        if prepends {
            expr.decisions |= crate::expr::BODY_STATEMENT;
        }
        Ok(())
    }
}

pub(super) fn settle(app: &mut App) {
    let any = app.library_classes.iter().flat_map(|lc| lc.calls()).any(|e| mixed_in(e).is_some())
        || app.models.iter().flat_map(|m| &m.body).any(|i| matches!(i, ModelBodyItem::Unknown { expr, .. } if mixed_in(expr).is_some()))
        || app.controllers.iter().flat_map(|c| &c.body).any(|i| matches!(i, ControllerBodyItem::Unknown { expr, .. } if mixed_in(expr).is_some()));
    if !any {
        return;
    }
    let modules = Modules::of(app);
    let annotation = |expr: &Expr| {
        mixed_in(expr).is_some_and(|(_, modules)| {
            modules.iter().all(|m| matches!(&*m.node, ExprNode::Const { path }
                if matches!(path.iter().map(Symbol::as_str).filter(|s| !s.is_empty()).collect::<Vec<_>>().as_slice(), ["T", "Sig" | "Helpers" | "Generic"])))
        })
    };
    // The library pass reads a controller's file too, so its class is there under the same name.
    let controllers: HashSet<String> = app.controllers.iter().map(|c| c.name.0.as_str().to_string()).collect();
    for lc in &mut app.library_classes {
        let owner = lc.name.0.as_str().to_string();
        lc.retain_calls(|e| !annotation(e));
        for expr in lc.calls_mut() {
            // Not reported here: the emit names each class-body call it drops.
            let _ = modules.settle(expr, &owner, !controllers.contains(&owner));
        }
    }
    let report = |expr: &Expr, owner: &str, why: String| {
        let verb = if mixed_in(expr).is_some_and(|(prepends, _)| prepends) { "prepend" } else { "include" };
        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
            expr.span,
            None,
            format!("singleton_class.{verb}"),
            format!("{why}, so it is missing from the class side of `{owner}`"),
        ));
    };
    for model in &mut app.models {
        let owner = model.name.0.as_str().to_string();
        model.body.retain(|item| !matches!(item, ModelBodyItem::Unknown { expr, .. } if annotation(expr)));
        for item in &mut model.body {
            if let ModelBodyItem::Unknown { expr, .. } = item
                && let Err(why) = modules.settle(expr, &owner, false)
            {
                report(expr, &owner, why);
            }
        }
    }
    for controller in &mut app.controllers {
        let owner = controller.name.0.as_str().to_string();
        controller.body.retain(|item| !matches!(item, ControllerBodyItem::Unknown { expr, .. } if annotation(expr)));
        for item in &mut controller.body {
            if let ControllerBodyItem::Unknown { expr, .. } = item
                && let Err(why) = modules.settle(expr, &owner, false)
            {
                report(expr, &owner, why);
            }
        }
    }
}
