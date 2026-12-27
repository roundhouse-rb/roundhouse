//! ActiveSupport's core_ext reopens, grounded to a runtime function
//! instead of a reopen.
//!
//! Rails ships `index_by`, `index_with`, `many?`, `to_sentence` and `sole` on
//! `Enumerable`/`Array`, and `squish` and `truncate` on `String`, by reopening the
//! builtin — which is a shape
//! only the CRuby overlay can host: the transpiled runtimes cannot
//! reopen a builtin, and spinel AOT cannot dispatch a user-defined
//! method on one. The runtime already answers `index_by` on
//! `ActiveRecord::Relation` (relation.rb), and the twin for everything
//! else is one module function taking the collection as an argument —
//! the same rule `active_support_ext.rb` states for `blank?`: the
//! receiver is evaluated exactly once, so a receiver with effects
//! grounds too, and no `respond_to?` is needed.
//!
//! campfire builds `Sound::INDEX = BUILTIN.index_by(&:name)` in a CLASS
//! BODY, so an ungrounded call is not a late NoMethodError on some
//! route — it fires while `app/models.rb` is being required and the
//! tree does not boot.
//!
//! WHAT IT DOES NOT REWRITE: a receiver the analyzer typed as a
//! Relation. That one has a real method with a real RBS signature, and
//! routing it through the module function would trade a typed call for
//! an untyped one to fix nothing.

use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::ty::Ty;

/// The same grounding over one TYPED body, for
/// `test_module_to_library` to run once a test's body has types — a
/// `<<~HTML.squish` in a test is a String only after that pass, and
/// this module's own walk runs before it. Sibling of
/// `array_ordinal::rewrite_body`, called from the same place.
/// Returns whether any site was rewritten so the caller can skip a
/// follow-up type.
pub(crate) fn sentence_defaults_from_i18n(i18n: &crate::i18n::Catalog) -> [String; 3] {
    [
        i18n.lookup("support.array.words_connector").unwrap_or(SENTENCE_DEFAULTS[0]).to_string(),
        i18n.lookup("support.array.two_words_connector").unwrap_or(SENTENCE_DEFAULTS[1]).to_string(),
        i18n.lookup("support.array.last_word_connector").unwrap_or(SENTENCE_DEFAULTS[2]).to_string(),
    ]
}

pub(crate) fn rewrite_body(expr: &mut Expr) -> bool {
    rewrite_body_opts(expr, false)
}

pub(crate) fn rewrite_body_opts(expr: &mut Expr, skip_string_access: bool) -> bool {
    let defaults = SENTENCE_DEFAULTS.map(String::from);
    rewrite_body_with_sentence(expr, skip_string_access, &defaults)
}

pub(crate) fn rewrite_body_with_sentence(
    expr: &mut Expr,
    skip_string_access: bool,
    sentence_defaults: &[String; 3],
) -> bool {
    let mut changed = false;
    expr.node.for_each_child_mut(&mut |c| {
        if rewrite_body_with_sentence(c, skip_string_access, sentence_defaults) {
            changed = true;
        }
    });
    rewrite_node_with_sentence(expr, skip_string_access, sentence_defaults) || changed
}

pub(crate) fn rewrite_squish_body(expr: &mut Expr) -> bool {
    let mut changed = false;
    expr.node.for_each_child_mut(&mut |child| {
        changed |= rewrite_squish_body(child);
    });
    if matches!(&*expr.node, ExprNode::Send { method, .. } if method.as_str() == "squish") {
        changed |= rewrite_node(expr);
    }
    changed
}

#[cfg(test)]
fn rewrite(expr: &mut Expr) {
    let _ = rewrite_body(expr);
}

pub(crate) fn rewrite_node(expr: &mut Expr) -> bool {
    rewrite_node_opts(expr, false)
}

pub(crate) fn rewrite_node_opts(expr: &mut Expr, skip_string_access: bool) -> bool {
    let defaults = SENTENCE_DEFAULTS.map(String::from);
    rewrite_node_with_sentence(expr, skip_string_access, &defaults)
}

pub(crate) fn rewrite_node_with_sentence(
    expr: &mut Expr,
    skip_string_access: bool,
    sentence_defaults: &[String; 3],
) -> bool {
    if super::core_ext_calls::rewrite_node(expr) {
        return true;
    }
    let span = expr.span;
    // AS `String#first` / `String#last`, before the counted-terminal arm
    // below, which answers every other `first(n)` / `last(n)` receiver.
    // On CRuby/JRuby (`skip_string_access`), the overlay reopens `String#first`
    // and `String#last` directly, so leaving `.first` / `.last` as Ruby dispatch
    // avoids mis-rewriting dynamic/JSON Array values whose inferred type fell
    // back to String.
    if !skip_string_access {
        let string_access = matches!(&*expr.node,
            ExprNode::Send { method, block: None, .. } if matches!(method.as_str(), "first" | "last"));
        if string_access && ground_string_access(expr) {
            return true;
        }
    }
    let ExprNode::Send { recv, method, args, block, parenthesized } = &mut *expr.node else {
        return false;
    };
    // `first(n)` / `last(n)` on the same Relation-or-Array union `many?`
    // meets below: campfire's direct-room sidebar goes on to
    // `members.first(4)` for a room of three or more. A proven Relation
    // is renamed to `first_n` by the scope-chain pass, a plain Array
    // already means it; the union is neither, and the Relation half's
    // `first` takes no count (ArgumentError, every sidebar render for a
    // member of a group direct room). Both halves answer `to_a`, and
    // on the Array that follows `first(n)` means what Ruby means.
    if crate::catalog::counted_relation_terminal(method.as_str(), args.len(), block.is_some()).is_some() {
        if let Some(array_ty) = recv.as_ref().and_then(|r| relation_or_array_half(r.ty.as_ref())) {
            let receiver = recv.take().expect("checked above");
            let mut to_a = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(receiver),
                    method: Symbol::from("to_a"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            );
            to_a.ty = Some(array_ty);
            *recv = Some(to_a);
            return true;
        }
        return false;
    }
    // `many?` accepts either form: its block counts matching elements,
    // while its bare form counts all elements. Keep the block attached
    // when grounding it to the shared runtime helper.
    if method.as_str() == "wrap" {
        return ground_array_wrap(expr);
    }
    // Rails' Array#excluding and its #without alias share this helper.
    // Keep Relation calls on ActiveRecord::Relation's typed methods, and
    // leave unions, variables, and computed receivers alone. Some dynamic
    // Rails scopes are inferred as Arrays even though they return Relations;
    // only an Array literal proves the runtime receiver is actually an Array.
    if matches!(method.as_str(), "excluding" | "without") && block.is_none() {
        let Some(receiver) = recv.as_ref() else { return false };
        if !matches!(receiver.ty.as_ref(), Some(Ty::Array { .. })) {
            return false;
        }
        if !matches!(&*receiver.node, ExprNode::Array { .. }) {
            return false;
        }
        let receiver = recv.take().expect("checked above");
        *recv = Some(Expr::new(
            span,
            ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] },
        ));
        args.insert(0, receiver);
        *method = Symbol::from("excluding");
        *parenthesized = true;
        return true;
    }
    // ActiveSupport's `Array#extract_options!`: the receiver loses its trailing Hash in place, which the helper does to the same Array.
    if method.as_str() == "extract_options!" && args.is_empty() && block.is_none() {
        let Some(receiver) = recv.as_ref() else { return false };
        if !matches!(receiver.ty.as_ref(), Some(Ty::Array { .. })) {
            return false;
        }
        let receiver = recv.take().expect("checked above");
        *recv = Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] }));
        args.insert(0, receiver);
        *parenthesized = true;
        return true;
    }
    // ActiveSupport's `Hash#assert_valid_keys(*keys)`: the keys as one list.
    if method.as_str() == "assert_valid_keys" && block.is_none() && args.iter().all(|a| !matches!(&*a.node, ExprNode::Splat { .. })) {
        let Some(receiver) = recv.as_ref() else { return false };
        if !matches!(receiver.ty.as_ref(), Some(Ty::Hash { .. })) {
            return false;
        }
        let receiver = recv.take().expect("checked above");
        let keys = Expr::new(span, ExprNode::Array { elements: std::mem::take(args), style: Default::default() });
        *recv = Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] }));
        *args = vec![receiver, keys];
        *parenthesized = true;
        return true;
    }
    if method.as_str() == "pluck" && block.is_none() {
        if ground_indexed_pluck(expr) {
            return true;
        }
        return ground_untyped_pluck(expr);
    }
    if method.as_str() == "index_with" {
        return ground_index_with(expr);
    }
    if method.as_str() == "truncate" && block.is_none() {
        return ground_string_truncate(expr);
    }
    if method.as_str() == "truncate_words" && block.is_none() {
        return ground_string_truncate_words(expr, None);
    }
    if method.as_str() == "truncate_bytes" && block.is_none() {
        return ground_string_truncate_words(expr, Some("\u{2026}"));
    }
    let wants_block = match method.as_str() {
        "index_by" => true,
        "many?" => block.is_some(),
        "to_sentence" | "sole" | "squish" | "squish!" => false,
        _ => return false,
    };
    // On CRuby/JRuby (`skip_string_access`), `Array#to_sentence` is reopened
    // natively in the overlay with full runtime `I18n.locale` / `locale:`
    // support, so leaving `to_sentence` on native Ruby dispatch preserves
    // dynamic locale changes while strict targets get the app's configured
    // `support.array.*` defaults baked in below.
    if skip_string_access && method.as_str() == "to_sentence" {
        return false;
    }
    // `to_sentence` takes Rails' three connector options; the module
    // function takes them positionally, so a keyword Hash of those keys
    // (and no others) becomes the three arguments, defaults filled in.
    // The module function takes all three, so a bare call passes the
    // defaults: one signature, every target.
    let connectors = match (method.as_str(), args.len()) {
        ("to_sentence", 0) => Some(sentence_defaults.clone()),
        ("to_sentence", 1) => {
            let Some(c) = sentence_connectors(&args[0], sentence_defaults) else { return false };
            Some(c)
        }
        _ => None,
    };
    if (connectors.is_none() && !args.is_empty()) || block.is_some() != wants_block {
        return false;
    }
    let Some(receiver) = recv.as_ref() else { return false };
    // A Relation-or-Array receiver — campfire's direct-room sidebar,
    // `members = room.users.without(user).presence || [user]`, then
    // `members.many?`. Neither grounding fits: the Relation half has a
    // real `many?` but the Array half has none on spinel (a poly
    // dispatch that 500'd every sidebar on the deployed binary), and the
    // module function takes only an Array. Both halves answer `size`,
    // which is what `many?` without a block asks, so the call becomes
    // `size > 1`. On the Relation half that loads the rows rather than
    // counting them — the rows the partial iterates next anyway.
    //
    // A plain Array takes the same `size > 1`. An association read the
    // analyzer types `Array[Model]` is a Relation on spinel at run time
    // (campfire's direct-room settings, `@room.users.many?`), and since
    // spinel 269b6abe seeds the module function's `Array[Object]`
    // parameter it refuses that Relation; `size` is answered by both.
    if method.as_str() == "many?"
        && block.is_none()
        && (is_relation_or_array_union(receiver.ty.as_ref())
            || is_relation(receiver.ty.as_ref())
            || matches!(receiver.ty.as_ref(), Some(Ty::Array { .. })))
    {
        let receiver = recv.take().expect("checked above");
        let mut size = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(receiver),
                method: Symbol::from("size"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        size.ty = Some(Ty::Int);
        let mut one = Expr::new(
            span,
            ExprNode::Lit { value: crate::expr::Literal::Int { value: 1 } },
        );
        one.ty = Some(Ty::Int);
        *expr.node = ExprNode::Send {
            recv: Some(size),
            method: Symbol::from(">"),
            args: vec![one],
            block: None,
            parenthesized: false,
        };
        expr.ty = Some(Ty::Bool);
        return true;
    }
    if is_relation(receiver.ty.as_ref()) {
        return false;
    }
    // `Model.sole` is `ActiveRecord::FinderMethods#sole` on the model class
    // (`runtime/ruby/active_record/connection.rb`), not `Enumerable#sole` over
    // a list. Rewriting a class constant receiver to `ActiveSupport.sole(Model)`
    // crashes with `undefined method 'length' for class Model`.
    if method.as_str() == "sole"
        && (matches!(&*receiver.node, ExprNode::Const { .. })
            || matches!(receiver.ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "Class"))
    {
        return false;
    }
    // `many?` names an `Array` parameter, so only an Array receiver
    // goes. `index_by` keeps the wider gate it has always had (its
    // parameter is untyped, and an untyped receiver is the case the
    // header explains). A Hash or String receiver here stays visible
    // rather than becoming a call whose argument does not fit.
    if matches!(method.as_str(), "many?" | "to_sentence")
        && !matches!(receiver.ty.as_ref(), Some(Ty::Array { .. }))
        && !(method.as_str() == "to_sentence" && is_block_map(receiver))
    {
        return false;
    }
    // `squish` names a `String` parameter, so only a String receiver
    // goes — and it is the only one of these whose name a model could
    // plausibly define itself, which is the second reason to gate on
    // the analyzer's answer rather than on the spelling.
    if matches!(method.as_str(), "squish" | "squish!")
        && !matches!(receiver.ty.as_ref(), Some(Ty::Str))
    {
        return false;
    }
    let receiver = recv.take().expect("checked above");
    *recv = Some(Expr::new(
        span,
        ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] },
    ));
    args.clear();
    args.push(receiver);
    if let Some(connectors) = connectors {
        args.extend(connectors.into_iter().map(|value| {
            let mut lit = Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Str { value } });
            lit.ty = Some(Ty::Str);
            lit
        }));
    }
    *parenthesized = true;
    if method.as_str() == "squish!" {
        expr.ty = Some(Ty::Str);
    }
    true
}

