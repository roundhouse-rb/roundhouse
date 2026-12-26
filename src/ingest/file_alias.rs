use std::cell::RefCell;
use std::path::{Path, PathBuf};

use ruby_prism::{Node, Visit};

use super::module_factory::{collect_rb, FactoryVfs};
use crate::det::{HashMap, HashSet};
use crate::dialect::FileAliasUse;
use crate::ingest::prism_api::PrismLocation;
use crate::vfs::Vfs;

const MAX_HOPS: usize = 16;

#[derive(Clone)]
struct Written {
    segments: Vec<String>,
    rooted: bool,
}

fn written(node: &Node<'_>) -> Option<Written> {
    if let Some(read) = node.as_constant_read_node() {
        return Some(Written { segments: vec![id(&read.name())], rooted: false });
    }
    let path = node.as_constant_path_node()?;
    let name = id(&path.name()?);
    let Some(parent) = path.parent() else {
        return Some(Written { segments: vec![name], rooted: true });
    };
    let mut out = written(&parent)?;
    if out.segments == ["Object"] {
        return Some(Written { segments: vec![name], rooted: true });
    }
    out.segments.push(name);
    Some(out)
}

fn id(name: &ruby_prism::ConstantId<'_>) -> String {
    String::from_utf8_lossy(name.as_slice()).into_owned()
}

fn join(scope: Option<&String>, rest: &[String]) -> String {
    scope.map(String::as_str).into_iter().chain(rest.iter().map(String::as_str)).collect::<Vec<_>>().join("::")
}

#[derive(Default)]
struct Names {
    aliases: HashMap<String, String>,
    top_level: HashSet<String>,
    declared: HashSet<String>,
    ancestors: HashMap<String, Vec<(Vec<String>, Written)>>,
    resolved: RefCell<HashMap<(String, usize), Option<String>>>,
}

/// Whether an ancestor was written inside `class` (`include X`), not in its header.
fn is_mixin(scopes: &[String], class: &str) -> bool {
    scopes.last().is_some_and(|scope| scope == class)
}

impl Names {
    fn add_ancestor(&mut self, class: String, scopes: Vec<String>, written: Written) {
        self.resolved.get_mut().clear();
        self.ancestors.entry(class).or_default().push((scopes, written));
    }

    fn declare(&mut self, name: &str) {
        self.resolved.get_mut().clear();
        for (at, _) in name.match_indices("::") {
            self.declared.insert(name[..at].to_string());
        }
        self.declared.insert(name.to_string());
    }

    fn known(&self, name: &str) -> bool {
        self.aliases.contains_key(name) || self.declared.contains(name)
    }

    fn lookup(&self, scopes: &[String], written: &Written) -> String {
        self.lookup_before(scopes, written, usize::MAX)
    }

    fn lookup_before(&self, scopes: &[String], written: &Written, before: usize) -> String {
        let head = &written.segments[0];
        if !written.rooted {
            let lexical = scopes.iter().rev().map(|scope| format!("{scope}::{head}")).find(|name| self.known(name));
            let inherited = || scopes.last().and_then(|scope| self.inherited(scope, head, before, &mut HashSet::default()));
            if let Some(found) = lexical.or_else(inherited) {
                return join(Some(&found), &written.segments[1..]);
            }
        }
        written.segments.join("::")
    }

    fn inherited(&self, class: &str, head: &str, before: usize, seen: &mut HashSet<String>) -> Option<String> {
        if !seen.insert(class.to_string()) {
            return None;
        }
        self.ancestors.get(class)?.iter().enumerate().find_map(|(at, (scopes, _))| {
            if at >= before && is_mixin(scopes, class) {
                return None;
            }
            let ancestor = self.ancestor(class, at)?;
            let name = format!("{ancestor}::{head}");
            if self.known(&name) { Some(name) } else { self.inherited(&ancestor, head, usize::MAX, seen) }
        })
    }

    /// The `at`th ancestor of `class`. Not looked up again for each name asked of the class: every mixin's own name is
    /// asked of the others, which made a class of many mixins exponential (chatwoot).
    fn ancestor(&self, class: &str, at: usize) -> Option<String> {
        let key = (class.to_string(), at);
        if let Some(known) = self.resolved.borrow().get(&key) {
            return known.clone();
        }
        self.resolved.borrow_mut().insert(key.clone(), None);
        let (scopes, written) = &self.ancestors[class][at];
        // Not among the mixins after it: Ruby has not included them when it reads this one's name.
        let before = if is_mixin(scopes, class) { at } else { usize::MAX };
        let found = self.follow(&self.lookup_before(scopes, written, before), 0).map(|(name, _)| name);
        self.resolved.borrow_mut().insert(key, found.clone());
        found
    }

    fn follow(&self, name: &str, hops: usize) -> Option<(String, Option<String>)> {
        self.reach(name, hops, false)
    }

