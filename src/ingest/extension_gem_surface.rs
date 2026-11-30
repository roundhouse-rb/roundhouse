//! The surface of a gem with a C extension (`App::extension_gems`), as a gem boundary: the classes, modules,
//! methods and constants its `lib/` Ruby declares, read as an RBI is ([`super::rbi::read_rbi`]: a method without a
//! `sig` is untyped), and the ones its C defines through `rb_define_*`, read from the calls. The gem is carried
//! unchanged for Spinel and loaded as installed by CRuby, so nothing here is compiled; it is what the analyzer knows
//! of the gem instead of nothing.

use crate::det::HashMap;
use std::path::Path;

use crate::gem_boundary::GemBoundary;
use crate::vfs::Vfs;

/// Not an unbounded walk: a gem's `lib/` and `ext/` are small, and a symlink loop would not end.
const LIMIT: usize = 512;

pub(super) fn read<V: Vfs + ?Sized>(vfs: &V, installed: &Path, gem: &str, out: &mut GemBoundary) {
    let mut c_sources = String::new();
    for (_, text) in files(vfs, &installed.join("lib"), "rb") {
        super::rbi::read_rbi(text.as_bytes(), gem, out);
    }
    for (_, text) in files(vfs, &installed.join("ext"), "c") {
        c_sources.push_str(&text);
        c_sources.push('\n');
    }
    super::rbi::read_rbi(c_surface(&c_sources).as_bytes(), gem, out);
    let mut owned = std::collections::BTreeSet::new();
    for (id, class) in out.classes.iter_mut().filter(|(_, c)| c.gem == gem) {
        // Not an enumerated surface: what C defines is read from its calls, and a lookup that misses is unknown.
        class.dynamic = true;
        owned.insert(id.0.as_str().to_string());
    }
    out.namespaces.entry(gem.to_string()).or_default().extend(owned);
}

fn files<V: Vfs + ?Sized>(vfs: &V, root: &Path, extension: &str) -> Vec<(std::path::PathBuf, String)> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    let mut walked = 0;
    while let Some(dir) = dirs.pop() {
        walked += 1;
        if walked > LIMIT {
            break;
        }
        let Ok(mut entries) = vfs.read_dir(&dir) else { continue };
        entries.sort();
        for entry in entries {
            if vfs.is_symlink(&entry) {
                continue;
            }
            if vfs.is_dir(&entry) {
                dirs.push(entry);
            } else if entry.extension().is_some_and(|e| e == extension)
                && let Ok(text) = vfs.read_to_string(&entry)
            {
                out.push((entry, text));
            }
        }
    }
    out
}

/// The classes, modules, methods and constants `rb_define_*` calls define, written as an RBI. A receiver is the
/// variable a `rb_define_class`/`rb_define_module` call was assigned to, or `rb_cObject`/`rb_mKernel`; a call on a
/// receiver the scan cannot name is left out.
fn c_surface(c: &str) -> String {
    // Not one map: a variable a later call reassigns (`m = rb_define_module("A"); m = rb_define_module("B")`) still declared the first.
    let mut names: HashMap<String, (String, bool)> = HashMap::default();
    let mut declared: Vec<(String, bool)> = Vec::new();
    names.insert("rb_cObject".into(), (String::new(), false));
    let mut methods: Vec<(String, String, bool)> = Vec::new();
    let mut constants: Vec<(String, String)> = Vec::new();
    for call in calls(c) {
        let (assigned, function, args) = call;
        let arg = |i: usize| args.get(i).map(|a| a.trim()).unwrap_or("");
        let owner = |name: &str| names.get(name).map(|(path, _)| path.clone());
        let quoted = |s: &str| s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).map(str::to_string);
        match function.as_str() {
            "rb_define_module" | "rb_define_class" => {
                if let Some(name) = quoted(arg(0)) {
                    declared.push((name.clone(), function == "rb_define_module"));
                    if let Some(var) = assigned {
                        names.insert(var, (name, function == "rb_define_module"));
                    }
                }
            }
            "rb_define_module_under" | "rb_define_class_under" => {
                if let (Some(outer), Some(name)) = (owner(arg(0)), quoted(arg(1))) {
                    let path = if outer.is_empty() { name } else { format!("{outer}::{name}") };
                    declared.push((path.clone(), function == "rb_define_module_under"));
                    if let Some(var) = assigned {
                        names.insert(var, (path, function == "rb_define_module_under"));
                    }
                }
            }
            "rb_define_method" | "rb_define_private_method" | "rb_define_protected_method" => {
                if let (Some(owner), Some(name)) = (owner(arg(0)), quoted(arg(1))) {
                    methods.push((owner, name, false));
                }
            }
            "rb_define_singleton_method" => {
                if let (Some(owner), Some(name)) = (owner(arg(0)), quoted(arg(1))) {
                    methods.push((owner, name, true));
                }
            }
            "rb_define_module_function" => {
                if let (Some(owner), Some(name)) = (owner(arg(0)), quoted(arg(1))) {
                    methods.push((owner.clone(), name.clone(), true));
                    methods.push((owner, name, false));
                }
            }
            "rb_define_const" => {
                if let (Some(owner), Some(name)) = (owner(arg(0)), quoted(arg(1))) {
                    constants.push((owner, name));
                }
            }
            _ => {}
        }
    }
    let mut rbi = String::new();
    declared.sort();
    declared.dedup();
    methods.sort();
    methods.dedup();
    for (path, is_module) in &declared {
        let is_module = *is_module;
        rbi.push_str(&format!("{} {path}\n", if is_module { "module" } else { "class" }));
        for (_, name, singleton) in methods.iter().filter(|(owner, _, _)| owner == path) {
            if ruby_method_name(name) {
                rbi.push_str(&format!("  def {}{name}(*args, **kwargs, &blk); end\n", if *singleton { "self." } else { "" }));
            }
        }
        for (_, name) in constants.iter().filter(|(owner, _)| owner == path) {
            if name.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                rbi.push_str(&format!("  {name} = T.let(T.unsafe(nil), T.untyped)\n"));
            }
        }
        rbi.push_str("end\n");
    }
    rbi
}

