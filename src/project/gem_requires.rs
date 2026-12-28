//! An optional load in a source gem can still be a plain require after
//! ingest (#2136): a lock entry promises a version, not a file in the
//! Spinel tree. Decide after spin_shape, which adds packages of its own.
use crate::App;
use crate::emit::ruby::source_markers::MARKER_PREFIX;
use crate::ingest::absence_guards::{is_source_gem_path, source_gem_name};
use crate::ingest::prism_api::PrismLocation;
use ruby_prism::Visit;

/// Check before shaking: even a method absent from the final tree might
/// own the dispatch. Don't try to model Ruby lookup here.
pub(super) fn uses_builtin_require(app: &App) -> bool {
    !app.library_classes.iter().flat_map(|c| c.methods())
        .chain(app.models.iter().flat_map(|m| m.methods()))
        .chain(app.controllers.iter().flat_map(|c| c.class_methods()))
        .any(|m| m.name.as_str() == "require")
        && !app.controllers.iter().flat_map(|c| c.actions()).any(|a| a.name.as_str() == "require")
        && !app.initializer_defs.iter().any(|name| name.as_str() == "require")
}

pub(super) fn defer_missing(app: &App, files: &mut [(String, String)]) {
    let mut gems: crate::det::HashSet<String> = app.sources.iter().filter_map(|s| source_gem_name(&s.path)).collect();
    if gems.is_empty() { return }
    gems.extend(app.auto_source_gems.iter().cloned());
    // Includes path packages. An extension can produce dicer/native.rb
    // only when spin builds it, after we have written this tree.
    if let Some((_, manifest)) = files.iter().find(|(path, _)| path == "spin.toml") {
        let dependencies = manifest.lines().skip_while(|l| *l != "[dependencies]").skip(1);
        for line in dependencies.take_while(|l| !l.starts_with('[')) {
            if let Some((name, _)) = line.split_once(" = {") {
                gems.insert(name.trim().to_string());
            }
        }
    }
    // dry-core can supply dry/core, but does not own dry/inflector.
    let names: Vec<_> = gems.iter().map(|g| g.replace('_', "-")).collect();
    let paths: Vec<String> = files.iter().filter_map(|(p, _)| p.strip_suffix(".rb").map(|p| format!("/{p}"))).collect();
    let provided = crate::ingest::spinel_packages::provides_feature();
    let missing = |feature: &str| {
        let name = feature.replace(['/', '_'], "-");
        let under = |gem: &str| name == gem || name.strip_prefix(gem).is_some_and(|tail| tail.starts_with('-'));
        if crate::gems::is_framework_feature(feature) || provided(feature)
            || names.iter().any(|g| under(g) || g.strip_prefix("ruby-").is_some_and(under))
        {
            return false;
        }
        // -I root: x/y.rb or x/y/y.rb. Any directory may be a load root.
        let leaf = feature.rsplit('/').next().unwrap();
        let (file, nested) = (format!("/{feature}"), format!("/{feature}/{leaf}"));
        !paths.iter().any(|path| path.ends_with(&file) || path.ends_with(&nested))
    };
    for (path, source) in files {
        if !path.starts_with("app/") || !path.ends_with(".rb")
            || !source.contains(crate::ingest::source_gems::MOUNT) || !source.contains("require")
        {
            continue;
        }
        let parsed = ruby_prism::parse(source.as_bytes());
        if parsed.errors().next().is_some() { continue }
        let mut calls = Calls { source, missing: &missing, ranges: vec![] };
        calls.visit(&parsed.node());
        let ranges = calls.ranges;
        drop(parsed);
        for (start, end) in ranges.into_iter().rev() {
            // Let Spinel resolve the original literal (including later -I
            // roots). A lexical rescue admits it under --strict-require.
            // Re-raise the loader's own exception, including its path.
            let indent = source[..start].rsplit('\n').next().unwrap();
            if !indent.trim().is_empty() { continue }
            let wrapped = format!(
                "begin\n{indent}  {}\n{indent}rescue ::LoadError\n{indent}  ::Kernel.raise\n{indent}end",
                &source[start..end]
            );
            source.replace_range(start..end, &wrapped);
        }
    }
}

struct Calls<'a> {
    source: &'a str,
    missing: &'a dyn Fn(&str) -> bool,
    ranges: Vec<(usize, usize)>,
}

impl<'pr> Visit<'pr> for Calls<'_> {
    fn visit_def_node(&mut self, method: &ruby_prism::DefNode<'pr>) {
        // emit_method marks the def, not just the file: an app may reopen
        // the gem's class. With no marker of its own, leave a method alone.
        let before = &self.source[..method.location().start_offset()];
        let marker = before.trim_end().lines().next_back().and_then(|line| line.strip_prefix(MARKER_PREFIX));
        if !marker.is_some_and(is_source_gem_path) { return }
        // Direct statements only. Never descend into a begin (including
        // an implicit method rescue), a block, or any other expression.
        let Some(body) = method.body().and_then(|b| b.as_statements_node()) else { return };
        for stmt in body.body().iter() {
            let Some(call) = stmt.as_call_node() else { continue };
            if call.receiver().is_some() || call.block().is_some() || call.name().as_slice() != b"require" { continue }
            let Some(args) = call.arguments() else { continue };
            let mut args = args.arguments().iter();
            let Some(literal) = args.next().and_then(|arg| arg.as_string_node()) else { continue };
            if args.next().is_some() { continue }
            let Ok(path) = std::str::from_utf8(literal.unescaped()) else { continue };
            let feature = path.strip_suffix(".rb").unwrap_or(path);
            let simple = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
            if feature.split('/').all(simple) && (self.missing)(feature) {
                self.ranges.push((call.location().start_offset(), call.location().end_offset()));
            }
        }
    }
}
