//! Text-level tree shake for the ruby-family emit trees (spinel /
//! ruby / jruby).
//!
//! The other targets shake in IR: `runtime_loader` parses the runtime
//! into `LibraryClass`es and `treeshake::filter_runtime_class` drops
//! unreachable methods before emit. The ruby-family trees instead ship
//! `runtime/ruby/*.rb` verbatim (plus `.rbs` sidecars), so this module
//! shakes the finished file set as TEXT: a `def` is dropped only when
//! its method name appears nowhere else in the whole tree — not in any
//! app file, runtime file, scaffold file, test, or comment.
//!
//! Name-level is deliberately the same precision the IR shake measured
//! it needs: on both fixtures the class-precise pass kept ~nothing that
//! name-level would drop (the `name_reachable` fallback rescued 3
//! methods on the blog, 0 on lobsters). Text-level trades those few
//! for uniformity: one mechanism covers the verbatim runtime, the
//! synthesized model surface, and the `.rbs` sidecars, with no IR
//! plumbing through the emitters. Anything textual counts as usage —
//! a send, a symbol, a `send("...")` string, a comment — so the pass
//! only ever keeps too much, never too little.
//!
//! Shaken files: the four framework runtime dirs
//! (`runtime/{active_record,action_view,action_controller,
//! action_dispatch}/`) and the top-level framework stems (every def is
//! a candidate), plus `app/models/*.rb` (only the lowerer-synthesized
//! shakeable names — presence/dirty predicates, `update!` — are
//! candidates, so user methods can't be touched). Everything else
//! (tep transport, spinel shims, scaffold, tests) is scanned for
//! usages but never edited, `config.ru` among it: it is the CRuby tree's
//! Rack entry point, and a runtime method only it calls (the static file
//! server's `public_file_server_headers`) was being dropped.
//!
//! Runs to a fixed point: dropping a body removes its calls, which can
//! orphan further defs on the next pass.
//!
//! Kill switch: `ROUNDHOUSE_NO_TREESHAKE=1` skips the pass entirely.

use crate::det::HashSet;

/// Methods Ruby (or the runtime idiom) dispatches without a textual
/// call site: constructors via `.new`, `to_s` via interpolation,
/// `to_a` via splat, `each` via `for`, `call` via `.()`, the
/// method_missing pair via the dispatch protocol. Never candidates.
const EXEMPT: &[&str] = &[
    "initialize",
    "to_s",
    "to_str",
    "to_a",
    "to_ary",
    "to_h",
    "to_hash",
    "to_proc",
    "to_json",
    "inspect",
    "hash",
    "eql?",
    "each",
    "call",
    "method_missing",
    "respond_to_missing?",
    "coerce",
];

fn is_framework_runtime(path: &str) -> bool {
    for dir in [
        "runtime/active_record/",
        "runtime/action_view/",
        "runtime/action_controller/",
        "runtime/action_dispatch/",
    ] {
        if path.starts_with(dir) {
            return true;
        }
    }
    for stem in [
        "runtime/rails.rb",
        "runtime/active_record.rb",
        "runtime/action_view.rb",
        "runtime/action_controller.rb",
        "runtime/action_dispatch.rb",
        "runtime/action_mailer.rb",
        "runtime/active_job.rb",
    ] {
        if path == stem {
            return true;
        }
    }
    false
}

/// `def` line → the method name it defines, when the name is a plain
/// identifier (operator defs like `def [](k)` return None and are
/// never candidates). Handles `def self.name` and both `def name(...)`
/// and `def name;`/bare forms.
fn def_line_name(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let rest = t.strip_prefix("def ")?;
    let rest = rest.strip_prefix("self.").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut end = 0;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
    {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    let mut name_end = end;
    if end < bytes.len() && (bytes[end] == b'?' || bytes[end] == b'!') {
        // `def name=` is a writer — backing an attribute; treat like an
        // accessor and never shake it (only ? / ! extend the name).
        name_end += 1;
    }
    if name_end < bytes.len() && bytes[name_end] == b'=' {
        return None;
    }
    Some(&rest[..name_end])
}

/// `.rbs` sig line → declared method name (`def name: ...`).
fn sig_line_name(line: &str) -> Option<&str> {
    def_line_name(line.trim_end_matches(|c| c != ':').trim_end_matches(':'))
        .or_else(|| {
            let t = line.trim_start();
            let rest = t.strip_prefix("def ")?;
            let rest = rest.strip_prefix("self.").unwrap_or(rest);
            let end = rest
                .bytes()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == b'_')
                .count();
            if end == 0 {
                None
            } else {
                let end = match rest.as_bytes().get(end) {
                    Some(b'?') | Some(b'!') => end + 1,
                    _ => end,
                };
                Some(&rest[..end])
            }
        })
}