    // Not through a module's own alias where it is a namespace: the emit writes a class below one by that path.
    fn reach(&self, name: &str, hops: usize, namespace: bool) -> Option<(String, Option<String>)> {
        let mut at = String::new();
        let mut first = None;
        let mut segments = name.split("::").peekable();
        while let Some(segment) = segments.next() {
            at = if at.is_empty() { segment.to_string() } else { format!("{at}::{segment}") };
            if (namespace || segments.peek().is_some()) && !self.top_level.contains(&at) {
                continue;
            }
            if let Some(target) = self.aliases.get(&at) {
                if hops >= MAX_HOPS {
                    return None;
                }
                first.get_or_insert_with(|| at.clone());
                at = self.follow(target, hops + 1)?.0;
            }
        }
        Some((at, first))
    }

    fn spelled(&self, name: &str) -> String {
        let head = name.split("::").next().unwrap_or(name);
        let hidden = |known: &String| known.split("::").skip(1).any(|segment| segment == head);
        if self.declared.iter().any(hidden) || self.aliases.keys().any(hidden) {
            format!("::{name}")
        } else {
            name.to_string()
        }
    }
}

fn aliases_alone(
    body: &[Node<'_>],
    scopes: &[String],
    out: &mut Vec<(String, Vec<String>, Written)>,
) -> bool {
    body.iter().all(|stmt| {
        if let Some(module) = stmt.as_module_node() {
            let Some(name) = written(&module.constant_path()) else { return false };
            let mut inner = scopes.to_vec();
            inner.push(join(scopes.last(), &name.segments));
            let Some(statements) = module.body().and_then(|b| b.as_statements_node()) else { return false };
            return aliases_alone(&statements.body().iter().collect::<Vec<_>>(), &inner, out);
        }
        let (name, value) = if let Some(write) = stmt.as_constant_write_node() {
            (vec![id(&write.name())], write.value())
        } else if let Some(write) = stmt.as_constant_path_write_node() {
            let Some(name) = written(&write.target().as_node()) else { return false };
            (name.segments, write.value())
        } else {
            return false;
        };
        if let Some(target) = written(&value) {
            out.push((join(scopes.last(), &name), scopes.to_vec(), target));
        }
        true
    })
}

struct Declarations<'a> {
    names: &'a mut Names,
    scopes: Vec<String>,
}

impl Declarations<'_> {
    fn body(&mut self, name: String, body: Option<Node<'_>>) {
        self.names.declare(&name);
        self.scopes.push(name);
        if let Some(body) = body {
            self.visit(&body);
        }
        self.scopes.pop();
    }

    fn constant(&mut self, name: String) {
        if !self.names.aliases.contains_key(&name) {
            self.names.declare(&name);
        }
    }
}

impl<'pr> Visit<'pr> for Declarations<'_> {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        let Some(name) = written(&node.constant_path()) else { return };
        let full = declared_name(self.names, &self.scopes, &name);
        if let Some(parent) = node.superclass().as_ref().and_then(written) {
            self.names.add_ancestor(full.clone(), self.scopes.clone(), parent);
        }
        self.body(full, node.body());
    }
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let Some(name) = written(&node.constant_path()) else { return };
        let full = declared_name(self.names, &self.scopes, &name);
        self.body(full, node.body());
    }
    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        self.constant(join(self.scopes.last(), &[id(&node.name())]));
        ruby_prism::visit_constant_write_node(self, node);
    }
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        if node.receiver().is_none()
            && matches!(node.name().as_slice(), b"include" | b"prepend")
            && let (Some(scope), Some(args)) = (self.scopes.last(), node.arguments())
        {
            for mixin in args.arguments().iter().filter_map(|arg| written(&arg)) {
                self.names.add_ancestor(scope.clone(), self.scopes.clone(), mixin);
            }
        }
        ruby_prism::visit_call_node(self, node);
    }
}

fn declared_name(names: &Names, scopes: &[String], name: &Written) -> String {
    let full = opened(names, scopes, name);
    names.reach(&full, 0, true).map_or(full, |(full, _)| full)
}

/// Not `lookup` for a single name: `class X` opens its own scope's `X`, never an outer one.
fn opened(names: &Names, scopes: &[String], name: &Written) -> String {
    if name.segments.len() == 1 && !name.rooted {
        join(scopes.last(), &name.segments)
    } else {
        names.lookup(scopes, name)
    }
}

struct Uses<'a> {
    names: &'a Names,
    scopes: Vec<String>,
    owners: Vec<String>,
    edits: Vec<Edit>,
}

struct Edit {
    start: usize,
    end: usize,
    text: String,
    used: Option<(&'static str, String, String)>,
}

impl Uses<'_> {
    fn edit(&mut self, node: &Node<'_>, name: String, how: &'static str, owner: String) {
        let Some((target, Some(alias))) = self.names.reach(&name, 0, how == "namespace") else { return };
        let used = self.names.top_level.contains(&alias).then_some((how, owner, alias));
        let location = node.location();
        self.edits.push(Edit { start: location.start_offset(), end: location.end_offset(), text: self.names.spelled(&target), used });
    }

