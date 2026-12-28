//! ActiveSupport `Hash#symbolize_keys` (and `deep_dup`) grounding: on a receiver the
//! analyzer stamped `Hash[Symbol, _]`, the call is the IDENTITY, so it
//! becomes the receiver.
//!
//! Like `blank?` and `parameterize`, `symbolize_keys` is a core_ext
//! reopen only the CRuby overlay can host — every transpiled runtime
//! either cannot reopen a builtin or, on spinel AOT, has no method to
//! dispatch at all. campfire's `WebPush::Notification`:
//!
//! ```text
//! { subject: "mailto:…" }.merge Rails.configuration.x.vapid.symbolize_keys
//! ```
//!
//! The config read now answers a symbol-keyed Hash (the lifted group
//! reader, `ingest::app`), so the conversion has nothing to do — and
//! spinel was passing the unresolved call's poly result into
//! `sp_SymPolyHash_merge`'s `sp_SymPolyHash *`.
//!
//! ONLY WHEN THE KEYS ARE ALREADY SYMBOLS. A `Hash[String, _]` receiver
//! keeps its dynamic call: converting it is real work — a new hash with
//! every key interned — and inventing that here would be a rewrite
//! nobody has priced, not a grounding. The residue is honest: CRuby
//! serves it through the overlay, and a strict target reports it.
//!
//! Receiver effects are not a concern the way they are in
//! `lower::blank`: the receiver is used exactly once, in the same
//! position, so evaluation order and count are unchanged.
//!
//! A receiver with no static type (`def self.read(saved) = { note:
//! nil }.merge(saved.symbolize_keys)`) may be a Hash or a value with
//! its own `symbolize_keys`, so its call is guarded rather than
//! replaced: `::Hash === saved && saved.instance_of?(::Hash) ?
//! ActiveSupport.symbolize_keys(saved) : saved.symbolize_keys`. A plain Hash takes
//! the shared helper; any other value keeps the call as written, so a
//! class's own method still answers and nil still raises
//! NoMethodError. Only a local or instance variable qualifies, since
//! the guard reads the receiver twice. `stringify_keys` follows the
//! same rule. Only the Ruby family and Spinel ship the helpers, so
//! only their lowering adds the guard.

use crate::app::App;
use crate::expr::{Expr, ExprNode};
use crate::ty::Ty;

pub(crate) fn app_defines_as_json(app: &App) -> bool {
    use crate::dialect::MethodReceiver;
    app.library_classes.iter().any(|lc| {
        lc.methods().any(|m| {
            m.receiver == MethodReceiver::Instance
                && m.name.as_str() == "as_json"
                && !m.name_span.is_synthetic()
        })
    }) || app.models.iter().any(|model| {
        model.methods().any(|m| {
            m.receiver == MethodReceiver::Instance
                && m.name.as_str() == "as_json"
                && !m.name_span.is_synthetic()
        })
    })
}

pub fn apply_symbolize_keys_grounding(app: &mut App) {
    let preserve_native_keys = app.native_object_extend;
    let custom_as_json = app_defines_as_json(app);
    super::for_each_hook_body(app, &mut |e| rewrite_with_options(e, preserve_native_keys, custom_as_json));
    for view in &mut app.views {
        rewrite_with_options(&mut view.body, preserve_native_keys, custom_as_json);
    }
}

fn rewrite_with_options(expr: &mut Expr, preserve_native_keys: bool, custom_as_json: bool) {
    expr.node.for_each_child_mut(&mut |c| rewrite_with_options(c, preserve_native_keys, custom_as_json));
    rewrite_node_with_options(expr, true, preserve_native_keys, custom_as_json);
}

/// Whether the untyped guard applies: only the targets that ship the
/// helpers it calls (`runtime/ruby/active_support_ext.rb`). Elsewhere the
/// call stays as written.
pub(crate) fn guards_untyped_keys(target: crate::build_target::BuildTarget) -> bool {
    use crate::build_target::BuildTarget;
    matches!(target, BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel)
}