/// Visit identifier tokens, except the name introduced on this def/sig line.
/// Exclusion must not hide a usage found on another line.
fn each_token<'a>(line: &'a str, defined: Option<&str>, mut each: impl FnMut(&'a str)) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let mut end = i;
            if i < bytes.len() && (bytes[i] == b'?' || bytes[i] == b'!') {
                // Only bind `?`/`!` when not immediately part of an
                // operator like `!=` — a following `=` means the char
                // belonged to the next token, not this name.
                if i + 1 >= bytes.len() || bytes[i + 1] != b'=' {
                    end = i + 1;
                }
            }
            let token = &line[start..end];
            if Some(token) != defined {
                each(token);
            }
        } else {
            i += 1;
        }
    }
}

/// Delete `def <name>` spans from a file body. Returns the number of
/// defs removed. Single-line defs (`def x; end`) delete just their
/// line; multi-line defs delete through the matching `end` at the
/// def's indent, plus any contiguous comment block directly above.
fn delete_defs(content: &str, names: &HashSet<&str>) -> (String, usize) {
    let lines: Vec<&str> = content.lines().collect();
    let mut keep = vec![true; lines.len()];
    let mut removed = 0;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let name = match def_line_name(line) {
            Some(n) => n,
            None => {
                i += 1;
                continue;
            }
        };
        if !names.contains(name) {
            i += 1;
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        // Span end: same line for `def x(..); ... end` one-liners,
        // else the matching `end` at the same indent.
        let mut end_idx = i;
        // One-liner: `def x; end` / `def x(a); body; end` — a `;` on
        // the def line with a trailing `end`, whatever the spacing.
        let one_line = line.trim_end().ends_with("end") && line.contains(';');
        if !one_line {
            let mut j = i + 1;
            loop {
                if j >= lines.len() {
                    // No matching end — malformed; refuse to touch.
                    end_idx = i;
                    break;
                }
                let l = lines[j];
                let l_indent = l.len() - l.trim_start().len();
                if l.trim() == "end" && l_indent == indent {
                    end_idx = j;
                    break;
                }
                j += 1;
            }
            if end_idx == i {
                i += 1;
                continue;
            }
        }
        // Contiguous comment block directly above, at the same indent.
        let mut start_idx = i;
        while start_idx > 0 {
            let prev = lines[start_idx - 1];
            let p_trim = prev.trim_start();
            let p_indent = prev.len() - p_trim.len();
            if p_trim.starts_with('#') && p_indent == indent {
                start_idx -= 1;
            } else {
                break;
            }
        }
        for k in start_idx..=end_idx {
            keep[k] = false;
        }
        removed += 1;
        i = end_idx + 1;
    }
    if removed == 0 {
        return (content.to_string(), 0);
    }
    let mut out = String::with_capacity(content.len());
    let mut last_blank = false;
    for (idx, line) in lines.iter().enumerate() {
        if !keep[idx] {
            continue;
        }
        // Squeeze the double blank lines deletion leaves behind.
        let blank = line.trim().is_empty();
        if blank && last_blank {
            continue;
        }
        last_blank = blank;
        out.push_str(line);
        out.push('\n');
    }
    (out, removed)
}

