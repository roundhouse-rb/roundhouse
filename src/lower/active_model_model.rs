//! `include ActiveModel::Model` on a plain class — synthesized, not
//! provided.
//!
//! Rails' `ActiveModel::Model` (an alias for `ActiveModel::API`) mixes
//! six modules into a class that has no table: attribute assignment,
//! validations, conversion, naming, translation, access. Almost all of
//! that is machinery for something else; what a class *including* it
//! actually gains, at the call sites our corpus has, is three methods:
//!
//!   * `initialize(attributes = {})` — assign each key through the
//!     matching public writer;
//!   * `valid?` — run the declared validations (none, in a class that
//!     declares none, so: `true`);
//!   * `persisted?` — `false`, the whole point of a tableless model.
//!
//! Two ways to give a class those. Ship `ActiveModel::Model` as a
//! runtime module and leave the `include` standing, or synthesize the
//! three methods into the class and drop the `include`. This pass does
//! the second, because the runtime module can only assign through
//! `public_send("#{name}=", value)` — a dispatch on a computed name,
//! which the CRuby overlay serves and no strict target can. The
//! synthesized form names each ivar literally, so every target compiles
//! it, and the emitted class says what it got instead of pointing at a
//! module the reader has to go read.
//!
//! The writer list IS the contract, not a convenience: Rails assigns
//! through public writers and raises `UnknownAttributeError` for a key
//! with none, so a class's `attr_accessor`/`attr_writer` surface (which
//! ingest has already lowered to `AttributeWriter` methods) is exactly
//! the set of keys `new` accepts.
//!
//! WHY LIBRARY CLASSES ONLY. A file's primary class that includes this
//! and has no superclass is classified `ClassKind::Model` at ingest
//! (`library_class::classify_class_file`), in whatever directory it
//! lives, and rides the tableless-model path, which lowers its
//! `validates` DSL into a real `valid?`/`errors` pair. That path is
//! strictly better; this one covers the classes it does not reach: one
//! nested in another class's body, or declared beside the file's
//! primary class. An `include` left on those is a `NameError` at load.
//!
//! DECLINES, each with a `lower_residue` entry naming the reason:
//!   * the class defines its own `initialize` — Rails' would be
//!     overridden anyway, but then `valid?`/`persisted?` are the only
//!     gain and dropping the `include` silently would be a guess about
//!     what else the module was there for;
//!   * the class declares a validation (`validate` method or a
//!     `validates` class-body call) — a synthesized `valid? => true`
//!     would answer *yes* for a record the app wrote rules to reject,
//!     which is the one failure mode worth refusing outright;
//!   * the class has no attribute writers — nothing to assign, so the
//!     `include` is doing something this pass does not model;
//!   * the class reads `errors`, which this pass does not supply. That one
//!     is an error: analysis types the read from the module, so nothing
//!     else would report a method that is missing at run time.

use crate::app::App;
use crate::diagnostic::Diagnostic;
use crate::dialect::{AccessorKind, LibraryClass, MethodDef, MethodReceiver, Param};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;

const MODULE: &str = "ActiveModel::Model";

