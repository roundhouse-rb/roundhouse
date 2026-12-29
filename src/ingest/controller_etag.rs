//! `etag { current_user&.id }` in a controller: each block's value goes into the ETag of `fresh_when` and `stale?`
//! (actionpack 8.1.4, `ConditionalGet::ClassMethods#etag`). A 304 that left one out would show one user another's page.
//! Rails keeps the blocks in a `class_attribute` a subclass adds to, so they become methods the runtime asks:
//!
//! ```ruby
//! def _etaggers(options)
//!   super + [__etagger_0]
//! end
//! ```

use crate::app::App;
use crate::dialect::ControllerBodyItem;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;

pub(super) fn expand(app: &mut App) {
    for controller in &mut app.controllers {
        let blocks: Vec<(Option<Symbol>, Expr)> = controller.body.iter().filter_map(etagger).map(|(param, body)| {
            let mut body = body.clone();
            super::after_initialize::next_to_return(&mut body);
            (param.cloned(), body)
        }).collect();
        if blocks.is_empty() {
            continue;
        }
        // Not the names alone of the class above: a private method of its own by that name would run in place of the parent's.
        let own = crate::naming::underscore(controller.name.0.as_str()).replace('/', "__");
        let mut src = String::new();
        for (i, (param, body)) in blocks.iter().enumerate() {
            let formal = param.as_ref().map(|p| format!("({})", p.as_str())).unwrap_or_default();
            src.push_str(&format!("  def __etagger_{own}_{i}{formal}\n{}\n  end\n\n", crate::emit::ruby::expr::emit_expr(body)));
        }
        let calls: Vec<String> =
            blocks.iter().enumerate().map(|(i, (param, _))| format!("__etagger_{own}_{i}{}", if param.is_some() { "(options)" } else { "" })).collect();
        src.push_str(&format!("  def _etaggers(options)\n    super(options) + [{}]\n  end\n", calls.join(", ")));
        if super::controller_macro_synth::append_private_actions(controller, "<etag>", &src) {
            controller.body.retain(|item| etagger(item).is_none());
        }
    }
    for item in app.controllers.iter().flat_map(|c| &c.body) {
        // Not a warning: without the block, one user's ETag answers another's request.
        if let ControllerBodyItem::Unknown { expr, .. } = item
            && matches!(&*expr.node, ExprNode::Send { recv: None, method, block: Some(_), .. } if method.as_str() == "etag")
        {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                expr.span,
                None,
                Symbol::from("etag"),
                "an `etag` block that cannot be written as a method",
            ));
        }
    }
}

fn etagger(item: &ControllerBodyItem) -> Option<(Option<&Symbol>, &Expr)> {
    let ControllerBodyItem::Unknown { expr, .. } = item else { return None };
    let ExprNode::Send { recv: None, method, args, block: Some(block), .. } = &*expr.node else { return None };
    if method.as_str() != "etag" || !args.is_empty() {
        return None;
    }
    match &*block.node {
        ExprNode::Lambda { params, extra_params, rest_param: None, block_param: None, body, .. } if params.len() <= 1 && extra_params.is_empty() => Some((params.first(), body)),
        _ => None,
    }
}