/// Delete `def <name>: ...` declarations (plus `|` continuations) from
/// an `.rbs` sidecar.
fn delete_sigs(content: &str, names: &HashSet<&str>) -> String {
    let mut out = String::with_capacity(content.len());
    let mut skipping = false;
    for line in content.lines() {
        let t = line.trim_start();
        if skipping {
            if t.starts_with('|') {
                continue;
            }
            skipping = false;
        }
        if let Some(name) = sig_line_name(line) {
            if names.contains(name) {
                skipping = true;
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// How many files use each name that a droppable method has.
#[derive(Default)]
struct Usage {
    ids: crate::det::HashMap<String, usize>,
    files: Vec<usize>,
}

impl Usage {
    fn watch(&mut self, name: &str) {
        if !self.ids.contains_key(name) {
            self.ids.insert(name.to_owned(), self.files.len());
            self.files.push(0);
        }
    }

    fn has(&self, name: &str) -> bool {
        self.ids.get(name).is_some_and(|&id| self.files[id] > 0)
    }
}

/// What the shake reads off one file: the watched names it uses, and the methods it defines that may be dropped.
#[derive(Default)]
struct FileRead {
    uses: HashSet<usize>,
    defs: Vec<String>,
}

fn droppable(path: &str, content: &str, synth_shakeable: &HashSet<String>) -> Vec<String> {
    let runtime = is_framework_runtime(path);
    let model = super::class_paths::is_class_file(path);
    if !path.ends_with(".rb") || !(runtime || model) {
        return Vec::new();
    }
    content
        .lines()
        .filter_map(def_line_name)
        .filter(|name| !EXEMPT.contains(name) && (!model || synth_shakeable.contains(*name)))
        .map(str::to_owned)
        .collect()
}

impl FileRead {
    /// Count the uses in `content`. Every droppable name is watched by now, so the rest are passed over.
    fn count(&mut self, path: &str, content: &str, usage: &mut Usage) {
        let is_rb = path.ends_with(".rb") || path.ends_with(".ru");
        for line in content.lines() {
            let defined = if is_rb { def_line_name(line) } else { sig_line_name(line) };
            each_token(line, defined, |token| {
                if let Some(&id) = usage.ids.get(token)
                    && self.uses.insert(id)
                {
                    usage.files[id] += 1;
                }
            });
        }
    }

    /// The file was rewritten.
    fn again(&mut self, (path, content): &(String, String), synth_shakeable: &HashSet<String>, usage: &mut Usage) {
        for id in std::mem::take(&mut self.uses) {
            usage.files[id] -= 1;
        }
        self.defs = droppable(path, content, synth_shakeable);
        self.count(path, content, usage);
    }
}

/// Shake the finished ruby-family file set in place. `synth_shakeable`
/// is the union of the lowerer's shakeable synthesized model-method
/// names (from `lower::model_to_library::shakeable_synthesized_names`);
/// only those names are candidates inside `app/models/`.
pub fn shake_tree(
    files: &mut Vec<(String, String)>,
    synth_shakeable: &HashSet<String>,
    label: &str,
) {
    if std::env::var("ROUNDHOUSE_NO_TREESHAKE").as_deref() == Ok("1") {
        return;
    }
    // Usage universe: every token on every line of every file, EXCEPT the
    // name being introduced on a def/sig line itself. Only membership
    // matters: neither how often a file uses a name nor on which line
    // affects whether a method is unreachable.
    let mut usage = Usage::default();
    // Not read again on each pass: a pass changes a few files, and the runtime is megabytes.
    let mut reads: Vec<FileRead> = files.iter().map(|(path, content)| {
        let defs = droppable(path, content, synth_shakeable);
        defs.iter().for_each(|name| usage.watch(name));
        FileRead { defs, ..FileRead::default() }
    }).collect();
    for ((path, content), read) in files.iter().zip(&mut reads) {
        if path.ends_with(".rb") || path.ends_with(".ru") || path.ends_with(".rbs") {
            read.count(path, content, &mut usage);
        }
    }
    let mut total_runtime = 0usize;
    let mut total_synth = 0usize;
    for _ in 0..10 {
        // Every drop set before any rewrite: a pass judges the tree it began with.
        let drops: Vec<(usize, HashSet<String>)> = reads.iter().enumerate().filter_map(|(idx, read)| {
            let dead: HashSet<String> = read.defs.iter().filter(|name| !usage.has(name)).cloned().collect();
            (!dead.is_empty()).then_some((idx, dead))
        }).collect();
        if drops.is_empty() {
            break;
        }
        for (idx, dead) in drops {
            let dead_refs: HashSet<&str> = dead.iter().map(|s| s.as_str()).collect();
            let (new_content, removed) = delete_defs(&files[idx].1, &dead_refs);
            if removed > 0 {
                files[idx].1 = new_content;
                reads[idx].again(&files[idx], synth_shakeable, &mut usage);
                if is_framework_runtime(&files[idx].0) {
                    total_runtime += removed;
                } else {
                    total_synth += removed;
                }
                // Matching .rbs sidecar (runtime/x.rb → sig/runtime/x.rbs).
                let sig_path = format!(
                    "sig/{}",
                    files[idx].0.trim_end_matches(".rb").to_string() + ".rbs"
                );
                if let Some(sig_idx) = files.iter().position(|(p, _)| *p == sig_path) {
                    files[sig_idx].1 = delete_sigs(&files[sig_idx].1, &dead_refs);
                    reads[sig_idx].again(&files[sig_idx], synth_shakeable, &mut usage);
                }
            }
        }
    }
    if total_runtime + total_synth > 0 {
        eprintln!(
            "roundhouse: treeshake ({label}): dropped {total_runtime} runtime defs + \
             {total_synth} synthesized model defs (text-level, whole-tree name scan)"
        );
    }
}

/// `ActiveRecord::Base` methods that `runtime/active_record/base.rb`
/// defines and `connection.rb` defines again in its `class Base`
/// reopen, dropped from `base.rb` in the Spinel tree.
///
/// `connection.rb` loads later, so Ruby discards the first body, but
/// Spinel still infers through it and the replaced body's calls type
/// their callees: `base.rb`'s `find_by` and `where` call `instantiate`
/// on rows from the untyped `ActiveRecord.adapter`, which widened every
/// model's `instantiate` and `<Model>Row.from_raw` to the boxed path.
///
/// The strict targets never load `connection.rb`, and on the Ruby lanes
/// the redefinition already wins, so only the Spinel tree is rewritten.
/// Returns the number of defs dropped.
pub fn drop_shadowed_base_defs(files: &mut [(String, String)]) -> usize {
    const BASE: &str = "runtime/active_record/base.rb";
    const CONNECTION: &str = "runtime/active_record/connection.rb";
    let Some(base_idx) = files.iter().position(|(p, _)| p == BASE) else { return 0 };
    let Some(conn_idx) = files.iter().position(|(p, _)| p == CONNECTION) else { return 0 };

    let conn_lines: Vec<&str> = files[conn_idx].1.lines().collect();
    let Some((cs, ce)) = base_class_block(&conn_lines) else { return 0 };
    let redefined: HashSet<&str> = conn_lines[cs..ce].iter().filter_map(|l| base_def_key(l)).collect();

    let lines: Vec<&str> = files[base_idx].1.lines().collect();
    let Some((bs, be)) = base_class_block(&lines) else { return 0 };
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    out.extend(lines[..bs].iter().map(|l| l.to_string()));
    let mut changed = 0;
    let mut i = bs;
    while i < be {
        let line = lines[i];
        let key = base_def_key(line);
        let drop = key.is_some_and(|k| redefined.contains(k));
        if !drop {
            out.push(line.to_string());
            i += 1;
            continue;
        }
        let one_line = line.contains(';') && line.trim_end().ends_with("end");
        let end = if one_line {
            Some(i)
        } else {
            (i + 1..be).find(|&j| lines[j].trim_end() == "    end")
        };
        let Some(end) = end else {
            out.push(line.to_string());
            i += 1;
            continue;
        };
        // The comment block directly above documents the dropped body.
        while out.last().is_some_and(|l| l.starts_with("    #")) {
            out.pop();
        }
        changed += 1;
        // Nor one closing it.
        if end + 1 == be && out.last().is_some_and(|l| l.trim().is_empty()) {
            out.pop();
        }
        // No blank line left doubled, or opening the class body.
        let after_blank = end + 1 < be && lines[end + 1].trim().is_empty();
        if after_blank && out.last().is_none_or(|l| l.trim().is_empty() || l.trim_end() == "  class Base") {
            i = end + 2;
            continue;
        }
        i = end + 1;
    }
    out.extend(lines[be..].iter().map(|l| l.to_string()));
    if changed > 0 {
        let mut text = out.join("\n");
        text.push('\n');
        files[base_idx].1 = text;
    }
    changed
}

/// `  class Base` … `  end` (module-level indent): the line range of the
/// class body.
fn base_class_block(lines: &[&str]) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| l.trim_end() == "  class Base")?;
    let end = (start + 1..lines.len()).find(|&j| lines[j].trim_end() == "  end")?;
    Some((start + 1, end))
}

/// A def at the class-body indent, keyed with its receiver:
/// `self.find_by`, `save!`, `name=`.
fn base_def_key(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("    def ")?;
    let end = rest.find([' ', '(', ';']).unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_tokens_preserve_suffixes_operator_boundaries_and_line_deduplication() {
        let mut found = HashSet::default();
        each_token("ready! ready!=other next? next? _keep", None, |token| { found.insert(token); });
        assert_eq!(
            found,
            HashSet::from_iter(["ready!", "ready", "other", "next?", "_keep"])
        );
    }

    #[test]
    fn definition_exclusion_keeps_prior_roots_and_other_calls_on_the_same_line() {
        let mut found = HashSet::default();
        each_token("kept", None, |token| { found.insert(token); });
        each_token("def kept; kept; leaf; end", Some("kept"), |token| { found.insert(token); });
        each_token("def orphan; orphan; twig; end", Some("orphan"), |token| { found.insert(token); });
        assert_eq!(found, HashSet::from_iter(["kept", "def", "leaf", "end", "twig"]));
    }

    #[test]
    fn base_defs_redefined_in_the_connection_reopen_are_dropped() {
        let base = "module ActiveRecord\n  class Base\n    # Generic fallback.\n    def self.find_by(c)\n      instantiate(c)\n    end\n\n    def self.keep(x)\n      x\n    end\n\n    def find_by(c); c; end\n\n    def save!; end\n  end\nend\n";
        let conn = "module ActiveRecord\n  class Relation\n    def self.keep(x)\n      x\n    end\n  end\n\n  class Base\n    def self.find_by(c)\n      where(c).first\n    end\n\n    def save!\n      save\n    end\n  end\nend\n";
        let mut files: Vec<(String, String)> = vec![
            ("runtime/active_record/base.rb".into(), base.into()),
            ("runtime/active_record/connection.rb".into(), conn.into()),
        ];
        assert_eq!(drop_shadowed_base_defs(&mut files), 2);
        // `self.keep` is redefined only on another class, and the instance
        // `find_by` is not the class method the reopen defines.
        assert_eq!(
            files[0].1,
            "module ActiveRecord\n  class Base\n    def self.keep(x)\n      x\n    end\n\n    def find_by(c); c; end\n  end\nend\n"
        );
        assert_eq!(files[1].1, conn);
    }

    #[test]
    fn borrowed_definition_names_preserve_writer_and_signature_boundaries() {
        for (line, expected) in [
            ("  def self.live!(x)", Some("live!")),
            ("def ready?; true; end", Some("ready?")),
            ("def value=(x)", None),
            ("def [](key)", None),
            ("def café", Some("caf")),
        ] {
            assert_eq!(def_line_name(line), expected, "{line}");
        }
        for (line, expected) in [
            ("  def self.live!: () -> Hash[Symbol, Foo::Bar]", Some("live!")),
            ("def ready?: () -> bool", Some("ready?")),
            ("def value=: (Integer) -> Integer", Some("value")),
            ("def bare!", Some("bare!")),
            ("def []: (String) -> Integer", None),
        ] {
            assert_eq!(sig_line_name(line), expected, "{line}");
        }
    }

    #[test]
    fn rewritten_files_are_rescanned_until_orphans_and_their_signatures_disappear() {
        let mut files = vec![
            ("runtime/active_record/probe.rb".into(),
             "module Probe\n  def dead; leaf; end\n  def leaf; 9; end\n  def live!; 3; end\n  def mentioned?; 4; end\n  def initialize; 7; end\nend\n".into()),
            ("sig/runtime/active_record/probe.rbs".into(),
             "module Probe\n  def dead: () -> Integer\n          | () -> String\n  def leaf: () -> Integer\n  def live!: () -> Integer\n  def mentioned?: () -> Integer\n  def initialize: () -> Integer\nend\n".into()),
            ("app/entry.rb".into(), "Probe.live!\ndeadly\n# mentioned? is a textual root\n".into()),
        ];
        let entry = files[2].clone();
        shake_tree(&mut files, &HashSet::default(), "test");
        assert_eq!(
            files[0].1,
            "module Probe\n  def live!; 3; end\n  def mentioned?; 4; end\n  def initialize; 7; end\nend\n"
        );
        assert_eq!(
            files[1].1,
            "module Probe\n  def live!: () -> Integer\n  def mentioned?: () -> Integer\n  def initialize: () -> Integer\nend\n"
        );
        assert_eq!(files[2], entry);
    }

    #[test]
    fn a_method_only_config_ru_calls_is_kept() {
        let mut files = vec![
            ("runtime/rails.rb".into(), "class App\n  def from_rack; 1; end\n  def unused; 2; end\nend\n".into()),
            ("config.ru".into(), "HEADERS = App.new.from_rack\nrun ->(env) { [200, {}, []] }\n".into()),
        ];
        shake_tree(&mut files, &HashSet::default(), "test");
        assert_eq!(files[0].1, "class App\n  def from_rack; 1; end\nend\n");
    }

    #[test]
    fn stable_roots_exclude_definitions_and_are_recomputed_for_each_invocation() {
        let mut files = vec![
            ("runtime/active_record/probe.rb".into(),
             "module Probe\n  def external!; 1; end\n  def unused?; 2; end\nend\n".into()),
            ("app/models/probe.rb".into(),
             "class Probe\n  def generated?; 3; end\n  def user_method; 4; end\nend\n".into()),
            ("test/roots.rb".into(),
             "# external! is a textual root\ndef generated?; false; end\n".into()),
        ];
        let roots = files[2].clone();
        let synth = HashSet::from_iter(["generated?".into()]);
        shake_tree(&mut files, &synth, "test");
        assert_eq!(files[0].1, "module Probe\n  def external!; 1; end\nend\n");
        assert_eq!(files[1].1, "class Probe\n  def user_method; 4; end\nend\n");
        assert_eq!(files[2], roots);

        files[2].1 = "def generated?; false; end\n".into();
        shake_tree(&mut files, &synth, "test");
        assert_eq!(files[0].1, "module Probe\nend\n");
        assert_eq!(files[1].1, "class Probe\n  def user_method; 4; end\nend\n");
    }

    #[test]
    fn rewritten_sidecars_stop_rooting_orphans_on_later_passes() {
        let mut files = vec![
            ("runtime/active_record/probe.rb".into(),
             "module Probe\n  def stale; 1; end\n  def orphan; leaf; end\n  def leaf; 5; end\nend\n".into()),
            ("sig/runtime/active_record/probe.rbs".into(),
             "module Probe\n  def stale: () -> Integer # orphan\n           | () -> String # leaf\n  def orphan: () -> Integer\n  def leaf: () -> Integer\nend\n".into()),
        ];
        shake_tree(&mut files, &HashSet::default(), "test");
        assert_eq!(files[0].1, "module Probe\nend\n");
        assert_eq!(files[1].1, "module Probe\nend\n");
    }

    #[test]
    fn cascading_drops_preserve_the_ten_pass_snapshot_limit() {
        let mut body = String::from("module Probe\n");
        for step in 0..10 {
            body.push_str(&format!("  def step{step}; step{}; end\n", step + 1));
        }
        body.push_str("  def step10; 7; end\nend\n");
        let mut files = vec![("runtime/active_record/probe.rb".into(), body)];
        shake_tree(&mut files, &HashSet::default(), "test");
        assert_eq!(files[0].1, "module Probe\n  def step10; 7; end\nend\n");
    }
}
