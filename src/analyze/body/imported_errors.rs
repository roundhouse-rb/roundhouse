//! `object.errors.each { |error| errors.import(error) }` where nothing
//! types `object`.
//!
//! A form object collects the errors of the records it holds, and it holds
//! them in `attr_accessor`s, which any caller may write: the reader is
//! rightly untyped, and so are the `errors` read off it and the block's
//! `error`. The block says what they are all the same. Rails'
//! `ActiveModel::Errors#import` takes an `ActiveModel::Error`, so the
//! collection that yields one to it is an `ActiveModel::Errors`.

use super::{BodyTyper, Ctx};
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

const ERRORS: &str = "ActiveModel::Errors";

impl BodyTyper<'_> {
    /// The `ActiveModel::Errors` an untyped `<object>.errors` is shown to be
    /// by the block `method` hands its elements to.
    pub(super) fn imported_errors_ty(
        &self,
        reader: &Expr,
        reader_ty: Option<&Ty>,
        method: &Symbol,
        block: Option<&Expr>,
        ctx: &Ctx,
    ) -> Option<Ty> {
        if !matches!(reader_ty, Some(Ty::Untyped | Ty::Var { .. }))
            || !crate::lower::errors_index::ERROR_ITERATORS.contains(&method.as_str())
            || !matches!(&*reader.node, ExprNode::Send { recv: Some(_), method, args, block: None, .. }
                if method.as_str() == "errors" && args.is_empty())
        {
            return None;
        }
        let ExprNode::Lambda { params, body, .. } = &*block?.node else { return None };
        let [error] = params.as_slice() else { return None };
        if !self.imports(body, error, ctx) || self.another_errors_reader() {
            return None;
        }
        Some(Ty::Class { id: ClassId(Symbol::from(ERRORS)), args: vec![].into() })
    }

    /// Does `body` always hand the block parameter `error` to an `ActiveModel::Errors`' `import`?
    ///
    /// Only a statement the block reaches on every pass is evidence: an
    /// import under an `if`, a `case` or a nested block may never run, and
    /// an element the block skips need not be an `ActiveModel::Error`. Nor
    /// is one after the name is rebound, or after a statement that may leave
    /// the block, as what it imports is then another value.
    fn imports(&self, body: &Expr, error: &Symbol, ctx: &Ctx) -> bool {
        let statements = match &*body.node {
            ExprNode::Seq { exprs } => exprs.as_slice(),
            _ => std::slice::from_ref(body),
        };
        for statement in statements {
            if let ExprNode::Send { recv: Some(into), method, args, block: None, .. } = &*statement.node
                && method.as_str() == "import"
                && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Var { name, .. }) if name == error)
                && matches!(self.analyze_receiver(&mut into.clone(), ctx), Ty::Class { id, .. } if id.0.as_str() == ERRORS)
            {
                return true;
            }
            if rebinds(statement, error) || may_leave(statement) {
                return false;
            }
        }
        false
    }

    /// Does a class define an `errors` of its own that may be an
    /// `ActiveModel::Errors` (`def errors; record.errors; end`)? The untyped
    /// object may be one of its instances, and only the `errors` Rails
    /// supplies comes with the `error_details` an iteration is lowered to.
    fn another_errors_reader(&self) -> bool {
        let errors = Symbol::from("errors");
        self.classes().values().any(|info| {
            let ty = info.instance_methods.get(&errors);
            // One that calls `super` answers what its superclass does: the framework's, whose `error_details` an
            // iteration is lowered to.
            let own = (info.source_instance_methods.contains(&errors) && !info.delegating_instance_methods.contains(&errors))
                || (info.gem_boundary && ty.is_some());
            let ty = match ty {
                Some(Ty::Fn(f)) => Some(&*f.ret),
                ty => ty,
            };
            own && !ty.is_some_and(yields_no_error)
        })
    }
}

/// Can nothing `errors` of this type yields be an `ActiveModel::Error`? An
/// Array of errors (`record.errors.objects`), or of elements nothing types,
/// may hand another object's on.
fn yields_no_error(ty: &Ty) -> bool {
    match ty {
        Ty::Array { elem } => {
            matches!(&**elem, Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil | Ty::Array { .. } | Ty::Hash { .. })
        }
        _ => matches!(ty, Ty::Hash { .. } | Ty::Str),
    }
}

/// Does `expr` write the local `name`, or bind it anew (a block parameter, a `let`)?
fn rebinds(expr: &Expr, name: &Symbol) -> bool {
    let writes = |target: &LValue| matches!(target, LValue::Var { name: written, .. } if written == name);
    let here = match &*expr.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => writes(target),
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(writes),
        ExprNode::Lambda { params, .. } => params.contains(name),
        ExprNode::Let { name: bound, .. } => bound == name,
        _ => false,
    };
    let mut found = here;
    expr.node.for_each_child(&mut |child| found = found || rebinds(child, name));
    found
}

/// Can `expr` end the block's pass early? A `next` or `break` in a block or loop nested in it ends that one's.
fn may_leave(expr: &Expr) -> bool {
    leaves(expr, false)
}

fn leaves(expr: &Expr, nested: bool) -> bool {
    let here = match &*expr.node {
        ExprNode::Return { .. } | ExprNode::Raise { .. } => true,
        ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Retry | ExprNode::Redo => !nested,
        _ => false,
    };
    let owns = matches!(&*expr.node, ExprNode::Lambda { .. } | ExprNode::While { .. });
    let mut found = here;
    expr.node.for_each_child(&mut |child| found = found || leaves(child, nested || owns));
    found
}
