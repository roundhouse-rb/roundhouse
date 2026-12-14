//! Class-body statements of a model's subclass that no pass claims.
//!
//! `class Gadget < Widget` under a concrete model is a library class (an
//! STI subclass, or plain inheritance when the table has no `type`
//! column), so its class body never reaches the model walk in
//! [`super::calls`]. The passes that model a subclass's declarations take
//! theirs out of `unknown_calls` (`ingest::sti_validations`) or answer for
//! them here (`lower::sti_subclass_callbacks`); the rest were dropped from
//! the output with only an emit-time warning, which `check` never prints:
//! `before_save :x, if: :y`, a block callback, `has_many …, dependent:`,
//! a gem's macro. Each is an error now, as a model's is.

use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::dialect::LibraryClass;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::ClassId;

/// One error per unclaimed class-body call of every subclass of a model.
pub(crate) fn diagnostics(app: &App) -> Vec<Diagnostic> {
    let bases: crate::det::HashMap<ClassId, ClassId> =
        crate::lower::sti_bases(app).into_iter().chain(crate::lower::plain_subclass_bases(app)).collect();
    let mut out = Vec::new();
    for lc in app.library_classes.iter().filter(|lc| !lc.is_module) {
        let Some(base) = bases.get(&lc.name).and_then(|base| app.models.iter().find(|m| &m.name == base)) else { continue };
        let replayed = crate::emit::ruby::replayed_class_body_calls(lc, app, &app.library_classes);
        for call in &lc.unknown_calls {
            if replayed.iter().any(|kept| std::ptr::eq(*kept, call)) || crate::emit::ruby::models_class_body_call(app, lc, call) {
                continue;
            }
            let Some(name) = unclaimed(app, lc, base, call) else { continue };
            out.push(Diagnostic::unsupported(
                call.span,
                None,
                name,
                format!(
                    "`{name}` in the body of `{}`, a subclass of a model, is not modelled, so its effect would be dropped from the output",
                    lc.name.0.as_str()
                ),
            ));
        }
    }
    out
}

/// The method `call` sends, when no pass claims it.
fn unclaimed<'a>(app: &App, lc: &LibraryClass, base: &crate::dialect::Model, call: &'a Expr) -> Option<&'a str> {
    // An unresolved `include` and the like carry their own diagnostic.
    if call.diagnostic().is_some() {
        return None;
    }
    // `check` runs with no Ruby tree emitting, so `replayed_class_body_calls` misses these; `report_body_statements` refuses them per target.
    if call.decisions & crate::expr::BODY_STATEMENT != 0 {
        return None;
    }
    let ExprNode::Send { recv, method, args, .. } = &*call.node else { return None };
    // `Gadget.has_many :parts` in `Gadget`'s own body declares on the class as `self.` does.
    let on_the_class = |r: &Expr| match &*r.node {
        ExprNode::SelfRef => true,
        ExprNode::Const { path } => path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(lc.name.0.as_str().split("::")),
        _ => false,
    };
    if recv.as_ref().is_some_and(|r| !on_the_class(r)) {
        return None;
    }
    let name = method.as_str();
    // A visibility keyword marks the `def`s after it; `private_constant` changes nothing for a program that runs.
    if recv.is_none() && matches!(name, "private" | "protected" | "public" | "private_constant") {
        return None;
    }
    // `self.table_name = "widgets"`, the table the subclass already shares.
    if name == "table_name="
        && matches!(args.as_slice(), [arg] if matches!(&*arg.node,
            ExprNode::Lit { value: Literal::Str { value } } if value.as_str() == base.table.0.as_str()))
    {
        return None;
    }
    (!crate::lower::sti_subclass_callbacks::claims(app, lc, call)).then_some(name)
}

