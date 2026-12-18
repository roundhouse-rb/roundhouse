use std::borrow::Cow;

use crate::det::HashMap;

use crate::App;
use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::dialect::{MethodReceiver, MethodVisibility};
use crate::expr::{Expr, ExprNode};
use crate::ident::ClassId;
use crate::ty::Ty;

struct Owners<'a> {
    parents: HashMap<&'a ClassId, &'a ClassId>,
    defined: HashMap<(&'a ClassId, bool, Cow<'a, str>), MethodVisibility>,
}

impl<'a> Owners<'a> {
    fn of(app: &'a App) -> Self {
        let mut out = Owners { parents: HashMap::default(), defined: HashMap::default() };
        for model in &app.models {
            // Walk model.body in source order so a marker (`private :foo`)
            // changes visibility for earlier/synthesized/inherited methods,
            // while a later `def foo` or `attr_*` replaces it with its own visibility.
            for item in &model.body {
                match item {
                    crate::dialect::ModelBodyItem::Method { method, .. } => {
                        let key = (&model.name, method.receiver == MethodReceiver::Class, Cow::Borrowed(method.name.as_str()));
                        out.defined.insert(key, method.visibility);
                    }
                    crate::dialect::ModelBodyItem::Unknown { expr, .. }
                        if expr.decisions & crate::expr::INHERITED_VISIBILITY != 0 =>
                    {
                        if let ExprNode::Send { method: marker, args, .. } = &*expr.node {
                            let visibility = match marker.as_str() {
                                "public" | "public_class_method" => MethodVisibility::Public,
                                "protected" => MethodVisibility::Protected,
                                _ => MethodVisibility::Private,
                            };
                            let class_side = marker.as_str().ends_with("_class_method");
                            for arg in args {
                                let name = match &*arg.node {
                                    ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str(),
                                    ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.as_str(),
                                    _ => continue,
                                };
                                out.defined.insert((&model.name, class_side, Cow::Borrowed(name)), visibility);
                            }
                        }
                    }
                    crate::dialect::ModelBodyItem::Unknown { .. } => {
                        for name in crate::lower::model_to_library::body_item_accessor_methods(model, item) {
                            out.defined.insert((&model.name, false, Cow::Owned(name)), MethodVisibility::Public);
                        }
                    }
                    _ => {}
                }
            }
        }
        for lc in &app.library_classes {
            // Not a module's instance side: whether an includer's call reaches it depends on the includer.
            for m in lc.methods.iter().filter(|m| !lc.is_module || m.receiver == MethodReceiver::Class) {
                let key = (&lc.name, m.receiver == MethodReceiver::Class, Cow::Borrowed(m.name.as_str()));
                // Not the first definition: Ruby keeps the later one, visibility included.
                out.defined.insert(key, m.visibility);
            }
            if !lc.is_module {
                for call in lc.unknown_calls.iter().filter(|c| c.decisions & crate::expr::INHERITED_VISIBILITY != 0) {
                    if let ExprNode::Send { method: marker, args, .. } = &*call.node {
                        let visibility = match marker.as_str() {
                            "public" | "public_class_method" => MethodVisibility::Public,
                            "protected" => MethodVisibility::Protected,
                            _ => MethodVisibility::Private,
                        };
                        let class_side = marker.as_str().ends_with("_class_method");
                        for arg in args {
                            let name = match &*arg.node {
                                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str(),
                                ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.as_str(),
                                _ => continue,
                            };
                            out.defined.insert((&lc.name, class_side, Cow::Borrowed(name)), visibility);
                        }
                    }
                }
            }
        }
        for model in &app.models {
            if let Some(p) = &model.parent {
                out.parents.insert(&model.name, p);
            }
        }
        for lc in &app.library_classes {
            if let Some(p) = &lc.parent {
                out.parents.insert(&lc.name, p);
            }
        }
        out
    }

    fn private(&self, class: &ClassId, class_side: bool, name: &str) -> bool {
        let mut cur = Some(class);
        for _ in 0..32 {
            let Some(id) = cur else { return false };
            if let Some(visibility) = self.defined.get(&(id, class_side, Cow::Borrowed(name))) {
                return *visibility == MethodVisibility::Private;
            }
            cur = self.parents.get(id).copied();
        }
        false
    }
}

pub(crate) fn diagnose(app: &App) -> Vec<Diagnostic> {
    let owners = Owners::of(app);
    let mut out = Vec::new();
    let mut visit = |body: &Expr| walk(body, &owners, &mut out);
    for model in &app.models {
        model.methods().for_each(|m| visit(&m.body));
        model.scopes().for_each(|s| visit(&s.body));
    }
    for controller in &app.controllers {
        controller.actions().for_each(|a| visit(&a.body));
        controller.class_methods().for_each(|m| visit(&m.body));
    }
    for lc in &app.library_classes {
        lc.methods.iter().for_each(|m| visit(&m.body));
    }
    for view in &app.views {
        visit(&view.body);
    }
    if let Some(seeds) = &app.seeds {
        visit(seeds);
    }
    out
}

fn walk(expr: &Expr, owners: &Owners<'_>, out: &mut Vec<Diagnostic>) {
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*expr.node
        && !matches!(&*recv.node, ExprNode::SelfRef)
        && let Some(Ty::Class { id, .. }) = &recv.ty
    {
        // Not the receiver's type: `self.class` types as the class it names, the same `Ty` an instance has.
        let class_side = match &*recv.node {
            ExprNode::Const { .. } => true,
            ExprNode::Send { method, args, .. } => method.as_str() == "class" && args.is_empty(),
            _ => false,
        };
        if owners.private(id, class_side, method.as_str()) {
            let kind = DiagnosticKind::SendDispatchFailed { method: method.clone(), recv_ty: Ty::Class { id: id.clone(), args: vec![].into() } };
            out.push(Diagnostic {
                span: expr.span,
                severity: crate::diagnostic::Severity::Error,
                kind,
                message: format!(
                    "private method `{}` called on {}{}: only `self` reaches it",
                    method.as_str(),
                    id.0.as_str(),
                    if class_side { "" } else { " (an instance)" }
                ),
            });
        }
    }
    expr.node.for_each_child(&mut |child| walk(child, owners, out));
}
