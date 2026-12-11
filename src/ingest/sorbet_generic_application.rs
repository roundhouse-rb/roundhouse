//! `Box[Integer]` on a class that says `extend T::Generic` (or inherits from
//! one) is a sorbet generic application: sorbet-runtime's `T::Generic#[]`
//! ignores the type arguments and answers the class itself, so
//! `Box[Integer].new(1)` is `Box.new(1)`. The emitted tree carries no
//! sorbet-runtime, so the send would find no `[]` there, and analysis
//! reports it as a failed dispatch; each such send reads as its receiver
//! instead, and the type arguments go with the rest of the annotations.
//!
//! Conservative: only a constant receiver that names exactly one class of
//! the app, a generic one, whose ancestry defines no class-side `[]` of
//! its own. `Hash[…]`, `Set[…]`, a class's own `self.[]`, and a name that
//! two classes could spell all stay as written.

use crate::app::App;
use crate::dialect::{MethodDef, MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode};

pub(super) fn rewrite(app: &mut App) {
    let generic = generic_classes(app);
    if generic.is_empty() {
        return;
    }
    // Every class a constant could name, models too, so a model that shares a trailing name makes the match ambiguous.
    let names: Vec<String> = app
        .library_classes
        .iter()
        .map(|lc| lc.name.0.as_str().to_string())
        .chain(app.models.iter().map(|m| m.name.0.as_str().to_string()))
        .collect();
    let site = Site { names: &names, generic: &generic };
    for lc in app.library_classes.iter_mut() {
        for m in lc.methods.iter_mut() {
            site.walk(&mut m.body);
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
        for item in model.body.iter_mut() {
            if let ModelBodyItem::Method { method, .. } = item {
                site.walk(&mut method.body);
            }
        }
    }
}

/// The classes `extend T::Generic` makes generic, with their subclasses, minus any with a class-side `[]` in its ancestry.
fn generic_classes(app: &App) -> Vec<String> {
    let known: crate::det::HashMap<&str, &crate::dialect::LibraryClass> =
        app.library_classes.iter().map(|lc| (lc.name.0.as_str(), lc)).collect();
    // Ruby reads a superclass name from the class's namespace outward.
    let parent_of = |name: &str| -> Option<String> {
        let lc = known.get(name)?;
        let written = lc.parent.as_ref()?.0.as_str();
        if let Some(rooted) = written.strip_prefix("::") {
            return Some(rooted.to_string());
        }
        let mut ns: Vec<&str> = name.split("::").collect();
        ns.pop();
        while !ns.is_empty() {
            let candidate = format!("{}::{written}", ns.join("::"));
            if known.contains_key(candidate.as_str()) {
                return Some(candidate);
            }
            ns.pop();
        }
        Some(written.to_string())
    };
    let defines_index = |lc: &crate::dialect::LibraryClass| lc.methods.iter().any(is_class_side_index);
    let mut out: Vec<String> = app
        .library_classes
        .iter()
        .filter(|lc| {
            let mut at = lc.name.0.as_str().to_string();
            for _ in 0..32 {
                let Some(class) = known.get(at.as_str()) else { return false };
                if defines_index(class) {
                    return false;
                }
                if class.is_sorbet_generic {
                    return true;
                }
                match parent_of(&at) {
                    Some(p) => at = p,
                    None => return false,
                }
            }
            false
        })
        .map(|lc| lc.name.0.as_str().to_string())
        .collect();
    out.sort();
    out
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
    names: &'a [String],
    generic: &'a [String],
}

impl Site<'_> {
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

    fn is_generic(&self, path: &[crate::ident::Symbol]) -> bool {
        let segments: Vec<&str> = path.iter().map(|s| s.as_str()).skip_while(|s| s.is_empty()).collect();
        if segments.is_empty() {
            return false;
        }
        let joined = segments.join("::");
        let suffix = format!("::{joined}");
        let mut matches = self.names.iter().filter(|n| **n == joined || n.ends_with(&suffix));
        match (matches.next(), matches.next()) {
            (Some(only), None) => self.generic.binary_search(only).is_ok(),
            _ => false,
        }
    }
}
