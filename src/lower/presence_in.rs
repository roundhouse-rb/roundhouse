//! ActiveSupport `Object#presence_in` grounding: `value.presence_in(list)`
//! → `ActiveSupport.presence_in(value, list)`.
//!
//! Rails defines it on Object as `in?(another) ? self : nil` — the
//! allow-list spelling for a value that came off the wire. campfire's
//! `Accounts::UsersController` writes the whole role check with it:
//!
//! ```ruby
//! { role: params.require(:user)[:role].presence_in(%w[ member administrator ]) || "member" }
//! ```
//!
//! Like `parameterize`, the original is a core_ext reopen only the
//! CRuby overlay could host, so every other target had an unresolved
//! call. `ActiveSupport` is the home its `presence` sibling already
//! uses, and one shared `runtime/ruby` body prices all thirteen targets.
//!
//! Receiver-shape only, no type gate: `presence_in` is declared on
//! Object, so there is no receiver type that would make the site mean
//! something else — unlike `parameterize`, which shares its name with
//! nothing but is still stamped `Str` to stay inside what the
//! `Inflector` body can answer.
//!
//! The list a locale check passes, `I18n.config.available_locales_set`,
//! is the gem's Set of each available locale as a String and as a
//! Symbol, so the pair becomes `I18n.available_presence(value)`, which
//! answers either spelling.

use super::fused::walk_postorder;
use crate::app::App;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::ty::Ty;

pub fn apply_presence_in_grounding(app: &mut App) {
    super::for_each_hook_body(app, &mut |body| walk_postorder(body, &mut rewrite_node));
    for view in &mut app.views {
        walk_postorder(&mut view.body, &mut rewrite_node);
    }
    rewrite_test_roots(app);
}

/// Every root of a test, as the hook walk reaches every root of an app
/// class: a constant and a helper's default too, which
/// `for_each_test_body` leaves out.
pub(crate) fn rewrite_test_roots(app: &mut App) {
    for tm in &mut app.test_modules {
        super::for_each_test_module_body(tm, &mut |body| walk_postorder(body, &mut rewrite_test_node));
    }
}

/// The lists `value.presence_in(list)` is grounded over, which the
/// analyzer does not refuse: an `Array[String]`
/// (`ActiveSupport.presence_in`), an `Array[Symbol]`
/// (`ActiveSupport.symbol_presence_in`), and the available-locales set
/// (`I18n.available_presence`). Under a receiver only: [`rewrite_node`]
/// has no value to move into the call without one.
pub(crate) fn grounded_list(list: &Expr) -> bool {
    matches!(&list.ty, Some(Ty::Array { elem }) if matches!(**elem, Ty::Str | Ty::Sym)) || is_available_locales_set(list)
}

/// `I18n.config.available_locales_set`: the gem's Set of each available
/// locale as a String and as a Symbol. Read only as `presence_in`'s list,
/// which `I18n.available_presence` answers whole; the Set itself has no
/// runtime.
pub(crate) fn is_available_locales_set(expr: &Expr) -> bool {
    available_locales_owner(expr).is_some()
}

/// The set's `I18n` path as written: a rooted
/// `::I18n.config.available_locales_set` answers `["", "I18n"]`, so its
/// rewrite is `::I18n.available_presence(value)`, still the top-level
/// module where a closer `I18n` would shadow a bare one.
fn available_locales_owner(expr: &Expr) -> Option<&[Symbol]> {
    let ExprNode::Send { recv: Some(config), method, args, block: None, .. } = &*expr.node else { return None };
    let ExprNode::Send { recv: Some(i18n), method: reader, args: reader_args, block: None, .. } = &*config.node else { return None };
    let ExprNode::Const { path } = &*i18n.node else { return None };
    (method.as_str() == "available_locales_set"
        && args.is_empty()
        && reader.as_str() == "config"
        && reader_args.is_empty()
        && path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["I18n"]))
    .then_some(path.as_slice())
}

/// [`rewrite_node`] for a test's roots. A test's own diagnostics are not
/// reported (`analyze::diagnostics::unresolved_test_constants` is the
/// narrow exception), so nothing refuses a list there the runtime cannot
/// answer: `2.presence_in([1, 2])` rewritten would answer nil where Rails
/// answers 2. Only a [`grounded_list`] is rewritten; any other stays the
/// raw call, which fails when it runs instead.
fn rewrite_test_node(expr: &mut Expr) {
    if let ExprNode::Send { recv: Some(_), method, args, .. } = &*expr.node
        && method.as_str() == "presence_in"
        && let [list] = args.as_slice()
        && grounded_list(list)
    {
        rewrite_node(expr);
    }
}

pub(crate) fn rewrite_node(expr: &mut Expr) {
    let span = expr.span;
    if let ExprNode::Send { recv, method, args, block, parenthesized } = &mut *expr.node {
        if method.as_str() == "presence_in"
            && args.len() == 1
            && block.is_none()
            && recv.is_some()
        {
            let receiver = recv.take().unwrap();
            let owner = if let Some(i18n) = available_locales_owner(&args[0]).map(|path| path.to_vec()) {
                // Not the String table's either: the Set holds `:en` beside "en".
                *method = Symbol::from("available_presence");
                args[0] = receiver;
                i18n
            } else {
                // Not the String table's: its `is_a?(String)` would answer nil for every Symbol.
                if matches!(&args[0].ty, Some(Ty::Array { elem }) if **elem == Ty::Sym) {
                    *method = Symbol::from("symbol_presence_in");
                }
                args.insert(0, receiver);
                vec![Symbol::from("ActiveSupport")]
            };
            *recv = Some(Expr::new(span, ExprNode::Const { path: owner }));
            *parenthesized = true;
        }
    }
}
