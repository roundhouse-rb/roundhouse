//! RSpec spec-file ingestion: every `*_spec.rb` file under a folder that
//! `roundhouse.yml` lists in `test_paths` (`spec/models`, `spec/lib`, ...).
//!
//! RSpec's own model (`RSpec::Core::ExampleGroup`) is what this mirrors:
//! every `describe`/`context` is a subclass of the group around it, `let`
//! is a memoized instance method on that subclass (an inner `let`
//! overrides an outer one), `before` hooks run outer to inner, and every
//! example runs on a fresh instance. Ruby has no anonymous nesting in the
//! emitted test tree, so each group that owns examples becomes one
//! `TestModule` that carries what RSpec would give its examples: the lets
//! of the whole ancestor chain, every enclosing `before` hook in order,
//! the helper `def`s. Everything after ingest (analysis, the shared
//! lowering, `inline_assertions`, the per-target test emit) then serves a
//! spec exactly as it serves a Minitest file.
//!
//! Expectations are read into the assertion vocabulary the test lowering
//! already inlines: `expect(a).to eq(b)` is `assert(a == b)`, with RSpec's
//! own operand order (`eq` is `actual == expected`) and evaluation order
//! (the actual value first).
//!
//! The supported subset, everything else refused by name (an error in
//! strict mode, a survey gap with `--continue`):
//!
//! - groups: `RSpec.describe` / `describe` / `context`, with a constant,
//!   a string, or both, and `type:` metadata (or the type
//!   `infer_spec_type_from_file_location!` gives the folder), except the
//!   types rspec-rails adds behavior to that is not read (`REFUSED_TYPES`);
//! - the helper files (`SpecConfig`): `RSpec.configure` hooks, includes of
//!   `spec/support` modules, inert settings, top-level helper methods;
//! - `let`, `let!`, `subject`, `subject(:name)`, `described_class`, the
//!   implicit `subject` (`described_class.new`);
//! - `before` and `after`, bare or `(:each)` / `(:example)`;
//! - `it` / `specify` / `example` with a block; `xit` and block-less
//!   examples are pending in RSpec, so they are not tests here either;
//! - `each` over a literal Array or Hash of plain literals around examples;
//! - helper `def`s in a group body;
//! - `expect(x).to` / `not_to` / `to_not` and `is_expected.to` with `eq`,
//!   `eql`, `equal`, `be(x)`, `be_nil`, `be_truthy`, `be_falsey`, `be_a` /
//!   `be_an` / `be_kind_of` / `be_a_kind_of`, `be_instance_of` /
//!   `be_an_instance_of`, `be_<predicate>`, `have_<predicate>` and
//!   `include` of plain values;
//! - `expect { }.to raise_error` (any `Exception`, a class, a literal
//!   message, or both), `not_to raise_error`, and `change { value }` /
//!   `change(receiver, :message)` bare or with `by`, `by_at_least`,
//!   `by_at_most`, `from`, `to`;
//! - on a request spec's `response`: `have_http_status`, `redirect_to`,
//!   and the `Rack::Response::Helpers` status predicates (`be_successful`);
//! - rspec-mocks read into Mocha chains for `lower::mocha` (`allow` /
//!   `expect(...).to receive`, counts, `with` and its common argument
//!   matchers, `and_return` / `and_raise` / `and_yield`, `receive_messages`,
//!   `*_any_instance_of`, `double` / `instance_double` as `stub`).

use crate::det::HashMap;

use ruby_prism::Node;

use crate::ingest::prism_api::PrismLocation;

use crate::dialect::{AccessorKind, LibraryClass, MethodDef, MethodReceiver, MethodVisibility, Test, TestModule};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, IrHint, LValue, Literal};
use crate::lower::test_module_to_library::sanitize_test_name;
use crate::span::Span;
use crate::{ClassId, Symbol};

use super::expr::ingest_expr;
use super::library_class::ingest_library_method;
use super::test::{literal_each, loop_bindings, shared_mutation, test_name, LoopParam};
use super::util::{constant_id_str, constant_path_of, flatten_statements, node_span};
use super::{IngestError, IngestResult};

/// Every example group in the file that owns examples, each as its own
/// `TestModule`, outer groups first. A file with no example group (a
/// support file under a listed folder) gives none.
pub fn ingest_spec_files(source: &[u8], file: &str) -> IngestResult<Vec<TestModule>> {
    ingest_spec_files_with(source, file, &SpecConfig::default())
}

/// `ingest_spec_files` under the suite's helper configuration
/// (`spec/rails_helper.rb`, `spec/spec_helper.rb`, `spec/support/`).
pub fn ingest_spec_files_with(source: &[u8], file: &str, config: &SpecConfig) -> IngestResult<Vec<TestModule>> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, file);
    let root = result.node();
    let mut reader = Reader {
        config,
        file,
        source,
        prefix: file_prefix(file),
        modules: Vec::new(),
        module_names: HashMap::default(),
    };
    let Some(program) = root.as_program_node() else { return Ok(Vec::new()) };
    for stmt in program.statements().body().iter() {
        if let Some(call) = stmt.as_call_node() {
            if is_top_level_group(&call) {
                reader.group(&call, &[])?;
                continue;
            }
            // `require "rails_helper"` and friends: the spec helper is not
            // read yet, so nothing it configures reaches the examples.
            let name = constant_id_str(&call.name());
            if call.receiver().is_none() && matches!(name, "require" | "require_relative") {
                continue;
            }
        }
        reader.refuse(&stmt, "statement outside an example group in a spec file")?;
    }
    Ok(reader.modules)
}

/// Whether `source` is an RSpec file: one of its top-level statements is
/// an example group (`RSpec.describe` / `describe ... do`) or an
/// `RSpec.shared_*` definition.
pub fn is_rspec_source(source: &[u8]) -> bool {
    let result = super::prism::parse_silent(source);
    let root = result.node();
    let Some(program) = root.as_program_node() else { return false };
    program.statements().body().iter().any(|stmt| {
        let Some(call) = stmt.as_call_node() else { return false };
        is_top_level_group(&call)
            || call.receiver().and_then(|r| constant_path_of(&r)).is_some_and(|p| p == ["RSpec"])
    })
}

/// `RSpec.describe ... do` or a bare top-level `describe ... do`.
fn is_top_level_group(call: &ruby_prism::CallNode<'_>) -> bool {
    if constant_id_str(&call.name()) != "describe" || call.block().is_none() {
        return false;
    }
    match call.receiver() {
        None => true,
        Some(recv) => constant_path_of(&recv).is_some_and(|p| p == ["RSpec"]),
    }
}

/// What a spec's location under `spec/` contributes to its module names:
/// `spec/models/article_spec.rb` is `ModelsArticle`. File paths are unique,
/// so two files that both `describe Article` still give two classes.
fn file_prefix(file: &str) -> String {
    let path = std::path::Path::new(file);
    let parts: Vec<String> = path.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let after_spec = match parts.iter().rposition(|p| p == "spec") {
        Some(i) => parts[i + 1..].to_vec(),
        None => parts.last().cloned().into_iter().collect(),
    };
    after_spec
        .iter()
        .map(|p| p.strip_suffix(".rb").unwrap_or(p))
        .map(|p| p.strip_suffix("_spec").unwrap_or(p))
        .map(|p| camel_words(p))
        .collect()
}

/// `"without a title"` -> `WithoutATitle`, `"#full_name"` -> `FullName`.
fn camel_words(text: &str) -> String {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            let first = chars.next().unwrap().to_ascii_uppercase();
            std::iter::once(first).chain(chars).collect::<String>()
        })
        .collect()
}

/// The spec types refused: rspec-rails (or, for `generator`, the gem that
/// serves its folder) gives their examples behavior this reader does not.
/// `request` is an integration test with the request helpers. Any other
/// type is a plain test case: `job`, whose rspec-rails group adds nothing
/// of its own, and one only the suite names (`type: :service`), which is
/// metadata for its helper's filters.
const REFUSED_TYPES: [&str; 10] =
    ["channel", "controller", "feature", "generator", "helper", "mailbox", "mailer", "routing", "system", "view"];

/// The test case a module is written against: `request` when its group or one around it is a request group.
fn parent_for(request: bool) -> ClassId {
    ClassId(Symbol::from(if request { "ActionDispatch::IntegrationTest" } else { "ActiveSupport::TestCase" }))
}

/// rspec-rails' `infer_spec_type_from_file_location!`: the type a spec
/// gets from the folder under `spec/` it sits in.
fn inferred_type(file: &str) -> Option<&'static str> {
    let path = file.replace('\\', "/");
    // Not the first `spec/<dir>/` in the path: each mapping's `||=` runs in DIRECTORY_MAPPINGS' order (rspec-rails
    // 8.0.2), so `spec/requests/x/spec/models/` is a model spec, and its pattern is an unanchored match.
    DIRECTORY_MAPPINGS
        .iter()
        .find(|(_, dirs)| dirs.iter().any(|dir| path.contains(&format!("spec/{dir}/"))))
        .map(|(ty, _)| *ty)
}

const DIRECTORY_MAPPINGS: [(&str, &[&str]); 13] = [
    ("channel", &["channels"]),
    ("controller", &["controllers"]),
    ("generator", &["generator"]),
    ("helper", &["helpers"]),
    ("job", &["jobs"]),
    ("mailer", &["mailers"]),
    ("model", &["models"]),
    ("request", &["requests", "integration", "api"]),
    ("routing", &["routing"]),
    ("view", &["views"]),
    ("feature", &["features"]),
    ("system", &["system"]),
    ("mailbox", &["mailboxes"]),
];

/// What the expectation reader needs besides the expression.
struct Ctx<'a> {
    /// The constant the innermost group describes, for `described_class`.
    described: Option<&'a [String]>,
    /// Matchers the suite defines itself (`RSpec::Matchers.define`).
    custom_matchers: &'a [String],
    /// A bare `response` is the integration session's last response (a
    /// request spec that defines no `response` of its own).
    session_response: bool,
    /// `webmock/rspec` gives the examples `stub_request`.
    webmock: bool,
}

/// One example group on the way down: what it adds to the groups around it.
#[derive(Clone)]
struct Frame {
    /// The words this group adds to the module name (`WithoutATitle`).
    name_part: String,
    /// The constant the group describes, when it names one.
    described: Option<Vec<String>>,
    spec_type: Option<String>,
    /// `let` / `subject` definitions in declaration order: name, body, span.
    lets: Vec<(String, Expr, Span)>,
    /// This group's `before` hooks and `let!` calls, in declaration order.
    hooks: Vec<Expr>,
    /// This group's `after` hooks, in declaration order.
    afters: Vec<Expr>,
    defs: Vec<MethodDef>,
}

struct Reader<'a> {
    config: &'a SpecConfig,
    file: &'a str,
    source: &'a [u8],
    prefix: String,
    modules: Vec<TestModule>,
    module_names: HashMap<String, usize>,
}

