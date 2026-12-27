//! What an STI SUBCLASS needs that the model path gives a model:
//! its callbacks, and the inheritance-column stamp on `new`.
//!
//! `class Rooms::Open < Room; after_save_commit :grant_access_to_all_users; end`
//!
//! An STI subclass declares no table of its own, so it is not ingested
//! as a Model ([`super::sti_scope`] documents that choice and what else
//! follows from it) — it reaches the IR as a `LibraryClass`, and the
//! callback-to-hook synthesis in `model_to_library::markers` walks
//! `app.models`. The declaration therefore landed in `LibraryClass::calls`,
//! preserved and never acted on: the method was emitted and nothing
//! ever called it. campfire's two `Rooms::Open` tests both assert on
//! what that callback grants, and both read `assert_equal failed` with
//! no memberships in the table.
//!
//! The fold is the same one the model path uses — a self-call appended
//! to the hook method of the same name — and it works for a subclass
//! for the reason Ruby dispatch works: `Model.create!` builds through
//! `new(attrs)` at implicit self, so `Rooms::Open.create!` really does
//! produce a `Rooms::Open`, and the runtime's `save_after_validation`
//! finds the subclass's override.
//!
//! ONLY the bare symbol form. An `if:`/`unless:`/`on:` option is
//! declined rather than dropped, matching `push_symbol_callback`'s
//! `condition.is_some()` early return: a callback that runs in the
//! wrong circumstances is worse than one that does not run, and a
//! declined declaration stays visible in `LibraryClass::calls`.
//!
//! ## The type stamp
//!
//! The same "not a Model, so the model path skipped it" fact, one step
//! further along. Rails' `ensure_proper_type` writes the class name
//! into the inheritance column when a SUBCLASS is instantiated; ours
//! did not, so a room created through the base class's own `create_for`
//! — `Rooms::Open.create_for` reaches `Base.create!`, whose
//! `new(attrs)` is at implicit self and so really does build a
//! `Rooms::Open` — went to the database with a BLANK type. Two silent
//! consequences: `Rooms::Open.all` (`where(type: "Rooms::Open")`) did
//! not find it, and `after_save_commit :grant_access_to_all_users` —
//! the callback the half above just connected — is guarded on
//! `type_previously_changed?(to: "Rooms::Open")`, so the new room
//! granted membership to its creator and nobody else.

use crate::app::App;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

/// The hook names the framework runtime actually calls, mapped to the
/// method a subclass has to override to be reached. Rails' per-
/// lifecycle commit sugar keeps its own name here because
/// `runtime/ruby/active_record/base.rb` defines a hook of that exact
/// name and fires it in Rails' order — the remapping the model path
/// does is for `after_commit ..., on: <event>`, a spelling this pass
/// declines anyway.
fn hook_method(name: &str) -> Option<&'static str> {
    Some(match name {
        "before_validation" => "before_validation",
        "after_validation" => "after_validation",
        "before_save" => "before_save",
        "after_save" => "after_save",
        "before_create" => "before_create",
        "after_create" => "after_create",
        "before_update" => "before_update",
        "after_update" => "after_update",
        "before_destroy" => "before_destroy",
        "after_destroy" => "after_destroy",
        "after_commit" => "after_commit",
        "after_save_commit" => "after_save_commit",
        "after_create_commit" => "after_create_commit",
        "after_update_commit" => "after_update_commit",
        "after_destroy_commit" => "after_destroy_commit",
        "after_rollback" => "after_rollback",
        _ => return None,
    })
}