/// The request's params (`params` / `@params`): a String-keyed Hash in
/// every emitted program. Only a reader typed as the request's params
/// (`ActionController::Parameters`), as a Hash, or left untyped
/// qualifies: one typed otherwise, such as a model's own `params`
/// String, is some other value.
fn is_request_params(e: &Expr) -> bool {
    let typed_as_params = match e.ty.as_ref() {
        None | Some(Ty::Untyped | Ty::Var { .. } | Ty::Hash { .. }) => true,
        Some(Ty::Class { id, .. }) => id.0.as_str() == "ActionController::Parameters",
        _ => false,
    };
    if !typed_as_params {
        return false;
    }
    match &*e.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } => method.as_str() == "params" && args.is_empty(),
        ExprNode::Ivar { name } => name.as_str() == "params",
        _ => false,
    }
}

/// A value with no static type read out of a container: an index,
/// `fetch` or `dig` read, or the temporary `a&.b` binds it to
/// (`(t = h["order"]) && t.as_json`). Such a value is a Hash, an Array
/// or a scalar, whose `as_json` is Rails' core_ext one, and
/// `ActiveSupport::JSON.jsonable` answers it. Any other untyped
/// receiver (a plain local, an ivar, a helper call that the controller
/// lowering may still type as a params class) can be a record with its
/// own `as_json`, which `jsonable` does not model, so it is left alone.
fn is_open_value(e: &Expr) -> bool {
    if !matches!(e.ty.as_ref(), None | Some(Ty::Untyped | Ty::Var { .. })) {
        return false;
    }
    match &*e.node {
        ExprNode::Var { name, .. } => name.as_str().starts_with("__safe_nav"),
        ExprNode::Send { recv: Some(r), method, .. } => {
            !matches!(&*r.node, ExprNode::SelfRef)
                && matches!(method.as_str(), "[]" | "fetch" | "dig")
        }
        _ => false,
    }
}

/// `ActiveSupport::JSON` as a receiver.
fn is_active_support_json(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Const { path }
        if path.len() == 2 && path[0].as_str() == "ActiveSupport" && path[1].as_str() == "JSON")
}

/// The options argument `escape: false`, written either way: as the
/// keyword it reads as, or as the braced Hash Rails' `encode(value,
/// options = nil)` compares against.
fn is_escape_false(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Hash { entries, .. } => {
            entries.len() == 1
                && matches!(&*entries[0].0.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "escape")
                && matches!(&*entries[0].1.node, ExprNode::Lit { value: crate::expr::Literal::Bool { value: false } })
        }
        _ => false,
    }
}

/// No static type answers for the value: unknown, or unknown or nil (an
/// instance variable read before any write is nil).
fn is_open(ty: Option<&Ty>) -> bool {
    match ty {
        None | Some(Ty::Untyped | Ty::Var { .. }) => true,
        Some(Ty::Union { variants }) => {
            variants.iter().all(|v| matches!(v, Ty::Untyped | Ty::Var { .. } | Ty::Nil))
                && variants.iter().any(|v| *v != Ty::Nil)
        }
        _ => false,
    }
}

/// `r.symbolize_keys` / `r.stringify_keys` on a variable no static type
/// answers for: `::Hash === r && r.instance_of?(::Hash) ?
/// ActiveSupport.<method>(r) : <the call as written>`. `instance_of?`,
/// not `is_a?`: a Hash subclass (such as an indifferent hash) defines its
/// own conversion, so only a plain Hash is known to answer with
/// ActiveSupport's. `::Hash ===` asks first, from the class side, so a
/// BasicObject with its own method (no `instance_of?`) reaches its call.
/// The root keeps a class's own `Hash` constant out of the check.
fn guard_untyped_conversion(expr: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node else {
        return None;
    };
    let key = match method.as_str() {
        "symbolize_keys" => Ty::Sym,
        "stringify_keys" => Ty::Str,
        _ => return None,
    };
    if !args.is_empty()
        || !is_open(r.ty.as_ref())
        || !matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. })
    {
        return None;
    }
    let mut converted = active_support_call(expr.span, method.as_str(), r.clone());
    converted.ty = Some(Ty::Hash { key: std::sync::Arc::new(key), value: std::sync::Arc::new(Ty::Untyped) });
    Some(plain_hash_guard(expr, r, converted))
}

