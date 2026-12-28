//! The calls the emitted Ruby itself shows to fail, read from its text.
//!
//! `super::audit` walks the classes as the renderer was handed them, and a
//! renderer still rewrites calls after that (`helpers.posts_path` becomes
//! `ActionView::ViewHelpers.posts_path`). It also needs the receiver's
//! type, which a runtime module's constant does not carry. These calls need
//! neither: the file names the module, or the call is a module's own.
//!
//! A missing method is reported on modules alone: what a class's own side
//! answers is often defined as the program runs, and `super::audit` reads a
//! class from its type. A method that is there and cannot take the call's
//! arguments is reported on both.

use super::arguments::Given;
use super::{Index, Lookup, const_text, qualify, warning};
use crate::det::{HashMap, HashSet};
use crate::diagnostic::Diagnostic;
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode};
use crate::ingest::prism_api::PrismLocation;
use crate::span::Span;
use ruby_prism::Visit;

/// A call in the text, and where it stands.
struct Call {
    /// The module or class whose body holds it, and the method, if one does.
    owner: String,
    caller: Option<(String, bool)>,
    /// Which call of this name it is in `caller`, counted from 0.
    nth: usize,
    /// The module or class it goes to.
    target: String,
    method: String,
    line: usize,
    problem: String,
}

pub(super) fn findings(index: &Index, classes: &[LibraryClass], files: &[(String, String)]) -> Vec<Diagnostic> {
    let mut held: HashMap<&str, Vec<&LibraryClass>> = HashMap::default();
    for lc in classes {
        held.entry(lc.name.0.as_str()).or_default().push(lc);
    }
    let mixed_in = index.mixed_in();
    let names: HashSet<&str> = held.keys().map(|name| last_segment(name)).collect();
    let mut out = Vec::new();
    // Not every file: only calls written in a class of `held` are kept, and most of the tree is a runtime that opens none.
    for (path, text) in files.iter().filter(|(path, text)| path.ends_with(".rb") && opens_one_of(text, &names)) {
        let parsed = ruby_prism::parse(text.as_bytes());
        let mut reader = Reader::new(index, &mixed_in, text);
        reader.visit(&parsed.node());
        let Reader { found, counts, .. } = reader;
        for call in found {
            // Not the runtime's own files, whose calls no app source wrote.
            let Some(lcs) = held.get(call.owner.as_str()) else { continue };
            let total = call.caller.as_ref().and_then(|c| counts.get(&(call.owner.clone(), c.clone(), call.method.clone()))).copied();
            let span = source_span(lcs, &call, total.unwrap_or(0));
            out.push(warning(span, &call.target, &call.method, format!("{} ({path}:{})", call.problem, call.line)));
        }
    }
    out
}

fn last_segment(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

/// Whether `text` holds a `class` or `module` word followed by a constant ending in one of `names`. Read off the text,
/// so a comment or a string can say yes for nothing.
pub(crate) fn opens_one_of(text: &str, names: &HashSet<&str>) -> bool {
    ["class", "module"].iter().any(|keyword| {
        text.match_indices(keyword).any(|(at, _)| {
            let path = text[at + keyword.len()..].trim_start();
            let end = path.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':')).unwrap_or(path.len());
            // Not compared where the name goes on past ASCII: which characters Ruby takes there is its own to say.
            // Nor past a comment or a continued line, which may stand between the word and the name.
            path[end..].starts_with(|c: char| !c.is_ascii())
                || path.starts_with(['#', '\\'])
                || names.contains(last_segment(&path[..end]))
        })
    })
}