/// `list.index_with(v|{…}|&blk)` → `to_h` with a `[key, value]` block, so the
/// Hash is typed at the call site. Value form binds once (`__index_with_value =
/// v`) so every key shares the object Rails evaluates before iteration.
/// Array / Relation / Tuple only: a Hash (or gradual receiver that may be one)
/// yields pairs to `index_with` but keys alone to `to_h`. A gradual receiver's
/// block form goes to the runtime's `ActiveSupport.index_with` instead.
fn ground_index_with(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv, method, args, block, .. } = &*expr.node else { return false };
    if method.as_str() != "index_with" { return false; }
    let Some(receiver) = recv.as_ref() else { return false };
    if !matches!(receiver.ty.as_ref(), Some(Ty::Array { .. } | Ty::Relation { .. } | Ty::Tuple { .. })) {
        return ground_untyped_index_with(expr);
    }
    // Rename like pluck when a source Var is named `__index_with_key`.
    let key_for = |e: &Expr| match &*e.node {
        ExprNode::Var { name, .. } if name.as_str() == "__index_with_key" => Symbol::from("__index_with_elem"),
        _ => Symbol::from("__index_with_key"),
    };
    let key_read = |key: &Symbol| Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: key.clone() });
    let pair = |k: Expr, v: Expr| {
        Expr::new(span, ExprNode::Array { elements: vec![k, v], style: Default::default() })
    };
    let lambda = |params: Vec<Symbol>, block_locals: Vec<Symbol>, body: Expr, style: crate::expr::BlockStyle| {
        Expr::new(span, ExprNode::Lambda {
            params, rest_param: None, extra_params: Vec::new(), block_param: None, block_locals, body, block_style: style,
        })
    };
    let (new_block, bind) = match (args.as_slice(), block.as_ref().map(|b| &*b.node)) {
        ([v], None) => {
            let key = key_for(v);
            let bound = bind_once_as(span, v, "__index_with_value", false);
            (lambda(vec![key.clone()], Vec::new(), pair(key_read(&key), bound.read), Default::default()), Some(bound.assign))
        }
        // A block that ignores the element (`RULES.keys.index_with { nil }`) still gets one to key by.
        ([], Some(ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, block_locals, body, block_style }))
            if params.len() <= 1 && extra_params.is_empty() =>
        {
            let fresh = || super::each_with_index::unused_local("__index_with_key", |name| super::uses_name(body, name));
            let param = params.first().cloned().unwrap_or_else(fresh);
            let mut body = body.clone();
            // When the source block used Ruby's implicit `_1` parameter, adding
            // an explicit ordinary parameter (`|__index_with_key|`) is a syntax
            // error in Ruby 3.4+/4.0 unless free `_1` reads are rewritten to
            // that parameter. Genuine Ruby 3.4 implicit `it` blocks already
            // carry `params == ["it"]` from ingest, so leaving `it` untouched
            // here preserves ordinary captured locals named `it`.
            if params.is_empty() {
                fn replace_implicit_param(e: &mut Expr, param: &Symbol) {
                    match &mut *e.node {
                        ExprNode::Var { name, .. } if name.as_str() == "_1" => {
                            *name = param.clone();
                        }
                        ExprNode::Lambda { .. } => {}
                        _ => e.node.for_each_child_mut(&mut |c| replace_implicit_param(c, param)),
                    }
                }
                replace_implicit_param(&mut body, &param);
            }
            tail_next_as_value(&mut body);
            // Not always a saved copy: only a `next` reads the parameter after the body has run.
            let key = if has_own_next(&body) && rebinds(&body, param.as_str()) { fresh() } else { param.clone() };
            next_as_pair(&mut body, &key_read(&key));
            let mut block_body = pair(key_read(&key), body);
            let mut block_locals = block_locals.clone();
            if key != param {
                let save = Expr::new(span, ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: key.clone() },
                    value: key_read(&param),
                });
                block_body = Expr::new(span, ExprNode::Seq { exprs: vec![save, block_body] });
                block_locals.push(key);
            }
            (lambda(vec![param], block_locals, block_body, *block_style), None)
        }
        ([], Some(ExprNode::Var { .. })) => {
            let blk = block.as_ref().expect("matched Some");
            let key = key_for(blk);
            let call = Expr::new(span, ExprNode::Send {
                recv: Some(blk.clone()), method: Symbol::from("call"),
                args: vec![key_read(&key)], block: None, parenthesized: true,
            });
            (lambda(vec![key.clone()], Vec::new(), pair(key_read(&key), call), Default::default()), None)
        }
        _ => return false,
    };
    let mut to_h = Expr::new(span, ExprNode::Send {
        recv: Some(receiver.clone()), method: Symbol::from("to_h"),
        args: Vec::new(), block: Some(new_block), parenthesized: false,
    });
    to_h.ty = expr.ty.clone();
    *expr = match bind {
        Some(assign) => {
            let ty = to_h.ty.clone();
            let mut seq = Expr::new(span, ExprNode::Seq { exprs: vec![assign, to_h] });
            seq.ty = ty;
            seq
        }
        None => to_h,
    };
    true
}

