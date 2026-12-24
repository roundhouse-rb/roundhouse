//! `Box[Integer]` on a class that says `extend T::Generic` (or inherits from
//! one) is a sorbet generic application: sorbet-runtime's `T::Generic#[]`
//! ignores the type arguments and answers the class itself, so
//! `Box[Integer].new(1)` is `Box.new(1)`. The emitted tree carries no
//! sorbet-runtime, so the send would find no `[]` there, and analysis
//! reports it as a failed dispatch; each such send reads as its receiver
//! instead, and the type arguments go with the rest of the annotations.
//!
//! Conservative. The receiver must be a constant that names, by Ruby's
//! lexical lookup from the call site, exactly one class of the app (a
//! library class or a model): the calling class's own namespace and each
//! enclosing one, innermost first, then the calling class's superclasses,
//! then the top level; a rooted `::Name` reads the top level only. So a
//! subclass of `Base` reads the `Box` that `Base` nests, inside
//! `module Coll`, `Set[1]` is a generic `Coll::Set`, while at the top level
//! it is Ruby's own `Set` and stays as written, as does any name that
//! resolves to no app class. A top-level match that a possible ancestor of
//! the calling class (where a superclass name has two answers) could shadow
//! with a nested class of the same name stays as written too; only
//! ancestors that are app classes are seen, not those from gems or Rails.
//! A class opened more than once (in several files, or by a wrapper around
//! a nested class) is one class: it is generic if any opening says
//! `extend T::Generic`, and any opening's class-side `[]`, its own or an
//! ancestor's, keeps the send as written. A `[]` an `extend`ed module contributes is not seen.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{MethodDef, MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;

use super::lexical_const::{resolve, resolve_in};

pub(super) fn rewrite(app: &mut App) {
    let classes = Classes::of(app);
    if classes.generic.is_empty() {
        return;
    }
    for lc in app.library_classes.iter_mut() {
        let owner = lc.name.0.as_str().to_string();
        let site = Site { classes: &classes, owner: &owner };
        for m in lc.methods.iter_mut() {
            site.walk_method(m);
        }
        for (_, value) in lc.constants.iter_mut() {
            site.walk(value);
        }
        lc.class_ivar_initializers.iter_mut().for_each(|e| site.walk(e));
        lc.unknown_calls.iter_mut().for_each(|e| site.walk(e));
        // A conditional branch's methods are among `methods` above; its condition and statements are its own.
        for cond in lc.conditional_definitions.iter_mut() {
            walk_conditional(cond, &site);
        }
    }
    for model in app.models.iter_mut() {
        let owner = model.name.0.as_str().to_string();
        let site = Site { classes: &classes, owner: &owner };
        for item in model.body.iter_mut() {
            if let ModelBodyItem::Method { method, .. } = item {
                site.walk_method(method);
            }
        }
    }
}

/// What the rewrite knows of the app's classes, each name once however often it is opened.
struct Classes {
    /// Every library class, module and model, with what its openings say: (`extend T::Generic`, a class-side `[]`).
    facts: HashMap<String, (bool, bool)>,
    /// Each class's superclass, where the superclass name has one answer.
    parents: HashMap<String, String>,
    /// Each class's possible superclasses: the one it names, or both where the namespace and the top level could answer.
    maybe_parents: HashMap<String, Vec<String>>,
    /// The classes `extend T::Generic` makes generic, with their subclasses, minus any with a class-side `[]` in its ancestry.
    generic: HashSet<String>,
}