/// ActiveSupport's deep transforms (`deep_transform_values`,
/// `deep_transform_keys` and their bang forms) with a block. No block,
/// no rewrite: Rails yields only when it reaches a leaf or a key, which
/// the helpers, written for a block, do not model.
fn is_deep_transform(method: &str, args: &[Expr], block: Option<&Expr>) -> bool {
    args.is_empty()
        && block.is_some()
        && matches!(method, "deep_transform_values" | "deep_transform_values!" | "deep_transform_keys" | "deep_transform_keys!")
}

/// `ActiveSupport.<method>(receiver) { block }`, for a deep transform. It
/// keeps the call's own type: the helpers' signatures answer `untyped`,
/// as the walk can answer any value inside the Hash.
fn deep_transform_call(span: crate::span::Span, receiver: &Expr, method: &str, block: &Expr, ty: Option<Ty>) -> Expr {
    let mut call = active_support_call(span, method, receiver.clone());
    if let ExprNode::Send { block: slot, .. } = &mut *call.node {
        *slot = Some(block.clone());
    }
    call.ty = ty;
    call
}

/// `r.deep_transform_values! { … }` (or another deep transform) on a
/// variable no static type answers for, guarded as
/// [`guard_untyped_conversion`] guards a shallow conversion and for the
/// same reasons. The block is written in both branches; one runs.
fn guard_untyped_deep_transform(expr: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: Some(r), method, args, block: Some(block), .. } = &*expr.node else {
        return None;
    };
    if !is_deep_transform(method.as_str(), args, Some(block)) {
        return None;
    }
    if !is_open(r.ty.as_ref()) || !matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. }) {
        return None;
    }
    let converted = deep_transform_call(expr.span, r, method.as_str(), block, expr.ty.clone());
    Some(plain_hash_guard(expr, r, converted))
}

/// `::Hash === r && r.instance_of?(::Hash) ? converted : <expr as written>`.
fn plain_hash_guard(expr: &Expr, r: &Expr, converted: Expr) -> Expr {
    let span = expr.span;
    let hash = || {
        Expr::new(
            span,
            ExprNode::Const { path: vec![crate::ident::Symbol::from(""), crate::ident::Symbol::from("Hash")] },
        )
    };
    let mut is_hash = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(hash()),
            method: crate::ident::Symbol::from("==="),
            args: vec![r.clone()],
            block: None,
            parenthesized: false,
        },
    );
    is_hash.ty = Some(Ty::Bool);
    let mut exactly = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(r.clone()),
            method: crate::ident::Symbol::from("instance_of?"),
            args: vec![hash()],
            block: None,
            parenthesized: true,
        },
    );
    exactly.ty = Some(Ty::Bool);
    let mut is_plain_hash = Expr::new(
        span,
        ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::And,
            surface: Default::default(),
            left: is_hash,
            right: exactly,
        },
    );
    is_plain_hash.ty = Some(Ty::Bool);
    let mut original = expr.clone();
    original.leading_blank_line = false;
    // The splat belongs to the argument position the guard takes over
    // (`rewrite_node`), not to the fallback call inside it.
    original.decisions &= !crate::expr::ERASED_KEYWORD_SPLAT;
    let mut guarded = Expr::new(
        span,
        ExprNode::If { cond: is_plain_hash, then_branch: converted, else_branch: original },
    );
    guarded.ty = expr.ty.clone();
    guarded.leading_blank_line = expr.leading_blank_line;
    guarded
}

pub(crate) fn rewrite_node(expr: &mut Expr, untyped_guard: bool) {
    rewrite_node_with_options(expr, untyped_guard, false, false);
}