/// `list.index_with { |x| … }` on a receiver the analyzer could not type →
/// `ActiveSupport.index_with(list) { |x| … }`, as `ground_untyped_pluck` grounds `pluck`.
fn ground_untyped_index_with(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv, args, block, parenthesized, .. } = &mut *expr.node else { return false };
    let Some(receiver) = recv.as_ref() else { return false };
    if !args.is_empty() || block.is_none() || !matches!(receiver.ty.as_ref(), None | Some(Ty::Untyped | Ty::Var { .. })) {
        return false;
    }
    let receiver = recv.take().expect("checked above");
    *recv = Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] }));
    args.insert(0, receiver);
    *parenthesized = true;
    true
}

/// Whether `expr` binds `name` anywhere in it: an assignment, a parameter, or a
/// pattern or rescue binding.
fn rebinds(expr: &Expr, name: &str) -> bool {
    let mut bound = Vec::new();
    crate::analyze::rebound_names(expr, &mut bound);
    let mut found = bound.iter().any(|n| n.as_str() == name);
    expr.node.for_each_child(&mut |c| found |= rebinds(c, name));
    found
}

/// A `next v` the body ends with, also at the end of an `if` or `case`
/// branch, becomes `v`, and a bare one `nil`. The block answers the same, and
/// a `next` there would make `[key, body]` a void value, which Ruby does not parse.
fn tail_next_as_value(e: &mut Expr) {
    let span = e.span;
    match &mut *e.node {
        ExprNode::Next { value } => {
            let v = value
                .take()
                .unwrap_or_else(|| Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Nil }));
            *e = v;
        }
        ExprNode::Seq { exprs } => {
            if let Some(last) = exprs.last_mut() {
                tail_next_as_value(last);
            }
        }
        ExprNode::If { then_branch, else_branch, .. } => {
            tail_next_as_value(then_branch);
            tail_next_as_value(else_branch);
        }
        ExprNode::Case { arms, .. } => arms.iter_mut().for_each(|arm| tail_next_as_value(&mut arm.body)),
        ExprNode::CaseMatch { arms, else_body, .. } => {
            arms.iter_mut().for_each(|arm| tail_next_as_value(&mut arm.body));
            if let Some(body) = else_body {
                tail_next_as_value(body);
            }
        }
        _ => {}
    }
}

/// Whether the block's own body has a `next`, as `next_as_pair` finds them.
fn has_own_next(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lambda { .. } | ExprNode::While { .. } => false,
        ExprNode::Next { .. } => true,
        _ => {
            let mut found = false;
            e.node.for_each_child(&mut |c| found |= has_own_next(c));
            found
        }
    }
}

/// `next v` → `next [key, v]` in the block's own body, outside any block or
/// loop nested in it: the body now runs inside `to_h`'s block, which takes a
/// pair. A bare `next` yields `[key, nil]`. A `next` inside `v` is rewritten too.
fn next_as_pair(e: &mut Expr, key: &Expr) {
    let span = e.span;
    match &mut *e.node {
        ExprNode::Lambda { .. } | ExprNode::While { .. } => return,
        ExprNode::Next { value } => {
            let mut v = value
                .take()
                .unwrap_or_else(|| Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Nil }));
            next_as_pair(&mut v, key);
            *value = Some(Expr::new(span, ExprNode::Array { elements: vec![key.clone(), v], style: Default::default() }));
            return;
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| next_as_pair(c, key));
}

/// Not a reader call per key, as `lower::assoc_pluck` writes for records:
/// a Hash answers a key only through `[]`, which is what ActiveSupport's
/// `pluck` sends to every element.
fn ground_indexed_pluck(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*expr.node else {
        return false;
    };
    let Some(Ty::Array { elem }) = &recv.ty else { return false };
    if crate::analyze::indexed_pluck(method, elem, args).is_none() {
        return false;
    }
    // Not always `__pluck`: a key local of that name would read the block's element instead.
    let var = match &*args[0].node {
        ExprNode::Var { name, .. } if name.as_str() == "__pluck" => Symbol::from("__pluck_element"),
        _ => Symbol::from("__pluck"),
    };
    let mut element = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: var.clone() });
    element.ty = Some((**elem).clone());
    let mut value = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(element),
            method: Symbol::from("[]"),
            args: args.clone(),
            block: None,
            parenthesized: false,
        },
    );
    value.ty = match &expr.ty {
        Some(Ty::Array { elem }) => Some((**elem).clone()),
        _ => None,
    };
    let block = Expr::new(
        span,
        ExprNode::Lambda {
            extra_params: Vec::new(),
            params: vec![var],
            rest_param: None,
            block_param: None,
            block_locals: Vec::new(),
            body: value,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let recv = recv.clone();
    let ty = expr.ty.clone();
    *expr = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from("map"),
            args: vec![],
            block: Some(block),
            parenthesized: false,
        },
    );
    expr.ty = ty;
    true
}

/// `value.pluck(:term)` on a receiver with no type → `ActiveSupport.pluck(value, :term)`.
fn ground_untyped_pluck(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv, method, args, parenthesized, .. } = &mut *expr.node else { return false };
    let Some(receiver) = recv.as_ref() else { return false };
    if args.is_empty()
        || !(matches!(receiver.ty.as_ref(), None | Some(Ty::Untyped | Ty::Var { .. })) || receiver.ty.as_ref().is_some_and(crate::analyze::is_param_value))
    {
        return false;
    }
    // Not `pluck`: the request's Hashes are keyed by Strings here, where Rails' Parameters take a Symbol as well.
    let helper = if receiver.ty.as_ref().is_some_and(crate::analyze::is_param_value) { "pluck_param" } else { "pluck" };
    let receiver = recv.take().expect("checked above");
    *recv = Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] }));
    args.insert(0, receiver);
    *method = Symbol::from(helper);
    *parenthesized = true;
    true
}

/// `Array.wrap(value)` → `ActiveSupport.wrap(value)`. A receiverless
/// `wrap`, or a wrap on something other than the Array class, stays.
fn ground_array_wrap(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv, method, args, block, parenthesized: _ } = &mut *expr.node else {
        return false;
    };
    if method.as_str() != "wrap" || block.is_some() || args.len() != 1 {
        return false;
    }
    let Some(receiver) = recv.as_ref() else { return false };
    let ExprNode::Const { path } = &*receiver.node else { return false };
    // `Reports::Array.wrap` is not ActiveSupport's method. Only the
    // top-level constant, written `Array` or `::Array`, is.
    let names: Vec<&str> = path.iter().map(|name| name.as_str()).collect();
    if names != ["Array"] && names != ["::Array"] {
        return false;
    }
    // Folded here, not hosted as `ActiveSupport.wrap`. That method
    // reads an untyped parameter, and each read counts against the
    // runtime concrete-type ceiling. Nil is `[]`. An Array is itself,
    // which is what Rails' `to_ary` answers for a real Array. A single
    // other closed type is a one-element array. A union of those
    // shapes is a branch, so neither arm wraps the other. Anything
    // else stays the call. A custom `to_ary` is not called: an unknown
    // `to_ary` is dropped, which would wrap the object instead of its
    // records.
    let arg = args[0].clone();
    let Some(folded) = fold_array_wrap(span, &arg) else { return false };
    expr.ty = folded.ty.clone();
    *expr.node = *folded.node;
    true
}

fn empty_array(span: crate::span::Span) -> Expr {
    let mut empty = Expr::new(span, ExprNode::Array { elements: vec![], style: Default::default() });
    // A later pass reads assignment types. An untyped `[]` is invisible
    // to it, so a controller ivar assigned both this and a Relation
    // would keep the Relation.
    empty.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
    empty
}

fn fold_array_wrap(span: crate::span::Span, arg: &Expr) -> Option<Expr> {
    let empty = empty_array(span);
    let one = |value: Expr| {
        let mut wrapped = Expr::new(
            span,
            ExprNode::Array { elements: vec![value], style: Default::default() },
        );
        wrapped.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
        wrapped
    };
    match arg.ty.as_ref() {
        Some(Ty::Nil) => Some(empty),
        Some(Ty::Array { .. }) => Some(arg.clone()),
        Some(Ty::Union { variants }) => fold_union_wrap(span, arg, variants),
        None => None,
        // An open type may hold nil, an Array or anything else at run
        // time (a json column, an untyped helper's value): the same
        // three-way branch Rails takes, made explicit.
        Some(t) if is_open(t) => fold_union_wrap(span, arg, &[Ty::Nil, t.clone()]),
        Some(_) => Some(one(arg.clone())),
    }
}

/// A type that says nothing about the value's shape: wrapping it as
/// one element would wrap an Array a second time.
fn is_open(ty: &Ty) -> bool {
    matches!(ty, Ty::Untyped | Ty::Var { .. })
}