impl Reader<'_> {
    /// Refuse a construct: an error in strict mode, a survey gap (and the
    /// construct skipped) with `--continue`.
    fn refuse(&self, node: &Node<'_>, what: &str) -> IngestResult<()> {
        super::survey::continue_or_fail(self.unsupported(node, what))
    }

    fn unsupported(&self, node: &Node<'_>, what: &str) -> IngestError {
        IngestError::Unsupported {
            file: self.file.into(),
            message: format!("RSpec: {what} is not supported (line {})", self.line(node)),
        }
    }

    fn line(&self, node: &Node<'_>) -> usize {
        let offset = node.location().start_offset().min(self.source.len());
        1 + self.source[..offset].iter().filter(|b| **b == b'\n').count()
    }

    fn text(&self, node: &Node<'_>) -> String {
        let loc = node.location();
        String::from_utf8_lossy(&self.source[loc.start_offset()..loc.end_offset()]).into_owned()
    }

    /// Read one example group, then the groups nested in it. Lets, hooks
    /// and defs anywhere in a group's body apply to every example in it,
    /// whichever comes first in the source (they are methods and hooks
    /// of the group's class), so the whole body is read before a nested
    /// group is.
    fn group(&mut self, call: &ruby_prism::CallNode<'_>, outer: &[Frame]) -> IngestResult<()> {
        let call_node = call.as_node();
        let Some(mut frame) = self.group_header(call, outer)? else { return Ok(()) };
        let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
            return self.refuse(&call_node, "an example group without a block");
        };
        if block.parameters().is_some() {
            return self.refuse(&call_node, "block parameters on an example group");
        }
        let owner = ClassId(Symbol::from("RSpecGroup"));
        let mut examples: Vec<(String, Node<'_>, ExampleBody<'_>)> = Vec::new();
        let mut children = Vec::new();
        let mut refused = false;
        let stmts = block.body().map(flatten_statements).unwrap_or_default();
        for stmt in &stmts {
            if let Some(def) = stmt.as_def_node() {
                // The test's own hooks: RSpec has none by these names.
                if matches!(constant_id_str(&def.name()), "setup" | "teardown") {
                    self.refuse(stmt, &format!("`def {}` in an example group", constant_id_str(&def.name())))?;
                    refused = true;
                    continue;
                }
                frame.defs.retain(|d| d.name.as_str() != constant_id_str(&def.name()));
                frame.defs.push(ingest_library_method(&def, &owner, self.file)?);
                continue;
            }
            let Some(item) = stmt.as_call_node() else {
                self.refuse(stmt, "this statement in an example group")?;
                refused = true;
                continue;
            };
            let name = constant_id_str(&item.name());
            if item.receiver().is_some() {
                refused |= !self.example_loop(&item, &mut examples)?;
                continue;
            }
            let ok = match name {
                "describe" | "context" => {
                    children.push(item);
                    true
                }
                "let" | "let!" => self.read_let(&item, &mut frame, name == "let!")?,
                "subject" => self.read_subject(&item, &mut frame)?,
                "before" => self.read_hook(&item, &mut frame, "before")?,
                "after" => self.read_hook(&item, &mut frame, "after")?,
                "it" | "specify" | "example" => match self.example(&item, &[])? {
                    Some((desc, body)) => {
                        examples.push((desc, item.as_node(), body));
                        true
                    }
                    None => false,
                },
                // Pending in RSpec: reported, never run, never a pass.
                "xit" | "xspecify" | "xexample" | "xdescribe" | "xcontext" => true,
                _ => {
                    self.refuse(stmt, &format!("`{name}` in an example group"))?;
                    false
                }
            };
            refused |= !ok;
        }
        // In survey mode a refused group-level item leaves the group's
        // examples without something they may need; none of them is
        // claimed to run.
        if refused {
            return Ok(());
        }
        let mut chain: Vec<Frame> = outer.to_vec();
        chain.push(frame);
        if !examples.is_empty() {
            self.emit(&chain, examples)?;
        }
        for child in children {
            self.group(&child, &chain)?;
        }
        Ok(())
    }

    /// The group's arguments: an optional constant, an optional string,
    /// an optional `type:`. `None` when the header was refused (survey).
    fn group_header(
        &self,
        call: &ruby_prism::CallNode<'_>,
        outer: &[Frame],
    ) -> IngestResult<Option<Frame>> {
        let node = call.as_node();
        let mut described = None;
        let mut words = Vec::new();
        let mut spec_type = None;
        let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        for arg in &args {
            if let Some(path) = constant_path_of(arg) {
                if described.is_some() || !words.is_empty() {
                    self.refuse(&node, "a constant after the first group argument")?;
                    return Ok(None);
                }
                words.push(path.join(""));
                described = Some(path);
            } else if let Some(s) = arg.as_string_node() {
                words.push(camel_words(&String::from_utf8_lossy(s.unescaped())));
            } else if let Some(hash) = arg.as_keyword_hash_node() {
                for element in hash.elements().iter() {
                    let Some(assoc) = element.as_assoc_node() else {
                        self.refuse(&node, "a splat in example group metadata")?;
                        return Ok(None);
                    };
                    let key = assoc.key().as_symbol_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned());
                    let value = symbol_or_string(&assoc.value());
                    match (key.as_deref(), value.as_deref()) {
                        (Some("type"), Some(t)) if !REFUSED_TYPES.contains(&t) => spec_type = Some(t.to_string()),
                        _ => {
                            self.refuse(&node, &format!("example group metadata `{}`", self.text(&element)))?;
                            return Ok(None);
                        }
                    }
                }
            } else {
                self.refuse(&node, &format!("example group argument `{}`", self.text(arg)))?;
                return Ok(None);
            }
        }
        // `describe` inside a group may name a method (`"#title"`) or a
        // new subject; only a constant replaces the described class.
        let described = described.or_else(|| outer.iter().rev().find_map(|f| f.described.clone()));
        Ok(Some(Frame {
            name_part: words.concat(),
            described,
            spec_type,
            lets: Vec::new(),
            hooks: Vec::new(),
            afters: Vec::new(),
            defs: Vec::new(),
        }))
    }

    /// `let(:name) { body }` / `let!(:name) { body }`. `let!` is the `let`
    /// plus a call at its declaration point among the group's hooks.
    fn read_let(&self, call: &ruby_prism::CallNode<'_>, frame: &mut Frame, bang: bool) -> IngestResult<bool> {
        let node = call.as_node();
        let Some(name) = single_symbol_arg(call) else {
            self.refuse(&node, "a `let` whose argument is not one symbol")?;
            return Ok(false);
        };
        let Some(body) = self.block_body(call, "let")? else { return Ok(false) };
        if !self.let_name_is_free(&node, &name)? {
            return Ok(false);
        }
        let span = node_span(&node, self.file);
        frame.lets.push((name.clone(), body, span));
        if bang {
            frame.hooks.push(self_call(&name, span));
        }
        Ok(true)
    }

    /// `subject { body }` or `subject(:name) { body }`. The named form
    /// defines both `name` and `subject`, the same memoized value.
    fn read_subject(&self, call: &ruby_prism::CallNode<'_>, frame: &mut Frame) -> IngestResult<bool> {
        let node = call.as_node();
        let name = match call.arguments() {
            None => None,
            Some(_) => match single_symbol_arg(call) {
                Some(n) => Some(n),
                None => {
                    self.refuse(&node, "a `subject` whose argument is not one symbol")?;
                    return Ok(false);
                }
            },
        };
        let Some(body) = self.block_body(call, "subject")? else { return Ok(false) };
        let span = node_span(&node, self.file);
        match name {
            None => frame.lets.push(("subject".into(), body, span)),
            Some(name) => {
                if !self.let_name_is_free(&node, &name)? {
                    return Ok(false);
                }
                frame.lets.push((name.clone(), body, span));
                frame.lets.push(("subject".into(), self_call(&name, span), span));
            }
        }
        Ok(true)
    }

    /// A let name that would become a `def test_*` is a test to the
    /// runner, and RSpec allows it; refused until it is renamed.
    fn let_name_is_free(&self, node: &Node<'_>, name: &str) -> IngestResult<bool> {
        if name.starts_with("test_") {
            self.refuse(node, &format!("a `let` named `{name}` (it would run as a test)"))?;
            return Ok(false);
        }
        Ok(true)
    }

    /// `before` / `after` with a block, bare or `(:each)` / `(:example)`.
    /// A hook that runs once per group (`:all`, `:context`) is refused:
    /// every example here runs on a fresh instance, as `:each` hooks need.
    fn read_hook(&self, call: &ruby_prism::CallNode<'_>, frame: &mut Frame, kind: &str) -> IngestResult<bool> {
        let node = call.as_node();
        if call.arguments().is_some() && !matches!(single_symbol_arg(call).as_deref(), Some("each" | "example")) {
            self.refuse(&node, &format!("`{}`", self.text(&node).lines().next().unwrap_or_default()))?;
            return Ok(false);
        }
        let Some(body) = self.block_body(call, kind)? else { return Ok(false) };
        // The body becomes a method's (setup/teardown): a bare `next`/`break` there does not parse, and a `return` skips the rest.
        if jumps(&body) {
            self.refuse(&node, &format!("`next`, `break` or `return` in a `{kind}` hook"))?;
            return Ok(false);
        }
        if kind == "after" {
            frame.afters.push(body);
        } else {
            frame.hooks.push(body);
        }
        Ok(true)
    }

    /// The examples of `[1, 2].each do |n| it "doubles #{n}" ... end`, one
    /// per element, as RSpec declares them when the group's body runs the
    /// loop. The loops `ingest::test` unrolls in a test class, holding only
    /// examples: a `let` or hook there would be the group's, last element
    /// winning. `false` when the call was refused (survey mode).
    fn example_loop<'pr>(
        &self,
        call: &ruby_prism::CallNode<'pr>,
        examples: &mut Vec<(String, Node<'pr>, ExampleBody<'pr>)>,
    ) -> IngestResult<bool> {
        let node = call.as_node();
        let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
            self.refuse(&node, &format!("`{}` in an example group", self.text(&node)))?;
            return Ok(false);
        };
        let rows = match literal_each(call, &block) {
            Ok(rows) => rows,
            Err(why) => {
                self.refuse(&node, &format!("`{}` in an example group ({why})", self.text(&node)))?;
                return Ok(false);
            }
        };
        let stmts = block.body().map(flatten_statements).unwrap_or_default();
        for row in &rows {
            let first = examples.len();
            for stmt in &stmts {
                let Some(item) = stmt.as_call_node().filter(|c| {
                    c.receiver().is_none() && matches!(constant_id_str(&c.name()), "it" | "specify" | "example")
                }) else {
                    self.refuse(stmt, &format!("`{}` in a loop in an example group", self.text(stmt)))?;
                    return Ok(false);
                };
                let Some((desc, body)) = self.example(&item, row)? else { return Ok(false) };
                examples.push((desc, item.as_node(), body));
            }
            let bodies: Vec<&Node<'_>> = examples[first..]
                .iter()
                .filter_map(|(_, _, body)| match body {
                    ExampleBody::Body(body, _) => Some(body),
                    _ => None,
                })
                .collect();
            if let Some(name) = shared_mutation(&bodies, row) {
                self.refuse(&node, &format!("a loop's String `{name}` that one example changes and another reads"))?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// An example's description and body, with the parameters of the loop
    /// that declares it, if any. `None` when the example was refused
    /// (survey mode).
    fn example<'pr>(
        &self,
        call: &ruby_prism::CallNode<'pr>,
        row: &[LoopParam<'_>],
    ) -> IngestResult<Option<(String, ExampleBody<'pr>)>> {
        let node = call.as_node();
        let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let desc = match args.as_slice() {
            [] => Some(format!("example at line {}", self.line(&node))),
            [s] => test_name(s, row),
            _ => None,
        };
        let desc = match desc {
            Some(desc) => desc,
            None => {
                self.refuse(&node, "example arguments other than one description string")?;
                return Ok(None);
            }
        };
        let Some(block) = call.block() else {
            return Ok(Some((desc, ExampleBody::Pending)));
        };
        let Some(block) = block.as_block_node() else {
            self.refuse(&node, "an example given a block argument")?;
            return Ok(None);
        };
        if block.parameters().is_some() {
            self.refuse(&node, "block parameters on an example")?;
            return Ok(None);
        }
        let Some(body) = block.body() else { return Ok(Some((desc, ExampleBody::Empty))) };
        let bindings = if row.is_empty() { Some(Vec::new()) } else { loop_bindings(&body, row, self.file)? };
        let Some(bindings) = bindings else {
            self.refuse(&node, "an example that does more than read the parameters of the loop around it")?;
            return Ok(None);
        };
        Ok(Some((desc, ExampleBody::Body(body, bindings))))
    }

    /// The ingested body of `name { ... }`, or `None` with the construct
    /// refused when there is no block or it takes parameters.
    fn block_body(&self, call: &ruby_prism::CallNode<'_>, what: &str) -> IngestResult<Option<Expr>> {
        let node = call.as_node();
        let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
            self.refuse(&node, &format!("`{what}` without a block"))?;
            return Ok(None);
        };
        if block.parameters().is_some() {
            self.refuse(&node, &format!("block parameters on `{what}`"))?;
            return Ok(None);
        }
        Ok(Some(match block.body() {
            Some(body) => ingest_expr(&body, self.file)?,
            None => nil(Span::synthetic()),
        }))
    }

    /// One `TestModule` for the innermost group of `chain`.
    fn emit(&mut self, chain: &[Frame], examples: Vec<(String, Node<'_>, ExampleBody<'_>)>) -> IngestResult<()> {
        let mut base = self.prefix.clone();
        for frame in &chain[1..] {
            base.push_str(&frame.name_part);
        }
        base.push_str("Spec");
        if !base.starts_with(|c: char| c.is_ascii_uppercase()) {
            base = format!("Spec{base}");
        }
        let n = self.module_names.entry(base.clone()).or_insert(0);
        *n += 1;
        let name = if *n == 1 { base } else { format!("{base}{n}") };
        let class = ClassId(Symbol::from(name.as_str()));
        let described = chain.iter().rev().find_map(|f| f.described.clone());
        // Each group's type, outermost first: the nearest one its chain declares, else the folder's (no helper read: the
        // folder's too, as these specs were read before helper configuration was). A group is a subclass of the one around
        // it, so what an outer group gets by its type is the inner one's too, whatever type that one declares.
        let file_type = if self.config.infer_spec_types || !self.config.helpers_loaded { inferred_type(self.file) } else { None };
        let types: Vec<Option<&str>> = (0..chain.len())
            .map(|depth| chain[..=depth].iter().rev().find_map(|f| f.spec_type.as_deref()).or(file_type))
            .collect();
        // Only an inferred one: `group_header` refuses it declared.
        if let Some(t) = types.iter().flatten().find(|t| REFUSED_TYPES.contains(*t)) {
            super::survey::continue_or_fail(IngestError::Unsupported {
                file: self.file.into(),
                message: format!("RSpec: spec type `{t}` (inferred from the file's folder) is not supported"),
            })?;
            return Ok(());
        }
        let spec_type = types.last().copied().flatten();
        let request = types.contains(&Some("request"));
        // A helper item that could not be read and applies to one of these
        // types: the examples are left out, not run without it (survey
        // mode; strict mode stopped at the item).
        if self.config.refused.iter().any(|f| types.iter().any(|t| f.applies_to(*t)))
            || self.config.refused_hooks.iter().any(|f| f.applies_to(spec_type))
        {
            return Ok(());
        }

        // Lets: an inner definition replaces an outer one of the same name.
        let mut lets: Vec<(String, Expr, Span)> = Vec::new();
        if let Some(path) = &described {
            let span = Span::synthetic();
            let new = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(constant(path, span)),
                    method: Symbol::from("new"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            );
            lets.push(("subject".into(), new, span));
        }
        for frame in chain {
            for (let_name, body, span) in &frame.lets {
                lets.retain(|(n, _, _)| n != let_name);
                lets.push((let_name.clone(), body.clone(), *span));
            }
        }
        let mut defs: Vec<MethodDef> = Vec::new();
        for frame in chain {
            for def in &frame.defs {
                defs.retain(|d| d.name != def.name);
                defs.push(def.clone());
            }
        }

        // By each group's type, not the innermost's alone.
        let mut included: Vec<LibraryClass> = Vec::new();
        for at in &types {
            // Ruby's lookup order: a module the inner group includes, and of those the one included last, answers first.
            let mut here: Vec<LibraryClass> = Vec::new();
            for (_, name) in self.config.includes.iter().filter(|(f, _)| f.applies_to(*at)) {
                here = include_ancestors(here, &included, support_ancestors(&self.config.support_modules, name));
            }
            here.append(&mut included);
            included = here;
        }
        let mut gem_modules: Vec<ClassId> = Vec::new();
        for (filter, name) in &self.config.includes {
            if GEM_MODULES.contains(&name.0.as_str())
                && types.iter().any(|t| filter.applies_to(*t))
                && !gem_modules.contains(name)
            {
                gem_modules.push(name.clone());
            }
        }
        // Not the session's `response` when the group, or a module it includes, defines its own.
        let session_response = request
            && !lets.iter().any(|(n, _, _)| n == "response")
            && !defs.iter().any(|d| d.name.as_str() == "response")
            && !included.iter().any(|lc| lc.methods().any(|m| m.name.as_str() == "response"));
        // A group's own `stub_request` answers before the one `webmock/rspec` mixes in.
        let webmock = self.config.webmock
            && !lets.iter().any(|(n, _, _)| n == "stub_request")
            && !defs.iter().any(|d| d.name.as_str() == "stub_request")
            && !included.iter().any(|lc| lc.methods().any(|m| m.name.as_str() == "stub_request"));
        let ctx = Ctx { described: described.as_deref(), custom_matchers: &self.config.custom_matchers, session_response, webmock };
        let rewrite = |e: &Expr| -> Result<Expr, String> { desugar(e, &ctx) };
        let mut helpers = Vec::new();
        for (let_name, body, span) in &lets {
            let body = match rewrite(body) {
                Ok(b) => b,
                Err(what) => {
                    super::survey::continue_or_fail(IngestError::Unsupported {
                        file: self.file.into(),
                        message: format!("RSpec: {what} in `let(:{let_name})` is not supported"),
                    })?;
                    return Ok(());
                }
            };
            helpers.push(let_method(let_name, body, *span, &class));
        }
        for mut def in defs {
            match rewrite(&def.body) {
                Ok(b) => def.body = b,
                Err(what) => {
                    super::survey::continue_or_fail(IngestError::Unsupported {
                        file: self.file.into(),
                        message: format!("RSpec: {what} in `def {}` is not supported", def.name.as_str()),
                    })?;
                    return Ok(());
                }
            }
            def.enclosing_class = Some(class.0.clone());
            helpers.push(def);
        }

        let mut setup_stmts = Vec::new();
        setup_stmts.extend(self.config.net_disabled());
        // `config.before` hooks run ahead of every group's own.
        let global_befores = self.config.befores.iter().filter(|(f, _)| f.applies_to(spec_type)).map(|(_, h)| h);
        for hook in global_befores.chain(chain.iter().flat_map(|f| f.hooks.iter())) {
            match rewrite(hook) {
                Ok(h) => setup_stmts.push(h),
                Err(what) => {
                    super::survey::continue_or_fail(IngestError::Unsupported {
                        file: self.file.into(),
                        message: format!("RSpec: {what} in a `before` hook is not supported"),
                    })?;
                    return Ok(());
                }
            }
        }
        let setup = (!setup_stmts.is_empty())
            .then(|| Expr::new(Span::synthetic(), ExprNode::Seq { exprs: setup_stmts }));

        // RSpec runs `after` hooks inner group first, and within a group
        // in reverse of declaration (they are prepended), after the
        // example whether it passed or not.
        let mut after_stmts = Vec::new();
        // `config.after` hooks run after every group's own.
        let global_afters = self.config.afters.iter().filter(|(f, _)| f.applies_to(spec_type)).map(|(_, h)| h);
        for hook in chain.iter().rev().flat_map(|f| f.afters.iter().rev()).chain(global_afters) {
            match rewrite(hook) {
                Ok(h) => after_stmts.push(h),
                Err(what) => {
                    super::survey::continue_or_fail(IngestError::Unsupported {
                        file: self.file.into(),
                        message: format!("RSpec: {what} in an `after` hook is not supported"),
                    })?;
                    return Ok(());
                }
            }
        }
        if !after_stmts.is_empty() {
            helpers.push(teardown_method(after_stmts, &class));
        }

        let mut tests = Vec::new();
        // Each method name taken, with the last number tried after it.
        let mut taken: HashMap<String, usize> = HashMap::default();
        for (desc, node, body) in examples {
            let body = match body {
                ExampleBody::Pending => continue,
                ExampleBody::Empty => nil(node_span(&node, self.file)),
                ExampleBody::Body(body, mut bindings) => {
                    let body = ingest_expr(&body, self.file)?;
                    // LocalJumpError in RSpec; the emitted `def` would end there and pass.
                    if jumps_in(&body, true) {
                        self.refuse(&node, "`return` in an example")?;
                        continue;
                    }
                    if bindings.is_empty() {
                        body
                    } else {
                        bindings.push(body);
                        Expr::new(Span::synthetic(), ExprNode::Seq { exprs: bindings })
                    }
                }
            };
            let body = match rewrite(&body) {
                Ok(b) => b,
                Err(what) => {
                    self.refuse(&node, &what)?;
                    continue;
                }
            };
            // Numbered until the emitted method name is free: `"adds +"` and `"adds -"` are both `test_adds`
            // there, and the second `def` would replace the first.
            let mut name = desc.clone();
            let base = sanitize_test_name(&desc);
            let mut method = base.clone();
            let mut count = taken.get(&base).copied().unwrap_or(1);
            while taken.contains_key(&method) {
                count += 1;
                name = format!("{desc} {count}");
                method = sanitize_test_name(&name);
            }
            taken.insert(method, 1);
            taken.insert(base, count);
            tests.push(Test { name, body });
        }
        if tests.is_empty() {
            return Ok(());
        }

        let mut module = TestModule {
            name: class,
            parent: Some(parent_for(request)),
            target: described.as_ref().map(|p| ClassId(Symbol::from(p.join("::")))),
            tests,
            setup,
            inner_classes: Vec::new(),
            body_classes: Vec::new(),
            helpers,
            constants: Vec::new(),
            includes: gem_modules,
            prepends: Vec::new(),
            unharnessed: None,
            top_level_loads: Vec::new(),
            file_requires: Vec::new(),
            gem_requires: Vec::new(),
        };
        // `config.include` modules, then the helper files' own `def`s
        // (methods on Object): Ruby finds the group's methods first,
        // then included modules, then Object's.
        // To a fixed point: a top-level helper may call an included module's method, and the other way round.
        let own = module.helpers.len();
        loop {
            let before = module.helpers.len();
            super::app::splice_test_helpers(&mut module, &included);
            splice_helper_defs(&mut module, &self.config.helper_defs, &included);
            if module.helpers.len() == before {
                break;
            }
        }
        // The helpers' expectations read in this group's context: `response` is its own where it defines one.
        let helper_ctx = Ctx { described: described.as_deref(), custom_matchers: &self.config.custom_matchers, session_response, webmock };
        for h in module.helpers.iter_mut().skip(own) {
            if let Ok(body) = desugar(&h.body, &helper_ctx) {
                h.body = body;
            }
        }
        self.modules.push(module);
        Ok(())
    }
}

/// RSpec's own metadata, which every example carries whatever it declares.
const BUILTIN_METADATA: &[&str] = &[
    "file_path", "absolute_file_path", "rerun_file_path", "line_number", "location", "description",
    "full_description", "described_class", "example_group", "scoped_id", "execution_result",
];

/// Metadata whose match the reader cannot decide: a built-in key, or a `type:` that is not a literal.
fn unreadable_metadata(metadata: &[&Node<'_>]) -> bool {
    metadata.iter().any(|node| {
        let elements: Vec<Node<'_>> = match (node.as_keyword_hash_node(), node.as_hash_node()) {
            (Some(h), _) => h.elements().iter().collect(),
            (None, Some(h)) => h.elements().iter().collect(),
            _ => return false,
        };
        elements.iter().any(|element| {
            let Some(assoc) = element.as_assoc_node() else { return true };
            let key = assoc.key().as_symbol_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned());
            match key.as_deref() {
                Some("type") => symbol_or_string(&assoc.value()).is_none(),
                Some(k) => BUILTIN_METADATA.contains(&k),
                None => true,
            }
        })
    })
}

/// A Symbol or String literal's text: RSpec compares metadata values like `type: "model"` and
/// `type: :model` alike.
fn symbol_or_string(node: &Node<'_>) -> Option<String> {
    node.as_symbol_node()
        .map(|s| String::from_utf8_lossy(s.unescaped()).into_owned())
        .or_else(|| node.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned()))
}

/// What a helper file loads where it loads it (`SpecConfig::read_helper`).
pub enum Load {
    /// `require "spec_helper"` / `"rails_helper"`: that file, by its name.
    Helper(String),
    /// The `spec/support` files a glob names.
    Support(SupportGlob),
}

/// How far a helper's `spec/support` glob reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupportGlob {
    /// `spec/support/**/*.rb`: every file below.
    Recursive,
    /// `spec/support/*.rb`: the folder's own files.
    TopLevel,
}

/// The helper file a `require` names (`"rails_helper"`, `"../spec_helper"`), if it is one.
pub fn helper_file_name(required: &str) -> Option<&'static str> {
    let base = required.rsplit('/').next().unwrap_or(required).trim_end_matches(".rb");
    match base {
        "spec_helper" => Some("spec_helper"),
        "rails_helper" => Some("rails_helper"),
        _ => None,
    }
}

/// Modules of gems the emitted Ruby test helper loads: each group's test class includes the gem's own.
/// (`lower::ruby_family_gems` refuses them on a target that does not run the gem.)
const GEM_MODULES: &[&str] = &["FactoryBot::Syntax::Methods"];

/// What `FactoryBot::Syntax::Methods` defines.
const FACTORY_BOT_METHODS: &[&str] = &[
    "attributes_for", "attributes_for_list", "attributes_for_pair", "build", "build_list", "build_pair", "build_stubbed",
    "build_stubbed_list", "build_stubbed_pair", "create", "create_list", "create_pair", "generate", "generate_list", "null",
    "null_list", "null_pair",
];

/// Configuration blocks that set up only matchers, which a spec reaches by name (refused there).
const MATCHER_LIBRARIES: &[&str] = &["Shoulda::Matchers"];

/// Which examples a helper item applies to, by spec type: `None` for
/// every example, `Some("request")` for `type: :request` only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TypeFilter(Option<String>);

impl TypeFilter {
    fn applies_to(&self, spec_type: Option<&str>) -> bool {
        match &self.0 {
            None => true,
            Some(t) => spec_type == Some(t.as_str()),
        }
    }
}

/// What `VCR.configure` says of a request no cassette or stub answers.
#[derive(Clone, Debug, Default)]
struct Vcr {
    hooked: bool,
    open: bool,
    localhost: bool,
    hosts: Vec<String>,
}

/// What the suite's helper files configure for every example: what
/// `spec/spec_helper.rb`, `spec/rails_helper.rb` and the `spec/support/`
/// files they load put in `RSpec.configure`, the methods they define at
/// the top level, and the modules they define for `config.include`.
#[derive(Clone, Debug, Default)]
pub struct SpecConfig {
    /// `config.infer_spec_type_from_file_location!`.
    pub infer_spec_types: bool,
    /// A helper file was read: its configuration, not the folder, says each spec's type.
    pub helpers_loaded: bool,
    /// `config.fixture_paths = [...]`: the folders RSpec loads fixtures from, as written.
    pub fixture_paths: Vec<String>,
    /// The `spec/support` glob a helper file loaded, if any.
    pub support_glob: Option<SupportGlob>,
    /// `config.before` hooks, in run order.
    befores: Vec<(TypeFilter, Expr)>,
    /// `config.after` hooks, in run order.
    afters: Vec<(TypeFilter, Expr)>,
    /// `config.include` modules, in include order.
    includes: Vec<(TypeFilter, ClassId)>,
    /// Top-level `def`s of the helper files: methods on Object.
    helper_defs: Vec<MethodDef>,
    /// The modules and classes `spec/support/` defines.
    support_modules: Vec<LibraryClass>,
    /// `RSpec::Matchers.define` names, refused where a spec uses them.
    custom_matchers: Vec<String>,
    /// `webmock/rspec` is loaded: it gives the examples `stub_request` and stops real requests.
    webmock: bool,
    /// The `WebMock.disable_net_connect!` in force, run ahead of every example's hooks.
    net_disabled: Option<Expr>,
    vcr: Vcr,
    /// Items refused in survey mode: the examples they apply to are
    /// left out.
    refused: Vec<TypeFilter>,
    /// Per-example hooks refused the same way: RSpec matches these against the example's own type, so a group nested in one of
    /// their type does not inherit them, as it does an include.
    refused_hooks: Vec<TypeFilter>,
    /// `config.shared_context_metadata_behavior = :apply_to_host_groups`: a shared group's metadata
    /// includes it nowhere. RSpec 3's default includes it in every group the metadata matches.
    shared_metadata_applies_to_host: bool,
}

/// Settings that change nothing a transpiled example's verdict depends
/// on: reporting, ordering, backtraces, file locations, and (each example
/// here starts from a truncated database plus `test/fixtures`) the
/// transaction mode.
const INERT_SETTINGS: &[&str] = &[
    "file_fixture_path=", "filter_rails_from_backtrace!",
    "filter_gems_from_backtrace", "order=", "example_status_persistence_file_path=",
    "disable_monkey_patching!", "expect_with", "mock_with", "shared_context_metadata_behavior=",
    "filter_run_when_matching", "warnings=", "profile_examples=", "default_formatter=",
    "run_all_when_everything_filtered=", "raise_errors_for_deprecations!", "use_active_record=",
    "use_transactional_fixtures=", "use_transactional_examples=", "color=", "formatter=",
    "add_formatter", "silence_filter_announcements=", "seed=", "backtrace_exclusion_patterns",
    "infer_base_class_for_anonymous_controllers=",
];

/// Top-level statements of a helper file that change no verdict either:
/// Ruby's warning categories, and RSpec's own warnings. (Coverage: `is_coverage_setup`.)
const INERT_STATEMENTS: &[(&str, &str)] = &[
    ("Warning", "[]="),
    ("RSpec::Expectations.configuration", "on_potential_false_positives="),
    ("RSpec::Expectations.configuration", "warn_about_potential_false_positives="),
];

impl SpecConfig {
    /// `spec/spec_helper.rb` or `spec/rails_helper.rb`. `load` runs what
    /// the file loads where it loads it: another helper file
    /// (`require "spec_helper"`), and the support files its glob names,
    /// so their hooks register before the ones written after the load.
    pub fn read_helper(&mut self, source: &[u8], file: &str, load: &mut dyn FnMut(&mut SpecConfig, Load) -> IngestResult<()>) -> IngestResult<()> {
        self.helpers_loaded = true;
        self.read_file(source, file, load)
    }

    /// One `spec/support/` file a helper loads: what it configures, and
    /// the modules it defines.
    pub fn read_support(&mut self, source: &[u8], file: &str) -> IngestResult<()> {
        // A support file's own helper require or support glob is not followed, so it is refused, not ignored.
        self.read_file(source, file, &mut |config, _| config.refuse_all(file, "a load from a support file"))?;
        if let Some(classes) = super::survey::unwrap_or_record(super::library_class::ingest_library_classes(source, file))? {
            self.support_modules.extend(classes);
        }
        Ok(())
    }

    /// Once every helper file is read: a `config.include` of a module no
    /// support file defines is refused, unless it is one Rails already
    /// mixes into its test cases (the harness's TestBase provides it) or
    /// one of `GEM_MODULES`.
    /// Expectations in the helper methods read like those in examples.
    pub fn finish(&mut self, file: &str) -> IngestResult<()> {
        const PROVIDED: [&str; 2] = ["ActiveSupport::Testing::TimeHelpers", "ActiveJob::TestHelper"];
        let mut kept = Vec::new();
        for (filter, name) in std::mem::take(&mut self.includes) {
            if PROVIDED.contains(&name.0.as_str()) {
                continue;
            }
            if GEM_MODULES.contains(&name.0.as_str()) || self.support_modules.iter().any(|lc| lc.name == name) {
                kept.push((filter, name));
                continue;
            }
            super::survey::continue_or_fail(IngestError::Unsupported {
                file: file.into(),
                message: format!(
                    "RSpec: `config.include {}` is not supported (no file under spec/support defines it)",
                    name.0.as_str()
                ),
            })?;
            self.refused.push(filter);
        }
        self.includes = kept;
        // A helper's own `create` is copied onto the test class, ahead of the gem's whatever Ruby's order (and its `super`
        // would find none).
        let gem_filters: Vec<TypeFilter> =
            self.includes.iter().filter(|(_, n)| GEM_MODULES.contains(&n.0.as_str())).map(|(f, _)| f.clone()).collect();
        if !gem_filters.is_empty() {
            let own = self
                .includes
                .iter()
                .flat_map(|(_, name)| support_ancestors(&self.support_modules, name))
                .flat_map(|lc| lc.methods().map(|m| m.name.clone()).collect::<Vec<_>>())
                .chain(self.helper_defs.iter().map(|d| d.name.clone()))
                .find(|m| FACTORY_BOT_METHODS.contains(&m.as_str()));
            if let Some(own) = own {
                for filter in gem_filters {
                    self.refuse_helper(file, &format!("a helper method `{}` beside FactoryBot's", own.as_str()), filter)?;
                }
            }
        }
        // A helper body this subset cannot read is left as written: the
        // call it makes (`expect`, `described_class`) is then an analysis
        // error in every module that reaches it.
        // (Their bodies are rewritten where a group takes them, in that group's context.)
        Ok(())
    }