pub fn apply_active_model_model_synthesis(app: &mut App) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    // Each opening of a class is an entry of its own.
    let defines_errors: crate::det::HashSet<ClassId> =
        app.library_classes.iter().filter(|lc| defines(lc, "errors")).map(|lc| lc.name.clone()).collect();
    // A class that has an `errors`: its own, another opening's, or a superclass's (an app model has one, as does a
    // class whose chain defines it).
    let supplies_errors: crate::det::HashSet<ClassId> = app
        .library_classes
        .iter()
        .filter(|lc| {
            let mut parent = lc.parent.as_ref();
            for _ in 0..32 {
                let Some(id) = parent else { break };
                if defines_errors.contains(id) || app.models.iter().any(|m| &m.name == id) {
                    return true;
                }
                parent = app.library_classes.iter().filter(|c| &c.name == id).find_map(|c| c.parent.as_ref());
            }
            defines_errors.contains(&lc.name) || includes_errors(app, lc, &defines_errors)
        })
        .map(|lc| lc.name.clone())
        .collect();
    for lc in &mut app.library_classes {
        if !lc.includes.iter().any(|i| i.0.as_str() == MODULE) {
            continue;
        }
        let errors_read = lc.methods.iter().filter(|m| m.receiver == MethodReceiver::Instance).find_map(|m| reads_errors(&m.body));
        if let Some(span) = errors_read.filter(|_| !supplies_errors.contains(&lc.name)) {
            let reason = "class reads `errors`, which only a file's own tableless model has";
            let mut diag = crate::lower::residue_diagnostic(
                "active_model_model",
                "include ActiveModel::Model",
                span,
                reason,
                format!(
                    "`{}` includes `{MODULE}` and reads `errors`, which is not synthesized for a class nested in \
                     or declared beside another; move it to a file of its own",
                    lc.name.0.as_str()
                ),
            );
            diag.severity = crate::diagnostic::Severity::Error;
            diags.push(diag);
            continue;
        }
        if let Some(reason) = decline_reason(lc) {
            diags.push(crate::lower::residue_diagnostic(
                "active_model_model",
                "include ActiveModel::Model",
                Span::synthetic(),
                reason,
                format!(
                    "`{}` includes `{MODULE}`, left standing ({reason}) — the module has no \
                     definition in any emitted tree, so the class raises NameError at load time",
                    lc.name.0.as_str()
                ),
            ));
            continue;
        }
        let (writers, custom_setters) = attribute_writers(&lc.methods);
        let owner = lc.name.clone();
        if !defines(lc, "initialize") {
            lc.methods.push(attributes_initialize(&owner, Span::synthetic(), &writers, &custom_setters, &custom_setters));
        }
        if !defines(lc, "assign_attributes") {
            lc.methods.push(attributes_assign_attributes(&owner, Span::synthetic(), &writers));
        }
        if !defines(lc, "valid?") {
            lc.methods.push(constant_predicate(&owner, "valid?", true));
        }
        if !defines(lc, "invalid?") {
            lc.methods.push(constant_predicate(&owner, "invalid?", false));
        }
        if !defines(lc, "persisted?") {
            lc.methods.push(constant_predicate(&owner, "persisted?", false));
        }
        lc.includes.retain(|i| i.0.as_str() != MODULE);
    }
    diags
}

/// Does a module the class includes, or one its ancestors do, define `errors`?
fn includes_errors(app: &App, lc: &LibraryClass, defines_errors: &crate::det::HashSet<ClassId>) -> bool {
    let mut seen: crate::det::HashSet<ClassId> = Default::default();
    let mut queue: Vec<ClassId> = Vec::new();
    // Each opening of a class, and of its superclasses, adds its own includes.
    queue.extend(lc.includes.iter().cloned());
    let mut parent = lc.parent.as_ref();
    for _ in 0..32 {
        let Some(id) = parent else { break };
        let openings = app.library_classes.iter().filter(|c| &c.name == id);
        queue.extend(openings.clone().flat_map(|c| c.includes.iter().cloned()));
        parent = openings.into_iter().find_map(|c| c.parent.as_ref());
    }
    while let Some(id) = queue.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if defines_errors.contains(&id) {
            return true;
        }
        queue.extend(app.library_classes.iter().filter(|c| c.name == id).flat_map(|c| c.includes.iter().cloned()));
    }
    false
}

/// `None` when the class can be synthesized; otherwise the reason the
/// ledger records.
fn decline_reason(lc: &LibraryClass) -> Option<&'static str> {
    if defines(lc, "initialize") {
        return Some("class defines its own initialize");
    }
    if defines(lc, "validate") || declares_validates(lc) {
        return Some("class declares validations, which this pass does not lower");
    }
    if attribute_writers(&lc.methods).0.is_empty() {
        return Some("class declares no attribute writers to assign through");
    }
    None
}

