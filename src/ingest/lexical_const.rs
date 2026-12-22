//! Ruby's lexical constant lookup, as ingest passes approximate it: a
//! constant written inside `scope` names the first known class among
//! `scope::Name`, each enclosing namespace's `::Name`, and the top-level
//! `Name`. A rooted `::A::B` (an empty first segment) skips straight to
//! the top level. The scope is the name of the class or module whose body
//! holds the reference; the nesting a compact `class A::B` header leaves
//! out is not modeled. [`resolve_in`] adds the ancestor step Ruby takes
//! before the top level: each given ancestor's `::Name`, nearest first.
//! A path of several segments is tried whole at each level,
//! so `B::C` inside `A` falls through to a top-level `B::C` even where Ruby
//! would stop at an `A::B` that lacks `C`.

use crate::ident::Symbol;

/// The known class `path`, written inside `scope` (`""` for the top level), names.
pub(super) fn resolve(path: &[Symbol], scope: &str, known: impl Fn(&str) -> bool) -> Option<String> {
    resolve_in(path, scope, &[], known)
}

/// [`resolve`], with the `ancestors` of the scope's class (nearest first) tried before the top level.
pub(super) fn resolve_in(path: &[Symbol], scope: &str, ancestors: &[&str], known: impl Fn(&str) -> bool) -> Option<String> {
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    if written.is_empty() {
        return None;
    }
    if !rooted {
        let mut segments: Vec<&str> = scope.split("::").filter(|s| !s.is_empty()).collect();
        while !segments.is_empty() {
            let candidate = format!("{}::{written}", segments.join("::"));
            if known(&candidate) {
                return Some(candidate);
            }
            segments.pop();
        }
        if let Some(found) = ancestors.iter().map(|a| format!("{a}::{written}")).find(|c| known(c)) {
            return Some(found);
        }
    }
    known(&written).then_some(written)
}

#[cfg(test)]
mod tests {
    use super::{resolve, resolve_in};
    use crate::ident::Symbol;

    fn path(s: &str) -> Vec<Symbol> {
        s.split("::").map(Symbol::from).collect()
    }

    fn known(names: &'static [&'static str]) -> impl Fn(&str) -> bool {
        move |n| names.contains(&n)
    }

    #[test]
    fn the_innermost_scope_wins_and_the_top_level_comes_last() {
        let classes = known(&["Holder", "A::Holder", "A::B::Holder", "A::Use::Holder"]);
        assert_eq!(resolve(&path("Holder"), "A::Use", &classes).as_deref(), Some("A::Use::Holder"));
        assert_eq!(resolve(&path("Holder"), "A::Other", &classes).as_deref(), Some("A::Holder"));
        assert_eq!(resolve(&path("Holder"), "C", &classes).as_deref(), Some("Holder"));
        assert_eq!(resolve(&path("Holder"), "", &classes).as_deref(), Some("Holder"));
        assert_eq!(resolve(&path("B::Holder"), "A::Use", &classes).as_deref(), Some("A::B::Holder"));
    }

    #[test]
    fn a_rooted_path_reads_the_top_level_only() {
        let classes = known(&["A::Holder"]);
        assert_eq!(resolve(&path("::Holder"), "A::Use", &classes), None);
        assert_eq!(resolve(&path("::A::Holder"), "B", &classes).as_deref(), Some("A::Holder"));
        assert_eq!(resolve(&path("Missing"), "A::Use", &classes), None);
    }

    #[test]
    fn the_ancestors_come_after_the_namespaces_and_before_the_top_level() {
        let classes = known(&["Box", "Base::Box", "Mid::Box", "Base::Outcome::Holder", "A::Shadow", "Base::Shadow"]);
        let ancestors = ["Mid", "Base"];
        assert_eq!(resolve_in(&path("Box"), "A::Use", &ancestors, &classes).as_deref(), Some("Mid::Box"));
        assert_eq!(resolve_in(&path("Box"), "A::Use", &ancestors[1..], &classes).as_deref(), Some("Base::Box"));
        assert_eq!(resolve_in(&path("Outcome::Holder"), "A::Use", &ancestors, &classes).as_deref(), Some("Base::Outcome::Holder"));
        assert_eq!(resolve_in(&path("Shadow"), "A::Use", &ancestors, &classes).as_deref(), Some("A::Shadow"));
        assert_eq!(resolve_in(&path("::Box"), "A::Use", &ancestors, &classes).as_deref(), Some("Box"));
        assert_eq!(resolve_in(&path("Box"), "A::Use", &[], &classes).as_deref(), Some("Box"));
    }
}