/// `Array | Nil` is `[]` or the array. `String | Nil` is `[]` or
/// `[value]`. A union that also holds an open or nested type is not
/// one of those answers, so the call stays.
fn fold_union_wrap(span: crate::span::Span, arg: &Expr, variants: &[Ty]) -> Option<Expr> {
    let has_nil = variants.iter().any(|v| matches!(v, Ty::Nil));
    let arrays: Vec<&Ty> = variants.iter().filter(|v| matches!(v, Ty::Array { .. })).collect();
    let others: Vec<&Ty> = variants
        .iter()
        .filter(|v| !matches!(v, Ty::Nil | Ty::Array { .. }))
        .collect();
    if arrays.len() > 1 || (!others.is_empty() && !arrays.is_empty()) {
        return None;
    }
    if !has_nil && arrays.is_empty() && !others.iter().any(|t| is_open(t)) {
        return Some(Expr::new(
            span,
            ExprNode::Array { elements: vec![arg.clone()], style: Default::default() },
        ));
    }
    let bound = bind_once(span, arg);
    let read = bound.read.clone();
    let when_nil = empty_array(span);
    let when_present = if arrays.len() == 1 {
        read.clone()
    } else if others.iter().any(|t| is_open(t)) {
        // `x.is_a?(Array) ? x : [x]`: Rails' `to_ary` for a real
        // Array, one element for anything else.
        let mut test = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(read.clone()),
                method: crate::ident::Symbol::from("is_a?"),
                args: vec![Expr::new(
                    span,
                    ExprNode::Const { path: vec![crate::ident::Symbol::from("Array")] },
                )],
                block: None,
                parenthesized: true,
            },
        );
        test.ty = Some(Ty::Bool);
        let mut wrapped = Expr::new(
            span,
            ExprNode::Array { elements: vec![read.clone()], style: Default::default() },
        );
        wrapped.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
        let mut branch = Expr::new(
            span,
            ExprNode::If { cond: test, then_branch: read.clone(), else_branch: wrapped },
        );
        branch.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
        branch
    } else {
        let mut wrapped = Expr::new(
            span,
            ExprNode::Array { elements: vec![read.clone()], style: Default::default() },
        );
        wrapped.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
        wrapped
    };
    let mut cond = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(read),
            method: crate::ident::Symbol::from("nil?"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    cond.ty = Some(Ty::Bool);
    let mut branch = Expr::new(
        span,
        ExprNode::If {
            cond,
            then_branch: when_nil,
            else_branch: when_present,
        },
    );
    branch.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
    Some(Expr::new(
        span,
        ExprNode::Seq { exprs: vec![bound.assign, branch] },
    ))
}

struct Bound {
    assign: Expr,
    read: Expr,
}

fn bind_once(span: crate::span::Span, arg: &Expr) -> Bound {
    bind_once_as(span, arg, "__array_wrap", true)
}

/// Bind `arg` to `name`. `skip_simple` reuses a Var/Lit as the read (Array.wrap);
/// `index_with` passes false so every key shares one object, as Rails does.
fn bind_once_as(span: crate::span::Span, arg: &Expr, name: &str, skip_simple: bool) -> Bound {
    if skip_simple && matches!(&*arg.node, ExprNode::Var { .. } | ExprNode::Lit { .. }) {
        return Bound { assign: Expr::new(span, ExprNode::Seq { exprs: vec![] }), read: arg.clone() };
    }
    let name = crate::ident::Symbol::from(name);
    let read = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    let assign = Expr::new(span, ExprNode::Assign {
        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name },
        value: arg.clone(),
    });
    Bound { assign, read }
}

/// ActiveSupport's `String#truncate(truncate_to, omission:, separator:)`
/// → `ActiveSupport.truncate(text, truncate_to, omission, separator)`,
/// an absent option passed as `nil` (the module function reads `nil`
/// the way Rails reads a missing key). Only a receiver the analyzer
/// typed String goes: `truncate` is a name a model or an adapter
/// could own too.
///
/// Left as written, visible rather than guessed at: an options argument
/// that is not a literal keyword Hash of those two keys, and a
/// separator that is not a String (a Regexp; the module function's
/// parameter is a String on every target). Arguments keep their
/// evaluation order: the options are reordered to the positional
/// order only when neither value can have an effect.
/// AS `String#first(limit = 1)` / `String#last(limit = 1)` ->
/// `ActiveSupport.string_first(text, limit)` / `string_last`. Only a
/// receiver the analyzer typed as a String, or as `String | nil` (the
/// temporary a safe navigation binds, `password_salt&.last(10)`, before
/// the `&&` that guards it narrows): a nil there raises NoMethodError in
/// the module function as `nil.last` does in Ruby. `first`/`last` on an
/// Array, a Relation or any other union is that class's own method, and
/// stays it.
fn ground_string_access(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv, method, args, parenthesized, .. } = &mut *expr.node else {
        return false;
    };
    let stringish = match recv.as_ref().and_then(|r| r.ty.as_ref()) {
        Some(Ty::Str) => true,
        Some(Ty::Union { variants }) => {
            variants.len() == 2
                && variants.iter().any(|v| matches!(v, Ty::Str))
                && variants.iter().any(|v| matches!(v, Ty::Nil))
        }
        _ => false,
    };
    if !stringish || args.len() > 1 {
        return false;
    }
    let limit = args.pop().unwrap_or_else(|| {
        let mut one = Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Int { value: 1 } });
        one.ty = Some(Ty::Int);
        one
    });
    let receiver = recv.take().expect("checked above");
    *recv = Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] }));
    *method = Symbol::from(if method.as_str() == "first" { "string_first" } else { "string_last" });
    args.push(receiver);
    args.push(limit);
    *parenthesized = true;
    true
}

fn ground_string_truncate(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv, args, parenthesized, .. } = &mut *expr.node else {
        return false;
    };
    if !matches!(recv.as_ref().and_then(|r| r.ty.as_ref()), Some(Ty::Str)) {
        return false;
    }
    let nil = || {
        let mut lit = Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Nil });
        lit.ty = Some(Ty::Nil);
        lit
    };
    let (omission, separator) = match args.as_slice() {
        [_] => (nil(), nil()),
        [_, options] => {
            let ExprNode::Hash { entries, .. } = &*options.node else { return false };
            let mut omission = None;
            let mut separator = None;
            for (k, v) in entries {
                let ExprNode::Lit { value: crate::expr::Literal::Sym { value: key } } = &*k.node else {
                    return false;
                };
                let slot = match key.as_str() {
                    "omission" => &mut omission,
                    "separator" => &mut separator,
                    _ => return false,
                };
                if slot.is_some() {
                    return false;
                }
                *slot = Some(v.clone());
            }
            if let Some(sep) = &separator {
                if !matches!(sep.ty.as_ref(), Some(Ty::Str | Ty::Nil)) {
                    return false;
                }
            }
            let reordered = entries.len() == 2
                && matches!(&*entries[0].0.node,
                    ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "separator");
            if reordered && !entries.iter().all(|(_, v)| is_effect_free(v)) {
                return false;
            }
            (omission.unwrap_or_else(nil), separator.unwrap_or_else(nil))
        }
        _ => return false,
    };
    let truncate_to = args[0].clone();
    let receiver = recv.take().expect("checked above");
    *recv = Some(Expr::new(
        span,
        ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] },
    ));
    *args = vec![receiver, truncate_to, omission, separator];
    *parenthesized = true;
    expr.ty = Some(Ty::Str);
    true
}

const TRUNCATE_RECV: &str = "__truncate_recv";

/// `text.truncate_words(n)` and `text.truncate_words(n, omission: o)` on
/// a String become `ActiveSupport.truncate_words(text, n, o_or_nil)`.
/// The default separator only: Rails builds a Regexp from `separator:`,
/// which the runtime does not do at run time, so that call stays as
/// written.
/// Not nil for an omitted `truncate_bytes` omission: Rails' default is `"…"`, and an explicit nil means none.
/// An untyped receiver is bound and tested: a String takes the module
/// function, anything else (nil, a program object) its own dispatch.
fn ground_string_truncate_words(expr: &mut Expr, default_omission: Option<&str>) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv, args, parenthesized, .. } = &mut *expr.node else {
        return false;
    };
    let untyped = match recv.as_ref().map(|r| r.ty.as_ref()) {
        Some(Some(Ty::Str)) => false,
        Some(None | Some(Ty::Untyped | Ty::Var { .. })) => true,
        _ => return false,
    };
    // Not again: the fallback arm a guard left is this send on the guard's own binding.
    if untyped && matches!(recv.as_ref().map(|r| &*r.node), Some(ExprNode::Var { name, .. }) if name.as_str() == TRUNCATE_RECV) {
        return false;
    }
    let omission = match args.as_slice() {
        [_] => {
            let mut lit = match default_omission {
                Some(value) => Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Str { value: value.into() } }),
                None => Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Nil }),
            };
            lit.ty = Some(if default_omission.is_some() { Ty::Str } else { Ty::Nil });
            lit
        }
        [_, options] => {
            let ExprNode::Hash { entries, .. } = &*options.node else { return false };
            let [(k, v)] = entries.as_slice() else { return false };
            let ExprNode::Lit { value: crate::expr::Literal::Sym { value: key } } = &*k.node else {
                return false;
            };
            if key.as_str() != "omission" {
                return false;
            }
            v.clone()
        }
        _ => return false,
    };
    let words_count = args[0].clone();
    let mut receiver = recv.take().expect("checked above");
    // Not a bare cast: a nil or a program object that answers the name must keep its own dispatch, as in Rails.
    let mut bound = None;
    if untyped {
        let b = bind_once_as(receiver.span, &receiver, TRUNCATE_RECV, false);
        let rspan = receiver.span;
        receiver = Expr::new(rspan, ExprNode::Cast { value: b.read.clone(), target_ty: Ty::Str });
        receiver.ty = Some(Ty::Str);
        bound = Some(b);
    }
    let kept_args = args.clone();
    *recv = Some(Expr::new(
        span,
        ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] },
    ));
    *args = vec![receiver, words_count, omission];
    *parenthesized = true;
    expr.ty = Some(Ty::Str);
    let Some(bound) = bound else { return true };
    let mut fallback = expr.clone();
    if let ExprNode::Send { recv, args, .. } = &mut *fallback.node {
        *recv = Some(bound.read.clone());
        *args = kept_args;
    }
    fallback.ty = Some(Ty::Untyped);
    let string = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("String")] });
    let mut test = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(bound.read),
            method: Symbol::from("is_a?"),
            args: vec![string],
            block: None,
            parenthesized: true,
        },
    );
    test.ty = Some(Ty::Bool);
    let grounded = std::mem::replace(expr, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
    let mut branch = Expr::new(span, ExprNode::If { cond: test, then_branch: grounded, else_branch: fallback });
    branch.ty = Some(Ty::Untyped);
    *expr = Expr::new(span, ExprNode::Seq { exprs: vec![bound.assign, branch] });
    expr.ty = Some(Ty::Untyped);
    true
}

