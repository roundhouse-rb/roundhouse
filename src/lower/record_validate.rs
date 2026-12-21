//! `record.validate`: ActiveModel's alias of `valid?` (it clears the
//! errors, runs the `before_validation` callbacks and the validators, and
//! answers whether the record is valid). The runtime's own `validate` is
//! the hook a model's generated validators fill in, which runs the
//! validators alone, so a call written against a model's record reads
//! `valid?`, the method the runtime gives Rails' meaning.
//!
//! Only a call with an explicit receiver typed as one of the app's
//! models, and without the validation-context argument (which `valid?`
//! here does not take); a receiverless `validate` in a model's body is
//! the class macro or the hook itself.

use crate::app::App;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;

pub(crate) fn apply_record_validate_lowering(app: &mut App) {
    let models: crate::det::HashSet<crate::ident::ClassId> = app.models.iter().map(|m| m.name.clone()).collect();
    if models.is_empty() {
        return;
    }
    let mut rewrite = |body: &mut Expr| walk(body, &models);
    super::for_each_hook_body(app, &mut rewrite);
    super::for_each_test_body(app, &mut rewrite);
}

fn walk(e: &mut Expr, models: &crate::det::HashSet<crate::ident::ClassId>) {
    e.node.for_each_child_mut(&mut |child| walk(child, models));
    let mut renamed = false;
    if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &mut *e.node {
        if method.as_str() == "validate"
            && args.is_empty()
            && !matches!(&*recv.node, ExprNode::SelfRef)
            && matches!(&recv.ty, Some(crate::ty::Ty::Class { id, .. }) if models.contains(id))
        {
            *method = Symbol::from("valid?");
            renamed = true;
        }
    }
    // `valid?`'s answer, which analysis could not give `validate`.
    if renamed {
        e.ty = Some(crate::ty::Ty::Bool);
    }
}
