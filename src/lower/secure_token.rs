//! `has_secure_token` — Rails' macro that fills a string column with a
//! generated unique token, synthesized in the shared model lowering
//! (all targets): a `before_create` default plus `regenerate_<attr>`.
//!
//! A DROPPED declaration here is not an absent method, it is a WRONG
//! COLUMN VALUE. campfire's `Session` declares `has_secure_token`, the
//! table has a UNIQUE index on `sessions.token`, and this runtime's
//! storage defaults a string slot to `""` — so with the macro
//! unclaimed the first session saved fine and the second died on
//! `UNIQUE constraint failed: sessions.token`, two test files' first
//! failure and a landmine under every future test that signs in twice.
//! That is the shape the unsupported-diagnostic ledger exists to
//! surface, and this is the entry coming off it.
//!
//! **Generator**: `SecureRandom.alphanumeric(<length>)` rather than
//! Rails' `SecureRandom.base58`, which is not core Ruby — it arrives
//! with `active_support/core_ext/securerandom`, and the emitted app
//! does not load ActiveSupport. `alphanumeric` is core, is already
//! carried by every target (campfire's own `Account::Joinable` and
//! `User::Bot` call it verbatim), and answers the same contract: a
//! random string of the declared length. The alphabet differs from
//! Rails'; the length does not.
//!
//! **Divergence, deliberate**: Rails 7.1+ defaults to `on:
//! :initialize`, so `Session.new.token` is already populated. Here the
//! token is filled in `before_create`, so it is readable from the
//! moment the record is SAVED. Every corpus call site reads the token
//! after a save (that is what a session token is for). `on: :create`
//! is exactly this lowering; `on: :initialize` gets it too rather than
//! silently keeping half of Rails' default, and the gap is recorded in
//! docs/pipeline/runtime.md.
//!
//! Shaped after `lower::secure_password` — the sibling `has_secure_*`
//! macro over the same kind of declaration.

use super::model_to_library::markers::fold_into_or_push;
use super::model_to_library::{fn_sig, push_synth_instance_method};
use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, Model, ModelBodyItem, Param};
use crate::expr::{Expr, ExprNode, Literal};
use crate::det::HashSet;
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ty::Ty;

/// Rails' `MINIMUM_TOKEN_LENGTH`, and its default.
const DEFAULT_LENGTH: i64 = 24;

/// One `has_secure_token` declaration this pass claims.
pub(crate) struct SecureTokenDecl {
    pub(crate) attr: Symbol,
    pub(crate) length: i64,
    pub(crate) span: Span,
}

/// The declarations in `body` this pass expands. The ONE place that
/// decides what is claimed — `report_unclaimed_unknowns` asks it by
/// span rather than re-deriving the shape, so a form that stops being
/// expanded starts warning again in the same commit.
pub(crate) fn secure_token_decls(body: &[ModelBodyItem]) -> Vec<SecureTokenDecl> {
    let mut out = Vec::new();
    for item in body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        if method.as_str() != "has_secure_token" {
            continue;
        }
        let mut attr = Symbol::from("token");
        let mut length = DEFAULT_LENGTH;
        let mut ok = true;
        for (i, arg) in args.iter().enumerate() {
            match &*arg.node {
                ExprNode::Lit { value: Literal::Sym { value } } if i == 0 => {
                    attr = value.clone();
                }
                ExprNode::Hash { entries, .. } => {
                    for (k, v) in entries {
                        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
                            ok = false;
                            continue;
                        };
                        match (key.as_str(), &*v.node) {
                            ("length", ExprNode::Lit { value: Literal::Int { value } }) => {
                                length = *value;
                            }
                            // Both spellings lower to `before_create`;
                            // see the divergence note in the header.
                            ("on", ExprNode::Lit { value: Literal::Sym { value } })
                                if matches!(value.as_str(), "create" | "initialize") => {}
                            // An option whose expansion would differ
                            // (`on: :update`, a computed length) stays
                            // unclaimed and keeps warning: half an
                            // expansion is worse than none.
                            _ => ok = false,
                        }
                    }
                }
                _ => ok = false,
            }
        }
        if ok {
            out.push(SecureTokenDecl { attr, length, span: expr.span });
        }
    }
    out
}