pub fn apply_sti_subclass_callbacks(app: &mut App) {
    let models: crate::det::HashSet<ClassId> =
        app.models.iter().map(|m| m.name.clone()).collect();
    // The type stamp asks a NARROWER question than the callback fold:
    // `Gadget < Widget` on a `widgets` table with no inheritance column
    // is plain Ruby inheritance, not STI, and stamping it would write a
    // column that does not exist. `sti_bases` is the one authority on
    // which subclasses are STI ones — it is what checks for the column.
    let sti: crate::det::HashSet<ClassId> =
        crate::lower::sti_bases(app).into_keys().collect();
    let tables = subclass_tables(app);
    for lc in &mut app.library_classes {
        // An STI subclass is a library class whose parent IS a model.
        if !lc.parent.as_ref().is_some_and(|p| models.contains(p)) {
            // Not left to the constructor it inherits, which stamps its parent's name (#2261).
            if sti.contains(&lc.name) {
                let parent = lc.parent.clone();
                synthesize_initialize(lc, true, parent.as_ref(), &[]);
            }
            continue;
        }
        let mut folds: Vec<(&'static str, Vec<Symbol>)> = Vec::new();
        lc.retain_calls(|call| match folded(call) {
            Some(fold) => {
                folds.push(fold);
                false
            }
            None => true,
        });
        let base = lc.parent.as_ref().and_then(|p| app.models.iter().find(|m| &m.name == p));
        let reversed = base.is_some_and(|m| m.commit_callbacks_reversed);
        for (hook, targets) in folds {
            for target in targets {
                for lifecycle in crate::lower::model_to_library::lifecycle_hooks(hook) {
                    fold(lc, lifecycle, &target, reversed);
                }
            }
        }
        if let Some(parent) = lc.parent.clone() {
            let models = &app.models;
            chain_parent(lc, reversed, |hook| crate::lower::model_to_library::model_chain_defines_hook(models, &parent, hook));
        }
        let mut defaults: Vec<(Symbol, Expr)> = Vec::new();
        if let Some(base) = tables.get(&lc.name) {
            let owner: Vec<Symbol> = lc.name.0.as_str().split("::").map(Symbol::from).collect();
            let methods = lc.methods.clone();
            lc.retain_calls(|call| match subclass_column_default(call, &methods, base) {
                Some((name, default)) => {
                    defaults.push((name, crate::ingest::column_attribute_defaults::as_class_body(default, &owner)));
                    false
                }
                None => true,
            });
        }
        // Not every declaration of a column: Rails' last replaces the earlier ones, whose lambdas never run.
        let mut last: Vec<(Symbol, Expr)> = Vec::new();
        for (name, default) in defaults {
            last.retain(|(n, _)| *n != name);
            last.push((name, default));
        }
        synthesize_initialize(lc, sti.contains(&lc.name), None, &last);
    }
}

/// What a subclass's column default is read against: its base's table and enums, and the columns whose default the
/// subclass may not take over.
struct SubclassBase {
    table: crate::schema::Table,
    enums: indexmap::IndexMap<Symbol, Vec<(String, Literal)>>,
    /// A `default_scope` literal (it stays above the subclass's default) or a base default that is not a literal
    /// (`super` would run it first): Rails' order is not kept, so the declaration stays reported.
    held: crate::det::HashSet<Symbol>,
    /// The base runs `after_initialize`, which would see the base's value before the subclass's.
    after_initialize: bool,
    /// A constructor of the base's or of another of its subclasses, written by the app: hydration passes
    /// `HYDRATE_ATTRS` to every `new` of the hierarchy once a subclass default exists, which such a constructor may not
    /// take.
    own_constructor: bool,
    /// The base's own writers (`def title=`): the subclass default would run through them, which Rails does not.
    base_writers: crate::det::HashSet<String>,
}

/// Each model subclass's base, by subclass.
fn subclass_tables(app: &App) -> crate::det::HashMap<ClassId, SubclassBase> {
    let bases: crate::det::HashMap<ClassId, ClassId> =
        crate::lower::sti_bases(app).into_iter().chain(crate::lower::plain_subclass_bases(app)).collect();
    bases
        .into_iter()
        .filter_map(|(sub, base)| {
            let model = app.models.iter().find(|m| m.name == base)?;
            let table = app.schema.tables.get(&model.table.0)?.clone();
            let mut held: crate::det::HashSet<Symbol> = crate::lower::default_scope::static_default_scope(model)
                .unwrap_or_default()
                .into_iter()
                .map(|(col, _)| col)
                .collect();
            held.extend(
                model.attribute_defaults.iter().filter(|(_, d)| !matches!(&*d.node, ExprNode::Lit { .. })).map(|(c, _)| c.clone()),
            );
            let after_initialize = crate::lower::model_to_library::schema::model_declares_after_initialize(model);
            let defines_initialize = |methods: &[crate::dialect::MethodDef]| {
                methods.iter().any(|m| m.name.as_str() == "initialize" && m.receiver == crate::dialect::MethodReceiver::Instance)
            };
            let own_constructor = model.methods().any(|m| m.name.as_str() == "initialize" && m.receiver == crate::dialect::MethodReceiver::Instance)
                || app.library_classes.iter().any(|lc| lc.parent.as_ref() == Some(&base) && defines_initialize(&lc.methods));
            let base_writers = model
                .methods()
                .filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.name.as_str().ends_with('='))
                .map(|m| m.name.as_str().to_string())
                .collect();
            Some((sub, SubclassBase { table, enums: model.enums.clone(), held, after_initialize, own_constructor, base_writers }))
        })
        .collect()
}

