//! A class body's `send(:include, Shouty)`, read as `include Shouty`: `send` from Ruby 2.4's days, when `include` was
//! private. Each reader of a class body asks for a call named `include`, and passed the `send` over.
//! The rest of the call is blanked, so every offset and line stays where the source has it.

use std::path::Path;

use ruby_prism::{Node, Visit};

use super::module_factory::{collect_rb, FactoryVfs};
use super::prism_api::PrismLocation;
use super::util::{constant_id_str, constant_path_of, on_self, symbol_value};
use crate::vfs::Vfs;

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

fn read(source: &[u8]) -> Option<Vec<u8>> {
    let holds = |needle: &[u8]| source.windows(needle.len()).any(|w| w == needle);
    if !holds(b"send") || ![b":include".as_slice(), b":extend", b":prepend"].iter().any(|m| holds(m)) {
        return None;
    }
    let parsed = ruby_prism::parse(source);
    let mut sent = Sent { source, kept: Vec::new() };
    sent.visit(&parsed.node());
    if sent.kept.is_empty() {
        return None;
    }
    let mut out = source.to_vec();
    for (call, kept) in sent.kept {
        for at in call {
            if !kept.iter().any(|k| k.contains(&at)) && out[at] != b'\n' {
                out[at] = b' ';
            }
        }
    }
    Some(out)
}

struct Sent<'a> {
    source: &'a [u8],
    /// Each call, and the parts of it that stay: the method's name and its modules, with what is between them.
    kept: Vec<(std::ops::Range<usize>, [std::ops::Range<usize>; 2])>,
}

impl Sent<'_> {
    fn body(&mut self, body: Option<Node<'_>>) {
        let Some(statements) = body.as_ref().and_then(|b| b.as_statements_node()) else { return };
        // Not where the class answers one of them itself.
        let sends = |def: &ruby_prism::DefNode<'_>| matches!(constant_id_str(&def.name()), "send" | "__send__" | "public_send");
        let own = |s: Node<'_>| {
            s.as_def_node().is_some_and(|d| d.receiver().is_some() && sends(&d))
                || s.as_singleton_class_node().and_then(|c| c.body()).and_then(|b| b.as_statements_node())
                    .is_some_and(|b| b.body().iter().any(|s| s.as_def_node().is_some_and(|d| sends(&d))))
        };
        if statements.body().iter().any(own) {
            return;
        }
        for statement in statements.body().iter() {
            let Some(call) = statement.as_call_node() else { continue };
            if !on_self(&call) || call.block().is_some() || !matches!(constant_id_str(&call.name()), "send" | "__send__" | "public_send") {
                continue;
            }
            let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let [method, modules @ ..] = args.as_slice() else { continue };
            let (Some(first), Some(last)) = (modules.first(), modules.last()) else { continue };
            let range = |node: &Node<'_>| node.location().start_offset()..node.location().end_offset();
            let written = range(method);
            // `:include`, not `:"include"` or `"include"`, whose name does not stand alone in the text.
            let named = matches!(symbol_value(method).as_deref(), Some("include" | "extend" | "prepend"))
                && self.source[written.start] == b':'
                && self.source[written.start + 1].is_ascii_lowercase();
            if !named || !modules.iter().all(|m| constant_path_of(m).is_some()) {
                continue;
            }
            let modules = range(first).start..range(last).end;
            // A comment among them would be read as code once its line is joined.
            if self.source[written.end..modules.end].contains(&b'#') || self.source[written.end..modules.start].contains(&b'\n') {
                continue;
            }
            self.kept.push((range(&statement), [written.start + 1..written.end, modules]));
        }
    }
}

impl<'pr> Visit<'pr> for Sent<'_> {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        self.body(node.body());
        ruby_prism::visit_class_node(self, node);
    }
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        self.body(node.body());
        ruby_prism::visit_module_node(self, node);
    }
}

#[cfg(test)]
mod tests {
    fn read(source: &str) -> Option<String> {
        super::read(source.as_bytes()).map(|out| String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_sent_mixin_reads_as_the_call_at_its_place() {
        for (written, wanted) in [
            ("send(:include, A)", "      include  A "),
            ("send :prepend, A::B, ::C", "      prepend  A::B, ::C"),
            ("self.__send__(:extend, A)", "               extend  A "),
        ] {
            let of = |call: &str| format!("module Outer\n  class Post < Base\n    {call}\n    def go = 1\n  end\nend\n");
            assert_eq!(read(&of(written)), Some(of(wanted)), "{written}");
        }
    }

    #[test]
    fn another_send_is_left() {
        for call in ["send(:include, find(:a))", "send(\"include\", A)", "Post.send(:include, A)", "send(:include)", "send(:alias_method, :a, :b)", "send(:include, # why\n A)"] {
            assert_eq!(read(&format!("class Post\n  # :include\n  {call}\nend\n")), None, "{call}");
        }
        for own in ["def self.send(*) = nil", "class << self\n    def __send__(*) = nil\n  end"] {
            assert_eq!(read(&format!("class Post\n  {own}\n  send(:include, A)\nend\n")), None, "{own}");
        }
        assert_eq!(read("class Post\n  def self.go = send(:include, A)\nend\n"), None);
    }
}