    /// Every example is left out: a file the configuration needs could not be read, so what it
    /// registers is unknown.
    pub fn refuse_all(&mut self, file: &str, what: &str) -> IngestResult<()> {
        self.refuse_helper(file, what, TypeFilter(None))
    }

    fn read_file(&mut self, source: &[u8], file: &str, load: &mut dyn FnMut(&mut SpecConfig, Load) -> IngestResult<()>) -> IngestResult<()> {
        super::sources::register(file, &String::from_utf8_lossy(source));
        let result = super::prism::parse(source, file);
        let root = result.node();
        let Some(program) = root.as_program_node() else { return Ok(()) };
        let text = |node: &Node<'_>| {
            let loc = node.location();
            String::from_utf8_lossy(&source[loc.start_offset()..loc.end_offset()]).into_owned()
        };
        let line = |node: &Node<'_>| 1 + source[..node.location().start_offset()].iter().filter(|b| **b == b'\n').count();
        for stmt in program.statements().body().iter() {
            let t = text(&stmt);
            let at = format!("`{}` (line {})", first_line(&t), line(&stmt));
            // Definitions: modules and classes are read whole by
            // `read_support`; a top-level `def` is a method on Object.
            if stmt.as_module_node().is_some() || stmt.as_class_node().is_some() {
                continue;
            }
            if let Some(def) = stmt.as_def_node() {
                let owner = ClassId(Symbol::from("Object"));
                let def = ingest_library_method(&def, &owner, file)?;
                // A redefinition replaces the earlier one, as Ruby's later `def` does.
                self.helper_defs.retain(|d| d.name != def.name);
                self.helper_defs.push(def);
                continue;
            }
            if is_coverage_setup(&stmt) {
                continue;
            }
            // Boot boilerplate: the environment, the production guard,
            // the schema check.
            if stmt.as_index_or_write_node().is_some()
                || ((stmt.as_if_node().is_some() || stmt.as_unless_node().is_some()) && t.contains("abort"))
                || t.contains("maintain_test_schema!")
            {
                continue;
            }
            let Some(call) = stmt.as_call_node() else {
                self.refuse_helper(file, &at, TypeFilter(None))?;
                continue;
            };
            let name = constant_id_str(&call.name());
            let recv = call.receiver().map(|r| text(&r));
            match (recv.as_deref(), name) {
                // Another helper file, loaded at this point.
                (None, "require" | "require_relative") => {
                    if let Some(helper) = call.arguments().and_then(|a| a.arguments().iter().next()).and_then(|a| {
                        a.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned())
                    }) && let Some(name) = helper_file_name(&helper)
                    {
                        load(self, Load::Helper(name.to_string()))?;
                    }
                    if required_feature(&call).as_deref() == Some("webmock/rspec") {
                        self.webmock = true;
                    }
                }
                (None, "puts" | "print" | "warn") => {}
                (Some("WebMock"), "disable_net_connect!") if allows_literal_hosts(&call) => {
                    self.net_disabled = Some(ingest_expr(&stmt, file)?);
                }
                (Some("VCR"), "configure") => self.read_vcr(&call, file, &at)?,
                // `:raise` turns a potential false positive into a failure RSpec reports, which the emitted test cannot.
                (Some("RSpec::Expectations.configuration"), "on_potential_false_positives=") if t.contains(":raise") => {
                    self.refuse_all(file, "`on_potential_false_positives = :raise`")?;
                }
                (Some(r), n) if INERT_STATEMENTS.contains(&(r, n)) => {}
                // `Dir[Rails.root.join("spec", "support", ...)]`, and the
                // `Rails.root.glob("spec/support/**/*.rb")` that current
                // rspec-rails generators write.
                (Some(r), "each") if r.starts_with("Dir[") || r.starts_with("Dir.glob") || r.starts_with("Rails.root.glob") => {
                    // The glob's own reach: `support/**/*.rb` every file below, `support/*.rb` the folder alone.
                    let glob = if !(t.contains("support") && t.contains("require")) {
                        None
                    // The exact patterns only: a narrower one (`support/**/auth_*.rb`) would be read as the whole folder.
                    } else if t.contains("support/**/*.rb") || t.contains("\"support\", \"**\", \"*.rb\"") {
                        Some(SupportGlob::Recursive)
                    } else if t.contains("support/*.rb") || t.contains("\"support\", \"*.rb\"") {
                        Some(SupportGlob::TopLevel)
                    } else {
                        None
                    };
                    match glob {
                        Some(glob) => {
                            self.support_glob = Some(glob);
                            load(self, Load::Support(glob))?;
                        }
                        None => self.refuse_helper(file, &at, TypeFilter(None))?,
                    }
                }
                (Some("RSpec"), "configure") => self.read_configure(&call, file, &text)?,
                // Shared groups are reached through `it_behaves_like` /
                // `include_context`, refused at use, or by their metadata.
                (Some("RSpec") | None, "shared_examples" | "shared_examples_for" | "shared_context") => {
                    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                    let named = args.first().is_some_and(|a| a.as_keyword_hash_node().is_none() && a.as_hash_node().is_none());
                    let metadata: Vec<&Node<'_>> = args.iter().skip(usize::from(named)).collect();
                    if metadata.is_empty() || self.shared_metadata_applies_to_host {
                        continue;
                    }
                    let filter = if unreadable_metadata(&metadata) { Some(TypeFilter(None)) } else { metadata_filter(&metadata) };
                    if let Some(filter) = filter {
                        self.refuse_helper(file, &format!("{at}, a shared group its metadata includes,"), filter)?;
                    }
                }
                (Some("RSpec::Matchers"), "define" | "define_negated_matcher" | "alias_matcher") => {
                    let first = call.arguments().and_then(|a| a.arguments().iter().next());
                    match first.as_ref().and_then(|f| f.as_symbol_node()) {
                        Some(sym) => self.custom_matchers.push(String::from_utf8_lossy(sym.unescaped()).into_owned()),
                        // A name it cannot read may shadow any built-in matcher.
                        None => self.refuse_helper(file, &format!("{at}, a matcher whose name is not a literal Symbol,"), TypeFilter(None))?,
                    }
                }
                // A matcher library's configuration block: it reaches only
                // that library's matchers, refused where a spec uses them.
                // Still not read, so reported.
                (Some(r), "configure") if MATCHER_LIBRARIES.contains(&r) => {
                    super::survey::continue_or_fail(IngestError::Unsupported {
                        file: file.into(),
                        message: format!("RSpec helper: {at} is not read"),
                    })?;
                }
                // Any other library's (`TestSettings.configure`) may change what every example reads.
                (Some(_), "configure") => self.refuse_helper(file, &at, TypeFilter(None))?,
                _ => self.refuse_helper(file, &at, TypeFilter(None))?,
            }
        }
        Ok(())
    }

    /// What keeps an example off the network, if anything does. VCR hooked into WebMock decides alone: it answers
    /// `WebMock.net_connect_allowed?` itself.
    fn net_disabled(&self) -> Option<Expr> {
        if !self.vcr.hooked {
            let span = Span::synthetic();
            let bare = || send(Some(constant(&["WebMock".to_string()], span)), "disable_net_connect!", Vec::new(), span);
            return self.net_disabled.clone().or_else(|| self.webmock.then(bare));
        }
        if self.vcr.open {
            return None;
        }
        let span = Span::synthetic();
        let lit = |value| Expr::new(span, ExprNode::Lit { value });
        let key = |name: &str| lit(Literal::Sym { value: Symbol::from(name) });
        let mut entries = Vec::new();
        if self.vcr.localhost {
            entries.push((key("allow_localhost"), lit(Literal::Bool { value: true })));
        }
        if !self.vcr.hosts.is_empty() {
            let elements = self.vcr.hosts.iter().map(|h| lit(Literal::Str { value: h.clone() })).collect();
            entries.push((key("allow"), Expr::new(span, ExprNode::Array { elements, style: Default::default() })));
        }
        let args = if entries.is_empty() { Vec::new() } else { vec![Expr::new(span, ExprNode::Hash { entries, kwargs: true })] };
        Some(send(Some(constant(&["WebMock".to_string()], span)), "disable_net_connect!", args, span))
    }

    /// `VCR.configure do |c| ... end`, on top of the blocks before it. An example that uses a cassette is refused itself
    /// (`:vcr`, `VCR.use_cassette`), so only the settings that stop or allow other requests reach the ones read.
    fn read_vcr(&mut self, call: &ruby_prism::CallNode<'_>, file: &str, at: &str) -> IngestResult<()> {
        // `ignore_request`'s block is not read: a request only it lets through raises (docs/guide/roundhouse-yml.md).
        const CASSETTE_SETTINGS: &[&str] = &[
            "before_playback", "before_record", "cassette_library_dir=", "configure_rspec_metadata!",
            "default_cassette_options=", "define_cassette_placeholder", "filter_sensitive_data", "ignore_request",
            "preserve_exact_body_bytes",
        ];
        let block = call.block().and_then(|b| b.as_block_node());
        let mut read = block.is_some();
        let settings: Vec<Node<'_>> = block.and_then(|b| b.body()).map(flatten_statements).unwrap_or_default();
        let mut vcr = self.vcr.clone();
        for setting in &settings {
            let Some(c) = setting.as_call_node().filter(|c| c.receiver().is_some_and(|r| r.as_local_variable_read_node().is_some()))
            else {
                read = false;
                break;
            };
            let name = constant_id_str(&c.name());
            let args: Vec<Node<'_>> = c.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let literal_bool = match args.as_slice() {
                [a] if a.as_true_node().is_some() => Some(true),
                [a] if a.as_false_node().is_some() => Some(false),
                _ => None,
            };
            match (name, literal_bool) {
                // Another library's hook is one the emitted suite does not stub.
                ("hook_into", _) => {
                    vcr.hooked = true;
                    read &= !args.is_empty() && args.iter().all(|a| symbol_or_string(a).as_deref() == Some("webmock"));
                }
                ("allow_http_connections_when_no_cassette=", Some(b)) => vcr.open = b,
                ("ignore_localhost=", Some(b)) => {
                    vcr.localhost = b;
                    if !b {
                        vcr.hosts.retain(|h| !["localhost", "127.0.0.1", "0.0.0.0"].contains(&h.as_str()));
                    }
                }
                ("ignore_hosts", _) => {
                    let hosts: Option<Vec<String>> =
                        args.iter().map(|a| a.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned())).collect();
                    read &= hosts.is_some();
                    vcr.hosts.extend(hosts.unwrap_or_default());
                }
                _ => read &= CASSETTE_SETTINGS.contains(&name),
            }
        }
        if !read {
            return self.refuse_helper(file, at, TypeFilter(None));
        }
        self.vcr = vcr;
        Ok(())
    }

    /// `RSpec.configure do |config| ... end`.
    fn read_configure(
        &mut self,
        call: &ruby_prism::CallNode<'_>,
        file: &str,
        text: &dyn Fn(&Node<'_>) -> String,
    ) -> IngestResult<()> {
        let Some(block) = call.block().and_then(|b| b.as_block_node()) else { return Ok(()) };
        let param = block
            .parameters()
            .and_then(|p| p.as_block_parameters_node())
            .and_then(|p| p.parameters())
            .and_then(|p| p.requireds().iter().next())
            .and_then(|p| p.as_required_parameter_node().map(|r| constant_id_str(&r.name()).to_string()));
        let stmts = block.body().map(flatten_statements).unwrap_or_default();
        for stmt in &stmts {
            let t = text(stmt);
            let item = stmt.as_call_node().filter(|c| {
                c.receiver()
                    .and_then(|r| r.as_local_variable_read_node().map(|v| constant_id_str(&v.name()).to_string()))
                    .is_some_and(|r| Some(r) == param)
            });
            let Some(item) = item else {
                // `Kernel.srand config.seed`: the seed of a random order
                // nothing here depends on.
                if t.starts_with("Kernel.srand") {
                    continue;
                }
                self.refuse_helper(file, &format!("`{}` in RSpec.configure", first_line(&t)), TypeFilter(None))?;
                continue;
            };
            let name = constant_id_str(&item.name());
            let args: Vec<Node<'_>> = item.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            if name == "shared_context_metadata_behavior=" {
                self.shared_metadata_applies_to_host = args
                    .first()
                    .and_then(|a| a.as_symbol_node())
                    .is_some_and(|s| s.unescaped() == b"apply_to_host_groups");
            }
            if INERT_SETTINGS.contains(&name) {
                continue;
            }
            match name {
                "infer_spec_type_from_file_location!" => self.infer_spec_types = true,
                // Not verdict-neutral: the examples read the data these folders hold (`ingest::app` checks them).
                "fixture_paths=" | "fixture_path=" => {
                    let paths: Vec<String> = t
                        .split('"')
                        .enumerate()
                        .filter(|(i, _)| i % 2 == 1)
                        .map(|(_, p)| p.to_string())
                        .collect();
                    if paths.is_empty() {
                        self.refuse_helper(file, &format!("`{}` (a fixture path that is not a literal)", first_line(&t)), TypeFilter(None))?;
                    }
                    self.fixture_paths.extend(paths);
                }
                "before" | "prepend_before" | "append_before" | "after" | "prepend_after" | "append_after" => {
                    let Some(filter) = self.hook_filter(&args, file, &t)? else { continue };
                    let Some(body) = item.block().and_then(|b| b.as_block_node()) else {
                        self.refuse_hook(file, &format!("`{}` without a block", first_line(&t)), filter)?;
                        continue;
                    };
                    if body.parameters().is_some() {
                        self.refuse_hook(file, &format!("`{}` with block parameters", first_line(&t)), filter)?;
                        continue;
                    }
                    let body = match body.body() {
                        Some(b) => ingest_expr(&b, file)?,
                        None => nil(Span::synthetic()),
                    };
                    // As a group hook's (`read_hook`): the body becomes setup/teardown, where a `next`/`break` does not parse.
                    if jumps(&body) {
                        self.refuse_hook(file, &format!("`next`, `break` or `return` in `{}`", first_line(&t)), filter)?;
                        continue;
                    }
                    // RSpec appends `before` hooks and prepends `after`
                    // hooks; the `prepend_` / `append_` forms say which.
                    match name {
                        "before" | "append_before" => self.befores.push((filter, body)),
                        "prepend_before" => self.befores.insert(0, (filter, body)),
                        "after" | "prepend_after" => self.afters.insert(0, (filter, body)),
                        _ => self.afters.push((filter, body)),
                    }
                }
                "include" => {
                    let (modules, metadata): (Vec<&Node<'_>>, Vec<&Node<'_>>) =
                        args.iter().partition(|a| constant_path_of(a).is_some());
                    // Not read as metadata: a computed module (`Module.new { … }`) is one the include would add.
                    if metadata.iter().any(|m| m.as_keyword_hash_node().is_none() && m.as_hash_node().is_none() && m.as_symbol_node().is_none()) {
                        self.refuse_helper(file, &format!("`{}` with a module the reader cannot name", first_line(&t)), TypeFilter(None))?;
                        continue;
                    }
                    if unreadable_metadata(&metadata) {
                        self.refuse_helper(file, &format!("`{}` with metadata the reader cannot evaluate", first_line(&t)), TypeFilter(None))?;
                        continue;
                    }
                    let Some(filter) = metadata_filter(&metadata) else { continue };
                    for m in modules {
                        let path: Vec<String> =
                            constant_path_of(m).unwrap_or_default().into_iter().filter(|s| !s.is_empty()).collect();
                        self.includes.push((filter.clone(), ClassId(Symbol::from(path.join("::")))));
                    }
                }
                // Filtered as `before` is: `around(:each, :site_manager)` reaches no supported example.
                "around" => {
                    // RSpec runs `around(:context)` around each example, with a warning.
                    let scope = args.first().and_then(|a| a.as_symbol_node());
                    if scope.is_some_and(|s| !matches!(s.unescaped(), b"each" | b"example")) {
                        self.refuse_helper(file, &format!("`{}` in RSpec.configure", first_line(&t)), TypeFilter(None))?;
                        continue;
                    }
                    if let Some(filter) = self.hook_filter(&args, file, &t)? {
                        self.refuse_hook(file, &format!("`{}` in RSpec.configure", first_line(&t)), filter)?;
                    }
                }
                _ => {
                    let metadata: Vec<&Node<'_>> = args.iter().filter(|a| a.as_keyword_hash_node().is_some() || a.as_hash_node().is_some()).collect();
                    // `define_derived_metadata(file_path: ...)` may give any example its type. (Not a setting's
                    // Hash, which is a value.)
                    if !name.ends_with('=') && unreadable_metadata(&metadata) {
                        self.refuse_helper(file, &format!("`{}` with metadata the reader cannot evaluate", first_line(&t)), TypeFilter(None))?;
                        continue;
                    }
                    // Filtered by metadata no supported example carries:
                    // it can reach none of them.
                    let Some(filter) = metadata_filter(&metadata) else { continue };
                    let what = format!("`{}` in RSpec.configure", first_line(&t));
                    self.refuse_helper(file, &what, filter)?;
                }
            }
        }
        Ok(())
    }

    /// The examples a `config.before` / `config.after` applies to: `None`
    /// when it applies to none of the supported ones (filtered by other
    /// metadata, whose examples are refused themselves).
    fn hook_filter(&mut self, args: &[Node<'_>], file: &str, t: &str) -> IngestResult<Option<TypeFilter>> {
        let mut rest: Vec<&Node<'_>> = args.iter().collect();
        if let Some(scope) = rest.first().and_then(|a| a.as_symbol_node()) {
            let scope = String::from_utf8_lossy(scope.unescaped()).into_owned();
            match scope.as_str() {
                "each" | "example" => {
                    rest.remove(0);
                }
                // RSpec ignores a suite hook's metadata: it runs once, before every example.
                "suite" => {
                    self.refuse_helper(file, &format!("`{}`, a hook that runs once per suite,", first_line(t)), TypeFilter(None))?;
                    return Ok(None);
                }
                "all" | "context" => {
                    if let Some(filter) = metadata_filter(&rest[1..]) {
                        self.refuse_helper(file, &format!("`{}`, a hook that runs once per group or suite,", first_line(t)), filter)?;
                    }
                    return Ok(None);
                }
                _ => {}
            }
        }
        // Metadata it cannot read (a computed value, RSpec's own `file_path:`) may match any example.
        if unreadable_metadata(&rest) {
            self.refuse_helper(file, &format!("`{}` with metadata the reader cannot evaluate", first_line(t)), TypeFilter(None))?;
            return Ok(None);
        }
        Ok(metadata_filter(&rest))
    }

    fn refuse_hook(&mut self, file: &str, what: &str, filter: TypeFilter) -> IngestResult<()> {
        self.refuse_helper(file, what, filter)?;
        self.refused_hooks.extend(self.refused.pop());
        Ok(())
    }

    fn refuse_helper(&mut self, file: &str, what: &str, filter: TypeFilter) -> IngestResult<()> {
        super::survey::continue_or_fail(IngestError::Unsupported {
            file: file.into(),
            message: format!("RSpec helper: {what} is not supported"),
        })?;
        self.refused.push(filter);
        Ok(())
    }
}

/// The type filter a hook or include's metadata gives: `type: :request`
/// is `Some("request")`, nothing is every example, and a refused type or
/// any other metadata (`:site_manager`, `js: true`) names examples this
/// reader refuses, so the item applies to none of the supported ones (`None`).
fn metadata_filter(metadata: &[&Node<'_>]) -> Option<TypeFilter> {
    let mut filter = TypeFilter(None);
    for node in metadata {
        // `{ type: :request }` passes RSpec the same filter as `type: :request`.
        let elements: Vec<Node<'_>> = match (node.as_keyword_hash_node(), node.as_hash_node()) {
            (Some(h), _) => h.elements().iter().collect(),
            (None, Some(h)) => h.elements().iter().collect(),
            _ => return None,
        };
        for element in elements.iter() {
            let assoc = element.as_assoc_node()?;
            let key = assoc.key().as_symbol_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned());
            let value = symbol_or_string(&assoc.value());
            match (key.as_deref(), value) {
                (Some("type"), Some(t)) if !REFUSED_TYPES.contains(&t.as_str()) => filter = TypeFilter(Some(t)),
                _ => return None,
            }
        }
    }
    Some(filter)
}

/// Every opening of a support module, in load order, as one: not only the first, as Ruby's reopening adds the
/// later methods and a later definition of a name replaces the earlier.
/// Ruby's `include`: the included module's ancestors not already in the chain (or in `outer`) go in front of it.
fn include_ancestors(chain: Vec<LibraryClass>, outer: &[LibraryClass], ancestors: Vec<LibraryClass>) -> Vec<LibraryClass> {
    let mut front: Vec<LibraryClass> =
        ancestors.into_iter().filter(|lc| !chain.iter().chain(outer).any(|c| c.name == lc.name)).collect();
    front.extend(chain);
    front
}

/// A support module's ancestors among the support modules: itself, then what its `include`s insert, as Ruby orders
/// them (`include B; include C` with both including X gives C, B, X).
fn support_ancestors(modules: &[LibraryClass], name: &ClassId) -> Vec<LibraryClass> {
    type Done = HashMap<ClassId, Vec<LibraryClass>>;
    // A list cut short at a cycle is not kept: from another start the cut module would belong in it.
    fn walk(modules: &[LibraryClass], name: &ClassId, visiting: &mut Vec<ClassId>, done: &mut Done) -> (Vec<LibraryClass>, bool) {
        if let Some(found) = done.get(name) {
            return (found.clone(), false);
        }
        if visiting.contains(name) {
            return (Vec::new(), true);
        }
        let Some(lc) = merged_support_module(modules, name) else { return (Vec::new(), false) };
        visiting.push(name.clone());
        let mut chain = Vec::new();
        let mut cut = false;
        for inc in lc.includes() {
            let (ancestors, inner_cut) = walk(modules, inc, visiting, done);
            cut |= inner_cut;
            chain = include_ancestors(chain, &[], ancestors);
        }
        visiting.pop();
        let mut out = vec![lc];
        out.extend(chain.into_iter().filter(|c| c.name != *name));
        if !cut {
            done.insert(name.clone(), out.clone());
        }
        (out, cut)
    }
    walk(modules, name, &mut Vec::new(), &mut HashMap::default()).0
}