/// Synthesize each declaration's `before_create` default and
/// `regenerate_<attr>`.
pub(crate) fn push_secure_token_methods(
    methods: &mut Vec<MethodDef>,
    model: &Model,
) {
    for decl in secure_token_decls(&model.body) {
        let span = decl.span;
        // `self.<attr> = SecureRandom.alphanumeric(<length>) if
        // self.<attr>.blank?` — `blank?`, not `nil?`, because this
        // runtime's storage defaults a string slot to `""` rather than
        // nil, so a nil test would never fire (the same reasoning
        // `markers::rewrite_column_or_assign` spells out for `||=`).
        //
        // GROUNDED HERE, not spelled `blank?`: `lower::blank` has
        // already run by the time this pass builds a body, so a bare
        // send would reach the emitters undispatched — see
        // `blank::synthesized_string_blank`. A token column is a string
        // column, which is what makes the String grounding the right
        // one.
        let guarded = Expr::new(
            span,
            ExprNode::If {
                cond: crate::lower::blank::synthesized_string_blank(
                    span,
                    column_read(span, &decl.attr),
                ),
                then_branch: assign_token(span, &decl),
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            },
        );
        // Fold rather than push: a model may declare its own
        // `before_create` (campfire's `Session` does, one line below
        // the macro), and the runtime Base calls ONE hook method.
        // Running before `push_callback_methods` puts the macro's
        // assignment ahead of the app's body — Rails' declaration
        // order for the usual "macro first, callback after" spelling.
        fold_into_or_push(methods, model, "before_create", guarded);

        // `regenerate_<attr>` — Rails defines it alongside the
        // callback. No corpus call site today; emitted anyway because
        // claiming the declaration silences its unsupported warning,
        // and a silenced warning plus a missing method is exactly the
        // silent gap this pass exists to end.
        let mut body_stmts = vec![assign_token(span, &decl)];
        body_stmts.push(send(span, None, "save!", vec![]));
        push_synth_instance_method(
            methods,
            model,
            Symbol::from(format!("regenerate_{}", decl.attr.as_str())),
            Vec::<Param>::new(),
            Expr::new(span, ExprNode::Seq { exprs: body_stmts }),
            Some(fn_sig(vec![], Ty::Class { id: model.name.clone(), args: vec![].into() })),
            AccessorKind::Method,
            true,
        );
    }
}

/// `self.<attr> = SecureRandom.alphanumeric(<length>)`
fn assign_token(span: Span, decl: &SecureTokenDecl) -> Expr {
    let generator = send(
        span,
        Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("SecureRandom")] })),
        "alphanumeric",
        vec![Expr::new(span, ExprNode::Lit { value: Literal::Int { value: decl.length } })],
    );
    send(
        span,
        Some(Expr::new(span, ExprNode::SelfRef)),
        &format!("{}=", decl.attr.as_str()),
        vec![generator],
    )
}

/// `Model.generate_unique_secure_token(length: n)` — Rails' public
/// generator behind `has_secure_token` (an OAuth model mints
/// client secrets and refresh tokens with it) — spelled the way the
/// runtime's `ActiveRecord::Base.generate_unique_secure_token` takes
/// it: one positional length. `runtime/ruby/active_record/base.rb`
/// reaches every strict target and carries no keyword parameters, so
/// the `length:` keyword is moved to the argument here, and the bare
/// call is given Rails' default. Any length expression goes through —
/// the runtime, not this pass, computes the token. A call already
/// positional, or carrying any other option, is left as written. A
/// block stays where it was written: neither Rails' generator nor the
/// runtime's yields, so Ruby ignores it.
///
/// Only a call that reaches Rails' generator is respelled: one whose
/// receiver holds only classes whose generator is Rails' (see
/// [`holds_generators`]), or a receiverless (or `self`) call in the
/// body of such a class that defines no instance method of the name.
/// A call to any other method of the name — a test helper, a
/// controller's, a model's own — keeps its spelling; one that may
/// still reach Rails' keeps it too, and [`diagnose`] reports it.
pub(crate) fn rewrite_node(expr: &mut Expr, &(owner, generators): &Site<'_>) {
    let span = expr.span;
    let ExprNode::Send { recv, method, args, parenthesized, .. } = &mut *expr.node else {
        return;
    };
    if method.as_str() != "generate_unique_secure_token" || !reaches_rails(recv, owner, generators) || !respellable(args) {
        return;
    }
    let length = match args.pop() {
        None => Expr::new(span, ExprNode::Lit { value: Literal::Int { value: DEFAULT_LENGTH } }),
        Some(mut options) => {
            let ExprNode::Hash { entries, .. } = &mut *options.node else { unreachable!("respellable: a Hash") };
            entries.pop().expect("respellable: one entry").1
        }
    };
    *args = vec![length];
    *parenthesized = true;
}

