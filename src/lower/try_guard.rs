//! `recv.try(:m)` guards DEFINEDNESS, not nilness.
//!
//! ActiveSupport:
//!
//! ```ruby
//! def try(method_name = nil, *args, &b)
//!   if method_name.nil? ... elsif respond_to?(method_name)
//!     public_send(method_name, *args, &b)
//!   end
//! end
//! ```
//!
//! (plus `NilClass#try`, which answers nil for everything). Ingest used
//! to ground it to `recv && recv.m` — the `&.` desugar. The two agree
//! exactly when the receiver either is nil or DOES define the method,
//! which is most sites and not all:
//!
//! ```ruby
//! # campfire's own turbo_test_helper, over [room, :messages]
//! streambles.collect { |s| s.try(:to_gid_param) || s }.join(":")
//! ```
//!
//! `:messages` is not nil and answers no `to_gid_param`, so Rails
//! returns nil and takes the `|| s` arm. The nil guard called it and
//! raised — `undefined method 'to_gid_param' for an instance of Symbol`
//! — which is campfire's `test_creating_a_message_broadcasts_the_
//! message_to_the_room`, the app's own assertion of the behaviour
//! `scripts/campfire-cable-walk` demonstrates.
//!
//! `respond_to?` IS THE ONE ANSWER THIS PIPELINE CANNOT EMIT — a
//! runtime dispatch question, and the strict targets compile the test
//! tree too. What it CAN do is ask the tree which classes define the
//! name, because that set is closed:
//!
//! * every class descending from a common ancestor `B` defines it, and
//!   nothing outside does -> `recv.is_a?(B) ? recv.m : nil`
//! * a handful of unrelated classes define it -> the same, over a
//!   disjunction
//! * nothing in the tree defines it -> the call can only ever answer
//!   nil, so fold to `nil`
//! * too many unrelated definers to name -> keep the nil guard, and say
//!   so in the ledger rather than emit a twenty-arm `is_a?` chain
//!
//! WHY THE NARROWING IS SAFE WHERE THE NIL GUARD WAS NOT: `nil.is_a?(B)`
//! is false, so a nil receiver still answers nil — the narrowing does
//! everything the nil guard did, and answers nil for the non-nil
//! receiver that does not define the method instead of raising on it.
//!
//! The bound that keeps this honest is that `m` is a LITERAL at every
//! corpus site (`:username`, `"is_moderator"`). A computed method name
//! is left as a plain `try` send for the analyzer to report.
//!
//! WHERE IT RUNS (`fused::apply_fused_context_rewrites`): every body the
//! ingest desugar this pass replaced reached, or a site keeps a raw
//! `.try(` that no target's runtime defines. That includes the test tree,
//! where for this pass the whole demand is — campfire's single `try`
//! site is in `turbo_test_helper.rb`, spliced into every test class that
//! asserts a broadcast; the app tree has none at all — and the views:
//! lobsters' layout (`<body data-username='<%= @user.try(:username) %>'>`)
//! reached the Ruby lane as `user.try(:username)`, and every request
//! raised `undefined method 'try' for nil` before the page rendered —
//! seven of its view files, and the AOT lane refused the same site as a
//! non-bool condition.

use crate::det::{HashMap, HashSet};