fn merged_support_module(modules: &[LibraryClass], name: &ClassId) -> Option<LibraryClass> {
    let mut openings = modules.iter().filter(|lc| &lc.name == name);
    let mut merged = openings.next()?.clone();
    for later in openings {
        for method in later.methods() {
            merged.retain_methods(|m| !(m.name == method.name && m.receiver == method.receiver));
            merged.add_method(method.clone());
        }
        for (constant, value) in later.constants() {
            merged.retain_constants(|(c, _)| c != constant);
            merged.ran.push_constant(constant.clone(), value.clone());
        }
        merged.include_missing(later);
    }
    Some(merged)
}

const SIMPLECOV_SETTINGS: &[&str] = &[
    "add_filter", "add_group", "command_name", "coverage_dir", "enable_coverage", "formatter=", "formatters=",
    "maximum_coverage_drop", "merge_timeout", "minimum_coverage", "minimum_coverage_by_file", "primary_coverage",
    "refuse_coverage_drop", "track_files", "use_merging",
];

/// SimpleCov's setup, which measures the run and changes no example: its calls, and the requires beside
/// them, on their own or in an `if` / `unless` that reads ENV.
fn is_coverage_setup(stmt: &Node<'_>) -> bool {
    fn rooted_at(node: &Node<'_>, root: &str) -> bool {
        match node.as_call_node() {
            Some(call) => call.receiver().is_some_and(|r| rooted_at(&r, root)),
            None => constant_path_of(node).is_some_and(|p| p.iter().find(|s| !s.is_empty()).is_some_and(|s| s == root)),
        }
    }
    fn reads_env(node: &Node<'_>) -> bool {
        rooted_at(node, "ENV")
            && node.as_call_node().is_some_and(|c| {
                c.block().is_none()
                    && matches!(constant_id_str(&c.name()), "[]" | "fetch" | "key?" | "has_key?" | "==" | "!=" | "!" | "nil?" | "present?" | "blank?")
                    && c.arguments().is_none_or(|a| a.arguments().iter().all(|a| a.as_string_node().is_some() || a.as_nil_node().is_some()))
                    // With no default it raises where the variable is unset.
                    && (constant_id_str(&c.name()) != "fetch" || c.arguments().is_some_and(|a| a.arguments().iter().count() == 2))
                    && c.receiver().is_some_and(|r| r.as_call_node().is_none() || reads_env(&r))
            })
    }
    fn all(statements: Option<ruby_prism::StatementsNode<'_>>) -> bool {
        statements.is_none_or(|s| {
            s.body().iter().all(|stmt| {
                is_coverage_setup(&stmt)
                    || stmt.as_call_node().is_some_and(|c| {
                        c.receiver().is_none()
                            && constant_id_str(&c.name()) == "require"
                            && c.arguments().is_some_and(|a| {
                                a.arguments().iter().all(|a| {
                                    a.as_string_node().is_some_and(|s| s.unescaped().starts_with(b"simplecov"))
                                })
                            })
                    })
            })
        })
    }
    if let Some(cond) = stmt.as_if_node() {
        return reads_env(&cond.predicate())
            && all(cond.statements())
            && cond.subsequent().is_none_or(|s| match s.as_else_node() {
                Some(e) => all(e.statements()),
                None => is_coverage_setup(&s),
            });
    }
    if let Some(cond) = stmt.as_unless_node() {
        return reads_env(&cond.predicate()) && all(cond.statements()) && cond.else_clause().is_none_or(|e| all(e.statements()));
    }
    // `start`'s block is SimpleCov's own configuration. Another call is one of its settings, given plain values.
    fn plain(node: &Node<'_>) -> bool {
        node.as_string_node().is_some()
            || node.as_symbol_node().is_some()
            || node.as_integer_node().is_some()
            || node.as_true_node().is_some()
            || node.as_false_node().is_some()
            || constant_path_of(node).is_some()
            || node.as_array_node().is_some_and(|a| a.elements().iter().all(|e| plain(&e)))
            || node.as_keyword_hash_node().is_some_and(|h| {
                h.elements().iter().all(|e| e.as_assoc_node().is_some_and(|a| plain(&a.key()) && plain(&a.value())))
            })
            || node.as_call_node().is_some_and(|c| {
                constant_id_str(&c.name()) == "new"
                    && c.block().is_none()
                    && c.receiver().is_some_and(|r| r.as_call_node().is_none() && rooted_at(&r, "SimpleCov"))
                    && c.arguments().is_none_or(|a| a.arguments().iter().all(|a| plain(&a)))
            })
    }
    stmt.as_call_node().is_some_and(|c| {
        let name = constant_id_str(&c.name());
        c.receiver().and_then(|r| constant_path_of(&r)).is_some_and(|p| p.iter().filter(|s| !s.is_empty()).eq(["SimpleCov"]))
            && (name == "start"
                || SIMPLECOV_SETTINGS.contains(&name)
                    && c.block().is_none()
                    && c.arguments().is_none_or(|a| a.arguments().iter().all(|a| plain(&a))))
    })
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default().trim()
}

/// `VCR` or a constant under it, also inside a nested `defined?`.
fn names_vcr(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Const { path } => path.iter().find(|s| !s.as_str().is_empty()).is_some_and(|s| s.as_str() == "VCR"),
        ExprNode::Defined { operand } => names_vcr(operand),
        ExprNode::Send { recv, args, .. } => recv.as_ref().is_some_and(names_vcr) || args.iter().any(names_vcr),
        _ => false,
    }
}

/// The String a `require` names.
fn required_feature(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    let arg = call.arguments()?.arguments().iter().next()?;
    arg.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned())
}

/// `disable_net_connect!`'s options, as far as every target reads them (`lower::webmock`): `allow:` hosts written out
/// and `allow_localhost:` a literal.
fn allows_literal_hosts(call: &ruby_prism::CallNode<'_>) -> bool {
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let options = match args.as_slice() {
        [] => return call.block().is_none(),
        [options] => options.as_keyword_hash_node(),
        _ => None,
    };
    call.block().is_none()
        && options.is_some_and(|h| {
            h.elements().iter().all(|e| {
                let Some(assoc) = e.as_assoc_node() else { return false };
                let value = assoc.value();
                match symbol_or_string(&assoc.key()).as_deref() {
                    Some("allow_localhost") => value.as_true_node().is_some() || value.as_false_node().is_some(),
                    Some("allow") => {
                        value.as_string_node().is_some()
                            || value.as_array_node().is_some_and(|a| a.elements().iter().all(|h| h.as_string_node().is_some()))
                    }
                    _ => false,
                }
            })
        })
}

/// Add the helper files' top-level `def`s a module reaches (its own code
/// names them, or a def it took names them) and does not define itself.
fn splice_helper_defs(module: &mut TestModule, defs: &[MethodDef], included: &[LibraryClass]) {
    let mut names = crate::det::HashSet::default();
    for t in &module.tests {
        referenced_names(&t.body, &mut names);
    }
    if let Some(setup) = &module.setup {
        referenced_names(setup, &mut names);
    }
    for h in &module.helpers {
        referenced_names(&h.body, &mut names);
    }
    loop {
        let mut grew = false;
        for def in defs {
            if !names.contains(def.name.as_str()) || module.helpers.iter().any(|h| h.name == def.name) {
                continue;
            }
            // Not Object's where an included module defines the name: Ruby finds the module first, and the next
            // round of `splice_test_helpers` takes its method.
            if included.iter().any(|lc| lc.methods().any(|m| m.receiver == MethodReceiver::Instance && m.name == def.name)) {
                continue;
            }
            referenced_names(&def.body, &mut names);
            let mut def = def.clone();
            def.enclosing_class = Some(module.name.0.clone());
            module.helpers.push(def);
            grew = true;
        }
        if !grew {
            break;
        }
    }
}