/// Where the source wrote `call`: the same call in the method as it was
/// lowered, when both hold as many calls of the name; else the method, or
/// anything else of the class the source has a place for.
fn source_span(lcs: &[&LibraryClass], call: &Call, total: usize) -> Span {
    let real = |span: Span| (!span.is_synthetic()).then_some(span);
    let declared = |m: &MethodDef| real(m.name_span).or_else(|| {
        let mut first = None;
        each_expr(&m.body, &mut |e| first = first.or_else(|| real(e.span)));
        first
    });
    let caller = call.caller.as_ref().and_then(|(name, class_side)| {
        lcs.iter().flat_map(|lc| lc.methods()).find(|m| m.name.as_str() == name && (m.receiver == MethodReceiver::Class) == *class_side)
    });
    if let Some(m) = caller {
        let mut sends = Vec::new();
        each_expr(&m.body, &mut |e| {
            if matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == call.method) {
                sends.push(e.span);
            }
        });
        let site = if sends.len() == total { sends.get(call.nth).copied().and_then(real) } else { None };
        if let Some(span) = site.or_else(|| declared(m)) {
            return span;
        }
    }
    let method = lcs.iter().flat_map(|lc| lc.methods()).find_map(declared);
    method.or_else(|| lcs.iter().find_map(|lc| lc.source_span())).unwrap_or_else(Span::synthetic)
}

fn each_expr<'a>(expr: &'a Expr, f: &mut impl FnMut(&'a Expr)) {
    fn walk<'a>(expr: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
        f(expr);
        expr.node.for_each_child(&mut |child| walk(child, f));
    }
    walk(expr, f);
}

struct Reader<'i> {
    index: &'i Index,
    mixed_in: &'i HashSet<String>,
    text: &'i str,
    owner: String,
    caller: Option<(String, bool)>,
    /// Inside `class << self`.
    singleton: bool,
    /// Blocks around the call that may run on another `self`.
    other_self: usize,
    /// Names the method around the call tests for (`respond_to?(:root)`), which it may call only where they are answered.
    tested: HashSet<String>,
    counts: HashMap<(String, (String, bool), String), usize>,
    found: Vec<Call>,
}

fn text_of(id: &ruby_prism::ConstantId<'_>) -> String {
    String::from_utf8_lossy(id.as_slice()).to_string()
}

impl<'i> Reader<'i> {
    fn new(index: &'i Index, mixed_in: &'i HashSet<String>, text: &'i str) -> Self {
        Reader {
            index,
            mixed_in,
            text,
            owner: String::new(),
            caller: None,
            singleton: false,
            other_self: 0,
            tested: HashSet::default(),
            counts: HashMap::default(),
            found: Vec::new(),
        }
    }

    fn body(&mut self, path: &ruby_prism::Node<'_>, body: Option<ruby_prism::Node<'_>>) {
        let (Some(name), Some(body)) = (const_text(path), body) else { return };
        let owner = qualify(&self.owner, &name);
        let owner = std::mem::replace(&mut self.owner, owner);
        let caller = self.caller.take();
        let singleton = std::mem::replace(&mut self.singleton, false);
        self.visit(&body);
        (self.owner, self.caller, self.singleton) = (owner, caller, singleton);
    }

    /// The module or class a call goes to, where the text says: a constant, or the module whose singleton method makes it.
    fn target(&self, call: &ruby_prism::CallNode<'_>) -> Option<String> {
        let own = || {
            let on_module = matches!(self.caller, Some((_, true))) && self.index.is_module(&self.owner);
            // Not a concern's: its class methods are written into each class that includes it, which may answer them.
            (on_module && self.other_self == 0 && !self.mixed_in.contains(&self.owner)).then(|| self.owner.clone())
        };
        match call.receiver() {
            None => own(),
            Some(r) if r.as_self_node().is_some() => own(),
            Some(r) => self.index.constant(&const_text(&r)?, &self.owner),
        }
    }

    fn problem(&self, target: &str, method: &str, call: &ruby_prism::CallNode<'_>) -> Option<String> {
        // Only a missing method: a `respond_to?` says nothing of the arguments.
        if !self.tested.contains(method) && self.index.is_module(target) && self.index.defines(target, method, true) == Lookup::Missing {
            return Some(format!("`{target}.{method}` is called, but the emitted Ruby defines no such method"));
        }
        self.index.refuses(target, method, Given::of(call)?)
    }
}