use crate::app::App;
use crate::dialect::MethodReceiver;
use crate::expr::{BoolOpKind, BoolOpSurface, Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

/// Past this many unrelated definers, `is_a?` arms stop being an
/// improvement on the nil guard and start being noise. The widest real set
/// (`to_gid_param`, on every model) collapses to one arm through its common
/// base, plus one per model that has none: campfire's `Opengraph::Location`,
/// `Opengraph::Metadata` and `ActionText::Attachment::OpengraphEmbed` are
/// models descending from nothing, so its cover is four.
const MAX_ARMS: usize = 4;

/// `a << k: 1` and `o.opts = k: 1` do not parse: a writer's or an operator's keywords are the Hash it is handed.
fn takes_no_keywords(name: &str) -> bool {
    name != "[]" && (name.ends_with('=') || !name.starts_with(|c: char| c.is_alphabetic() || c == '_'))
}

/// A call's keywords as a Hash of their own, for where they are no longer its arguments: `a: 1` is `{ a: 1 }`, and
/// `**opts` a new Hash, not `opts` itself, which may be nil and which a later write must not reach.
pub(crate) fn keywords_as_hash(mut arg: Expr) -> Expr {
    let splatted = arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0 || matches!(&*arg.node, ExprNode::KeywordSplat { .. });
    // `**h, a: 1` was already written as the new Hash of a `merge`.
    let merged = matches!(&*arg.node, ExprNode::Send { recv: Some(_), method, .. } if method.as_str() == "merge");
    if splatted && !merged {
        let empty = Expr::new(arg.span, ExprNode::Hash { entries: Vec::new(), kwargs: false });
        return Expr::new(
            arg.span,
            ExprNode::Send { recv: Some(empty), method: Symbol::from("merge"), args: vec![arg], block: None, parenthesized: true },
        );
    }
    arg.decisions &= !crate::expr::ERASED_KEYWORD_SPLAT;
    if let ExprNode::Hash { kwargs, .. } = &mut *arg.node {
        *kwargs = false;
    }
    arg
}

/// The values a call argument evaluates, each of which can be bound to a local ahead of the call. Keywords and splats
/// stay at the call: `x = title: "t"` does not parse, and a Hash bound whole would reach `def m(title:)` as a
/// positional argument. Beside each value, whether it is a `*list`.
fn argument_values(arg: &mut Expr) -> Vec<(bool, &mut Expr)> {
    let held_whole = !matches!(
        &*arg.node,
        ExprNode::Hash { kwargs: true, .. }
            | ExprNode::Splat { .. }
            | ExprNode::KeywordSplat { .. }
            | ExprNode::ForwardArgs
            | ExprNode::ForwardKeywords
            | ExprNode::ForwardKeywordsWithPairs { .. }
    );
    if held_whole {
        return vec![(false, arg)];
    }
    match &mut *arg.node {
        ExprNode::Hash { entries, .. } | ExprNode::ForwardKeywordsWithPairs { entries } => {
            entries.iter_mut().flat_map(|(key, value)| [(false, key), (false, value)]).collect()
        }
        ExprNode::Splat { value } => vec![(true, value)],
        ExprNode::KeywordSplat { value } => vec![(false, value)],
        _ => Vec::new(),
    }
}

pub(crate) fn rewrite_node(
    expr: &mut Expr,
    definers: &HashMap<Symbol, HashSet<Symbol>>,
    parents: &HashMap<Symbol, Symbol>,
    dynamic_respond_to: bool,
) {
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*expr.node else {
        return;
    };
    if method.as_str() != "try" && method.as_str() != "try!" {
        return;
    }
    // `try!` raises where `try` returns nil, so it is ALREADY the nil
    // guard's semantics for a missing method — leave it to the desugar
    // below rather than narrowing it into a silent nil.
    let bang = method.as_str() == "try!";
    if block.is_some() {
        return;
    }
    let Some(name) = args.first().and_then(literal_name) else { return };

    let recv = recv.clone();
    let mut rest: Vec<Expr> = args.iter().skip(1).cloned().collect();
    if takes_no_keywords(name.as_str()) {
        rest = rest.into_iter().map(keywords_as_hash).collect();
    }
    let span = expr.span;
    // The analyzer typed the `try` itself — precisely, as `m`'s answer
    // or nil, when the registry knows `m` on the receiver's class. The
    // call this desugars to inherits that type: a Send built here with
    // none would read, at the post-lowering diagnose, as a dispatch
    // that failed on a typed receiver — which is how the Action Text
    // blob partial's `blob.try(:caption)` turned into a transpile error
    // on an app `check` had passed clean. A gradual `try` stays
    // untyped, so the ledger still counts it.
    let try_ty = expr.ty.clone().filter(|t| !matches!(t, Ty::Untyped));
    let has_call_args = !rest.is_empty();
    let mut call = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(recv.clone()),
            method: name.clone(),
            args: rest,
            block: None,
            parenthesized: true,
        },
    );
    call.ty = try_ty.clone();

    // Evaluate non-trivial `try` arguments before any availability check on
    // CRuby/JRuby so side effects (`card.try(:missing, counter += 1)`) run
    // eagerly as Ruby method call evaluation requires.
    let mut arg_binds: Vec<Expr> = Vec::new();
    if !bang && dynamic_respond_to {
        if let ExprNode::Send { args: call_args, .. } = &mut *call.node {
            let mut values: Vec<(bool, &mut Expr)> = call_args.iter_mut().flat_map(argument_values).collect();
            let fixed = |e: &Expr| matches!(&*e.node, ExprNode::Lit { .. } | ExprNode::SelfRef);
            let cheap = |e: &Expr| fixed(e) || matches!(&*e.node, ExprNode::Var { .. } | ExprNode::Ivar { .. });
            // A variable read ahead of a bound value is bound too: `try(:m, @n, @n += 1)` hands over the `@n` of before.
            let last = values.iter().rposition(|(_, value)| !cheap(value));
            for (idx, (is_list, arg)) in values.iter_mut().enumerate() {
                let stays = fixed(arg) || last.is_none_or(|last| idx > last);
                if !stays {
                    // Not by the start alone, which `a.try(:b, x).try(:c, y)` gives both of its calls.
                    let tmp = Symbol::from(format!("__rh_try_arg_{}_{}_{}", span.start, span.end, idx));
                    let mut read = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: tmp.clone() });
                    // A `**` the shared lowering erased is written back at the call, not on the bound value.
                    read.decisions = arg.decisions & crate::expr::ERASED_KEYWORD_SPLAT;
                    arg.decisions &= !crate::expr::ERASED_KEYWORD_SPLAT;
                    let mut orig = std::mem::replace(&mut **arg, read);
                    // `*list` copies the list where it stands: `try(:m, *list, list.shift)` hands over all of it.
                    if *is_list && last.is_some_and(|last| idx < last) {
                        let ty = orig.ty.clone();
                        let elements = vec![Expr::new(span, ExprNode::Splat { value: orig })];
                        orig = Expr::new(span, ExprNode::Array { elements, style: Default::default() });
                        orig.ty = ty;
                    }
                    arg_binds.push(Expr::new(
                        span,
                        ExprNode::Assign {
                            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: tmp },
                            value: orig,
                        },
                    ));
                }
            }
        }
    }

    // Not narrowed to the definers this pass can see when Ruby's own classes define the name too: lobsters' `current_vote.try(:[], :vote)` holds `{vote: 1}` or a `Vote` (whose `[]` is the runtime's), and `is_a?(CommentVoteHydrator)` answered nil for both.
    let ruby_answers = !crate::ruby_core::instance_methods::core_value_definers(name.as_str()).is_empty();
    let answerers = core_value_answerers(name.as_str());
    let core_receiver = every_object_answers(name.as_str())
        || recv.ty.as_ref().map_or(ruby_answers, |ty| may_hold_one_of(ty, &answerers, ruby_answers));
    let arms = if bang || core_receiver { None } else { narrowing(&name, definers, parents) };
    // Not the app's definers alone where the receiver's class is not known: a runtime object answers the name too
    // (Devise's `Rails.application.config.try(:relative_url_root)`), which `is_a?(Devise::FailureApp)` answered nil for.
    let arms = match arms {
        Some(mut arms) if !arms.is_empty() && recv.ty.as_ref().is_none_or(|t| matches!(t, Ty::Untyped | Ty::Var { .. })) => {
            let mut runtime: Vec<Symbol> = runtime_definers(name.as_str()).into_iter().filter(|c| !arms.contains(c)).collect();
            runtime.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            arms.extend(runtime);
            (arms.len() <= MAX_ARMS).then_some(arms)
        }
        other => other,
    };
    // Not the app's definers alone on a union some of whose core values answer: `Array | Integer` with `push` would
    // answer nil for the Array, where Rails pushes.
    // Not capped at MAX_ARMS: the core arms are a handful at most, and the nil guard a cap fell back to would call
    // the name on the variant that does not answer.
    let arms = match arms {
        Some(mut arms) if !arms.is_empty() => {
            let core: Vec<&'static str> = match recv.ty.as_ref() {
                Some(Ty::Union { variants }) => variants.iter().flat_map(core_classes_of).collect(),
                Some(ty) => core_classes_of(ty),
                None => Vec::new(),
            };
            for class in core.into_iter().filter(|class| answerers.contains(class)) {
                let class = Symbol::from(class);
                if !arms.contains(&class) {
                    arms.push(class);
                }
            }
            Some(arms)
        }
        other => other,
    };
    let mut replaced = match arms {
        // Nothing in the tree defines it and it is not `try!`: the only
        // answer `try` can give is nil. Folding rather than emitting a
        // call that cannot resolve — the same rule the rest of the
        // pipeline follows for a send with no receiver to dispatch on.
        Some(arms) if arms.is_empty() => Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
        Some(arms) => {
            let is_cheap = matches!(&*recv.node, ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef);
            let is_sql_alias_ident = {
                let mut chars = name.as_str().chars();
                chars
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            };
            fn may_be_ar_model(ty: Option<&Ty>) -> bool {
                match ty {
                    None | Some(Ty::Untyped | Ty::Var { .. } | Ty::SelfInstance) => true,
                    Some(Ty::Class { id, .. }) => !matches!(
                        id.0.as_str(),
                        "String" | "Symbol" | "Integer" | "Float" | "Numeric" | "Array" | "Hash" | "Regexp" | "Range"
                    ),
                    Some(Ty::Union { variants }) => variants
                        .iter()
                        .any(|v| !matches!(v, Ty::Nil) && may_be_ar_model(Some(v))),
                    _ => false,
                }
            }
            let add_dynamic_alias_branch = dynamic_respond_to
                && !core_receiver
                && !ruby_answers
                && answerers.is_empty()
                && !has_call_args
                && is_sql_alias_ident
                && may_be_ar_model(recv.ty.as_ref())
                && !arms.iter().any(|c| matches!(c.as_str(), "ApplicationRecord" | "ActiveRecord::Base"));
            if add_dynamic_alias_branch && !is_cheap {
                let held = Symbol::from(format!("__rh_try_{}", span.start));
                let read = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: held.clone() });
                let bind = Expr::new(
                    span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: held.clone() },
                        value: recv,
                    },
                );
                if let ExprNode::Send { recv: Some(r), .. } = &mut *call.node {
                    *r = read();
                    if let [klass] = arms.as_slice() {
                        r.ty = Some(Ty::Class { id: crate::ident::ClassId(klass.clone()), args: Vec::new().into() });
                    }
                }
                let test = arms
                    .into_iter()
                    .map(|klass| is_a(span, &read(), &klass))
                    .reduce(|l, r| {
                        Expr::new(
                            span,
                            ExprNode::BoolOp {
                                op: BoolOpKind::Or,
                                surface: BoolOpSurface::Symbol,
                                left: l,
                                right: r,
                            },
                        )
                    })
                    .expect("non-empty");
                let alias_cond = Expr::new(
                    span,
                    ExprNode::BoolOp {
                        op: BoolOpKind::And,
                        surface: BoolOpSurface::Symbol,
                        left: is_a(span, &read(), &Symbol::from("ActiveRecord::Base")),
                        right: Expr::new(
                            span,
                            ExprNode::Send {
                                recv: Some(read()),
                                method: Symbol::from("has_attribute?"),
                                args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: name.clone() } })],
                                block: None,
                                parenthesized: true,
                            },
                        ),
                    },
                );
                let alias_read = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(read()),
                        method: Symbol::from("[]"),
                        args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: name.clone() } })],
                        block: None,
                        parenthesized: false,
                    },
                );
                let else_alias = Expr::new(
                    span,
                    ExprNode::If {
                        cond: alias_cond,
                        then_branch: alias_read,
                        else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                    },
                );
                let guard = Expr::new(
                    span,
                    ExprNode::If {
                        cond: test,
                        then_branch: call,
                        else_branch: else_alias,
                    },
                );
                Expr::new(span, ExprNode::Seq { exprs: vec![bind, guard] })
            } else {
                // Under a one-class test the call's receiver IS that class:
                // the narrowing is the guard that makes the call resolve.
                if let ([klass], ExprNode::Send { recv: Some(r), .. }) = (arms.as_slice(), &mut *call.node) {
                    r.ty = Some(Ty::Class { id: crate::ident::ClassId(klass.clone()), args: Vec::new().into() });
                }
                let test = arms
                    .into_iter()
                    .map(|klass| is_a(span, &recv, &klass))
                    .reduce(|l, r| {
                        Expr::new(
                            span,
                            ExprNode::BoolOp {
                                op: BoolOpKind::Or,
                                surface: BoolOpSurface::Symbol,
                                left: l,
                                right: r,
                            },
                        )
                    })
                    .expect("non-empty");
                let else_branch = if add_dynamic_alias_branch {
                    let alias_cond = Expr::new(
                        span,
                        ExprNode::BoolOp {
                            op: BoolOpKind::And,
                            surface: BoolOpSurface::Symbol,
                            left: is_a(span, &recv, &Symbol::from("ActiveRecord::Base")),
                            right: Expr::new(
                                span,
                                ExprNode::Send {
                                    recv: Some(recv.clone()),
                                    method: Symbol::from("has_attribute?"),
                                    args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: name.clone() } })],
                                    block: None,
                                    parenthesized: true,
                                },
                            ),
                        },
                    );
                    let alias_read = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(recv),
                            method: Symbol::from("[]"),
                            args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: name.clone() } })],
                            block: None,
                            parenthesized: false,
                        },
                    );
                    Expr::new(
                        span,
                        ExprNode::If {
                            cond: alias_cond,
                            then_branch: alias_read,
                            else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                        },
                    )
                } else {
                    Expr::new(span, ExprNode::Lit { value: Literal::Nil })
                };
                Expr::new(
                    span,
                    ExprNode::If {
                        cond: test,
                        then_branch: call,
                        else_branch,
                    },
                )
            }
        }
        // On CRuby/JRuby, when no class in the app or runtime statically
        // defines `name` (e.g. a dynamically selected SQL alias such as
        // `card.try(:inbox_team_id)` exposed via `method_missing`), guard
        // with `respond_to?` instead of blindly calling `recv.name` so a
        // receiver lacking the dynamic attribute returns nil as Rails does.
        None if !bang
            && dynamic_respond_to
            && !definers.contains_key(&name)
            && !core_receiver
            && runtime_definers(name.as_str()).is_empty() =>
        {
            let sym = Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: name.clone() } });
            let is_cheap = matches!(&*recv.node, ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef);
            if is_cheap {
                let responds = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(recv.clone()),
                        method: Symbol::from("respond_to?"),
                        args: vec![sym],
                        block: None,
                        parenthesized: true,
                    },
                );
                let cond = Expr::new(
                    span,
                    ExprNode::BoolOp {
                        op: BoolOpKind::And,
                        surface: BoolOpSurface::Symbol,
                        left: recv,
                        right: responds,
                    },
                );
                Expr::new(
                    span,
                    ExprNode::If {
                        cond,
                        then_branch: call,
                        else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                    },
                )
            } else {
                let held = Symbol::from(format!("__rh_try_{}", span.start));
                let read = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: held.clone() });
                let bind = Expr::new(
                    span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: held.clone() },
                        value: recv,
                    },
                );
                if let ExprNode::Send { recv: Some(r), .. } = &mut *call.node {
                    *r = read();
                }
                let responds = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(read()),
                        method: Symbol::from("respond_to?"),
                        args: vec![sym],
                        block: None,
                        parenthesized: true,
                    },
                );
                let cond = Expr::new(
                    span,
                    ExprNode::BoolOp {
                        op: BoolOpKind::And,
                        surface: BoolOpSurface::Symbol,
                        left: read(),
                        right: responds,
                    },
                );
                let guard = Expr::new(
                    span,
                    ExprNode::If {
                        cond,
                        then_branch: call,
                        else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
                    },
                );
                Expr::new(span, ExprNode::Seq { exprs: vec![bind, guard] })
            }
        }
        // Unknown, or `try!`. The nil guard is what this has always
        // emitted and it is right whenever the receiver is nil or does
        // define the method.
        None => Expr::new(
            span,
            ExprNode::BoolOp {
                op: BoolOpKind::And,
                surface: BoolOpSurface::Symbol,
                left: recv,
                right: call,
            },
        ),
    };
    if !arg_binds.is_empty() {
        arg_binds.push(replaced);
        replaced = Expr::new(span, ExprNode::Seq { exprs: arg_binds });
    }
    // Whatever shape it took, the whole answers what the `try` did.
    if replaced.ty.is_none() {
        replaced.ty = try_ty;
    }
    *expr = replaced;
}

