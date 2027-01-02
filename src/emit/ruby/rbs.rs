//! RBS sidecar emission for library-shape Ruby output.
//!
//! Produces `.rbs` files under a top-level `sig/` tree mirroring the
//! `.rb` layout (`app/models/article.rb` → `sig/app/models/article.rbs`).
//! Spinel #571 walks `--rbs DIR` recursively and accepts either
//! layout, but Steep / TypeProf auto-discover `sig/` by convention —
//! so this layout costs zero extra config for either consumer.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::fmt::Write;
use std::path::{Path, PathBuf};

use super::super::EmittedFile;
use crate::app::Untyped;
use crate::dialect::{
    AccessorKind, LibraryClass, MethodDef, MethodReceiver, MethodVisibility,
};
use crate::expr::{Expr, ExprNode, Literal, RESOLVED_DATA_FACTORY};
use crate::ty::{FnTy, Param, ParamKind, Ty};

thread_local! {
    /// True while rendering a class-side `def self.x` signature. See the
    /// `Ty::SelfInstance` arm of `ty_to_rbs_in`.
    static CLASS_SIDE_SIG: Cell<bool> = const { Cell::new(false) };
    /// How the declaration of the method being rendered spelled its
    /// class names. `type_name` keeps an author's spelling.
    static WRITTEN: RefCell<Option<crate::rbs::Spellings>> = const { RefCell::new(None) };
    /// The ivars the class being rendered assigns anywhere in its own body.
    static ASSIGNED_IVARS: RefCell<Option<[std::collections::BTreeSet<String>; 2]>> = const { RefCell::new(None) };
    /// The class's methods whose return is widened to `untyped` (`widened_returns`).
    static WIDENED_RETURNS: RefCell<Option<std::collections::BTreeSet<(bool, String)>>> = const { RefCell::new(None) };
}

/// The ivars the class assigns, `[instance side, class side]`: a class-body `@x = …` sets the class object's.
fn assigned_ivars(lc: &LibraryClass) -> [std::collections::BTreeSet<String>; 2] {
    fn walk(e: &Expr, out: &mut std::collections::BTreeSet<String>) {
        match &*e.node {
            ExprNode::Assign { target: crate::expr::LValue::Ivar { name }, .. }
            | ExprNode::OpAssign { target: crate::expr::LValue::Ivar { name }, .. } => {
                out.insert(name.as_str().to_string());
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let crate::expr::LValue::Ivar { name } = t {
                        out.insert(name.as_str().to_string());
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = [std::collections::BTreeSet::new(), std::collections::BTreeSet::new()];
    for m in lc.methods() {
        let side = &mut out[(m.receiver == MethodReceiver::Class) as usize];
        walk(&m.body, side);
        for p in &m.params {
            if let Some(default) = &p.default {
                walk(default, side);
            }
        }
    }
    for init in lc.ran.variables() {
        walk(init, &mut out[1]);
    }
    out
}

/// Sets [`CLASS_SIDE_SIG`] for its scope and restores the previous value
/// on drop, so an early return cannot leak the flag.
struct ClassSideGuard(bool);

impl ClassSideGuard {
    fn enter(class_side: bool) -> Self {
        ClassSideGuard(CLASS_SIDE_SIG.with(|c| c.replace(class_side)))
    }
}

impl Drop for ClassSideGuard {
    fn drop(&mut self) {
        CLASS_SIDE_SIG.with(|c| c.set(self.0));
    }
}

/// Emit an `.rbs` sidecar for a single `LibraryClass`. The output
/// path mirrors `rb_path` under a top-level `sig/` tree with the
/// extension swapped to `.rbs`.
pub(super) fn emit_library_class_rbs(lc: &LibraryClass, rb_path: &Path) -> EmittedFile {
    emit_library_class_rbs_with_factories(lc, rb_path, &[], &[])
}

/// Emit the `sig/` sidecar for an owner and its Data factory constants. `classes`
/// supplies lifted custom methods. `factories` is the one owner-constant
/// association built for this emit; an empty list falls back to a span scan.
pub(super) fn emit_library_class_rbs_with_factories(
    lc: &LibraryClass,
    rb_path: &Path,
    classes: &[LibraryClass],
    factories: &[super::library::DataFactoryOwner],
) -> EmittedFile {
    let path = sig_path_for(rb_path);
    let content = if lc.is_file_constants() { render_file_constants(lc, classes) } else { render_class(lc, classes, factories) };
    EmittedFile { path, content }
}

/// `lc` as its sidecar declares it.
pub(super) fn as_declared<'a>(lc: &'a LibraryClass, app: &crate::App) -> std::borrow::Cow<'a, LibraryClass> {
    let mut lc = with_untyped_slots(lc, app);
    if let Cow::Owned(untyped) = with_module_self_params_untyped(&lc, app) {
        lc = Cow::Owned(untyped);
    }
    if let Cow::Owned(untyped) = with_views_untyped(&lc) {
        lc = Cow::Owned(untyped);
    }
    let held = crate::ingest::held_types(app, lc.name.0.as_str());
    if held.is_empty() {
        return lc;
    }
    let holds = |method: &str, param: Option<&str>| {
        held.iter().find(|(m, p, _)| *m == method && *p == param).map(|(_, _, ty)| ty.clone())
    };
    let mut out = lc.into_owned();
    for method in out.methods_mut().filter(|m| m.receiver == MethodReceiver::Instance) {
        // A method nothing was inferred of (`initialize(subject, record, args)`) has no signature to fill in.
        let mut f = match &method.signature {
            Some(Ty::Fn(f)) => (**f).clone(),
            Some(_) => continue,
            None => {
                let untyped = |p: &crate::dialect::Param| Param { name: p.name.clone(), ty: Ty::Untyped.into(), kind: p.ty_kind() };
                FnTy { params: method.params.iter().map(untyped).collect::<Vec<_>>().into(), block: None, ret: Ty::Untyped.into(), effects: Default::default() }
            }
        };
        // Not where inference found a type: Spinel trusts a declared one without a check.
        // Not by variant alone: an ivar assigned an untyped parameter is `untyped | nil`, written `untyped` too.
        let unknown = |ty: &Ty| ty_to_rbs(ty) == "untyped";
        let mut params = f.params.to_vec();
        let mut filled = false;
        for param in params.iter_mut().filter(|p| unknown(&p.ty)) {
            if let Some(ty) = holds(method.name.as_str(), Some(param.name.as_str())) {
                param.ty = ty.into();
                filled = true;
            }
        }
        if params.is_empty() && unknown(&f.ret) && let Some(ty) = holds(method.name.as_str(), None) {
            f.ret = ty.into();
            filled = true;
        }
        if filled {
            f.params = params.into();
            method.signature = Some(Ty::Fn(f.into()));
        }
    }
    std::borrow::Cow::Owned(out)
}

pub(super) fn with_untyped_slots<'a>(lc: &'a LibraryClass, app: &crate::App) -> Cow<'a, LibraryClass> {
    let marked = |receiver: MethodReceiver, m: &MethodDef| -> Vec<(Option<crate::ident::Symbol>, Untyped)> {
        let first = (lc.name.clone(), m.name.clone(), receiver, None);
        let of_method = app.sidecar_untyped.range(first..).take_while(|((class, name, side, _), _)| *class == lc.name && *name == m.name && *side == receiver);
        of_method.map(|((.., slot), how)| (slot.clone(), *how)).collect()
    };
    fn loosened(ty: &Ty, how: Untyped) -> Ty {
        let untyped = || std::sync::Arc::new(Ty::Untyped);
        match ty {
            _ if how == Untyped::Whole => Ty::Untyped,
            Ty::Array { .. } | Ty::Tuple { .. } => Ty::Array { elem: untyped() },
            Ty::Hash { key, .. } => Ty::Hash { key: key.clone(), value: untyped() },
            Ty::Union { variants } => Ty::Union { variants: variants.iter().map(|t| loosened(t, how)).collect::<Vec<_>>().into() },
            other => other.clone(),
        }
    }
    let mut out = Cow::Borrowed(lc);
    for (at, m) in lc.methods().enumerate() {
        let Some(Ty::Fn(f)) = &m.signature else { continue };
        let mut slots = marked(m.receiver, m);
        // A helper module's `def` is emitted as `def self.`.
        if slots.is_empty() && lc.is_module && m.receiver == MethodReceiver::Class {
            slots = marked(MethodReceiver::Instance, m);
        }
        if slots.is_empty() {
            continue;
        }
        let mut f = (**f).clone();
        let mut params = f.params.to_vec();
        for (slot, how) in slots {
            match slot {
                Some(name) => params.iter_mut().filter(|p| p.name == name).for_each(|p| p.ty = loosened(&p.ty, how).into()),
                None => f.ret = Ty::Untyped.into(),
            }
        }
        f.params = params.into();
        out.to_mut().method_at_mut(at).signature = Some(Ty::Fn(f.into()));
    }
    out
}