pub(crate) fn rewrite_node_with_options(
    expr: &mut Expr,
    untyped_guard: bool,
    preserve_native_keys: bool,
    custom_as_json: bool,
) {
    // A `**h.symbolize_keys` argument that `lower::forwarding` made
    // positional is marked on the node in argument position, and the
    // Ruby emitter writes the `**` back from that mark. Whatever replaces
    // the call takes the position, so it takes the mark: a keyword-only
    // callee reached through `public_send` or an untyped receiver
    // otherwise gets one positional Hash.
    let splat = expr.decisions & crate::expr::ERASED_KEYWORD_SPLAT;
    if untyped_guard
        && let Some(mut guarded) = guard_untyped_conversion(expr).or_else(|| guard_untyped_deep_transform(expr))
    {
        guarded.decisions |= splat;
        *expr = guarded;
        return;
    }
    let refused = expr.diagnostic().is_some();
    let replacement = match &mut *expr.node {
        // Rails' `ActiveSupport::JSON.encode(value, escape: false)`: the
        // document without the HTML-entity escaping, for text that is
        // never embedded in a page (campfire digests its fragment
        // dependencies that way). The runtime's one-argument
        // `encode_without_escape`, so no target has to take an options
        // Hash; any other options keep the call as written, which a
        // target without a two-argument `encode` reports.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "encode"
                && is_active_support_json(r)
                && args.len() == 2
                && is_escape_false(&args[1]) =>
        {
            let mut call = Expr::new(
                expr.span,
                ExprNode::Send {
                    recv: Some(r.clone()),
                    method: crate::ident::Symbol::from("encode_without_escape"),
                    args: vec![args[0].clone()],
                    block: None,
                    parenthesized: true,
                },
            );
            call.ty = Some(Ty::Str);
            Some(call)
        }
        // A typed, no-block Hash#deep_merge call is routed through the
        // shared helper because Spinel cannot dispatch this ActiveSupport
        // core extension on its native Hash representation.
        ExprNode::Send {
            recv: Some(receiver),
            method,
            args,
            block: None,
            ..
        } if matches!(method.as_str(), "deep_merge" | "deep_merge!")
            // Not one the analysis refused (a deep_merge! widening its receiver): the rewrite would drop the refusal.
            && !refused
            && args.len() == 1
            && matches!(receiver.ty.as_ref(), Some(Ty::Hash { .. }))
            && matches!(args[0].ty.as_ref(), Some(Ty::Hash { .. })) =>
        {
            let mut call = Expr::new(
                expr.span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        expr.span,
                        ExprNode::Const {
                            path: vec![crate::ident::Symbol::from("ActiveSupport")],
                        },
                    )),
                    method: method.clone(),
                    args: vec![receiver.clone(), args[0].clone()],
                    block: None,
                    parenthesized: true,
                },
            );
            call.ty = expr.ty.clone();
            Some(call)
        }
        // ActiveSupport's `deep_dup` on a typed Hash or Array — the core_ext
        // reopen the CRuby overlay hosts, as the function every scaffold
        // tree ships (`ActiveSupport.deep_dup`, runtime/ruby/
        // active_support_ext.rb). campfire's `CachedResponses` snapshots
        // the session (`session.to_hash.deep_dup`) before a cached render.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "deep_dup"
                && args.is_empty()
                && matches!(r.ty.as_ref(), Some(Ty::Hash { .. } | Ty::Array { .. })) =>
        {
            let ty = r.ty.clone();
            let mut call = active_support_call(expr.span, "deep_dup", r.clone());
            call.ty = ty;
            Some(call)
        }
        // `as_json` on a typed Hash or Array (a request's params, a
        // literal built in the action): ActiveSupport's core_ext reopen,
        // which nothing hosts on Spinel ("undefined method 'as_json' for
        // an instance of Hash"). `ActiveSupport::JSON.jsonable` is that
        // conversion for the values such a container holds (String keys,
        // Symbols as Strings, nested Hashes and Arrays), and raises on
        // anything it does not model rather than answer other JSON.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "as_json"
                && args.is_empty()
                && (matches!(r.ty.as_ref(), Some(Ty::Hash { .. } | Ty::Array { .. }))
                    || is_request_params(r)
                    || is_open_value(r)) =>
        {
            let open_only = !matches!(r.ty.as_ref(), Some(Ty::Hash { .. } | Ty::Array { .. }))
                && !is_request_params(r);
            let ty = match r.ty.as_ref() {
                Some(Ty::Array { .. }) => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
                Some(Ty::Hash { .. }) => Ty::Hash {
                    key: std::sync::Arc::new(Ty::Str),
                    value: std::sync::Arc::new(Ty::Untyped),
                },
                _ if is_request_params(r) => Ty::Hash {
                    key: std::sync::Arc::new(Ty::Str),
                    value: std::sync::Arc::new(Ty::Untyped),
                },
                _ => Ty::Untyped,
            };
            let jsonable_call = |arg: Expr| {
                let mut call = Expr::new(
                    expr.span,
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            expr.span,
                            ExprNode::Const {
                                path: vec![
                                    crate::ident::Symbol::from("ActiveSupport"),
                                    crate::ident::Symbol::from("JSON"),
                                ],
                            },
                        )),
                        method: crate::ident::Symbol::from("jsonable"),
                        args: vec![arg],
                        block: None,
                        parenthesized: true,
                    },
                );
                call.ty = Some(ty.clone());
                call
            };
            // When the app defines a custom `def as_json`, an untyped container
            // read (`items[0].as_json`, `fetch(...).as_json`, `dig(...).as_json`)
            // may hold an app object with its own serializer; dispatch to it if
            // `respond_to?(:as_json)` before falling back to `ActiveSupport::JSON.jsonable`.
            if open_only && custom_as_json {
                let tmp = crate::ident::Symbol::from("__rh_as_json_recv");
                let assign = Expr::new(
                    expr.span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: tmp.clone() },
                        value: r.clone(),
                    },
                );
                let tmp_ref = || Expr::new(expr.span, ExprNode::Var { id: crate::ident::VarId(0), name: tmp.clone() });
                let responds = Expr::new(
                    expr.span,
                    ExprNode::Send {
                        recv: Some(tmp_ref()),
                        method: crate::ident::Symbol::from("respond_to?"),
                        args: vec![Expr::new(
                            expr.span,
                            ExprNode::Lit {
                                value: crate::expr::Literal::Sym { value: crate::ident::Symbol::from("as_json") },
                            },
                        )],
                        block: None,
                        parenthesized: true,
                    },
                );
                let direct = Expr::new(
                    expr.span,
                    ExprNode::Send {
                        recv: Some(tmp_ref()),
                        method: crate::ident::Symbol::from("as_json"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                );
                let mut branch = Expr::new(
                    expr.span,
                    ExprNode::If {
                        cond: responds,
                        then_branch: direct,
                        else_branch: jsonable_call(tmp_ref()),
                    },
                );
                branch.ty = Some(ty);
                let mut seq = Expr::new(expr.span, ExprNode::Seq { exprs: vec![assign, branch] });
                seq.ty = Some(Ty::Untyped);
                Some(seq)
            } else {
                Some(jsonable_call(r.clone()))
            }
        }
        // ActiveSupport's deep transforms on a typed Hash, block kept:
        // `ActiveSupport.deep_transform_values!(h) { |v| … }`.
        ExprNode::Send { recv: Some(r), method, args, block: Some(block), .. }
            if matches!(r.ty.as_ref(), Some(Ty::Hash { .. })) && is_deep_transform(method.as_str(), args, Some(block)) =>
        {
            Some(deep_transform_call(expr.span, r, method.as_str(), block, expr.ty.clone()))
        }
        // The deep form over a typed Hash whose values may nest (the
        // scalar one is the shallow `symbolize_keys`, below).
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "deep_symbolize_keys"
                && args.is_empty()
                && matches!(r.ty.as_ref(), Some(Ty::Hash { value, .. }) if !is_scalar(value)) =>
        {
            let mut call = active_support_call(expr.span, "deep_symbolize_keys", r.clone());
            call.ty = Some(Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) });
            Some(call)
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if let Some(ty) = r.ty.as_ref()
                .and_then(|recv| crate::analyze::hash_keys::deep_stringify_keys(recv, method, args)) =>
        {
            let mut call = active_support_call(expr.span, "deep_stringify_keys", r.clone());
            call.ty = Some(ty);
            Some(call)
        }
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "stringify_keys" && args.is_empty() =>
        {
            match r.ty.as_ref() {
                // On CRuby/JRuby (`preserve_native_keys`), keep `.stringify_keys`
                // rather than erasing it on a `Hash[String, _]` type: an untyped
                // value's `.to_h` may carry symbol keys at runtime, and Rails'
                // `stringify_keys` also returns a distinct Hash copy.
                Some(Ty::Hash { key, .. }) if **key == Ty::Str && !preserve_native_keys => Some(r.clone()),
                Some(Ty::Hash { key, value }) if **key == Ty::Sym => {
                    let value = value.clone();
                    let mut call = active_support_call(expr.span, "stringify_keys", r.clone());
                    call.ty = Some(Ty::Hash { key: std::sync::Arc::new(Ty::Str), value });
                    Some(call)
                }
                _ => None,
            }
        }
        // Not every `deep_symbolize_keys`: only a receiver whose values cannot be hashes, where the deep form is the shallow one.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if matches!(method.as_str(), "symbolize_keys" | "symbolize_keys!" | "deep_symbolize_keys")
                && args.is_empty()
                && (method.as_str() != "deep_symbolize_keys"
                    || matches!(r.ty.as_ref(), Some(Ty::Hash { value, .. }) if is_scalar(value))) =>
        {
            // `Result#first` answers `Hash[String, _]?`; a nil there
            // raises on either spelling, so the nilable form counts.
            let hash_ty = match r.ty.as_ref() {
                Some(Ty::Union { variants }) => {
                    let non_nil: Vec<&Ty> = variants.iter().filter(|v| **v != Ty::Nil).collect();
                    if non_nil.len() == 1 { Some(non_nil[0]) } else { None }
                }
                other => other,
            };
            match hash_ty {
                Some(Ty::Hash { key, .. }) if **key == Ty::Sym && matches!(r.ty, Some(Ty::Hash { .. })) && !(preserve_native_keys && method.as_str() == "symbolize_keys") => {
                    Some(r.clone())
                }
                // A String-keyed receiver: the real conversion, through
                // `ActiveSupport.symbolize_keys` (runtime/ruby/
                // active_support_ext.rb) — a new hash, as Rails' non-bang
                // form answers. The bang form mutates its receiver in
                // place, which the new hash can stand in for only when
                // nothing reads the receiver again: a TEMPORARY
                // (`exec_query(sql).first.symbolize_keys!`). On a local
                // or ivar it stays put.
                Some(Ty::Hash { key, value }) if **key == Ty::Str => {
                    let bang = method.as_str().ends_with('!');
                    let named = matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. });
                    if bang && named {
                        None
                    } else {
                        let value = value.clone();
                        let mut call = Expr::new(
                            expr.span,
                            ExprNode::Send {
                                recv: Some(Expr::new(
                                    expr.span,
                                    ExprNode::Const { path: vec![crate::ident::Symbol::from("ActiveSupport")] },
                                )),
                                method: crate::ident::Symbol::from("symbolize_keys"),
                                args: vec![r.clone()],
                                block: None,
                                parenthesized: true,
                            },
                        );
                        call.ty = Some(Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value });
                        Some(call)
                    }
                }
                _ => None,
            }
        }
        // A scalar `Hash#to_query` is `ViewHelpers.to_query`. Nested
        // values stay on the ruby-family reopen, which sorts and
        // brackets them.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "to_query" && args.is_empty() && scalar_hash(r.ty.as_ref()) =>
        {
            let mut call = Expr::new(
                expr.span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        expr.span,
                        ExprNode::Const {
                            path: vec![
                                crate::ident::Symbol::from("ActionView"),
                                crate::ident::Symbol::from("ViewHelpers"),
                            ],
                        },
                    )),
                    method: crate::ident::Symbol::from("to_query"),
                    args: vec![r.clone()],
                    block: None,
                    parenthesized: true,
                },
            );
            call.ty = Some(Ty::Str);
            Some(call)
        }
        // Every other zero-arg `to_query`: a Hash whose values may nest,
        // or a receiver inference could not type
        // (`request.query_parameters.deep_dup.to_query`). The walk is
        // `ActiveSupport.to_query` (runtime/ruby/active_support_ext.rb),
        // Rails' own grammar and ordering, so the result is the same
        // bytes on every target. `to_query(key)` is the Object / Array /
        // nil form and keeps refusing.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "to_query"
                && args.is_empty()
                && matches!(r.ty.as_ref(), None | Some(Ty::Var { .. } | Ty::Untyped | Ty::Hash { .. })) =>
        {
            let mut call = active_support_call(expr.span, "to_query", r.clone());
            call.ty = Some(Ty::Str);
            Some(call)
        }
        // Active Support's `Hash#extract!`: `ActiveSupport.hash_extract!(h,
        // keys)`, which removes the named keys present in `h` and answers
        // them as a new Hash in argument order. A receiver typed as a
        // Hash always qualifies; one with no static type
        // (`model.attributes.extract!(*fields)` with `model` untyped) only
        // on the targets that ship the helper, which sends any value
        // other than a plain Hash its own `extract!`. Strong params'
        // `extract!` (`lower::params_permit`) and Jbuilder's
        // `json.extract!` are other methods and keep their calls.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "extract!"
                && !refused
                && !args.iter().any(keyword_shaped)
                && !rooted_in_params(r)
                && !matches!(&*r.node, ExprNode::Var { name, .. } if name.as_str() == "json")
                && (hash_ty_of(r.ty.as_ref()).is_some() || (untyped_guard && is_open(r.ty.as_ref()))) =>
        {
            let keys = extract_keys(args);
            let mut call = active_support_call(expr.span, "hash_extract!", r.clone());
            if let ExprNode::Send { args: slot, .. } = &mut *call.node {
                slot.push(keys);
            }
            call.ty = match hash_ty_of(r.ty.as_ref()) {
                Some(hash) => Some(hash.clone()),
                None => expr.ty.clone(),
            };
            Some(call)
        }
        _ => None,
    };
    if let Some(mut r) = replacement {
        r.decisions |= splat;
        *expr = r;
    }
}