/// The runtime classes (`runtime/ruby`, which every target carries) whose instances answer `name`.
fn runtime_definers(name: &str) -> Vec<Symbol> {
    static TABLE: std::sync::OnceLock<HashMap<Symbol, Vec<Symbol>>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut files = Vec::new();
        let _ = crate::runtime_files::walk_into("runtime/ruby", "", &mut files);
        let mut out: HashMap<Symbol, Vec<Symbol>> = HashMap::default();
        for (_, source) in files.iter().filter(|(p, _)| p.ends_with(".rbs")) {
            let Ok(classes) = crate::rbs::parse_instance_method_names(source) else { continue };
            for (class, names) in classes {
                for method in names {
                    let owners = out.entry(method).or_default();
                    if !owners.contains(&class.0) {
                        owners.push(class.0.clone());
                    }
                }
            }
        }
        out
    });
    table.get(&Symbol::from(name)).cloned().unwrap_or_default()
}

/// Does every object answer `name`? Ruby's `Object`, and what ActiveSupport adds to it (`presence`, `to_param`): an
/// app class that defines its own is no reason to answer nil for the rest.
///
/// Of ActiveSupport's, only the names the emitted Ruby gives every object. Rails answers `7.try(:duplicable?)` too,
/// but the nil guard would call a `duplicable?` no emitted file defines on an Integer, and raise where the narrowing
/// to the app's definers answers nil.
fn every_object_answers(name: &str) -> bool {
    crate::ruby_core::instance_methods::object_answers(name) || super::active_support_instance_methods::emitted_object_answers(name)
}