    fn open(&mut self, path: &Node<'_>, superclass: Option<Node<'_>>, body: Option<Node<'_>>) {
        let Some(name) = written(path) else { return };
        let owner = join(self.owners.last(), &name.segments);
        self.edit(path, opened(self.names, &self.scopes, &name), "namespace", owner.clone());
        if let Some(parent) = superclass {
            match written(&parent) {
                Some(parent_name) => {
                    let full = self.names.lookup(&self.scopes, &parent_name);
                    self.edit(&parent, full, "superclass", owner.clone());
                }
                None => self.visit(&parent),
            }
        }
        let full = declared_name(self.names, &self.scopes, &name);
        self.scopes.push(full);
        self.owners.push(owner);
        if let Some(body) = body {
            self.visit(&body);
        }
        self.scopes.pop();
        self.owners.pop();
    }
}

impl<'pr> Visit<'pr> for Uses<'_> {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        self.open(&node.constant_path(), node.superclass(), node.body());
    }
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        self.open(&node.constant_path(), None, node.body());
    }
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let how = match node.name().as_slice() {
            b"include" => "include",
            b"extend" => "extend",
            b"prepend" => "prepend",
            _ => return ruby_prism::visit_call_node(self, node),
        };
        if let Some(args) = node.arguments() {
            for arg in args.arguments().iter() {
                if let Some(name) = written(&arg) {
                    let full = self.names.lookup(&self.scopes, &name);
                    self.edit(&arg, full, how, self.owners.last().cloned().unwrap_or_default());
                }
            }
        }
        ruby_prism::visit_call_node(self, node);
    }
}

fn may_hold_aliases_alone(bytes: &[u8]) -> bool {
    let mut assigns = false;
    for line in bytes.split(|b| *b == b'\n') {
        let line = line.trim_ascii_start();
        if line.starts_with(b"class ") || line.starts_with(b"def ") {
            return false;
        }
        assigns |= line.first().is_some_and(u8::is_ascii_uppercase) && line.contains(&b'=');
        assigns |= line.starts_with(b"::") && line.contains(&b'=');
    }
    assigns
}

fn statements<'pr>(program: &Node<'pr>) -> Vec<Node<'pr>> {
    program.as_program_node().map(|p| p.statements().body().iter().collect()).unwrap_or_default()
}

pub(super) fn resolve<'a, V: Vfs + ?Sized>(inner: &'a V, dir: &Path, roots: &[PathBuf]) -> (FactoryVfs<'a, V>, Vec<FileAliasUse>) {
    let mut out = FactoryVfs { inner, files: HashMap::default(), hidden: HashSet::default() };
    let mut uses = Vec::new();
    let mut sources: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for root in roots.iter().map(PathBuf::as_path).chain([Path::new("lib")]) {
        collect_rb(inner, &dir.join(root), &mut sources);
    }
    let mut found = Vec::new();
    let mut names = Names::default();
    for (_, bytes) in sources.iter().filter(|(_, bytes)| may_hold_aliases_alone(bytes)) {
        let parsed = ruby_prism::parse(bytes);
        let mut aliases = Vec::new();
        if parsed.errors().next().is_none() && aliases_alone(&statements(&parsed.node()), &[], &mut aliases) {
            found.extend(aliases);
        }
    }
    if found.is_empty() {
        return (out, uses);
    }
    collect_rb(inner, &dir.join("test"), &mut sources);
    sources.sort_by(|(a, _), (b, _)| a.cmp(b));
    sources.dedup_by(|(a, _), (b, _)| a == b);
    for (name, scopes, _) in &found {
        if scopes.is_empty() {
            names.top_level.insert(name.clone());
        }
        names.aliases.insert(name.clone(), name.clone());
    }
    for (_, bytes) in &sources {
        Declarations { names: &mut names, scopes: Vec::new() }.visit(&ruby_prism::parse(bytes).node());
    }
    let targets: Vec<(String, String)> =
        found.into_iter().map(|(name, scopes, target)| { let full = names.lookup(&scopes, &target); (name, full) }).collect();
    names.aliases.extend(targets);
    names.declared.clear();
    names.ancestors.clear();
    names.resolved.get_mut().clear();
    for (_, bytes) in &sources {
        Declarations { names: &mut names, scopes: Vec::new() }.visit(&ruby_prism::parse(bytes).node());
    }
    for (file, bytes) in &sources {
        let parsed = ruby_prism::parse(bytes);
        let mut visitor = Uses { names: &names, scopes: Vec::new(), owners: Vec::new(), edits: Vec::new() };
        visitor.visit(&parsed.node());
        let mut edits = visitor.edits;
        if edits.is_empty() {
            continue;
        }
        edits.sort_by_key(|edit| edit.start);
        let (mut text, mut copied) = (Vec::with_capacity(bytes.len()), 0);
        for edit in edits {
            text.extend_from_slice(&bytes[copied..edit.start]);
            let start = text.len();
            text.extend_from_slice(edit.text.as_bytes());
            copied = edit.end;
            if let Some((how, owner, constant)) = edit.used {
                uses.push(FileAliasUse { file: file.clone(), start: start as u32, end: text.len() as u32, how: how.into(), owner, constant });
            }
        }
        text.extend_from_slice(&bytes[copied..]);
        out.files.insert(file.clone(), text);
    }
    (out, uses)
}
