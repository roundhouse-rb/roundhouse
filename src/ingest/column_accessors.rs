//! A model's own accessor for one of its columns (`def title=(t)`,
//! `def body`) is the one Rails calls, and its `super` is the accessor
//! ActiveRecord generates in a module the class includes: here a call to
//! that generated accessor, which the model lowering keeps as
//! `_write_title_raw(value)` / `_read_title_raw` (its coercion and
//! normalization included, and not through a `[]=` the model may
//! define). Written before the lowerings: a bare `super` in a writer
//! passes the parameter's value at that point, and `lower::param_rebind`
//! renames a reassigned parameter's later reads, this one among them.
//!
//! An `attribute :mood, :string` no column backs has the same generated
//! pair, on a tableless `ActiveModel::Attributes` model too.
//!
//! `def stat = super || build_stat` over a `has_one` or a `belongs_to`: the
//! `super` is the association's own reader, kept the same way.

use crate::App;
use crate::dialect::{MethodDef, MethodReceiver, ModelBodyItem, Param};
use crate::expr::{Expr, ExprNode};
use crate::ident::{Symbol, VarId};
use crate::lower::model_to_library::markers::{attribute_api_decls, is_abstract_class, parent_accessor_attributes};

pub(super) fn rewrite_super(app: &mut App) {
    for model in &mut app.models {
        let table = app.schema.tables.get(&model.table.0);
        let mut columns: Vec<String> = table.iter().flat_map(|t| &t.columns).map(|c| c.name.as_str().to_string()).collect();
        // Not one whose accessors the parent defines (`PARENT_ACCESSORS`): its `super` is the parent's method. Nor an
        // abstract class's: Rails generates none there, and the `super` raises NoMethodError.
        let parents = parent_accessor_attributes(&model.body);
        columns.extend(
            attribute_api_decls(&model.body)
                .into_iter()
                .filter(|_| !is_abstract_class(model))
                .filter(|(name, _)| !parents.iter().any(|(parent, _, _)| parent == name))
                .map(|(name, _)| name.as_str().to_string()),
        );
        let readers = overridable_readers(model);
        for item in &mut model.body {
            let ModelBodyItem::Method { method, .. } = item else { continue };
            if method.receiver != MethodReceiver::Instance || method.name_span.is_synthetic() {
                continue;
            }
            let name = method.name.as_str();
            let (column, writer) = match name.strip_suffix('=') {
                Some(c) => (c, true),
                None => (name, false),
            };
            let association = !writer && readers.iter().any(|r| r.as_str() == name);
            if !(association || columns.iter().any(|c| c == column)) || method.params.len() != usize::from(writer) {
                continue;
            }
            let target = if writer { format!("_write_{column}_raw") } else { format!("_read_{column}_raw") };
            super_as_call(method, &target);
        }
    }
}

/// The associations whose reader a model's own method replaces: one record each, of a class the declaration names.
pub(crate) fn overridable_readers(model: &crate::dialect::Model) -> Vec<Symbol> {
    use crate::dialect::Association;
    model
        .associations()
        .filter(|a| matches!(a, Association::HasOne { .. } | Association::BelongsTo { polymorphic: false, .. }))
        .map(|a| a.name().clone())
        .collect()
}

/// Each `super` in the accessor `method` as a call to `target`: a writer's `super(x)` passes `x`, a reader's
/// `super()` nothing. A bare `super` passes the method's own parameters, a rest one splatted (`super(*values)`) and an
/// empty `**opts` as nothing, so it is rewritten only when they fit the accessor's (one for a writer, none for a
/// reader). Otherwise it stays as written: Rails raises ArgumentError for most such parameters, but a `...` forwards
/// what the accessor was called with, and is not carried. Whether any `super` was rewritten.
pub(super) fn super_as_call(method: &mut MethodDef, target: &str) -> bool {
    let writer = method.name.as_str().ends_with('=');
    let arity = usize::from(writer);
    let positional = method.params.iter().filter(|p| !p.rest && !kwrest(p)).count();
    let rest = method.params.iter().any(|p| p.rest && !kwrest(p));
    let fits = method.params.iter().all(|p| kwrest(p) || (!p.keyword && !p.forwarding && !p.from_keyword))
        && if rest { positional <= arity } else { positional == arity };
    let bare = fits.then_some(method.params.as_slice());
    rewrite(&mut method.body, target, writer, bare)
}

/// `**opts`, as ingest keeps it: flattened to a trailing `opts = {}`, or beside a `*rest` or keywords a keyword rest.
fn kwrest(p: &Param) -> bool {
    p.from_kwrest || (p.keyword && p.rest)
}

fn rewrite(e: &mut Expr, target: &str, writer: bool, bare: Option<&[Param]>) -> bool {
    let mut rewrote = false;
    e.node.for_each_child_mut(&mut |c| rewrote |= rewrite(c, target, writer, bare));
    let ExprNode::Super { args, .. } = &*e.node else { return rewrote };
    let span = e.span;
    let args = match (args, bare) {
        (Some(args), _) if args.len() == usize::from(writer) => args.clone(),
        (None, Some(params)) => params
            .iter()
            // A `**opts` an accessor is called with is empty: forwarded, it passes nothing.
            .filter(|p| !kwrest(p))
            .map(|p| {
                let var = Expr::new(span, ExprNode::Var { id: VarId(0), name: p.name.clone() });
                if p.rest { Expr::new(span, ExprNode::Splat { value: var }) } else { var }
            })
            .collect(),
        _ => return rewrote,
    };
    *e = Expr::new(span, ExprNode::Send { recv: None, method: Symbol::from(target), args, block: None, parenthesized: writer });
    true
}