/// The core value classes whose instances answer `name` in a Rails app, where not every object does: Ruby's own
/// (`Array#push`) and ActiveSupport's additions (`String#truncate`).
fn core_value_answerers(name: &str) -> Vec<&'static str> {
    let mut classes = crate::ruby_core::instance_methods::core_value_definers(name);
    for class in super::active_support_instance_methods::core_value_definers(name) {
        if !classes.contains(&class) {
            classes.push(class);
        }
    }
    classes
}

/// May a value of `ty` be an instance of one of `answerers`, the core value classes that answer the name asked?
///
/// A receiver known to be one core value is asked about its OWN class: a Hash holds no `push`, though an Array does,
/// so `hash.try(:push)` is nil in Rails, where the nil guard called `push` on the Hash.
///
/// A type that does not say which core value it holds (`Object`, a gradual one) answers `unknown`, which is whether
/// one of Ruby's own classes defines the name. ActiveSupport's additions do not count there: the nil guard calls the
/// name on whatever arrives, and the emitted runtime does not hold every one of them (`String#squish` is a lowering
/// that needs the String's type), so `other.try(:squish)` would raise where it answers nil today.
fn core_classes_of(ty: &Ty) -> Vec<&'static str> {
    match ty {
        Ty::Str => vec!["String"],
        Ty::Sym => vec!["Symbol"],
        Ty::Int => vec!["Integer"],
        Ty::Float => vec!["Float"],
        Ty::Array { .. } | Ty::Tuple { .. } => vec!["Array"],
        Ty::Hash { .. } | Ty::Record { .. } => vec!["Hash"],
        Ty::Class { id, .. } if id.0.as_str() == "Numeric" => vec!["Integer", "Float"],
        _ => Vec::new(),
    }
}