fn ruby_method_name(name: &str) -> bool {
    let stem = name.strip_suffix(['?', '!', '=']).unwrap_or(name);
    !stem.is_empty() && stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !stem.starts_with(|c: char| c.is_ascii_digit())
}

/// Each `[<var> =] rb_define_…(args)` call in `c`, with the variable it is assigned to and its top-level arguments.
fn calls(c: &str) -> Vec<(Option<String>, String, Vec<String>)> {
    let mut out = Vec::new();
    let bytes = c.as_bytes();
    let mut at = 0;
    while let Some(found) = c[at..].find("rb_define_") {
        let start = at + found;
        at = start + 1;
        if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            continue;
        }
        let name_end = start + c[start..].find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')).unwrap_or(c.len() - start);
        let function = c[start..name_end].to_string();
        let Some(open) = c[name_end..].find(|ch: char| !ch.is_whitespace()).filter(|i| bytes[name_end + i] == b'(') else { continue };
        let mut depth = 0;
        let mut args = vec![String::new()];
        let mut in_string = false;
        let mut end = None;
        let mut chars = c[name_end + open..].char_indices();
        while let Some((i, ch)) = chars.next() {
            if in_string {
                args.last_mut().unwrap().push(ch);
                if ch == '\\' {
                    if let Some((_, escaped)) = chars.next() {
                        args.last_mut().unwrap().push(escaped);
                    }
                } else if ch == '"' {
                    in_string = false;
                }
                continue;
            }
            match ch {
                '(' => {
                    depth += 1;
                    if depth > 1 {
                        args.last_mut().unwrap().push(ch);
                    }
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(name_end + open + i);
                        break;
                    }
                    args.last_mut().unwrap().push(ch);
                }
                ',' if depth == 1 => args.push(String::new()),
                '"' => {
                    in_string = true;
                    args.last_mut().unwrap().push(ch);
                }
                _ => args.last_mut().unwrap().push(ch),
            }
        }
        let Some(end) = end else { continue };
        at = end;
        let before = c[..start].trim_end();
        let assigned = before.strip_suffix('=').filter(|b| !b.ends_with(['=', '!', '<', '>'])).and_then(|b| {
            let b = b.trim_end();
            let var_start = b.rfind(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')).map_or(0, |i| i + 1);
            let var = &b[var_start..];
            (!var.is_empty()).then(|| var.to_string())
        });
        out.push((assigned, function, args));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_defines_read_as_an_rbi() {
        let rbi = c_surface(
            r#"static VALUE cKey;
void Init_x(void) {
  VALUE mod = rb_define_module("Dicer");
  VALUE native = rb_define_module_under(mod, "Native");
  cKey = rb_define_class_under(mod, "Key", rb_cObject);
  rb_define_module_function(native, "twice", twice, 1);
  rb_define_method(cKey, "sign", sign, -1);
  rb_define_singleton_method(cKey, "generate", gen, 0);
  rb_define_const(mod, "SIZE", INT2FIX(32));
  rb_define_method(unknown, "lost", lost, 0);
}"#,
        );
        assert!(rbi.contains("module Dicer\n  SIZE = "), "{rbi}");
        let native = rbi.split("module Dicer::Native\n").nth(1).and_then(|rest| rest.split("\nend\n").next()).unwrap_or_default();
        assert!(native.contains("  def self.twice(") && native.contains("  def twice("), "{rbi}");
        let key = rbi.split("class Dicer::Key\n").nth(1).and_then(|rest| rest.split("\nend\n").next()).unwrap_or_default();
        assert!(key.contains("  def sign(") && key.contains("  def self.generate("), "{rbi}");
        assert!(rbi.contains("def self.generate("), "{rbi}");
        assert!(!rbi.contains("lost"), "{rbi}");
    }

    #[test]
    fn a_reassigned_variable_keeps_what_it_declared_first() {
        let rbi = c_surface(
            r#"VALUE m = rb_define_module("Dicer");
rb_define_module_function(m, "roll", roll, 0);
m = rb_define_module("DicerExtras");
rb_define_module_function(m, "spare", spare, 0);"#,
        );
        assert!(rbi.split("module Dicer\n").nth(1).is_some_and(|rest| rest.split("\nend\n").next().unwrap_or_default().contains("def self.roll(")), "{rbi}");
        assert!(rbi.split("module DicerExtras\n").nth(1).is_some_and(|rest| rest.split("\nend\n").next().unwrap_or_default().contains("def self.spare(")), "{rbi}");
    }
}