impl Classes {
    fn of(app: &App) -> Self {
        // Per name, over all openings: (says `extend T::Generic`, defines a class-side `[]`).
        let mut facts: HashMap<String, (bool, bool)> = HashMap::default();
        for lc in &app.library_classes {
            let entry = facts.entry(lc.name.0.as_str().to_string()).or_default();
            entry.0 |= lc.is_sorbet_generic;
            entry.1 |= lc.methods.iter().any(is_class_side_index);
        }
        for model in &app.models {
            let entry = facts.entry(model.name.0.as_str().to_string()).or_default();
            entry.1 |= model.body.iter().any(|item| matches!(item, ModelBodyItem::Method { method, .. } if is_class_side_index(method)));
        }
        let is_known = |n: &str| facts.contains_key(n);
        let mut parents = HashMap::default();
        let mut maybe_parents: HashMap<String, Vec<String>> = HashMap::default();
        for (name, written) in app.class_parents() {
            let Some(written) = written else { continue };
            // Ruby reads a superclass name from the namespace around the class. `class_parents` drops a
            // leading `::`, so a name the namespace and the top level could both answer is left unresolved,
            // and both stay possible superclasses for the shadow check.
            let enclosing = name.rsplit_once("::").map_or("", |(ns, _)| ns);
            let path: Vec<Symbol> = written.split("::").map(Symbol::from).collect();
            let lexical = resolve(&path, enclosing, is_known);
            let top = resolve(&path, "", is_known);
            if let Some(parent) = &lexical
                && top.as_ref().is_none_or(|t| t == parent)
            {
                parents.insert(name.to_string(), parent.clone());
            }
            let mut candidates: Vec<String> = lexical.into_iter().chain(top).collect();
            candidates.dedup();
            maybe_parents.insert(name.to_string(), candidates);
        }
        let generic = facts
            .keys()
            .filter(|name| {
                let mut at = name.as_str();
                for _ in 0..32 {
                    let (generic, index) = facts.get(at).copied().unwrap_or_default();
                    if index {
                        return false;
                    }
                    if generic {
                        return true;
                    }
                    match parents.get(at) {
                        Some(p) => at = p.as_str(),
                        None => return false,
                    }
                }
                false
            })
            .cloned()
            .collect();
        Classes { facts, parents, maybe_parents, generic }
    }

    fn is_known(&self, name: &str) -> bool {
        self.facts.contains_key(name)
    }

    /// The superclass chain of `name`, nearest first, as far as each step has one answer.
    fn ancestors(&self, name: &str) -> Vec<&str> {
        let mut chain = Vec::new();
        let mut at = name;
        while let Some(parent) = self.parents.get(at)
            && chain.len() < 32
        {
            chain.push(parent.as_str());
            at = parent.as_str();
        }
        chain
    }

    /// Every class that may be a superclass of `name`, up the whole chain.
    fn maybe_ancestors(&self, name: &str) -> HashSet<&str> {
        let mut seen: HashSet<&str> = HashSet::default();
        let mut todo: Vec<&str> = vec![name];
        while let Some(at) = todo.pop() {
            for parent in self.maybe_parents.get(at).into_iter().flatten() {
                if seen.insert(parent.as_str()) {
                    todo.push(parent.as_str());
                }
            }
        }
        seen
    }
}

fn is_class_side_index(m: &MethodDef) -> bool {
    m.name.as_str() == "[]" && matches!(m.receiver, MethodReceiver::Class)
}

fn walk_conditional(cond: &mut crate::dialect::ConditionalDefinitions, site: &Site) {
    for arm in cond.arms.iter_mut() {
        if let Some(c) = arm.condition.as_mut() {
            site.walk(c);
        }
        arm.statements.iter_mut().for_each(|e| site.walk(e));
        for nested in arm.nested.iter_mut() {
            walk_conditional(nested, site);
        }
    }
}

struct Site<'a> {
    classes: &'a Classes,
    /// The class or model whose body holds the sends, the scope constants are read from.
    owner: &'a str,
}

impl Site<'_> {
    /// The body and the parameter defaults (`def initialize(dep: Box[Integer].new)`).
    fn walk_method(&self, m: &mut MethodDef) {
        for p in m.params.iter_mut() {
            if let Some(d) = p.default.as_mut() {
                self.walk(d);
            }
        }
        self.walk(&mut m.body);
    }

    /// Inside-out, so `A[B[C]]` and `T.let(Box[X].new, …)` both read through.
    fn walk(&self, e: &mut Expr) {
        e.node.for_each_child_mut(&mut |c| self.walk(c));
        if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node
            && method.as_str() == "[]"
            && !args.is_empty()
            && let ExprNode::Const { path } = &*recv.node
            && self.is_generic(path)
        {
            *e = recv.clone();
        }
    }

    fn is_generic(&self, path: &[Symbol]) -> bool {
        let classes = self.classes;
        let Some(class) = resolve_in(path, self.owner, &classes.ancestors(self.owner), |n| classes.is_known(n)) else {
            return false;
        };
        // `resolve_in` tried the definite superclasses; one whose name has two answers could still shadow a top-level match.
        let written = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
        let top_level = class == written;
        if top_level && classes.maybe_ancestors(self.owner).iter().any(|a| classes.is_known(&format!("{a}::{class}"))) {
            return false;
        }
        classes.generic.contains(&class)
    }
}