/// A parameter that takes a class (`singleton(Article)`) is left untyped where a
/// module's own method passes its `self`: Spinel compiles that method for the module too, whose `self` it types as an
/// instance, and refuses the call against the class the including class's copy passes.
fn with_module_self_params_untyped<'a>(
    lc: &'a LibraryClass,
    app: &crate::App,
) -> std::borrow::Cow<'a, LibraryClass> {
    let takes_class = |m: &MethodDef| {
        m.receiver == MethodReceiver::Class
            && matches!(&m.signature, Some(Ty::Fn(f)) if f.params.iter().any(|p| is_class_object(&p.ty)))
    };
    // Not a walk of the app for every class: few declare such a parameter.
    if !lc.methods().any(takes_class) {
        return std::borrow::Cow::Borrowed(lc);
    }
    // The position `self` takes, or none where a splat ahead of it moves it.
    fn walk(e: &Expr, owner: &crate::ident::ClassId, out: &mut Vec<(crate::ident::Symbol, Option<usize>)>) {
        if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node
            && matches!(&*recv.node, ExprNode::Const { .. })
            && matches!(&recv.ty, Some(Ty::Class { id, .. }) if id == owner)
        {
            let splat = args.iter().position(|a| matches!(&*a.node, ExprNode::Splat { .. })).unwrap_or(args.len());
            let selves = args.iter().enumerate().filter(|(_, a)| matches!(&*a.node, ExprNode::SelfRef));
            out.extend(selves.map(|(i, _)| (method.clone(), (i < splat).then_some(i))));
        }
        e.node.for_each_child(&mut |c| walk(c, owner, out));
    }
    let mut passed = Vec::new();
    for module in app.library_classes.iter().filter(|m| m.is_module) {
        for method in module.methods().filter(|m| m.receiver == MethodReceiver::Instance) {
            walk(&method.body, &lc.name, &mut passed);
        }
    }
    if passed.is_empty() {
        return std::borrow::Cow::Borrowed(lc);
    }
    let mut out = lc.clone();
    for method in out.methods_mut().filter(|m| m.receiver == MethodReceiver::Class) {
        let Some(Ty::Fn(f)) = &method.signature else { continue };
        let mut f = (**f).clone();
        let mut params = f.params.to_vec();
        let rest = params.iter().position(|p| matches!(p.kind, ParamKind::Rest)).unwrap_or(params.len());
        for (i, param) in params.iter_mut().enumerate() {
            if is_class_object(&param.ty) && passed.iter().any(|(name, at)| *name == method.name && at.is_none_or(|at| at >= rest || at == i)) {
                param.ty = Ty::Untyped.into();
            }
        }
        f.params = params.into();
        method.signature = Some(Ty::Fn(f.into()));
    }
    std::borrow::Cow::Owned(out)
}

/// Not `ActionView::Base`, which nothing emitted is: a helper's `self` and what `ActionController::Base.helpers` answers
/// are modules.
fn with_views_untyped<'a>(lc: &'a LibraryClass) -> Cow<'a, LibraryClass> {
    fn holds_view(ty: &Ty) -> bool {
        match ty {
            Ty::Class { id, .. } => id.0.as_str() == "ActionView::Base",
            Ty::Union { variants } => variants.iter().any(holds_view),
            _ => false,
        }
    }
    let of_view = |m: &MethodDef| {
        matches!(&m.signature, Some(Ty::Fn(f)) if holds_view(&f.ret) || f.params.iter().any(|p| holds_view(&p.ty)))
    };
    if !lc.methods().any(of_view) {
        return Cow::Borrowed(lc);
    }
    let mut out = lc.clone();
    for method in out.methods_mut().filter(|m| of_view(m)) {
        let Some(Ty::Fn(f)) = &method.signature else { continue };
        let mut f = (**f).clone();
        let mut params = f.params.to_vec();
        params.iter_mut().filter(|p| holds_view(&p.ty)).for_each(|p| p.ty = Ty::Untyped.into());
        f.params = params.into();
        if holds_view(&f.ret) {
            f.ret = Ty::Untyped.into();
        }
        method.signature = Some(Ty::Fn(f.into()));
    }
    Cow::Owned(out)
}

/// Nothing but a class at run time. Not a union with an instance (`singleton(A) | B`), which holds the module's self too.
fn is_class_object(ty: &Ty) -> bool {
    match ty {
        Ty::Class { id, args } => id.0.as_str() == "Class" && args.len() == 1,
        Ty::Union { variants } => {
            variants.iter().any(is_class_object) && variants.iter().all(|v| matches!(v, Ty::Nil) || is_class_object(v))
        }
        _ => false,
    }
}