fn referenced_names(expr: &Expr, names: &mut crate::det::HashSet<String>) {
    match &*expr.node {
        ExprNode::Send { method, .. } => {
            names.insert(method.as_str().to_string());
        }
        ExprNode::Var { name, .. } => {
            names.insert(name.as_str().to_string());
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |c| referenced_names(c, names));
}

/// What an example runs.
enum ExampleBody<'pr> {
    /// No block: pending in RSpec, reported and never run, so not a test.
    Pending,
    /// `it "x" do end`: passes in RSpec, as an empty test does.
    Empty,
    /// The body, and the loop parameters bound ahead of it.
    Body(Node<'pr>, Vec<Expr>),
}

/// The one symbol argument of `let(:name)`, `before(:each)`, ...
fn single_symbol_arg(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    let args = call.arguments()?;
    let mut iter = args.arguments().iter();
    let first = iter.next()?;
    if iter.next().is_some() {
        return None;
    }
    let sym = first.as_symbol_node()?;
    Some(String::from_utf8_lossy(sym.unescaped()).into_owned())
}

/// `def <name>` memoizing `body` the way RSpec's `let` does: evaluated on
/// the first call in an example, the same value on every later call, nil
/// and false included (a `||=` would evaluate those again).
///
/// ```ruby
/// def article
///   unless @__let_set_article
///     @__let_article = <body>
///     @__let_set_article = true
///   end
///   @__let_article
/// end
/// ```
fn let_method(name: &str, body: Expr, span: Span, owner: &ClassId) -> MethodDef {
    let stem = name.replace('?', "_p").replace('!', "_b");
    let value = Symbol::from(format!("__let_{stem}"));
    let set = Symbol::from(format!("__let_set_{stem}"));
    let syn = Span::synthetic();
    let ivar = |n: &Symbol| Expr::new(syn, ExprNode::Ivar { name: n.clone() });
    let assign = |n: &Symbol, v: Expr| {
        Expr::new(syn, ExprNode::Assign { target: LValue::Ivar { name: n.clone() }, value: v })
    };
    let first_call = Expr::new(
        syn,
        ExprNode::Seq {
            exprs: vec![
                assign(&value, body),
                assign(&set, Expr::new(syn, ExprNode::Lit { value: Literal::Bool { value: true } })),
            ],
        },
    );
    let memo = Expr::new(
        syn,
        ExprNode::If { cond: ivar(&set), then_branch: nil(syn), else_branch: first_call },
    );
    MethodDef {
        name_span: span,
        name: Symbol::from(name),
        receiver: MethodReceiver::Instance,
        visibility: MethodVisibility::Public,
        params: Vec::new(),
        unsupported_formals: None,
        has_anonymous_block: false,
        body: Expr::new(syn, ExprNode::Seq { exprs: vec![memo, ivar(&value)] }),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `def teardown; <hooks>; ensure; super(); end`. The harness calls the
/// test's `teardown` after every test, passed or failed; `super` is
/// TestBase's own teardown (stub verification), which must still run
/// when a hook raises. The same shape `ingest::test` gives a Minitest
/// class's `teardown do ... end` blocks.
fn teardown_method(hooks: Vec<Expr>, owner: &ClassId) -> MethodDef {
    let syn = Span::synthetic();
    // Each hook in its own `ensure`, not one around them all: RSpec runs every `after` hook when an earlier one raises.
    let mut body = Expr::new(syn, ExprNode::Super { args: Some(Vec::new()), block: None });
    let count = hooks.len();
    for (i, hook) in hooks.into_iter().rev().enumerate() {
        // Only the outermost is the method body's own `ensure`: a nested one needs its `begin`/`end`.
        let implicit = i + 1 == count;
        // In a lambda of its own, called (`-> { … }.call`, self unchanged): a hook's locals are not another's, as each
        // RSpec hook is its own block. Not `tap { … }`: a group's `def tap` or `let(:tap)` would take the call and skip it.
        let lambda = Expr::new(
            syn,
            ExprNode::Lambda {
                params: Vec::new(),
                rest_param: None,
                extra_params: Vec::new(),
                block_param: None,
                block_locals: Vec::new(),
                body: hook,
                block_style: crate::expr::BlockStyle::Brace,
            },
        );
        let scoped = Expr::new(
            syn,
            ExprNode::Send { recv: Some(lambda), method: Symbol::from("call"), args: Vec::new(), block: None, parenthesized: false },
        );
        body = Expr::new(
            syn,
            ExprNode::BeginRescue { body: scoped, rescues: Vec::new(), else_branch: None, ensure: Some(Box::new(body)), implicit },
        );
    }
    MethodDef {
        name_span: syn,
        name: Symbol::from("teardown"),
        receiver: MethodReceiver::Instance,
        visibility: MethodVisibility::Public,
        params: Vec::new(),
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

fn nil(span: Span) -> Expr {
    Expr::new(span, ExprNode::Lit { value: Literal::Nil })
}

fn constant(path: &[String], span: Span) -> Expr {
    Expr::new(span, ExprNode::Const { path: path.iter().map(|s| Symbol::from(s.as_str())).collect() })
}

fn self_call(name: &str, span: Span) -> Expr {
    send(None, name, Vec::new(), span)
}

fn send(recv: Option<Expr>, method: &str, args: Vec<Expr>, span: Span) -> Expr {
    let parenthesized = recv.is_none() && !args.is_empty();
    Expr::new(
        span,
        ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized },
    )
}

/// Read RSpec's runtime vocabulary in `expr` into plain Ruby and test
/// assertions: expectations become `assert` / `refute`, `described_class`
/// the constant. `Err` names the first construct this subset does not
/// read; the caller refuses the example (or hook, or let) that holds it.
fn desugar(expr: &Expr, ctx: &Ctx<'_>) -> Result<Expr, String> {
    if let Some(rewritten) = expectation(expr, ctx)? {
        return Ok(rewritten);
    }
    if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node {
        match method.as_str() {
            "described_class" if args.is_empty() => {
                return match ctx.described {
                    Some(path) => Ok(constant(path, expr.span)),
                    None => Err("`described_class` in a group that describes no constant".into()),
                };
            }
            // `webmock/rspec` mixes `WebMock::API` into the examples.
            "stub_request" if ctx.webmock => {
                let args = args.iter().map(|a| desugar(a, ctx)).collect::<Result<Vec<_>, _>>()?;
                return Ok(send(Some(constant(&["WebMock".to_string()], expr.span)), "stub_request", args, expr.span));
            }
            "double" | "instance_double" | "class_double" => return test_double(expr.span, method.as_str(), args, ctx),
            "expect" | "is_expected" | "expect_any_instance_of" | "allow" | "allow_any_instance_of"
            | "object_double" | "spy" | "instance_spy" | "class_spy" | "pending" | "skip"
            | "aggregate_failures" => {
                return Err(format!("`{}` here", method.as_str()));
            }
            _ => {}
        }
    }
    // The child walk below skips a `defined?` operand.
    if names_vcr(expr) || matches!(&*expr.node, ExprNode::Defined { operand } if names_vcr(operand)) {
        return Err("`VCR`, whose cassettes the emitted suite does not play,".into());
    }
    if let ExprNode::Send { recv: None, method, block: Some(_), .. } = &*expr.node {
        if method.as_str() == "expect" {
            return Err("block expectations (`expect { ... }`)".into());
        }
    }
    let mut out = expr.clone();
    let mut failure: Option<String> = None;
    out.node.for_each_child_mut(&mut |child| {
        if failure.is_some() {
            return;
        }
        match desugar(child, ctx) {
            Ok(c) => *child = c,
            Err(e) => failure = Some(e),
        }
    });
    match failure {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

/// `expect(actual).to matcher`, `expect(actual).not_to matcher`,
/// `is_expected.to matcher`: the assertion that means the same. `Ok(None)`
/// when `expr` is not an expectation.
fn expectation(expr: &Expr, ctx: &Ctx<'_>) -> Result<Option<Expr>, String> {
    let ExprNode::Send { recv: Some(target), method, args, block, .. } = &*expr.node else {
        return Ok(None);
    };
    let positive = match method.as_str() {
        "to" => true,
        "not_to" | "to_not" => false,
        _ => return Ok(None),
    };
    let ExprNode::Send { recv: None, method: target_method, args: target_args, block: target_block, .. } =
        &*target.node
    else {
        return Ok(None);
    };
    if !matches!(
        target_method.as_str(),
        "expect" | "is_expected" | "allow" | "allow_any_instance_of" | "expect_any_instance_of"
    ) {
        return Ok(None);
    }
    if block.is_some() {
        return Err("a block passed to `to` / `not_to`".into());
    }
    let [matcher] = args.as_slice() else {
        return Err("`to` / `not_to` without exactly one matcher".into());
    };
    let span = expr.span;
    // rspec-mocks: `allow(x).to receive(:m)...` and friends.
    if let Some(base) = mock_base(matcher) {
        let ([object], None) = (target_args.as_slice(), target_block) else {
            return Err(format!("`{}` without exactly one object", target_method.as_str()));
        };
        let object = desugar(object, ctx)?;
        return mock_expectation(span, target_method.as_str(), object, positive, matcher, base, ctx).map(Some);
    }
    if target_method.as_str() != "expect" && target_method.as_str() != "is_expected" {
        return Err(format!("`{}` with a matcher other than `receive`", target_method.as_str()));
    }
    let actual = match (target_method.as_str(), target_args.as_slice(), target_block) {
        ("expect", [actual], None) => desugar(actual, ctx)?,
        ("is_expected", [], None) => self_call("subject", target.span),
        ("expect", [], Some(block)) => {
            let body = lambda_body(&desugar(block, ctx)?)?;
            return block_expectation(span, body, positive, matcher, ctx).map(Some);
        }
        _ => return Err("this form of `expect`".into()),
    };
    // A custom matcher of the name (`RSpec::Matchers.define :be_successful`) is the suite's, not rspec-rails'.
    let custom = matches!(&*matcher.node, ExprNode::Send { recv: None, method, .. } if ctx.custom_matchers.iter().any(|m| m == method.as_str()));
    if ctx.session_response && !custom && is_bare_call(&actual, "response") {
        if let Some(assertion) = response_matcher(span, matcher, positive, ctx)? {
            return Ok(Some(assertion));
        }
    }
    let conditions = matcher_conditions(matcher, actual, ctx)?;
    // `include(a, b)` holds when every value is included; its negation
    // when none is, so each value is its own assertion either way.
    let mut asserts: Vec<Expr> = conditions
        .into_iter()
        .map(|(cond, truthy)| send(None, if truthy == positive { "assert" } else { "refute" }, vec![cond], span))
        .collect();
    Ok(Some(if asserts.len() == 1 {
        asserts.pop().unwrap()
    } else {
        Expr::new(span, ExprNode::Seq { exprs: asserts })
    }))
}

/// The `receive(:m)` / `receive_messages(...)` / `have_received(:m)` a
/// mock matcher chain starts from, when `matcher` is one.
fn mock_base(matcher: &Expr) -> Option<&Expr> {
    let mut base = matcher;
    while let ExprNode::Send { recv: Some(inner), .. } = &*base.node {
        base = inner;
    }
    match &*base.node {
        ExprNode::Send { recv: None, method, .. }
            if matches!(method.as_str(), "receive" | "receive_messages" | "have_received" | "receive_message_chain") =>
        {
            Some(base)
        }
        _ => None,
    }
}

/// rspec-mocks, read into the Mocha chains `lower::mocha` serves (and
/// hands what it does not serve to `MochaBridge`):
///
/// ```ruby
/// allow(x).to receive(:m).with(a).and_return(v)  # x.stubs(:m).with(a).returns(v)
/// expect(x).to receive(:m).twice                 # x.expects(:m).twice
/// expect(x).not_to receive(:m)                   # x.expects(:m).never
/// allow_any_instance_of(K).to receive(:m)        # K.any_instance.stubs(:m)
/// allow(x).to receive_messages(a: 1, b: 2)       # x.stubs(:a).returns(1); x.stubs(:b).returns(2)
/// ```
///
/// Both libraries verify message expectations when the example ends and
/// drop every stub with it; an `expect(x).to receive(:m)` with no count
/// is exactly once in both. Argument constraints are rspec's own names
/// where Mocha has the same matcher (`anything`, `instance_of`,
/// `kind_of`), translated where it spells it differently (`any_args`,
/// `no_args`, `hash_including`), and refused otherwise. A constant, a
/// Regexp or a Range given as an argument is refused too: rspec matches
/// it with `===` (`with(User)` admits a user), Mocha with `==`.
fn mock_expectation(
    span: Span,
    target: &str,
    object: Expr,
    positive: bool,
    matcher: &Expr,
    base: &Expr,
    ctx: &Ctx<'_>,
) -> Result<Expr, String> {
    let allow = target.starts_with("allow");
    let head = if target.ends_with("_any_instance_of") {
        send(Some(object), "any_instance", Vec::new(), span)
    } else {
        object
    };
    let ExprNode::Send { method: base_method, args: base_args, block: base_block, .. } = &*base.node else {
        unreachable!("mock_base answers a Send");
    };
    if base_block.is_some() {
        return Err(format!("a block implementation on `{}`", base_method.as_str()));
    }
    match base_method.as_str() {
        "receive" => {}
        "receive_messages" => {
            if !allow || !positive || !std::ptr::eq(base, matcher) {
                return Err("`receive_messages` other than `allow(x).to receive_messages(...)`".into());
            }
            let [hash] = base_args.as_slice() else {
                return Err("`receive_messages` without one Hash".into());
            };
            let ExprNode::Hash { entries, .. } = &*hash.node else {
                return Err("`receive_messages` without one Hash".into());
            };
            let mut stubs = Vec::new();
            for (key, value) in entries {
                let ExprNode::Lit { value: Literal::Sym { .. } } = &*key.node else {
                    return Err("`receive_messages` with a key that is not a symbol".into());
                };
                let stub = send(Some(head.clone()), "stubs", vec![key.clone()], span);
                stubs.push(send(Some(stub), "returns", vec![desugar(value, ctx)?], span));
            }
            return Ok(Expr::new(span, ExprNode::Seq { exprs: stubs }));
        }
        "receive_message_chain" => return Err("`receive_message_chain`".into()),
        // A spy check reads the calls made so far; Mocha keeps none.
        other => return Err(format!("`{other}` (test spies)")),
    }
    let [name] = base_args.as_slice() else {
        return Err("`receive` without exactly one message name".into());
    };
    let name = match &*name.node {
        ExprNode::Lit { value: Literal::Sym { .. } } => name.clone(),
        ExprNode::Lit { value: Literal::Str { value } } => {
            Expr::new(name.span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(value.as_str()) } })
        }
        _ => return Err("`receive` with a message name that is not a literal".into()),
    };
    if allow && !positive {
        return Err("`allow(...).not_to receive` (RSpec refuses it too)".into());
    }

    // The qualifiers, innermost first.
    let mut qualifiers: Vec<&Expr> = Vec::new();
    let mut node = matcher;
    while !std::ptr::eq(node, base) {
        let ExprNode::Send { recv: Some(inner), .. } = &*node.node else { break };
        qualifiers.insert(0, node);
        node = inner;
    }

    let mut chain = send(Some(head), if allow { "stubs" } else { "expects" }, vec![name], span);
    let mut counted = false;
    let mut pending_count: Option<(String, Expr)> = None;
    for q in qualifiers {
        let ExprNode::Send { method, args, block, .. } = &*q.node else { unreachable!() };
        if block.is_some() {
            return Err(format!("a block on `{}`", method.as_str()));
        }
        let args = args.iter().map(|a| desugar(a, ctx)).collect::<Result<Vec<_>, _>>()?;
        let one = |what: &str| -> Result<Expr, String> {
            match args.as_slice() {
                [a] => Ok(a.clone()),
                _ => Err(format!("`{what}` without exactly one argument")),
            }
        };
        let q_name = method.as_str();
        if pending_count.is_some() && !matches!(q_name, "times" | "time") {
            return Err("`exactly` / `at_least` / `at_most` without `.times`".into());
        }
        match q_name {
            "with" => chain = send(Some(chain), "with", mocha_arguments(args)?, span),
            // Not on an expectation with several values: rspec then expects a call per value, Mocha one.
            "and_return" if !allow && args.len() > 1 => {
                return Err("`and_return` with several values on an expectation (rspec expects a call for each)".into());
            }
            "and_return" if !args.is_empty() => chain = send(Some(chain), "returns", args, span),
            "and_raise" if (1..=2).contains(&args.len()) => chain = send(Some(chain), "raises", args, span),
            "and_yield" => chain = send(Some(chain), "yields", args, span),
            "once" | "twice" | "never" if args.is_empty() && !allow => {
                counted = true;
                chain = send(Some(chain), q_name, Vec::new(), span);
            }
            "thrice" if args.is_empty() && !allow => {
                counted = true;
                chain = send(Some(chain), "times", vec![int_lit(3, span)], span);
            }
            "exactly" | "at_least" | "at_most" if !allow => {
                let n = one(q_name)?;
                // `at_least(:once)` reads without `.times`.
                if let ExprNode::Lit { value: Literal::Sym { value } } = &*n.node {
                    let count = match value.as_str() {
                        "once" => 1,
                        "twice" => 2,
                        "thrice" => 3,
                        _ => return Err(format!("`{q_name}(:{})`", value.as_str())),
                    };
                    counted = true;
                    chain = count_qualifier(chain, q_name, int_lit(count, span), span);
                } else {
                    pending_count = Some((q_name.to_string(), n));
                }
            }
            "times" | "time" if args.is_empty() => {
                let Some((kind, n)) = pending_count.take() else {
                    return Err("`.times` without `exactly` / `at_least` / `at_most`".into());
                };
                counted = true;
                chain = count_qualifier(chain, &kind, n, span);
            }
            other => return Err(format!("`receive(...).{other}`")),
        }
    }
    if pending_count.is_some() {
        return Err("`exactly` / `at_least` / `at_most` without `.times`".into());
    }
    if !positive {
        if counted {
            return Err("`not_to receive` with a count".into());
        }
        chain = send(Some(chain), "never", Vec::new(), span);
    }
    Ok(chain)
}

fn int_lit(n: i64, span: Span) -> Expr {
    Expr::new(span, ExprNode::Lit { value: Literal::Int { value: n } })
}

/// `exactly(n).times` / `at_least(n).times` / `at_most(n).times` in Mocha.
fn count_qualifier(chain: Expr, kind: &str, n: Expr, span: Span) -> Expr {
    let method = match kind {
        "exactly" => "times",
        other => other,
    };
    send(Some(chain), method, vec![n], span)
}

/// `with(...)`'s arguments as Mocha reads them.
fn mocha_arguments(args: Vec<Expr>) -> Result<Vec<Expr>, String> {
    if let [only] = args.as_slice() {
        if is_bare_call(only, "no_args") {
            return Ok(Vec::new());
        }
    }
    args.into_iter().map(mocha_argument).collect()
}

fn mocha_argument(arg: Expr) -> Result<Expr, String> {
    match &*arg.node {
        ExprNode::Const { .. } | ExprNode::Lit { value: Literal::Regex { .. } } | ExprNode::Range { .. } => {
            Err("a constant, Regexp or Range as a `with` argument (rspec matches it with `===`, Mocha with `==`)".into())
        }
        // rspec's `values_match?` compares a Hash's values and an Array's elements with `===` too.
        ExprNode::Hash { entries, .. } if entries.iter().any(|(_, v)| matched_by_case_equality(v)) => {
            Err("a constant, Regexp or Range inside a `with` argument (rspec matches it with `===`, Mocha with `==`)".into())
        }
        ExprNode::Array { elements, .. } if elements.iter().any(matched_by_case_equality) => {
            Err("a constant, Regexp or Range inside a `with` argument (rspec matches it with `===`, Mocha with `==`)".into())
        }
        ExprNode::Send { recv: None, method, args, block: None, .. } => {
            let rename = match method.as_str() {
                "anything" | "instance_of" | "kind_of" => method.as_str(),
                "an_instance_of" => "instance_of",
                "a_kind_of" => "kind_of",
                "any_args" => "any_parameters",
                "hash_including" => "has_entries",
                // A plain helper call (a let, a local method) is a value.
                name if !is_argument_matcher(name) => return Ok(arg),
                other => return Err(format!("the argument matcher `{other}`")),
            };
            if rename != "anything" && args.iter().any(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Str { .. } })) {
                return Err(format!("a String operand to `{method}` (rspec's matcher raises TypeError on it)"));
            }
            let args = args.clone();
            Ok(send(None, rename, args, arg.span))
        }
        _ => Ok(arg),
    }
}

fn matched_by_case_equality(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Const { .. } | ExprNode::Lit { value: Literal::Regex { .. } } | ExprNode::Range { .. } => true,
        ExprNode::Hash { entries, .. } => entries.iter().any(|(_, v)| matched_by_case_equality(v)),
        ExprNode::Array { elements, .. } => elements.iter().any(matched_by_case_equality),
        _ => false,
    }
}

/// rspec-mocks' and rspec-expectations' argument matchers, so a call to
/// one is not mistaken for a plain value.
fn is_argument_matcher(name: &str) -> bool {
    matches!(
        name,
        "anything" | "any_args" | "no_args" | "instance_of" | "an_instance_of" | "kind_of" | "a_kind_of"
            | "hash_including" | "hash_excluding" | "hash_not_including" | "array_including"
            | "array_excluding" | "duck_type" | "boolean" | "satisfy" | "a_string_including"
            | "a_string_matching" | "a_value" | "a_hash_including" | "a_collection_including"
            | "an_object_having_attributes" | "having_attributes" | "match_array"
            | "a_value_within" | "a_truthy_value" | "a_falsey_value" | "a_nil_value"
    ) || name.starts_with("a_") || name.starts_with("an_")
}

/// `double("name", m: v)` is Mocha's `stub("name", m: v)`: an object that
/// answers those messages and refuses any other. `instance_double(K, m:
/// v)` and `class_double` also check that K defines the messages; that
/// check is dropped (a stub of a misspelt method passes here and fails
/// in RSpec), so a suite RSpec passes passes here too.
fn test_double(span: Span, kind: &str, args: &[Expr], ctx: &Ctx<'_>) -> Result<Expr, String> {
    let mut args = args.iter().map(|a| desugar(a, ctx)).collect::<Result<Vec<_>, _>>()?;
    if kind != "double" {
        if args.is_empty() {
            return Err(format!("`{kind}` without the class it doubles"));
        }
        args.remove(0);
    }
    let ok = match args.as_slice() {
        [] => true,
        [a] => matches!(&*a.node, ExprNode::Hash { .. } | ExprNode::Lit { value: Literal::Str { .. } }),
        [a, b] => {
            matches!(&*a.node, ExprNode::Lit { value: Literal::Str { .. } }) && matches!(&*b.node, ExprNode::Hash { .. })
        }
        _ => false,
    };
    if !ok {
        return Err(format!("`{kind}` arguments other than a name and a Hash of answers"));
    }
    Ok(send(None, "stub", args, span))
}

fn is_bare_call(expr: &Expr, name: &str) -> bool {
    matches!(&*expr.node, ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == name && args.is_empty())
}

/// rspec-rails' response matchers, on a request spec's `response`:
///
/// - `have_http_status(x)` is the harness's `assert_response(x)` where
///   Rails' rules are rspec-rails' (all but `:redirect`); otherwise, and
///   for `not_to`, it compares `response.status` by rspec-rails'
///   rules: an Integer exactly, a generic type by the Rack predicate it
///   names (`:success` / `:successful`, `:redirect`, `:missing` /
///   `:not_found`, `:error` / `:server_error`), any other Symbol through
///   the status code table. A status held in a variable goes to
///   `assert_response` too, except a held `:redirect`, which takes the
///   five redirect codes as the literal does; in `not_to` it is refused;
/// - `redirect_to(x)` is `assert_redirected_to(x)`, which rspec-rails
///   delegates to;
/// - `be_<predicate>` for the status predicates of
///   `Rack::Response::Helpers` (`be_successful`, `be_not_found`, ...) is
///   that predicate's status test.
///
/// `Ok(None)` for any other matcher, read as on any value.
fn response_matcher(span: Span, matcher: &Expr, positive: bool, ctx: &Ctx<'_>) -> Result<Option<Expr>, String> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*matcher.node else {
        return Ok(None);
    };
    let args = args.iter().map(|a| desugar(a, ctx)).collect::<Result<Vec<_>, _>>()?;
    let status = || send(Some(send(None, "response", Vec::new(), span)), "status", Vec::new(), span);
    let int = |n: i64| Expr::new(span, ExprNode::Lit { value: Literal::Int { value: n } });
    let between = |lo: i64, hi: i64| {
        Expr::new(
            span,
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::And,
                surface: Default::default(),
                left: send(Some(status()), ">=", vec![int(lo)], span),
                right: send(Some(status()), "<=", vec![int(hi)], span),
            },
        )
    };
    let one_of = |codes: &[i64]| {
        let list = Expr::new(
            span,
            ExprNode::Array { elements: codes.iter().map(|c| int(*c)).collect(), style: Default::default() },
        );
        send(Some(list), "include?", vec![status()], span)
    };
    let check = |cond: Expr| send(None, if positive { "assert" } else { "refute" }, vec![cond], span);
    let name = method.as_str();
    Ok(Some(match name {
        "have_http_status" => {
            let [expected] = args.as_slice() else {
                return Err("`have_http_status` without exactly one argument".into());
            };
            // rspec-rails sends the generic types to the response's Rack
            // predicates (`successful?`, `redirect?`, `not_found?`,
            // `server_error?`); `redirect?` is the five redirect codes, not
            // the 3xx range Rails' own `assert_response :redirect` checks.
            let generic = |sym: &str| match sym {
                "success" | "successful" => Some(between(200, 299)),
                "redirect" => Some(one_of(&[301, 302, 303, 307, 308])),
                "missing" | "not_found" => Some(one_of(&[404])),
                "error" | "server_error" => Some(between(500, 599)),
                _ => None,
            };
            // Where Rails' rules are rspec-rails' own, the harness's
            // `assert_response` (every lane already runs it) answers.
            let assert_response = |arg: Expr| send(None, "assert_response", vec![arg], span);
            let sym = |name: &str| Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name) } });
            if positive {
                match &*expected.node {
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "redirect" => {}
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "successful" => {
                        return Ok(Some(assert_response(sym("success"))));
                    }
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "server_error" => {
                        return Ok(Some(assert_response(sym("error"))));
                    }
                    ExprNode::Lit { .. } => return Ok(Some(assert_response(expected.clone()))),
                    // A status held in a variable: rspec-rails' `:redirect` is the five redirect codes where Rails'
                    // `assert_response` takes the 3xx range, so a held `:redirect` is tested as the literal is.
                    // Read once: the expression is the matcher's one argument, evaluated once by rspec-rails.
                    _ => {
                        let bound = format!("__rspec_status_{}", span.start);
                        let held_redirect = send(Some(var(&bound, span)), "==", vec![sym("redirect")], span);
                        let test = Expr::new(span, ExprNode::If {
                            cond: held_redirect,
                            then_branch: check(one_of(&[301, 302, 303, 307, 308])),
                            else_branch: assert_response(var(&bound, span)),
                        });
                        return Ok(Some(Expr::new(span, ExprNode::Seq { exprs: vec![assign_var(&bound, expected.clone(), span), test] })));
                    }
                }
            }
            match &*expected.node {
                ExprNode::Lit { value: Literal::Int { value } } => check(send(Some(status()), "==", vec![int(*value)], span)),
                ExprNode::Lit { value: Literal::Sym { value } } => match generic(value.as_str()) {
                    Some(cond) => check(cond),
                    None => {
                        let codes = Expr::new(
                            span,
                            ExprNode::Const { path: vec![Symbol::from("ActionController"), Symbol::from("STATUS_CODES")] },
                        );
                        // Not `[]`: an unknown symbol would answer nil, and `refute(status == nil)` passes for every response.
                        let code = send(Some(codes), "fetch", vec![expected.clone()], span);
                        check(send(Some(status()), "==", vec![code], span))
                    }
                },
                _ => return Err("`not_to have_http_status` with a status that is not a literal".into()),
            }
        }
        "redirect_to" => {
            if !positive {
                return Err("`not_to redirect_to`".into());
            }
            let [expected] = args.as_slice() else {
                return Err("`redirect_to` without exactly one argument".into());
            };
            // Not compared as its text: rspec-rails matches a Regexp against the Location, which the harness does not.
            if matches!(&*expected.node, ExprNode::Lit { value: Literal::Regex { .. } }) {
                return Err("`redirect_to` with a Regexp".into());
            }
            send(None, "assert_redirected_to", vec![expected.clone()], span)
        }
        _ if args.is_empty() => {
            // Rack::Response::Helpers.
            let cond = match name.strip_prefix("be_").unwrap_or_default() {
                "informational" => between(100, 199),
                "successful" => between(200, 299),
                "redirection" => between(300, 399),
                "client_error" => between(400, 499),
                "server_error" => between(500, 599),
                "invalid" => {
                    let below = send(Some(status()), "<", vec![int(100)], span);
                    let above = send(Some(status()), ">=", vec![int(600)], span);
                    Expr::new(span, ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left: below, right: above })
                }
                "ok" => one_of(&[200]),
                "created" => one_of(&[201]),
                "accepted" => one_of(&[202]),
                "no_content" => one_of(&[204]),
                "moved_permanently" => one_of(&[301]),
                "redirect" => one_of(&[301, 302, 303, 307, 308]),
                "bad_request" => one_of(&[400]),
                "unauthorized" => one_of(&[401]),
                "forbidden" => one_of(&[403]),
                "not_found" => one_of(&[404]),
                "method_not_allowed" => one_of(&[405]),
                "not_acceptable" => one_of(&[406]),
                "request_timeout" => one_of(&[408]),
                "precondition_failed" => one_of(&[412]),
                "unprocessable" => one_of(&[422]),
                // Not a status test: Rack's `empty?` is on `Rack::Response` and reads the body, which Rails' response does not
                // answer through `Rack::Response::Helpers`.
                "empty" => return Err("`be_empty` on a request spec's `response`".into()),
                _ => return Ok(None),
            };
            check(cond)
        }
        _ => return Ok(None),
    }))
}

/// The body of `expect { body }`'s block. It runs in the example's own
/// scope here, so a block that jumps out (`next`, `break`, `return`)
/// would mean something else there and is refused.
fn lambda_body(block: &Expr) -> Result<Expr, String> {
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*block.node else {
        return Err("a block argument to `expect`".into());
    };
    if !params.is_empty() || rest_param.is_some() || !extra_params.is_empty() || block_param.is_some() {
        return Err("block parameters on `expect { }`".into());
    }
    if jumps(body) {
        return Err("`next`, `break` or `return` inside `expect { }`".into());
    }
    Ok(body.clone())
}

fn jumps(expr: &Expr) -> bool {
    jumps_in(expr, false)
}

/// `nested`: inside a block given to a call in the body. That block owns
/// its `next` and `break`, but a `return` in it still leaves the example,
/// which RSpec reports as a LocalJumpError. A lambda (`-> { }`,
/// `lambda { }`, or either given as `&->`) owns its `return` as well.
fn jumps_in(expr: &Expr, nested: bool) -> bool {
    match &*expr.node {
        ExprNode::Return { .. } => return true,
        ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Redo | ExprNode::Retry if !nested => return true,
        ExprNode::Lambda { .. } => return false,
        // A loop owns its `next` and `break`; a `return` in it still leaves the example.
        ExprNode::While { cond, body, .. } => return jumps_in(cond, nested) || jumps_in(body, true),
        _ => {}
    }
    // `lambda { }` or `Kernel.lambda { }`: only its block is the lambda's, not its arguments.
    let builds_lambda = matches!(&*expr.node, ExprNode::Send { recv, method, .. } if method.as_str() == "lambda"
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::Const { path } if path.iter().all(|c| matches!(c.as_str(), "" | "Kernel")))));
    let mut found = false;
    let mut probe = expr.clone();
    let block: Option<*const Expr> = match &*probe.node {
        ExprNode::Send { block: Some(b), .. } | ExprNode::Apply { block: Some(b), .. } => Some(b as *const Expr),
        _ => None,
    };
    probe.node.for_each_child_mut(&mut |child| {
        found |= if block == Some(child as *const Expr) {
            match &*child.node {
                ExprNode::Lambda { .. } if builds_lambda || matches!(child.hint(), Some(IrHint::StrictLambdaBlock)) => false,
                ExprNode::Lambda { body, .. } => jumps_in(body, true),
                _ => jumps_in(child, true),
            }
        } else {
            jumps_in(child, nested)
        };
    });
    found
}

/// `expect { body }.to raise_error(...)` / `change(...)`.
fn block_expectation(
    span: Span,
    body: Expr,
    positive: bool,
    matcher: &Expr,
    ctx: &Ctx<'_>,
) -> Result<Expr, String> {
    // Peel the qualifier chain: `change(X, :count).by(1)` is
    // `by(1)` sent to `change(X, :count)`.
    let mut qualifiers: Vec<(String, Vec<Expr>)> = Vec::new();
    let mut base = matcher;
    while let ExprNode::Send { recv: Some(inner), method, args, block: None, .. } = &*base.node {
        let args = args.iter().map(|a| desugar(a, ctx)).collect::<Result<Vec<_>, _>>()?;
        qualifiers.insert(0, (method.as_str().to_string(), args));
        base = inner;
    }
    let ExprNode::Send { recv: None, method, args, block, .. } = &*base.node else {
        return Err("this matcher on a block expectation".into());
    };
    let args = args.iter().map(|a| desugar(a, ctx)).collect::<Result<Vec<_>, _>>()?;
    if ctx.custom_matchers.iter().any(|m| m == method.as_str()) {
        return Err(format!("the custom matcher `{}`", method.as_str()));
    }
    match method.as_str() {
        "raise_error" | "raise_exception" => {
            if block.is_some() {
                return Err("a block on `raise_error`".into());
            }
            if let Some((q, _)) = qualifiers.first() {
                return Err(format!("`raise_error(...).{q}`"));
            }
            raise_error_expectation(span, body, positive, args)
        }
        "change" => {
            // `change(receiver, :message)` evaluates the receiver once, as `change` is called; the message goes to that object twice.
            let mut receiver: Option<Expr> = None;
            let value = match (args.as_slice(), block) {
                ([], Some(b)) => lambda_body(&desugar(b, ctx)?)?,
                ([recv, name], None) => match &*name.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => {
                        let bound = format!("__rspec_receiver_{}", span.start);
                        receiver = Some(assign_var(&bound, recv.clone(), span));
                        send(Some(var(&bound, span)), value.as_str(), Vec::new(), span)
                    }
                    _ => return Err("`change(receiver, message)` with a message that is not a symbol".into()),
                },
                _ => return Err("this form of `change`".into()),
            };
            let expectation = change_expectation(span, body, positive, value, qualifiers)?;
            Ok(match receiver {
                Some(bind) => Expr::new(span, ExprNode::Seq { exprs: vec![bind, expectation] }),
                None => expectation,
            })
        }
        other => Err(format!("the `{other}` matcher on a block expectation")),
    }
}

/// `raise_error` with no argument matches any `Exception`, as in RSpec. A
/// String message must equal the error's message; a Regexp must match it.
///
/// ```ruby
/// __rspec_error = assert_raises(Klass) { body }   # lowered later
/// assert(__rspec_error.message == "text")         # with a message
/// ```
///
/// `not_to raise_error` here takes no argument (RSpec runs one and warns
/// of a false positive; this lowering refuses it), and means: run the
/// block; an exception fails the example.
fn raise_error_expectation(span: Span, body: Expr, positive: bool, args: Vec<Expr>) -> Result<Expr, String> {
    if !positive {
        if !args.is_empty() {
            return Err("`not_to raise_error` with an argument (a Roundhouse limit: RSpec runs it and warns of a false positive)".into());
        }
        return Ok(Expr::new(
            span,
            ExprNode::BeginRescue { body, rescues: Vec::new(), else_branch: None, ensure: None, implicit: false },
        ));
    }
    let is_message = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Regex { .. } });
    let is_class = |e: &Expr| matches!(&*e.node, ExprNode::Const { .. });
    let (class, message) = match args.as_slice() {
        [] => (None, None),
        [c] if is_class(c) => (Some(c.clone()), None),
        [m] if is_message(m) => (None, Some(m.clone())),
        [c, m] if is_class(c) && is_message(m) => (Some(c.clone()), Some(m.clone())),
        _ => return Err("`raise_error` arguments other than a constant class and a literal message".into()),
    };
    let class = class.unwrap_or_else(|| constant(&["Exception".to_string()], span));
    let block = Expr::new(
        span,
        ExprNode::Lambda {
            params: Vec::new(),
            rest_param: None,
            extra_params: Vec::new(),
            block_param: None,
            block_locals: Vec::new(),
            body,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let raises = Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("assert_raises"),
            args: vec![class],
            block: Some(block),
            parenthesized: true,
        },
    );
    let Some(message) = message else { return Ok(raises) };
    let error = "__rspec_error";
    // RSpec's own source for the text: `original_message` where the error has one (a NameError's undecorated text).
    let text = Expr::new(
        span,
        ExprNode::If {
            cond: send(Some(var(error, span)), "respond_to?", vec![Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from("original_message") } })], span),
            then_branch: send(Some(send(Some(var(error, span)), "original_message", Vec::new(), span)), "to_s", Vec::new(), span),
            else_branch: send(Some(send(Some(var(error, span)), "message", Vec::new(), span)), "to_s", Vec::new(), span),
        },
    );
    let check = match &*message.node {
        ExprNode::Lit { value: Literal::Regex { .. } } => send(Some(message.clone()), "match?", vec![text], span),
        _ => send(Some(text), "==", vec![message.clone()], span),
    };
    Ok(Expr::new(
        span,
        ExprNode::Seq { exprs: vec![assign_var(error, raises, span), send(None, "assert", vec![check], span)] },
    ))
}