/// A value whose evaluation cannot be observed, so moving it past a
/// sibling argument changes nothing.
fn is_effect_free(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. }
    )
}

/// words_connector, two_words_connector, last_word_connector — Rails'
/// `:en` defaults.
const SENTENCE_DEFAULTS: [&str; 3] = [", ", " and ", ", and "];

/// Rails' `to_sentence` connectors (`:en` defaults), in the module
/// function's positional order, from a keyword Hash of string literals.
/// Anything else — a locale, a computed value, an unknown key — answers
/// None and the call is left as written, visible, not guessed at.
fn sentence_connectors(arg: &Expr, defaults: &[String; 3]) -> Option<[String; 3]> {
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    let mut out = defaults.clone();
    for (k, v) in entries {
        let ExprNode::Lit { value: crate::expr::Literal::Sym { value: key } } = &*k.node else { return None };
        let ExprNode::Lit { value: crate::expr::Literal::Str { value } } = &*v.node else { return None };
        let slot = match key.as_str() {
            "words_connector" => 0,
            "two_words_connector" => 1,
            "last_word_connector" => 2,
            _ => return None,
        };
        out[slot] = value.clone();
    }
    Some(out)
}

/// A union of an Array with a Relation or an untyped half — campfire's
/// `members` types `Array[User?] | untyped`, the `.presence` of a
/// `without` chain being the untyped side. Every variant answers `size`;
/// nothing else (a Hash, nil) is let through.
fn is_relation_or_array_union(ty: Option<&Ty>) -> bool {
    let Some(Ty::Union { variants }) = ty else { return false };
    variants.iter().any(|v| matches!(v, Ty::Array { .. }))
        && variants.iter().all(|v| matches!(v, Ty::Array { .. } | Ty::Relation { .. } | Ty::Untyped))
}

/// A block `map`/`collect`/`filter_map`/`flat_map` — an Array whatever
/// the receiver was, since that is Enumerable's contract and a Relation
/// maps through its loaded rows. campfire's group-room initials are
/// `members.map { … }.to_sentence(…)` over the Relation-or-Array union,
/// which the analyzer leaves untyped; ungrounded, spinel had no
/// `to_sentence` on the Array it got (NoMethodError, every sidebar render
/// for a member of a group direct room).
fn is_block_map(receiver: &Expr) -> bool {
    matches!(
        &*receiver.node,
        ExprNode::Send { method, block: Some(_), .. }
            if matches!(method.as_str(), "map" | "collect" | "filter_map" | "flat_map")
    )
}

/// The Array variant of such a union — the type its `to_a` answers.
fn relation_or_array_half(ty: Option<&Ty>) -> Option<Ty> {
    if !is_relation_or_array_union(ty) {
        return None;
    }
    let Some(Ty::Union { variants }) = ty else { return None };
    variants.iter().find(|v| matches!(v, Ty::Array { .. })).cloned()
}

