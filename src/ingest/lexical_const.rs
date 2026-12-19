//! Ruby's lexical constant lookup, as ingest passes approximate it: a
//! constant written inside `scope` names the first known class among
//! `scope::Name`, each enclosing namespace's `::Name`, and the top-level
//! `Name`. A rooted `::A::B` (an empty first segment) skips straight to
//! the top level. The scope is the name of the class or module whose body
//! holds the reference; the nesting a compact `class A::B` header leaves
//! out is not modeled, and neither is the ancestor step Ruby takes before
//! the top level. A path of several segments is tried whole at each level,
//! so `B::C` inside `A` falls through to a top-level `B::C` even where Ruby
//! would stop at an `A::B` that lacks `C`.

use crate::ident::Symbol;

/// The known class `path`, written inside `scope` (`""` for the top level), names.
pub(super) fn resolve(path: &[Symbol], scope: &str, known: impl Fn(&str) -> bool) -> Option<String> {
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
    }
    known(&written).then_some(written)
}

#[cfg(test)]
mod tests {
    use super::resolve;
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
}