/// `change { value }` / `change(receiver, :message)`, as RSpec's
/// `ChangeDetails` computes it: the value and its `hash` before the block
/// and after it, the value itself not copied, so that a value changed in
/// place reads as a change through its `hash`.
///
/// ```ruby
/// __rspec_by_N = 1                                  # .by(1), read first
/// __rspec_before_N = value
/// __rspec_before_hash_N = __rspec_before_N.hash
/// body
/// __rspec_after_N = value
/// __rspec_after_hash_N = __rspec_after_N.hash
/// __rspec_delta_N = __rspec_after_N - __rspec_before_N
/// assert(__rspec_by_N === __rspec_delta_N || __rspec_delta_N == __rspec_by_N)
/// ```
///
/// `N` is the expectation's offset, so a nested `change` keeps its own
/// names. `from` / `to` / a bare `change` also need the value to have
/// changed (`before != after || before_hash != after_hash`); `from` is
/// matched before the block runs. Expected values match the way RSpec's
/// `values_match?` does for plain values: `expected === actual ||
/// actual == expected`.
fn change_expectation(
    span: Span,
    body: Expr,
    positive: bool,
    value: Expr,
    qualifiers: Vec<(String, Vec<Expr>)>,
) -> Result<Expr, String> {
    // Names of this expectation's own: a nested `change` in the block must not overwrite them.
    let at = span.start;
    let name = |base: &str| format!("__rspec_{base}_{at}");
    let (before, after, before_hash, after_hash) = (name("before"), name("after"), name("before_hash"), name("after_hash"));
    let mut by: Option<(String, Expr)> = None;
    let mut from: Option<Expr> = None;
    let mut to: Option<Expr> = None;
    // Each argument as its call in the chain runs, in the chain's order (`.to(…).from(…)` reads `to`'s first).
    let mut stmts = Vec::new();
    for (qualifier, args) in qualifiers {
        let [arg] = args.as_slice() else {
            return Err(format!("`change.{qualifier}` without exactly one argument"));
        };
        // RSpec matches an Array or Hash expected element by element (`Integer` against an element);
        // only a whole-value match is lowered, so a pattern inside one is refused.
        if matches!(qualifier.as_str(), "from" | "to") && collection_with_patterns(arg) {
            return Err(format!("`change.{qualifier}` with a pattern inside an Array or Hash"));
        }
        let slot = match qualifier.as_str() {
            "by" | "by_at_least" | "by_at_most" if by.is_none() => "by",
            "from" if from.is_none() => "from",
            "to" if to.is_none() => "to",
            _ => return Err(format!("`change.{qualifier}` here")),
        };
        let bound = name(slot);
        stmts.push(assign_var(&bound, arg.clone(), span));
        let read = var(&bound, span);
        match slot {
            "by" => by = Some((qualifier.clone(), read)),
            "from" => from = Some(read),
            _ => to = Some(read),
        }
    }
    if by.is_some() && (from.is_some() || to.is_some()) {
        return Err("`change` with both `by` and `from` / `to`".into());
    }
    if !positive && (by.is_some() || to.is_some()) {
        return Err("`not_to change` with `by` or `to`".into());
    }

    // RSpec's ChangeDetails: the value is not copied; its `hash` before and after tells an in-place change apart.
    stmts.push(assign_var(&before, value.clone(), span));
    stmts.push(assign_var(&before_hash, send(Some(var(&before, span)), "hash", Vec::new(), span), span));
    let assert = |cond: Expr| send(None, "assert", vec![cond], span);
    // `from` matches before the event runs, as RSpec matches it on the value it yields then.
    let from_matched = from.map(|x| {
        let matched = name("from_matched");
        stmts.push(assign_var(&matched, values_match(x, var(&before, span), span), span));
        var(&matched, span)
    });
    stmts.push(body);
    stmts.push(assign_var(&after, value, span));
    stmts.push(assign_var(&after_hash, send(Some(var(&after, span)), "hash", Vec::new(), span), span));

    let changed = Expr::new(
        span,
        ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::Or,
            surface: Default::default(),
            left: send(Some(var(&before, span)), "!=", vec![var(&after, span)], span),
            right: send(Some(var(&before_hash, span)), "!=", vec![var(&after_hash, span)], span),
        },
    );
    match by {
        Some((kind, n)) => {
            // The delta once: a matcher compares it twice (`===`, then `==`).
            let delta = name("delta");
            stmts.push(assign_var(&delta, send(Some(var(&after, span)), "-", vec![var(&before, span)], span), span));
            stmts.push(assert(match kind.as_str() {
                "by" => values_match(n, var(&delta, span), span),
                "by_at_least" => send(Some(var(&delta, span)), ">=", vec![n], span),
                _ => send(Some(var(&delta, span)), "<=", vec![n], span),
            }));
        }
        None => {
            if let Some(m) = from_matched {
                stmts.push(assert(m));
            }
            // The change first: RSpec never asks `to`'s matcher of a value the event left as it was.
            stmts.push(send(None, if positive { "assert" } else { "refute" }, vec![changed], span));
            if let Some(y) = to {
                stmts.push(assert(values_match(y, var(&after, span), span)));
            }
        }
    }
    Ok(Expr::new(span, ExprNode::Seq { exprs: stmts }))
}

/// An Array or Hash literal holding something other than plain literals (a class, a matcher, a
/// lambda), which RSpec would match element by element.
fn collection_with_patterns(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Array { elements, .. } => elements.iter().any(|el| !plain_literal(el)),
        ExprNode::Hash { entries, .. } => entries.iter().any(|(k, v)| !plain_literal(k) || !plain_literal(v)),
        _ => false,
    }
}

fn plain_literal(e: &Expr) -> bool {
    match &*e.node {
        // Not a plain value: RSpec matches a Regexp against the element (`to([/ready/])`), where `==` compares them.
        ExprNode::Lit { value: crate::expr::Literal::Regex { .. } } => false,
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(plain_literal),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| plain_literal(k) && plain_literal(v)),
        _ => false,
    }
}

/// RSpec's `values_match?(expected, actual)` for plain values.
fn values_match(expected: Expr, actual: Expr, span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::Or,
            surface: Default::default(),
            left: send(Some(expected.clone()), "===", vec![actual.clone()], span),
            right: send(Some(actual), "==", vec![expected], span),
        },
    )
}

fn var(name: &str, span: Span) -> Expr {
    Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: Symbol::from(name) })
}

fn assign_var(name: &str, value: Expr, span: Span) -> Expr {
    Expr::new(
        span,
        ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: Symbol::from(name) }, value },
    )
}