/// The keys an `extract!` call names, as the one Array the helper takes,
/// written with the call's own arguments: `extract!("a", *fields)` passes
/// `["a", *fields]`. The splats stay splats, so a splatted nil names no key
/// and a splatted String one, as they do in the call.
fn extract_keys(args: &[Expr]) -> Expr {
    let span = args.first().map_or_else(crate::span::Span::synthetic, |a| a.span);
    let elem = match args.first().and_then(|a| a.ty.clone()) {
        Some(first)
            if args.iter().all(|a| a.ty.as_ref() == Some(&first) && !matches!(&*a.node, ExprNode::Splat { .. })) =>
        {
            first
        }
        _ => Ty::Untyped,
    };
    let mut list = Expr::new(span, ExprNode::Array { elements: args.to_vec(), style: Default::default() });
    list.ty = Some(Ty::Array { elem: std::sync::Arc::new(elem) });
    list
}

/// A keyword argument, or a `**h` that `lower::forwarding` made positional:
/// `extract!(**opts)` passes no key for an empty `opts`, which an Array
/// of the arguments cannot say, so such a call keeps its own form.
fn keyword_shaped(arg: &Expr) -> bool {
    matches!(&*arg.node, ExprNode::KeywordSplat { .. } | ExprNode::Hash { kwargs: true, .. })
        || arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0
}

