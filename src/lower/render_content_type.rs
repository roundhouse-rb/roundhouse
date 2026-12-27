//! `render plain:`, `body:`, `json:` and `xml:` in an app whose code sets a content type.
//!
//! Rails gives the response the rendered format's type only where the action has set none, and the lowering names a
//! type at each of these calls. Here such a call asks the runtime (`rendered_content_type`) which one stands. An
//! app that never sets one keeps its literal types, and only the ruby family has the runtime method.

use crate::app::App;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;

pub(crate) fn app_sets_content_type(app: &App) -> bool {
    fn sets(expr: &Expr) -> bool {
        let here = match &*expr.node {
            ExprNode::Assign { target: LValue::Attr { name, .. }, .. } => name.as_str() == "content_type",
            // `format.csv { … }` sets the type its block's render finds.
            ExprNode::Send { recv: Some(_), method, block, .. } => {
                method.as_str() == "content_type="
                    || (block.is_some() && super::controller::body::arm_media_type(method.as_str()).is_some())
            }
            _ => false,
        };
        let mut found = here;
        expr.node.for_each_child(&mut |child| found = found || sets(child));
        found
    }
    let mut found = false;
    super::for_each_hook_body_ref(app, &mut |body| found = found || sets(body));
    found
}

pub(crate) fn rewrite_node(expr: &mut Expr) {
    let ExprNode::Send { recv: None, method, args, .. } = &mut *expr.node else { return };
    if method.as_str() != "render" || args.len() != 1 {
        return;
    }
    let span = args[0].span;
    let ExprNode::Hash { entries, kwargs: true } = &mut *args[0].node else { return };
    let given = |name: &str| {
        entries.iter().find_map(|(k, v)| {
            matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name).then_some(v)
        })
    };
    // Not `callback:`, which keeps a type of its own.
    if ["content_type", "callback", "partial"].iter().any(|key| given(key).is_some()) {
        return;
    }
    let html = given("html").is_some_and(|v| !matches!(&*v.node, ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } }));
    // Not named here for a value beside another mode: the runtime sees whether it is nil.
    if html && ["json", "plain"].iter().any(|key| given(key).is_some())
        && given("html").is_some_and(|v| !matches!(&*v.node, ExprNode::Lit { .. } | ExprNode::StringInterp { .. }))
    {
        return;
    }
    let default = if html {
        // Rails sends `html:`'s type over the action's.
        "text/html"
    } else if given("json").is_some() {
        super::controller_to_library::rewrites::JSON_RESPONSE_TYPE
    } else if given("xml").is_some() {
        "application/xml"
    } else if given("body").is_some() || given("plain").is_some() {
        "text/plain"
    } else {
        return;
    };
    let text = |value: &str| {
        let mut lit = Expr::new(span, ExprNode::Lit { value: Literal::Str { value: value.to_string() } });
        lit.ty = Some(crate::ty::Ty::Str);
        lit
    };
    let standing = if html {
        text(default)
    } else {
        let mut asked = Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from("rendered_content_type"),
                args: vec![text(default)],
                block: None,
                parenthesized: true,
            },
        );
        asked.ty = Some(crate::ty::Ty::Str);
        asked
    };
    entries.push((
        Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from("content_type") } }),
        standing,
    ));
}
