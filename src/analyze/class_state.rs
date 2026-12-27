//! What a class's instance variables hold, on each side of the class, as
//! Ruby keeps them: one set for the class object, one for its instances.
//! Read the same way for a plain class, a model and a controller, each of
//! which adds what its framework puts there (a model's columns, a
//! controller's filters).
//!
//! - The class object's `@x` is written by the class body, which runs
//!   when the class loads, before any class method can be called, so its
//!   value is never nil there; and by class methods, whose writes may not
//!   have run, so one only they write is nilable. A subclass inherits the
//!   methods and not the variables, so it is nilable where one exists.
//! - An instance's `@x` is written by instance methods. It is nilable
//!   unless `initialize` writes it as one of its own statements, which
//!   runs before any other method can.
//!
//! An instance method's write never reaches the class object's `@x`, nor
//! a class method's an instance's: they are different variables.

use crate::class_body::RunOrder;
use crate::det::{HashMap, HashSet};
use crate::dialect::{MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, LValue, OpAssignOp};
use crate::ident::Symbol;
use crate::ty::Ty;

use super::body::union_of;

/// The names of the app's classes that another one inherits from.
pub(crate) fn superclasses(app: &crate::App) -> HashSet<String> {
    let parents = app.library_classes.iter().filter_map(|c| c.parent.as_ref());
    let parents = parents.chain(app.models.iter().filter_map(|m| m.parent.as_ref())).chain(app.controllers.iter().filter_map(|c| c.parent.as_ref()));
    parents.map(|p| p.0.as_str().trim_start_matches("::").to_string()).collect()
}

/// What the instance methods among `methods` write to their instance's
/// variables, as written (not yet nilable): [`instance_bindings`] widens
/// them. `methods` is every method of the class.
pub(crate) fn instance_writes<'a>(
    methods: impl IntoIterator<Item = &'a MethodDef> + Clone,
    untyped_keys: bool,
) -> HashMap<Symbol, Ty> {
    let mut out = HashMap::default();
    super::extract_methods_ivar_assignments(
        methods.clone().into_iter().filter(|m| m.receiver == MethodReceiver::Instance),
        methods,
        &mut out,
        untyped_keys,
    );
    out
}

/// An instance's variables as its methods read them: each write nilable,
/// except one `initialize` makes as a statement of its own, or one `set`
/// says is always set before it is read (CurrentAttributes' request
/// setup).
pub(crate) fn instance_bindings<'a>(
    writes: HashMap<Symbol, Ty>,
    methods: impl Iterator<Item = &'a MethodDef>,
    set: impl Fn(&Symbol) -> bool,
) -> HashMap<Symbol, Ty> {
    let initialized = super::ivars_initialized_by(methods);
    writes
        .into_iter()
        .map(|(name, ty)| {
            let ty = if set(&name) || (initialized.contains(&name) && !ty.is_open()) { ty } else { union_of(ty, Ty::Nil) };
            (name, ty)
        })
        .collect()
}

/// The class whose body [`class_bindings`] reads.
pub(crate) struct Owner<'a> {
    pub name: &'a str,
    /// The constants its body assigns, which may hold the class (`ALIAS = self`).
    pub constants: HashSet<&'a Symbol>,
}

impl Owner<'_> {
    /// Whether a call on the constant `path` can be a call on this class.
    fn may_be(&self, path: &[Symbol]) -> bool {
        // `Other::ALIAS` is another class's constant, whatever this body calls its own.
        names(path, self.name)
            || path.split_last().is_some_and(|(last, scope)| {
                self.constants.contains(last) && (scope.iter().all(|s| s.as_str().is_empty()) || names(scope, self.name))
            })
    }
}

/// Whether `e` can call one of `own`, the class methods of `owner`: bare, on
/// `self` or on a constant. A lambda counts, as nothing says when it is called.
fn calls_any(e: &Expr, owner: &Owner<'_>, own: &HashSet<&Symbol>) -> bool {
    if let ExprNode::Send { recv, method, .. } = &*e.node
        && own.contains(method)
        && recv.as_ref().is_none_or(|r| match &*r.node {
            ExprNode::SelfRef => true,
            ExprNode::Const { path } => owner.may_be(path),
            _ => false,
        })
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || calls_any(c, owner, own));
    found
}

/// Whether `path` can name `class`: in full, or by its last segments, as a
/// body nested in the same modules writes it.
fn names(path: &[Symbol], class: &str) -> bool {
    let written: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
    let full: Vec<&str> = class.split("::").filter(|s| !s.is_empty()).collect();
    full.ends_with(&written)
}

/// The class object's variables as its class methods read them: what the
/// class body (`class_body`, its statements that write one) sets, joined
/// with the class methods' writes to it. Nilable, unless the class body
/// surely sets it (`@x &&= 1` doesn't) before `statements`, all the class
/// body runs, call a class method, and no class inherits the reader
/// (`subclassed`): a subclass's own `@x` is unset.
pub(crate) fn class_bindings<'a>(
    owner: &Owner<'_>,
    ran: RunOrder<'_>,
    methods: impl IntoIterator<Item = &'a MethodDef> + Clone,
    class_body: impl IntoIterator<Item = &'a Expr>,
    statements: impl IntoIterator<Item = &'a Expr>,
    subclassed: bool,
    untyped_keys: bool,
) -> HashMap<Symbol, Ty> {
    let mut loaded: HashMap<Symbol, Ty> = HashMap::default();
    let mut set: HashSet<Symbol> = HashSet::default();
    let own: HashSet<&Symbol> = methods.clone().into_iter().filter(|m| m.receiver == MethodReceiver::Class).map(|m| &m.name).collect();
    let calls: Vec<&Expr> = statements.into_iter().filter(|e| calls_any(e, owner, &own)).collect();
    for expr in class_body {
        // With no order known, the call may be the earlier.
        let called = calls.iter().any(|call| ran.runs_by(call, expr).unwrap_or(true));
        match &*expr.node {
            _ if called => {}
            ExprNode::Assign { target: LValue::Ivar { name }, .. } => drop(set.insert(name.clone())),
            ExprNode::OpAssign { target: LValue::Ivar { name }, op, .. } if !matches!(op, OpAssignOp::AndAnd) => drop(set.insert(name.clone())),
            _ => {}
        }
        super::extract_ivar_assignments(expr, &mut loaded);
    }
    // Started from the class body's values, not empty: an index write
    // through a reader (`stores[k] = v`) joins the value it indexes, which
    // started empty would type `@stores = Concurrent::Map.new` as a Hash.
    let mut written = loaded.clone();
    super::extract_methods_ivar_assignments(
        methods.clone().into_iter().filter(|m| m.receiver == MethodReceiver::Class),
        methods,
        &mut written,
        untyped_keys,
    );
    written
        .into_iter()
        .map(|(name, ty)| {
            let ty = if !subclassed && set.contains(&name) { ty } else { union_of(ty, Ty::Nil) };
            (name, ty)
        })
        .collect()
}