/// A receiver read from the request's params (`params`, `@params`,
/// `params.require(:a)`, `params[:a]`): strong params' `extract!`, which
/// `lower::params_permit` owns.
pub(super) fn rooted_in_params(e: &Expr) -> bool {
    if matches!(e.ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "ActionController::Parameters") {
        return true;
    }
    match &*e.node {
        ExprNode::Send { recv: None, method, args, .. } => method.as_str() == "params" && args.is_empty(),
        ExprNode::Ivar { name } => name.as_str() == "params",
        ExprNode::Send { recv: Some(r), .. } => rooted_in_params(r),
        _ => false,
    }
}

/// The Hash a receiver is typed as, alone or beside nil.
fn hash_ty_of(ty: Option<&Ty>) -> Option<&Ty> {
    match ty {
        Some(hash @ Ty::Hash { .. }) => Some(hash),
        Some(Ty::Union { variants }) => {
            let mut non_nil = variants.iter().filter(|v| **v != Ty::Nil);
            match (non_nil.next(), non_nil.next()) {
                (Some(hash @ Ty::Hash { .. }), None) => Some(hash),
                _ => None,
            }
        }
        _ => None,
    }
}

fn scalar_hash(ty: Option<&Ty>) -> bool {
    match ty {
        Some(Ty::Hash { value, .. }) => is_scalar(value),
        Some(Ty::Union { variants }) => {
            let hashes: Vec<&Ty> = variants.iter().filter(|v| matches!(v, Ty::Hash { .. })).collect();
            hashes.len() == 1
                && scalar_hash(hashes.first().copied())
                && variants.iter().all(|v| matches!(v, Ty::Hash { .. } | Ty::Nil))
        }
        _ => false,
    }
}