/// A subclass's `attribute :column, default: v` over its base's table. Not when the subclass writes the column or its
/// own constructor (the default would have nowhere to go), nor where `SubclassBase` says Rails' order is not kept.
fn subclass_column_default(call: &Expr, methods: &[crate::dialect::MethodDef], base: &SubclassBase) -> Option<(Symbol, Expr)> {
    if base.after_initialize || base.own_constructor {
        return None;
    }
    let class_methods = crate::ingest::column_attribute_defaults::public_class_methods(methods.iter());
    let (name, default) = crate::ingest::column_attribute_defaults::column_default(call, &[], &base.table, &base.enums, &class_methods, false)?;
    let setter = format!("{}=", name.as_str());
    let writes_it = methods.iter().any(|m| m.name.as_str() == setter && m.receiver == crate::dialect::MethodReceiver::Instance)
        || base.base_writers.contains(&setter);
    (!writes_it && !base.held.contains(&name)).then_some((name, default))
}

/// Whether [`apply_sti_subclass_callbacks`] folds `call`, a class-body call of `lc`, into a hook.
pub(crate) fn claims(app: &App, lc: &crate::dialect::LibraryClass, call: &Expr) -> bool {
    lc.parent.as_ref().is_some_and(|p| app.models.iter().any(|m| &m.name == p))
        && (folded(call).is_some()
            || subclass_tables(app).get(&lc.name).is_some_and(|base| subclass_column_default(call, &lc.methods, base).is_some()))
}

/// A callback declaration's hook and its targets: the bare-symbol form only. A trailing option hash (`if:`, `on:`)
/// means conditions this fold cannot honor, so the whole declaration is left alone.
fn folded(call: &Expr) -> Option<(&'static str, Vec<Symbol>)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else { return None };
    let hook = hook_method(method.as_str())?;
    let targets = args
        .iter()
        .map(|a| match &*a.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!targets.is_empty()).then_some((hook, targets))
}

/// `def initialize(attrs = {}); super(attrs); self.type = "<Name>" if
/// self.type.nil? || self.type == ""; end`
///
/// CONDITIONAL, and that is Rails' order rather than a hedge:
/// `ensure_proper_type` runs during `initialize`, BEFORE the attributes
/// are assigned, so an explicit `type:` in `attrs` wins. `super(attrs)`
/// has already assigned them by the time this line runs, and the guard
/// is what recovers that order.
///
/// `stamped` is the STI subclass this one extends, whose own constructor has written its name by then: that name counts
/// as unset too, unless `attrs` names a type.
///
/// Declines when the subclass writes its own `initialize` — a
/// hand-written constructor is somebody else's contract.
fn synthesize_initialize(lc: &mut crate::dialect::LibraryClass, stamp_type: bool, stamped: Option<&ClassId>, defaults: &[(Symbol, Expr)]) {
    if (!stamp_type && defaults.is_empty()) || lc.methods.iter().any(|m| m.name.as_str() == "initialize") {
        return;
    }
    let span = crate::span::Span::synthetic();
    let attrs = Symbol::from("attrs");
    let syn = |n| Expr::new(span, n);
    let read_type = || {
        syn(ExprNode::Send {
            recv: Some(syn(ExprNode::SelfRef)),
            method: Symbol::from("type"),
            args: vec![],
            block: None,
            parenthesized: true,
        })
    };
    let unset = syn(ExprNode::BoolOp {
        op: crate::expr::BoolOpKind::Or,
        surface: crate::expr::BoolOpSurface::default(),
        left: syn(ExprNode::Send {
            recv: Some(read_type()),
            method: Symbol::from("nil?"),
            args: vec![],
            block: None,
            parenthesized: true,
        }),
        right: syn(ExprNode::Send {
            recv: Some(read_type()),
            method: Symbol::from("=="),
            args: vec![syn(ExprNode::Lit { value: Literal::Str { value: String::new() } })],
            block: None,
            parenthesized: false,
        }),
    });
    let stamp = syn(ExprNode::Send {
        recv: Some(syn(ExprNode::SelfRef)),
        method: Symbol::from("type="),
        args: vec![syn(ExprNode::Lit {
            value: Literal::Str { value: lc.name.0.as_str().to_string() },
        })],
        block: None,
        parenthesized: true,
    });
    let attrs_ref = || syn(ExprNode::Var { id: crate::ident::VarId(0), name: attrs.clone() });
    let send = |recv: Expr, method: &str, args: Vec<Expr>| {
        syn(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true })
    };
    let or = |left: Expr, right: Expr| {
        syn(ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: crate::expr::BoolOpSurface::default(), left, right })
    };
    let and = |left: Expr, right: Expr| {
        syn(ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: crate::expr::BoolOpSurface::default(), left, right })
    };
    let unset = match stamped {
        None => unset,
        Some(parent) => {
            let is_parents = send(read_type(), "==", vec![syn(ExprNode::Lit { value: Literal::Str { value: parent.0.as_str().to_string() } })]);
            let given = |key: Literal| send(send(attrs_ref(), "key?", vec![syn(ExprNode::Lit { value: key })]), "!", vec![]);
            let not_given = and(given(Literal::Sym { value: Symbol::from("type") }), given(Literal::Str { value: "type".to_string() }));
            or(unset, and(is_parents, not_given))
        }
    };
    let mut exprs = vec![syn(ExprNode::Super { args: Some(vec![attrs_ref()]), block: None })];
    if stamp_type {
        exprs.push(syn(ExprNode::If {
            cond: unset,
            then_branch: stamp,
            else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
        }));
    }
    // A record read back keeps its row; one built from attributes that name the column keeps what they say.
    for (name, default) in defaults {
        let hydrate = syn(ExprNode::Const { path: ["ActiveRecord", "Base", "HYDRATE_ATTRS"].map(Symbol::from).to_vec() });
        let given = |key: Literal| send(attrs_ref(), "key?", vec![syn(ExprNode::Lit { value: key })]);
        let skip = syn(ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::Or,
            surface: crate::expr::BoolOpSurface::default(),
            left: send(attrs_ref(), "equal?", vec![hydrate]),
            right: syn(ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::default(),
                left: given(Literal::Sym { value: name.clone() }),
                right: given(Literal::Str { value: name.as_str().to_string() }),
            }),
        });
        exprs.push(syn(ExprNode::If {
            cond: skip,
            then_branch: syn(ExprNode::Lit { value: Literal::Nil }),
            else_branch: send(syn(ExprNode::SelfRef), &format!("{}=", name.as_str()), vec![default.clone()]),
        }));
    }
    let body = syn(ExprNode::Seq { exprs });
    lc.methods.insert(
        0,
        crate::dialect::MethodDef {
            visibility: crate::dialect::MethodVisibility::Private,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("initialize"),
            receiver: crate::dialect::MethodReceiver::Instance,
            params: vec![crate::dialect::Param {
                name: attrs,
                default: Some(syn(ExprNode::Hash { entries: Vec::new(), kwargs: false })),
                keyword: false,
                rest: false,
                forwarding: false,
            from_keyword: false,
            from_kwrest: false,
            }],
            body,
            signature: None,
            effects: crate::effect::EffectSet::default(),
            enclosing_class: Some(lc.name.0.clone()),
            kind: crate::dialect::AccessorKind::Method,
            is_async: false,
            mutates_self: true,
            block_param: None,
        },
    );
}