/// Whether a call with receiver `recv`, in a body of `owner`, reaches
/// Rails' generator, as [`rewrite_node`] reads it. A receiverless (or
/// `self`) call in a class with an instance method of the name may be
/// that method: the owner does not tell an instance body from a class
/// body.
fn reaches_rails(recv: &Option<Expr>, owner: Option<&ClassId>, generators: &Generators) -> bool {
    match named_receiver(recv) {
        Some(r) => holds_generators(r, generators),
        None => owner.is_some_and(|o| generators.unshadowed.contains(o)),
    }
}

/// The receiver a call names, or `None` for one sent to its owner:
/// receiverless, or `self`.
fn named_receiver(recv: &Option<Expr>) -> Option<&Expr> {
    recv.as_ref().filter(|r| !matches!(&*r.node, ExprNode::SelfRef))
}

/// Whether `args` is a spelling [`rewrite_node`] moves to the runtime's
/// positional length: none, or the one `length:` keyword.
fn respellable(args: &[Expr]) -> bool {
    match args {
        [] => true,
        [options] => matches!(&*options.node, ExprNode::Hash { entries, .. } if matches!(entries.as_slice(),
            [(key, _)] if matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "length"))),
        _ => false,
    }
}

/// The calls [`rewrite_node`] leaves with their keywords although they
/// may still reach Rails' generator: the receiver untyped (a class
/// parameter only a test hands a model) or typed as a union naming a
/// class whose generator is Rails' beside one with its own, or the
/// keywords more than a lone `length:` (another option, a
/// double-splatted Hash). A receiverless (or `self`) call is sent to
/// its owner, one class, so it is reported only when that class's
/// generator is Rails' and the keywords are not a lone `length:`. So
/// is any keyword call in a root the rewrite does not walk (a `direct`
/// route helper, a fixture, a SQL function), which is emitted as
/// written. The runtime's positional length would take the keywords as
/// a Hash, so each is reported rather than emitted to fail. Read before
/// lowering (`check`) and after it (emit) alike: a respelled call
/// carries no Hash.
pub(crate) fn diagnose(app: &crate::app::App) -> Vec<crate::diagnostic::Diagnostic> {
    fn collect(
        expr: &Expr,
        owner: Option<&ClassId>,
        generators: &Generators,
        rewritten: bool,
        out: &mut Vec<crate::diagnostic::Diagnostic>,
    ) {
        if let ExprNode::Send { recv, method, args, .. } = &*expr.node
            && method.as_str() == "generate_unique_secure_token"
            // A `**h` is a `KeywordSplat` before lowering; `lower::forwarding`
            // leaves `h` marked as the splat it was.
            && args.iter().any(|a| {
                matches!(&*a.node, ExprNode::Hash { .. } | ExprNode::KeywordSplat { .. })
                    || a.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0
            })
            && !(rewritten && reaches_rails(recv, owner, generators) && respellable(args))
        {
            let receiver = match named_receiver(recv) {
                Some(r) => may_reach_rails(r, generators).then(|| r.ty.as_ref().map_or("untyped".into(), crate::ide::render_ty)),
                None => owner.filter(|o| generators.unshadowed.contains(*o)).map(|o| o.0.to_string()),
            };
            if let Some(receiver) = receiver {
                let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(
                    expr.span,
                    None,
                    "generate_unique_secure_token keywords",
                    format!(
                        "the receiver, `{receiver}`, may be a model whose generator is Rails', and only a lone `length:` on a receiver holding nothing but such models becomes the runtime's positional length"
                    ),
                );
                // Not an error in a definer nothing calls (an `included` hook of a module nothing includes), as `analyze::diagnostics` reads one.
                if expr.decisions & crate::expr::UNCALLED_DEFINER != 0 {
                    diagnostic.severity = crate::diagnostic::Severity::Warning;
                }
                out.push(diagnostic);
            }
        }
        expr.node.for_each_child(&mut |c| collect(c, owner, generators, rewritten, out));
    }
    let generators = Generators::of(app);
    let mut out = Vec::new();
    // The rewrite's roots: `lower::fused` walks these and no others.
    super::for_each_owned_hook_body_ref(app, &mut |owner, body| collect(body, owner, &generators, true, &mut out));
    super::for_each_forwarding_root_ref(app, &mut |body| collect(body, None, &generators, true, &mut out));
    super::for_each_non_forwarding_body_ref(app, &mut |body| collect(body, None, &generators, false, &mut out));
    out
}