/// A read of the instance's own `errors`.
fn reads_errors(e: &Expr) -> Option<Span> {
    if let ExprNode::Send { recv, method, args, block: None, .. } = &*e.node
        && method.as_str() == "errors"
        && args.is_empty()
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
    {
        return Some(e.span);
    }
    let mut found = None;
    e.node.for_each_child(&mut |child| found = found.or_else(|| reads_errors(child)));
    found
}

fn defines(lc: &LibraryClass, name: &str) -> bool {
    lc.methods
        .iter()
        .any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == name)
}

/// A `validates …` / `validate :sym` call captured in the class body.
/// Ingest parks any class-body call it does not model in `LibraryClass::calls`
/// as real IR, which is what makes this checkable rather than a guess.
fn declares_validates(lc: &LibraryClass) -> bool {
    lc.calls().any(|e| {
        matches!(&*e.node, ExprNode::Send { recv: None, method, .. }
            if matches!(method.as_str(), "validates" | "validate" | "validates_each"))
    })
}

/// The public attribute writers (`attr_writer` / `attr_accessor` or public
/// 1-arg `def foo=` setters), in declaration order, using the effective (final)
/// visibility of each writer. Returns `(all_public_writers, custom_setters)`
/// so `initialize` routes hand-written setters through their setter method.
fn attribute_writers(methods: &[MethodDef]) -> (Vec<Symbol>, Vec<Symbol>) {
    let mut effective: crate::det::HashMap<Symbol, (crate::dialect::MethodVisibility, bool)> =
        crate::det::HashMap::default();
    let mut order: Vec<Symbol> = Vec::new();
    for m in methods {
        if m.receiver != MethodReceiver::Instance {
            continue;
        }
        let Some(base) = m.name.as_str().strip_suffix('=') else { continue };
        let mut chars = base.chars();
        if !chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let is_attr_writer = m.kind == AccessorKind::AttributeWriter;
        let is_custom_setter = m.kind == AccessorKind::Method && m.params.len() == 1;
        let base = Symbol::from(base);
        if is_attr_writer || is_custom_setter {
            if !effective.contains_key(&base) {
                order.push(base.clone());
            }
            effective.insert(base, (m.visibility, is_custom_setter));
        } else {
            effective.insert(base, (crate::dialect::MethodVisibility::Private, false));
        }
    }
    let mut out = Vec::new();
    let mut custom = Vec::new();
    for base in order {
        if let Some(&(vis, is_custom)) = effective.get(&base)
            && vis == crate::dialect::MethodVisibility::Public
        {
            out.push(base.clone());
            if is_custom {
                custom.push(base);
            }
        }
    }
    (out, custom)
}