impl<'pr> Visit<'pr> for Reader<'_> {
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        self.body(&node.constant_path(), node.body());
    }

    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        self.body(&node.constant_path(), node.body());
    }

    fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
        let Some(body) = node.body() else { return };
        let singleton = std::mem::replace(&mut self.singleton, node.expression().as_self_node().is_some());
        self.visit(&body);
        self.singleton = singleton;
    }

    fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
        let on_self = self.singleton || node.receiver().is_some_and(|r| r.as_self_node().is_some());
        let caller = self.caller.replace((text_of(&node.name()), on_self));
        let mut tests = Tests(HashSet::default());
        ruby_prism::visit_def_node(&mut tests, node);
        let tested = std::mem::replace(&mut self.tested, tests.0);
        ruby_prism::visit_def_node(self, node);
        (self.caller, self.tested) = (caller, tested);
    }

    /// `defined?(X.y)` asks, and calls nothing that may be missing.
    fn visit_defined_node(&mut self, _: &ruby_prism::DefinedNode<'pr>) {}

    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let method = text_of(&node.name());
        let mut nth = 0;
        if let Some(caller) = &self.caller {
            let count = self.counts.entry((self.owner.clone(), caller.clone(), method.clone())).or_default();
            nth = *count;
            *count += 1;
        }
        if let Some(target) = self.target(node)
            && let Some(problem) = self.problem(&target, &method, node)
        {
            let start = node.message_loc().unwrap_or_else(|| node.location()).start_offset();
            let line = self.text.as_bytes()[..start].iter().filter(|b| **b == b'\n').count() + 1;
            self.found.push(Call { owner: self.owner.clone(), caller: self.caller.clone(), nth, target, method: method.clone(), line, problem });
        }
        // `Class.new { … }`, `instance_exec(…) { … }`: the block's bare calls are another object's.
        let other_self = node.block().is_some_and(|b| b.as_block_node().is_some())
            && matches!(
                method.as_str(),
                "new" | "define" | "instance_eval" | "instance_exec" | "class_eval" | "class_exec" | "module_eval" | "module_exec" | "define_method" | "define_singleton_method"
            );
        if let Some(receiver) = node.receiver() {
            self.visit(&receiver);
        }
        if let Some(arguments) = node.arguments() {
            self.visit_arguments_node(&arguments);
        }
        if let Some(block) = node.block() {
            self.other_self += usize::from(other_self);
            self.visit(&block);
            self.other_self -= usize::from(other_self);
        }
    }
}

/// The method names a body asks `respond_to?` or `defined?` about.
struct Tests(HashSet<String>);

impl<'pr> Visit<'pr> for Tests {
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        if matches!(node.name().as_slice(), b"respond_to?" | b"method_defined?")
            && let Some(name) = node.arguments().and_then(|a| a.arguments().iter().next())
        {
            if let Some(sym) = name.as_symbol_node() {
                self.0.insert(String::from_utf8_lossy(sym.unescaped()).to_string());
            } else if let Some(text) = name.as_string_node() {
                self.0.insert(String::from_utf8_lossy(text.unescaped()).to_string());
            }
        }
        ruby_prism::visit_call_node(self, node);
    }

    fn visit_defined_node(&mut self, node: &ruby_prism::DefinedNode<'pr>) {
        if let Some(call) = node.value().as_call_node() {
            self.0.insert(text_of(&call.name()));
        }
    }
}

impl Index {
    /// The modules a class or module of the tree includes.
    fn mixed_in(&self) -> HashSet<String> {
        self.classes
            .values()
            .flat_map(|c| c.includes.iter().filter_map(|m| self.resolve(m, &c.namespace)))
            .map(|(key, _)| key.to_string())
            .collect()
    }