/// The calls that may reach Rails' generator, as [`diagnose`] reads them, whatever their arguments: the method lives in
/// the Ruby family's `connection.rb`, so a strict target reports each one (`project::report_unsupported_bundled_constants`).
pub(crate) fn rails_generator_calls(app: &crate::app::App) -> Vec<Span> {
    fn collect(expr: &Expr, owner: Option<&ClassId>, generators: &Generators, out: &mut Vec<Span>) {
        if let ExprNode::Send { recv, method, .. } = &*expr.node
            && method.as_str() == "generate_unique_secure_token"
            && match named_receiver(recv) {
                Some(r) => may_reach_rails(r, generators),
                None => owner.is_some_and(|o| generators.unshadowed.contains(o)),
            }
        {
            out.push(expr.span);
        }
        expr.node.for_each_child(&mut |c| collect(c, owner, generators, out));
    }
    let generators = Generators::of(app);
    let mut out = Vec::new();
    super::for_each_owned_hook_body_ref(app, &mut |owner, body| collect(body, owner, &generators, &mut out));
    super::for_each_forwarding_root_ref(app, &mut |body| collect(body, None, &generators, &mut out));
    super::for_each_non_forwarding_body_ref(app, &mut |body| collect(body, None, &generators, &mut out));
    out
}

/// Whether `recv` may be a class whose generator is Rails': untyped,
/// or naming one in any variant.
fn may_reach_rails(recv: &Expr, generators: &Generators) -> bool {
    fn may(ty: Option<&Ty>, class_ref: bool, generators: &Generators) -> bool {
        match ty {
            None | Some(Ty::Var { .. } | Ty::Untyped) => true,
            Some(Ty::Union { variants }) => variants.iter().any(|v| may(Some(v), class_ref, generators)),
            Some(ty) => names_generator(ty, class_ref, generators),
        }
    }
    may(recv.ty.as_ref(), is_class_ref(recv), generators)
}

/// Whether `recv` holds only classes whose generator is Rails': typed
/// `Class[C]` when one model is handed in (`klass` in
/// `def self.mint(klass) = klass.generate_unique_secure_token(length: 32)`),
/// or a union when several are, or when `flag ? Article : Comment`
/// picks one, each variant naming a class in `generators`.
fn holds_generators(recv: &Expr, generators: &Generators) -> bool {
    let class_ref = is_class_ref(recv);
    match recv.ty.as_ref() {
        Some(Ty::Union { variants }) => variants.iter().all(|v| names_generator(v, class_ref, generators)),
        ty => ty.is_some_and(|ty| names_generator(ty, class_ref, generators)),
    }
}

/// Whether `ty` names a class whose generator is Rails'. `Class[C]` is
/// a class object. A plain `C` types a constant and a `.class` read as
/// it types an instance, so for a class with an instance method of the
/// name it counts only when `class_ref` says the receiver is one of
/// those (see [`is_class_ref`]).
fn names_generator(ty: &Ty, class_ref: bool, generators: &Generators) -> bool {
    match crate::analyze::singleton_of(Some(ty)) {
        Some(Ty::Class { id, .. }) => generators.class_side.contains(id),
        Some(_) => false,
        None => matches!(ty, Ty::Class { id, .. }
            if generators.unshadowed.contains(id) || class_ref && generators.class_side.contains(id)),
    }
}

