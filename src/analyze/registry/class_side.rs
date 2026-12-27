//! Which app library classes have a class side the registry holds whole
//! (`ClassInfo::class_side_closed`), so that a class-side call none of
//! their tables answers is reported instead of passing as unknown.
//!
//! Library-class bodies are outside `diagnose`'s walk: a miss there is
//! silent by policy, because a gem's DSL kept verbatim in the class body
//! can define anything. A class with no such call, no mixin or ancestor
//! from outside the app and no singleton metaprogramming cannot gain a
//! class method the analyzer does not see. There Ruby raises
//! NoMethodError for `Klass.missing`, and the emitted program does too.

use crate::det::{HashMap, HashSet};

use crate::analyze::ClassInfo;
use crate::dialect::LibraryClass;
use crate::expr::{Expr, ExprNode};
use crate::ident::ClassId;
use crate::App;

/// Calls that add singleton methods out of the analyzer's sight, or hand
/// a block a different `self`.
const SINGLETON_METAPROGRAMMING: &[&str] = &[
    "define_singleton_method",
    "singleton_class",
    "class_eval",
    "class_exec",
    "module_eval",
    "module_exec",
    "instance_eval",
    "instance_exec",
    "extend",
    "method_missing",
    "respond_to_missing?",
    "send",
    "public_send",
    "__send__",
];

/// Mark every closed class. `catalog` is the registry's keys before the
/// app's library classes joined it: an app file reopening a framework or
/// stdlib class is never closed.
pub(in crate::analyze) fn mark(
    classes: &mut HashMap<ClassId, ClassInfo>,
    app: &App,
    catalog: &HashSet<ClassId>,
) {
    let mut declarations: HashMap<&ClassId, Vec<&LibraryClass>> = HashMap::default();
    for lc in &app.library_classes {
        declarations.entry(&lc.name).or_default().push(lc);
    }
    let census = app.gem_lock.as_ref().map(crate::gems::GemCensus::of);
    let own_surface_closed = |id: &ClassId| -> bool {
        let Some(decls) = declarations.get(id) else { return false };
        !catalog.contains(id)
            && !crate::gem_boundary::RUBY_CORE.contains(&id.0.as_str())
            && census.as_ref().is_none_or(|c| crate::gems::gem_defining_constant(c, id.0.as_str()).is_none())
            && classes.get(id).is_some_and(|c| !c.open && !c.gem_boundary)
            && decls.iter().all(|lc| declaration_closed(lc, &declarations))
    };
    // Boot and file-level code can define on a class from outside its body (`Box.define_singleton_method(:x=) { }`).
    let mut touched: HashSet<String> = HashSet::default();
    for stmt in &app.boot_program {
        metaprogrammed_constants(stmt, &mut touched);
    }
    for program in &app.file_programs {
        program_items_touch(&program.items, &mut touched);
    }
    // An initializer statement the ingest does not carry is in neither, so config/ is read as text too.
    // Whitespace dropped: Ruby takes `Box .define_singleton_method` and a call continued on the next line alike.
    // Scan each config text once per metaprogramming method and index the prefix before `.{m}` by its last byte,
    // so checking `text.contains("{short}.{m}")` across thousands of classes is O(config_bytes + hits) instead of
    // O(classes * methods * config_bytes).
    let config_texts: Vec<String> = app
        .sources
        .iter()
        .filter(|f| f.path.contains("config/"))
        .map(|f| f.text.replace("\\\n", "").split_whitespace().collect::<String>())
        .collect();
    let mut config_prefixes_by_last_byte: HashMap<u8, Vec<(usize, usize)>> = HashMap::default();
    let mut any_config_method_hit = false;
    for m in SINGLETON_METAPROGRAMMING {
        let dot_m = format!(".{m}");
        for (ti, text) in config_texts.iter().enumerate() {
            for (pos, _) in text.match_indices(&dot_m) {
                any_config_method_hit = true;
                if pos > 0 {
                    config_prefixes_by_last_byte
                        .entry(text.as_bytes()[pos - 1])
                        .or_default()
                        .push((ti, pos));
                }
            }
        }
    }
    let in_touched = |name: &str| -> bool {
        if touched.is_empty() {
            return false;
        }
        let mut tail = name;
        loop {
            if touched.contains(tail) {
                return true;
            }
            let Some((_, rest)) = tail.split_once("::") else {
                return false;
            };
            tail = rest;
        }
    };
    let touched_from_outside = |id: &ClassId| -> bool {
        let name = id.0.as_str();
        if in_touched(name) {
            return true;
        }
        let short = name.rsplit("::").next().unwrap_or(name);
        if short.is_empty() {
            return any_config_method_hit;
        }
        let last = short.as_bytes()[short.len() - 1];
        config_prefixes_by_last_byte
            .get(&last)
            .is_some_and(|hits| hits.iter().any(|&(ti, pos)| config_texts[ti][..pos].ends_with(short)))
    };
    let mut class_surface_ok: HashMap<&ClassId, bool> = HashMap::default();
    let mut closed: HashSet<ClassId> = HashSet::default();
    for id in declarations.keys() {
        // The class and every superclass up to Object.
        let mut current = Some(*id);
        let mut ok = true;
        for _ in 0..32 {
            let Some(cid) = current else { break };
            let surface_ok = *class_surface_ok
                .entry(cid)
                .or_insert_with(|| own_surface_closed(cid) && !touched_from_outside(cid));
            if !surface_ok {
                ok = false;
                break;
            }
            let parents: HashSet<Option<&ClassId>> =
                declarations[cid].iter().map(|lc| lc.parent.as_ref()).collect();
            current = match parents.into_iter().collect::<Vec<_>>().as_slice() {
                [parent] => *parent,
                _ => {
                    ok = false;
                    break;
                }
            };
        }
        if ok && current.is_none() {
            closed.insert((*id).clone());
        }
    }
    for id in closed {
        if let Some(info) = classes.get_mut(&id) {
            info.class_side_closed = true;
        }
    }
}