fn may_hold_one_of(ty: &Ty, answerers: &[&'static str], unknown: bool) -> bool {
    let is = |class: &str| answerers.contains(&class);
    match ty {
        Ty::Nil | Ty::SelfInstance | Ty::Relation { .. } | Ty::Date | Ty::Time => false,
        Ty::Str => is("String"),
        Ty::Sym => is("Symbol"),
        Ty::Int => is("Integer"),
        Ty::Float => is("Float"),
        Ty::Array { .. } | Ty::Tuple { .. } => is("Array"),
        Ty::Hash { .. } | Ty::Record { .. } => is("Hash"),
        Ty::Class { id, .. } => match id.0.as_str() {
            "Object" | "BasicObject" => unknown,
            // Not either one: a Numeric may be the one that does not answer.
            "Numeric" => is("Integer") && is("Float"),
            class => is(class),
        },
        // Not any variant: the call is made on whichever arrives, so `String | Integer` with `squish` would call it on 7.
        Ty::Union { variants } => {
            let mut held = variants.iter().filter(|variant| !matches!(variant, Ty::Nil)).peekable();
            held.peek().is_some() && held.all(|variant| may_hold_one_of(variant, answerers, unknown))
        }
        _ => unknown,
    }
}

/// The classes to test with `is_a?`, or None to keep the nil guard.
///
/// `Some(vec![])` means NOTHING defines the name — a distinct answer
/// from "give up", and the one that folds to nil.
fn narrowing(
    name: &Symbol,
    definers: &HashMap<Symbol, HashSet<Symbol>>,
    parents: &HashMap<Symbol, Symbol>,
) -> Option<Vec<Symbol>> {
    let Some(set) = definers.get(name) else {
        // The name is defined nowhere in the tree. It may still be a
        // RUNTIME method (`to_param`, `strip`) — this pass only sees app
        // classes — so folding to nil here would be wrong for exactly
        // the methods the runtime supplies. Keep the guard.
        return None;
    };
    if set.is_empty() {
        return None;
    }
    // COVER the set with as few `is_a?` tests as possible: for each
    // definer, climb to the HIGHEST ancestor all of whose descendants
    // also define the name, and dedupe.
    //
    // One base is the common case and not the only one. campfire's
    // `to_gid_param` is on all fifteen models, thirteen of which
    // descend from `ApplicationRecord` — and `Opengraph::Location` and
    // `Opengraph::Metadata` descend from nothing at all, so a
    // single-base rule found no ancestor and gave up on a set it could
    // have covered in three tests.
    //
    // Climbing is what keeps the test from being too WIDE:
    // `ApplicationRecord` is right for `to_gid_param` and would be
    // badly wrong for `username`, where Room descends from the same
    // base and answers nothing.
    let mut cover: Vec<Symbol> = Vec::new();
    for klass in set {
        let base = highest_safe_ancestor(klass, set, parents);
        if !cover.contains(&base) {
            cover.push(base);
            // The cover only grows, so once it is past the bound the
            // answer is already "keep the nil guard"; stopping here keeps
            // the climb from costing |set|^2 per site.
            if cover.len() > MAX_ARMS {
                return None;
            }
        }
    }
    // Deterministic emit: a HashSet's iteration order is not.
    cover.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    Some(cover)
}

/// The furthest ancestor of `klass` that is still SAFE to test: every
/// class in the tree descending from it ANSWERS the name, by defining
/// it or by inheriting it from something that does. Falls back to
/// `klass` itself, which is always safe.
///
/// RESPONDS, not DEFINES, and the distinction is the whole of STI.
/// `to_gid_param` is synthesized on `Room` and not on `Rooms::Open`,
/// which inherits it; asking about definition alone made
/// `ApplicationRecord` look unsafe, nothing climbed, and a set that
/// covers in three tests came out as fifteen.
///
/// An ancestor that itself DEFINES the name (is in `set`) is therefore
/// always safe: it is on the ancestry of each of its descendants, so
/// each one inherits the method from it. Being in `set` is the whole
/// test. Re-checking "every descendant answers" for each such ancestor
/// could only say yes, at |set| * |classes| * depth^2 per `try` site.
fn highest_safe_ancestor(
    klass: &Symbol,
    set: &HashSet<Symbol>,
    parents: &HashMap<Symbol, Symbol>,
) -> Symbol {
    let mut best = klass.clone();
    for ancestor in ancestry(klass, parents) {
        if set.contains(&ancestor) {
            best = ancestor;
        }
    }
    best
}

/// `[self, parent, grandparent, …]`, stopping at a name the tree does
/// not define (`ActiveRecord::Base` is the runtime's, not an app
/// class, so the chain ends before it).
fn ancestry(name: &Symbol, parents: &HashMap<Symbol, Symbol>) -> Vec<Symbol> {
    let mut out = vec![name.clone()];
    let mut cur = name.clone();
    // A malformed tree with a parent cycle must not hang the compiler.
    let mut seen = HashSet::default();
    while let Some(p) = parents.get(&cur) {
        if !seen.insert(p.clone()) {
            break;
        }
        out.push(p.clone());
        cur = p.clone();
    }
    out
}

fn is_a(span: crate::span::Span, recv: &Expr, klass: &Symbol) -> Expr {
    let path: Vec<Symbol> = klass.as_str().split("::").map(Symbol::from).collect();
    let mut test = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(recv.clone()),
            method: Symbol::from("is_a?"),
            args: vec![Expr::new(span, ExprNode::Const { path })],
            block: None,
            parenthesized: true,
        },
    );
    // Typed here because no analysis pass runs after this one: an
    // untyped Send over a typed (often nullable) receiver reads, at the
    // post-lowering diagnose, as a dispatch that failed. `is_a?` answers
    // a Bool on every receiver, nil included.
    test.ty = Some(Ty::Bool);
    test
}