/// `Ty::Relation` under any element type, and through a nullable union
/// — the shape a scope chain leaves behind.
fn is_relation(ty: Option<&Ty>) -> bool {
    match ty {
        Some(Ty::Relation { .. }) => true,
        Some(Ty::Union { variants }) => variants.iter().any(|v| is_relation(Some(v))),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::span::Span;

    fn var(name: &str) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(name) })
    }

    fn index_with_on(receiver_ty: Option<Ty>, value: Expr) -> Expr {
        let mut list = var("list");
        list.ty = receiver_ty;
        Expr::new(Span::synthetic(), ExprNode::Send {
            recv: Some(list), method: Symbol::from("index_with"), args: vec![value], block: None, parenthesized: true,
        })
    }

    fn int(value: i64) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Int { value } })
    }

    fn strs() -> Option<Ty> { Some(Ty::Array { elem: std::sync::Arc::new(Ty::Str) }) }

    /// Value form rewrites to a bind-once Seq whose last expr is `to_h`.
    fn grounded_to_h(e: &Expr) -> &Expr {
        match &*e.node {
            ExprNode::Seq { exprs } => exprs.last().expect("bind-once Seq"),
            ExprNode::Send { method, .. } if method.as_str() == "to_h" => e,
            other => panic!("expected to_h grounding, got {other:?}"),
        }
    }

    #[test]
    fn index_with_on_an_array_binds_once_into_to_h() {
        for v in [int(0), var("default")] {
            let mut e = index_with_on(strs(), v);
            assert!(rewrite_node(&mut e));
            assert_eq!(method_of(grounded_to_h(&e)), "to_h");
        }
    }

    #[test]
    fn index_with_on_a_hash_stays_as_written() {
        // `{a: 1}.index_with(0)` keys by the pair; `to_h` would key by `:a`.
        let hash = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Int) };
        for ty in [hash.clone(), Ty::Union { variants: vec![hash, Ty::Nil].into() }] {
            let mut e = index_with_on(Some(ty), int(0));
            assert!(!rewrite_node(&mut e));
            assert_eq!(method_of(&e), "index_with");
        }
    }

    #[test]
    fn index_with_on_an_unknown_or_untyped_receiver_stays_as_written() {
        // Gradual receivers may be a Hash; rewriting would key by the element alone.
        for (ty, v) in [(None, int(0)), (None, var("default")), (Some(Ty::Untyped), int(0))] {
            let mut e = index_with_on(ty, v);
            assert!(!rewrite_node(&mut e));
            assert_eq!(method_of(&e), "index_with");
        }
    }

    /// `list.index_with { |x| x }` with the receiver typed `receiver_ty`.
    fn index_with_block_on(receiver_ty: Option<Ty>) -> Expr {
        let mut e = index_with_on(receiver_ty, int(0));
        let ExprNode::Send { args, block, .. } = &mut *e.node else { panic!("send") };
        args.clear();
        *block = Some(Expr::new(Span::synthetic(), ExprNode::Lambda {
            params: vec![Symbol::from("x")], rest_param: None, extra_params: Vec::new(), block_param: None,
            block_locals: Vec::new(), body: var("x"), block_style: Default::default(),
        }));
        e
    }

    #[test]
    fn index_with_block_on_an_unknown_or_untyped_receiver_goes_to_the_runtime() {
        for ty in [None, Some(Ty::Untyped)] {
            let mut e = index_with_block_on(ty);
            assert!(rewrite_node(&mut e));
            let ExprNode::Send { recv: Some(recv), method, args, block: Some(_), .. } = &*e.node else { panic!("send") };
            assert!(matches!(&*recv.node, ExprNode::Const { path } if path == &[Symbol::from("ActiveSupport")]));
            assert_eq!(method.as_str(), "index_with");
            assert!(matches!(&*args[0].node, ExprNode::Var { name, .. } if name.as_str() == "list"));
        }
    }

    #[test]
    fn index_with_block_on_a_hash_stays_as_written() {
        let hash = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Int) };
        let mut e = index_with_block_on(Some(hash));
        assert!(!rewrite_node(&mut e));
        let ExprNode::Send { recv: Some(recv), .. } = &*e.node else { panic!("send") };
        assert!(matches!(&*recv.node, ExprNode::Var { name, .. } if name.as_str() == "list"));
    }

    /// `list.index_with { |params| body }` after lowering: the `to_h` block.
    fn lowered_lambda(params: &[&str], body: Expr) -> Expr {
        let block = Expr::new(Span::synthetic(), ExprNode::Lambda {
            params: params.iter().map(|p| Symbol::from(*p)).collect(), rest_param: None, extra_params: Vec::new(),
            block_param: None, block_locals: Vec::new(), body, block_style: Default::default(),
        });
        let mut e = index_with_on(strs(), int(0));
        let ExprNode::Send { args, block: slot, .. } = &mut *e.node else { panic!("send") };
        args.clear();
        *slot = Some(block);
        assert!(rewrite_node(&mut e));
        assert_eq!(method_of(&e), "to_h");
        let ExprNode::Send { block: Some(b), .. } = &*e.node else { panic!("to_h") };
        b.clone()
    }

    /// `list.index_with { |params| body }` after lowering: the `to_h` block's parameters and body.
    fn lowered_block(params: &[&str], body: Expr) -> (Vec<Symbol>, Expr) {
        let lambda = lowered_lambda(params, body);
        let ExprNode::Lambda { params, body, .. } = &*lambda.node else { panic!("lambda") };
        (params.clone(), body.clone())
    }

    #[test]
    fn index_with_block_next_yields_the_pair() {
        let next = |value: Option<Expr>| Expr::new(Span::synthetic(), ExprNode::Next { value });
        for (params, key) in [(&["n"][..], "n"), (&[][..], "__index_with_key")] {
            let nested = Expr::new(Span::synthetic(), ExprNode::Lambda {
                params: Vec::new(), rest_param: None, extra_params: Vec::new(), block_param: None,
                block_locals: Vec::new(),
                body: next(Some(int(3))), block_style: Default::default(),
            });
            let body = Expr::new(Span::synthetic(), ExprNode::Seq {
                exprs: vec![next(Some(int(1))), next(None), nested],
            });
            let (_, body) = lowered_block(params, body);
            let ExprNode::Array { elements, .. } = &*body.node else { panic!("pair") };
            let ExprNode::Seq { exprs } = &*elements[1].node else { panic!("seq") };
            let paired = |e: &Expr| {
                let ExprNode::Next { value: Some(v) } = &*e.node else { panic!("next") };
                let ExprNode::Array { elements, .. } = &*v.node else { panic!("pair") };
                assert!(matches!(&*elements[0].node, ExprNode::Var { name, .. } if name.as_str() == key));
                elements[1].node.clone()
            };
            assert!(matches!(*paired(&exprs[0]), ExprNode::Lit { value: crate::expr::Literal::Int { value: 1 } }));
            assert!(matches!(*paired(&exprs[1]), ExprNode::Lit { value: crate::expr::Literal::Nil }));
            let ExprNode::Lambda { body: inner, .. } = &*exprs[2].node else { panic!("nested lambda") };
            let ExprNode::Next { value: Some(v) } = &*inner.node else { panic!("nested next") };
            assert!(matches!(&*v.node, ExprNode::Lit { value: crate::expr::Literal::Int { value: 3 } }));
        }
    }

    #[test]
    fn index_with_rewrites_implicit_numbered_param_when_synthesizing_key_param() {
        let (params, body) = lowered_block(&[], var("_1"));
        assert_eq!(params, vec![Symbol::from("__index_with_key")]);
        let ExprNode::Array { elements, .. } = &*body.node else { panic!("pair") };
        assert!(matches!(&*elements[0].node, ExprNode::Var { name, .. } if name.as_str() == "__index_with_key"));
        assert!(matches!(&*elements[1].node, ExprNode::Var { name, .. } if name.as_str() == "__index_with_key"));
    }

    #[test]
    fn index_with_keys_by_a_saved_element_when_the_block_assigns_its_parameter() {
        let assign_n = Expr::new(Span::synthetic(), ExprNode::Assign {
            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("n") }, value: int(2),
        });
        let next = Expr::new(Span::synthetic(), ExprNode::Next { value: Some(var("__index_with_key")) });
        let body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![assign_n, next, int(0)] });
        let lambda = lowered_lambda(&["n"], body);
        let ExprNode::Lambda { params, block_locals, body, .. } = &*lambda.node else { panic!("lambda") };
        assert_eq!(params.iter().map(|p| p.as_str()).collect::<Vec<_>>(), ["n"]);
        assert_eq!(block_locals, &[Symbol::from("__index_with_key1")]);
        let ExprNode::Seq { exprs } = &*body.node else { panic!("saved key, then the pair") };
        let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } = &*exprs[0].node else {
            panic!("save")
        };
        assert_eq!(name.as_str(), "__index_with_key1");
        assert!(matches!(&*value.node, ExprNode::Var { name, .. } if name.as_str() == "n"));
        let saved = |e: &Expr| matches!(&*e.node, ExprNode::Var { name, .. } if name.as_str() == "__index_with_key1");
        let ExprNode::Array { elements, .. } = &*exprs[1].node else { panic!("pair") };
        assert!(saved(&elements[0]));
        let ExprNode::Seq { exprs: statements } = &*elements[1].node else { panic!("body") };
        let ExprNode::Next { value: Some(v) } = &*statements[1].node else { panic!("next") };
        let ExprNode::Array { elements: next_pair, .. } = &*v.node else { panic!("next pair") };
        assert!(saved(&next_pair[0]));
    }

    #[test]
    fn index_with_keys_by_the_parameter_when_no_next_follows_its_assignment() {
        let assign_n = || Expr::new(Span::synthetic(), ExprNode::Assign {
            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("n") }, value: int(2),
        });
        let trailing_next = Expr::new(Span::synthetic(), ExprNode::Next { value: Some(int(1)) });
        for last in [int(1), trailing_next] {
            let body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![assign_n(), last] });
            let (_, body) = lowered_block(&["n"], body);
            let ExprNode::Array { elements, .. } = &*body.node else { panic!("the pair, with no saved key") };
            assert!(matches!(&*elements[0].node, ExprNode::Var { name, .. } if name.as_str() == "n"));
        }
    }

    #[test]
    fn index_with_rewrites_a_next_inside_a_next_value() {
        let next = |value: Expr| Expr::new(Span::synthetic(), ExprNode::Next { value: Some(value) });
        let value = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![next(int(1)), int(2)] });
        let body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![next(value), int(0)] });
        let (_, body) = lowered_block(&["n"], body);
        let pair_of = |e: &Expr| -> Vec<Expr> {
            let ExprNode::Next { value: Some(v) } = &*e.node else { panic!("next") };
            let ExprNode::Array { elements, .. } = &*v.node else { panic!("pair") };
            assert!(matches!(&*elements[0].node, ExprNode::Var { name, .. } if name.as_str() == "n"));
            elements.clone()
        };
        let ExprNode::Array { elements, .. } = &*body.node else { panic!("pair") };
        let ExprNode::Seq { exprs } = &*elements[1].node else { panic!("body") };
        let outer = pair_of(&exprs[0]);
        let ExprNode::Seq { exprs: value } = &*outer[1].node else { panic!("value") };
        let inner = pair_of(&value[0]);
        assert!(matches!(&*inner[1].node, ExprNode::Lit { value: crate::expr::Literal::Int { value: 1 } }));
    }

    #[test]
    fn index_with_ends_a_block_with_the_value_of_its_last_next() {
        let next = |value: Option<Expr>| Expr::new(Span::synthetic(), ExprNode::Next { value });
        let branches = Expr::new(Span::synthetic(), ExprNode::If {
            cond: var("c"), then_branch: next(Some(int(1))), else_branch: next(None),
        });
        let body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![next(Some(int(0))), branches] });
        let (_, body) = lowered_block(&["n"], body);
        let ExprNode::Array { elements, .. } = &*body.node else { panic!("pair") };
        let ExprNode::Seq { exprs } = &*elements[1].node else { panic!("body") };
        assert!(matches!(&*exprs[0].node, ExprNode::Next { value: Some(_) }));
        let ExprNode::If { then_branch, else_branch, .. } = &*exprs[1].node else { panic!("if") };
        assert!(matches!(&*then_branch.node, ExprNode::Lit { value: crate::expr::Literal::Int { value: 1 } }));
        assert!(matches!(&*else_branch.node, ExprNode::Lit { value: crate::expr::Literal::Nil }));
    }

    #[test]
    fn index_with_renames_the_key_when_the_value_would_shadow() {
        let mut e = index_with_on(strs(), var("__index_with_key"));
        assert!(rewrite_node(&mut e));
        let ExprNode::Send { block: Some(b), .. } = &*grounded_to_h(&e).node else { panic!("to_h") };
        let ExprNode::Lambda { params, .. } = &*b.node else { panic!("lambda") };
        assert_eq!(params[0].as_str(), "__index_with_elem");
    }

    #[test]
    fn index_with_binds_a_fresh_object_once() {
        let empty = Expr::new(Span::synthetic(), ExprNode::Array { elements: Vec::new(), style: Default::default() });
        let mut e = index_with_on(strs(), empty);
        assert!(rewrite_node(&mut e));
        assert!(matches!(&*e.node, ExprNode::Seq { exprs } if exprs.len() == 2));
        assert_eq!(method_of(grounded_to_h(&e)), "to_h");
    }

    #[test]
    fn index_with_keys_a_block_that_ignores_the_element() {
        let both = Expr::new(Span::synthetic(), ExprNode::Array {
            elements: vec![var("__index_with_key"), var("__index_with_key1")], style: Default::default(),
        });
        let key_target = || crate::expr::LValue::Var { id: crate::ident::VarId(0), name: Symbol::from("__index_with_key") };
        let or_assigned = Expr::new(Span::synthetic(), ExprNode::OpAssign {
            target: key_target(), op: crate::expr::OpAssignOp::OrOr, value: int(1),
        });
        let multi_assigned = Expr::new(Span::synthetic(), ExprNode::MultiAssign {
            targets: vec![key_target()], value: int(1),
        });
        let called = Expr::new(Span::synthetic(), ExprNode::Send {
            recv: None, method: Symbol::from("__index_with_key"), args: Vec::new(), block: None, parenthesized: false,
        });
        let pattern_bound = Expr::new(Span::synthetic(), ExprNode::MatchRequired {
            value: int(1), pattern: crate::expr::MatchPattern::Bind { name: Symbol::from("__index_with_key") },
        });
        let queried = Expr::new(Span::synthetic(), ExprNode::Defined {
            operand: Expr::new(Span::synthetic(), ExprNode::Send {
                recv: Some(var("__index_with_key")), method: Symbol::from("even?"), args: Vec::new(), block: None,
                parenthesized: false,
            }),
        });
        for (body, key) in [
            (int(0), "__index_with_key"),
            (var("__index_with_key"), "__index_with_key1"),
            (both, "__index_with_key2"),
            (or_assigned, "__index_with_key1"),
            (multi_assigned, "__index_with_key1"),
            (called, "__index_with_key1"),
            (pattern_bound, "__index_with_key1"),
            (queried, "__index_with_key1"),
        ] {
            let block = Expr::new(Span::synthetic(), ExprNode::Lambda {
                params: Vec::new(), rest_param: None, extra_params: Vec::new(), block_param: None,
                block_locals: Vec::new(),
                body, block_style: Default::default(),
            });
            let mut e = index_with_on(strs(), int(0));
            let ExprNode::Send { args, block: slot, .. } = &mut *e.node else { panic!("send") };
            args.clear();
            *slot = Some(block);
            assert!(rewrite_node(&mut e));
            assert_eq!(method_of(&e), "to_h");
            let ExprNode::Send { block: Some(b), .. } = &*e.node else { panic!("to_h") };
            let ExprNode::Lambda { params, body, .. } = &*b.node else { panic!("lambda") };
            assert_eq!(params.iter().map(|p| p.as_str()).collect::<Vec<_>>(), [key]);
            let ExprNode::Array { elements, .. } = &*body.node else { panic!("pair") };
            assert!(matches!(&*elements[0].node, ExprNode::Var { name, .. } if name.as_str() == key));
        }
    }

    fn many_on(ty: Ty) -> Expr {
        let mut members = Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("members") },
        );
        members.ty = Some(ty);
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(members),
                method: Symbol::from("many?"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        )
    }

    fn array_of_users() -> Ty {
        Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: crate::ident::ClassId(Symbol::from("User")), args: vec![].into() }) }
    }

    fn method_of(e: &Expr) -> String {
        match &*e.node {
            ExprNode::Send { method, .. } => method.as_str().to_string(),
            other => format!("{other:?}"),
        }
    }

    fn array_exclusion(method: &str, receiver_ty: Ty, excluded: usize) -> Expr {
        let mut receiver = Expr::new(
            Span::synthetic(),
            ExprNode::Array {
                elements: Vec::new(),
                style: Default::default(),
            },
        );
        receiver.ty = Some(receiver_ty);
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(receiver),
                method: Symbol::from(method),
                args: (0..excluded)
                    .map(|value| Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Int { value: value as i64 } }))
                    .collect(),
                block: None,
                parenthesized: false,
            },
        )
    }

    #[test]
    fn array_excluding_and_without_ground_to_the_shared_helper() {
        for name in ["excluding", "without"] {
            let mut e = array_exclusion(name, array_of_users(), 2);
            assert!(rewrite_node(&mut e));
            assert_eq!(method_of(&e), "excluding");
            let ExprNode::Send { recv: Some(helper), args, parenthesized, .. } = &*e.node else { panic!() };
            assert!(*parenthesized);
            assert!(matches!(&*helper.node, ExprNode::Const { path } if path[0].as_str() == "ActiveSupport"));
            assert_eq!(args.len(), 3, "receiver plus both exclusions");
        }
        let mut no_args = array_exclusion("excluding", array_of_users(), 0);
        assert!(rewrite_node(&mut no_args));
        let ExprNode::Send { args, .. } = &*no_args.node else { panic!() };
        assert_eq!(args.len(), 1, "the empty Rails exclusion list still reaches the helper");
    }

    #[test]
    fn relation_excluding_keeps_its_typed_relation_method() {
        let model = crate::ident::ClassId(Symbol::from("User"));
        let mut e = array_exclusion("excluding", Ty::Relation { of: model }, 1);
        assert!(!rewrite_node(&mut e));
        assert_eq!(method_of(&e), "excluding");
        let ExprNode::Send { recv: Some(receiver), .. } = &*e.node else { panic!() };
        assert!(matches!(&*receiver.node, ExprNode::Array { .. }));
    }

    #[test]
    fn array_typed_variable_receiver_is_not_assumed_to_be_an_array() {
        let mut e = array_exclusion("excluding", array_of_users(), 1);
        let ExprNode::Send { recv: Some(receiver), .. } = &mut *e.node else { panic!() };
        let mut variable = Expr::new(
            Span::synthetic(),
            ExprNode::Var {
                id: crate::ident::VarId(0),
                name: Symbol::from("items"),
            },
        );
        variable.ty = Some(array_of_users());
        *receiver = variable;
        assert!(!rewrite_node(&mut e));
        assert_eq!(method_of(&e), "excluding");
    }

    /// campfire's direct-room sidebar: `presence || [user]` types
    /// `Array | untyped`, and the Array half has no `many?` on spinel.
    #[test]
    fn many_on_an_array_or_untyped_union_is_a_size_test() {
        let mut e = many_on(Ty::Union { variants: vec![array_of_users(), Ty::Untyped].into() });
        rewrite(&mut e);
        assert_eq!(method_of(&e), ">");
        let ExprNode::Send { recv: Some(size), .. } = &*e.node else { panic!() };
        assert_eq!(method_of(size), "size");
        assert_eq!(e.ty, Some(Ty::Bool));
    }

    /// A plain Array is a size test too: an association typed
    /// `Array[Model]` is a Relation on spinel, which the module
    /// function's `Array[Object]` parameter refuses.
    #[test]
    fn many_on_an_array_is_a_size_test() {
        let mut e = many_on(array_of_users());
        rewrite(&mut e);
        assert_eq!(method_of(&e), ">");
        let ExprNode::Send { recv: Some(size), .. } = &*e.node else { panic!() };
        assert_eq!(method_of(size), "size");
    }

    #[test]
    fn many_with_a_block_grounds_without_dropping_the_block() {
        let mut e = many_on(array_of_users());
        let ExprNode::Send { block, .. } = &mut *e.node else {
            panic!()
        };
        *block = Some(Expr::new(
            Span::synthetic(),
            ExprNode::Lit {
                value: crate::expr::Literal::Bool { value: true },
            },
        ));
        rewrite(&mut e);
        let ExprNode::Send {
            recv: Some(r),
            block: Some(_),
            ..
        } = &*e.node
        else {
            panic!()
        };
        assert!(
            matches!(&*r.node, ExprNode::Const { path } if path[0].as_str() == "ActiveSupport")
        );
    }

    #[test]
    fn squish_bang_grounds_and_uses_its_non_nil_rails_return_type() {
        let mut e = many_on(Ty::Str);
        let ExprNode::Send { method, .. } = &mut *e.node else {
            panic!()
        };
        *method = Symbol::from("squish!");
        rewrite(&mut e);
        let ExprNode::Send {
            recv: Some(r),
            args,
            ..
        } = &*e.node
        else {
            panic!()
        };
        assert_eq!(method_of(&e), "squish!");
        assert!(
            matches!(&*r.node, ExprNode::Const { path } if path[0].as_str() == "ActiveSupport")
        );
        assert_eq!(args.len(), 1);
        assert_eq!(e.ty, Some(Ty::Str));
    }

    /// campfire `rooms/directs/edit`: `@room.users.many?` is a Relation.
    /// Grounding to `size > 1` keeps Spinel from passing it into
    /// `ActiveSupport.many?`'s Array slot.
    #[test]
    fn many_on_a_relation_is_a_size_test() {
        let mut e = many_on(Ty::Relation {
            of: crate::ident::ClassId(Symbol::from("User")),
        });
        rewrite(&mut e);
        assert_eq!(method_of(&e), ">");
        let ExprNode::Send { recv: Some(size), .. } = &*e.node else { panic!() };
        assert_eq!(method_of(size), "size");
        assert_eq!(e.ty, Some(Ty::Bool));
    }

    /// A union with a variant that has no `size` (nil) is left alone.
    #[test]
    fn many_on_a_nilable_array_union_is_untouched() {
        let mut e = many_on(Ty::Union { variants: vec![array_of_users(), Ty::Nil].into() });
        rewrite(&mut e);
        assert_eq!(method_of(&e), "many?");
        let ExprNode::Send { recv: Some(r), .. } = &*e.node else { panic!() };
        assert!(matches!(&*r.node, ExprNode::Var { .. }));
    }

    fn first_n_on(ty: Ty) -> Expr {
        let mut e = many_on(ty);
        let ExprNode::Send { method, args, .. } = &mut *e.node else { panic!() };
        *method = Symbol::from("first");
        args.push(Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Int { value: 4 } }));
        e
    }

    /// campfire's group direct room: `members.first(4)` on the same
    /// `Array | untyped` union reads through `to_a`, typed as the Array half.
    #[test]
    fn first_n_on_an_array_or_untyped_union_reads_through_to_a() {
        let mut e = first_n_on(Ty::Union { variants: vec![array_of_users(), Ty::Untyped].into() });
        rewrite(&mut e);
        assert_eq!(method_of(&e), "first");
        let ExprNode::Send { recv: Some(to_a), args, .. } = &*e.node else { panic!() };
        assert_eq!(args.len(), 1);
        assert_eq!(method_of(to_a), "to_a");
        assert_eq!(to_a.ty, Some(array_of_users()));
    }

    /// A plain Array's `first(n)` already means what Ruby means.
    #[test]
    fn first_n_on_an_array_is_untouched() {
        let mut e = first_n_on(array_of_users());
        rewrite(&mut e);
        let ExprNode::Send { recv: Some(r), .. } = &*e.node else { panic!() };
        assert!(matches!(&*r.node, ExprNode::Var { .. }));
    }

    fn sentence_on(options: Vec<(&str, &str)>) -> Expr {
        let mut e = many_on(Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
        let ExprNode::Send { method, args, .. } = &mut *e.node else { panic!() };
        *method = Symbol::from("to_sentence");
        if !options.is_empty() {
            let lit = |v| Expr::new(Span::synthetic(), ExprNode::Lit { value: v });
            let entries = options
                .into_iter()
                .map(|(k, v)| {
                    (
                        lit(crate::expr::Literal::Sym { value: Symbol::from(k) }),
                        lit(crate::expr::Literal::Str { value: v.to_string() }),
                    )
                })
                .collect();
            args.push(Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true }));
        }
        e
    }

    fn string_args(e: &Expr) -> Vec<String> {
        let ExprNode::Send { args, .. } = &*e.node else { panic!() };
        args.iter()
            .filter_map(|a| match &*a.node {
                ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.clone()),
                _ => None,
            })
            .collect()
    }

    /// A bare `to_sentence` passes the :en connectors to the module function.
    #[test]
    fn to_sentence_passes_the_default_connectors() {
        let mut e = sentence_on(vec![]);
        rewrite(&mut e);
        assert_eq!(string_args(&e), [", ", " and ", ", and "]);
    }

    /// campfire's group-room initials: `to_sentence(two_words_connector: '+')`.
    #[test]
    fn to_sentence_maps_a_named_connector_into_its_slot() {
        let mut e = sentence_on(vec![("two_words_connector", "+")]);
        rewrite(&mut e);
        assert_eq!(string_args(&e), [", ", "+", ", and "]);
    }

    /// An option the module function has no slot for (a locale) is left as written.
    #[test]
    fn to_sentence_with_an_unknown_option_is_untouched() {
        let mut e = sentence_on(vec![("locale", "fr")]);
        rewrite(&mut e);
        let ExprNode::Send { recv: Some(r), .. } = &*e.node else { panic!() };
        assert!(matches!(&*r.node, ExprNode::Var { .. }));
    }

    /// `members.map { … }.to_sentence(…)` over an untyped receiver still
    /// grounds: a block `map` answers an Array whatever it was called on.
    #[test]
    fn to_sentence_on_an_untyped_block_map_grounds() {
        let mut e = sentence_on(vec![("two_words_connector", "+")]);
        let ExprNode::Send { recv: Some(r), .. } = &mut *e.node else { panic!() };
        let mut members = Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from("members") },
        );
        members.ty = Some(Ty::Untyped);
        let block = Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Nil });
        *r = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(members),
                method: Symbol::from("map"),
                args: Vec::new(),
                block: Some(block),
                parenthesized: false,
            },
        );
        r.ty = Some(Ty::Untyped);
        rewrite(&mut e);
        let ExprNode::Send { recv: Some(r), .. } = &*e.node else { panic!() };
        assert!(matches!(&*r.node, ExprNode::Const { path } if path[0].as_str() == "ActiveSupport"));
        assert_eq!(string_args(&e), [", ", "+", ", and "]);
    }

    fn truncate_on(receiver_ty: Option<Ty>, options: Vec<(&str, Expr)>) -> Expr {
        let mut text = var("text");
        text.ty = receiver_ty;
        let mut args = vec![int(27)];
        if !options.is_empty() {
            let entries = options
                .into_iter()
                .map(|(k, v)| {
                    let key = Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Sym { value: Symbol::from(k) } });
                    (key, v)
                })
                .collect();
            args.push(Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true }));
        }
        Expr::new(Span::synthetic(), ExprNode::Send {
            recv: Some(text), method: Symbol::from("truncate"), args, block: None, parenthesized: true,
        })
    }

    fn str_lit(value: &str) -> Expr {
        let mut e = Expr::new(Span::synthetic(), ExprNode::Lit { value: crate::expr::Literal::Str { value: value.to_string() } });
        e.ty = Some(Ty::Str);
        e
    }

    fn arg_kinds(e: &Expr) -> Vec<String> {
        let ExprNode::Send { args, .. } = &*e.node else { panic!("not a Send") };
        args.iter()
            .map(|a| match &*a.node {
                ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.clone(),
                ExprNode::Lit { value: crate::expr::Literal::Nil } => "nil".to_string(),
                ExprNode::Lit { value: crate::expr::Literal::Int { value } } => value.to_string(),
                ExprNode::Var { name, .. } => name.as_str().to_string(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn string_truncate_grounds_with_positional_options() {
        let mut bare = truncate_on(Some(Ty::Str), vec![]);
        assert!(rewrite_node(&mut bare));
        assert_eq!(arg_kinds(&bare), ["text", "27", "nil", "nil"]);
        assert_eq!(bare.ty, Some(Ty::Str));

        let mut separator = truncate_on(Some(Ty::Str), vec![("separator", str_lit(" "))]);
        assert!(rewrite_node(&mut separator));
        assert_eq!(arg_kinds(&separator), ["text", "27", "nil", " "]);

        // Literal values cannot observe their order, so a separator
        // written first still reaches its positional slot.
        let mut both = truncate_on(Some(Ty::Str), vec![("separator", str_lit(" ")), ("omission", str_lit("~"))]);
        assert!(rewrite_node(&mut both));
        assert_eq!(arg_kinds(&both), ["text", "27", "~", " "]);
        let ExprNode::Send { recv: Some(r), method, .. } = &*both.node else { panic!() };
        assert_eq!(method.as_str(), "truncate");
        assert!(matches!(&*r.node, ExprNode::Const { path } if path[0].as_str() == "ActiveSupport"));
    }

    #[test]
    fn string_truncate_stays_as_written_when_grounding_would_change_it() {
        // Not proven a String: a model or an adapter may own `truncate`.
        for ty in [None, Some(Ty::Untyped)] {
            let mut e = truncate_on(ty, vec![]);
            assert!(!rewrite_node(&mut e));
        }
        // A Regexp separator does not fit the String parameter.
        let mut regexp = Expr::new(Span::synthetic(), ExprNode::Lit {
            value: crate::expr::Literal::Regex { pattern: "\\s".to_string(), flags: String::new() },
        });
        regexp.ty = Some(Ty::Class { id: crate::ident::ClassId(Symbol::from("Regexp")), args: vec![].into() });
        let mut e = truncate_on(Some(Ty::Str), vec![("separator", regexp)]);
        assert!(!rewrite_node(&mut e));
        // An option Rails does not read, and a reorder past an effect.
        let mut unknown = truncate_on(Some(Ty::Str), vec![("length", int(3))]);
        assert!(!rewrite_node(&mut unknown));
        let call = |name: &str| {
            let mut c = Expr::new(Span::synthetic(), ExprNode::Send {
                recv: None, method: Symbol::from(name), args: vec![], block: None, parenthesized: false,
            });
            c.ty = Some(Ty::Str);
            c
        };
        let mut effects = truncate_on(Some(Ty::Str), vec![("separator", call("sep")), ("omission", call("mark"))]);
        assert!(!rewrite_node(&mut effects));
    }

    #[test]
    fn string_truncate_words_grounds_only_the_default_separator() {
        let on = |options: Vec<(&str, Expr)>, ty: Option<Ty>| {
            let mut e = truncate_on(ty, options);
            if let ExprNode::Send { method, .. } = &mut *e.node {
                *method = Symbol::from("truncate_words");
            }
            e
        };
        let mut bare = on(vec![], Some(Ty::Str));
        assert!(rewrite_node(&mut bare));
        assert_eq!(arg_kinds(&bare), ["text", "27", "nil"]);
        assert_eq!(bare.ty, Some(Ty::Str));
        let ExprNode::Send { recv: Some(r), method, .. } = &*bare.node else { panic!() };
        assert_eq!(method.as_str(), "truncate_words");
        assert!(matches!(&*r.node, ExprNode::Const { path } if path[0].as_str() == "ActiveSupport"));

        let mut omission = on(vec![("omission", str_lit("~"))], Some(Ty::Str));
        assert!(rewrite_node(&mut omission));
        assert_eq!(arg_kinds(&omission), ["text", "27", "~"]);

        // An untyped receiver: bound, a String to the module function through a Cast, else its own send.
        let mut untyped = on(vec![], None);
        assert!(rewrite_node(&mut untyped));
        let ExprNode::Seq { exprs } = &*untyped.node else { panic!() };
        let ExprNode::If { then_branch, else_branch, .. } = &*exprs[1].node else { panic!() };
        let ExprNode::Send { args, .. } = &*then_branch.node else { panic!() };
        assert!(matches!(&*args[0].node, ExprNode::Cast { target_ty: Ty::Str, .. }));
        assert_eq!(args[0].ty, Some(Ty::Str));
        let mut kept = else_branch.clone();
        assert!(matches!(&*kept.node, ExprNode::Send { method, .. } if method.as_str() == "truncate_words"));
        // and the kept send is not guarded again.
        assert!(!rewrite_node(&mut kept));
        // A typed non-String, or a separator: left as written.
        let mut integer = on(vec![], Some(Ty::Int));
        assert!(!rewrite_node(&mut integer));
        let mut separator = on(vec![("separator", str_lit(" "))], Some(Ty::Str));
        assert!(!rewrite_node(&mut separator));
    }
}