/// A file of constants alone declares no class: each constant at the top
/// level, an alias of a class or module as RBS's alias of it
/// (`class RemoteThing = Thing`), any other value with its type.
fn render_file_constants(lc: &LibraryClass, classes: &[LibraryClass]) -> String {
    let mut s = String::new();
    for (name, value) in lc.constants() {
        let name = name.as_str();
        match (aliased(value, classes, 0), &value.ty) {
            (Some((written, class)), _) => {
                let keyword = if classes.iter().any(|lc| lc.is_module && lc.name.0.as_str() == class) { "module" } else { "class" };
                writeln!(s, "{keyword} {name} = ::{written}").unwrap();
            }
            (None, Some(ty)) if !matches!(ty, Ty::SelfInstance) => writeln!(s, "{name}: {}", ty_to_rbs(ty)).unwrap(),
            _ => writeln!(s, "{name}: untyped").unwrap(),
        }
    }
    s
}

/// The written target of a class or module alias, and the class it names:
/// a read of the class itself, which analysis types as the class's name
/// (`Thing` for `RemoteThing = Thing`), or of another such alias in a file
/// of constants alone (`SecondThing = RemoteThing`, also typed `Thing`).
fn aliased(value: &Expr, classes: &[LibraryClass], depth: usize) -> Option<(String, String)> {
    let (ExprNode::Const { path }, Some(Ty::Class { id, .. })) = (&*value.node, &value.ty) else { return None };
    let written = path.iter().map(|segment| segment.as_str()).collect::<Vec<_>>().join("::");
    let written = written.trim_start_matches("::").to_string();
    if id.0.as_str() == written {
        return Some((written, id.0.as_str().to_string()));
    }
    let (_, other) = classes
        .iter()
        .filter(|lc| lc.is_file_constants())
        .flat_map(|lc| lc.constants())
        .find(|(name, _)| name.as_str() == written)?;
    let (_, class) = (depth < 8).then(|| aliased(other, classes, depth + 1)).flatten()?;
    Some((written, class))
}

/// Compute the `sig/`-rooted destination path for a `.rb` source path.
/// `app/models/article.rb` → `sig/app/models/article.rbs`. Idempotent
/// if `rb_path` already starts with `sig/` (defensive — currently no
/// caller passes such a path).
fn sig_path_for(rb_path: &Path) -> PathBuf {
    let with_rbs_ext = rb_path.with_extension("rbs");
    if with_rbs_ext.starts_with("sig") {
        with_rbs_ext
    } else {
        PathBuf::from("sig").join(with_rbs_ext)
    }
}

/// Render a library class or module with enclosing namespaces, includes, method
/// signatures, and admitted Data factories nested under their constant owner.
fn render_class(
    lc: &LibraryClass,
    classes: &[LibraryClass],
    factories: &[super::library::DataFactoryOwner],
) -> String {
    let mut s = String::new();
    let name = lc.name.0.as_str();
    let segments: Vec<&str> = name.split("::").collect();
    let depth = segments.len();

    if lc.is_module {
        for (i, seg) in segments.iter().enumerate() {
            writeln!(s, "{}module {seg}", "  ".repeat(i)).unwrap();
        }
    } else {
        for (i, seg) in segments.iter().take(depth - 1).enumerate() {
            writeln!(s, "{}module {seg}", "  ".repeat(i)).unwrap();
        }
        let last = segments[depth - 1];
        let pad = "  ".repeat(depth - 1);
        match lc.parent.as_ref() {
            // `DelegateClass(Const)` names a class RBS has no name for.
            Some(p) if crate::analyze::delegate_target(p.0.as_str()).is_some() => writeln!(s, "{pad}class {last}").unwrap(),
            Some(p) => writeln!(s, "{pad}class {last} < {}", type_name(p.0.as_str(), &segments[..depth - 1])).unwrap(),
            None if lc.data_define().is_some() => writeln!(s, "{pad}class {last} < ::Data").unwrap(),
            None => writeln!(s, "{pad}class {last}").unwrap(),
        }
    }

    let body_pad = "  ".repeat(depth);

    if let Some((members, _)) = lc.data_define() {
        if !lc.methods().any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "new") {
            writeln!(s, "{body_pad}def self.new: (*untyped, **untyped) -> instance").unwrap();
        }
        // A `def` in the `Data.define` block replaces the reader, and RBS
        // rejects a second declaration of one method.
        let defined = |member: &crate::ident::Symbol| {
            lc.methods().any(|m| m.receiver == MethodReceiver::Instance && m.name == *member)
        };
        for member in members.iter().filter(|member| !defined(member)) {
            writeln!(s, "{body_pad}def `{}`: () -> untyped", member.as_str()).unwrap();
        }
    }

    for inc in lc.includes() {
        writeln!(s, "{body_pad}include {}", type_name(inc.0.as_str(), &segments)).unwrap();
    }
    if lc.has_includes() && lc.has_methods() {
        writeln!(s).unwrap();
    }

    for (name, value) in lc.constants() {
        let factory = super::library::lifted_data_factory(lc, name.as_str(), classes, factories);
        render_data_factory(&mut s, lc, name.as_str(), value, &body_pad, factory);
    }

    let previous = ASSIGNED_IVARS.with(|a| a.replace(Some(assigned_ivars(lc))));
    let previous_widened = WIDENED_RETURNS.with(|w| w.replace(Some(widened_returns(lc))));
    for (index, m) in lc.methods().enumerate() {
        // One a later definition replaced: RBS declares a name once.
        if m.replaced_name().is_some() { continue; }
        if lc.data_define().is_some() && lc.methods().skip(index + 1).any(|later| later.name == m.name && later.receiver == m.receiver) { continue; }
        let line = render_method(m, &segments);
        let visibility = if lc.data_define().is_some() && m.visibility != MethodVisibility::Public { "private " } else { "" };
        writeln!(s, "{body_pad}{visibility}{line}").unwrap();
    }
    ASSIGNED_IVARS.with(|a| a.replace(previous));
    WIDENED_RETURNS.with(|w| w.replace(previous_widened));

    for i in (0..depth).rev() {
        writeln!(s, "{}end", "  ".repeat(i)).unwrap();
    }

    s
}