/// Methods the pipeline SYNTHESIZES onto every model, which this pass
/// cannot see because it runs first.
///
/// `to_gid_param` is pushed by `lower::broadcasts::push_to_gid_param`
/// from `model_to_library`, i.e. at emit-prep time, well after the
/// post-analyze passes. Without this the one `try` site in the corpus
/// reads as "nothing defines that name" and keeps the nil guard — which
/// is the bug.
///
/// A second copy of a one-item list, and it is guarded the way
/// `RUNTIME_MIXIN_TARGETS` is: `tests/try_guard.rs` fails if
/// `lower::broadcasts` stops synthesizing it. Adding an entry here
/// without the method actually being universal would narrow a `try` to
/// a class that does not answer, so the guard is not optional.
const SYNTHESIZED_ON_EVERY_MODEL: [&str; 1] = ["to_gid_param"];

/// method name -> the app classes defining it as an INSTANCE method.
///
/// A model answers more than its `def`s: Rails generates a reader for
/// every column, every `attr_*`, and every association. Leaving those out
/// made `@user.try(:username)` in lobsters' layout narrow to the one class
/// that spelled the name as a method (`ModNote`, through a `delegate`),
/// so a logged-in `User` rendered `data-username=''`.
pub(crate) fn collect_definers(app: &App) -> HashMap<Symbol, HashSet<Symbol>> {
    let mut out: HashMap<Symbol, HashSet<Symbol>> = HashMap::default();
    for m in &app.models {
        let owner = m.name.0.clone();
        let mut define = |name: &Symbol| {
            out.entry(name.clone()).or_default().insert(owner.clone());
        };
        for name in SYNTHESIZED_ON_EVERY_MODEL {
            define(&Symbol::from(name));
        }
        for name in m.attributes.fields.keys() {
            define(name);
        }
        if let Some(table) = app.schema.tables.get(&m.table.0) {
            for column in &table.columns {
                define(&column.name);
            }
        }
        for item in &m.body {
            match item {
                crate::dialect::ModelBodyItem::Method { method, .. }
                    if matches!(method.receiver, MethodReceiver::Instance) =>
                {
                    define(&method.name);
                }
                crate::dialect::ModelBodyItem::Association { assoc, .. } => define(assoc.name()),
                _ => {}
            }
        }
    }
    for lc in &app.library_classes {
        let owner = lc.name.0.clone();
        for method in lc.methods() {
            if matches!(method.receiver, MethodReceiver::Instance) {
                out.entry(method.name.clone()).or_default().insert(owner.clone());
            }
        }
    }
    out
}

/// class -> superclass, over models and library classes both.
pub(crate) fn collect_parents(app: &App) -> HashMap<Symbol, Symbol> {
    let mut out = HashMap::default();
    for m in &app.models {
        if let Some(p) = &m.parent {
            out.insert(m.name.0.clone(), p.0.clone());
        }
    }
    for lc in &app.library_classes {
        if let Some(p) = &lc.parent {
            out.insert(lc.name.0.clone(), p.0.clone());
        }
    }
    out
}

fn literal_name(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}
