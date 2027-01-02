//! A call on a constant that an app's file makes below a class (`Liquid::Template.register_tag("gist", GistTag)` after
//! `class GistTag … end`), at the file's own level or in a module's body, read as the class body's last statement. Ruby runs
//! both as the file loads, one after the other, and every tree runs a class body's statements; a file's own were dropped.
//! The class's `end` moves past the call, on the call's line, so every line stays where the source has it.

use std::path::Path;

use ruby_prism::{Node, Visit};

use super::module_factory::{FactoryVfs, collect_rb};
use super::prism_api::PrismLocation;
use super::util::{constant_id_str, constant_path_of};
use crate::vfs::Vfs;

/// Each has a reader of its own where it stands, or changes `self`.
const READ_ELSEWHERE: &[&str] = &[
    "include", "extend", "prepend", "send", "public_send", "__send__", "class_eval", "module_eval", "class_exec", "module_exec", "instance_eval",
    "instance_exec", "on_load", "new",
];

pub(super) fn expand<'a, V: Vfs + ?Sized>(inner: &'a V, dir: &Path) -> FactoryVfs<'a, V> {
    let mut out = FactoryVfs { inner, files: Default::default(), hidden: Default::default() };
    let mut sources = Vec::new();
    collect_rb(inner, &dir.join("app"), &mut sources);
    collect_rb(inner, &dir.join("lib"), &mut sources);
    for (path, bytes) in sources {
        if let Some(read) = read(&bytes) {
            out.files.insert(path, read);
        }
    }
    out
}

/// Whether a line starts with a constant and a `.`, which is all but every file's answer without a parse.
fn may_call(source: &[u8]) -> bool {
    source.split(|b| *b == b'\n').any(|line| {
        let line = line.trim_ascii_start();
        let constant = line.iter().take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':')).count();
        line.first().is_some_and(u8::is_ascii_uppercase) && line.get(constant) == Some(&b'.')
    })
}

fn read(source: &[u8]) -> Option<Vec<u8>> {
    if !may_call(source) {
        return None;
    }
    let parsed = ruby_prism::parse(source);
    if parsed.errors().next().is_some() {
        return None;
    }
    let mut calls = Calls { moved: Vec::new() };
    calls.visit(&parsed.node());
    if calls.moved.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(source.len() + 8);
    let mut done = 0;
    calls.moved.sort_unstable();
    for (end, after) in calls.moved {
        out.extend_from_slice(&source[done..end]);
        out.extend_from_slice(b"   ");
        out.extend_from_slice(&source[end + 3..after]);
        out.extend_from_slice(b"; end");
        done = after;
    }
    out.extend_from_slice(&source[done..]);
    Some(out)
}

struct Calls {
    /// Where a class's `end` stands, and the end of the last call below it.
    moved: Vec<(usize, usize)>,
}

impl Calls {
    fn among(&mut self, statements: &ruby_prism::StatementsNode<'_>) {
        let mut class: Option<(usize, Vec<String>)> = None;
        let mut last = None;
        for statement in statements.body().iter() {
            if let (Some((end, held)), Some(after)) = (&class, call_end(&statement))
                && !names_any(&statement, held)
            {
                last = Some((*end, after));
                continue;
            }
            self.moved.extend(last.take());
            class = statement.as_class_node().map(|c| (c.end_keyword_loc().start_offset(), held_names(&c)));
        }
        self.moved.extend(last);
    }
}

impl<'pr> Visit<'pr> for Calls {
    fn visit_program_node(&mut self, node: &ruby_prism::ProgramNode<'pr>) {
        self.among(&node.statements());
        for statement in node.statements().body().iter().filter(|s| s.as_module_node().is_some()) {
            self.visit(&statement);
        }
    }
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let Some(statements) = node.body().and_then(|b| b.as_statements_node()) else { return };
        self.among(&statements);
        for statement in statements.body().iter().filter(|s| s.as_module_node().is_some()) {
            self.visit(&statement);
        }
    }
}

/// The end of a `Const.name(…)` without a block.
fn call_end(statement: &Node<'_>) -> Option<usize> {
    let call = statement.as_call_node()?;
    constant_path_of(&call.receiver()?)?;
    let name = constant_id_str(&call.name());
    (call.block().is_none() && !name.ends_with('=') && !READ_ELSEWHERE.contains(&name) && !super::file_program::names_self(statement)).then(|| statement.location().end_offset())
}

/// The constants the class's own body gives, which a call moved into it would read in place of the ones outside.
fn held_names(class: &ruby_prism::ClassNode<'_>) -> Vec<String> {
    let Some(statements) = class.body().and_then(|b| b.as_statements_node()) else { return Vec::new() };
    let first = |path: Option<Vec<String>>| path.and_then(|p| p.into_iter().next());
    statements.body().iter().filter_map(|s| {
        if let Some(write) = s.as_constant_write_node() {
            return Some(constant_id_str(&write.name()).to_string());
        }
        first(s.as_class_node().and_then(|c| constant_path_of(&c.constant_path())))
            .or_else(|| first(s.as_module_node().and_then(|m| constant_path_of(&m.constant_path()))))
    }).collect()
}

fn names_any(statement: &Node<'_>, held: &[String]) -> bool {
    struct Names<'a>(&'a [String], bool);
    impl<'pr> Visit<'pr> for Names<'_> {
        // A local of the file's, which no class body sees.
        fn visit_local_variable_read_node(&mut self, _: &ruby_prism::LocalVariableReadNode<'pr>) {
            self.1 = true;
        }
        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            self.1 |= self.0.iter().any(|h| h == constant_id_str(&node.name()));
        }
    }
    let mut names = Names(held, false);
    names.visit(statement);
    names.1
}

#[cfg(test)]
mod tests {
    fn read(source: &str) -> Option<String> {
        super::read(source.as_bytes()).map(|out| String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_call_below_a_class_is_its_bodys_last() {
        assert_eq!(read("class Gist < Tag\n  def go = 1\nend\n\nTags.add(\"gist\", Gist) # by name\n").unwrap(), "class Gist < Tag\n  def go = 1\n   \n\nTags.add(\"gist\", Gist); end # by name\n");
        assert_eq!(read("class A; end\nTags.add :a, A\nTags.add :b, A\n\nclass B; end\n").unwrap(), "class A;    \nTags.add :a, A\nTags.add :b, A; end\n\nclass B; end\n");
        assert_eq!(read("module Shop\n  class Apple\n  end\n  Tags.add(:apple, Apple)\nend\n").unwrap(), "module Shop\n  class Apple\n     \n  Tags.add(:apple, Apple); end\nend\n");
    }

    #[test]
    fn what_would_read_otherwise_in_the_class_stays() {
        for source in [
            "class A\n  Tags = 1\nend\nTags.add(A)\n",
            "class A\n  class Tags\n  end\nend\nTags.add(A)\n",
            "class A\nend\nA.include(Mix)\n",
            "class A\nend\nTags.each { |t| t.add(A) }\n",
            "class A\nend\nfind.add(A)\n",
            "module M\n  class A\n  end\n  Tags.add(self)\nend\n",
            "key = 1\nclass A\nend\nTags.add(key, A)\n",
            "Tags.add(:a)\nclass A\nend\n",
            "class A\nend\nX = 1\nTags.add(A)\n",
        ] {
            assert_eq!(read(source), None, "{source}");
        }
    }
}