/// Render an admitted factory as a nested Data subclass; leave unrelated or
/// unresolved constants alone. Keep generated constructor/readers untyped and
/// omit a generated reader when the custom block supplies that method.
fn render_data_factory(s: &mut String, owner: &LibraryClass, name: &str, value: &Expr, pad: &str, factory: Option<&LibraryClass>) {
    if value.decisions & RESOLVED_DATA_FACTORY == 0 {
        return;
    }
    let Some(Ty::Class { id, args: type_args }) = &value.ty else { return };
    if !type_args.is_empty() || id.0.as_str() != format!("{}::{name}", owner.name.0.as_str()) {
        return;
    }
    let ExprNode::Send { args, .. } = &*value.node else { return };
    let Some(members) = args.iter().map(|arg| match &*arg.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
        _ => None,
    }).collect::<Option<Vec<_>>>() else { return };
    writeln!(s, "{pad}class {name} < ::Data").unwrap();
    writeln!(s, "{pad}  def self.new: (*untyped, **untyped) -> instance").unwrap();
    for member in members {
        if factory.is_some_and(|class| {
            class.methods().any(|method| {
                method.receiver == MethodReceiver::Instance && method.name.as_str() == member
            })
        }) {
            continue;
        }
        writeln!(s, "{pad}  def `{member}`: () -> untyped").unwrap();
    }
    if let Some(factory) = factory {
        let enclosing: Vec<_> = factory.name.0.as_str().split("::").collect();
        for method in factory.methods() {
            // RBS has no protected visibility; private is the conservative
            // representation for both non-public Ruby instance visibilities.
            let visibility = match method.visibility {
                MethodVisibility::Public => "",
                MethodVisibility::Protected | MethodVisibility::Private => "private ",
            };
            writeln!(
                s,
                "{pad}  {visibility}{}",
                render_method(method, &enclosing)
            )
            .unwrap();
        }
    }
    writeln!(s, "{pad}end").unwrap();
}

fn render_method(m: &MethodDef, enclosing: &[&str]) -> String {
    let written = super::library::written_names(&enclosing.join("::"), m.name.as_str());
    let previous = WRITTEN.with(|w| w.replace(written));
    let line = render_method_in(m, enclosing);
    WRITTEN.with(|w| w.replace(previous));
    line
}

fn render_method_in(m: &MethodDef, enclosing: &[&str]) -> String {
    // Class-receiver methods can't be attr_reader / attr_writer at the
    // RBS surface — the `attr_*` shorthand only describes instance
    // attributes, and an `attr_reader name?: bool` form lacks any way
    // to express singleton-scope. `def self.abstract?; true; end` flows
    // through the lowerer with AccessorKind::AttributeReader (predicate
    // shape, no body argument), but emitting it as `attr_reader
    // abstract?: bool` then trips spinel's RBS extractor into adding an
    // ivar named `@abstract?` — invalid C identifier. Fall through to
    // `def self.name` rendering for any class-receiver method.
    if matches!(m.receiver, MethodReceiver::Class) {
        return render_def(m, enclosing);
    }
    match m.kind {
        AccessorKind::AttributeReader
            if matches!(&*accessor_body(&m.body).node, ExprNode::Ivar { name } if name == &m.name) =>
        {
            render_attr_reader(m, enclosing)
        }
        AccessorKind::AttributeWriter if plain_writer(m) => render_attr_writer(m, enclosing),
        _ => render_def(m, enclosing),
    }
}

fn accessor_body(body: &Expr) -> &Expr {
    match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => accessor_body(&exprs[0]),
        _ => body,
    }
}

fn plain_writer(m: &MethodDef) -> bool {
    let Some(param) = m.params.first() else { return false };
    matches!(&*accessor_body(&m.body).node,
        ExprNode::Assign { target: crate::expr::LValue::Ivar { name }, value }
            if name.as_str() == m.name.as_str().trim_end_matches('=')
                && matches!(&*accessor_body(value).node, ExprNode::Var { name, .. } if name == &param.name))
}

/// A body answering an ivar typed only `nil`: the class itself never assigns it, and a subclass that does
/// (`Dry::Monads::Result#dry_monads_value` reads the `@value` `Success` sets) would be answered nil by the seed.
fn reads_unassigned_ivar(m: &MethodDef, ret: &Ty) -> bool {
    let widened = WIDENED_RETURNS.with(|w| {
        w.borrow().as_ref().is_some_and(|set| set.contains(&(m.receiver == MethodReceiver::Class, m.name.as_str().to_string())))
    });
    if widened && !matches!(ret, Ty::Untyped) {
        return true;
    }
    if !matches!(ret, Ty::Nil) {
        return false;
    }
    match &*accessor_body(&m.body).node {
        ExprNode::Ivar { name } => ASSIGNED_IVARS.with(|a| a.borrow().as_ref().is_some_and(|sides| {
            !sides[(m.receiver == MethodReceiver::Class) as usize].contains(name.as_str())
        })),
        _ => false,
    }
}

/// Whether some exit of `body` answers an expression `hit` accepts: the tail, a `return`, a branch or a rescue's value.
fn some_exit_answers(body: &Expr, hit: &dyn Fn(&Expr) -> bool) -> bool {
    fn tail_answers(e: &Expr, hit: &dyn Fn(&Expr) -> bool) -> bool {
        match &*e.node {
            ExprNode::Seq { exprs } => exprs.last().is_some_and(|x| tail_answers(x, hit)),
            ExprNode::If { then_branch, else_branch, .. } => tail_answers(then_branch, hit) || tail_answers(else_branch, hit),
            ExprNode::Case { arms, .. } => arms.iter().any(|a| tail_answers(&a.body, hit)),
            ExprNode::BeginRescue { body, rescues, else_branch, .. } => {
                (else_branch.is_none() && tail_answers(body, hit))
                    || else_branch.as_ref().is_some_and(|x| tail_answers(x, hit))
                    || rescues.iter().any(|r| tail_answers(&r.body, hit))
            }
            ExprNode::Return { value } => tail_answers(value, hit),
            ExprNode::RescueModifier { expr, fallback } => tail_answers(expr, hit) || tail_answers(fallback, hit),
            // `copy = size` answers what it assigns.
            ExprNode::Assign { target: crate::expr::LValue::Var { .. } | crate::expr::LValue::Ivar { .. }, value } => tail_answers(value, hit),
            ExprNode::BoolOp { left, right, .. } => tail_answers(left, hit) || tail_answers(right, hit),
            ExprNode::CaseMatch { arms, else_body, .. } => {
                arms.iter().any(|a| tail_answers(&a.body, hit)) || else_body.as_ref().is_some_and(|x| tail_answers(x, hit))
            }
            _ => hit(e),
        }
    }
    fn returns_answer(e: &Expr, hit: &dyn Fn(&Expr) -> bool) -> bool {
        if let ExprNode::Return { value } = &*e.node
            && tail_answers(value, hit)
        {
            return true;
        }
        // An attached block's `return` leaves the method; a `->` lambda elsewhere answers its own call.
        if let ExprNode::Send { recv, args, block, .. } = &*e.node {
            let in_block = block.as_ref().is_some_and(|b| match &*b.node {
                ExprNode::Lambda { body, .. } => returns_answer(body, hit),
                _ => returns_answer(b, hit),
            });
            return in_block
                || recv.as_ref().is_some_and(|r| returns_answer(r, hit))
                || args.iter().any(|a| returns_answer(a, hit));
        }
        if matches!(&*e.node, ExprNode::Lambda { .. }) {
            return false;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || returns_answer(c, hit));
        found
    }
    tail_answers(body, hit) || returns_answer(body, hit)
}