    /// The class or module `name` means in the body of `owner`: the nearest
    /// enclosing one, unless an ancestor of `owner` or a constant that is no
    /// class may be what Ruby finds first.
    fn constant(&self, name: &str, owner: &str) -> Option<String> {
        let rooted = name.starts_with("::");
        let name = name.trim_start_matches("::");
        let mut scope = if rooted { String::new() } else { owner.to_string() };
        loop {
            let candidate = qualify(&scope, name);
            if self.values.contains(&candidate) {
                return None;
            }
            if self.classes.contains_key(&candidate) {
                return (scope == owner || rooted || !self.inherits_constant(owner, name)).then_some(candidate);
            }
            match scope.rfind("::") {
                Some(i) => scope.truncate(i),
                None if !scope.is_empty() => scope.clear(),
                None => return None,
            }
        }
    }

    /// Whether an ancestor of `class` the tree holds has a constant of
    /// `name`'s first segment, which Ruby finds before a top-level one.
    fn inherits_constant(&self, class: &str, name: &str) -> bool {
        let head = name.split("::").next().unwrap_or(name);
        let mut todo = vec![class.to_string()];
        let mut seen = HashSet::default();
        while let Some(key) = todo.pop() {
            let Some(info) = self.classes.get(&key) else { continue };
            if !seen.insert(key) {
                continue;
            }
            for ancestor in info.parent.iter().chain(&info.includes) {
                let Some((held, _)) = self.resolve(ancestor, &info.namespace) else { continue };
                let inner = qualify(held, head);
                if self.classes.contains_key(&inner) || self.values.contains(&inner) {
                    return true;
                }
                todo.push(held.to_string());
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    /// What the text of `src` shows, in the order it is written.
    fn findings(src: &str) -> Vec<String> {
        let classes = crate::ingest::ingest_library_classes(src.as_bytes(), "a.rb").expect("ingest");
        let files = [("a.rb".to_string(), src.to_string())];
        super::findings(&super::Index::of(&files), &classes, &files).into_iter().map(|d| d.message).collect()
    }

    #[test]
    fn a_call_on_a_module_that_defines_nothing_for_it_is_reported() {
        let found = findings("module Helpers\n  def self.a\n    1\n  end\nend\n\nclass Page\n  def show\n    Helpers.a\n    Helpers.b\n  end\nend\n");
        assert_eq!(found, ["`Helpers.b` is called, but the emitted Ruby defines no such method (a.rb:10)"]);
    }

    #[test]
    fn a_modules_own_singleton_method_calls_its_singleton_side() {
        let found = findings("module View\n  def self.show\n    title\n    missing(1)\n  end\n\n  def self.title\n    1\n  end\nend\n");
        assert_eq!(found, ["`View.missing` is called, but the emitted Ruby defines no such method (a.rb:4)"]);
    }

    #[test]
    fn a_concerns_instance_method_calls_its_includer() {
        assert!(findings("module Titled\n  def label\n    title\n  end\nend\n").is_empty());
    }

    #[test]
    fn a_concerns_class_method_calls_the_class_that_includes_it() {
        let module = "module Stepped\n  def self.step(name)\n    steps << name\n  end\nend\n";
        assert_eq!(findings(module).len(), 1);
        assert!(findings(&format!("{module}\nclass Publish\n  include Stepped\nend\n")).is_empty());
    }

    #[test]
    fn a_kernel_conversion_answers_in_a_singleton_method() {
        assert!(findings("module Money\n  def self.of(text)\n    BigDecimal(text)\n  end\nend\n").is_empty());
    }

    #[test]
    fn a_module_that_extends_itself_answers_its_instance_methods() {
        let found = findings("module Shouter\n  extend self\n\n  def shout\n    1\n  end\nend\n\nclass Page\n  def show\n    Shouter.shout\n    Shouter.whisper\n  end\nend\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("`Shouter.whisper`"), "{found:?}");
    }

    #[test]
    fn a_tested_call_and_a_block_on_another_self_are_left_alone() {
        let found = findings("module View\n  def self.show\n    View.respond_to?(:root) ? View.root : nil\n    Class.new do\n      setting\n    end\n  end\nend\n");
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_nearer_constant_that_is_no_class_is_not_the_outer_module() {
        let found = findings("module Image\n  def self.a\n    1\n  end\nend\n\nclass Page\n  Image = [1].freeze\n\n  def show\n    Image.first\n  end\nend\n");
        assert!(found.is_empty(), "{found:?}");
    }

    fn refused(def: &str, call: &str) -> Vec<String> {
        findings(&format!("module Routes\n  {def}\nend\n\nclass Page\n  def show(list, opts)\n    Routes.{call}\n  end\nend\n"))
    }

    #[test]
    fn a_call_with_too_few_or_too_many_arguments_is_reported() {
        let def = "def self.topic(board, id, anchor = nil)\n    board\n  end";
        assert_eq!(refused(def, "topic(1)"), ["`Routes.topic` is given 1 argument, but the emitted `topic` takes 2..3 (a.rb:9)"]);
        assert_eq!(refused(def, "topic(1, 2, 3, 4)").len(), 1);
        assert!(refused(def, "topic(1, 2)").is_empty());
        assert!(refused(def, "topic(1, 2, 3)").is_empty());
    }

    #[test]
    fn keywords_a_method_does_not_take_are_one_hash() {
        let positional = "def self.topic(board, id)\n    board\n  end";
        assert_eq!(
            refused(positional, "topic(board: 1, id: 2)"),
            ["`Routes.topic` is given 1 argument, its keywords read as one Hash, but the emitted `topic` takes 2 (a.rb:9)"]
        );
        assert!(refused(positional, "topic(1, id: 2)").is_empty());
        let keywords = "def self.topic(board, id: 1)\n    board\n  end";
        assert!(refused(keywords, "topic(1, id: 2)").is_empty());
        assert_eq!(refused(keywords, "topic(id: 2)").len(), 1);
    }

    #[test]
    fn a_count_the_text_does_not_say_is_left_alone() {
        let def = "def self.topic(board, id)\n    board\n  end";
        assert!(refused(def, "topic(*list)").is_empty());
        assert!(refused(def, "topic(**opts)").is_empty());
        assert!(refused("def self.topic(*ids)\n    ids\n  end", "topic(1, 2, 3)").is_empty());
    }

    #[test]
    fn new_takes_what_the_nearest_initialize_takes() {
        let src = "class Base\n  def initialize(a, b)\n    @a = a\n  end\nend\n\nclass Name < Base\nend\n\nclass Page\n  def show\n    Name.new(1, 2)\n    Name.new(1)\n  end\nend\n";
        assert_eq!(findings(src), ["`Name.new` is given 1 argument, but the emitted `initialize` takes 2 (a.rb:13)"]);
        let own_new = src.replace("class Name < Base\n", "class Name < Base\n  def self.new(a)\n    a\n  end\n");
        assert_eq!(findings(&own_new).len(), 1, "the two-argument call is now the wrong one");
    }

    #[test]
    fn a_singleton_definition_answers_before_the_one_extend_self_adds() {
        let found = refused("extend self\n\n  def self.topic(a)\n    a\n  end\n\n  def topic(a, b)\n    b\n  end", "topic(1)");
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_definer_the_body_calls_may_replace_an_ancestors_method() {
        let src = |call: &str| {
            format!("module Macro\n  def configure\n    define_singleton_method(:value) do |a, b|\n      b\n    end\n  end\n\n  def value(a)\n    a\n  end\nend\n\nclass Base\n  extend Macro\nend\n\nclass Foo < Base\n{call}end\n\nclass Page\n  def show\n    Foo.value(1, 2)\n  end\nend\n")
        };
        assert!(findings(&src("  configure\n")).is_empty());
        assert_eq!(findings(&src("")).len(), 1);
    }

    #[test]
    fn two_mixins_that_both_answer_are_left_alone() {
        let src = |included: &str| {
            format!("module One\n  def initialize(a)\n    @a = a\n  end\nend\n\nmodule Two\n  def initialize(a, b)\n    @b = b\n  end\nend\n\nclass Built\n{included}end\n\nclass Page\n  def show\n    Built.new(1, 2)\n  end\nend\n")
        };
        assert!(findings(&src("  include One\n  include Two\n")).is_empty());
        assert_eq!(findings(&src("  include One\n")).len(), 1);
    }

    #[test]
    fn a_prepended_module_may_answer_before_the_class() {
        let src = |body: &str| {
            format!("module Wide\n  def initialize(a, b)\n    @b = b\n  end\nend\n\nclass Built\n{body}  def initialize(a)\n    @a = a\n  end\nend\n\nclass Page\n  def show\n    Built.new(1, 2)\n  end\nend\n")
        };
        assert!(findings(&src("  prepend Wide\n\n")).is_empty());
        assert_eq!(findings(&src("")).len(), 1);
    }

    #[test]
    fn a_reopened_class_new_answers_every_new() {
        let src = "class Foo\n  def initialize(a)\n    @a = a\n  end\nend\n\nclass Page\n  def show\n    Foo.new\n  end\nend\n";
        assert_eq!(findings(src).len(), 1);
        assert!(findings(&format!("class Class\n  def new(*args)\n    args\n  end\nend\n\n{src}")).is_empty());
    }

    #[test]
    fn a_respond_to_test_does_not_vouch_for_the_arguments() {
        let src = |call: &str| format!("module Checked\n  def self.value(a, b)\n    b\n  end\nend\n\nclass Page\n  def show\n    {call}\n  end\nend\n");
        assert_eq!(findings(&src("Checked.value(1) if Checked.respond_to?(:value)")).len(), 1);
        assert!(findings(&src("Checked.gone(1) if Checked.respond_to?(:gone)")).is_empty());
    }

    #[test]
    fn a_blocks_other_self_does_not_cover_the_calls_arguments() {
        let found = findings("module View\n  def self.show\n    Class.new(missing) do\n      setting\n    end\n  end\nend\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("`View.missing`"), "{found:?}");
    }

    #[test]
    fn a_class_body_call_is_placed_in_its_file_without_any_method() {
        let src = "module Helpers\n  def self.a\n    1\n  end\nend\n\nmodule Holder\n  VALUE = Helpers.missing\nend\n";
        let classes = crate::ingest::ingest_library_classes(src.as_bytes(), "a.rb").expect("ingest");
        let files = [("a.rb".to_string(), src.to_string())];
        let found = super::findings(&super::Index::of(&files), &classes, &files);
        assert_eq!(found.len(), 1);
        assert!(!found[0].span.is_synthetic());
    }

    #[test]
    fn a_module_named_past_ascii_is_read() {
        assert_eq!(findings("module A\u{301}\n  def self.run\n    missing\n  end\nend\n").len(), 1);
    }

    #[test]
    fn a_file_is_read_only_if_it_opens_one_of_the_classes() {
        let names = super::HashSet::from_iter(["Page"]);
        assert!(super::opens_one_of("class Page\nend\n", &names));
        assert!(super::opens_one_of("  class ::Admin::Page < Base\n", &names));
        assert!(super::opens_one_of("module\n  Page\n", &names));
        assert!(super::opens_one_of("module # note\n  Page\n", &names));
        assert!(super::opens_one_of("module \\\n  Page\n", &names));
        assert!(!super::opens_one_of("class PageList\n  Page.new\nend\n", &names));
    }
}