/// Whether `recv` is spelled as a class: a constant or a `.class` read.
fn is_class_ref(recv: &Expr) -> bool {
    matches!(&*recv.node, ExprNode::Const { .. })
        || matches!(&*recv.node, ExprNode::Send { recv: Some(_), method, args, .. } if method.as_str() == "class" && args.is_empty())
}

/// The class whose body is being rewritten, and its [`Generators`].
pub(crate) type Site<'a> = (Option<&'a ClassId>, &'a Generators);

/// The classes whose class-side generator is Rails'
/// ([`rails_generator_classes`]), and those of them no instance method
/// of the name shadows either, where a call typed as the class or sent
/// to `self` can only be that generator.
pub(crate) struct Generators {
    class_side: HashSet<ClassId>,
    unshadowed: HashSet<ClassId>,
}

impl Generators {
    /// Both sets from one walk of each class's chain. A class-side
    /// definition of the name — `def self.`, `class << self`, or an
    /// instance method of an app module the class `extend`s — takes a
    /// class out of both; an instance method of the name, out of
    /// `unshadowed` only. A module the app does not define is not read.
    pub(crate) fn of(app: &crate::app::App) -> Self {
        let named = |m: &&MethodDef| m.name.as_str() == "generate_unique_secure_token";
        let modules: HashSet<&ClassId> = app
            .library_classes
            .iter()
            .filter(|c| c.is_module && c.methods.iter().filter(named).any(|m| m.receiver == MethodReceiver::Instance))
            .map(|c| &c.name)
            .collect();
        let extends = |call: &Expr| {
            matches!(&*call.node, ExprNode::Send { recv: None, method, args, block: None, .. }
                if method.as_str() == "extend" && args.iter().any(|a| matches!(&*a.node,
                    ExprNode::Const { path } if modules.contains(&crate::analyze::mixin_path_id(path)))))
        };
        let classes = app
            .models
            .iter()
            .map(|m| {
                let extended = m.body.iter().any(|item| matches!(item, ModelBodyItem::Unknown { expr, .. } if extends(expr)));
                (m.name.0.as_str(), m.methods().filter(named).collect::<Vec<_>>(), extended)
            })
            .chain(app.library_classes.iter().map(|c| {
                (c.name.0.as_str(), c.methods.iter().filter(named).collect(), c.unknown_calls.iter().any(extends))
            }));
        let (mut class_side_definers, mut definers) = (HashSet::default(), HashSet::default());
        for (class, defs, extended) in classes {
            if extended || defs.iter().any(|m| m.receiver == MethodReceiver::Class) {
                class_side_definers.insert(class);
            }
            if extended || !defs.is_empty() {
                definers.insert(class);
            }
        }
        let parents = app.class_parents();
        let (mut class_side, mut unshadowed) = (HashSet::default(), HashSet::default());
        for &class in parents.keys() {
            let chain: Vec<&str> = std::iter::once(class).chain(crate::app::class_ancestors(&parents, class)).collect();
            if !chain.iter().any(|c| matches!(*c, "ActiveRecord::Base" | "ApplicationRecord"))
                || chain.iter().any(|c| class_side_definers.contains(c))
            {
                continue;
            }
            let id = ClassId(Symbol::from(class));
            if !chain.iter().any(|c| definers.contains(c)) {
                unshadowed.insert(id.clone());
            }
            class_side.insert(id);
        }
        Self { class_side, unshadowed }
    }
}

/// The app's ActiveRecord classes whose `generate_unique_secure_token`
/// is Rails': neither the class nor a superclass defines a class method
/// of that name (see [`Generators::of`]). An instance method of the
/// name leaves the class's own generator Rails'. Library classes too,
/// where an STI child without a table of its own lands.
pub(crate) fn rails_generator_classes(app: &crate::app::App) -> HashSet<ClassId> {
    Generators::of(app).class_side
}

/// `self.<attr>`
fn column_read(span: Span, attr: &Symbol) -> Expr {
    send(span, Some(Expr::new(span, ExprNode::SelfRef)), attr.as_str(), vec![])
}

fn send(span: Span, recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv,
            method: Symbol::from(method),
            args,
            block: None,
            parenthesized: false,
        },
    )
}