/// `def initialize(attrs = {}) @href = attrs[:href]; … end` — the
/// constructor `ActiveModel::Model` supplies, built once here and
/// shared with the model-side twin
/// (`model_to_library::validations::push_active_model_constructor`),
/// which reaches the same shape from a `Model`'s `attr_*` declarations
/// instead of a `LibraryClass`'s lowered writers.
///
/// Symbol keys, and only symbol keys: every call site in the corpus
/// builds the hash as a literal with symbol keys. Rails' own path goes
/// through `assign_attributes`, which stringifies and would accept
/// both; accepting both here would mean a lookup per key with a
/// fallback — two reads of a hash that has one spelling. A string-keyed
/// caller belongs here as a deliberate change, not as a shape guessed
/// at in advance.
pub(crate) fn attributes_initialize(
    owner: &ClassId,
    span: Span,
    names: &[Symbol],
    through_writers: &[Symbol],
    only_when_given: &[Symbol],
) -> MethodDef {
    let attrs = Symbol::from("attrs");
    let assigns: Vec<Expr> = names
        .iter()
        .map(|name| {
            let recv = Expr::new(
                span,
                ExprNode::Var { id: crate::ident::VarId(0), name: attrs.clone() },
            );
            // `attrs[:name]` as the `[]` send every target already
            // lowers — there is no Index node.
            let read = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(recv),
                    method: Symbol::from("[]"),
                    args: vec![Expr::new(
                        span,
                        ExprNode::Lit { value: Literal::Sym { value: name.clone() } },
                    )],
                    block: None,
                    parenthesized: true,
                },
            );
            // An `attribute :name, :type` is assigned through its writer,
            // which casts, as Rails' `assign_attributes` does.
            if through_writers.contains(name) {
                let write = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(Expr::new(span, ExprNode::SelfRef)),
                        method: Symbol::from(format!("{}=", name.as_str())),
                        args: vec![read],
                        block: None,
                        parenthesized: false,
                    },
                );
                // A defaulted attribute is assigned only when the key is
                // given: writing nil would mark its default as read.
                if only_when_given.contains(name) {
                    let given = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: attrs.clone() })),
                            method: Symbol::from("key?"),
                            args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: name.clone() } })],
                            block: None,
                            parenthesized: true,
                        },
                    );
                    return Expr::new(
                        span,
                        ExprNode::If { cond: given, then_branch: write, else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }) },
                    );
                }
                return write;
            }
            Expr::new(
                span,
                ExprNode::Assign { target: LValue::Ivar { name: name.clone() }, value: read },
            )
        })
        .collect();
    let mut param = Param::positional(attrs);
    param.default =
        Some(Expr::new(span, ExprNode::Hash { entries: Vec::new(), kwargs: false }));
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Private,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("initialize"),
        receiver: MethodReceiver::Instance,
        params: vec![param],
        body: Expr::new(span, ExprNode::Seq { exprs: assigns }),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `def assign_attributes(attrs)` for `ActiveModel::Model` classes: assigns
/// every key present in `attrs` (accepting both Symbol and String keys) through
/// its public writer without overwriting omitted attributes.
pub(crate) fn attributes_assign_attributes(
    owner: &ClassId,
    span: Span,
    names: &[Symbol],
) -> MethodDef {
    let attrs = Symbol::from("attrs");
    let attrs_var = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: attrs.clone() });
    let mut stmts: Vec<Expr> = Vec::with_capacity(names.len() + 2);
    stmts.push(Expr::new(
        span,
        ExprNode::If {
            cond: Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(attrs_var()),
                    method: Symbol::from("nil?"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ),
            then_branch: Expr::new(
                span,
                ExprNode::Return { value: Expr::new(span, ExprNode::Lit { value: Literal::Nil }) },
            ),
            else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
        },
    ));
    for name in names {
        let sym_key = || Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: name.clone() } });
        let str_key = || Expr::new(span, ExprNode::Lit { value: Literal::Str { value: name.as_str().to_string() } });
        let key_check = |key: Expr| {
            Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(attrs_var()),
                    method: Symbol::from("key?"),
                    args: vec![key],
                    block: None,
                    parenthesized: true,
                },
            )
        };
        let assign_from = |key: Expr| {
            let read = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(attrs_var()),
                    method: Symbol::from("[]"),
                    args: vec![key],
                    block: None,
                    parenthesized: true,
                },
            );
            Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(span, ExprNode::SelfRef)),
                    method: Symbol::from(format!("{}=", name.as_str())),
                    args: vec![read],
                    block: None,
                    parenthesized: false,
                },
            )
        };
        let str_branch = Expr::new(
            span,
            ExprNode::If {
                cond: key_check(str_key()),
                then_branch: assign_from(str_key()),
                else_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
            },
        );
        stmts.push(Expr::new(
            span,
            ExprNode::If {
                cond: key_check(sym_key()),
                then_branch: assign_from(sym_key()),
                else_branch: str_branch,
            },
        ));
    }
    stmts.push(Expr::new(span, ExprNode::Lit { value: Literal::Nil }));
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("assign_attributes"),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(attrs)],
        body: Expr::new(span, ExprNode::Seq { exprs: stmts }),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

pub(crate) fn constant_predicate(owner: &ClassId, name: &str, value: bool) -> MethodDef {
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(name),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value } }),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}
