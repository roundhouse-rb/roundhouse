//! Phlex components - classes that render through `Phlex::HTML` or
//! `Phlex::SVG`, directly or through an app base class.
//!
//! Phlex cannot be compiled from its source for an ahead-of-time
//! target: its element methods are defined while a class loads
//! (`register_element def div(...)`), and its compiler (refract)
//! rewrites `view_template` at run time. So `phlex` and `phlex-rails`
//! are modeled gems and never compiled with the app
//! (`ingest::auto_source_gems`), and a component is lowered here,
//! the way `representable.rs` expands a decorator.
//!
//! No lowering is supported yet, so every component is refused: strict
//! ingest fails at the first one, and survey mode records each and
//! keeps going. Until now a component either passed `check` without a
//! word (Phlex not in the lockfile, its superclass defined nowhere) or
//! drowned in errors from the gem's own source, none at the component.

use crate::det::HashSet;

use crate::ident::{ClassId, Symbol};
use crate::span::SourceFile;

use super::IngestError;

/// The Phlex classes a component renders through.
const ROOTS: &[&str] = &["Phlex::HTML", "Phlex::SVG", "Phlex::SGML", "Phlex::CSV"];

/// The app's classes, a test file's own included: those join
/// `library_classes` only later, for analysis.
fn classes(app: &crate::App) -> impl Iterator<Item = &crate::dialect::LibraryClass> {
    app.library_classes.iter().chain(app.test_modules.iter().flat_map(|tm| tm.inner_classes.iter()))
}

/// A class's superclass as Ruby finds it: the written name looked up from
/// the class's namespace outward (`Base` in `Views::Card` is `Views::Base`
/// when that is declared), the first that names a declared class or a
/// Phlex root. A library class's parent is resolved by now
/// (`written_names`), a test file's class's is still as written.
fn resolved_parent(class: &crate::dialect::LibraryClass, declared: &HashSet<&str>, resolved: bool) -> Option<String> {
    let written = class.parent.as_ref()?.0.as_str();
    if let Some(absolute) = written.strip_prefix("::") {
        return Some(absolute.to_string());
    }
    // Not looked up again: `written_names` already resolved it, and `Ns::Card < ::A::B` would turn into `Ns::A::B`.
    if resolved {
        return Some(written.to_string());
    }
    let mut namespace: Vec<&str> = class.name.0.as_str().split("::").collect();
    namespace.pop();
    while !namespace.is_empty() {
        let candidate = format!("{}::{written}", namespace.join("::"));
        if declared.contains(candidate.as_str()) || ROOTS.contains(&candidate.as_str()) {
            return Some(candidate);
        }
        namespace.pop();
    }
    Some(written.to_string())
}

/// Every app class that renders through a Phlex root, an app base class
/// in between included.
pub(crate) fn components(app: &crate::App) -> HashSet<ClassId> {
    let declared: HashSet<&str> = classes(app).map(|c| c.name.0.as_str()).collect();
    let mut found: HashSet<ClassId> = HashSet::default();
    loop {
        let before = found.len();
        let library = app.library_classes.iter().map(|c| (c, true));
        let tests = app.test_modules.iter().flat_map(|tm| tm.inner_classes.iter()).map(|c| (c, false));
        for (class, resolved) in library.chain(tests) {
            let Some(parent) = resolved_parent(class, &declared, resolved) else { continue };
            if ROOTS.contains(&parent.as_str()) || found.contains(&ClassId(Symbol::from(parent.as_str()))) {
                found.insert(class.name.clone());
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

pub(super) fn refuse_components(app: &mut crate::App, sources: &[SourceFile]) -> super::IngestResult<()> {
    let selected = components(app);
    if selected.is_empty() {
        return Ok(());
    }
    // Each component at the opening that names its superclass: a reopening
    // in another file (`class Card` with no `<`) is an entry of its own.
    let mut refused: Vec<(ClassId, IngestError)> = classes(app)
        .filter(|c| selected.contains(&c.name))
        .filter_map(|c| Some((c, c.parent.as_ref()?.0.as_str())))
        .map(|(c, parent)| {
            let message = format!(
                "Phlex component: `{}` renders through `{parent}`, and Phlex components are not lowered yet",
                c.name.0
            );
            let source = sources.iter().find(|s| super::sources::file_id(&s.path) == c.parent_span.file);
            let error = match source {
                Some(source) => {
                    let (line, column) = source.line_col(c.parent_span.start);
                    IngestError::Unsupported { file: source.path.clone(), message: format!("{line}:{column}: {message}") }
                }
                None => IngestError::Unsupported { file: "<phlex>".into(), message },
            };
            (c.name.clone(), error)
        })
        .collect();
    refused.sort_by(|a, b| a.0 .0.as_str().cmp(b.0 .0.as_str()));
    refused.dedup_by(|a, b| a.0 == b.0);
    // Strict ingest stops at the first refusal; survey mode records each
    // and leaves the class as it was, so the rest of the app is analyzed.
    if !super::survey::is_active() {
        return Err(refused.swap_remove(0).1);
    }
    for (_, error) in &refused {
        super::survey::record(error);
    }
    Ok(())
}