fn is_scalar(ty: &Ty) -> bool {
    match ty {
        Ty::Str | Ty::Sym | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil | Ty::Time => true,
        // An empty literal is an open variable, not a nested hash. The
        // ruby emit has no `Hash#to_query` of its own, so leaving that
        // call ungrounded is a missing method. A value typed `Untyped`
        // can still be a Hash or an Array, and that stays on the
        // dynamic path.
        Ty::Var { .. } => true,
        Ty::Union { variants } => variants.iter().all(is_scalar),
        _ => false,
    }
}

fn active_support_call(span: crate::span::Span, method: &str, arg: Expr) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(
                span,
                ExprNode::Const { path: vec![crate::ident::Symbol::from("ActiveSupport")] },
            )),
            method: crate::ident::Symbol::from(method),
            args: vec![arg],
            block: None,
            parenthesized: true,
        },
    )
}

#[cfg(test)]
mod as_json_tests {
    use super::rewrite_node;
    use crate::expr::{Expr, ExprNode};
    use crate::ident::Symbol;
    use crate::span::Span;
    use crate::ty::Ty;

    fn as_json_on_params(params_ty: Option<Ty>) -> Expr {
        let mut params = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: None, method: Symbol::from("params"), args: vec![], block: None, parenthesized: false },
        );
        params.ty = params_ty;
        let mut call = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(params),
                method: Symbol::from("as_json"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        rewrite_node(&mut call, true);
        call
    }

    fn is_jsonable(e: &Expr) -> bool {
        matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == "jsonable")
    }

    /// A `params` reader the analyzer typed as something other than a
    /// Hash (a model's own `params` String, say) is not the request's
    /// params: its `as_json` is left alone.
    #[test]
    fn a_params_reader_typed_as_a_string_is_not_the_request_params() {
        let call = as_json_on_params(Some(Ty::Str));
        assert!(!is_jsonable(&call), "{call:?}");
        assert!(call.ty.is_none(), "stamped {:?}", call.ty);
        let other = Ty::Class { id: crate::ident::ClassId(Symbol::from("Gadget")), args: vec![].into() };
        assert!(!is_jsonable(&as_json_on_params(Some(other))));
    }

    #[test]
    fn the_request_params_untyped_or_hash_are_grounded() {
        let parameters = Ty::Class {
            id: crate::ident::ClassId(Symbol::from("ActionController::Parameters")),
            args: vec![].into(),
        };
        for ty in [
            None,
            Some(Ty::Untyped),
            Some(Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) }),
            Some(parameters),
        ] {
            assert!(is_jsonable(&as_json_on_params(ty.clone())), "{ty:?}");
        }
    }
}