/// One declaration: no verbatim class-body call, no template origin, only
/// app modules mixed in (themselves free of class-body calls), and no
/// constant value, class-ivar write or method body reaching for singleton
/// metaprogramming.
fn declaration_closed(lc: &LibraryClass, declarations: &HashMap<&ClassId, Vec<&LibraryClass>>) -> bool {
    let module_ok = |id: &ClassId| {
        declarations.get(id).is_some_and(|decls| {
            decls.iter().all(|m| m.is_module && !m.has_calls() && m.origin.is_none() && methods_closed(m))
        })
    };
    // Constant values and `@ivar` writes run in the class body too, outside `LibraryClass::calls`.
    !lc.has_calls()
        && lc.origin.is_none()
        && lc.constants.iter().all(|(_, value)| !reaches_metaprogramming(value))
        && lc.ran.variables().all(|value| !reaches_metaprogramming(value))
        && lc.includes.iter().all(module_ok)
        && methods_closed(lc)
}

fn methods_closed(lc: &LibraryClass) -> bool {
    lc.methods.iter().all(|m| {
        !SINGLETON_METAPROGRAMMING.contains(&m.name.as_str())
            && !reaches_metaprogramming(&m.body)
            && m.params.iter().all(|p| p.default.as_ref().is_none_or(|d| !reaches_metaprogramming(d)))
    })
}

fn reaches_metaprogramming(expr: &Expr) -> bool {
    if let ExprNode::Send { method, .. } = &*expr.node {
        if SINGLETON_METAPROGRAMMING.contains(&method.as_str()) {
            return true;
        }
    }
    let mut found = false;
    expr.node.for_each_child(&mut |child| found = found || reaches_metaprogramming(child));
    found
}

/// The constants a statement reaches for singleton metaprogramming on (`Box.define_singleton_method`, `Box.singleton_class.class_eval`).
fn metaprogrammed_constants(expr: &Expr, out: &mut HashSet<String>) {
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*expr.node {
        if SINGLETON_METAPROGRAMMING.contains(&method.as_str()) {
            let mut r = recv;
            while let ExprNode::Send { recv: Some(inner), .. } = &*r.node {
                r = inner;
            }
            if let ExprNode::Const { path } = &*r.node {
                out.insert(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"));
            }
        }
    }
    expr.node.for_each_child(&mut |child| metaprogrammed_constants(child, out));
}

/// A file program's statements, a file-level `if`/`unless`'s condition and both its branches included.
fn program_items_touch(items: &[crate::app::ProgramItem], out: &mut HashSet<String>) {
    for item in items {
        match item {
            crate::app::ProgramItem::Statement(e) => metaprogrammed_constants(e, out),
            crate::app::ProgramItem::Branch { condition, then_items, else_items, .. } => {
                metaprogrammed_constants(condition, out);
                program_items_touch(then_items, out);
                program_items_touch(else_items, out);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Symbol;

    #[test]
    fn indexed_config_scan_and_touched_lookup_match_direct_checks() {
        let mut app = App::new();
        app.library_classes = crate::ingest::ingest_library_classes(
            b"\
class Clean
  def self.ok; 1; end
end
class ConfigTouched
  def self.ok; 1; end
end
module Outer
  class SuffixTouched
    def self.ok; 1; end
  end
  class BootTouched
    def self.ok; 1; end
  end
  class ChildOfConfig < ConfigTouched
    def self.ok; 1; end
  end
end
",
            "app/lib/sample.rb",
        )
        .unwrap();
        app.sources.push(crate::span::SourceFile {
            path: "config/initializers/metaprog.rb".to_string(),
            text: "ConfigTouched .define_singleton_method(:x) {}\nFooSuffixTouched\\\n.extend(Bar)\n".to_string(),
        });
        let parsed = ruby_prism::parse(b"BootTouched.singleton_class.class_eval {}");
        let stmts = parsed.node().as_program_node().unwrap().statements().as_node();
        app.boot_program
            .push(crate::ingest::ingest_expr(&stmts, "boot.rb").unwrap());
        let mut classes: HashMap<ClassId, ClassInfo> = app
            .library_classes
            .iter()
            .map(|lc| (lc.name.clone(), ClassInfo::default()))
            .collect();
        let catalog = HashSet::default();
        mark(&mut classes, &app, &catalog);

        assert!(classes[&ClassId(Symbol::from("Clean"))].class_side_closed);
        assert!(!classes[&ClassId(Symbol::from("ConfigTouched"))].class_side_closed);
        assert!(!classes[&ClassId(Symbol::from("Outer::SuffixTouched"))].class_side_closed);
        assert!(!classes[&ClassId(Symbol::from("Outer::BootTouched"))].class_side_closed);
        assert!(!classes[&ClassId(Symbol::from("Outer::ChildOfConfig"))].class_side_closed);
    }
}