/// Some exit answers an untyped parameter as it came. Its return is then whatever a caller passes, which no
/// narrower declaration covers (dry-struct's `To.dry_struct_keys(attributes)` typed nil, dry-schema's
/// `json_date(value)` typed `Date?`).
fn answers_an_untyped_parameter(m: &MethodDef) -> bool {
    // Not by name alone: an RBS-declared positional parameter is named `arg0`; it sits at the same position.
    let untyped_param = |name: &crate::ident::Symbol| {
        let Some(index) = m.params.iter().position(|p| p.name == *name) else { return false };
        let param = &m.params[index];
        let declared = match &m.signature {
            Some(Ty::Fn(fn_ty)) => if param.keyword {
                fn_ty.params.iter().find(|p| p.name == *name)
            } else {
                let position = m.params[..index].iter().filter(|p| !p.keyword).count();
                fn_ty.params.iter().filter(|p| matches!(p.kind, ParamKind::Required | ParamKind::Optional | ParamKind::Rest)).nth(position)
            }
            .map(|p| (*p.ty).clone()),
            _ => None,
        };
        // A nil-only parameter is written `untyped` too (`render_typed_params`), and so is one typed only from its
        // literal default (`with_defaults_covered`).
        let literal_default_alone = param.default.as_ref().is_some_and(|e| {
            matches!(&*e.node, ExprNode::Lit { value } if !matches!(value, crate::expr::Literal::Nil))
                && declared.as_ref().is_some_and(|t| e.ty.as_ref() == Some(t))
        });
        literal_default_alone || declared.is_none_or(|t| matches!(t, Ty::Untyped | Ty::Var { .. } | Ty::Nil))
    };
    some_exit_answers(&m.body, &|e| matches!(&*e.node, ExprNode::Var { name, .. } if untyped_param(name)))
}