/// Append `<target>` to the class's `<hook>` method, creating it when
/// absent. Same shape as `model_to_library::markers::fold_into_or_push`,
/// against a `LibraryClass` instead of a `Model`.
fn fold(lc: &mut crate::dialect::LibraryClass, hook: &str, target: &Symbol, reversed: bool) {
    let span = crate::span::Span::synthetic();
    let call = Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: target.clone(),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let hook = Symbol::from(hook);
    if let Some(existing) = lc.methods.iter_mut().find(|m| {
        m.name == hook && m.receiver == crate::dialect::MethodReceiver::Instance
    }) {
        let mut stmts = match &*existing.body.node {
            ExprNode::Seq { exprs } => exprs.clone(),
            _ => vec![existing.body.clone()],
        };
        if reversed && is_transaction_hook(hook.as_str()) {
            stmts.insert(0, call);
        } else {
            stmts.push(call);
        }
        existing.body = Expr::new(span, ExprNode::Seq { exprs: stmts });
        return;
    }
    lc.methods.push(crate::dialect::MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: hook,
        receiver: crate::dialect::MethodReceiver::Instance,
        params: Vec::new(),
        body: call,
        signature: None,
        effects: crate::effect::EffectSet::default(),
        enclosing_class: Some(lc.name.0.clone()),
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    });
}

fn is_transaction_hook(hook: &str) -> bool {
    matches!(hook, "after_create_commit" | "after_update_commit" | "after_destroy_commit" | "after_rollback")
}

/// `super()` in each hook the subclass folded and its base also defines, as the model path chains a model's.
fn chain_parent(lc: &mut crate::dialect::LibraryClass, reversed: bool, parent_defines: impl Fn(&str) -> bool) {
    for method in lc.methods.iter_mut() {
        let name = method.name.as_str();
        if method.receiver != crate::dialect::MethodReceiver::Instance
            || !method.name_span.is_synthetic()
            || hook_method(name) != Some(name)
            || !parent_defines(name)
        {
            continue;
        }
        let span = crate::span::Span::synthetic();
        let call = Expr::new(span, ExprNode::Super { args: Some(Vec::new()), block: None });
        let mut stmts = match &*method.body.node {
            ExprNode::Seq { exprs } => exprs.clone(),
            _ => vec![method.body.clone()],
        };
        if reversed && is_transaction_hook(name) {
            stmts.push(call);
        } else {
            stmts.insert(0, call);
        }
        method.body = Expr::new(span, ExprNode::Seq { exprs: stmts });
    }
}