/// What `matcher` checks of `actual`, as conditions that hold when the
/// matcher matches: `(cond, true)` means the match is `cond` being truthy,
/// `(cond, false)` that it is `cond` being falsy (`be_falsey`).
fn matcher_conditions(
    matcher: &Expr,
    actual: Expr,
    ctx: &Ctx<'_>,
) -> Result<Vec<(Expr, bool)>, String> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*matcher.node else {
        return Err("this matcher".into());
    };
    let span = matcher.span;
    let args: Vec<Expr> = args.iter().map(|a| desugar(a, ctx)).collect::<Result<_, _>>()?;
    let name = method.as_str();
    if ctx.custom_matchers.iter().any(|m| m == name) {
        return Err(format!("the custom matcher `{name}`"));
    }
    let call = |m: &str, args: Vec<Expr>| send(Some(actual.clone()), m, args, span);
    let one = |args: &[Expr]| -> Result<Expr, String> {
        match args {
            [a] => Ok(a.clone()),
            _ => Err(format!("`{name}` without exactly one argument")),
        }
    };
    Ok(match name {
        "eq" => vec![(call("==", vec![one(args.as_slice())?]), true)],
        "eql" => vec![(call("eql?", vec![one(args.as_slice())?]), true)],
        "equal" | "be" if !args.is_empty() => vec![(call("equal?", vec![one(args.as_slice())?]), true)],
        "be_nil" if args.is_empty() => vec![(call("nil?", Vec::new()), true)],
        "be_truthy" if args.is_empty() => vec![(actual, true)],
        "be_falsey" | "be_falsy" if args.is_empty() => vec![(actual, false)],
        "be_a" | "be_an" | "be_kind_of" | "be_a_kind_of" => vec![(call("kind_of?", vec![one(args.as_slice())?]), true)],
        "be_instance_of" | "be_an_instance_of" => vec![(call("instance_of?", vec![one(args.as_slice())?]), true)],
        "include" if !args.is_empty() => {
            if args.iter().any(|a| matches!(&*a.node, ExprNode::Hash { .. })) {
                return Err("`include` with a Hash (key/value inclusion)".into());
            }
            args.into_iter().map(|a| (call("include?", vec![a]), true)).collect()
        }
        // `be_true` / `be_false` left RSpec in 3.0; `be_truthy` replaced them.
        "be_true" | "be_false" => return Err(format!("`{name}` (removed in RSpec 3)")),
        // Matchers RSpec, rspec-rails and Capybara define under a `be_` or
        // `have_` name; the dynamic predicate rule below would read them
        // as a call to a predicate the object does not have.
        "be_a_new" | "be_within" | "be_routable" | "have_attributes" | "have_http_status"
        | "have_received" | "have_been_enqueued" | "have_enqueued_job" | "have_enqueued_mail"
        | "have_been_performed" | "have_performed_job" | "have_broadcasted_to" | "have_been_made"
        | "have_content" | "have_text" | "have_css" | "have_selector" | "have_current_path"
        | "have_link" | "have_button" | "have_field" | "have_rendered" | "have_enqueued_sidekiq_job" => {
            return Err(format!("the `{name}` matcher"));
        }
        _ => {
            if let Some(pred) = name.strip_prefix("be_") {
                vec![(call(&format!("{pred}?"), args), true)]
            } else if let Some(pred) = name.strip_prefix("have_") {
                vec![(call(&format!("has_{pred}?"), args), true)]
            } else {
                return Err(format!("the `{name}` matcher"));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARTICLE: &str = r#"
require "rails_helper"

RSpec.describe Article, type: :model do
  let(:title) { "Hello" }
  let(:article) { Article.new(title: title, body: "Long enough body") }

  it "is valid" do
    expect(article).to be_valid
  end

  context "without a title" do
    let(:title) { nil }

    before { article.validate }

    it "is invalid" do
      expect(article).not_to be_valid
      expect(article.errors[:title]).to include("can't be blank")
    end
  end
end
"#;

    fn ingest(src: &str) -> Vec<TestModule> {
        ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").expect("ingest")
    }

    fn helper<'a>(tm: &'a TestModule, name: &str) -> &'a MethodDef {
        tm.helpers.iter().find(|h| h.name.as_str() == name).unwrap_or_else(|| panic!("no helper {name}"))
    }

    #[test]
    fn every_group_with_examples_is_a_module_named_by_file_and_group() {
        let tms = ingest(ARTICLE);
        let names: Vec<&str> = tms.iter().map(|tm| tm.name.0.as_str()).collect();
        assert_eq!(names, ["ModelsArticleSpec", "ModelsArticleWithoutATitleSpec"]);
        assert!(tms.iter().all(|tm| tm.target.as_ref().map(|t| t.0.as_str()) == Some("Article")));
        assert!(tms.iter().all(|tm| tm.parent.as_ref().map(|p| p.0.as_str()) == Some("ActiveSupport::TestCase")));
        assert_eq!(tms[0].tests.len(), 1);
        assert_eq!(tms[1].tests[0].name, "is invalid");
    }

    // An inner `let` replaces the outer one in the inner group only.
    #[test]
    fn an_inner_let_overrides_the_outer_one() {
        let tms = ingest(ARTICLE);
        let outer = format!("{:?}", helper(&tms[0], "title").body);
        let inner = format!("{:?}", helper(&tms[1], "title").body);
        assert!(outer.contains("Hello"), "{outer}");
        assert!(inner.contains("Nil") && !inner.contains("Hello"), "{inner}");
        // Both groups still see `article`, and the implicit subject.
        helper(&tms[1], "article");
        helper(&tms[1], "subject");
    }

    #[test]
    fn hooks_of_enclosing_groups_become_the_setup() {
        let tms = ingest(ARTICLE);
        assert!(tms[0].setup.is_none());
        let setup = format!("{:?}", tms[1].setup.as_ref().expect("setup"));
        assert!(setup.contains("validate"), "{setup}");
    }

    // `expect(a).to eq(b)` keeps RSpec's operand order: `a == b`.
    #[test]
    fn expectations_become_assertions() {
        let src = "RSpec.describe Article do\n  it \"x\" do\n    expect(1 + 1).to eq(2)\n    expect(nil).not_to be_truthy\n  end\nend\n";
        let tms = ingest(src);
        let body = &tms[0].tests[0].body;
        let ExprNode::Seq { exprs } = &*body.node else { panic!("{body:?}") };
        let ExprNode::Send { recv: None, method, args, .. } = &*exprs[0].node else { panic!("{:?}", exprs[0]) };
        assert_eq!(method.as_str(), "assert");
        let ExprNode::Send { recv: Some(lhs), method: eq, .. } = &*args[0].node else { panic!("{:?}", args[0]) };
        assert_eq!(eq.as_str(), "==");
        assert!(matches!(&*lhs.node, ExprNode::Send { method, .. } if method.as_str() == "+"));
        let ExprNode::Send { method, .. } = &*exprs[1].node else { panic!() };
        assert_eq!(method.as_str(), "refute");
    }

    #[test]
    fn let_bang_runs_at_its_place_among_the_hooks() {
        let src = "RSpec.describe Article do\n  before { setup_one }\n  let!(:article) { Article.create }\n  before { setup_two }\n  it \"x\" do\n    expect(article).to be_persisted\n  end\nend\n";
        let tms = ingest(src);
        let setup = tms[0].setup.as_ref().unwrap();
        let ExprNode::Seq { exprs } = &*setup.node else { panic!("{setup:?}") };
        let methods: Vec<String> = exprs
            .iter()
            .map(|e| match &*e.node {
                ExprNode::Send { method, .. } => method.as_str().to_string(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(methods, ["setup_one", "article", "setup_two"]);
    }

    #[test]
    fn duplicate_descriptions_get_distinct_test_names() {
        let src = "describe Article do\n  it \"works\" do\n    expect(1).to eq(1)\n  end\n  it \"works\" do\n    expect(2).to eq(2)\n  end\nend\n";
        let tms = ingest(src);
        let names: Vec<&str> = tms[0].tests.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["works", "works 2"]);
    }

    // `return` leaves the example, a LocalJumpError in RSpec, in a loop or
    // not; a lambda owns its own.
    #[test]
    fn a_return_that_leaves_the_example_is_refused() {
        for body in ["return", "return if ready?", "[1].each { return }", "proc { return }.call", "[1].each(&proc { return })", "lambda([1].each { return }) { }"] {
            assert!(refused(body).contains("`return` in an example"), "{body}");
        }
        for body in ["-> { return 5 }.call", "f = lambda { return 5 }\n    f.call", "next"] {
            ingest(&example(body));
        }
    }

    // A lambda given as a block, or built by `Kernel.lambda`, too.
    #[test]
    fn a_return_a_lambda_owns_is_read_however_it_is_written() {
        let refusals: Vec<&str> = ["[1].each(&->(n) { return 5 })", "[1].each(&lambda { |n| return 5 })", "Kernel.lambda { return 5 }.call", "::Kernel.lambda { return 5 }.call"]
            .into_iter()
            .filter(|body| ingest_spec_files(example(body).as_bytes(), "/app/spec/models/article_spec.rb").is_err())
            .collect();
        assert!(refusals.is_empty(), "{refusals:?}");
    }

    // The argument of `lambda` runs in the hook, not in the lambda.
    #[test]
    fn a_return_in_a_lambda_calls_argument_leaves_the_hook() {
        let src = "describe Article do\n  before { lambda([1].each { return }) { } }\n  it(\"x\") { }\nend\n";
        let err = ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").unwrap_err().to_string();
        assert!(err.contains("`return` in a `before` hook"), "{err}");
    }

    #[test]
    fn a_grouped_receiver_is_a_shared_strings_change_too() {
        let shape = "%w[a].each { |s| it(\"x\") { (s) << \"b\" }\n it(\"y\") { expect(s).to eq(\"a\") } }";
        let err = loop_example_names(shape).unwrap_err().to_string();
        assert!(err.contains("String `s` that one example changes"), "{err}");
    }

    // Names the emit would give one method (`test_adds`) are numbered
    // apart too, past a description that already ends in the number.
    #[test]
    fn descriptions_emitted_alike_get_distinct_test_names() {
        let src = "describe Article do\n  it \"adds +\" do\n  end\n  it \"adds 2\" do\n  end\n  it \"adds -\" do\n  end\nend\n";
        let tms = ingest(src);
        let names: Vec<&str> = tms[0].tests.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["adds +", "adds 2", "adds - 3"]);
        let src = format!("describe Article do\n{}end\n", "  it(\"works\") { }\n  it(\"works 2\") { }\n".repeat(2));
        let tms = ingest(&src);
        let names: Vec<&str> = tms[0].tests.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["works", "works 2", "works 3", "works 2 2"]);
    }

    fn loop_example_names(shape: &str) -> IngestResult<Vec<String>> {
        let src = format!("describe Article do\n  {shape}\nend\n");
        let tms = ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb")?;
        Ok(tms.iter().flat_map(|tm| tm.tests.iter().map(|t| t.name.clone())).collect())
    }

    // An example per element, as RSpec declares them when the group's
    // body runs the loop.
    #[test]
    fn a_loop_over_a_literal_declares_an_example_per_element() {
        for (shape, expected) in [
            ("[1, 2].each do |n|\n    it \"doubles #{n}\" do\n      expect(n).to eq(n)\n    end\n  end", vec!["doubles 1", "doubles 2"]),
            ("{ \"a\" => 1, b: nil }.each do |k, v|\n    specify \"#{k} is #{v}\" do\n      expect(k).to eq(v)\n    end\n  end", vec!["a is 1", "b is "]),
            ("[[:one, 1], [:two, 2]].each do |name, n|\n    example \"#{name} #{n}\" do\n    end\n  end", vec!["one 1", "two 2"]),
            ("%w[a b].each { |x| it(x) { expect(x).to eq(x) } }", vec!["a", "b"]),
            ("%i[a b].each { |x| it(\"has #{x}\") { expect(x).to eq(x) } }", vec!["has a", "has b"]),
            // RSpec runs both; so does a loop whose description names no element.
            ("[1, 2].each { |n| it(\"works\") { expect(n).to eq(n) } }", vec!["works", "works 2"]),
            ("[1, 2].each { |n| it { expect(n).to eq(n) } }", vec!["example at line 2", "example at line 2 2"]),
            // Its own String, changed by the one example that reads it; read by both, changed by neither.
            ("%w[a].each { |s| it(\"x\") { s << \"b\" }\n it(\"y\") { } }", vec!["x", "y"]),
            ("%w[a].each { |s| it(\"x\") { s + \"b\" }\n it(\"y\") { s.upcase } }", vec!["x", "y"]),
            // Pending in RSpec: no test.
            ("[1, 2].each { |n| it \"later #{n}\" }", vec![]),
        ] {
            assert_eq!(loop_example_names(shape).expect(shape), expected, "{shape}");
        }
    }

    #[test]
    fn a_loop_it_cannot_unroll_is_refused() {
        for (shape, why) in [
            ("NAMES.each { |x| it(x) { } }", "does not iterate a literal"),
            ("[x, y].each { |n| it(\"n\") { } }", "not a plain literal"),
            ("[1, 2].each_with_index { |n, i| it(\"#{n}\") { } }", "not `each` over a literal"),
            ("[1, 2].each { it(\"#{_1}\") { } }", "not plain names"),
            ("{ a: 1, a: 2 }.each { |k, v| it(\"#{v}\") { } }", "repeats a key"),
            ("[1, 2].each { |n| it(\"#{n + 1}\") { } }", "one description string"),
            ("[1, 2].each { |n| it(\"#{n}\") { n += 1 } }", "more than read the parameters"),
            ("[1].each { |n| it(\"#{n}\") { return if n == 1 } }", "`return` in an example"),
            // RSpec hands both examples one String.
            ("%w[a].each { |s| it(\"x\") { s << \"b\" }\n it(\"y\") { expect(s).to eq(\"a\") } }", "String `s` that one example changes"),
            ("[1, 2].each { |n| let(:x) { n } }", "`let(:x) { n }` in a loop"),
            ("[1, 2].each { |n| context(\"with #{n}\") { it(\"x\") { } } }", "in a loop in an example group"),
            ("[1, 2].each { |n| [3].each { |m| it(\"#{m}\") { } } }", "in a loop in an example group"),
        ] {
            let err = loop_example_names(shape).expect_err(shape).to_string();
            assert!(err.contains(why), "{shape}: {err}");
        }
    }

    #[test]
    fn pending_examples_are_not_tests() {
        let src = "describe Article do\n  it \"later\"\n  xit \"off\" do\n    raise\n  end\n  it \"now\" do\n    expect(1).to eq(1)\n  end\nend\n";
        let tms = ingest(src);
        let names: Vec<&str> = tms[0].tests.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["now"]);
    }

    #[test]
    fn an_unsupported_matcher_is_refused_by_name() {
        let src = "describe Article do\n  it \"x\" do\n    expect(Article.all).to contain_exactly(1)\n  end\nend\n";
        let err = ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").unwrap_err();
        assert!(err.to_string().contains("contain_exactly"), "{err}");
    }

    #[test]
    fn a_string_class_operand_is_refused() {
        for m in ["instance_of", "an_instance_of", "kind_of"] {
            let src = format!("describe Article do\n  it \"x\" do\n    allow(Article).to receive(:find).with({m}(\"Integer\"))\n  end\nend\n");
            let err = ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").unwrap_err();
            assert!(err.to_string().contains("a String operand"), "{err}");
            let ok = src.replace("(\"Integer\")", "(Integer)");
            assert!(ingest_spec_files(ok.as_bytes(), "/app/spec/models/article_spec.rb").is_ok(), "{ok}");
        }
    }

    fn body_of(src: &str) -> String {
        let tms = ingest(src);
        format!("{:?}", tms[0].tests[0].body)
    }

    fn example(body: &str) -> String {
        format!("describe Article do\n  it \"x\" do\n    {body}\n  end\nend\n")
    }

    #[test]
    fn raise_error_becomes_assert_raises_with_the_block() {
        let body = body_of(&example("expect { Article.find(1) }.to raise_error(ActiveRecord::RecordNotFound)"));
        assert!(body.contains("assert_raises") && body.contains("RecordNotFound") && body.contains("find"), "{body}");
        // No class: any Exception, as in RSpec.
        let body = body_of(&example("expect { boom }.to raise_error"));
        assert!(body.contains("assert_raises") && body.contains("\"Exception\""), "{body}");
        // A literal message must equal the error's message.
        let body = body_of(&example("expect { boom }.to raise_error(ArgumentError, \"bad\")"));
        assert!(body.contains("__rspec_error") && body.contains("message") && body.contains("\"==\""), "{body}");
    }

    #[test]
    fn not_to_raise_error_runs_the_block() {
        let body = body_of(&example("expect { work }.not_to raise_error"));
        assert!(!body.contains("assert_raises") && body.contains("work"), "{body}");
        let src = example("expect { work }.not_to raise_error(ArgumentError)");
        assert!(ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").is_err());
    }

    #[test]
    fn change_by_compares_the_values_around_the_block() {
        let tms = ingest(&example("expect { Article.create! }.to change(Article, :count).by(1)"));
        fn kinds(e: &Expr, out: &mut Vec<String>) {
            match &*e.node {
                ExprNode::Seq { exprs } => exprs.iter().for_each(|e| kinds(e, out)),
                ExprNode::Assign { target: LValue::Var { name, .. }, .. } => out.push(format!("{} =", name.as_str())),
                ExprNode::Send { method, .. } => out.push(method.as_str().to_string()),
                other => out.push(format!("{other:?}")),
            }
        }
        let mut order = Vec::new();
        kinds(&tms[0].tests[0].body, &mut order);
        // Without the expectation's own offset suffix.
        let order: Vec<String> = order
            .into_iter()
            .map(|k| match k.strip_suffix(" =").and_then(|n| n.rsplit_once('_')) {
                Some((base, n)) if n.chars().all(|c| c.is_ascii_digit()) => format!("{base} ="),
                _ => k,
            })
            .collect();
        // `by`'s argument is read first, as RSpec builds the matcher before the block; the delta once.
        assert_eq!(
            order,
            ["__rspec_receiver =", "__rspec_by =", "__rspec_before =", "__rspec_before_hash =", "create!", "__rspec_after =", "__rspec_after_hash =", "__rspec_delta =", "assert"]
        );
    }

    #[test]
    fn change_from_to_compares_hashes_and_needs_a_change() {
        let body = body_of(&example("expect { list << 1 }.to change { list }.from([]).to([1])"));
        assert!(!body.contains("dup") && body.contains("\"hash\"") && body.contains("\"!=\"") && body.contains("\"===\""), "{body}");
        for refused in [
            "expect { x }.not_to change { y }.by(1)",
            "expect { x }.to change { y }.by(1).from(0)",
            "expect { x }.to output(\"a\").to_stdout",
            "expect { next }.to change { y }",
            // RSpec matches the Regexp against the element; `==` would compare the arrays.
            "expect { list << \"ready\" }.to change { list }.to([/ready/])",
            "expect { h[:a] = \"ready\" }.to change { h }.to({ a: /ready/ })",
            // `return` in a nested block leaves the example: LocalJumpError in RSpec.
            "expect { list.each { |i| return if i.nil? } }.to change { y }",
        ] {
            let src = example(refused);
            assert!(ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").is_err(), "{refused}");
        }
    }

    // A nested block owns its `next`; a lambda literal owns its `return`.
    // Both run the same in RSpec, so the example is read.
    #[test]
    fn a_jump_its_own_block_or_lambda_owns_is_read() {
        for kept in [
            "expect { list.each { |i| next if i.nil? } }.to change { y }",
            "expect { f = -> { return 5 }; f.call }.to change { y }",
        ] {
            let src = example(kept);
            assert!(ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").is_ok(), "{kept}");
        }
    }

    // RSpec runs `after` hooks inner group first, each group's in reverse.
    #[test]
    fn after_hooks_become_teardown_inner_first() {
        let src = "describe Article do\n  after { outer_one }\n  after { outer_two }\n  context \"c\" do\n    after { inner }\n    it \"x\" do\n      expect(1).to eq(1)\n    end\n  end\nend\n";
        let tms = ingest(src);
        let teardown = helper(&tms[0], "teardown");
        // Each hook in its own `ensure`, `super` innermost: a raising hook still runs the ones after it.
        let mut order: Vec<&str> = Vec::new();
        let mut at = &teardown.body;
        while let ExprNode::BeginRescue { body, ensure: Some(ensure), .. } = &*at.node {
            let inner = match &*body.node {
                ExprNode::Send { method, recv: Some(r), .. } if method.as_str() == "call" => match &*r.node {
                    ExprNode::Lambda { body, .. } => body,
                    _ => body,
                },
                _ => body,
            };
            order.push(match &*inner.node {
                ExprNode::Send { method, .. } => method.as_str(),
                _ => "?",
            });
            at = ensure;
        }
        assert!(matches!(&*at.node, ExprNode::Super { .. }));
        assert_eq!(order, ["inner", "outer_two", "outer_one"]);
    }

    const RAILS_HELPER: &str = r#"require "spec_helper"
ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
abort("The Rails environment is running in production mode!") if Rails.env.production?
require "rspec/rails"
Dir[Rails.root.join("spec", "support", "**", "*.rb")].sort.each { |f| require f }
begin
  ActiveRecord::Migration.maintain_test_schema!
rescue ActiveRecord::PendingMigrationError => e
  abort e.to_s.strip
end
RSpec.configure do |config|
  config.fixture_paths = [Rails.root.join("spec/fixtures")]
  config.use_transactional_fixtures = true
  config.infer_spec_type_from_file_location!
  config.filter_rails_from_backtrace!
  config.before { global_setup }
  config.before(:each, type: :request) { host! "test.host" }
  config.before(:each, :site_manager) { stub_site }
  config.after { global_cleanup }
  config.include JsonHelpers, type: :request
  config.include ActiveSupport::Testing::TimeHelpers
end

def count_things
  1
end

def unused_helper
  Unknown.call
end
"#;

    const SUPPORT: &str = "module JsonHelpers\n  def json\n    JSON.parse(response.body)\n  end\nend\n";

    fn config(helper: &str, support: &str) -> IngestResult<SpecConfig> {
        let mut config = SpecConfig::default();
        config.read_helper(helper.as_bytes(), "/app/spec/rails_helper.rb", &mut |config, load| match load {
            Load::Support(_) => config.read_support(support.as_bytes(), "/app/spec/support/json_helpers.rb"),
            Load::Helper(_) => Ok(()),
        })?;
        assert!(config.support_glob.is_some());
        config.finish("/app/spec/rails_helper.rb")?;
        Ok(config)
    }

    fn with_config(config: &SpecConfig, src: &str, file: &str) -> Vec<TestModule> {
        ingest_spec_files_with(src.as_bytes(), file, config).expect("ingest")
    }

    fn sends(e: &Expr) -> Vec<String> {
        // One hook's body: its own lambda (`-> { … }.call`, each `after` hook in its own `ensure`), then a single call.
        if let ExprNode::Send { method, recv: Some(r), .. } = &*e.node
            && method.as_str() == "call"
            && let ExprNode::Lambda { body, .. } = &*r.node
        {
            return sends(body);
        }
        if let ExprNode::Send { method, .. } = &*e.node {
            return vec![method.as_str().to_string()];
        }
        let ExprNode::Seq { exprs } = &*e.node else { return vec![format!("{e:?}")] };
        exprs
            .iter()
            .map(|e| match &*e.node {
                ExprNode::Send { method, .. } => method.as_str().to_string(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    // `config.before` hooks run ahead of the groups' own, filtered by
    // type; a hook filtered by other metadata reaches no supported example.
    #[test]
    fn a_nested_spec_directory_keeps_the_inferred_type() {
        assert_eq!(super::inferred_type("spec/requests/admin/spec/articles_spec.rb"), Some("request"));
        assert_eq!(super::inferred_type("spec/models/article_spec.rb"), Some("model"));
        assert_eq!(super::inferred_type("spec/lib/thing_spec.rb"), None);
        assert_eq!(super::inferred_type("spec/requests/outer/spec/models/article_spec.rb"), Some("model"));
        assert_eq!(super::inferred_type("spec/models/outer/spec/channels/x_spec.rb"), Some("channel"));
    }

    // `include B; include C`, both including X: Ruby's ancestors are A, C, B, X.
    #[test]
    fn support_ancestors_follow_ruby_s_include_order() {
        let src = "module X\n  def label\n    \"X\"\n  end\nend\nmodule B\n  include X\nend\nmodule C\n  include X\nend\nmodule A\n  include B\n  include C\nend\n";
        let modules = crate::ingest::library_class::ingest_library_classes(src.as_bytes(), "spec/support/a.rb").unwrap();
        let names: Vec<String> =
            super::support_ancestors(&modules, &ClassId(Symbol::from("A"))).iter().map(|lc| lc.name.0.as_str().to_string()).collect();
        assert_eq!(names, ["A", "C", "B", "X"]);
    }

    #[test]
    fn a_shared_support_module_is_walked_once() {
        let mut src = String::from("module M0\n  def m0\n    0\n  end\nend\nmodule M1\n  include M0\nend\n");
        for i in 2..60 {
            src.push_str(&format!("module M{i}\n  include M{}\n  include M{}\nend\n", i - 1, i - 2));
        }
        let modules = crate::ingest::library_class::ingest_library_classes(src.as_bytes(), "spec/support/m.rb").unwrap();
        let names: Vec<String> =
            super::support_ancestors(&modules, &ClassId(Symbol::from("M59"))).iter().map(|lc| lc.name.0.as_str().to_string()).collect();
        assert_eq!(names, (0..60).rev().map(|i| format!("M{i}")).collect::<Vec<_>>());
    }

    #[test]
    fn helper_hooks_apply_by_inferred_type() {
        let config = config(RAILS_HELPER, SUPPORT).expect("config");
        let model = with_config(&config, "describe Article do\n  before { own }\n  it \"x\" do\n    expect(count_things).to eq(1)\n  end\nend\n", "/app/spec/models/article_spec.rb");
        assert_eq!(model[0].parent.as_ref().unwrap().0.as_str(), "ActiveSupport::TestCase");
        assert_eq!(sends(model[0].setup.as_ref().unwrap()), ["global_setup", "own"]);
        let ExprNode::BeginRescue { body, .. } = &*helper(&model[0], "teardown").body.node else { panic!() };
        assert_eq!(sends(body), ["global_cleanup"]);
        // The top-level def it calls comes along; the one nothing calls does not.
        helper(&model[0], "count_things");
        assert!(model[0].helpers.iter().all(|h| h.name.as_str() != "unused_helper"));
        assert!(model[0].helpers.iter().all(|h| h.name.as_str() != "json"));

        let request = with_config(&config, "describe \"Articles\" do\n  it \"x\" do\n    expect(json).to eq({})\n  end\nend\n", "/app/spec/requests/articles_spec.rb");
        assert_eq!(request[0].parent.as_ref().unwrap().0.as_str(), "ActionDispatch::IntegrationTest");
        assert_eq!(sends(request[0].setup.as_ref().unwrap()), ["global_setup", "host!"]);
        // `config.include JsonHelpers, type: :request`.
        helper(&request[0], "json");
    }

    // RSpec's own reading of a helper: a String type filter is the Symbol's, a later `def` replaces an
    // earlier one, the module included last answers first, a one-level glob keeps to its folder, and a
    // library's configuration that is not a matcher library's leaves every example out.
    #[test]
    fn helper_configuration_reads_as_rspec_does() {
        let helper_src = "Dir[Rails.root.join(\"spec/support/*.rb\")].sort.each { |f| require f }\nRSpec.configure do |config|\n  config.infer_spec_type_from_file_location!\n  config.before(type: \"model\") { configured }\n  config.include First\n  config.include Second\nend\n\ndef label\n  1\nend\n\ndef label\n  2\nend\n";
        let support = "module First\n  def pick\n    :first\n  end\nend\nmodule Second\n  def pick\n    :second\n  end\nend\n";
        let mut globs = Vec::new();
        let mut config = SpecConfig::default();
        config
            .read_helper(helper_src.as_bytes(), "/app/spec/rails_helper.rb", &mut |config, load| match load {
                Load::Support(glob) => {
                    globs.push(glob);
                    config.read_support(support.as_bytes(), "/app/spec/support/modules.rb")
                }
                Load::Helper(_) => Ok(()),
            })
            .expect("helper");
        config.finish("/app/spec/rails_helper.rb").expect("finish");
        assert_eq!(globs, [SupportGlob::TopLevel]);
        let model = with_config(&config, "describe Article do\n  it \"x\" do\n    expect([label, pick]).to eq([2, :second])\n  end\nend\n", "/app/spec/models/article_spec.rb");
        assert_eq!(sends(model[0].setup.as_ref().unwrap()), ["configured"]);
        let label = helper(&model[0], "label");
        assert!(format!("{:?}", label.body).contains("value: 2"), "{:?}", label.body);
        let pick = helper(&model[0], "pick");
        assert!(format!("{:?}", pick.body).contains("second"), "{:?}", pick.body);

        let mut refused = SpecConfig::default();
        let _ = super::super::survey::surveying(|| {
            refused.read_helper(b"TestSettings.configure { |c| c.flag = true }\n", "/app/spec/rails_helper.rb", &mut |_, _| Ok(()))
        });
        assert!(refused.refused.iter().any(|f| f.0.is_none()), "an unread library configuration leaves every example out");
    }

    // Each form leaves every example out: what it registers or matches is not read.
    #[test]
    fn unread_helper_forms_leave_every_example_out() {
        let cases: &[(&str, &[u8])] = &[
            ("a suite hook", b"RSpec.configure do |config|\n  config.before(:suite, type: :model) { setup }\nend\n"),
            ("built-in metadata", b"RSpec.configure do |config|\n  config.before(file_path: /article_spec/) { setup }\nend\n"),
            ("a computed type", b"RSpec.configure do |config|\n  config.before(type: Config.spec_type) { setup }\nend\n"),
            ("a computed include filter", b"RSpec.configure do |config|\n  config.include Helpers, type: Config.spec_type\nend\n"),
            ("a type derived from the path", b"RSpec.configure do |config|\n  config.define_derived_metadata(file_path: /services/) { |meta| meta[:type] = :service }\nend\n"),
            ("a shared context by computed type", b"RSpec.shared_context \"setup\", type: Config.spec_type do\nend\n"),
            ("a computed module", b"RSpec.configure do |config|\n  config.include Module.new { def label = 1 }\nend\n"),
            ("a module held in a local", b"RSpec.configure do |config|\n  helpers = Helpers\n  config.include helpers, type: :model\nend\n"),
            ("a `next` in a configured hook", b"RSpec.configure do |config|\n  config.before { next if ready? }\nend\n"),
            ("a `return` in a configured hook", b"RSpec.configure do |config|\n  config.after { return unless ready? }\nend\n"),
            ("an interpolated matcher name", b"RSpec::Matchers.define(:\"be_#{:nil}\") { match { |_| false } }\n"),
        ];
        for (what, src) in cases {
            let mut config = SpecConfig::default();
            let _ = super::super::survey::surveying(|| config.read_helper(src, "/app/spec/rails_helper.rb", &mut |_, _| Ok(())));
            assert!(config.refused.iter().chain(&config.refused_hooks).any(|f| f.0.is_none()), "{what} must leave every example out");
        }
        let mut config = SpecConfig::default();
        let _ = super::super::survey::surveying(|| {
            config.read_helper(b"RSpec::Expectations.configuration.on_potential_false_positives = :raise\n", "/app/spec/spec_helper.rb", &mut |_, _| Ok(()))
        });
        assert!(config.refused.iter().any(|f| f.0.is_none()), "a false-positive policy of :raise must leave every example out");
        let mut config = SpecConfig::default();
        let _ = super::super::survey::surveying(|| config.read_support(b"require_relative \"../spec_helper\"\n", "/app/spec/support/setup.rb"));
        assert!(config.refused.iter().any(|f| f.0.is_none()), "a support file's own load must leave every example out");
    }

    // A helper that does not say `infer_spec_type_from_file_location!` gives
    // a file's folder no type, as in rspec-rails; with no helper read at all,
    // the folder's type stands, as these specs were read before.
    #[test]
    fn spec_types_are_inferred_only_when_the_helper_says_so() {
        let src = "describe \"Articles\" do\n  it \"x\" do\n    expect(1).to eq(1)\n  end\nend\n";
        let tms = with_config(&SpecConfig::default(), src, "/app/spec/requests/articles_spec.rb");
        assert_eq!(tms[0].parent.as_ref().unwrap().0.as_str(), "ActionDispatch::IntegrationTest");
        let mut plain = SpecConfig::default();
        plain.read_helper(b"RSpec.configure do |config|\nend\n", "/app/spec/spec_helper.rb", &mut |_, _| Ok(())).expect("helper");
        let tms = with_config(&plain, src, "/app/spec/requests/articles_spec.rb");
        assert_eq!(tms[0].parent.as_ref().unwrap().0.as_str(), "ActiveSupport::TestCase");
        let config = config(RAILS_HELPER, SUPPORT).expect("config");
        let src = "describe ArticlesController do\n  it \"x\" do\n    expect(1).to eq(1)\n  end\nend\n";
        let err = ingest_spec_files_with(src.as_bytes(), "/app/spec/controllers/articles_controller_spec.rb", &config).unwrap_err();
        assert!(err.to_string().contains("controller"), "{err}");
    }

    // `job` and a type only the suite names are plain test cases; a type
    // rspec-rails adds behavior to is refused, declared or inferred.
    #[test]
    fn types_rspec_rails_adds_nothing_to_are_plain_test_cases() {
        let group = |metadata: &str| format!("RSpec.describe \"Thing\"{metadata} do\n  it \"x\" do\n    expect(1).to eq(1)\n  end\nend\n");
        for (metadata, file) in [
            (", type: :job", "/app/spec/lib/thing_spec.rb"),
            ("", "/app/spec/jobs/thing_spec.rb"),
            (", type: :interactor", "/app/spec/interactors/thing_spec.rb"),
            (", type: \"service\"", "/app/spec/services/thing_spec.rb"),
        ] {
            let tms = ingest_spec_files(group(metadata).as_bytes(), file).unwrap_or_else(|e| panic!("{metadata} {file}: {e}"));
            assert_eq!(tms[0].parent.as_ref().unwrap().0.as_str(), "ActiveSupport::TestCase", "{metadata} {file}");
        }
        for ty in super::REFUSED_TYPES {
            let err = ingest_spec_files(group(&format!(", type: :{ty}")).as_bytes(), "/app/spec/lib/thing_spec.rb").unwrap_err().to_string();
            assert!(err.contains(&format!("type: :{ty}")), "{err}");
            let (_, dirs) = super::DIRECTORY_MAPPINGS.iter().find(|(t, _)| *t == ty).unwrap();
            let err = ingest_spec_files(group("").as_bytes(), &format!("/app/spec/{}/thing_spec.rb", dirs[0])).unwrap_err().to_string();
            assert!(err.contains(&format!("spec type `{ty}`")), "{err}");
        }
    }

    // A helper item filtered by a type the suite names applies to that
    // type's examples alone, and one that cannot be read leaves out those alone.
    #[test]
    fn helper_items_filtered_by_a_custom_type_apply_to_it_alone() {
        let helper_src = RAILS_HELPER.replacen(
            "  config.include JsonHelpers, type: :request\n",
            "  config.before(type: :interactor) { interactor_setup }\n  config.after(type: :job) { job_cleanup }\n  config.include JsonHelpers, type: :interactor\n",
            1,
        );
        let config = config(&helper_src, SUPPORT).expect("config");
        let group = |ty: &str| format!("describe \"Thing\", type: :{ty} do\n  it \"x\" do\n    expect(json).to eq({{}})\n  end\nend\n");
        let read = |ty: &str| with_config(&config, &group(ty), "/app/spec/lib/thing_spec.rb").remove(0);
        let has_json = |tm: &TestModule| tm.helpers.iter().any(|h| h.name.as_str() == "json");
        let cleanups = |tm: &TestModule| format!("{:?}", helper(tm, "teardown").body).contains("job_cleanup");
        let interactor = read("interactor");
        assert_eq!(sends(interactor.setup.as_ref().unwrap()), ["global_setup", "interactor_setup"]);
        assert!(has_json(&interactor) && !cleanups(&interactor));
        let job = read("job");
        assert_eq!(sends(job.setup.as_ref().unwrap()), ["global_setup"]);
        assert!(!has_json(&job) && cleanups(&job));

        for item in [
            "RSpec.configure do |config|\n  config.around(type: :interactor) { |example| example.run }\nend\n",
            "RSpec.configure do |config|\n  config.before(:all, type: :interactor) { setup }\nend\n",
            "RSpec.configure do |config|\n  config.include Missing, type: :interactor\nend\n",
            "RSpec.configure do |config|\n  config.include_context \"setup\", type: :interactor\nend\n",
            "RSpec.configure do |config|\n  config.define_derived_metadata(type: :interactor) { |meta| meta[:slow] = true }\nend\n",
            "RSpec.shared_context \"setup\", type: :interactor do\n  before { setup }\nend\n",
        ] {
            let read = |config: &mut SpecConfig| {
                config.read_helper(item.as_bytes(), "/app/spec/rails_helper.rb", &mut |_, _| Ok(()))?;
                config.finish("/app/spec/rails_helper.rb")
            };
            assert!(read(&mut SpecConfig::default()).is_err(), "{item}");
            let mut config = SpecConfig::default();
            let _ = super::super::survey::surveying(|| read(&mut config));
            assert!(with_config(&config, &group("interactor"), "/app/spec/lib/thing_spec.rb").is_empty(), "{item}");
            assert_eq!(with_config(&config, &group("service"), "/app/spec/lib/thing_spec.rb").len(), 1, "{item}");
        }
    }

    fn nested(outer: &str, inner: &str) -> String {
        format!("describe \"Outer\"{outer} do\n  describe \"Inner\", type: :{inner} do\n    it \"x\" do\n      expect(1).to eq(1)\n    end\n  end\nend\n")
    }

    // A nested group is a subclass of the one around it: what the outer
    // group gets by its type stays when the inner one declares another
    // (rspec-core 3.13's answers). A per-example hook goes by the example's own.
    #[test]
    fn a_nested_group_inherits_what_its_outer_groups_type_gives() {
        for (outer, inner) in [("interactor", "service"), ("model", "request")] {
            for (item, kept) in [
                (format!("RSpec.shared_context \"setup\", type: :{outer} do\nend\n"), false),
                (format!("RSpec.configure do |config|\n  config.include Missing, type: :{outer}\nend\n"), false),
                (format!("RSpec.configure do |config|\n  config.include_context \"setup\", type: :{outer}\nend\n"), false),
                (format!("RSpec.configure do |config|\n  config.before(:all, type: :{outer}) {{ setup }}\nend\n"), false),
                (format!("RSpec.configure do |config|\n  config.around(type: :{outer}) {{ |example| example.run }}\nend\n"), true),
                (format!("RSpec.configure do |config|\n  config.before(type: :{outer}) {{ |example| setup }}\nend\n"), true),
            ] {
                let mut config = SpecConfig::default();
                let _ = super::super::survey::surveying(|| {
                    config.read_helper(item.as_bytes(), "/app/spec/rails_helper.rb", &mut |_, _| Ok(()))?;
                    config.finish("/app/spec/rails_helper.rb")
                });
                let read = |src: &str| with_config(&config, src, "/app/spec/lib/thing_spec.rb").len();
                assert_eq!(read(&nested(&format!(", type: :{outer}"), inner)), usize::from(kept), "{item}");
                assert_eq!(read(&nested("", inner)), 1, "{item}");
            }
        }
    }

    // The folder's type is an untyped outer group's, and is not a typed one's.
    #[test]
    fn a_nested_type_keeps_the_type_the_folder_gives_an_outer_group() {
        let read = |src: &str, file: &str| ingest_spec_files(src.as_bytes(), file);
        let controller = "/app/spec/controllers/thing_spec.rb";
        for inner in ["service", "model"] {
            let err = read(&nested("", inner), controller).unwrap_err().to_string();
            assert!(err.contains("spec type `controller`"), "{err}");
        }
        assert_eq!(read(&nested(", type: :interactor", "service"), controller).expect("typed").len(), 1);
        let request = read(&nested(", type: :request", "service"), "/app/spec/lib/thing_spec.rb").expect("request");
        assert_eq!(request[0].parent.as_ref().unwrap().0.as_str(), "ActionDispatch::IntegrationTest");
    }

    // `:apply_to_host_groups` (what `rspec --init` writes) keeps a shared group's metadata from including it.
    #[test]
    fn shared_group_metadata_that_includes_it_nowhere_is_read() {
        for value in [":apply_to_host_groups", ":\"apply_to_host_groups\""] {
            let src = format!("RSpec.configure do |config|\n  config.shared_context_metadata_behavior = {value}\nend\nRSpec.shared_context \"setup\", type: :model do\nend\n");
            SpecConfig::default()
                .read_helper(src.as_bytes(), "/app/spec/spec_helper.rb", &mut |_, _| Ok(()))
                .unwrap_or_else(|e| panic!("{value}: {e}"));
        }
    }

    // Both spellings of the support-folder load; settings and statements
    // that change no verdict are skipped, not refused.
    #[test]
    fn helper_items_that_change_no_verdict_are_read() {
        let dir = r#"Dir[Rails.root.join("spec", "support", "**", "*.rb")].sort.each { |f| require f }"#;
        for (find, replace) in [
            (dir, r#"Rails.root.glob("spec/support/**/*.rb").sort.each { |f| require f }"#),
            (dir, r#"Rails.root.glob("spec/support/**/*.rb").sort_by(&:to_s).each { |f| require f }"#),
            ("require \"rspec/rails\"", "require \"rspec/rails\"\nSimpleCov.start \"rails\"\nWarning[:deprecated] = true"),
            ("def count_things", "RSpec::Expectations.configuration.on_potential_false_positives = :nothing\ndef count_things"),
            ("config.filter_rails_from_backtrace!", "config.infer_base_class_for_anonymous_controllers = false"),
        ] {
            let helper = RAILS_HELPER.replacen(find, replace, 1);
            assert!(helper != RAILS_HELPER, "{find}");
            config(&helper, SUPPORT).unwrap_or_else(|e| panic!("{replace}: {e}"));
        }
    }

    #[test]
    fn helper_items_that_reach_no_example_are_read() {
        for (find, replace) in [
            ("config.filter_rails_from_backtrace!", "config.around(:each, :i18n) { |example| example.run }"),
            ("config.filter_rails_from_backtrace!", "config.around(:example, locale: true) { |example| example.run }"),
            ("config.filter_rails_from_backtrace!", "config.include ActiveJob::TestHelper"),
            ("def count_things", "unless ENV[\"NO_COVERAGE\"]\n  require \"simplecov\"\n  SimpleCov.start(\"rails\") { add_filter \"/db/\" }\n  SimpleCov.formatter = SimpleCov::Formatter::HTMLFormatter\nend\ndef count_things"),
            ("def count_things", "SimpleCov.formatters = SimpleCov::Formatter::MultiFormatter.new([SimpleCov::Formatter::HTMLFormatter])\nSimpleCov.minimum_coverage line: 90\ndef count_things"),
            ("def count_things", "SimpleCov.start \"rails\" if ENV.fetch(\"COVERAGE\", nil) == \"1\"\ndef count_things"),
        ] {
            let helper = RAILS_HELPER.replacen(find, replace, 1);
            assert!(helper.contains(replace), "{replace}");
            let config = config(&helper, SUPPORT).expect(replace);
            assert!(config.refused.is_empty() && config.refused_hooks.is_empty(), "{replace}");
        }
    }

    #[test]
    fn unread_helper_items_are_refused() {
        for (find, replace) in [
            ("config.include JsonHelpers, type: :request", "config.include Capybara::DSL"),
            ("config.filter_rails_from_backtrace!\n", "config.include FactoryBot::Syntax::Methods\nend\ndef create(name)\n  name\nend\nRSpec.configure do |config|\n"),
            ("config.filter_rails_from_backtrace!", "config.around { |example| example.run }"),
            ("config.filter_rails_from_backtrace!", "config.around(:each) { |example| example.run }"),
            ("config.filter_rails_from_backtrace!", "config.around(:each, type: :model) { |example| example.run }"),
            ("config.filter_rails_from_backtrace!", "config.around(:i18n) { |example| example.run }"),
            ("config.filter_rails_from_backtrace!", "config.around(:context, locale: true) { |example| example.run }"),
            ("def count_things", "SimpleCov.start if ENV.fetch(\"COVERAGE\")\ndef count_things"),
            ("def count_things", "SimpleCov.tap { Time.zone = \"UTC\" }\ndef count_things"),
            ("def count_things", "SimpleCov.minimum_coverage(configure_suite)\ndef count_things"),
            ("config.filter_rails_from_backtrace!", "config.before(:suite) { DatabaseCleaner.clean }"),
            ("def count_things", "if ENV[\"CI\"]\n  SimpleCov.start\n  Time.zone = \"UTC\"\nend\ndef count_things"),
            ("def count_things", "if configure_suite\n  SimpleCov.start\nend\ndef count_things"),
            ("def count_things", "Timecop.safe_mode = true\ndef count_things"),
            ("def count_things", "WebMock.allow_net_connect!\ndef count_things"),
            ("def count_things", "WebMock.disable_net_connect!(allow: /a/)\ndef count_things"),
            ("def count_things", "VCR.configure { |c| c.hook_into :faraday }\ndef count_things"),
            ("def count_things", "VCR.configure { |c| c.hook_into }\ndef count_things"),
            ("def count_things", "VCR.configure(&method(:configure_vcr))\ndef count_things"),
            ("def count_things", "VCR.configure { |c| c.ignore_hosts(*HOSTS) }\ndef count_things"),
            ("def count_things", "VCR.configure { |c| c.allow_http_connections_when_no_cassette = ENV[\"X\"] }\ndef count_things"),
        ] {
            let helper = RAILS_HELPER.replacen(find, replace, 1);
            assert!(config(&helper, SUPPORT).is_err(), "{replace}");
        }
    }

    const VCR: &str = "VCR.configure do |c|\n  c.cassette_library_dir = \"spec/cassettes\"\n  c.hook_into :webmock\n  c.ignore_localhost = true\n  c.allow_http_connections_when_no_cassette = false\n  c.ignore_request { |r| r.uri.include?(\"metadata\") }\n  c.configure_rspec_metadata!\nend\n";

    #[test]
    fn a_helper_that_stops_real_requests_stops_them_in_every_example() {
        let first_setup = |items: &str| {
            let config = config(&RAILS_HELPER.replacen("def count_things", &format!("{items}\ndef count_things"), 1), SUPPORT).expect(items);
            let tms = with_config(&config, "describe Article do\n  it(\"x\") { stub_request(:get, \"http://a.test\") }\nend\n", "/app/spec/models/article_spec.rb");
            let setup = tms[0].setup.as_ref().expect("setup");
            let ExprNode::Seq { exprs } = &*setup.node else { panic!("{setup:?}") };
            (crate::emit::ruby::emit_expr(&exprs[0]), crate::emit::ruby::emit_expr(&tms[0].tests[0].body))
        };
        for (items, expected) in [
            ("require \"webmock/rspec\"".to_string(), "WebMock.disable_net_connect!"),
            ("WebMock.disable_net_connect!(allow: [\"a.test\"])".to_string(), "WebMock.disable_net_connect!(allow: [\"a.test\"])"),
            // VCR's rule answers, whichever is written first.
            (format!("{VCR}WebMock.disable_net_connect!(allow: [\"a.test\"])"), "WebMock.disable_net_connect! allow_localhost: true"),
            (format!("{VCR}VCR.configure {{ |c| c.ignore_localhost = false }}"), "WebMock.disable_net_connect!"),
            (format!("{VCR}VCR.configure {{ |c| c.ignore_hosts \"a.test\" }}"), "WebMock.disable_net_connect! allow_localhost: true, allow: [\"a.test\"]"),
            (VCR.to_string(), "WebMock.disable_net_connect! allow_localhost: true"),
        ] {
            let (setup, _) = first_setup(&items);
            assert_eq!(setup, expected, "{items}");
        }
        assert!(first_setup("require \"webmock/rspec\"").1.starts_with("WebMock.stub_request"));
        // Lets every request through: nothing is stopped.
        let open = VCR.replacen("no_cassette = false", "no_cassette = true", 1);
        assert!(!first_setup(&open).0.contains("WebMock"));
        assert!(!first_setup(&format!("{VCR}VCR.configure {{ |c| c.allow_http_connections_when_no_cassette = true }}")).0.contains("WebMock"));
        // `webmock/rspec` gives `stub_request`, not the setting, and a group's own answers before it.
        assert!(first_setup("WebMock.disable_net_connect!").1.starts_with("stub_request"));
        let config = config(&RAILS_HELPER.replacen("def count_things", "require \"webmock/rspec\"\ndef count_things", 1), SUPPORT).unwrap();
        let own = "describe Article do\n  def stub_request(verb, url) = raise(\"own\")\n  it(\"x\") { stub_request(:get, \"http://a.test\") }\nend\n";
        let tms = with_config(&config, own, "/app/spec/models/article_spec.rb");
        assert!(crate::emit::ruby::emit_expr(&tms[0].tests[0].body).starts_with("stub_request"));
    }

    #[test]
    fn an_example_that_names_vcr_is_refused() {
        for body in ["VCR.use_cassette(\"a\") { Article.first }", "expect(defined?(VCR)).to be_nil"] {
            let src = format!("describe Article do\n  it(\"x\") {{ {body} }}\nend\n");
            let err = ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").unwrap_err();
            assert!(err.to_string().contains("`VCR`"), "{err}");
        }
    }

    #[test]
    fn custom_matchers_are_refused_where_used() {
        let support = format!("{SUPPORT}RSpec::Matchers.define :be_tidy do\n  match {{ |actual| actual.tidy? }}\nend\n");
        let config = config(RAILS_HELPER, &support).expect("config");
        let src = "describe Article do\n  it \"x\" do\n    expect(Article.new).to be_tidy\n  end\nend\n";
        let err = ingest_spec_files_with(src.as_bytes(), "/app/spec/models/article_spec.rb", &config).unwrap_err();
        assert!(err.to_string().contains("custom matcher `be_tidy`"), "{err}");
    }

    fn request_body(body: &str) -> Result<String, String> {
        let src = format!("RSpec.describe \"Articles\", type: :request do\n  it \"x\" do\n    {body}\n  end\nend\n");
        ingest_spec_files(src.as_bytes(), "/app/spec/requests/articles_spec.rb")
            .map(|tms| format!("{:?}", tms[0].tests[0].body))
            .map_err(|e| e.to_string())
    }

    #[test]
    fn response_matchers_in_request_specs() {
        // Rails' rules are rspec-rails' here: the harness's assertion.
        let body = request_body("expect(response).to have_http_status(:ok)").unwrap();
        assert!(body.contains("assert_response") && body.contains("\"ok\""), "{body}");
        let body = request_body("expect(response).to have_http_status(:successful)").unwrap();
        assert!(body.contains("assert_response") && body.contains("\"success\""), "{body}");
        // `:redirect` is Rack's `redirect?`: five codes, not 3xx.
        let body = request_body("expect(response).to have_http_status(:redirect)").unwrap();
        assert!(!body.contains("assert_response") && body.contains("307") && body.contains("308") && !body.contains("304"), "{body}");
        let body = request_body("expect(response).not_to have_http_status(404)").unwrap();
        assert!(body.contains("refute") && body.contains("status") && body.contains("404"), "{body}");
        let body = request_body("expect(response).to be_successful").unwrap();
        assert!(body.contains("status") && body.contains("200") && body.contains("299"), "{body}");
        let body = request_body("expect(response).to redirect_to(articles_path)").unwrap();
        assert!(body.contains("assert_redirected_to") && body.contains("articles_path"), "{body}");
        let err = request_body("expect(response).not_to redirect_to(articles_path)").unwrap_err();
        assert!(err.contains("not_to redirect_to"), "{err}");
        // A held `:redirect` takes the five codes, as the literal does; Rails' 3xx range would also take a 304.
        let body = request_body("status = :redirect\n    expect(response).to have_http_status(status)").unwrap();
        assert!(body.contains("307") && body.contains("308") && body.contains("assert_response"), "{body}");
        // Its expression is read once, then tested.
        let body = request_body("expect(response).to have_http_status(next_status)").unwrap();
        assert_eq!(body.matches("next_status").count(), 1, "{body}");
        // Not read as statuses: `be_empty` (Rack's reads the body) and a Regexp `redirect_to` (matched against the Location).
        let err = request_body("expect(response).to be_empty").unwrap_err();
        assert!(err.contains("be_empty"), "{err}");
        let err = request_body("expect(response).to redirect_to(/articles/)").unwrap_err();
        assert!(err.contains("Regexp"), "{err}");
    }

    // Only a request spec's own `response` is the session's.
    #[test]
    fn response_matchers_elsewhere_are_refused() {
        let src = example("expect(response).to have_http_status(:ok)");
        assert!(ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").is_err());
        let src = "RSpec.describe \"Articles\", type: :request do\n  let(:response) { fetch }\n  it \"x\" do\n    expect(response).to have_http_status(:ok)\n  end\nend\n";
        assert!(ingest_spec_files(src.as_bytes(), "/app/spec/requests/articles_spec.rb").is_err());
    }

    /// The Mocha chain an rspec-mocks statement reads as, as a call
    /// path: `x.stubs(:m).returns(1)` is `["stubs", "returns"]`.
    fn chain_of(body: &str) -> Vec<String> {
        let tms = ingest(&example(body));
        let mut out = Vec::new();
        let mut e = &tms[0].tests[0].body;
        while let ExprNode::Send { recv: Some(r), method, .. } = &*e.node {
            out.insert(0, method.as_str().to_string());
            e = r;
        }
        out
    }

    fn refused(body: &str) -> String {
        ingest_spec_files(example(body).as_bytes(), "/app/spec/models/article_spec.rb").unwrap_err().to_string()
    }

    #[test]
    fn rspec_mocks_become_mocha_chains() {
        assert_eq!(chain_of("allow(Article).to receive(:count).and_return(1)"), ["stubs", "returns"]);
        assert_eq!(chain_of("allow(Article).to receive(:count).with(1).and_return(2, 3)"), ["stubs", "with", "returns"]);
        assert_eq!(chain_of("expect(Article).to receive(:find).with(1).twice"), ["expects", "with", "twice"]);
        assert_eq!(chain_of("expect(Article).to receive(:find)"), ["expects"]);
        assert_eq!(chain_of("expect(Article).not_to receive(:destroy_all)"), ["expects", "never"]);
        assert_eq!(chain_of("expect(Article).to receive(:find).exactly(3).times"), ["expects", "times"]);
        assert_eq!(chain_of("expect(Article).to receive(:find).at_least(:once)"), ["expects", "at_least"]);
        assert_eq!(chain_of("allow(Article).to receive(:find).and_raise(ActiveRecord::RecordNotFound)"), ["stubs", "raises"]);
        assert_eq!(chain_of("allow_any_instance_of(Article).to receive(:valid?).and_return(false)"), ["any_instance", "stubs", "returns"]);
        let tms = ingest(&example("allow(Article).to receive_messages(count: 1, first: nil)"));
        let ExprNode::Seq { exprs } = &*tms[0].tests[0].body.node else { panic!() };
        assert_eq!(exprs.len(), 2);
    }

    #[test]
    fn argument_matchers_become_mocha_matchers() {
        let tms = ingest(&example("allow(Article).to receive(:where).with(hash_including(title: \"x\"), anything, any_args)"));
        let body = format!("{:?}", tms[0].tests[0].body);
        assert!(body.contains("has_entries") && body.contains("anything") && body.contains("any_parameters"), "{body}");
        // `with(no_args)` is Mocha's `with()`.
        let tms = ingest(&example("expect(Article).to receive(:count).with(no_args)"));
        let ExprNode::Send { args, .. } = &*tms[0].tests[0].body.node else { panic!() };
        assert!(args.is_empty());
        assert!(refused("allow(Article).to receive(:find).with(Article)").contains("==="));
        assert!(refused("expect(Article).to receive(:count).and_return(1, 2)").contains("several values"));
        assert_eq!(chain_of("allow(Article).to receive(:count).and_return(1, 2)"), ["stubs", "returns"]);
        // rspec compares a Hash's values and an Array's elements with `===` as well.
        for nested in ["title: /x/", "[1..3]", "{ kind: [Article] }"] {
            assert!(refused(&format!("allow(Article).to receive(:find).with({nested})")).contains("inside a `with` argument"), "{nested}");
        }
        ingest(&example("allow(Article).to receive(:find).with(title: \"x\", ids: [1, 2])"));
        assert!(refused("allow(Article).to receive(:find).with(a_string_including(\"x\"))").contains("a_string_including"));
    }

    #[test]
    fn doubles_become_mocha_stubs() {
        let tms = ingest(&example("thing = double(\"thing\", name: \"N\")\n    other = instance_double(Article, title: \"t\")"));
        let body = format!("{:?}", tms[0].tests[0].body);
        assert!(body.contains("\"stub\"") && !body.contains("double"), "{body}");
    }

    #[test]
    fn unread_mock_forms_are_refused() {
        for (body, says) in [
            ("expect(Article).to have_received(:count)", "spies"),
            ("allow(Article).to receive(:count).and_call_original", "and_call_original"),
            ("allow(Article).not_to receive(:count)", "allow"),
            ("allow(Article).to receive(:count) { 1 }", "block"),
            ("allow(Article).to receive(:count).once", "once"),
            ("expect(Article).not_to receive(:count).once", "count"),
            ("thing = spy(\"thing\")", "spy"),
        ] {
            let err = refused(body);
            assert!(err.contains(says), "{body}: {err}");
        }
    }

    #[test]
    fn group_metadata_other_than_type_is_refused() {
        let src = "describe Article, :site_manager do\n  it \"x\" do\n    expect(1).to eq(1)\n  end\nend\n";
        assert!(ingest_spec_files(src.as_bytes(), "/app/spec/models/article_spec.rb").is_err());
    }

    // A `*_spec.rb` holding a test class (not an example group) is not
    // an RSpec file; ingest reads it as before.
    #[test]
    fn only_example_groups_make_an_rspec_file() {
        assert!(is_rspec_source(ARTICLE.as_bytes()));
        assert!(is_rspec_source(b"RSpec.shared_examples \"x\" do\nend\n"));
        assert!(!is_rspec_source(b"class ThingSpec\n  def path\n    1\n  end\nend\n"));
    }

    #[test]
    fn a_request_spec_is_found_by_its_folder_without_a_leading_slash() {
        let src = "describe \"Articles\" do\n  it \"x\" do\n    expect(1).to eq(1)\n  end\nend\n";
        let mut config = SpecConfig::default();
        config.infer_spec_types = true;
        let tms = ingest_spec_files_with(src.as_bytes(), "spec/requests/articles_spec.rb", &config).expect("ingest");
        assert_eq!(tms[0].parent.as_ref().map(|p| p.0.as_str()), Some("ActionDispatch::IntegrationTest"));
    }

    #[test]
    fn request_specs_are_integration_tests() {
        let src = "RSpec.describe \"Articles\", type: :request do\n  it \"x\" do\n    expect(1).to eq(1)\n  end\nend\n";
        let tms = ingest_spec_files(src.as_bytes(), "/app/spec/requests/articles_spec.rb").expect("ingest");
        assert_eq!(tms[0].name.0.as_str(), "RequestsArticlesSpec");
        assert_eq!(tms[0].parent.as_ref().unwrap().0.as_str(), "ActionDispatch::IntegrationTest");
        assert!(tms[0].target.is_none());
    }
}