/// The class's methods whose return is a caller's untyped value, `(class side?, name)`: those answering an untyped
/// parameter, and those answering a call to one on the same receiver (`params_date(value) = json_date(value)`).
fn widened_returns(lc: &LibraryClass) -> std::collections::BTreeSet<(bool, String)> {
    let side = |m: &MethodDef| m.receiver == MethodReceiver::Class;
    let mut out: std::collections::BTreeSet<(bool, String)> = lc
        .methods()
        .filter(|m| answers_an_untyped_parameter(m) || answers_a_rewritten_list(m, lc))
        .map(|m| (side(m), m.name.as_str().to_string()))
        .collect();
    loop {
        let mut grew = false;
        for m in lc.methods() {
            let key = (side(m), m.name.as_str().to_string());
            if out.contains(&key) {
                continue;
            }
            let calls_widened = |e: &Expr| match &*e.node {
                ExprNode::Send { recv, method, .. } => {
                    let own = recv.as_ref().is_none_or(|r| match &*r.node {
                        ExprNode::SelfRef => true,
                        ExprNode::Const { path } => side(m) && path.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("::") == lc.name.0.as_str(),
                        _ => false,
                    });
                    own && out.contains(&(side(m), method.as_str().to_string()))
                }
                _ => false,
            };
            if some_exit_answers(&m.body, &calls_widened) {
                out.insert(key);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    out
}

/// A memo of a list of no settled element that another method sets to a list of one (http_accept_language's `user_preferred_languages`
/// and its writer, given `%w[fr]`): the seed would hold the ivar to the one, and Spinel refuses the other.
fn answers_a_rewritten_list(m: &MethodDef, lc: &LibraryClass) -> bool {
    use crate::expr::LValue;
    let open = |ty: &Ty| matches!(ty, Ty::Array { elem } if matches!(**elem, Ty::Untyped | Ty::Union { .. }));
    if !matches!(&m.signature, Some(Ty::Fn(fn_ty)) if open(&fn_ty.ret)) {
        return false;
    }
    let side = m.receiver == MethodReceiver::Class;
    let settled = |ivar: &crate::ident::Symbol| {
        fn sets(e: &Expr, ivar: &crate::ident::Symbol) -> bool {
            let here = matches!(&*e.node, ExprNode::Assign { target: LValue::Ivar { name }, value }
                if name == ivar && matches!(&value.ty, Some(Ty::Array { elem }) if !matches!(**elem, Ty::Untyped | Ty::Union { .. } | Ty::Var { .. })));
            let mut found = here;
            e.node.for_each_child(&mut |c| found = found || sets(c, ivar));
            found
        }
        lc.methods().any(|other| (other.receiver == MethodReceiver::Class) == side && sets(&other.body, ivar))
    };
    some_exit_answers(&m.body, &|e| matches!(&*e.node, ExprNode::OpAssign { target: LValue::Ivar { name }, .. } if settled(name)))
}

/// Whether RBS reads `name` bare. Its identifiers are ASCII, Ruby's are not.
fn is_rbs_ident(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A method name as a declaration spells it: Phlex's `def 🦺` is quoted.
fn method_name(name: &str) -> Cow<'_, str> {
    let operator = name.starts_with(|c: char| c.is_ascii_punctuation() && c != '_');
    if operator || is_rbs_ident(name.strip_suffix(['?', '!', '=']).unwrap_or(name)) {
        name.into()
    } else {
        format!("`{name}`").into()
    }
}

/// A record key with its separator. `"aria-sort": T` does not parse, and
/// `"aria-sort" => T` would be a String key.
fn record_key(name: &str) -> String {
    if is_rbs_ident(name.strip_suffix(['?', '!']).unwrap_or(name)) {
        format!("{name}:")
    } else {
        // Not `{:?}`: RBS does not read its `\u{…}`, and reads `\0` with the digits after it.
        let quoted = name.replace('\\', r"\\").replace('"', r#"\""#).replace('\0', r"\x00");
        format!(":\"{quoted}\" =>")
    }
}

/// Whether a rendered type is the bare name of a class, `A::B` or `::A`.
fn is_class_name(ty: &str) -> bool {
    ty.strip_prefix("::")
        .unwrap_or(ty)
        .split("::")
        .all(|seg| is_rbs_ident(seg) && seg.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// A positional parameter's name, which RBS lets a signature leave out.
fn positional(ty: &str, name: &str) -> String {
    if is_rbs_ident(name) { format!("{ty} {name}") } else { ty.to_string() }
}

fn render_attr_reader(m: &MethodDef, enclosing: &[&str]) -> String {
    let ty = match &m.signature {
        Some(Ty::Fn(fn_ty)) if reads_unassigned_ivar(m, &fn_ty.ret) => "untyped".to_string(),
        Some(Ty::Fn(fn_ty)) => ty_to_rbs_in(&fn_ty.ret, enclosing),
        _ => "untyped".to_string(),
    };
    format!("attr_reader {}: {}", method_name(m.name.as_str()), ty)
}

fn render_attr_writer(m: &MethodDef, enclosing: &[&str]) -> String {
    let ty = match &m.signature {
        Some(Ty::Fn(fn_ty)) if !fn_ty.params.is_empty() => {
            let FnTy { params, .. } = &**fn_ty;
            ty_to_rbs_in(&params[0].ty, enclosing)
        }
        _ => "untyped".to_string(),
    };
    let bare = m.name.as_str().trim_end_matches('=');
    format!("attr_writer {}: {}", method_name(bare), ty)
}

fn render_def(m: &MethodDef, enclosing: &[&str]) -> String {
    let receiver_prefix = match m.receiver {
        MethodReceiver::Instance => "",
        MethodReceiver::Class => "self.",
    };
    let class_side = matches!(m.receiver, MethodReceiver::Class);
    let _side = ClassSideGuard::enter(class_side);
    // A full forwarder has no named rest binding. Neither its keywords
    // nor its block can be inferred from the synthetic signature slot.
    let sig = match &m.signature {
        Some(Ty::Fn(fn_ty)) if !m.params.iter().any(|p| p.forwarding) => {
            let FnTy { params, block, ret, .. } = &**fn_ty;
            let params = with_defaults_covered(params, &m.params);
            let params_str = render_typed_params(&params, enclosing);
            let block_str = match block.as_deref() {
                Some(b) => format!(" {{ {} }}", render_block_ty(b, enclosing)),
                None => String::new(),
            };
            let ret_str = if reads_unassigned_ivar(m, ret) { "untyped".to_string() } else { ty_to_rbs_in(ret, enclosing) };
            format!("({}){} -> {}", params_str, block_str, ret_str)
        }
        _ => render_untyped_fallback(m),
    };
    format!("def {receiver_prefix}{}: {sig}", method_name(m.name.as_str()))
}

fn render_untyped_fallback(m: &MethodDef) -> String {
    // Kind-aware like render_typed_params — a keyword param rendered
    // positionally makes the sig disagree with the def (spinel then
    // mis-binds the call and type-checks kwarg defaults in the
    // caller's context).
    let parts: Vec<String> = m
        .params
        .iter()
        .map(|p| {
            let name = p.name.as_str();
            let optional = if p.default.is_some() { "?" } else { "" };
            if p.forwarding {
                "*untyped, **untyped".to_string()
            } else if p.keyword && p.rest {
                format!("**{}", positional("untyped", name))
            } else if p.keyword {
                format!("{optional}{name}: untyped")
            } else if p.rest {
                format!("*{}", positional("untyped", name))
            } else {
                format!("{optional}{}", positional("untyped", name))
            }
        })
        .collect();
    let block = if m.params.iter().any(|p| p.forwarding) {
        " ?{ (*untyped, **untyped) -> untyped }"
    } else { "" };
    format!("({}){block} -> untyped", parts.join(", "))
}

/// An optional parameter's declared type widened to `untyped` where it does not cover its own default: view_component's
/// `render(options = {}, …)` typed `Ui::Button` from its calls, and Spinel refuses the `{}` in that slot.
fn with_defaults_covered(params: &[Param], defs: &[crate::dialect::Param]) -> Vec<Param> {
    fn covers(declared: &Ty, default: &Ty) -> bool {
        let same_kind = |a: &Ty, b: &Ty| {
            a == b
                || matches!((a, b), (Ty::Hash { .. }, Ty::Hash { .. }) | (Ty::Array { .. }, Ty::Array { .. }))
                || matches!((a, b), (Ty::Class { id: x, .. }, Ty::Class { id: y, .. }) if x == y)
        };
        match declared {
            Ty::Untyped | Ty::Var { .. } => true,
            Ty::Union { variants } => variants.iter().any(|v| same_kind(v, default) || matches!(v, Ty::Untyped)),
            d => same_kind(d, default),
        }
    }
    let positional: Vec<&crate::dialect::Param> = defs.iter().filter(|d| !d.keyword && !d.rest && !d.forwarding).collect();
    let mut position = 0;
    params
        .iter()
        .map(|p| {
            let def = match p.kind {
                ParamKind::Required | ParamKind::Optional => {
                    let d = positional.get(position).copied();
                    position += 1;
                    d
                }
                ParamKind::Keyword { .. } => defs.iter().find(|d| d.keyword && d.name == p.name),
                _ => None,
            };
            let default_ty = def.and_then(|d| d.default.as_ref()).and_then(|e| e.ty.clone());
            // A type no wider than its literal default says only what the default is, not what callers pass:
            // view_component's `icon(key, size: "md")` declared `?size: String`, and `icon(…, size: :sm)` handed a Symbol.
            let from_default_alone = def
                .and_then(|d| d.default.as_ref())
                .is_some_and(|e| matches!(&*e.node, ExprNode::Lit { value } if !matches!(value, crate::expr::Literal::Nil)))
                && default_ty.as_ref() == Some(&*p.ty);
            if from_default_alone {
                let mut widened = p.clone();
                widened.ty = std::sync::Arc::new(Ty::Untyped);
                return widened;
            }
            match default_ty {
                // Not for a nil default: Spinel keeps nil in an optional parameter's slot, as the lanes have run it.
                Some(t) if !matches!(t, Ty::Untyped | Ty::Var { .. } | Ty::Nil) && !covers(&p.ty, &t) => {
                    let mut widened = p.clone();
                    widened.ty = std::sync::Arc::new(Ty::Untyped);
                    widened
                }
                _ => p.clone(),
            }
        })
        .collect()
}

fn render_typed_params(params: &[Param], enclosing: &[&str]) -> String {
    // Group: required pos, optional pos, rest, required kw, optional kw,
    // kw rest, block (block handled outside). RBS requires a specific
    // order; the IR already carries them in that order from the lowerers.
    let mut parts = Vec::new();
    for p in params {
        let name = p.name.as_str();
        // IR keyword-rest params name the collected Hash, while RBS
        // **T names the type of each keyword value (see rbs ingestion).
        let param_ty = match (&p.kind, &*p.ty) {
            (ParamKind::KeywordRest, Ty::Hash { value, .. }) => &**value,
            _ => &p.ty,
        };
        let mut ty = ty_to_rbs_in(param_ty, enclosing);
        // A parameter whose every observed call site passed nil is not a
        // `nil`-typed parameter: seeded as such, spinel refuses the method
        // ("param has unsupported type nil"). Widen to untyped.
        if ty == "nil" {
            ty = "untyped".to_string();
        }
        let part = match p.kind {
            ParamKind::Required => positional(&ty, name),
            ParamKind::Optional => format!("?{}", positional(&ty, name)),
            ParamKind::Rest => format!("*{}", positional(&ty, name)),
            ParamKind::Keyword { required: true } => format!("{name}: {ty}"),
            ParamKind::Keyword { required: false } => format!("?{name}: {ty}"),
            ParamKind::KeywordRest => format!("**{}", positional(&ty, name)),
            ParamKind::Block => continue,
        };
        parts.push(part);
    }
    parts.join(", ")
}

fn render_block_ty(b: &Ty, enclosing: &[&str]) -> String {
    match b {
        Ty::Fn(fn_ty) => {
            let FnTy { params, ret, .. } = &**fn_ty;
            let p = render_typed_params(params, enclosing);
            format!("({p}) -> {}", ty_to_rbs_in(ret, enclosing))
        }
        // Block slot containing a non-Fn type is unusual; fall back to
        // an untyped block contract.
        _ => "(*untyped) -> untyped".to_string(),
    }
}

/// Render a `Ty` as an RBS type expression, at the top level.
pub fn ty_to_rbs(ty: &Ty) -> String {
    ty_to_rbs_in(ty, &[])
}

/// Render a `Ty` as an RBS type expression inside the declaration
/// `enclosing` names (its `module`/`class` segments, outermost first).
///
/// A type name in RBS resolves LEXICALLY, as a constant does in Ruby:
/// inside `module Views; module Search`, `Search` is `Views::Search`.
/// A `Ty::Class` id that analysis gives is the top-level name, so one a
/// nearer declaration would capture is written rooted (`type_name`:
/// `::Search`), which names the same class from anywhere. lobsters'
/// search view is exactly that shape — `Views::Search.index_into(io,
/// Search search, …)` — and spinel, once it read the name lexically,
/// typed `search` as the view module and refused
/// `search.total_results > -1`. The outermost segment is not a
/// collision: inside `class Domain`, `Domain` resolves to the top-level
/// `Domain` it names, so a model's references to itself stay bare and
/// only the shadowed names change.
fn ty_to_rbs_in(ty: &Ty, enclosing: &[&str]) -> String {
    let rbs = |t: &Ty| ty_to_rbs_in(t, enclosing);
    // Not bare where a nesting declares the name (faker's `Faker::String`, `Faker::Time`): there it names that class.
    let core = |name: &str| -> String {
        let registers = super::library::registers;
        if (1..=enclosing.len()).any(|depth| registers(&format!("{}::{name}", enclosing[..depth].join("::")))) {
            format!("::{name}")
        } else {
            name.to_string()
        }
    };
    match ty {
        Ty::TypeParam { .. } => "untyped".into(),
        Ty::Int => core("Integer"),
        Ty::Float => core("Float"),
        Ty::Bool => "bool".into(),
        Ty::Str => core("String"),
        Ty::Sym => core("Symbol"),
        Ty::Date => core("Date"),
        // Ruby has a native `Time`; datetime columns hydrate to it via
        // apply_datetime_lowering.
        Ty::Time => core("Time"),
        Ty::Nil => "nil".into(),
        // RBS can SPELL this one — `instance` is its own syntax, and
        // it is where roundhouse reads it from. It is still a
        // diagnostic rather than a round-trip: `dispatch` substitutes
        // a self type with the receiving class before the type is
        // stored or joined (see `Ty::SelfInstance`), so one arriving
        // here is a signature that was read and never dispatched.
        // Printing `instance` back out would make that defect
        // invisible precisely because the output stays valid.
        // The exception is a class-side signature: `def self.make; new;
        // end` keeps `SelfInstance` on purpose so that `Child.make`
        // answers Child at dispatch (`analyze::body`), and RBS
        // `instance` in a singleton method means exactly that.
        Ty::SelfInstance if CLASS_SIDE_SIG.with(Cell::get) => "instance".into(),
        Ty::SelfInstance => {
            crate::emit::diagnostics::unsupported_self_instance_ty("rbs")
        }
        // Analysis-time relation type. On the STRICT targets reaching
        // here is a coverage gap — a chain that escaped the arel fold
        // with no runtime to fall back on — and their renderers report
        // it. The ruby family is the exception this arm exists for:
        // `runtime/ruby/active_record/relation.rb` IS a real class, the
        // emitted code names it (`ActiveRecord::Relation.new(Room)` is
        // what a `has_many :through` reader returns), and the
        // `lower_residue` diagnostic already says so in as many words —
        // "executes on the runtime Relation in ruby-family targets,
        // unsupported at strict-target emit". Naming it here is not a
        // degrade to `Array[T]`; it is the type the method actually
        // has. The class is non-generic in v1 (its element type is
        // `untyped`), so the `of` is dropped rather than rendered.
        Ty::Relation { .. } => "ActiveRecord::Relation".into(),
        Ty::Array { elem } => format!("{}[{}]", core("Array"), rbs(elem)),
        Ty::Hash { key, value } => format!("{}[{}, {}]", core("Hash"), rbs(key), rbs(value)),
        Ty::Tuple { elems } => {
            let inner: Vec<String> = elems.iter().map(rbs).collect();
            format!("[{}]", inner.join(", "))
        }
        Ty::Record { row } => {
            let inner: Vec<String> = row
                .fields
                .iter()
                .map(|(k, v)| format!("{} {}", record_key(k.as_str()), rbs(v)))
                .collect();
            format!("{{ {} }}", inner.join(", "))
        }
        Ty::Union { variants } => render_union(variants, enclosing),
        // The class object itself (`class_object_return_ty`), which RBS
        // spells `singleton(C)`; `Class[C]` is not an RBS type. It takes a
        // class name only: `singleton(untyped)` and `singleton(Hash[K, V])`
        // do not parse, and there the class object is a `Class`.
        Ty::Class { id, args } if id.0.as_str() == "Class" && args.len() == 1 => {
            let of = rbs(&args[0]);
            if is_class_name(&of) { format!("singleton({of})") } else { core("Class") }
        }
        // The source ENV protocol has no runtime class; Spinel passes its Hash snapshot.
        Ty::Class { id, args } if id.0.as_str() == "_RoundhouseEnvironment" && args.is_empty() => {
            "Hash[String, String]".into()
        }
        Ty::Class { id, args } => {
            let name = type_name(id.0.as_str(), enclosing);
            // Match the arity of the class declaration we emit. External
            // types keep the arguments from their own RBS contract.
            if args.is_empty() || super::library::erases_parameters(id.0.as_str()) {
                name
            } else {
                let a: Vec<String> = args.iter().map(rbs).collect();
                format!("{name}[{}]", a.join(", "))
            }
        }
        Ty::Fn(fn_ty) => {
            let FnTy { params, ret, .. } = &**fn_ty;
            // Procs in value position render as `^(Params) -> Ret`.
            let p = render_typed_params(params, enclosing);
            format!("^({p}) -> {}", rbs(ret))
        }
        Ty::Var { .. } => "untyped".into(),
        Ty::Untyped => "untyped".into(),
        Ty::Bottom => "bot".into(),
    }
}

/// `raw` as the sidecar spells it inside `enclosing`. A name the method's
/// declaration wrote rooted (`::X`), or that its reader kept as written
/// with matching lexical nesting, stays as written. Another name
/// in a declared method (one a `sig/` reader qualified, or with no recorded
/// spelling) keeps main's rule: rooted when its first segment is a nested
/// enclosing segment. A name analysis generated is also rooted when a
/// class analysis knows would capture it. Then `raw` is a full name, since
/// analysis would have resolved a written one to that nearer class; a
/// name analysis left as written is not one of its classes and stays.
fn type_name(raw: &str, enclosing: &[&str]) -> String {
    let declared = WRITTEN.with(|w| w.borrow().as_ref().map(|names| names.get(raw).cloned()));
    if let Some(Some((written, same_nesting))) = &declared
        && (written.starts_with("::") || (*same_nesting && written == raw)) {
        return written.clone();
    }
    let first = raw.split("::").next().unwrap_or(raw);
    let registers = super::library::registers;
    let captured = declared.is_none()
        && (registers(raw) || crate::gem_boundary::RUBY_CORE.contains(&raw))
        && (1..=enclosing.len()).any(|depth| registers(&format!("{}::{first}", enclosing[..depth].join("::"))));
    if captured || enclosing.iter().skip(1).any(|seg| *seg == first) { format!("::{raw}") } else { raw.to_string() }
}

fn render_union(variants: &[Ty], enclosing: &[&str]) -> String {
    // `String | untyped` IS `untyped` — the gradual arm subsumes every
    // other one, so rendering the members alongside it advertises a
    // precision the type does not have. Spinel reads `(String |
    // untyped)` as a real union and emits the poly dispatch anyway, so
    // the fake arm costs speed on top of honesty. Collapse first,
    // before the `T?` sugar, or a `T | untyped | nil` renders the
    // equally-meaningless `untyped?`.
    if variants.iter().any(|v| matches!(v, Ty::Untyped | Ty::Var { .. })) {
        return "untyped".into();
    }
    // `T | nil` collapses to `T?` (RBS idiomatic optional form).
    let has_nil = variants.iter().any(|v| matches!(v, Ty::Nil));
    // Dedup members, preserving first-seen order. A `case`/branch
    // return like `@id | @title | @body` typed `Integer | String |
    // String` should render `(Integer | String)`, not repeat the
    // `String`. By the RENDERED text, not the `Ty`: members RBS cannot
    // tell apart print the same (`Relation { Story } | Relation {
    // Comment }` is `ActiveRecord::Relation` twice — lobsters'
    // `searched_model.none`, #132).
    let mut rendered: Vec<String> = Vec::new();
    for v in variants.iter().filter(|v| !matches!(v, Ty::Nil)) {
        let r = ty_to_rbs_in(v, enclosing);
        if !rendered.contains(&r) {
            rendered.push(r);
        }
    }
    if has_nil && rendered.len() == 1 {
        // A nested union (`(T | nil) | nil`) already rendered `T?`.
        if rendered[0].ends_with('?') {
            return rendered.into_iter().next().unwrap();
        }
        return format!("{}?", rendered[0]);
    }
    if rendered.is_empty() {
        // All-Nil union; degenerate but represent it.
        return "nil".into();
    }
    if has_nil {
        format!("({} | nil)", rendered.join(" | "))
    } else if rendered.len() == 1 {
        rendered.into_iter().next().unwrap()
    } else {
        format!("({})", rendered.join(" | "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Symbol;

    #[test]
    fn keyword_rest_renders_values_not_a_nested_hash() {
        let hash = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Str) };
        let params = [
            Param { name: Symbol::from("mapping"), ty: hash.clone().into(), kind: ParamKind::Required },
            Param { name: Symbol::from("opts"), ty: hash.into(), kind: ParamKind::KeywordRest },
        ];
        assert_eq!(render_typed_params(&params, &[]), "Hash[Symbol, String] mapping, **String opts");
    }

    // #2640: spellings `spinel_rbs_extract` refuses, which stop `spin build`.
    #[test]
    fn a_class_object_of_no_known_class_is_a_class() {
        let class = |name: &str, args: Vec<Ty>| Ty::Class { id: crate::ident::ClassId(Symbol::from(name)), args: args.into() };
        let object_of = |ty: Ty| ty_to_rbs(&class("Class", vec![ty]));
        assert_eq!(object_of(Ty::Untyped), "Class");
        assert_eq!(object_of(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }), "Class");
        assert_eq!(object_of(Ty::Array { elem: std::sync::Arc::new(Ty::Str) }), "Class");
        assert_eq!(object_of(class("_RoundhouseEnvironment", vec![])), "Class");
        assert_eq!(object_of(Ty::Str), "singleton(String)");
        assert_eq!(object_of(class("Admin::Story", vec![])), "singleton(Admin::Story)");
        assert_eq!(object_of(class("Story", vec![])), "singleton(Story)");
    }

    #[test]
    fn a_record_key_that_is_no_identifier_is_a_quoted_symbol() {
        let fields = [("class", Ty::Str), ("ok?", Ty::Str), ("aria-sort", Ty::Str), ("é", Ty::Str)]
            .into_iter()
            .map(|(k, v)| (Symbol::from(k), v))
            .collect::<indexmap::IndexMap<_, _>>();
        assert_eq!(
            ty_to_rbs(&Ty::Record { row: crate::ty::Row { fields: fields.into(), rest: None } }),
            r#"{ class: String, ok?: String, :"aria-sort" => String, :"é" => String }"#,
        );
    }

    #[test]
    fn a_quoted_record_key_escapes_only_what_rbs_reads_back() {
        assert_eq!(record_key("a\01"), r#":"a\x001" =>"#);
        assert_eq!(record_key("a\u{303}o"), ":\"a\u{303}o\" =>");
        assert_eq!(record_key(r#"a"b\c"#), r#":"a\"b\\c" =>"#);
    }

    #[test]
    fn a_method_name_that_is_no_ascii_identifier_is_quoted() {
        for bare in ["save", "save!", "ok?", "name=", "_x", "[]=", "==", "!", "<=>", "Integer"] {
            assert_eq!(method_name(bare), bare);
        }
        for quoted in ["🦺", "é?", "aria-x"] {
            assert_eq!(method_name(quoted), format!("`{quoted}`"));
        }
    }

    #[test]
    fn a_positional_name_rbs_cannot_spell_is_left_out() {
        let param = |name: &str, kind| Param { name: Symbol::from(name), ty: Ty::Str.into(), kind };
        let params = [param("título", ParamKind::Required), param("ação", ParamKind::Optional), param("b", ParamKind::Rest)];
        assert_eq!(render_typed_params(&params, &[]), "String, ?String, *String b");
    }
}
