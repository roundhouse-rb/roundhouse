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
    if redeclares_optionally(base, &lc.name, name, args) {
        return None;
    }
    (!crate::lower::sti_subclass_callbacks::claims(app, lc, call)).then_some(name)
}

/// `belongs_to :ticket, optional: true` under a model that has the same association: the reader and writer are the
/// model's, and so is its validation, which Rails keeps whatever the subclass says. Not one without `optional: true`,
/// which adds a check of its own, nor one whose class or key differs. An option left out is Rails' default for the
/// name, not the model's, so a model's own `class_name:`, key, scope or `counter_cache:` has to be the default too.
fn redeclares_optionally(base: &crate::dialect::Model, subclass: &crate::ident::ClassId, name: &str, args: &[Expr]) -> bool {
    use crate::dialect::Association;
    if name != "belongs_to" {
        return false;
    }
    let [assoc, options] = args else { return false };
    let (ExprNode::Lit { value: Literal::Sym { value: assoc } }, ExprNode::Hash { entries, .. }) = (&*assoc.node, &*options.node) else {
        return false;
    };
    let Some((target, foreign_key)) = base.associations().find_map(|a| match a {
        Association::BelongsTo { name, target, foreign_key, polymorphic: false, scope: None, primary_key: None, counter_cache: None, .. } if name == assoc => Some((target, foreign_key)),
        _ => None,
    }) else {
        return false;
    };
    let (mut optional, mut class_named, mut key_named) = (false, false, false);
    let same = entries.iter().all(|(key, value)| {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else { return false };
        match (key.as_str(), &*value.node) {
            ("optional", ExprNode::Lit { value: Literal::Bool { value } }) => {
                optional = *value;
                true
            }
            ("class_name", ExprNode::Lit { value: Literal::Str { value } }) => {
                class_named = true;
                value.trim_start_matches("::") == target.0.as_str()
            }
            ("foreign_key", ExprNode::Lit { value }) => {
                key_named = true;
                match value {
                    Literal::Str { value } => value.as_str() == foreign_key.as_str(),
                    Literal::Sym { value } => value == foreign_key,
                    _ => false,
                }
            }
            _ => false,
        }
    });
    let namespace = |id: &str| id.rsplit_once("::").map(|(outer, _)| outer.to_string());
    let derived = crate::naming::camelize(assoc.as_str());
    let class_kept = class_named
        || target.0.as_str() == derived
        || (namespace(base.name.0.as_str()) == namespace(subclass.0.as_str())
            && namespace(target.0.as_str()) == namespace(subclass.0.as_str())
            && target.0.as_str().rsplit("::").next() == Some(derived.as_str()));
    same && optional && class_kept && (key_named || foreign_key.as_str() == format!("{}_id", assoc.as_str()))
}

