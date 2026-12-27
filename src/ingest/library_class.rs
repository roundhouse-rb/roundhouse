//! Library-class ingestion for files under `app/models/` whose class
//! does not extend `ApplicationRecord` / `ActiveRecord::Base` — for
//! example `ArticleCommentsProxy` produced by has_many specialization.
//! The model ingest's table-name/columns/associations/validations
//! machinery doesn't apply; we just collect methods and `include`
//! directives.

use crate::det::{HashMap, HashSet};

use indexmap::IndexMap;
use ruby_prism::{parse, Node};

use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, Param};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::VarId;
use crate::span::Span;
use crate::{ClassId, Symbol};

use super::expr::{ingest_expr, ingest_expr_strict};
use super::view_paths::Phase;

/// A def hoisted out of a concern's `included do` that also includes modules (`include_hoists`).
struct IncludedHoist {
    owner: String,
    name: Symbol,
    span: Span,
    includes: Vec<String>,
}

thread_local! {
    static INCLUDED_HOISTS: std::cell::RefCell<Vec<IncludedHoist>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The app's actionview major version from its `Gemfile.lock`, which `field_helpers`' spelling follows.
    static ACTIONVIEW_MAJOR: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    /// The value spans of `X = v unless defined?(X)` writes this ingest kept (`settle_conditional_constants`).
    static CONDITIONAL_CONSTANTS: std::cell::RefCell<crate::det::HashSet<Span>> = std::cell::RefCell::new(Default::default());
}

/// Forget the conditional writes an earlier ingestion recorded: file ids restart with each app.
pub(super) fn reset_conditional_constants() {
    CONDITIONAL_CONSTANTS.with(|c| c.borrow_mut().clear());
}

/// A conditional write (`X = v unless defined?(X)`) stays the definition only where it is the class's or module's one
/// write of `X` in the app: another plain write of `X` is the value Ruby ends with whichever loads first, and of two
/// conditional writes only the one loaded first counts, an order the reopenings here do not carry, so neither is kept
/// and the constant is reported as it was before. Nor where an enclosing namespace or the top level already holds `X`:
/// `defined?(X)` finds that one, and Ruby skips the write. A `class << self` body's constant is the singleton's own.
pub(super) fn settle_conditional_constants(classes: &mut [LibraryClass]) {
    let conditional = CONDITIONAL_CONSTANTS.with(|c| std::mem::take(&mut *c.borrow_mut()));
    if conditional.is_empty() {
        return;
    }
    let singleton = |value: &Expr| value.decisions & crate::expr::SINGLETON_BODY != 0;
    let mut writes: crate::det::HashMap<(String, String, bool), usize> = Default::default();
    let mut defined: crate::det::HashSet<String> = Default::default();
    for class in classes.iter() {
        defined.insert(class.name.0.as_str().to_string());
        for (name, value) in &class.constants {
            *writes.entry((class.name.0.as_str().to_string(), name.as_str().to_string(), singleton(value))).or_default() += 1;
            if !singleton(value) {
                defined.insert(format!("{}::{}", class.name.0.as_str(), name.as_str()));
            }
        }
    }
    let outer_holds = |owner: &str, name: &str| {
        let parts: Vec<&str> = owner.split("::").filter(|s| !s.is_empty()).collect();
        (0..parts.len()).any(|k| {
            let scope = parts[..k].join("::");
            defined.contains(&if scope.is_empty() { name.to_string() } else { format!("{scope}::{name}") })
        })
    };
    for class in classes.iter_mut() {
        let owner = class.name.0.as_str().to_string();
        class.constants.retain(|(name, value)| {
            if !conditional.contains(&value.span) {
                return true;
            }
            let key = (owner.clone(), name.as_str().to_string(), singleton(value));
            writes.get(&key).is_none_or(|n| *n == 1) && (singleton(value) || !outer_holds(&owner, name.as_str()))
        });
    }
}

pub(crate) fn set_actionview_major(major: Option<u32>) {
    ACTIONVIEW_MAJOR.with(|m| m.set(major));
}

/// The hoisted defs a module the same `included do` includes also defines: Ruby defines the block's
/// def on the includer, ahead of that module, where the hoisted copy on the concern sits behind it.
pub(in crate::ingest) fn included_hoist_conflicts(classes: &[LibraryClass]) -> Vec<crate::diagnostic::Diagnostic> {
    let hoists = INCLUDED_HOISTS.with(|h| std::mem::take(&mut *h.borrow_mut()));
    let mut out = Vec::new();
    for hoist in hoists {
        let found = hoist.includes.iter().find(|written| module_may_define(classes, &hoist.owner, written, &hoist.name, &mut Vec::new()));
        if let Some(module) = found {
            out.push(crate::diagnostic::Diagnostic::unsupported(
                hoist.span,
                None,
                crate::diagnostic::NESTED_DEF,
                format!(
                    "`def {}` in `included do` is the includer's own method in Ruby, ahead of `{module}`, which may define it too; carried on the concern it would lose to that module",
                    hoist.name.as_str()
                ),
            ));
        }
    }
    out
}
fn module_may_define(classes: &[LibraryClass], owner: &str, written: &str, name: &Symbol, seen: &mut Vec<String>) -> bool {
    let rooted = written.starts_with("::");
    let written = written.trim_start_matches("::");
    let mut candidates = Vec::new();
    let mut scope = (!rooted).then_some(owner);
    while let Some(prefix) = scope {
        candidates.push(format!("{prefix}::{written}"));
        scope = prefix.rsplit_once("::").map(|(p, _)| p);
    }
    candidates.push(written.to_string());
    let Some(resolved) = candidates.into_iter().find(|c| classes.iter().any(|lc| lc.name.0.as_str() == c)) else {
        // A module the program does not define (Comparable) may define the name too: as unsafe as one that does.
        return true;
    };
    if seen.contains(&resolved) {
        return false;
    }
    seen.push(resolved.clone());
    // Every reopen: each declaration of the module is an entry of its own.
    let decls: Vec<&LibraryClass> = classes.iter().filter(|lc| lc.name.0.as_str() == resolved).collect();
    decls.iter().any(|lc| lc.methods.iter().any(|m| m.name == *name && m.receiver == MethodReceiver::Instance))
        || decls.iter().flat_map(|lc| lc.includes.iter()).any(|inc| module_may_define(classes, &resolved, inc.0.as_str(), name, seen))
}
// A computed module (`include Foo.for(:x)`) is kept as a name no module has, so the hoist beside it is refused.
fn collect_block_includes(node: &Node<'_>, out: &mut Vec<String>) {
    if let Some(c) = node.as_call_node() {
        if c.receiver().is_none_or(|r| r.as_self_node().is_some()) && matches!(constant_id_str(&c.name()).as_ref(), "include" | "prepend") {
            for arg in c.arguments().map(|a| a.arguments().iter().collect::<Vec<_>>()).unwrap_or_default() {
                out.push(constant_path_of(&arg).map(|p| p.join("::")).unwrap_or_else(|| "<computed module>".to_string()));
            }
        }
        return;
    }
    let branches: Vec<Node<'_>> = if let Some(n) = node.as_if_node() {
        [n.statements().map(|s| s.as_node()), n.subsequent()].into_iter().flatten().collect()
    } else if let Some(n) = node.as_unless_node() {
        [n.statements().map(|s| s.as_node()), n.else_clause().map(|e| e.as_node())].into_iter().flatten().collect()
    } else if let Some(n) = node.as_else_node() {
        n.statements().map(|s| s.as_node()).into_iter().collect()
    } else if let Some(n) = node.as_begin_node() {
        let mut parts: Vec<Node<'_>> = n.statements().map(|s| s.as_node()).into_iter().collect();
        let mut rescue = n.rescue_clause();
        while let Some(r) = rescue {
            parts.extend(r.statements().map(|s| s.as_node()));
            rescue = r.subsequent();
        }
        parts.extend(n.else_clause().map(|e| e.as_node()));
        parts.extend(n.ensure_clause().and_then(|e| e.statements()).map(|s| s.as_node()));
        parts
    } else if let Some(n) = node.as_case_node() {
        n.conditions().iter().chain(n.else_clause().map(|e| e.as_node())).collect()
    } else if let Some(n) = node.as_when_node() {
        n.statements().map(|s| s.as_node()).into_iter().collect()
    } else if let Some(n) = node.as_statements_node() {
        n.body().iter().collect()
    } else {
        Vec::new()
    };
    for branch in &branches {
        collect_block_includes(branch, out);
    }
}
use super::visibility::{self, Visibility};
use super::util::{
    class_name_path, constant_id_str, constant_path_is_rooted, constant_path_of,
    find_all_classes_with_nesting, find_all_classes_with_scope,
    find_all_module_declarations_with_scope, find_all_modules_with_nesting, find_all_modules_with_scope, find_first_class,
    flatten_statements, module_name_path, symbol_value,
};
use super::{IngestError, IngestResult};

use crate::ingest::prism_api::PrismLocation;
/// Ingest the first class declaration, or return `None` if there is none.
/// Custom Data blocks require plural ingestion because their lifted methods
/// belong to additional library classes; reject them rather than lose that IR.
pub fn ingest_library_class(
    source: &[u8],
    file: &str,
) -> IngestResult<Option<LibraryClass>> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, file);
    let root = result.node();
    let Some(class) = find_first_class(&root) else {
        return Ok(None);
    };
    if class.body().is_some_and(|body| flatten_statements(body).iter()
        .any(|statement| super::data_factory::declaration(statement).is_some()))
    {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: "Data.define blocks require plural library-class ingestion".into(),
        });
    }
    Ok(Some(library_class_from_node(&class, file)?))
}

/// Plural variant — returns one `LibraryClass` per class declaration
/// AND per module-as-namespace (a module whose body contains direct
/// `def`s) in the file, descending through nested classes and modules.
/// Used by the library-shape ingest path where a file like
/// `runtime/active_record/errors.rb` declares several classes side by
/// side inside one module, or like `runtime/inflector.rb` declares a
/// module-with-self-methods.
///
/// Modules-as-namespaces are lowered to `LibraryClass` with `parent:
/// None` (per the YAGNI-on-round-trip decision: surface
/// module-vs-class distinction is sacrificed for downstream
/// uniformity, which is fine when callers only use the module as a
/// dotted-call namespace). Mixin modules (whose instance methods get
/// `include`d into a class) are NOT handled by this path yet.
pub fn ingest_library_classes(
    source: &[u8],
    file: &str,
) -> IngestResult<Vec<LibraryClass>> {
    ingest_library_classes_impl(source, file, Walk::All)
}

/// The top-level `Const.class_eval do … end` (or `module_eval`) blocks of
/// a file that hold nothing but `def`s, each as an opening of `Const` with
/// the statement's start offset. A block directly inside a top-level
/// `to_prepare` block without arguments is read too, with its phase. In the
/// block `self` is `Const`, so a `def` there defines what the same `def`
/// in a `class Const` body would. A
/// block with parameters, arguments or any other statement is not taken:
/// a constant written there belongs to the block's lexical scope, not to
/// `Const`, and a local it reads is the enclosing scope's. The opening is
/// read as a class's (`is_module: false`); whoever keeps it gives it the
/// kind of the declaration it reopens.
///
/// A block the ingest refuses is left out on its own: the file's other
/// blocks are still read. Each opening comes with the bare constants its
/// block reads (`TOKEN`, the `Helper` of `Helper.call`). Ruby looks those
/// up in the block's lexical scope, the top level, not in `Const`.
pub fn class_eval_openings(source: &[u8], file: &str) -> IngestResult<Vec<ClassEvalOpening>> {
    let result = super::prism::parse_silent(source);
    let root = result.node();
    let Some(program) = root.as_program_node() else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    // An unconditional `to_prepare` block's statements are read as
    // top-level ones, in the phase Rails runs them: once at boot, after
    // every initializer file, and a compiled tree never reloads. One with
    // arguments (`if:`) may never run, and a `to_run` block runs only on a
    // reload: their statements are left to the ledger. So is a block that
    // may leave the callback early (`next`, `raise`): what follows that
    // statement may never run.
    let statements = program.statements().body().iter().flat_map(|stmt| {
        let phase = rails_prepare_phase(&stmt);
        let unconditional = stmt.as_call_node().is_some_and(|call| call.arguments().is_none());
        match super::app::initializer_statements_of(&stmt) {
            Some(body) if phase != Phase::Boot && unconditional && !body.iter().any(transfers_control) => {
                body.into_iter().map(|inner| (inner, phase)).collect::<Vec<_>>()
            }
            _ => vec![(stmt, Phase::Boot)],
        }
    });
    for (node, phase) in statements {
        let Some(call) = node.as_call_node() else { continue };
        if !matches!(call.name().as_slice(), b"class_eval" | b"module_eval") || call.arguments().is_some() {
            continue;
        }
        let Some(path) = call.receiver().and_then(|receiver| constant_path_of(&receiver)) else { continue };
        let Some(block) = call.block().and_then(|block| block.as_block_node()) else { continue };
        if block.parameters().is_some() {
            continue;
        }
        let Some(statements) = block.body().and_then(|body| body.as_statements_node()) else { continue };
        // `def Other.x` in the block defines on `Other`: only a `def` on
        // the block's `self` is the class's.
        if !statements.body().iter().all(|statement| {
            statement.as_def_node().is_some_and(|def| def.receiver().is_none_or(|r| r.as_self_node().is_some()))
        }) {
            continue;
        }
        // A class variable is looked up in the block's lexical scope, the
        // top level, where an opening would find the class's.
        if refers_to_class_variable(&statements.as_node()) {
            continue;
        }
        let owner = ClassId(Symbol::from(path.join("::")));
        let DeclBody {
            includes,
            include_spans, include_statements, mut ran,
            methods,
            constants,
            unknown_calls,
            class_body_calls: _,
            class_attributes: _, noted: _,
            conditional_definitions,
        } = match walk_decl_body(block.body(), &owner, file, DeclBodyMode::Instance) {
            Ok(body) => body,
            Err(_) => continue,
        };
        ran.take_calls(unknown_calls);
        let (bare_constants, rooted_constants) = constant_reads(&statements.as_node());
        let opening = LibraryClass {
            includes,
            include_spans, include_statements, ran,
            methods,
            constants,
            conditional_definitions,
            ..LibraryClass::new(owner)
        };
        out.push(ClassEvalOpening { start: node.location().start_offset() as u32, phase, opening, bare_constants, rooted_constants });
    }
    Ok(out)
}

/// The phase Rails runs a top-level `to_prepare` block in, for Rails' own
/// receivers only: `Rails.application.config` (handed to the reloader
/// once every initializer has run), and
/// `Rails.application.reloader` / `ActiveSupport::Reloader` (registered
/// as the file runs). Any other statement, another object's `to_prepare`
/// included, is `Phase::Boot`: nothing says that object ever runs it.
fn rails_prepare_phase(stmt: &Node<'_>) -> Phase {
    let Some(call) = stmt.as_call_node() else { return Phase::Boot };
    let Some(receiver) = call.receiver().filter(|_| call.name().as_slice() == b"to_prepare") else { return Phase::Boot };
    fn is_rails(node: Option<Node<'_>>) -> bool {
        node.and_then(|n| constant_path_of(&n)).is_some_and(|p| p == ["Rails"])
    }
    fn is_application(node: Option<Node<'_>>) -> bool {
        node.and_then(|n| n.as_call_node())
            .is_some_and(|c| c.name().as_slice() == b"application" && c.arguments().is_none() && is_rails(c.receiver()))
    }
    if let Some(path) = constant_path_of(&receiver) {
        return if path == ["ActiveSupport", "Reloader"] { Phase::ReloaderPrepare } else { Phase::Boot };
    }
    let Some(on) = receiver.as_call_node().filter(|on| on.arguments().is_none() && on.block().is_none()) else {
        return Phase::Boot;
    };
    match on.name().as_slice() {
        b"config" if is_application(on.receiver()) => Phase::ConfigPrepare,
        b"reloader" if is_application(on.receiver()) => Phase::ReloaderPrepare,
        _ => Phase::Boot,
    }
}

/// Whether running `node` may leave the block it sits in early: a `next`,
/// `break`, `return`, `redo` or `retry`, or a receiverless `raise`,
/// `fail`, `throw`, `exit` or `abort`, anywhere outside a method or
/// lambda body (which leave only themselves). Any other nested block,
/// a `proc { … }`'s included (its `return` leaves what encloses it), is
/// looked into too, so the answer errs towards yes.
fn transfers_control(node: &ruby_prism::Node<'_>) -> bool {
    struct Found(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Found {
        fn visit_def_node(&mut self, _: &ruby_prism::DefNode<'pr>) {}
        // A `-> { }` literal's body and its parameters' defaults run only
        // when it is called, and leave only the lambda.
        fn visit_lambda_node(&mut self, _: &ruby_prism::LambdaNode<'pr>) {}
        fn visit_next_node(&mut self, _: &ruby_prism::NextNode<'pr>) {
            self.0 = true;
        }
        fn visit_break_node(&mut self, _: &ruby_prism::BreakNode<'pr>) {
            self.0 = true;
        }
        fn visit_return_node(&mut self, _: &ruby_prism::ReturnNode<'pr>) {
            self.0 = true;
        }
        fn visit_redo_node(&mut self, _: &ruby_prism::RedoNode<'pr>) {
            self.0 = true;
        }
        fn visit_retry_node(&mut self, _: &ruby_prism::RetryNode<'pr>) {
            self.0 = true;
        }
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_none()
                && matches!(node.name().as_slice(), b"raise" | b"fail" | b"throw" | b"exit" | b"exit!" | b"abort")
            {
                self.0 = true;
            }
            // A `return` or `next` in a `lambda { … }` block leaves only
            // that block. Its arguments, a block-pass one included, run
            // before the lambda exists, so they are still looked into.
            if node.receiver().is_none() && node.name().as_slice() == b"lambda" {
                if let Some(arguments) = node.arguments() {
                    ruby_prism::Visit::visit_arguments_node(self, &arguments);
                }
                if let Some(block) = node.block().filter(|block| block.as_block_node().is_none()) {
                    ruby_prism::Visit::visit(self, &block);
                }
                return;
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut found = Found(false);
    ruby_prism::Visit::visit(&mut found, node);
    found.0
}

/// Whether `node` reads or writes a class variable anywhere, `defined?(@@x)` included.
pub(super) fn refers_to_class_variable(node: &ruby_prism::Node<'_>) -> bool {
    struct Found(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Found {
        fn visit_class_variable_read_node(&mut self, _: &ruby_prism::ClassVariableReadNode<'pr>) {
            self.0 = true;
        }
        fn visit_class_variable_write_node(&mut self, _: &ruby_prism::ClassVariableWriteNode<'pr>) {
            self.0 = true;
        }
        fn visit_class_variable_target_node(&mut self, _: &ruby_prism::ClassVariableTargetNode<'pr>) {
            self.0 = true;
        }
        fn visit_class_variable_operator_write_node(&mut self, _: &ruby_prism::ClassVariableOperatorWriteNode<'pr>) {
            self.0 = true;
        }
        fn visit_class_variable_and_write_node(&mut self, _: &ruby_prism::ClassVariableAndWriteNode<'pr>) {
            self.0 = true;
        }
        fn visit_class_variable_or_write_node(&mut self, _: &ruby_prism::ClassVariableOrWriteNode<'pr>) {
            self.0 = true;
        }
    }
    let mut found = Found(false);
    ruby_prism::Visit::visit(&mut found, node);
    found.0
}

/// The constants `node` reads: bare (`TOKEN`, the `Helper` of
/// `Helper.call`), which Ruby looks up lexically, and rooted (`::Helper`),
/// which name the top level's. Each sorted, without repeats.
pub(crate) fn constant_reads(node: &ruby_prism::Node<'_>) -> (Vec<String>, Vec<String>) {
    struct Reads(Vec<String>, Vec<String>);
    impl<'pr> ruby_prism::Visit<'pr> for Reads {
        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            self.0.push(constant_id_str(&node.name()).to_string());
        }
        fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
            if node.parent().is_none() {
                if let Some(name) = node.name() {
                    self.1.push(constant_id_str(&name).to_string());
                }
            }
            ruby_prism::visit_constant_path_node(self, node);
        }
    }
    let mut reads = Reads(Vec::new(), Vec::new());
    ruby_prism::Visit::visit(&mut reads, node);
    for list in [&mut reads.0, &mut reads.1] {
        list.sort();
        list.dedup();
    }
    (reads.0, reads.1)
}

/// One opening [`class_eval_openings`] reads.
pub struct ClassEvalOpening {
    /// The statement's start offset in its file.
    pub start: u32,
    /// When boot runs it: `Phase::Boot` for a top-level statement, a
    /// later phase for one in a `to_prepare` block, which Rails runs after
    /// every initializer file (a `reloader.to_prepare` block's before a
    /// `config.to_prepare` one's).
    pub phase: Phase,
    pub opening: LibraryClass,
    /// The bare constant names the block reads, sorted.
    pub bare_constants: Vec<String>,
    /// The top-level names it reads rooted (`::Helper`), sorted.
    pub rooted_constants: Vec<String>,
}

/// [`ingest_library_classes`] for an app file Rails' autoloader loads
/// (`app/models`, the autoloaded support dirs): a file that declares no
/// class or module but writes file-level constants still defines them,
/// so it is carried as a `LibraryClassOrigin::FileConstants` holder
/// named for its first constant (`RemoteThing = Thing` in
/// `remote_thing.rb`). Other callers ingest snippets, or files whose
/// constants another path owns (initializers, gem sources).
pub fn ingest_app_library_classes(
    source: &[u8],
    file: &str,
) -> IngestResult<Vec<LibraryClass>> {
    ingest_library_classes_impl(source, file, Walk::App)
}

/// [`ingest_library_classes`] for a `config/initializers/` file. Its
/// file-level constants are the boot program's, at the top level, so they
/// are not hoisted onto a class a gem declares (`in_gem`), which would
/// answer for a constant of its own by that name, nor where another class
/// of the file could not see them there.
pub(super) fn ingest_initializer_classes(
    source: &[u8],
    file: &str,
    in_gem: &dyn Fn(&str) -> bool,
) -> IngestResult<Vec<LibraryClass>> {
    ingest_library_classes_impl(source, file, Walk::Initializer(in_gem))
}

/// Like [`ingest_library_classes`], but only classes/modules NESTED
/// inside some other class or module body — never a top-level
/// declaration. For a model file, the model's own top-level class is
/// ingested by `ingest_model`; this is the second walk `app.rs` runs
/// over the same source just to find classes nested in the model's
/// body (`class Relay < ApplicationRecord; class Something; … end;
/// end`), and it should look at nothing else.
///
/// The library walk doesn't know about methods the model synthesizes
/// (an `enum`-generated predicate, say), so re-ingesting the model's
/// own top-level class here — as this function's sibling used to —
/// could fail on an `alias` the model itself resolved just fine, even
/// though that copy is discarded immediately after (`nested_under` in
/// `app.rs` keeps only names prefixed with the model's own). Skipping
/// top-level declarations avoids that spurious failure entirely,
/// rather than chasing down every way the library walk might refuse
/// something the model walk already accepted.
///
/// The one top-level declaration it does take is a compact name under
/// the model, `module Outer::Uploads` written beside `class Outer`:
/// nested by name, though not by lexical scope. Writebook's
/// `ActionText::Markdown::Uploads` concern is written this way.
pub fn ingest_nested_library_classes(
    source: &[u8],
    file: &str,
    outer: &str,
) -> IngestResult<Vec<LibraryClass>> {
    ingest_library_classes_impl(source, file, Walk::NestedIn(outer))
}

/// Every declaration in a gem model's file except the model's own class
/// and what nests under it, which the model ingest and
/// [`ingest_nested_library_classes`] take: a sibling written beside the
/// model (`Tessera::Helpers` beside `Tessera::Node`) is a library class
/// the file declares and loads like any other. The model's class is left
/// out so its synthesized methods are not needed to walk it.
pub fn ingest_library_classes_beside(
    source: &[u8],
    file: &str,
    model: &str,
) -> IngestResult<Vec<LibraryClass>> {
    ingest_library_classes_impl(source, file, Walk::Beside(model))
}

/// [`ingest_library_classes_beside`] for an app's own file, with what it
/// writes at file level: the `Class.new` and `Data.define` classes too, and
/// the constants the library walk hoists onto the model's class, for the
/// model's body to take.
///
/// That walk reads the model's class as well, to see which class reads which
/// constant. One it refuses (an alias of a method the model synthesizes)
/// leaves the declarations out, and a read of them reported.
pub(super) fn ingest_app_file_beside(
    source: &[u8],
    file: &str,
    model: &str,
) -> IngestResult<(Vec<LibraryClass>, Vec<(Symbol, Expr)>)> {
    ingest_file_beside(source, file, model, true)
}

/// [`ingest_library_classes_beside`] for a source-gem `lib` file that promoted
/// a sibling model, preserving file-level constants in the same host class as
/// `ingest_library_classes` would have placed them.
pub(super) fn ingest_gem_file_beside(
    source: &[u8],
    file: &str,
    model: &str,
) -> IngestResult<(Vec<LibraryClass>, Vec<(Symbol, Expr)>)> {
    ingest_file_beside(source, file, model, false)
}

fn ingest_file_beside(
    source: &[u8],
    file: &str,
    model: &str,
    for_app: bool,
) -> IngestResult<(Vec<LibraryClass>, Vec<(Symbol, Expr)>)> {
    let beside = ingest_library_classes_beside(source, file, model)?;
    let result = super::prism::parse_silent(source);
    let root = result.node();
    let written: Vec<(u32, u32)> = root
        .as_program_node()
        .into_iter()
        .flat_map(|program| program.statements().body().iter().collect::<Vec<_>>())
        .filter(|stmt| stmt.as_constant_write_node().is_some() || stmt.as_constant_path_write_node().is_some())
        .map(|stmt| (stmt.location().start_offset() as u32, stmt.location().end_offset() as u32))
        .collect();
    if written.is_empty() {
        return Ok((beside, Vec::new()));
    }
    // Run auxiliary full-file and nested scans inside an isolated
    // `inherited_alias::capturing` scope when the caller is capturing, so
    // aliases inside the model class (which the model path handles) do not
    // leak into the caller's capture list and strip sibling helpers at
    // settlement time. The `beside` scan above already captured aliases for
    // the sibling classes themselves.
    let run_isolated = |f: &dyn Fn() -> IngestResult<Vec<LibraryClass>>| -> IngestResult<Vec<LibraryClass>> {
        if super::inherited_alias::is_capturing() {
            super::inherited_alias::capturing(f).0
        } else {
            f()
        }
    };
    let mut classes = run_isolated(&|| {
        if for_app {
            ingest_app_library_classes(source, file)
        } else {
            ingest_library_classes(source, file)
        }
    })?;
    let Ok(nested) = run_isolated(&|| ingest_nested_library_classes(source, file, model)) else {
        return Ok((beside, Vec::new()));
    };
    let hoisted = classes
        .iter_mut()
        .filter(|class| class.name.0.as_str() == model)
        .flat_map(|class| std::mem::take(&mut class.constants))
        .filter(|(_, value)| written.iter().any(|(start, end)| (*start..*end).contains(&value.span.start)))
        .collect();
    // What the model's body nests is the caller's (`nested_under`), as is the model itself.
    let outer = ClassId(Symbol::from(model));
    let inside: Vec<ClassId> =
        super::app::nested_under(source, &outer, nested).into_iter().map(|class| class.name).collect();
    classes.retain(|class| class.name != outer && !inside.contains(&class.name));
    Ok((classes, hoisted))
}

#[derive(Clone, Copy)]
enum Walk<'a> {
    All,
    /// `All`, for an initializer ([`ingest_initializer_classes`]).
    Initializer(&'a dyn Fn(&str) -> bool),
    /// `All`, for a file Rails autoloads (`ingest_app_library_classes`).
    App,
    NestedIn(&'a str),
    Beside(&'a str),
}

/// The modules a file declares with an empty body (`module MarkA; end`):
/// constants Ruby defines, which the walk above passes over (it keeps
/// modules that define methods). A gem's marker modules are read by
/// name (`Globgem::MarkAY.name`); an app's empty helper modules keep
/// their treatment, so only the gem-source ingest asks for these.
///
/// With no method, constant or include to carry a span, the module's
/// `parent_span` is its name's, so it is known as this file's (an app
/// reopening it in an initializer is reopening the gem's module).
pub(super) fn ingest_empty_modules(source: &[u8], file: &str) -> IngestResult<Vec<LibraryClass>> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let mut out = Vec::new();
    for (scope, module) in find_all_module_declarations_with_scope(&root) {
        if module.body().is_some() {
            continue;
        }
        let mut lc = library_class_from_module_node_with_scope(&module, &scope, file)?;
        lc.parent_span = super::util::node_span(&module.constant_path(), file);
        out.push(lc);
    }
    Ok(out)
}

fn is_marker_concern_module(scope: &[String], module: &ruby_prism::ModuleNode<'_>) -> bool {
    if !scope.is_empty()
        && module_name_path(module).as_deref() == Some(&["ClassMethods".to_string()])
    {
        return false;
    }
    let Some(body) = module.body() else { return false };
    let statements = flatten_statements(body);
    !statements.is_empty()
        && statements.iter().all(|stmt| {
            stmt.as_call_node().is_some_and(|call| {
                call.receiver().is_none_or(|r| r.as_self_node().is_some())
                    && call.block().is_none()
                    && constant_id_str(&call.name()) == "extend"
                    && call.arguments().is_some_and(|args| {
                        !args.arguments().is_empty()
                            && args.arguments().iter().all(|arg| {
                                constant_path_of(&arg).is_some_and(|p| {
                                    p.join("::").trim_start_matches("::") == "ActiveSupport::Concern"
                                })
                            })
                    })
            })
        })
}

fn has_marker_concern(root: &Node<'_>) -> bool {
    find_all_module_declarations_with_scope(root)
        .iter()
        .any(|(scope, module)| is_marker_concern_module(scope, module))
}

/// The modules an initializer declares with an empty body (`module Billing; end`),
/// and those holding only other declarations that `outer` asks for: such a
/// body can as well reopen a module something else defines.
pub(super) fn ingest_bare_modules(source: &[u8], file: &str, outer: &dyn Fn(&str) -> bool) -> IngestResult<Vec<LibraryClass>> {
    let result = super::prism::parse_silent(source);
    let root = result.node();
    let mut out: Vec<LibraryClass> = Vec::new();
    for (scope, module) in find_all_module_declarations_with_scope(&root) {
        let declares_only = module.body().is_none_or(|body| {
            flatten_statements(body).iter().all(|statement| statement.as_module_node().is_some() || statement.as_class_node().is_some())
        });
        if !declares_only {
            continue;
        }
        let mut lc = library_class_from_module_node_with_scope(&module, &scope, file)?;
        lc.parent_span = super::util::node_span(&module.constant_path(), file);
        if (module.body().is_none() || outer(lc.name.0.as_str())) && !out.iter().any(|other| other.name == lc.name) {
            out.push(lc);
        }
    }
    Ok(out)
}

/// Marker `ActiveSupport::Concern` modules (`module Tag; extend ActiveSupport::Concern; end`)
/// whose body has only `extend ActiveSupport::Concern` (no methods, constants,
/// includes, or nested declarations). They carry no methods of their own, but
/// app classes include them as runtime ancestors (`include Tag`, `obj.is_a?(Tag)`,
/// `Klass < Tag`), so the module constant itself must exist in the app.
pub(super) fn ingest_marker_concerns(source: &[u8], file: &str) -> IngestResult<Vec<LibraryClass>> {
    let result = super::prism::parse_silent(source);
    let root = result.node();
    let mut out = Vec::new();
    for (scope, module) in find_all_module_declarations_with_scope(&root) {
        if !is_marker_concern_module(&scope, &module) {
            continue;
        }
        let mut lc = library_class_from_module_node_with_scope(&module, &scope, file)?;
        lc.parent_span = super::util::node_span(&module.constant_path(), file);
        out.push(lc);
    }
    Ok(out)
}

/// `Walk::All` walks every declaration; `NestedIn(outer)` walks only
/// nested ones and top-level compact names under `outer`; `Beside(model)`
/// walks every class and module but `model` and the ones under it, and
/// takes nothing written at file level (the model's file program carries
/// that, as it did before the walk).
fn ingest_library_classes_impl(
    source: &[u8],
    file: &str,
    walk: Walk<'_>,
) -> IngestResult<Vec<LibraryClass>> {
    let nested_in = match walk {
        Walk::NestedIn(outer) => Some(outer),
        _ => None,
    };
    let file_level = matches!(walk, Walk::All | Walk::App | Walk::Initializer(_));
    let outside = |model: &str, name: &str| {
        name != model && !name.strip_prefix(model).is_some_and(|rest| rest.starts_with("::"))
    };
    // Nested is lexical: a rooted `class ::Parser` in a model's body is
    // named at the top level but still written inside the model.
    let walked = |scope: &[String], nesting: &[String], path: Option<Vec<String>>| match walk {
        Walk::All | Walk::App | Walk::Initializer(_) => true,
        Walk::NestedIn(_) if !nesting.is_empty() => true,
        Walk::NestedIn(outer) => path.is_some_and(|path| {
            path.join("::").strip_prefix(outer).is_some_and(|rest| rest.starts_with("::"))
        }),
        // Beside is lexical too: a rooted declaration written in the
        // model's body is the nested walk's, whatever its name.
        Walk::Beside(model) => nesting.iter().all(|outer| outside(model, outer)) && path.is_some_and(|path| {
            outside(model, &scope.iter().chain(&path).cloned().collect::<Vec<_>>().join("::"))
        }),
    };
    super::sources::register(file, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, file);
    let root = result.node();
    let mut out = Vec::new();
    // The outer class is the model walk's, but for the value classes its
    // body declares, which are classes of their own. One the walk below
    // reaches anyway (a model nested in a module) takes them there,
    // without walking the model's class itself.
    let is_outer = |scope: &[String], class: &ruby_prism::ClassNode<'_>| {
        nested_in.is_some_and(|outer| {
            class_name_path(class).is_some_and(|path| scope.iter().cloned().chain(path).collect::<Vec<_>>().join("::") == outer)
        })
    };
    for (scope, nesting, class) in find_all_classes_with_nesting(&root) {
        if is_outer(&scope, &class) && !walked(&scope, &nesting, class_name_path(&class)) {
            out.extend(model_value_classes(&ClassId(Symbol::from(nested_in.unwrap_or_default())), &class, file));
        }
    }
    for (scope, nesting, class) in find_all_classes_with_nesting(&root)
        .into_iter()
        .filter(|(scope, nesting, class)| walked(scope, nesting, class_name_path(class)))
    {
        let outer = is_outer(&scope, &class);
        let values = match outer {
            true => model_value_classes(&ClassId(Symbol::from(nested_in.unwrap_or_default())), &class, file),
            false => Vec::new(),
        };
        // The value classes the model walk left to this one, each once.
        let fresh = |lc: &LibraryClass| !values.iter().any(|value| value.name == lc.name);
        // The model's own class, which the model walk takes, isn't walked
        // as a library class: with none of its synthesized methods in
        // scope, an alias of one (`alias final? posted?` of an enum
        // predicate) would refuse the file before the declarations its
        // body nests register. What its body declares still is.
        let (mut lc, struct_base) = match outer {
            true => (None, None),
            false => {
                let (mut lc, base) = library_class_and_struct_base(&class, &scope, file)
                    .map_err(|err| super::error_site::at(err, &class.as_node()))?;
                if let Some(path) = class_name_path(&class) {
                    record_unopened_name_segments(&mut lc, &scope, &path, &nesting);
                }
                (Some(lc), base)
            }
        };
        // BEFORE the class it serves: a superclass has to be defined
        // when the `class X < Y` line runs, and these two share a file.
        if let Some(base) = struct_base {
            out.push(base);
        }
        let owner = lc.as_ref().map_or_else(|| ClassId(Symbol::from(nested_in.unwrap_or_default())), |lc| lc.name.clone());
        let structs = struct_constant_classes(&owner, &class.body(), file)?;
        let made = super::class_new_factory::constant_classes(Some(&owner), class.body(), file);
        if let Some(lc) = lc.as_mut() {
            lc.constants.retain(|(name, _)| !structs.iter().any(|(s, _)| s == name));
            lc.constants.retain(|(name, _)| !made.iter().any(|(s, _)| s == name));
        }
        let (factories, block_constants) = super::data_factory::collect(class.body(), &owner, file)?;
        if let Some(lc) = lc.as_mut() {
            hoist_block_constants(lc, block_constants, file)?;
        } else if !block_constants.is_empty() {
            return Err(IngestError::Unsupported { file: file.into(), message: "a constant in a Data.define block of a reopened class is not modeled".into() });
        }
        out.extend(factories.into_iter().filter(|c| fresh(c)));
        out.extend(lc);
        out.extend(data_block_classes(class.body(), &owner, file)?.into_iter().filter(|c| fresh(c)));
        // Not before the owner: the struct is named under it, so the owner has to exist first.
        out.extend(structs.into_iter().map(|(_, s)| s).filter(|c| fresh(c)));
        out.extend(made.into_iter().map(|(_, c)| c));
        out.extend(values);
    }
    for (scope, nesting, module) in find_all_modules_with_nesting(&root)
        .into_iter()
        .filter(|(scope, nesting, module)| walked(scope, nesting, module_name_path(module)))
    {
        // A nested `ClassMethods` is not a namespace of its own — it's
        // ActiveSupport::Concern's class-side carrier, already folded
        // into its parent as Class-receiver methods by `walk_decl_body`.
        // Emitting it separately would define every method twice.
        if !scope.is_empty()
            && module_name_path(&module).as_deref() == Some(&["ClassMethods".to_string()])
        {
            continue;
        }
        let mut lc = library_class_from_module_node_with_scope(&module, &scope, file)
            .map_err(|err| super::error_site::at(err, &module.as_node()))?;
        if let Some(path) = module_name_path(&module) {
            record_unopened_name_segments(&mut lc, &scope, &path, &nesting);
        }
        let owner = lc.name.clone();
        let structs = struct_constant_classes(&owner, &module.body(), file)?;
        lc.constants.retain(|(name, _)| !structs.iter().any(|(s, _)| s == name));
        let made = super::class_new_factory::constant_classes(Some(&owner), module.body(), file);
        lc.constants.retain(|(name, _)| !made.iter().any(|(s, _)| s == name));
        let (factories, block_constants) = super::data_factory::collect(module.body(), &owner, file)?;
        hoist_block_constants(&mut lc, block_constants, file)?;
        out.extend(factories);
        out.push(lc);
        out.extend(data_block_classes(module.body(), &owner, file)?);
        out.extend(structs.into_iter().map(|(_, s)| s));
        out.extend(made.into_iter().map(|(_, c)| c));
    }
    // The classes and modules a load-time conditional in a class or
    // module body declares (`ConditionalArm::declarations`), which the
    // finders above do not reach: each loads only where its branch runs.
    if nested_in.is_none() {
        let conditional = conditional_declaration_classes(&root, file)?;
        out.extend(conditional.into_iter().filter(|lc| match walk {
            Walk::Beside(model) => outside(model, lc.name.0.as_str()),
            _ => true,
        }));
    }
    if out.is_empty() && file_level {
        // Not an initializer's: the boot program replays that statement, and a class beside it would define the constant twice.
        if !file.contains("config/initializers/")
            && let Some(classes) = file_struct_class(&root, file)?
        {
            return Ok(classes);
        }
    }
    // Constants written at FILE level, outside any class — lobsters'
    // `search_parser.rb` opens with `MYISAM_STOPWORDS = %w[…]` and the
    // parser's `rule(:stopword)` reads it. Ruby puts these on Object,
    // so every class in the file sees them; we hoist them into the
    // first class instead, ahead of its own constants.
    //
    // That is an approximation in exactly one direction: a file-level
    // constant read UNQUALIFIED from a different file would resolve
    // under Ruby and won't here. Reading it from inside the owning
    // class — including from inside a block in its body, which is what
    // a class-body DSL is — resolves either way, because a block
    // carries the lexical scope it was written in. The corpus has no
    // cross-file reader; a new one surfaces as a NameError naming the
    // constant, not as a silent wrong answer.
    //
    // A file-level `X = Class.new(Parent)` is not hoisted: it defines the
    // top-level class X, which any file reads, so it is that class here
    // too. Factories with external parents go ahead of the file's other
    // classes (any of which may subclass them); a factory that subclasses
    // an in-file class follows that class — Ruby resolves the superclass
    // while defining the subclass. A file of nothing else defines just
    // those classes. The nested and beside walks take no top-level
    // declaration.
    let mut made = match (file_level, root.as_program_node()) {
        (true, Some(program)) => {
            super::class_new_factory::constant_classes(None, Some(program.statements().as_node()), file)
        }
        _ => Vec::new(),
    };
    if file_level && let Some(program) = root.as_program_node() {
        let (mut data_constants, mut admitted_data_values) = (HashSet::default(), HashMap::<String, u32>::default());
        let mut data_writes = None;
        for statement in program.statements().body().iter() {
            if let Some(mut class) = file_data_class(&statement, file)
                .map_err(|err| super::error_site::at(err, &statement))?
            {
                let writes = data_writes.get_or_insert_with(|| data_constant_writes(source, &root));
                let start = statement.location().start_offset() as u32;
                let end = statement.location().end_offset() as u32;
                let target_end = file_data_declaration(&statement).unwrap().1.location().start_offset() as u32;
                let name = writes.iter().find(|(at, _)| start <= *at && *at <= target_end)
                    .map_or(class.name.0.as_str(), |(_, name)| name.as_str());
                if name.starts_with("?::") {
                    return Err(super::error_site::at(IngestError::Unsupported { file: file.into(),
                        message: format!("Data.define constant namespace could not be resolved: `{}`", class.name.0) }, &statement));
                }
                if let Some((at, _)) = writes.iter().find(|(at, written)| *at > end
                    && written == name) {
                    let err = IngestError::Unsupported { file: file.into(), message: format!("reassignment of Data.define constant `{name}` is not modeled") };
                    super::error_site::note(&err, *at as usize - name.rsplit("::").next().unwrap().len(), *at as usize);
                    return Err(err);
                }
                let reopenings = find_all_classes_with_scope(&root).into_iter().filter(|(scope, node)| {
                    class_name_path(node).is_some_and(|path| scope.iter().cloned().chain(path).collect::<Vec<_>>().join("::") == class.name.0.as_str())
                }).collect::<Vec<_>>();
                if !reopenings.is_empty() && let Some((_, call)) = file_data_declaration(&statement)
                    && let Some(body) = call.block().and_then(|block| block.as_block_node()).and_then(|block| block.body()) {
                    if let Some(work) = flatten_statements(body).iter().find(|stmt| !data_method_statement(stmt)) {
                        return Err(super::error_site::at(IngestError::Unsupported {
                            file: file.into(), message: "Data.define reopening with load-time statements in its block is not modeled".into(),
                        }, work)); }
                }
                let invalid_reopen = reopenings.iter().any(|(_, node)| {
                    node.location().start_offset() < statement.location().end_offset() || node.superclass().is_some()
                        || node.body().is_some_and(|body| flatten_statements(body).iter().any(|stmt| !data_method_statement(stmt) && stmt.as_constant_write_node().is_none()))
                });
                for (scope, node) in &reopenings {
                    if node.body().is_some_and(|body| flatten_statements(body).iter().any(|stmt| stmt.as_constant_write_node().is_some()))
                        && (node.constant_path().as_constant_read_node().is_none()
                            || scope.join("::") != class.name.0.as_str().rsplit_once("::").map_or("", |(owner, _)| owner)) {
                        return Err(super::error_site::at(IngestError::Unsupported {
                            file: file.into(), message: "qualified Data reopening initializers have a different lexical scope".into(),
                        }, &node.as_node()));
                    }
                }
                let (mut own_constants, mut file_values) = (HashSet::default(), HashSet::default());
                let first_class_constant = class.constants.len();
                for stmt in program.statements().body().iter() {
                    let Some(write) = stmt.as_constant_path_write_node() else { continue };
                    let Some(mut path) = static_constant_path(&write.target().as_node()) else { continue };
                    let Some(name) = path.pop() else { continue };
                    if path.join("::") != class.name.0.as_str()
                        || stmt.location().start_offset() < statement.location().end_offset() { continue; }
                    // `Loaf::Oven = Data.define(…)` beside `Loaf = Data.define(…)` is a class of its own, made by its own turn here.
                    if file_data_class(&stmt, file)?.is_some() {
                        own_constants.insert(stmt.location().start_offset());
                        continue;
                    }
                    let mut value = ingest_expr(&write.value(), file)?;
                    file_values.insert(value.span.start);
                    // The RHS is evaluated at file scope, not in the reopened class.
                    fn root_constants(expr: &mut Expr) {
                        if let ExprNode::Const { path } = &mut *expr.node
                            && path.first().is_some_and(|part| !part.as_str().is_empty()) {
                            path.insert(0, Symbol::from(""));
                        }
                        expr.node.for_each_child_mut(&mut root_constants);
                    }
                    root_constants(&mut value);
                    class.constants.push((Symbol::from(name), value));
                    data_constants.insert(stmt.location().start_offset());
                    own_constants.insert(stmt.location().start_offset());
                }
                let last_reopen = reopenings.iter().map(|(_, node)| node.location().start_offset())
                    .chain(own_constants.iter().copied()).max().unwrap_or(0);
                let separated = program.statements().body().iter().any(|stmt| {
                    let at = stmt.location().start_offset();
                    at >= statement.location().end_offset() && at < last_reopen
                        && !reopenings.iter().any(|(_, node)| node.location().start_offset() == at)
                        && !own_constants.contains(&at)
                });
                if invalid_reopen || separated || out.iter().any(|other| other.name == class.name && other.is_module)
                    || made.iter().any(|(_, other)| other.name == class.name) {
                    return Err(super::error_site::at(IngestError::Unsupported {
                        file: file.into(),
                        message: if separated { "Data.define declaration group is interrupted by another statement" } else { "Data.define beside another declaration of the same class" }.into(),
                    }, &statement));
                }
                // The emitter interleaves these declarations by their source spans.
                for mut reopening in out.extract_if(.., |other| other.name == class.name) {
                    class.methods.extend(reopening.methods);
                    for call in reopening.ran.calls_mut() {
                        call.decisions |= crate::expr::REPLAYED_CLASS_BODY;
                    }
                    class.constants.extend(reopening.constants);
                    class.ran.insert(reopening.ran.into_statements());
                }
                crate::class_body::record(&mut class);
                class.constants.sort_by_key(|(_, value)| value.span.start);
                if let Some(crate::dialect::LibraryClassOrigin::DataDefine { class_constant_start, .. }) = &mut class.origin {
                    *class_constant_start = (first_class_constant < class.constants.len()).then_some(first_class_constant);
                }
                class.methods.sort_by_key(|method| method.name_span.start);
                let factory_body = file_data_declaration(&statement).and_then(|(_, call)| call.block())
                    .and_then(|block| block.as_block_node()).and_then(|block| block.body());
                for body in std::iter::once(factory_body).chain(reopenings.iter().map(|(_, node)| node.body())) {
                    visibility::validate_data(body, file, &class.methods, &class.name)?;
                }
                admitted_data_values.insert(class.name.0.to_string(), statement.location().end_offset() as u32);
                for (index, (name, value)) in class.constants.iter().enumerate() {
                    if !class.data_class_constant(index) { continue; }
                    if !data_constant_value(value, &class, !file_values.contains(&value.span.start), &admitted_data_values) {
                        let err = IngestError::Unsupported { file: file.into(), message: "Data constant initializer is not a literal or a constructor call".into() };
                        super::error_site::note(&err, value.span.start as usize, value.span.end as usize);
                        return Err(err);
                    }
                    admitted_data_values.insert(format!("{}::{name}", class.name.0), value.span.end);
                }
                // A replayed visibility declaration needs the definitions present at its source position.
                let replayed = class.calls().any(|call| call.decisions & crate::expr::REPLAYED_CLASS_BODY != 0);
                let mut seen = HashSet::default();
                class.methods.reverse();
                class.methods.retain(|method| replayed || seen.insert((method.name.clone(), method.receiver)));
                class.methods.reverse();
                made.push((class.name.0.clone(), class));
            }
        }
        if made.iter().any(|(_, class)| class.data_define().is_some()) {
            for statement in program.statements().body().iter() {
                let qualified_factory = statement.as_constant_path_write_node()
                    .and_then(|write| static_constant_path(&write.target().as_node()))
                    .is_some_and(|path| made.iter().any(|(_, class)| class.name.0.as_str() == path.join("::")));
                let stdlib_require = statement.as_call_node().and_then(|call| super::file_program::literal_require(&call))
                    .is_some_and(|(feature, relative)| !relative && super::app::APP_REQUIRABLE_STDLIB.contains(&feature.as_str()));
                if statement.as_constant_write_node().is_none() && statement.as_class_node().is_none()
                    && statement.as_module_node().is_none() && !qualified_factory && !stdlib_require
                    && !data_constants.contains(&statement.location().start_offset())
                {
                    return Err(super::error_site::at(IngestError::Unsupported {
                        file: file.into(),
                        message: "file-level statements beside Data.define must be declarations".into(),
                    }, &statement));
                }
            }
        }
    }
    // Hoist remaining file-level constants into the first class of the
    // file — including when that first class is a Class.new factory and
    // the file has no ordinary `class`/`module`. Otherwise a
    // Class.new-only library file drops `TIMEOUT = 5` beside the
    // factories, and a refused factory that should stay a constant has
    // nowhere to land.
    let mut file_constants = if file_level {
        file_level_constants(&root, file, &made)?
    } else {
        Vec::new()
    };
    let mut factories: Vec<LibraryClass> = made.into_iter().map(|(_, c)| c).collect();
    if let (Walk::Initializer(in_gem), false) = (walk, file_constants.is_empty())
        && let Some(host) = out.first().or_else(|| factories.first())
        && (in_gem(host.name.0.as_str())
            || super::file_constant_hoist::ensure_safe(file, &file_constants, &out, &factories).is_err())
    {
        // Not one the class reads as it loads: the boot program runs after the classes load.
        let loaded = super::file_constant_hoist::read_at_load(host, &file_constants);
        file_constants.retain(|(name, _)| loaded.contains(name));
    }
    // No class, module or factory to host them: the file is its
    // constants, which Ruby binds on Object as the autoloader loads it.
    // Only when they are all it runs: the holder carries the writes
    // alone, so a `Labels << "ready"` after `Labels = []` would be lost.
    // Such a file is not carried, as before, and a read of its constants
    // stays refused.
    if matches!(walk, Walk::App) && out.is_empty() && factories.is_empty() && !file_constants.is_empty() {
        let only_writes = root.as_program_node().is_some_and(|program| {
            program.statements().body().iter().all(|stmt| stmt.as_constant_write_node().is_some())
        });
        if !only_writes {
            // The file's mixins and writes into other classes still are their targets' openings.
            return Ok(super::top_level_mixins::openings(&root, file, &[]));
        }
        let mut holder = file_constants_holder(file, &file_constants);
        holder.constants = file_constants;
        return Ok(vec![holder]);
    }
    if !file_constants.is_empty() {
        // A Class.new-only file with admitted factories: hoist onto the
        // first factory. Refuse when there is no host, or when the hoist
        // would put a constant where another factory/class cannot read it
        // or where its value names a class defined after the host —
        // emitting those shapes claims a program that NameErrors at load
        // or call time (invariant 6).
        super::file_constant_hoist::ensure_safe(file, &file_constants, &out, &factories)?;
        if let Some(host) = out.first_mut().or_else(|| factories.first_mut()) {
            if let Some(crate::dialect::LibraryClassOrigin::DataDefine { class_constant_start: Some(start), .. }) = &mut host.origin {
                *start += file_constants.len();
            }
            let mut consts = file_constants;
            consts.extend(std::mem::take(&mut host.constants));
            host.constants = consts;
            crate::class_body::record(host);
        }
    }
    if file_level {
        let made_here: Vec<&str> = factories.iter().map(|c| c.name.0.as_str()).collect();
        let mut openings = super::top_level_mixins::openings(&root, file, &made_here);
        mark_data_factory_constants(&mut openings, &out, &factories);
        out.extend(openings);
    }
    Ok(super::class_new_factory::order_with_file_classes(factories, out))
}

/// `Sel::LEVELS = %w[…].freeze` below the `Sel = Data.define(…) do … end`
/// of the same file is the factory's own constant, not a second opening of
/// it. Such an opening takes the factory's origin, and
/// `top_level_mixins::settle`, which knows every class the path may name,
/// hands the constant over. Literals only: any other value may run code
/// between the two writes, so it stays an opening, which `analyze::data`
/// reports. So does one below any code the file's class bodies run after
/// the factory: the write moves up to the factory, and that code could tell
/// (`Sel.const_defined?(:LEVELS)`).
pub(super) fn is_rails_root_path(value: &Expr) -> bool {
    match &*value.node {
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if method.as_str() == "freeze" && args.is_empty() =>
        {
            is_rails_root_path(recv)
        }
        // `Rails.root` / `Rails.root.join("config/examples")`: pure runtime
        // Pathname construction with no user-code side effects between writes.
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if method.as_str() == "root"
                && args.is_empty()
                && matches!(
                    &*recv.node,
                    ExprNode::Const { path }
                        if path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).eq(["Rails"])
                ) =>
        {
            true
        }
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if method.as_str() == "join"
                && !args.is_empty()
                && args.iter().all(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Str { .. } })) =>
        {
            is_rails_root_path(recv)
        }
        _ => false,
    }
}

fn mark_data_factory_constants(openings: &mut [LibraryClass], classes: &[LibraryClass], factories: &[LibraryClass]) {
    let runs = |statement: &Expr| match &*statement.node {
        ExprNode::Assign { value, .. } => !data_literal(value),
        _ => !data_literal(statement),
    };
    let file_defines_rails = classes.iter().chain(factories).chain(openings.iter()).any(|c| {
        c.name.0.as_str() == "Rails" || c.name.0.as_str().ends_with("::Rails")
    });
    let file_defines_name = |target: &str| {
        classes.iter().chain(factories).chain(openings.iter()).any(|c| {
            let cname = c.name.0.as_str();
            cname == target || cname.ends_with(&format!("::{target}"))
        })
    };
    const SAFE_STDLIB_INCLUDES: &[&str] = &[
        "Enumerable",
        "Comparable",
        "Kernel",
        "Forwardable",
        "Singleton",
        "MonitorMixin",
        "Observable",
    ];
    let running: Vec<u32> = classes.iter().chain(factories).chain(openings.iter())
        .flat_map(|class| {
            let mut spans: Vec<u32> = class.constants.iter().map(|(_, value)| value)
                .chain(class.ran.variables())
                .chain(class.calls())
                .filter(|statement| runs(statement))
                .map(|statement| statement.span.start)
                .chain(class.conditional_definitions.iter().map(|definitions| definitions.span.start))
                .collect();
            if class.includes.len() == class.include_spans.len() {
                for (inc, span) in class.includes.iter().zip(&class.include_spans) {
                    let raw = inc.0.as_str();
                    let rooted = raw.starts_with("::");
                    let name = raw.trim_start_matches("::");
                    let resolves_to_stdlib = SAFE_STDLIB_INCLUDES.contains(&name)
                        && !file_defines_name(name)
                        && (rooted || !class.name.0.as_str().contains("::"));
                    if !resolves_to_stdlib {
                        spans.push(span.start);
                    }
                }
            } else {
                spans.extend(class.include_spans.iter().map(|span| span.start));
            }
            spans
        })
        .collect();
    for opening in openings {
        let [(_, value)] = opening.constants.as_slice() else { continue };
        let Some(origin) = classes.iter().find(|class| class.name == opening.name).and_then(|class| class.origin.as_ref()) else { continue };
        let crate::dialect::LibraryClassOrigin::DataFactory { declaration_span } = origin else { continue };
        let allowed_value = data_literal(value) || (!file_defines_rails && is_rails_root_path(value));
        if allowed_value
            && value.span.start >= declaration_span.end
            && !running.iter().any(|at| (declaration_span.end..value.span.start).contains(at))
        {
            opening.origin = Some(origin.clone());
        }
    }
}

/// The block of `NAME = Data.define(:a, :b) do def … end end`, when that
/// is what `value` is: `Data` (or `::Data`) receiving `define` with
/// Symbol members only, a block with no parameter other than an unread
/// class parameter, and a body containing
/// only method definitions and bare visibility markers. Any other block
/// stays with the constant's own ingest, where a `def` is not an expression.
pub(super) fn data_define_block<'pr>(value: &Node<'pr>) -> Option<ruby_prism::BlockNode<'pr>> {
    let call = value.as_call_node()?;
    if constant_id_str(&call.name()) != "define" {
        return None;
    }
    if constant_path_of(&call.receiver()?)?.iter().filter(|s| !s.is_empty()).ne(["Data"].iter().copied()) {
        return None;
    }
    if call
        .arguments()
        .is_some_and(|args| args.arguments().iter().any(|arg| arg.as_symbol_node().is_none()))
    {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    if block.parameters().is_some() && !super::data_factory::unread_class_parameter(&block) {
        return None;
    }
    let body = block.body()?;
    body.as_statements_node()?;
    flatten_statements(body)
        .iter()
        .all(|stmt| {
            stmt.as_def_node().is_some()
                || stmt.as_call_node().is_some_and(|call| {
                    matches!(constant_id_str(&call.name()), "public" | "protected" | "private")
                        && call.receiver().is_none()
                        && call.arguments().is_none()
                        && call.block().is_none()
                })
        })
        .then_some(block)
}

/// `ContentKey = Data.define(:digest) do def cache_key = digest end` —
/// the block is `class_eval`ed on the new class, so its `def`s are that
/// class's methods, exactly as a later `class ContentKey; def …; end`
/// reopen would define them. Each such constant becomes a library class
/// of its own, `Owner::ContentKey`, carrying those methods; the constant
/// keeps the block-less factory (see `walk_decl_body`), and the Ruby
/// emitter renders the methods back into the block.
fn data_block_classes(
    body: Option<Node<'_>>,
    owner: &ClassId,
    file: &str,
) -> IngestResult<Vec<LibraryClass>> {
    let mut out = Vec::new();
    let Some(body) = body else { return Ok(out) };
    for stmt in flatten_statements(body) {
        let Some(cw) = stmt.as_constant_write_node() else { continue };
        let Some(block) = data_define_block(&cw.value()) else { continue };
        // The custom factory pass retains these methods with Data-specific
        // origin metadata and validation. Do not create a second generic
        // class for the same declaration.
        if super::data_factory::declaration(&stmt).is_some() {
            continue;
        }
        let name = ClassId(Symbol::from(format!("{}::{}", owner.0.as_str(), constant_id_str(&cw.name()))));
        // Not a carried marker: a Data block's `private_class_method :new` names the constructor Data defines.
        let visibility = Visibility::resolve_library(block.body().as_ref(), file, None, Some(&name))?;
        let DeclBody { includes, include_spans, include_statements, ran, methods, constants, unknown_calls, class_body_calls: _, class_attributes: _, noted: _, conditional_definitions } =
            walk_decl_body_with_visibility(block.body(), &name, file, DeclBodyMode::Instance, &visibility)?;
        debug_assert!(includes.is_empty() && constants.is_empty() && unknown_calls.is_empty());
        out.push(LibraryClass {
            includes,
            include_spans, include_statements, ran,
            methods,
            constants,
            conditional_definitions,
            ..LibraryClass::new(name)
        });
    }
    Ok(out)
}

fn data_method_statement(stmt: &Node<'_>) -> bool {
    if let Some(singleton) = stmt.as_singleton_class_node() {
        return singleton.expression().as_self_node().is_some()
            && singleton.body().is_none_or(|body| flatten_statements(body).iter().all(data_method_statement));
    }
    if let Some(def) = visibility::definition(stmt) {
        return def.receiver().is_none_or(|receiver| receiver.as_self_node().is_some());
    }
    stmt.as_call_node().filter(|call| call.receiver().is_none() && call.block().is_none() && visibility::marker(call))
        .is_some_and(|call| call.arguments().is_none_or(|args| args.arguments().iter().all(|arg| super::util::symbol_or_string_value(&arg).is_some())))
}

pub(super) fn data_literal(value: &Expr) -> bool {
    match &*value.node {
        ExprNode::Lit { value } => !matches!(value, Literal::Regex { .. }),
        ExprNode::Array { elements, .. } => elements.iter().all(data_literal),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(key, value)| data_literal(key) && data_literal(value)),
        // `"this side up".freeze`: a literal's own `freeze` answers the literal.
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if method.as_str() == "freeze" && args.is_empty() => data_literal(recv),
        _ => false,
    }
}

fn data_constant_value(value: &Expr, class: &LibraryClass, class_scope: bool, known: &HashMap<String, u32>) -> bool {
    if data_literal(value) { return true; }
    let earlier = |name: &str| known.get(name).is_some_and(|end| *end <= value.span.start);
    match &*value.node {
        ExprNode::Const { path } => {
            let name = path.iter().filter(|part| !part.as_str().is_empty()).map(Symbol::as_str).collect::<Vec<_>>().join("::");
            (class_scope && path.len() == 1 && earlier(&format!("{}::{name}", class.name.0))) || earlier(&name)
        }
        ExprNode::Send { recv, method, args, block: None, .. } if matches!(method.as_str(), "new" | "[]") => {
            let own = match recv.as_ref().map(|recv| &*recv.node) {
                None | Some(ExprNode::SelfRef) => class_scope && method.as_str() == "new",
                Some(ExprNode::Const { path }) => {
                    let name = path.iter().filter(|part| !part.as_str().is_empty()).map(Symbol::as_str).collect::<Vec<_>>().join("::");
                    name == class.name.0.as_str() && (!class_scope || path.first().is_some_and(|part| part.as_str().is_empty())
                        || !class.constants.iter().any(|(name, _)| name == path.first().unwrap()))
                }
                _ => false,
            };
            own && class.includes.is_empty() && !class.methods.iter().any(|method|
                method.receiver == MethodReceiver::Class && matches!(method.name.as_str(), "new" | "[]" | "allocate")
                    || method.receiver == MethodReceiver::Instance && method.name.as_str() == "initialize")
                && args.iter().all(|arg| match &*arg.node {
                    ExprNode::Hash { entries, kwargs: true } => entries.iter().all(|(key, value)| data_literal(key) && data_constant_value(value, class, class_scope, known)),
                    _ => data_constant_value(arg, class, class_scope, known),
                })
        }
        _ => false,
    }
}

/// The class a file-level statement `X = Data.define(:a, :b)` creates.
/// This is the Zeitwerk shape of a value class: Ruby
/// creates the class when it assigns the constant, so it is a library
/// class, not a file-level constant that is hoisted into another class.
/// Only distinct literal Symbol members are admitted. Other factories
/// stay unresolved constants.
///
/// A `do … end` block is the class body: Ruby runs it with `self` as
/// the new class. A `class` or `module` in the block belongs to the
/// enclosing scope, which the emitted reopen of `X` cannot express, so
/// the file is rejected.
fn file_data_class(statement: &ruby_prism::Node<'_>, file: &str) -> IngestResult<Option<LibraryClass>> {
    data_class(statement, None, file)
}

/// [`file_data_class`] for a declaration written at the top of a file
/// (`scope` `None`) or in the body of the class `scope`, whose constant
/// it then names (`Scope::X`).
fn data_class(statement: &ruby_prism::Node<'_>, scope: Option<&ClassId>, file: &str) -> IngestResult<Option<LibraryClass>> {
    let Some((name, call)) = file_data_declaration(statement) else { return Ok(None) };
    let Some(members) = data_members(&call) else { return Ok(None) };
    let owner = match scope {
        Some(scope) => ClassId(Symbol::from(format!("{}::{name}", scope.0.as_str()))),
        None => ClassId(Symbol::from(name)),
    };
    let body = || call.block().and_then(|block| block.as_block_node()).and_then(|block| block.body());
    visibility::validate_data(body(), file, &[], &owner)?;
    if super::data_factory::combined_delegation(body()) { return Err(IngestError::Unsupported { file: file.into(), message: "Data.define blocks combining delegate and delegate_missing_to are not modeled".into() }); }
    if let Some(body) = body() {
        let statements = flatten_statements(body);
        if statements.iter().any(|stmt| stmt.as_class_node().is_some() || stmt.as_module_node().is_some()) {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: "class or module inside a Data.define block".into(),
            });
        }
        // Ruby runs a load-time statement while the earlier definition is active,
        // but only the last definition is kept and emitted.
        let mut first: HashMap<(&str, bool), usize> = HashMap::default();
        for (index, stmt) in statements.iter().enumerate() {
            let Some(def) = visibility::definition(stmt) else { continue };
            let key = (constant_id_str(&def.name()), def.receiver().is_some());
            let start = *first.entry(key).or_insert(index);
            if let Some(work) = statements[start..index].iter().skip(1).find(|stmt| !data_method_statement(stmt)) {
                return Err(super::error_site::at(IngestError::Unsupported {
                    file: file.into(),
                    message: "Data.define block with a load-time statement between two definitions of a method is not modeled".into(),
                }, work));
            }
        }
    }
    let visibility = Visibility::resolve_data(body().as_ref(), file, &owner)?;
    let DeclBody { includes, include_spans, include_statements, mut ran, methods, constants, mut unknown_calls, class_body_calls: _, class_attributes: _, noted: _, conditional_definitions } =
        walk_decl_body_with_visibility(body(), &owner, file, DeclBodyMode::Instance, &visibility)?;
    take_class_ivar_initializers(&mut unknown_calls).into_iter().for_each(|write| ran.take(write));
    for call in &mut unknown_calls {
        if matches!(&*call.node, ExprNode::Send { method, .. }
            if matches!(method.as_str(), "private_class_method" | "public_class_method" | "private" | "public" | "protected")) {
            call.decisions |= crate::expr::REPLAYED_CLASS_BODY;
        }
    }
    ran.take_calls(unknown_calls);
    Ok(Some(LibraryClass {
        includes,
        include_spans, include_statements, ran,
        methods,
        origin: Some(crate::dialect::LibraryClassOrigin::DataDefine {
            members,
            span: super::util::node_span(&call.as_node(), file),
            class_constant_start: None,
            superclass_of: None,
        }),
        constants,
        conditional_definitions,
        ..LibraryClass::new(owner)
    }))
}

/// `X = Data.define(:a) do … end` or `X = Struct.new(:a) do … end` in a
/// model's body. Ruby creates the class when the constant is assigned,
/// running the block as its body, so it is a class of its own,
/// `Model::X`: the model walk passes over the statement and the nested
/// walk of the model's file registers the class ([`model_value_classes`]),
/// as either does for a `class X` nested there.
///
/// A `Data.define` block is taken only when it holds nothing but method
/// definitions and bare visibility markers ([`data_define_block`]), as in
/// a plain class body: a method reads the model's constants through the
/// class's name, which the analyzer roots, but an `include` or a constant
/// the block writes would be looked up from the model, where the emitted
/// class cannot follow. So is one whose class does not ingest: it stays
/// the model's statement, and keeps the errors it had there.
///
/// `enclosing` is the statements of the model's body, which a `Struct.new(*KEYS)` reads.
pub(super) fn model_value_class(statement: &ruby_prism::Node<'_>, enclosing: &[ruby_prism::Node<'_>], owner: &ClassId, file: &str) -> bool {
    model_value_class_of(statement, enclosing, owner, file).is_some()
}

/// The classes a [`model_value_class`] statement declares: a struct's base ahead of it.
fn model_value_class_of(statement: &ruby_prism::Node<'_>, enclosing: &[ruby_prism::Node<'_>], owner: &ClassId, file: &str) -> Option<Vec<LibraryClass>> {
    let write = statement.as_constant_write_node()?;
    let value = write.value();
    if struct_constant_block(statement, enclosing) {
        return struct_constant_class(owner, struct_constant(statement, enclosing)?, file).ok();
    }
    // `def Other.x` in the block defines on `Other`, which the class cannot carry.
    let block = data_define_block(&value)?;
    let on_other = |stmt: &Node<'_>| {
        stmt.as_def_node().and_then(|def| def.receiver()).is_some_and(|recv| recv.as_self_node().is_none())
    };
    if block.body().map(flatten_statements).unwrap_or_default().iter().any(on_other) {
        return None;
    }
    data_class(statement, Some(owner), file).ok().flatten().map(|class| vec![class])
}

/// A `X = Struct.new(…) do … end` or `X = Data.define(…) do … end` inside a
/// test class body: hoisted into `TestModule::inner_classes` under a unique
/// hoisted name (`hoisted_name`, avoiding collisions with app classes) so
/// `def` items in the block ingest as methods instead of hitting `NESTED_DEF`.
pub(super) fn test_value_class_of(
    statement: &ruby_prism::Node<'_>,
    hoisted_name: &ClassId,
    file: &str,
) -> Option<Vec<LibraryClass>> {
    let write = statement.as_constant_write_node()?;
    let value = write.value();
    if struct_constant_block(statement, &[]) {
        let spec = struct_constant(statement, &[])?;
        return file_struct_class_named(hoisted_name.0.as_str().to_string(), spec, file)
            .ok()
            .flatten();
    }
    let block = data_define_block(&value)?;
    let on_other = |stmt: &Node<'_>| {
        stmt.as_def_node()
            .and_then(|def| def.receiver())
            .is_some_and(|recv| recv.as_self_node().is_none())
    };
    if block.body().map(flatten_statements).unwrap_or_default().iter().any(on_other) {
        return None;
    }
    let mut class = data_class(statement, None, file).ok().flatten()?;
    class.name = hoisted_name.clone();
    for m in &mut class.methods {
        m.enclosing_class = Some(hoisted_name.0.clone());
    }
    Some(vec![class])
}

/// The value classes the model `outer`'s body declares
/// ([`model_value_class`]), for when the nested walk of its file is
/// refused: the model walk passed over them either way.
pub fn ingest_model_value_classes(source: &[u8], file: &str, outer: &str) -> Vec<LibraryClass> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let owner = ClassId(Symbol::from(outer));
    find_all_classes_with_scope(&root)
        .into_iter()
        .filter(|(scope, class)| {
            class_name_path(class).is_some_and(|path| scope.iter().cloned().chain(path).collect::<Vec<_>>().join("::") == outer)
        })
        .flat_map(|(_, class)| model_value_classes(&owner, &class, file))
        .collect()
}

/// The classes [`model_value_class`] statements of `owner`'s body declare,
/// in source order.
fn model_value_classes(owner: &ClassId, class: &ruby_prism::ClassNode<'_>, file: &str) -> Vec<LibraryClass> {
    let statements = class.body().map(flatten_statements).unwrap_or_default();
    statements.iter().filter_map(|s| model_value_class_of(s, &statements, owner, file)).flatten().collect()
}

/// A file whose only statement is `X = Struct.new(…)` or `A::X = Struct.new(…)`,
/// the class it defines read as one a class body's `X = Struct.new(…)` defines.
fn file_struct_class(root: &ruby_prism::Node<'_>, file: &str) -> IngestResult<Option<Vec<LibraryClass>>> {
    let Some((name, spec)) = file_struct_write(root) else { return Ok(None) };
    let mut out = Vec::new();
    // A block's `Y = Struct.new(…)` is the top level's constant, as the file's own statement is.
    for nested in struct_constants(&spec.body) {
        if let Some(classes) = file_struct_class_named(nested.name.as_str().to_string(), nested, file)? {
            out.extend(classes);
        }
    }
    if let Some(classes) = file_struct_class_named(name, spec, file)? {
        out.splice(0..0, classes);
    }
    Ok(Some(out))
}

fn file_struct_class_named(name: String, spec: StructConstant<'_>, file: &str) -> IngestResult<Option<Vec<LibraryClass>>> {
    let id = ClassId(Symbol::from(name));
    let (base, mut class) = struct_constant_shell(&id, &spec);
    if spec.body.is_some() {
        class.methods.extend(walk_decl_body(spec.body, &id, file, DeclBodyMode::Instance)?.methods);
    }
    Ok(Some(base.into_iter().chain([class]).collect()))
}

fn file_struct_write<'pr>(root: &ruby_prism::Node<'pr>) -> Option<(String, StructConstant<'pr>)> {
    let statements = root.as_program_node()?.statements().body();
    let mut iter = statements.iter();
    let (Some(statement), None) = (iter.next(), iter.next()) else { return None };
    let (name, value) = match statement.as_constant_write_node() {
        Some(write) => (constant_id_str(&write.name()).to_string(), write.value()),
        None => {
            let write = statement.as_constant_path_write_node()?;
            (static_constant_path(&write.target().as_node())?.join("::"), write.value())
        }
    };
    Some((name, struct_constant_spec(&value, &[])?))
}

/// A file-level `X = Data.define(…)` or `A::X = Data.define(…)`, with
/// no block or with a block that takes no parameters.
fn file_data_declaration<'pr>(statement: &ruby_prism::Node<'pr>) -> Option<(String, ruby_prism::CallNode<'pr>)> {
    let (name, value) = match statement.as_constant_write_node() {
        Some(write) => (constant_id_str(&write.name()).to_string(), write.value()),
        None => {
            let write = statement.as_constant_path_write_node()?;
            (static_constant_path(&write.target().as_node())?.join("::"), write.value())
        }
    };
    let call = value.as_call_node()?;
    if call.name().as_slice() != b"define" {
        return None;
    }
    if let Some(block) = call.block() {
        if block.as_block_node()?.parameters().is_some() {
            return None;
        }
    }
    if constant_path_of(&call.receiver()?)? != ["Data"] {
        return None;
    }
    Some((name, call))
}

// Visit assignment targets, not only statements: destructuring and operator writes
// also rebind constants. Resolve the namespace rather than concatenating lexical names.
fn data_constant_writes(source: &[u8], root: &Node<'_>) -> Vec<(u32, String)> {
    let resolver = crate::analyze::ConstResolver::from_app_sources(&[
        crate::span::SourceFile { path: "data_rebindings.rb".into(), text: String::from_utf8_lossy(source).into_owned() },
    ]);
    let factories = root.as_program_node().into_iter().flat_map(|program| program.statements().body().iter())
        .filter_map(|statement| file_data_declaration(&statement).map(|(name, _)| name.trim_start_matches("Object::").to_string())).collect();
    resolved_data_constant_writes(root, &resolver, crate::span::FileId(1), &factories)
}

fn resolved_data_constant_writes(root: &Node<'_>, resolver: &crate::analyze::ConstResolver, file: crate::span::FileId, factories: &HashSet<String>) -> Vec<(u32, String)> {
    struct Writes<'a> {
        resolver: &'a crate::analyze::ConstResolver,
        file: crate::span::FileId,
        factories: &'a HashSet<String>,
        owner: Option<String>,
        out: Vec<(u32, String)>,
    }
    impl Writes<'_> {
        fn span(&self, node: &Node<'_>) -> Span {
            Span { file: self.file, start: node.location().start_offset() as u32, end: node.location().end_offset() as u32 }
        }
        fn path(&self, node: &Node<'_>) -> Option<String> {
            let path = static_constant_path(node)?.into_iter().map(Symbol::from).collect::<Vec<_>>();
            self.resolver.namespace(self.span(node), &path).map(|id| id.0.to_string())
                .or_else(|| self.resolver.declaration_name(self.span(node), &path)
                    .filter(|name| self.factories.contains(*name)).map(str::to_string))
        }
        fn binding(&mut self, node: &Node<'_>) {
            let bare = node.as_constant_write_node().map(|n| (n.name(), n.name_loc()))
                .or_else(|| node.as_constant_or_write_node().map(|n| (n.name(), n.name_loc())))
                .or_else(|| node.as_constant_and_write_node().map(|n| (n.name(), n.name_loc())))
                .or_else(|| node.as_constant_operator_write_node().map(|n| (n.name(), n.name_loc())))
                .or_else(|| node.as_constant_target_node().map(|n| (n.name(), n.location())));
            if let Some((name, loc)) = bare {
                if let Some(owner) = &self.owner {
                    self.record(loc.end_offset() as u32, owner.clone(), constant_id_str(&name).to_string());
                }
                return;
            }
            let target = node.as_constant_path_write_node().map(|n| n.target())
                .or_else(|| node.as_constant_path_or_write_node().map(|n| n.target()))
                .or_else(|| node.as_constant_path_and_write_node().map(|n| n.target()))
                .or_else(|| node.as_constant_path_operator_write_node().map(|n| n.target()));
            let (parent, name, end) = if let Some(target) = target {
                (target.parent(), target.name(), target.location().end_offset())
            } else if let Some(target) = node.as_constant_path_target_node() {
                (target.parent(), target.name(), target.location().end_offset())
            } else { return };
            if let Some(name) = name {
                let owner = parent.map_or_else(String::new, |parent| self.path(&parent).unwrap_or_else(|| "?".into()));
                self.record(end as u32, owner, constant_id_str(&name).to_string());
            }
        }
        fn record(&mut self, end: u32, owner: String, name: String) {
            let owner = owner.trim_start_matches("Object::");
            let name = if owner.is_empty() || owner == "Object" { name } else { format!("{owner}::{name}") };
            self.out.push((end, name));
        }
        fn body(&mut self, path: Node<'_>, body: Option<Node<'_>>) {
            let outer = self.owner.take();
            self.owner = Some(self.resolver.namespace_body(self.span(&path)).map_or_else(|| "?".into(), |id| id.0.to_string()));
            if let Some(body) = body { ruby_prism::Visit::visit(self, &body); }
            self.owner = outer;
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Writes<'_> {
        fn visit_branch_node_enter(&mut self, node: Node<'pr>) { self.binding(&node); }
        fn visit_leaf_node_enter(&mut self, node: Node<'pr>) { self.binding(&node); }
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if let Some(parent) = node.superclass() { self.visit(&parent); }
            self.body(node.constant_path(), node.body());
        }
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) { self.body(node.constant_path(), node.body()); }
        fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
            let outer = self.owner.take();
            if let Some(body) = node.body() { self.visit(&body); }
            self.owner = outer;
        }
        // These bodies execute at runtime, not when their enclosing declaration loads.
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            if let Some(receiver) = node.receiver() { self.visit(&receiver); }
        }
        fn visit_block_node(&mut self, _: &ruby_prism::BlockNode<'pr>) {}
        fn visit_lambda_node(&mut self, _: &ruby_prism::LambdaNode<'pr>) {}
    }
    let mut writes = Writes { resolver, file, factories, owner: Some(String::new()), out: Vec::new() };
    ruby_prism::Visit::visit(&mut writes, root);
    writes.out
}

// Another file has no proven load order relative to the factory: refuse a
// competing binding in either order instead of moving it around the declaration.
pub(super) fn cross_file_data_rebindings(app: &crate::App, sources: &[crate::span::SourceFile], resolver: &crate::analyze::ConstResolver) -> Vec<(Span, IngestError)> {
    let factories = app.library_classes.iter().filter_map(|class| class.data_define()
        .map(|(_, span)| (span.file, class.name.0.as_str().trim_start_matches("Object::")))).collect::<Vec<_>>();
    let mut out = Vec::new();
    if factories.is_empty() { return out; }
    let names = factories.iter().map(|(_, name)| name.to_string()).collect();
    for (index, source) in sources.iter().enumerate() {
        let file = crate::span::FileId(index as u32 + 1);
        let others = factories.iter().filter(|(owner, _)| *owner != file).collect::<Vec<_>>();
        if !source.path.ends_with(".rb") || !others.iter().any(|(_, name)| source.text.contains(name.rsplit("::").next().unwrap())) { continue; }
        let parsed = super::prism::parse_silent(source.text.as_bytes());
        for (at, written) in resolved_data_constant_writes(&parsed.node(), resolver, file, &names) {
            if let Some((_, name)) = others.iter().find(|(_, name)| written == *name) {
                let span = Span { file, start: at - name.rsplit("::").next().unwrap().len() as u32, end: at };
                out.push((span, IngestError::Unsupported { file: source.path.clone(), message: format!("reassignment of Data.define constant `{name}` across files is not modeled") }));
            }
        }
    }
    out
}

/// The segments of a constant path in which every part is a constant.
/// `constant_path_of` drops a part that is not one, so it would read
/// `record::X` as `X`.
fn static_constant_path(node: &ruby_prism::Node<'_>) -> Option<Vec<String>> {
    if let Some(read) = node.as_constant_read_node() {
        return Some(vec![constant_id_str(&read.name()).to_string()]);
    }
    let path = node.as_constant_path_node()?;
    let mut segments = match path.parent() {
        Some(parent) => static_constant_path(&parent)?,
        None => Vec::new(),
    };
    segments.push(constant_id_str(&path.name()?).to_string());
    Some(segments)
}

/// The members of a `Data.define` call when each one is a distinct
/// Symbol literal.
fn data_members(call: &ruby_prism::CallNode<'_>) -> Option<Vec<Symbol>> {
    let mut members = Vec::new();
    if let Some(args) = call.arguments() {
        for arg in args.arguments().iter() {
            let member = Symbol::from(symbol_value(&arg)?);
            if members.contains(&member) {
                return None;
            }
            members.push(member);
        }
    }
    Some(members)
}

/// `NAME = <expr>` statements at the top level of a file, in source
/// order. Only direct program-body statements — anything inside a
/// class or module body is that declaration's own constant and is
/// collected by `walk_decl_body`. The classes `made` by file-level
/// `Class.new` are not values to hoist.
fn file_level_constants(
    root: &ruby_prism::Node<'_>,
    file: &str,
    made: &[(Symbol, LibraryClass)],
) -> IngestResult<Vec<(Symbol, Expr)>> {
    let mut out = Vec::new();
    let Some(prog) = root.as_program_node() else {
        return Ok(out);
    };
    for stmt in prog.statements().body().iter() {
        let Some(cw) = stmt.as_constant_write_node() else { continue };
        if is_sorbet_type_alias(&cw.value()) {
            continue;
        }
        if made.iter().any(|(name, _)| name.as_str() == constant_id_str(&cw.name())) {
            continue;
        }
        out.push((
            Symbol::from(constant_id_str(&cw.name())),
            ingest_expr(&cw.value(), file)?,
        ));
    }
    Ok(out)
}

pub(super) fn library_class_from_node(
    class: &ruby_prism::ClassNode<'_>,
    file: &str,
) -> IngestResult<LibraryClass> {
    library_class_from_node_with_scope(class, &[], file)
}

/// `class << Rails.application ... end` — the site-wide-settings idiom
/// in config/application.rb: config methods (`read_only?`, `name`,
/// `domain`) defined on the application *instance's* singleton at the
/// top level of the file, outside the Application class body. Returns
/// the def'd methods with Instance receivers — callers reach them as
/// `Rails.application.<m>`, so once the class is emitted as a
/// `Rails::Application` reopen they're plain instance methods (the
/// application object is a singleton, making instance-vs-singleton
/// definition indistinguishable to callers). Empty when the file has
/// no such block.
pub fn ingest_rails_application_singleton_methods(
    source: &[u8],
    file: &str,
) -> IngestResult<Vec<MethodDef>> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let owner = ClassId(Symbol::from("Rails::Application"));
    let mut out: Vec<MethodDef> = Vec::new();
    let Some(prog) = root.as_program_node() else {
        return Ok(out);
    };
    for stmt in prog.statements().body().iter() {
        let Some(sc) = stmt.as_singleton_class_node() else { continue };
        let Some(call) = sc.expression().as_call_node() else { continue };
        if constant_id_str(&call.name()) != "application" || call.arguments().is_some() {
            continue;
        }
        let Some(recv) = call.receiver() else { continue };
        let Some(path) = constant_path_of(&recv) else { continue };
        if path.join("::") != "Rails" {
            continue;
        }
        let body = walk_decl_body(sc.body(), &owner, file, DeclBodyMode::Instance)?;
        if body.ran.has_variables() {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: "Rails application singleton class-variable initialization is not modeled".into(),
            });
        }
        // Rubydex records no constant references inside a singleton
        // class opened on an expression, so its constants carry no
        // source answer to require.
        let mut methods = body.methods;
        for method in &mut methods {
            mark_unindexed_const_refs(&mut method.body);
        }
        out.extend(methods);
    }
    Ok(out)
}

fn mark_unindexed_const_refs(expr: &mut crate::expr::Expr) {
    if matches!(&*expr.node, crate::expr::ExprNode::Const { .. }) {
        expr.decisions |= crate::expr::UNINDEXED_SCOPE_CONST_REF;
    }
    expr.node.for_each_child_mut(&mut mark_unindexed_const_refs);
}

/// Build a LibraryClass for a class declaration, prepending the
/// enclosing module path (`scope`) to the class's own constant-path
/// name. `module ActiveRecord; class Base` becomes `ClassId
/// ("ActiveRecord::Base")`. Top-level classes (empty scope) keep
/// their bare name. The fully-qualified ClassId aligns with the
/// shape RBS scope tracking now produces — body-typer registry
/// keys + RBS-derived `Ty::Class { id }` use the same path string.
pub(super) fn library_class_from_node_with_scope(
    class: &ruby_prism::ClassNode<'_>,
    scope: &[String],
    file: &str,
) -> IngestResult<LibraryClass> {
    library_class_and_struct_base(class, scope, file).map(|(lc, _)| lc)
}

/// The class, plus the synthesized base a `Struct.new(...)` or
/// `Data.define(...)` superclass expression turned into (`None` for
/// every ordinary class).
pub(super) fn library_class_and_struct_base(
    class: &ruby_prism::ClassNode<'_>,
    scope: &[String],
    file: &str,
) -> IngestResult<(LibraryClass, Option<LibraryClass>)> {
    let name_path = class_name_path(class).ok_or_else(|| IngestError::Unsupported {
        file: file.into(),
        message: "library class name must be a simple constant or path".into(),
    })?;
    let mut full_path: Vec<String> = scope.to_vec();
    full_path.extend(name_path);
    let owner = ClassId(Symbol::from(full_path.join("::")));

    let source_parent_span = class
        .superclass()
        .map(|n| super::util::node_span(&n, file))
        .unwrap_or_default();
    let parent = class.superclass().and_then(|n| {
        constant_path_of(&n)
            .or_else(|| super::engine_config::folded_superclass(&n))
            .map(|p| ClassId(Symbol::from(p.join("::"))))
    });
    // A superclass EXPRESSION — `class Image < Struct.new(:asset_path,
    // :width, :height)`. `constant_path_of` has no answer for a call
    // node, so the parent used to come back None and the class emitted
    // as a bare `class Image`: its `super(...)` reached
    // `BasicObject#initialize` and the app died at LOAD time with
    // "wrong number of arguments". See `struct_superclass_members`.
    let struct_members = if parent.is_none() {
        class.superclass().and_then(|n| struct_superclass_members(&n))
    } else {
        None
    };
    let data_base = if parent.is_none() {
        class.superclass().and_then(|n| data_superclass(&owner, &n, file))
    } else {
        None
    };
    let parent = match (&struct_members, &data_base) {
        (Some(_), _) => Some(struct_base_id(&owner)),
        (None, Some(base)) => Some(base.name.clone()),
        (None, None) => parent,
    };
    let deferred = parent.is_none()
        && class.superclass().is_some_and(|n| super::configured_superclass::defer(&owner, &n, source_parent_span, file));
    if parent.is_none() && class.superclass().is_some() && !deferred {
        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
            source_parent_span,
            None,
            "superclass",
            format!("`{}`'s superclass is an expression evaluated when the class loads, not a constant, so the class is emitted without it", owner.0.as_str()),
        ));
    }

    let DeclBody {
        mut includes,
        mut include_spans, mut include_statements, mut ran,
        mut methods,
        mut constants,
        mut unknown_calls,
        class_body_calls: _,
        class_attributes: _, noted: _, conditional_definitions,
    } = walk_decl_body(class.body(), &owner, file, DeclBodyMode::Instance)?;
    // Not the write under a superclass: Ruby skips `X = … unless defined?(X)` when the parent holds `X`, which this body cannot see.
    if class.superclass().is_some()
        && let Some(stmts) = class.body().and_then(|b| b.as_statements_node())
    {
        for stmt in stmts.body().iter() {
            if let Some(cw) = constant_write_unless_defined(&stmt) {
                constants.retain(|(n, _)| n.as_str() != constant_id_str(&cw.name()));
            }
        }
    }
    // An alias of a builtin captured the superclass's method where the
    // superclass defines it; the delegation can't tell (`OBJECT_BUILTINS`).
    // Except in the support walk, which captures it as the alias it is for `inherited_alias::settle` to look the original
    // up along the superclass chain (Hashie's `Dash < Hash` aliasing `inspect`).
    if class.superclass().is_some() && super::inherited_alias::is_capturing() {
        let mut kept = Vec::with_capacity(methods.len());
        for m in methods.drain(..) {
            match builtin_delegate_target(&m.body) {
                Some(from) => unknown_calls.push(super::inherited_alias::capture(m.name.as_str(), &from, m.name_span)),
                None => kept.push(m),
            }
        }
        methods = kept;
    }
    if class.superclass().is_some() && methods.iter().any(|m| delegates_to_builtin(&m.body)) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: "alias names a method this body has not defined".into(),
        });
    }

    // A `T::Struct` is a class GENERATOR, not an annotation: `const
    // :name, String` IS the constructor and the reader. Lower it into
    // the plain Ruby it stands for, so the emitted tree needs no
    // sorbet-runtime to build one.
    let parent = if parent.as_ref().is_some_and(is_sorbet_struct_parent) {
        let members = sorbet_struct_members(class.body(), file);
        let comparable = includes
            .iter()
            .any(|i| i.0.as_str() == "T::Struct::ActsAsComparable");
        // The declarations become methods, so they must not also be
        // emitted as calls; the sorbet mixins have nothing left to
        // provide.
        unknown_calls.retain(|call| !is_struct_declaration(call));
        // Keep `include_spans` aligned: both vecs are parallel and
        // `retain` alone would desync them if applied separately.
        let keep: Vec<bool> = includes.iter().map(|i| !i.0.as_str().starts_with("T::")).collect();
        let mut k = keep.iter();
        includes.retain(|_| *k.next().unwrap());
        let mut k = keep.iter();
        include_spans.retain(|_| *k.next().unwrap());
        crate::dialect::include_statements::retained(&mut include_statements, &keep);
        let mut synthesized = synth_sorbet_struct_methods(&owner, &members, comparable, true);
        synthesized.append(&mut methods);
        methods = synthesized;
        None
    } else if parent.as_ref().is_some_and(is_sorbet_enum_parent) {
        // The body walk already read the members out of `enums do` as
        // constants of this class, receiver spelled out, so they are
        // read from there rather than from the block a second time.
        // Each member is told the constant it is bound to. sorbet reads
        // that off the constant table when the `enums` block finishes;
        // here it is known at ingest, and `inspect` needs it.
        for (name, value) in constants.iter_mut() {
            if !is_enum_member(&owner, value) {
                continue;
            }
            if let ExprNode::Send { args, .. } = &mut *value.node {
                // `Desktop = new` — no serialized value given. sorbet
                // derives it from the constant name, and derives it by
                // DOWNCASING and nothing else: `PartiallyCompleted` is
                // "partiallycompleted", not "partially_completed"
                // (`const_to_serialized_val`, whose own comment says
                // the lowercase form is historical). Without this the
                // constant name landed in the value's slot and the
                // member was built with one argument where the
                // constructor takes two — an ArgumentError at LOAD
                // time, which takes the whole tree with it.
                if args.is_empty() {
                    args.push(str_lit(&name.as_str().to_lowercase()));
                }
                args.push(str_lit(name.as_str()));
            }
        }
        let members = sorbet_enum_members(&owner, &constants);
        unknown_calls.retain(|call| !is_enums_declaration(call));
        let mut synthesized = synth_sorbet_enum_methods(&owner, &members);
        route_super_to_synthesized(&mut synthesized, &mut methods).map_err(|name| IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "`super` in `{name}` with keyword, rest or forwarding parameters is not modeled for a T::Enum override"
            ),
        })?;
        synthesized.append(&mut methods);
        methods = synthesized;
        None
    } else {
        parent
    };
    let base = struct_members
        .as_ref()
        .map(|(members, keyword_init)| struct_base_class(&owner, members, *keyword_init))
        .or(data_base);
    take_class_ivar_initializers(&mut unknown_calls).into_iter().for_each(|write| ran.take(write));
    ran.take_calls(unknown_calls);
    Ok((
        LibraryClass {
            parent,
            // Generated bases replace the source superclass expression;
            // keep the source span only when the Const parent survived.
            parent_span: if base.is_some() {
                Span::synthetic()
            } else {
                source_parent_span
            },
            includes,
            include_spans, include_statements, ran,
            methods,
            constants,
            conditional_definitions,
            ..LibraryClass::new(owner)
        },
        base,
    ))
}

/// `NAME = T.type_alias { … }` — a constant holding a TYPE. Unlike
/// `T::Struct` and `T::Enum` it generates nothing and answers nothing:
/// the only thing that ever reads it is a `sig`, and those are read
/// before they are dropped. So the constant goes with them rather than
/// being carried into an emitted tree that has no sorbet-runtime to
/// build the type object with.
pub(super) fn is_sorbet_type_alias(value: &ruby_prism::Node<'_>) -> bool {
    let Some(call) = value.as_call_node() else { return false };
    match constant_id_str(&call.name()) {
        "type_alias" => call
            .receiver()
            .and_then(|r| r.as_constant_read_node())
            .is_some_and(|c| constant_id_str(&c.name()) == "T"),
        // `EventType = type_member { { upper: Event } }` — a type
        // PARAMETER, declared by a receiverless call `T::Generic`
        // provides. The annotations pass drops that `extend`, which is
        // right, and left this behind, which was not: the emitted
        // class called a method nothing defines and the tree stopped
        // loading there. A type parameter has no more runtime than the
        // alias above it, and the only thing that reads either is a
        // `sig`.
        "type_member" | "type_template" => call.receiver().is_none(),
        _ => false,
    }
}

/// `T::Enum` in superclass position. Like `T::Struct` it is a class
/// GENERATOR, not an annotation: `enums do Fill = new("fill") end`
/// declares members other code names and a serialization surface other
/// code calls, so the class is lowered into the plain Ruby it stands
/// for rather than dropped or carried.
fn is_sorbet_enum_parent(parent: &ClassId) -> bool {
    parent.0.as_str() == "T::Enum"
}

/// The `enums do … end` call in the collected class-body calls. The
/// members were read out of it as constants by the body walk, so
/// replaying the call would re-declare them against a `T::Enum` that
/// is not there.
fn is_enums_declaration(call: &Expr) -> bool {
    matches!(
        &*call.node,
        ExprNode::Send { recv: None, method, .. } if method.as_str() == "enums"
    )
}

/// One normalized member, shared by Sorbet's synthesized surface and
/// consumers such as Rails enum mapping ingestion. Constructor layout stays
/// here; consumers read the serialized expression, not positional arguments.
pub(super) struct SorbetEnumMember {
    pub(super) name: Symbol,
    pub(super) serialized: Expr,
}

pub(super) fn sorbet_enum_members(owner: &ClassId, constants: &[(Symbol, Expr)]) -> Vec<SorbetEnumMember> {
    constants.iter().filter(|(_, value)| is_enum_member(owner, value))
        .map(|(name, value)| {
            let ExprNode::Send { args, .. } = &*value.node else { unreachable!() };
            SorbetEnumMember {
                name: name.clone(),
                serialized: args.first().expect("enum constructors are normalized before projection").clone(),
            }
        }).collect()
}

/// The literal-only subset safe for Rails mapping expansion. Guard the
/// original source BEFORE annotation erasure, then read the same normalized
/// member projection that supplies Sorbet's emitted `values`/`serialize`.
pub(super) fn literal_sorbet_members(
    class: &ruby_prism::ClassNode<'_>,
    scope: &[String],
    file: &str,
) -> Option<Vec<(Symbol, Literal)>> {
    let base = class.superclass()?.as_constant_path_node()?;
    let namespace = base.parent()?;
    if constant_path_of(&base.as_node())?.join("::") != "T::Enum"
        || !(namespace.as_constant_read_node().is_some()
            || namespace.as_constant_path_node().is_some_and(|path| path.parent().is_none()))
    {
        return None;
    }
    let statements = flatten_statements(class.body()?);
    let [declaration] = statements.as_slice() else { return None };
    let call = declaration.as_call_node()?;
    if constant_id_str(&call.name()) != "enums"
        || call.receiver().is_some()
        || call.arguments().is_some()
    {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    if block.parameters().is_some() {
        return None;
    }
    let statements = flatten_statements(block.body()?);
    if statements.is_empty() || statements.iter().any(|statement| {
        let Some(write) = statement.as_constant_write_node() else { return true };
        let Some(call) = write.value().as_call_node() else { return true };
        call.receiver().is_some() || call.block().is_some()
            || call.arguments().is_none_or(|args| {
                let arguments: Vec<_> = args.arguments().iter().collect();
                !matches!(arguments.as_slice(), [argument] if argument.as_string_node().is_some())
            })
    }) {
        return None;
    }
    let library = library_class_from_node_with_scope(class, scope, file).ok()?;
    let members = sorbet_enum_members(&library.name, &library.constants);
    if members.len() != statements.len() {
        return None;
    }
    let mut names = HashSet::default();
    let mut serialized = HashSet::default();
    members.into_iter().map(|member| {
        if !names.insert(member.name.clone()) {
            return None;
        }
        let ExprNode::Lit { value: Literal::Str { value } } = &*member.serialized.node else {
            return None;
        };
        if !serialized.insert(value.clone()) {
            return None;
        }
        Some((member.name, Literal::Str { value: value.clone() }))
    }).collect()
}

/// A class-body constant initialized by this class's own `new` — which
/// is what the body walk makes of a member inside `enums do`, receiver
/// spelled out. A `T::Enum` may hold other constants (an alias for a
/// member, a lookup table); those are not members and are left alone.
fn is_enum_member(owner: &ClassId, value: &Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, .. } = &*value.node else { return false };
    if method.as_str() != "new" {
        return false;
    }
    let ExprNode::Const { path } = &*recv.node else { return false };
    path.iter().map(Symbol::as_str).collect::<Vec<_>>().join("::") == owner.0.as_str()
}

fn str_lit(value: &str) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Lit { value: crate::expr::Literal::Str { value: value.to_string() } },
    )
}

fn call(recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv,
            method: Symbol::from(method),
            args,
            block: None,
            parenthesized: true,
        },
    )
}

fn local(name: &str) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(name) })
}

/// The plain Ruby a `T::Enum` stands for. The surface is sorbet's own,
/// read off `T::Enum` rather than guessed: `serialize` answers the
/// value a member was built from, `values` lists the members,
/// `try_deserialize` maps a value back to the member that carries it
/// (nil when none does) and `from_serialized` / `deserialize` raise
/// `KeyError` there instead, `has_serialized?` asks without raising,
/// and `to_s` delegates to `inspect`.
///
/// `==` is deliberately absent: sorbet's is identity (`super`) outside
/// migration mode, and members are single instances bound to
/// constants, so the plain class already answers it the same way.
fn synth_sorbet_enum_methods(owner: &ClassId, members: &[SorbetEnumMember]) -> Vec<MethodDef> {
    let method = |name: &str, params: Vec<Param>, receiver: MethodReceiver, body: Expr| MethodDef {
        name_span: Span::synthetic(),
        name: Symbol::from(name),
        receiver,
        visibility: if name == "initialize" { crate::dialect::MethodVisibility::Private } else { crate::dialect::MethodVisibility::Public },
        params,
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: name == "initialize",
        block_param: None,
    };
    let member_const = |name: &Symbol| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Const {
                path: owner
                    .0
                    .as_str()
                    .split("::")
                    .map(Symbol::from)
                    .chain(std::iter::once(name.clone()))
                    .collect(),
            },
        )
    };
    let ivar = |name: &str| Expr::new(Span::synthetic(), ExprNode::Ivar { name: Symbol::from(name) });
    let assign = |name: &str, value: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign { target: LValue::Ivar { name: Symbol::from(name) }, value },
        )
    };
    // `find { |member| member.serialize == value }` over the members.
    let lookup = || {
        let matches = call(
            Some(call(Some(local("member")), "serialize", vec![])),
            "==",
            vec![local("value")],
        );
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(call(Some(self_class()), "values", vec![])),
                method: Symbol::from("find"),
                args: vec![],
                block: Some(block_of("member", matches)),
                parenthesized: false,
            },
        )
    };
    let value_param = || vec![Param::positional(Symbol::from("value"))];

    let mut methods = vec![
        method(
            "initialize",
            vec![
                Param::positional(Symbol::from("serialized")),
                Param::positional(Symbol::from("const_name")),
            ],
            MethodReceiver::Instance,
            Expr::new(
                Span::synthetic(),
                ExprNode::Seq {
                    exprs: vec![
                        assign("serialized_val", local("serialized")),
                        assign("const_name", local("const_name")),
                    ],
                },
            ),
        ),
        method("serialize", vec![], MethodReceiver::Instance, ivar("serialized_val")),
        // sorbet's `inspect` is `#<Enum::Member>`, and its `to_s`
        // delegates to it rather than to the serialized value — a
        // difference that would otherwise show up wherever an enum is
        // interpolated into a string, with nothing at the call site to
        // say it changed.
        method(
            "inspect",
            vec![],
            MethodReceiver::Instance,
            call(
                Some(call(
                    Some(str_lit(&format!("#<{}::", owner.0.as_str()))),
                    "+",
                    vec![ivar("const_name")],
                )),
                "+",
                vec![str_lit(">")],
            ),
        ),
        method(
            "to_s",
            vec![],
            MethodReceiver::Instance,
            call(Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)), "inspect", vec![]),
        ),
        method(
            "values",
            vec![],
            MethodReceiver::Class,
            Expr::new(
                Span::synthetic(),
                ExprNode::Array {
                    elements: members.iter().map(|m| member_const(&m.name)).collect(),
                    style: crate::expr::ArrayStyle::default(),
                },
            ),
        ),
        method("try_deserialize", value_param(), MethodReceiver::Class, lookup()),
        method(
            "has_serialized?",
            value_param(),
            MethodReceiver::Class,
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(call(Some(self_class()), "values", vec![])),
                    method: Symbol::from("any?"),
                    args: vec![],
                    block: Some(block_of(
                        "member",
                        call(
                            Some(call(Some(local("member")), "serialize", vec![])),
                            "==",
                            vec![local("value")],
                        ),
                    )),
                    parenthesized: false,
                },
            ),
        ),
    ];
    // `from_serialized` raises where `try_deserialize` answers nil, and
    // `deserialize` is sorbet's alias for it.
    let found = Expr::new(
        Span::synthetic(),
        ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::Or,
            surface: crate::expr::BoolOpSurface::default(),
            left: call(Some(self_class()), "try_deserialize", vec![local("value")]),
            right: call(
                None,
                "raise",
                vec![call(
                    Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Const { path: vec![Symbol::from("KeyError")] },
                    )),
                    "new",
                    // The offending value is in sorbet's message, and a
                    // KeyError without it is the one thing you need at
                    // the point it is raised.
                    vec![call(
                        Some(str_lit(&format!("Enum {} key not found: ", owner.0.as_str()))),
                        "+",
                        vec![call(Some(local("value")), "inspect", vec![])],
                    )],
                )],
            ),
        },
    );
    methods.push(method(
        "from_serialized",
        value_param(),
        MethodReceiver::Class,
        found,
    ));
    methods.push(method(
        "deserialize",
        value_param(),
        MethodReceiver::Class,
        call(Some(self_class()), "from_serialized", vec![local("value")]),
    ));
    methods
}

/// A source method that overrides a synthesized one and calls `super`
/// (a `try_deserialize` that normalizes the value, then
/// `super(value)`): sorbet's method lives on `T::Enum`, an ancestor, so
/// `super` reaches it. The synthesized methods are flattened into the
/// class itself, where the source def would replace the synthesized one
/// and its `super` would find nothing; so the synthesized method takes
/// an obscure name (it stays public) and the override's `super` calls it
/// by that name. An override that takes keyword, rest or forwarding
/// parameters cannot have its bare `super` rewritten; the `Err` carries
/// that method's name.
fn route_super_to_synthesized(
    synthesized: &mut [MethodDef],
    methods: &mut [MethodDef],
) -> Result<(), String> {
    fn contains_super(expr: &Expr, bare_only: bool) -> bool {
        let mut found = matches!(&*expr.node, ExprNode::Super { args, .. } if !bare_only || args.is_none());
        expr.node.for_each_child(&mut |child| found |= contains_super(child, bare_only));
        found
    }
    fn rewrite(expr: &mut Expr, target: &Symbol, params: &[Param]) {
        if let ExprNode::Super { args, .. } = &mut *expr.node {
            // Bare `super` passes the method's own arguments on.
            let args = args.take().unwrap_or_else(|| params.iter().map(|p| local(p.name.as_str())).collect());
            *expr.node = ExprNode::Send {
                recv: Some(self_class()),
                method: target.clone(),
                args,
                block: None,
                parenthesized: true,
            };
        }
        expr.node.for_each_child_mut(&mut |child| rewrite(child, target, params));
    }
    for user in methods.iter_mut() {
        let Some(base) = synthesized.iter_mut().find(|s| s.name == user.name && s.receiver == user.receiver) else {
            continue;
        };
        if !contains_super(&user.body, false) {
            continue;
        }
        // Bare `super` forwards only plain positionals here; ingest has
        // flattened an optional keyword or keyword rest into a trailing
        // positional (`from_keyword`, `from_kwrest`).
        let plain = user.params.iter().all(|p| {
            !p.keyword && !p.rest && !p.forwarding && !p.from_keyword && !p.from_kwrest
        });
        if !plain && contains_super(&user.body, true) {
            return Err(user.name.as_str().to_string());
        }
        let target = Symbol::from(format!("__rh_sorbet_{}", base.name.as_str().trim_end_matches(['?', '!'])));
        base.name = target.clone();
        rewrite(&mut user.body, &target, &user.params);
    }
    Ok(())
}

/// `{ |name| body }` attached to a call.
fn block_of(param: &str, body: Expr) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Lambda { extra_params: Vec::new(),
            params: vec![Symbol::from(param)],
            rest_param: None,
            block_param: None,
            block_locals: Vec::new(),
            body,
            block_style: crate::expr::BlockStyle::Brace,
        },
    )
}


fn self_class() -> Expr {
    Expr::new(Span::synthetic(), ExprNode::SelfRef)
}

/// A `const` / `prop` call in the collected class-body calls, which
/// the struct lowering replaces with methods.
fn is_struct_declaration(call: &Expr) -> bool {
    matches!(
        &*call.node,
        ExprNode::Send { recv: None, method, .. }
            if matches!(method.as_str(), "const" | "prop")
    )
}

/// One `const` / `prop` in a `T::Struct` body.
struct SorbetStructMember {
    name: Symbol,
    /// `prop` is writable, `const` is not.
    writable: bool,
    /// The value an omitted keyword takes: `default:` verbatim, and a
    /// `factory: -> { … }`'s body, which Ruby evaluates per call just
    /// as sorbet evaluates the factory per instance.
    default: Option<Expr>,
    /// The type is `T.nilable(…)`: sorbet makes such a prop optional,
    /// and an omitted one is nil.
    nilable: bool,
}

/// `T::Struct` and its variants in superclass position. `T::Struct` is
/// a class GENERATOR, not an annotation: `const :name, String` is the
/// constructor and the reader, so the class is lowered into the plain
/// Ruby it stands for rather than dropped or carried.
fn is_sorbet_struct_parent(parent: &ClassId) -> bool {
    matches!(
        parent.0.as_str(),
        "T::Struct" | "T::ImmutableStruct" | "T::InexactStruct"
    )
}

/// The `const` / `prop` declarations in a class body, in source order —
/// which is the order the keyword constructor takes them in.
fn sorbet_struct_members(body: Option<ruby_prism::Node<'_>>, file: &str) -> Vec<SorbetStructMember> {
    let mut members = Vec::new();
    let Some(body) = body else { return members };
    for stmt in flatten_statements(body) {
        let Some(call) = stmt.as_call_node() else { continue };
        if call.receiver().is_some() {
            continue;
        }
        let method = call.name();
        let writable = match constant_id_str(&method) {
            "const" => false,
            "prop" => true,
            _ => continue,
        };
        let Some(arguments) = call.arguments() else { continue };
        let mut args = arguments.arguments().iter();
        let Some(name) = args.next().and_then(|n| {
            let symbol = n.as_symbol_node()?;
            Some(Symbol::from(
                String::from_utf8_lossy(symbol.unescaped()).as_ref(),
            ))
        }) else {
            continue;
        };
        // The type belongs to the analyzer, not to the emit:
        // `ingest::sorbet_sig` has already read it. Only whether it is
        // `T.nilable(…)` matters here, because that makes the keyword
        // optional.
        let nilable = args.next().is_some_and(|ty| {
            ty.as_call_node().is_some_and(|c| {
                c.name().as_slice() == b"nilable"
                    && c.receiver()
                        .and_then(|r| constant_path_of(&r))
                        .is_some_and(|path| path == vec!["T".to_string()])
            })
        });
        let mut default = None;
        for arg in args {
            let Some(hash) = arg.as_keyword_hash_node() else { continue };
            for element in hash.elements().iter() {
                let Some(assoc) = element.as_assoc_node() else { continue };
                let Some(key) = symbol_value(&assoc.key()) else { continue };
                match key.as_str() {
                    "default" => default = ingest_expr(&assoc.value(), file).ok(),
                    "factory" => {
                        // `factory: -> { expr }` — the body is the
                        // default, evaluated per call.
                        default = assoc
                            .value()
                            .as_lambda_node()
                            .and_then(|l| l.body())
                            .and_then(|b| b.as_statements_node())
                            .and_then(|b| b.body().iter().next())
                            .and_then(|e| ingest_expr(&e, file).ok());
                    }
                    _ => {}
                }
            }
        }
        members.push(SorbetStructMember { name, writable, default, nilable });
    }
    members
}

/// The plain Ruby a `T::Struct` stands for: a reader per member, a
/// writer per `prop`, and the keyword constructor sorbet generates.
///
/// Keyword rather than positional, because that is the constructor
/// sorbet builds and therefore the one every call site in the app
/// already passes.
fn synth_sorbet_struct_methods(
    owner: &ClassId,
    members: &[SorbetStructMember],
    comparable: bool,
    with_constructor: bool,
) -> Vec<MethodDef> {
    let mut methods = Vec::new();
    for member in members {
        methods.push(synth_attr_reader(owner, &member.name, MethodReceiver::Instance));
        if member.writable {
            methods.push(synth_attr_writer(owner, &member.name, MethodReceiver::Instance));
        }
    }
    let hash_prologue = if with_constructor { struct_hash_prologue(members) } else { None };
    let params: Vec<Param> = hash_prologue
        .iter()
        .map(|(param, _)| Param::with_default(Symbol::from(param.as_str()), Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil })))
        .chain(members.iter()
        .map(|m| {
            // A `T.nilable` prop with no default is optional and nil
            // when omitted, as sorbet's generated constructor has it.
            let default = m.default.clone().or_else(|| {
                m.nilable
                    .then(|| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }))
            });
            Param::keyword(m.name.clone(), default)
        }))
        .collect();
    let assigns: Vec<Expr> = hash_prologue
        .into_iter()
        .map(|(_, prologue)| prologue)
        .chain(members.iter().map(|m| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: m.name.clone() },
                    value: Expr::new(
                        Span::synthetic(),
                        ExprNode::Var { id: VarId(0), name: m.name.clone() },
                    ),
                },
            )
        }))
        .collect();
    // A base that STAYS brings its own constructor. `T::Struct` is
    // lowered away, so the class would have none — but a gem base
    // whose ancestry reaches `T::Props` is still there at runtime and
    // `T::Props::Constructor` generates one from the same
    // declarations. Synthesizing ours on top overrides it, and a gem
    // that checks its subclasses' signatures rejects the class for
    // introducing required keywords its base does not declare.
    if !with_constructor {
        return methods;
    }
    methods.push(MethodDef {
        name_span: Span::synthetic(),
        name: Symbol::from("initialize"),
        receiver: MethodReceiver::Instance,
        visibility: crate::dialect::MethodVisibility::Private,
        params,
        unsupported_formals: None,
        has_anonymous_block: false,
        body: Expr::new(Span::synthetic(), ExprNode::Seq { exprs: assigns }),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    });
    if comparable {
        methods.push(synth_struct_equality(owner, members));
    }
    methods
}

/// sorbet's `T::Struct#initialize(hash = {})` takes the props as one
/// positional Hash as well as keywords, and apps build one from a
/// config Hash (`RequiredAccess.new(access)`). The keyword
/// constructor rejects that as `given 1, expected 0`.
///
/// Where every prop is optional (nilable or defaulted) the constructor
/// also takes a leading optional Hash and each prop reads from it first;
/// a key that names no prop raises, as sorbet's does. A struct with a
/// required prop keeps keywords only: a Hash cannot be told apart from
/// missing keywords there without a `new` override, and a class that
/// declares `new` stops being typed as its own instance.
///
/// Known gap: a `factory:` default still runs when the Hash supplies its
/// prop (the keyword default is evaluated before the body), where sorbet
/// skips it. The value is discarded; only a factory's side effects show.
///
/// Returns the Hash parameter's name, `attributes_hash` unless a prop
/// already has it, and the prologue.
fn struct_hash_prologue(members: &[SorbetStructMember]) -> Option<(String, Expr)> {
    if members.is_empty() || !members.iter().all(|m| m.default.is_some() || m.nilable) {
        return None;
    }
    let mut param = String::from("attributes_hash");
    while members.iter().any(|m| m.name.as_str() == param) {
        param.push('_');
    }
    let declared: Vec<String> = members.iter().map(|m| format!(":{}", m.name.as_str())).collect();
    let mut source = format!(
        "unless {param}.nil?\n  {param} = {param}.to_h.transform_keys(&:to_sym)\n  \
         unknown = {param}.keys - [{}]\n  \
         raise ArgumentError, \"Unrecognized properties: #{{unknown.join(\", \")}}\" unless unknown.empty?\n",
        declared.join(", ")
    );
    for member in members {
        let name = member.name.as_str();
        source.push_str(&format!("  {name} = {param}.fetch(:{name}, {name})\n"));
    }
    source.push_str("end\n");
    let parsed = ruby_prism::parse(source.as_bytes());
    let node = parsed.node();
    let program = node.as_program_node()?;
    let stmt = program.statements().body().iter().next()?;
    Some((param, ingest_expr(&stmt, "(sorbet struct)").ok()?))
}

/// `include T::Struct::ActsAsComparable` gives a struct value equality.
/// Dropping the include without this would leave object identity in its
/// place — the same expression answering differently, silently.
fn synth_struct_equality(owner: &ClassId, members: &[SorbetStructMember]) -> MethodDef {
    let other = || Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from("other") });
    let self_class = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
            method: Symbol::from("class"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let mut condition = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(other()),
            method: Symbol::from("is_a?"),
            args: vec![self_class],
            block: None,
            parenthesized: true,
        },
    );
    for member in members {
        let mine = Expr::new(Span::synthetic(), ExprNode::Ivar { name: member.name.clone() });
        let theirs = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(other()),
                method: member.name.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let same = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(mine),
                method: Symbol::from("=="),
                args: vec![theirs],
                block: None,
                parenthesized: false,
            },
        );
        condition = Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::And,
                surface: crate::expr::BoolOpSurface::default(),
                left: condition,
                right: same,
            },
        );
    }
    MethodDef {
        name_span: Span::synthetic(),
        name: Symbol::from("=="),
        receiver: MethodReceiver::Instance,
        visibility: crate::dialect::MethodVisibility::Public,
        params: vec![Param::positional(Symbol::from("other"))],
        unsupported_formals: None,
        has_anonymous_block: false,
        body: condition,
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// Is `call`'s receiver `Struct`, or concurrent-ruby's `Concurrent::MutableStruct` given nothing but member names?
fn makes_a_struct(call: &ruby_prism::CallNode<'_>) -> bool {
    match call.receiver().and_then(|recv| constant_path_of(&recv)) {
        Some(path) if path == ["Struct"] => true,
        // Not with `keyword_init:`, which it takes for a member and refuses.
        // Nor with a member twice, or one its block defines: concurrent-ruby keeps the last reader, over the block's own.
        Some(path) if path == ["Concurrent", "MutableStruct"] => call.arguments().is_some_and(|args| {
            let mut members = crate::det::HashSet::default();
            args.arguments().iter().all(|arg| symbol_value(&arg).is_some_and(|name| members.insert(name)))
                && call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body()).is_none_or(|body| {
                    !flatten_statements(body).iter().any(|stmt| {
                        struct_block_literal_definer_loop(stmt)
                            || struct_block_def(stmt).is_some_and(|def| {
                                let name = constant_id_str(&def.name());
                                def.receiver().is_none() && members.contains(name.strip_suffix('=').unwrap_or(name.as_ref()))
                            })
                    })
                })
        }),
        _ => false,
    }
}

/// `Struct.new(:a, :b, :c)` in SUPERCLASS position → its member names.
/// `None` for anything else, including the keyword-init form
/// (`Struct.new(:a, keyword_init: true)`) and a `Struct.new(...) do …
/// end` carrying a body: both mean something this synthesis does not
/// supply, and answering as though they were the positional form would
/// build a class with the wrong constructor.
fn struct_superclass_members(node: &ruby_prism::Node<'_>) -> Option<(Vec<Symbol>, bool)> {
    let call = node.as_call_node()?;
    if call.name().as_slice() != b"new" || call.block().is_some() {
        return None;
    }
    if !makes_a_struct(&call) {
        return None;
    }
    let args = call.arguments()?;
    let mut members = Vec::new();
    let mut keyword_init = false;
    for arg in args.arguments().iter() {
        // A trailing `keyword_init: true` alone (rails-settings-cached's `Fields::Base`); any other keyword is a
        // constructor this synthesis does not supply, so it rejects.
        if let Some(hash) = arg.as_keyword_hash_node() {
            let pairs: Vec<_> = hash.elements().iter().collect();
            let [pair] = pairs.as_slice() else { return None };
            let pair = pair.as_assoc_node()?;
            if symbol_value(&pair.key()).as_deref() != Some("keyword_init") || pair.value().as_true_node().is_none() {
                return None;
            }
            keyword_init = true;
            continue;
        }
        if keyword_init {
            return None;
        }
        members.push(Symbol::from(symbol_value(&arg)?));
    }
    if members.is_empty() {
        return None;
    }
    Some((members, keyword_init))
}

/// `Data.define(:a, :b)` in SUPERCLASS position: the anonymous class it
/// makes, named `XData` beside the `X` it serves as [`struct_base_id`]
/// names a struct's. It is a class of its own, not `X` itself, so `super`
/// in a method of `X` that overrides a member reaches the reader. `None`
/// for a block or members that are not distinct literal Symbols, which
/// stay reported.
fn data_superclass(owner: &ClassId, node: &ruby_prism::Node<'_>, file: &str) -> Option<LibraryClass> {
    let call = node.as_call_node()?;
    if call.name().as_slice() != b"define" || call.block().is_some() || static_constant_path(&call.receiver()?)? != ["Data"] {
        return None;
    }
    let origin = crate::dialect::LibraryClassOrigin::DataDefine {
        members: data_members(&call)?,
        span: super::util::node_span(node, file),
        class_constant_start: None,
        superclass_of: Some(owner.0.clone()),
    };
    Some(struct_library_class(ClassId(Symbol::from(format!("{}Data", owner.0.as_str()))), Vec::new(), origin))
}

/// The name given to the anonymous struct that stood in superclass
/// position: a SIBLING of the class it serves, not a nested constant.
/// `Sound::Image` gets `Sound::ImageStruct` — nesting it would put a
/// constant called `Struct` inside the class and shadow ::Struct for
/// every body in it.
fn struct_base_id(owner: &ClassId) -> ClassId {
    ClassId(Symbol::from(format!("{}Struct", owner.0.as_str())))
}

/// The class an anonymous `Struct.new(:a, :b)` becomes: a reader and a
/// writer per member, and a positional constructor that assigns them in
/// declaration order — which is what makes the subclass's `super(a, b)`
/// resolve.
///
/// WHAT IT IS NOT. `Struct` also gives `to_a`, `==`, `each`, `members`,
/// `[]` and `deconstruct`. None is reached in the corpus, and each is a
/// separate decision (`==` in particular is VALUE equality, which is
/// the whole reason a Ruby author reaches for Struct at all). They are
/// left out rather than approximated, so a call to one is a
/// NoMethodError naming the method instead of a wrong answer.
///
/// Every parameter defaults to nil, matching Struct: `Point.new(1)`
/// leaves `y` nil rather than raising.
fn struct_base_class(owner: &ClassId, members: &[Symbol], keyword_init: bool) -> LibraryClass {
    struct_class(
        struct_base_id(owner),
        members,
        keyword_init,
        crate::dialect::LibraryClassOrigin::StructSuperclass {
            owner: owner.0.clone(),
            members: members.to_vec(),
            keyword_init,
        },
    )
}

/// The ivar and the parameter a member is held in: a predicate or bang member (`success?`) is not a name either can
/// take.
fn struct_slot(member: &Symbol) -> Symbol {
    let name = member.as_str();
    match (name.strip_suffix('?'), name.strip_suffix('!')) {
        (Some(stem), _) => Symbol::from(format!("__q_{stem}")),
        (_, Some(stem)) => Symbol::from(format!("__b_{stem}")),
        _ => member.clone(),
    }
}

/// A struct with a predicate or bang member (maybe's `Struct.new(:success?, :changes_made?, :error, keyword_init:
/// true)`), its methods written as Ruby and read back: Struct's reader of each member; its writer, which Ruby spells
/// `success?=` and only `send` can call, for the plain ones alone; and its constructor. A keyword one takes
/// `**attrs`, since `success?:` is no parameter's name, and refuses an unknown keyword as Struct does.
fn suffixed_struct_methods(base: &ClassId, members: &[Symbol], keyword_init: bool) -> Option<Vec<MethodDef>> {
    let mut src = String::new();
    for m in members {
        let slot = struct_slot(m);
        src.push_str(&format!("def {m}\n  @{slot}\nend\n"));
        if slot == *m {
            src.push_str(&format!("def {m}=(value)\n  @{slot} = value\nend\n"));
        }
    }
    if keyword_init {
        let keys = members.iter().map(|m| format!(":{m}")).collect::<Vec<_>>().join(", ");
        src.push_str("def initialize(**attrs)\n");
        // In the hash's order, a String key read as its Symbol: the later of `:success?` and `"success?"` wins, as in Struct.
        src.push_str("  given = {}\n  attrs.each { |k, v| given[k.is_a?(String) ? k.to_sym : k] = v }\n");
        src.push_str(&format!("  unknown = given.keys - [{keys}]\n"));
        src.push_str("  raise ArgumentError, \"unknown keywords: #{unknown.join(\", \")}\" unless unknown.empty?\n");
        for m in members {
            src.push_str(&format!("  @{} = given.fetch(:{m}, nil)\n", struct_slot(m)));
        }
        src.push_str("end\n");
    } else {
        let params = members.iter().map(|m| format!("{} = nil", struct_slot(m))).collect::<Vec<_>>().join(", ");
        src.push_str(&format!("def initialize({params})\n"));
        for m in members {
            let slot = struct_slot(m);
            src.push_str(&format!("  @{slot} = {slot}\n"));
        }
        src.push_str("end\n");
    }
    let file = "(roundhouse)/struct_members.rb";
    let result = super::prism::parse_silent(src.as_bytes());
    let root = result.node();
    let program = root.as_program_node()?;
    let mut methods = Vec::new();
    for stmt in program.statements().body().iter() {
        let def = stmt.as_def_node()?;
        let mut method = super::model::ingest_method(&def, file).ok()?;
        method.enclosing_class = Some(base.0.clone());
        if method.name.as_str() == "initialize" {
            method.visibility = crate::dialect::MethodVisibility::Private;
            method.mutates_self = true;
        }
        methods.push(method);
    }
    Some(methods)
}

fn struct_class(
    base: ClassId,
    members: &[Symbol],
    keyword_init: bool,
    origin: crate::dialect::LibraryClassOrigin,
) -> LibraryClass {
    if members.iter().any(|m| struct_slot(m) != *m)
        && let Some(methods) = suffixed_struct_methods(&base, members, keyword_init)
    {
        return struct_library_class(base, methods, origin);
    }
    let mut methods = Vec::new();
    for m in members {
        methods.push(synth_attr_reader(&base, m, MethodReceiver::Instance));
        methods.push(synth_attr_writer(&base, m, MethodReceiver::Instance));
    }
    let params: Vec<Param> = members
        .iter()
        .map(|m| {
            let nil = Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil });
            if keyword_init {
                Param::keyword(m.clone(), Some(nil))
            } else {
                Param::with_default(m.clone(), nil)
            }
        })
        .collect();
    let assigns: Vec<Expr> = members
        .iter()
        .map(|m| {
            Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: m.clone() },
                    value: Expr::new(
                        Span::synthetic(),
                        ExprNode::Var { id: VarId(0), name: m.clone() },
                    ),
                },
            )
        })
        .collect();
    methods.push(MethodDef {
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("initialize"),
        receiver: MethodReceiver::Instance,
        visibility: crate::dialect::MethodVisibility::Private,
        params,
        unsupported_formals: None,
        has_anonymous_block: false,
        body: Expr::new(Span::synthetic(), ExprNode::Seq { exprs: assigns }),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(base.0.clone()),
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    });
    struct_library_class(base, methods, origin)
}

fn struct_library_class(base: ClassId, methods: Vec<MethodDef>, origin: crate::dialect::LibraryClassOrigin) -> LibraryClass {
    LibraryClass {
        methods,
        origin: Some(origin),
        ..LibraryClass::new(base)
    }
}

/// `Result = Struct.new(:a, :b[, keyword_init: true]) do … end` written
/// directly in a class or module body, read as the class it defines.
struct StructConstant<'pr> {
    name: Symbol,
    members: Vec<Symbol>,
    keyword_init: bool,
    /// `keyword_init: false` written out.
    positional_written: bool,
    /// The block defines `initialize`, whose `super` reaches the generated one: the members then sit on a base class.
    own_initialize: bool,
    body: Option<ruby_prism::Node<'pr>>,
}

fn struct_constants<'pr>(body: &Option<ruby_prism::Node<'pr>>) -> Vec<StructConstant<'pr>> {
    let Some(statements) = body.as_ref().and_then(|b| b.as_statements_node()) else {
        return Vec::new();
    };
    let enclosing: Vec<ruby_prism::Node<'pr>> = statements.body().iter().collect();
    enclosing.iter().filter_map(|stmt| struct_constant(stmt, &enclosing)).collect()
}

/// One body statement `X = Struct.new(…)`, among the `enclosing` body's statements.
fn struct_constant<'pr>(stmt: &ruby_prism::Node<'pr>, enclosing: &[ruby_prism::Node<'_>]) -> Option<StructConstant<'pr>> {
    let write = stmt.as_constant_write_node()?;
    let spec = struct_constant_spec(&write.value(), enclosing)?;
    let name = constant_id_str(&write.name()).to_string();
    // Not when the body names a constant as the base would be (`PairStruct` beside `Pair`): the two would be one class.
    if spec.own_initialize && declares_constant(enclosing, &format!("{name}Struct")) {
        return None;
    }
    Some(StructConstant { name: Symbol::from(name), ..spec })
}

/// Whether `statements` declare the constant `name` directly: `X = …` in any form, `class X` or `module X`.
fn declares_constant(statements: &[ruby_prism::Node<'_>], name: &str) -> bool {
    let mut bindings = ConstantBindings { name, count: 0 };
    for stmt in statements {
        ruby_prism::Visit::visit(&mut bindings, stmt);
    }
    bindings.count > 0
        || statements.iter().any(|stmt| {
            let path = stmt
                .as_class_node()
                .and_then(|c| class_name_path(&c))
                .or_else(|| stmt.as_module_node().and_then(|m| module_name_path(&m)));
            path.is_some_and(|p| p.last().is_some_and(|last| last == name))
        })
}

/// `Struct.new(*KEYS)`: the Symbols `KEYS` holds, when the body the struct is
/// written in assigns it once, ahead of the struct, a literal Array of Symbols it does not change in place. Ruby's
/// lexical lookup finds that body's constant before any other, and `Struct.new` reads the list as it runs.
///
/// Only a frozen literal (`%i[a b].freeze`), so no other name bound to the
/// Array can change it in place, and only one the body binds nowhere else:
/// `KEYS += [:c]`, `KEYS ||= …` or a multiple assignment rebinds it.
fn splatted_members(name: &str, at: usize, enclosing: &[ruby_prism::Node<'_>]) -> Option<Vec<String>> {
    let frozen_literal_ahead = enclosing.iter().any(|stmt| {
        stmt.as_constant_write_node().is_some_and(|w| {
            constant_id_str(&w.name()) == name
                && w.value().as_call_node().is_some_and(|c| {
                    constant_id_str(&c.name()) == "freeze"
                        && c.arguments().is_none()
                        && c.block().is_none()
                        && c.receiver().is_some_and(|r| r.as_array_node().is_some())
                })
        }) && stmt.location().end_offset() <= at
    });
    if !frozen_literal_ahead {
        return None;
    }
    let mut bindings = ConstantBindings { name, count: 0 };
    for stmt in enclosing {
        ruby_prism::Visit::visit(&mut bindings, stmt);
    }
    if bindings.count != 1 {
        return None;
    }
    super::define_method_loop::ConstTable::of(&ClassId(Symbol::from("")), enclosing).symbols(name)
}

/// How many times a body binds the constant `name`, in any form: `X = …`,
/// `X += …`, `X ||= …`, `X &&= …`, a multiple assignment's `X, Y = …`, and a
/// path write whose last segment is `name` (`self::X = …`).
struct ConstantBindings<'n> {
    name: &'n str,
    count: usize,
}

impl ConstantBindings<'_> {
    fn binding(&mut self, node: &ruby_prism::Node<'_>) {
        let bare = node
            .as_constant_write_node()
            .map(|n| n.name())
            .or_else(|| node.as_constant_or_write_node().map(|n| n.name()))
            .or_else(|| node.as_constant_and_write_node().map(|n| n.name()))
            .or_else(|| node.as_constant_operator_write_node().map(|n| n.name()))
            .or_else(|| node.as_constant_target_node().map(|n| n.name()));
        let path = node
            .as_constant_path_write_node()
            .map(|n| n.target())
            .or_else(|| node.as_constant_path_or_write_node().map(|n| n.target()))
            .or_else(|| node.as_constant_path_and_write_node().map(|n| n.target()))
            .or_else(|| node.as_constant_path_operator_write_node().map(|n| n.target()))
            .and_then(|t| t.name())
            .or_else(|| node.as_constant_path_target_node().and_then(|t| t.name()));
        if bare.or(path).is_some_and(|n| constant_id_str(&n) == self.name) {
            self.count += 1;
        }
    }
}

impl<'pr> ruby_prism::Visit<'pr> for ConstantBindings<'_> {
    fn visit_branch_node_enter(&mut self, node: ruby_prism::Node<'pr>) {
        self.binding(&node);
    }
    fn visit_leaf_node_enter(&mut self, node: ruby_prism::Node<'pr>) {
        self.binding(&node);
    }
}

/// Whether `def`, an `initialize`, passes keywords to `super`: `super(k: v)`,
/// `super(**opts)` or `super(...)`, or a bare `super` (which forwards every
/// parameter) when the method takes keywords, `**` or `...`.
fn initialize_passes_keywords_to_super(def: &ruby_prism::DefNode<'_>) -> bool {
    if def.receiver().is_some() || constant_id_str(&def.name()) != "initialize" {
        return false;
    }
    let takes_keywords = def.parameters().is_some_and(|p| p.keywords().iter().next().is_some() || p.keyword_rest().is_some());
    struct Supers {
        takes_keywords: bool,
        found: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Supers {
        fn visit_super_node(&mut self, node: &ruby_prism::SuperNode<'pr>) {
            self.found |= node.arguments().is_some_and(|a| {
                a.arguments().iter().any(|arg| arg.as_keyword_hash_node().is_some() || arg.as_forwarding_arguments_node().is_some())
            });
            ruby_prism::visit_super_node(self, node);
        }
        fn visit_forwarding_super_node(&mut self, node: &ruby_prism::ForwardingSuperNode<'pr>) {
            self.found |= self.takes_keywords;
            ruby_prism::visit_forwarding_super_node(self, node);
        }
        // A nested `def`'s `super` is that method's.
        fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {}
    }
    let mut supers = Supers { takes_keywords, found: false };
    if let Some(body) = def.body() {
        ruby_prism::Visit::visit(&mut supers, &body);
    }
    supers.found
}

/// Whether `body` reads or writes one of `names` as an instance variable (`@a`, `@a = …`, `@a ||= …`).
fn reaches_ivar(body: &ruby_prism::Node<'_>, names: &[Symbol]) -> bool {
    struct Ivars<'a> {
        names: &'a [Symbol],
        found: bool,
    }
    impl Ivars<'_> {
        fn check(&mut self, node: &ruby_prism::Node<'_>) {
            let name = node
                .as_instance_variable_read_node()
                .map(|n| n.name())
                .or_else(|| node.as_instance_variable_write_node().map(|n| n.name()))
                .or_else(|| node.as_instance_variable_operator_write_node().map(|n| n.name()))
                .or_else(|| node.as_instance_variable_or_write_node().map(|n| n.name()))
                .or_else(|| node.as_instance_variable_and_write_node().map(|n| n.name()))
                .or_else(|| node.as_instance_variable_target_node().map(|n| n.name()));
            if let Some(name) = name {
                let name = constant_id_str(&name);
                let bare = name.trim_start_matches('@');
                self.found |= self.names.iter().any(|n| n.as_str() == bare);
            }
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Ivars<'_> {
        fn visit_branch_node_enter(&mut self, node: ruby_prism::Node<'pr>) {
            self.check(&node);
        }
        fn visit_leaf_node_enter(&mut self, node: ruby_prism::Node<'pr>) {
            self.check(&node);
        }
    }
    let mut ivars = Ivars { names, found: false };
    ruby_prism::Visit::visit(&mut ivars, body);
    ivars.found
}

/// `X = Struct.new(…) [do … end]`, the struct this ingest reads as a class; `enclosing` is the statements of the body
/// it is written in, which a `*KEYS` member list reads.
fn struct_constant_spec<'pr>(value: &ruby_prism::Node<'pr>, enclosing: &[ruby_prism::Node<'_>]) -> Option<StructConstant<'pr>> {
    let call = value.as_call_node()?;
    if call.name().as_slice() != b"new" || !makes_a_struct(&call) {
        return None;
    }
    let mut written: Vec<String> = Vec::new();
    let mut splatted = false;
    let mut keyword_init = false;
    let mut positional_written = false;
    for arg in call.arguments()?.arguments().iter() {
        if let Some(options) = arg.as_keyword_hash_node() {
            let elements: Vec<_> = options.elements().iter().collect();
            let [pair] = elements.as_slice() else { return None };
            let pair = pair.as_assoc_node()?;
            // `keyword_init: false` is the positional form, written out.
            if symbol_value(&pair.key()).as_deref() != Some("keyword_init")
                || (pair.value().as_true_node().is_none() && pair.value().as_false_node().is_none())
            {
                return None;
            }
            keyword_init = pair.value().as_true_node().is_some();
            positional_written = !keyword_init;
            continue;
        }
        if let Some(splat) = arg.as_splat_node() {
            let read = splat.expression()?.as_constant_read_node()?;
            written.extend(splatted_members(&constant_id_str(&read.name()), value.location().start_offset(), enclosing)?);
            splatted = true;
            continue;
        }
        written.push(symbol_value(&arg)?);
    }
    let mut members = Vec::new();
    for member in written {
        // A trailing `?` / `!` is held under another name (`struct_slot`); any other character is no method's name.
        let stem = member.strip_suffix(['?', '!']).unwrap_or(&member);
        if !stem.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            || !stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            || crate::ruby_core::is_keyword(stem)
        {
            return None;
        }
        members.push(Symbol::from(member));
    }
    // Not one whose held name is another member's (`:success?` beside `:__q_success`), or one its block names (an
    // `attr_accessor :__q_success` there): the two would share a slot.
    let block_text = call.block().map(|b| String::from_utf8_lossy(b.location().as_slice()).into_owned()).unwrap_or_default();
    if members.iter().any(|m| { let slot = struct_slot(m); slot != *m && (members.contains(&slot) || block_text.contains(slot.as_str())) }) {
        return None;
    }
    // The positional form too: since Ruby 3.2 it also takes keywords, which
    // the positional constructor would bind to its first member, so analysis
    // refuses a keyword `new` on it (`positional_struct`), as for a
    // `Struct.new(...)` superclass.
    if members.is_empty() {
        return None;
    }
    let mut own_initialize = false;
    let body = match call.block() {
        None => None,
        Some(block) => {
            let block = block.as_block_node()?;
            if block.parameters().is_some() {
                return None;
            }
            let body = block.body();
            // Not a general block body: the class body's own declarations, which run nothing of the app's at definition time.
            if let Some(statements) = body.as_ref().and_then(|b| b.as_statements_node()) {
                if !statements.body().iter().all(|stmt| struct_block_declaration(&stmt)) {
                    return None;
                }
                // Not over a member: Ruby's block `attr_accessor :a` replaces the member's reader with one of `@a`, which this class cannot tell from the member.
                if statements.body().iter().any(|stmt| {
                    stmt.as_call_node().is_some_and(|call| {
                        matches!(constant_id_str(&call.name()).as_ref(), "attr_reader" | "attr_writer" | "attr_accessor" | "delegate")
                            && call.arguments().is_some_and(|a| a.arguments().iter().any(|arg| symbol_value(&arg).is_some_and(|n| members.iter().any(|m| m.as_str() == n))))
                    })
                }) {
                    return None;
                }
                // An `initialize` of its own: in Ruby the generated one is the
                // anonymous Struct parent's, which its `super` reaches. In one
                // class that `super` would miss, so the members go on a base
                // class of their own (`struct_constant_shell`), as for a
                // `class X < Struct.new(…)`.
                own_initialize = statements.body().iter().any(|stmt| {
                    struct_block_def(&stmt).is_some_and(|def| def.receiver().is_none() && constant_id_str(&def.name()) == "initialize")
                });
                // Not one whose block also reaches `@a` for a member `a`: a Struct
                // member is no instance variable in Ruby, and the generated class
                // holds it in one, so the two would share storage. Checked for
                // the shapes read here and nowhere before, a splatted member
                // list and a block's own `initialize`.
                let slots: Vec<Symbol> = members.iter().map(struct_slot).collect();
                if (own_initialize || splatted) && body.as_ref().is_some_and(|b| reaches_ivar(b, &slots)) {
                    return None;
                }
                // Nor one whose `initialize` passes keywords to `super` when
                // `keyword_init:` is omitted: Ruby 3.2 binds them to members by
                // name, where the base's positional constructor would take them
                // as one Hash. Written `false`, Ruby passes that Hash too.
                if own_initialize
                    && !keyword_init
                    && !positional_written
                    && statements.body().iter().any(|stmt| struct_block_def(&stmt).is_some_and(|def| initialize_passes_keywords_to_super(&def)))
                {
                    return None;
                }
            } else if body.is_some() {
                return None;
            }
            body
        }
    };
    Some(StructConstant { name: Symbol::from(""), members, keyword_init, positional_written, own_initialize, body })
}

/// The method `stmt` defines: `def m`, or one a visibility word wraps (`private def m`).
fn struct_block_def<'pr>(stmt: &ruby_prism::Node<'pr>) -> Option<ruby_prism::DefNode<'pr>> {
    if let Some(def) = stmt.as_def_node() {
        return Some(def);
    }
    let call = stmt.as_call_node()?;
    if call.receiver().is_some() || !matches!(constant_id_str(&call.name()).as_ref(), "private" | "public" | "protected") {
        return None;
    }
    call.arguments()?.arguments().iter().find_map(|arg| arg.as_def_node())
}

fn struct_block_declaration(stmt: &ruby_prism::Node<'_>) -> bool {
    if stmt.as_def_node().is_some() {
        return true;
    }
    if let Some(sc) = stmt.as_singleton_class_node() {
        return sc.expression().as_self_node().is_some()
            && sc.body().is_none_or(|b| flatten_statements(b).iter().all(|s| s.as_def_node().is_some() || struct_block_marker(s)));
    }
    struct_block_marker(stmt)
        || struct_block_literal_definer_loop(stmt)
        // Another `Y = Struct.new(…)`: the block keeps its lexical scope, so Y is the enclosing scope's constant.
        || struct_constant(stmt, &[]).is_some()
        || stmt.as_call_node().is_some_and(|call| {
            call.receiver().is_none()
                && call.block().is_none()
                && matches!(
                    constant_id_str(&call.name()).as_ref(),
                    "delegate" | "attr_reader" | "attr_writer" | "attr_accessor" | "include"
                )
        })
}

/// `%w[pinned closed].each do |status| define_method("#{status}?") { … } end` (discourse's TopicStatusUpdater::Status):
/// a loop over a literal list whose body only defines methods, which runs nothing of the app's as the class is made.
fn struct_block_literal_definer_loop(stmt: &ruby_prism::Node<'_>) -> bool {
    let Some(call) = stmt.as_call_node() else { return false };
    if constant_id_str(&call.name()) != "each" || call.arguments().is_some() {
        return false;
    }
    let literal = call.receiver().and_then(|r| r.as_array_node()).is_some_and(|a| {
        a.elements().iter().all(|e| e.as_string_node().is_some() || e.as_symbol_node().is_some())
    });
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else { return false };
    literal
        && block.body().is_some_and(|body| {
            flatten_statements(body).iter().all(|s| {
                s.as_call_node().is_some_and(|c| {
                    c.receiver().is_none() && c.block().is_some() && matches!(constant_id_str(&c.name()).as_ref(), "define_method")
                })
            })
        })
}

fn struct_block_marker(stmt: &ruby_prism::Node<'_>) -> bool {
    stmt.as_call_node().is_some_and(|call| {
        call.receiver().is_none()
            && call.block().is_none()
            && matches!(constant_id_str(&call.name()).as_ref(), "public" | "protected" | "private" | "private_class_method" | "public_class_method")
    })
}

/// `X = Struct.new(…) do … end` whose block this ingest reads as the class's body: the walk of the enclosing body leaves it to that class.
/// `statement` is the `X = Struct.new(…)` itself and `enclosing` the statements of the body it is written in.
pub(super) fn struct_constant_block(statement: &ruby_prism::Node<'_>, enclosing: &[ruby_prism::Node<'_>]) -> bool {
    statement.as_constant_write_node().is_some_and(|w| w.value().as_call_node().is_some_and(|c| c.block().is_some()))
        && struct_constant(statement, enclosing).is_some_and(|s| s.body.is_some())
}

/// The classes `owner`'s body defines through `X = Struct.new(…)`, with
/// the constant names they replace.
fn struct_constant_classes(
    owner: &ClassId,
    body: &Option<ruby_prism::Node<'_>>,
    file: &str,
) -> IngestResult<Vec<(Symbol, LibraryClass)>> {
    let mut out = Vec::new();
    for spec in struct_constants(body) {
        let name = spec.name.clone();
        // A block's `Y = Struct.new(…)` is `owner`'s constant too: the block keeps the class body's lexical scope.
        let nested = struct_constant_classes(owner, &spec.body, file)?;
        // A base ahead of the class it serves (`struct_constant_shell`).
        out.extend(struct_constant_class(owner, spec, file)?.into_iter().map(|class| (name.clone(), class)));
        out.extend(nested);
    }
    Ok(out)
}

/// The class a `X = Struct.new(…)` named `id` defines, without its block's
/// methods, and the base its members sit on when the block defines its own
/// `initialize`. Ruby's class is a subclass of an anonymous Struct class
/// that holds the members and the generated constructor, which the
/// block's `initialize` reaches through `super`; the base stands for that
/// class, named as a `class X < Struct.new(…)` superclass's is
/// (`struct_base_id`). The class then has no origin of its own: like that
/// subclass, its `initialize` decides what `new` takes.
fn struct_constant_shell(id: &ClassId, spec: &StructConstant<'_>) -> (Option<LibraryClass>, LibraryClass) {
    let origin = crate::dialect::LibraryClassOrigin::StructConstant {
        members: spec.members.clone(),
        keyword_init: spec.keyword_init,
        positional_written: spec.positional_written,
    };
    if !spec.own_initialize {
        return (None, struct_class(id.clone(), &spec.members, spec.keyword_init, origin));
    }
    // The readers and writers stay on the class, as Ruby defines them there,
    // ahead of a module the block includes; only the generated `initialize`,
    // which Ruby's `super` finds on `Struct`, goes on the base.
    let mut class = struct_class(id.clone(), &spec.members, spec.keyword_init, origin);
    let base_id = struct_base_id(id);
    let mut constructor: Vec<MethodDef> = Vec::new();
    class.methods.retain(|m| {
        let generated = m.name.as_str() == "initialize" && m.receiver == MethodReceiver::Instance;
        if generated {
            let mut m = m.clone();
            m.enclosing_class = Some(base_id.0.clone());
            constructor.push(m);
        }
        !generated
    });
    let base = struct_library_class(
        base_id,
        constructor,
        crate::dialect::LibraryClassOrigin::StructSuperclass {
            owner: id.0.clone(),
            members: spec.members.clone(),
            keyword_init: spec.keyword_init,
        },
    );
    class.origin = None;
    class.parent = Some(base.name.clone());
    (Some(base), class)
}

/// The class `owner`'s body defines through one `X = Struct.new(…)`, after
/// the base it needs (`struct_constant_shell`).
fn struct_constant_class(owner: &ClassId, spec: StructConstant<'_>, file: &str) -> IngestResult<Vec<LibraryClass>> {
    let id = ClassId(Symbol::from(format!("{}::{}", owner.0.as_str(), spec.name.as_str())));
    let (base, mut class) = struct_constant_shell(&id, &spec);
    if spec.body.is_some() {
        let body = walk_decl_body(spec.body, &id, file, DeclBodyMode::Instance)?;
        class.methods.extend(body.methods);
        crate::dialect::include_statements::extended(
            &mut class.include_statements,
            &class.include_spans,
            class.includes.len(),
            body.include_statements,
            &body.include_spans,
            body.includes.len(),
        );
        class.includes.extend(body.includes);
        class.include_spans.extend(body.include_spans);
        class.constants.extend(body.constants);
        class.ran = body.ran;
        class.ran.take_calls(body.unknown_calls);
    }
    Ok(base.into_iter().chain([class]).collect())
}

/// Records which segments of a compact declaration's own name the source never opened (`Jquery` and `Rails` in
/// `module Jquery::Rails`, whose body is lexically inside `Jquery::Rails` alone). The Ruby emit nests every segment, and
/// uses this to keep a bare `Rails.env` reading the top-level `Rails`. A namespace the source opened itself
/// (`module Jquery; module Rails`) is not recorded.
fn record_unopened_name_segments(lc: &mut LibraryClass, scope: &[String], path: &[String], nesting: &[String]) {
    let full: Vec<&str> = scope.iter().chain(path).map(String::as_str).collect();
    let mut opened: Vec<String> = nesting.to_vec();
    opened.push(full.join("::"));
    lc.unopened_name_segments = (1..full.len())
        .filter(|&i| !opened.contains(&full[..i].join("::")))
        // A name an opened scope owns is not the top-level one. In `module X; module Y::Y`, the bare `Y` of a
        // method is `X::Y`, found through `X` (which the declaration's own path goes through, so it exists),
        // not `::Y`: rooting it would be as wrong as the nest's `X::Y::Y`. It is left unrecorded, and rooted
        // only where nothing the source opened owns the name.
        .filter(|&i| {
            !nesting.iter().any(|open| {
                let owned = format!("{open}::{}", full[i]);
                (1..=full.len()).any(|j| full[..j].join("::") == owned)
            })
        })
        .map(|i| Symbol::from(full[i]))
        .collect();
}

/// Same as `library_class_from_node` but for module-as-namespace
/// declarations — modules whose body has at least one direct `def`,
/// surfaced via `find_all_modules`. Lowered to a `LibraryClass` with
/// `is_module: true` and `parent: None`. The `is_module` flag is
/// load-bearing: callers using `include` on the result need it to be
/// emitted as `module`, not `class`, or Ruby will raise TypeError.
pub(super) fn library_class_from_module_node_with_scope(
    module: &ruby_prism::ModuleNode<'_>,
    scope: &[String],
    file: &str,
) -> IngestResult<LibraryClass> {
    let name_path = module_name_path(module).ok_or_else(|| IngestError::Unsupported {
        file: file.into(),
        message: "library module name must be a simple constant or path".into(),
    })?;
    let mut full_path: Vec<String> = scope.to_vec();
    full_path.extend(name_path);
    let owner = ClassId(Symbol::from(full_path.join("::")));

    let visibility = Visibility::resolve_library(module.body().as_ref(), file, Some(&owner), None)?;
    let DeclBody {
        includes,
        include_spans, include_statements, mut ran,
        methods,
        constants,
        mut unknown_calls,
        class_body_calls: _,
        class_attributes: _, noted: _, conditional_definitions,
    } = walk_decl_body_with_visibility(module.body(), &owner, file, DeclBodyMode::Instance, &visibility)?;
    take_class_ivar_initializers(&mut unknown_calls).into_iter().for_each(|write| ran.take(write));
    let mut methods = methods;
    drop_followed_autoload_registrations(module, &mut methods);
    ran.take_calls(unknown_calls);
    Ok(LibraryClass {
        is_module: true,
        includes,
        include_spans, include_statements, ran,
        methods,
        constants,
        conditional_definitions,
        ..LibraryClass::new(owner)
    })
}

/// A module body that registers its files through its own class method, as the mail gem does:
///
/// ```ruby
/// def self.register_autoload(name, path)
///   @autoloads[name] = path
///   autoload(name, path)
/// end
/// register_autoload :Envelope, "mail/envelope"
/// ```
///
/// When the helper is one source-gem ingest follows (`source_gems::autoload_helpers`: a `def self.x(name, path)` that
/// registers its two parameters and changes neither), and every call of it in the module body is a statement of that
/// body passing a Symbol and a String, ingest follows each call as it follows a literal `autoload`, and the file is
/// loaded as the gem's other files are. The helper then drops its `autoload(name, path)` statement, as a literal
/// `autoload` in a module body is not written either, and keeps the rest of its body (a body that is only the
/// registration becomes `nil`, what `autoload` answers). Any other call of it (with a
/// built path, with a receiver, inside an assignment or a method) keeps the `autoload`.
fn drop_followed_autoload_registrations(module: &ruby_prism::ModuleNode<'_>, methods: &mut [MethodDef]) {
    let statements: Vec<Node<'_>> =
        module.body().and_then(|b| b.as_statements_node()).map(|s| s.body().iter().collect()).unwrap_or_default();
    let helpers: Vec<Vec<u8>> = statements
        .iter()
        .filter(|s| s.as_def_node().is_some())
        .flat_map(|s| super::source_gems::autoload_helpers(s))
        .collect();
    for helper in helpers {
        struct Calls<'a>(&'a [u8], usize);
        impl<'pr> ruby_prism::Visit<'pr> for Calls<'_> {
            fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
                if node.name().as_slice() == self.0 {
                    self.1 += 1;
                }
                ruby_prism::visit_call_node(self, node);
            }
        }
        let mut calls = Calls(&helper, 0);
        if let Some(body) = module.body() {
            ruby_prism::Visit::visit(&mut calls, &body);
        }
        // Defined once in the body (a `def` in `class << self` included): with a second definition, Ruby runs
        // the later one, which need not be the one the rule accepted.
        struct Defs<'a>(&'a [u8], usize);
        impl<'pr> ruby_prism::Visit<'pr> for Defs<'_> {
            fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
                if node.name().as_slice() == self.0 {
                    self.1 += 1;
                }
                ruby_prism::visit_def_node(self, node);
            }
        }
        let mut defs = Defs(&helper, 0);
        if let Some(body) = module.body() {
            ruby_prism::Visit::visit(&mut defs, &body);
        }
        if defs.1 != 1 {
            continue;
        }
        let literal = statements
            .iter()
            .filter_map(|s| s.as_call_node())
            .filter(|c| {
                let args: Vec<_> = c.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                c.name().as_slice() == helper.as_slice()
                    && c.receiver().is_none()
                    && c.block().is_none()
                    && matches!(args.as_slice(), [name, path] if name.as_symbol_node().is_some() && path.as_string_node().is_some())
            })
            .count();
        if literal == 0 || literal != calls.1 {
            continue;
        }
        for method in methods.iter_mut() {
            if method.receiver != MethodReceiver::Class || method.name.as_str().as_bytes() != helper.as_slice() {
                continue;
            }
            let [a, b] = method.params.as_slice() else { continue };
            let is_registration = |s: &Expr| {
                matches!(&*s.node, ExprNode::Send { recv, method: m, args, block: None, .. }
                    if m.as_str() == "autoload"
                        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                        && matches!(args.as_slice(), [x, y]
                            if matches!(&*x.node, ExprNode::Var { name, .. } if *name == a.name)
                                && matches!(&*y.node, ExprNode::Var { name, .. } if *name == b.name)))
            };
            // A body that is only the registration ingests as that one call: the helper then answers `nil`, as
            // `autoload` does.
            if is_registration(&method.body) {
                method.body = Expr::new(method.body.span, ExprNode::Lit { value: Literal::Nil });
                continue;
            }
            let ExprNode::Seq { exprs: statements } = &mut *method.body.node else { continue };
            if statements.iter().filter(|s| is_registration(s)).count() == 1 {
                statements.retain(|s| !is_registration(s));
            }
        }
    }
}

fn take_class_ivar_initializers(calls: &mut Vec<Expr>) -> Vec<Expr> {
    calls.extract_if(.., |expr| matches!(&*expr.node,
        ExprNode::Assign { target: LValue::Ivar { .. }, .. }
        | ExprNode::OpAssign { target: LValue::Ivar { .. }, .. }
    )).collect()
}

/// Walk a class or module body, collecting `include` directives and
/// method definitions (with `attr_*` lowered to synthesized methods).
/// Receiverless calls the walk doesn't recognize (`rule(:x) { … }`,
/// `alias_method`, …) are captured into `LibraryClass::calls` rather than
/// dropped — see `LibraryClass::ran`. Nested class/module
/// declarations are still dropped; those surface separately via the
/// plural ingest entry points.
///
/// The declaration context determines which receivers/accessors are
/// synthesized and whether include-like calls affect the class side.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DeclBodyMode {
    Instance,
    ClassMethods,
    /// `class << self`. `included_hook` is set only for a module's own
    /// singleton, where `def included(base)` is the same `Module#included`
    /// hook as `def self.included(base)`; `has_class_methods` says whether
    /// that module body also declares `module ClassMethods`, which the
    /// singleton body itself cannot see.
    SingletonClass { included_hook: bool, has_class_methods: bool },
}

impl DeclBodyMode {
    fn is_class_side(self) -> bool {
        !matches!(self, Self::Instance)
    }
}
#[derive(Default)]
pub(super) struct DeclBody {
    pub(super) includes: Vec<ClassId>,
    /// Parallel to `includes`: the span of each `include` call, so an
    /// unresolved one can be pointed at.
    pub(super) include_spans: Vec<Span>,
    /// `LibraryClass::include_statements`, for the same includes.
    pub(super) include_statements: Vec<u32>,
    /// `LibraryClass::ran`, as the walk goes ([`DeclBody::note`]).
    pub(super) ran: crate::class_body::ClassBody,
    /// How much of each other list `ran` has.
    pub(super) noted: [usize; 4],
    pub(super) methods: Vec<MethodDef>,
    pub(super) constants: Vec<(Symbol, Expr)>,
    pub(super) unknown_calls: Vec<Expr>,
    /// Calls rewritten out of `class << self` (`include M` -> `extend M`) that
    /// belong on the enclosing class body rather than inside `class << self`.
    pub(super) class_body_calls: Vec<Expr>,
    /// `mattr_*` / `cattr_*` attribute names declared in this body —
    /// used when folding ClassMethods seeds onto the enclosing module.
    pub(super) class_attributes: HashSet<Symbol>,
    /// The load-time conditionals whose branches define `methods`.
    pub(super) conditional_definitions: Vec<crate::dialect::ConditionalDefinitions>,
}

impl DeclBody {
    /// Adds what the walk has taken since the last note to `ran`.
    fn note(&mut self) {
        let [constants, calls, methods, includes] = self.noted;
        let spans = self.constants.iter().skip(constants).map(|(_, value)| value.span)
            .chain(self.unknown_calls.iter().skip(calls).map(|e| e.span))
            .chain(self.methods.iter().skip(methods).map(|m| m.name_span))
            .chain(self.include_spans.iter().skip(includes).copied());
        self.ran.extend(spans.filter(|s| !s.is_synthetic()).map(crate::class_body::BodyStatement::own));
        self.settle();
    }

    /// A write to a class variable, after what the walk has taken.
    fn variable(&mut self, write: Expr) {
        self.note();
        let at = write.span.start;
        self.ran.push(crate::class_body::BodyStatement { item: crate::class_body::BodyItem::Variable(write), at });
    }

    /// The same for what was put anywhere in the lists, not at their ends:
    /// each where it is written.
    fn note_late(&mut self) {
        let mut walked = std::mem::take(&mut self.ran);
        let known: HashSet<Span> = walked.statements().iter().map(|s| s.span()).collect();
        self.noted = [0; 4];
        self.note();
        let late = std::mem::take(&mut self.ran).into_statements();
        walked.insert(late.into_iter().filter(|s| !known.contains(&s.span())));
        self.ran = walked;
    }

    fn settle(&mut self) {
        self.noted = [self.constants.len(), self.unknown_calls.len(), self.methods.len(), self.include_spans.len()];
    }

    fn extend(&mut self, other: Self) {
        self.note();
        self.ran.extend(other.ran.into_statements());
        crate::dialect::include_statements::extended(
            &mut self.include_statements,
            &self.include_spans,
            self.includes.len(),
            other.include_statements,
            &other.include_spans,
            other.includes.len(),
        );
        self.includes.extend(other.includes);
        self.include_spans.extend(other.include_spans);
        self.methods.extend(other.methods);
        self.constants.extend(other.constants);
        self.unknown_calls.extend(other.unknown_calls);
        self.class_body_calls.extend(other.class_body_calls);
        self.class_attributes.extend(other.class_attributes);
        self.conditional_definitions.extend(other.conditional_definitions);
        self.settle();
    }

    fn finalize_classvars(
        &mut self,
        class_attributes: &HashSet<Symbol>,
        class_attr_defaults: &IndexMap<Symbol, Expr>,
        file: &str,
    ) -> IngestResult<()> {
        // Mixing an explicit `default:` / block with a source-spanned @@
        // initializer would drop or reorder the default — refuse.
        // Synthetic seeds alone are fine.
        if !class_attr_defaults.is_empty()
            && self.ran.variables()
                .any(|expr| !expr.span.is_synthetic())
        {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: "cattr/mattr defaults require source-order initialization".into(),
            });
        }
        // Rails mattr/cattr uses @@ shared across the hierarchy. Seed
        // `@@attr = <default>` when modeled, else `@@attr = nil` (matches
        // `class_variable_set` in Module#mattr_reader).
        let mut attrs: Vec<&Symbol> = class_attributes.iter().collect();
        attrs.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        for attr in attrs {
            let cvar = mattr_cvar_name(attr);
            let already = self.ran.variables().any(|expr| {
                matches!(
                    &*expr.node,
                    ExprNode::Assign {
                        target: LValue::Var { name, .. },
                        ..
                    } if name == &cvar
                )
            });
            if !already {
                // Rails `mattr_reader`: non-nil defaults always set; nil
                // (including absent default) only when not already defined —
                // so a subclass redeclaration does not wipe the parent.
                let seed = class_attr_defaults
                    .get(attr)
                    .cloned()
                    .filter(|value| {
                        !matches!(&*value.node, ExprNode::Lit { value: Literal::Nil })
                    })
                    .map(|value| mattr_seed(attr, value))
                    .unwrap_or_else(|| mattr_nil_seed(attr));
                self.ran.take(seed);
            }
        }
        // Source-spanned @@ initializers still need a body with no other
        // class-body buckets (ordering). Synthetic mattr seeds are
        // order-insensitive relative to includes/constants.
        let has_source_ordered_init = self.ran.variables()
            .any(|expr| !expr.span.is_synthetic());
        // Not where no `@@` initializer is written: there a writer call runs in place as a body statement already.
        if has_source_ordered_init {
            let methods = &self.methods;
            let writes: Vec<Expr> = self.unknown_calls.extract_if(.., |call| runs_own_writer(call, methods)).collect();
            for write in writes {
                self.ran.take(write);
            }
        }
        // Constants and `@@` initializers whose values are all literals
        // cannot observe one another, so emitting them in a different order
        // than the source wrote them changes nothing (lobsters' `Twitter`:
        // `@@CONSUMER_KEY = nil` beside `MAX_TWEET_LEN = 280`).
        // Not only literals: a value that reads no class variable, ivar, local or implicit-self method sees the same constants in the emitted order, which keeps the source's (tzinfo's `@@search_path = DEFAULT_SEARCH_PATH.dup`).
        let order_independent = self.constants.iter().all(|(_, value)| is_order_safe_value(value))
            && self.ran.variables().all(|expr| match &*expr.node {
                ExprNode::Assign { value, .. } => is_order_safe_value(value),
                _ => is_cvar_mutation(expr),
            });
        let literal_inits = self.ran.variables().all(|expr| match &*expr.node {
            ExprNode::Assign { value, .. } => is_literal_value(value),
            _ => false,
        });
        // Not `include`: an ancestor's `@@x` is shared with this body's. An extended module's methods read their own (rolify's `extend Configure` beside `@@resource_types = []`).
        let autoload_only = |e: &Expr| {
            let statements: Vec<&Expr> = match &*e.node {
                ExprNode::Seq { exprs } => exprs.iter().collect(),
                _ => vec![e],
            };
            statements.iter().all(|s| matches!(&*s.node, ExprNode::Send { recv: None, method, block: None, .. } if method.as_str() == "autoload"))
        };
        // A call of the body's own class method (simple_form's `wrappers … do |b| … end` at its module's end) is replayed
        // where it stands, and the emitter then writes the body in source order around it.
        let own_class_method = |name: &Symbol| self.methods.iter().any(|m| m.receiver == MethodReceiver::Class && m.name == *name);
        let mixins_only = self.unknown_calls.iter().all(|call| match &*call.node {
            ExprNode::Send { recv: None, method, .. } if own_class_method(method) => true,
            // `eager_autoload do autoload :X end` (ActiveSupport::Autoload): the names it registers read no class variable.
            // `[:find, :all].each do |m| define_method(m) do … end end` (active_hash's `ActiveFile::Base`): it defines
            // methods, whose bodies run when called, and reads no class variable as it loads.
            _ if defines_over_symbol_list(call) => true,
            ExprNode::Send { recv: None, method, args, block: Some(block), .. } if method.as_str() == "eager_autoload" && args.is_empty() => {
                matches!(&*block.node, ExprNode::Lambda { params, body, .. } if params.is_empty() && autoload_only(body))
            }
            ExprNode::Send { recv: None, method, args, block: None, .. } => {
                (method.as_str() == "extend"
                    && !args.is_empty()
                    && args.iter().all(|a| matches!(&*a.node, ExprNode::Const { .. })))
                    // A visibility declaration over names reads no class variable.
                    || (method.as_str() == "autoload"
                        && matches!(args.as_slice(), [name, path] if matches!(&*name.node, ExprNode::Lit { value: Literal::Sym { .. } }) && matches!(&*path.node, ExprNode::Lit { value: Literal::Str { .. } })))
                    // ActiveSupport::Autoload's `autoload :Helpers`, whose path is the name's underscored file.
                    || (method.as_str() == "autoload" && matches!(args.as_slice(), [name] if matches!(&*name.node, ExprNode::Lit { value: Literal::Sym { .. } })))
                    || (matches!(method.as_str(), "private_constant" | "public_constant" | "private_class_method" | "public_class_method")
                        && args.iter().all(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } })))
                    || (matches!(method.as_str(), "private" | "protected" | "public")
                        && !args.is_empty()
                        && args.iter().all(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } })))
                    // `class_attribute :filename, instance_reader: false` (active_hash's `ActiveFile::Base`): names and
                    // literal options declare accessors and read no class variable; a `default:` is read where it stands.
                    || (method.as_str() == "class_attribute"
                        && args.iter().all(|a| match &*a.node {
                            ExprNode::Lit { value: Literal::Sym { .. } } => true,
                            ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| {
                                matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() != "default")
                                    && matches!(&*v.node, ExprNode::Lit { .. })
                            }),
                            _ => false,
                        }))
            }
            _ => false,
        });
        let safe_inits = self.ran.variables().all(|expr| match &*expr.node {
            ExprNode::Assign { value, .. } => is_order_safe_value(value),
            _ => is_cvar_mutation(expr),
        });
        // Not an ancestor whose `@@x` this body's would share: Ruby's own mixins hold none.
        let builtin_includes = self.includes.iter().all(|i| matches!(i.0.as_str(), "Comparable" | "Enumerable" | "Kernel"));
        if has_source_ordered_init
            && ((!self.unknown_calls.is_empty() && !((literal_inits || safe_inits) && mixins_only))
                || !builtin_includes
                || (!self.constants.is_empty() && !order_independent))
        {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: "native class-variable initialization alongside other class-body declarations requires source ordering".into(),
            });
        }
        Ok(())
    }
}

/// `[:a, :b].each do |m| define_method(m) do … end end`: a loop over literal Symbols whose body only defines methods
/// named by its parameter.
fn defines_over_symbol_list(call: &Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: Some(block), .. } = &*call.node else { return false };
    let ExprNode::Array { elements, .. } = &*recv.node else { return false };
    let ExprNode::Lambda { params, body, .. } = &*block.node else { return false };
    let [param] = params.as_slice() else { return false };
    let statements: Vec<&Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    method.as_str() == "each"
        && args.is_empty()
        && !elements.is_empty()
        && elements.iter().all(|e| matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { .. } }))
        && statements.iter().all(|s| {
            matches!(&*s.node, ExprNode::Send { recv: None, method, args, block: Some(_), .. }
                if method.as_str() == "define_method"
                    && matches!(args.as_slice(), [a] if matches!(&*a.node, ExprNode::Var { name, .. } if name == param)))
        })
}

/// `@@x << v`, or `self.x = v` through the body's own writer: a call whose arguments are order-safe values.
fn is_cvar_mutation(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Send { recv: Some(recv), args, block: None, .. } => {
            (matches!(&*recv.node, ExprNode::Var { name, .. } if name.as_str().starts_with("@@")) || matches!(&*recv.node, ExprNode::SelfRef))
                && args.iter().all(is_order_safe_value)
        }
        ExprNode::Assign { target: LValue::Attr { recv, .. }, value } => matches!(&*recv.node, ExprNode::SelfRef) && is_order_safe_value(value),
        _ => false,
    }
}

fn runs_own_writer(expr: &Expr, methods: &[crate::dialect::MethodDef]) -> bool {
    let writer = match &*expr.node {
        ExprNode::Send { recv: Some(recv), method, .. } if matches!(&*recv.node, ExprNode::SelfRef) => format!("{}", method.as_str()),
        ExprNode::Assign { target: LValue::Attr { recv, name }, .. } if matches!(&*recv.node, ExprNode::SelfRef) => format!("{}=", name.as_str()),
        _ => return false,
    };
    writer.ends_with('=')
        && is_cvar_mutation(expr)
        && methods.iter().any(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name.as_str() == writer)
}

/// A value whose answer does not depend on where the class body runs it:
/// it reads constants and calls their methods, but no class variable, ivar,
/// local or method of the body's own.
fn is_order_safe_value(e: &Expr) -> bool {
    match &*e.node {
        // A block's body runs when it is called, not at the write: only a local it closes over is read here.
        ExprNode::Lambda { .. } => closes_over_nothing(e),
        ExprNode::Send { recv: None, method, args, block: Some(block), .. } if matches!(method.as_str(), "proc" | "lambda") && args.is_empty() => {
            closes_over_nothing(block)
        }
        ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef => false,
        ExprNode::Send { recv: None, .. } => false,
        ExprNode::Send { block: Some(_), .. } => false,
        _ => {
            let mut ok = true;
            e.node.for_each_child(&mut |c| ok = ok && is_order_safe_value(c));
            ok
        }
    }
}

/// Whether a block reads no local but its own parameters (and its nested blocks' own).
fn closes_over_nothing(e: &Expr) -> bool {
    fn free(e: &Expr, bound: &mut Vec<Symbol>) -> bool {
        match &*e.node {
            ExprNode::Var { name, .. } => return bound.contains(name),
            ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } => {
                let ok = free(value, bound);
                bound.push(name.clone());
                return ok;
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } => {
                let depth = bound.len();
                bound.extend(params.iter().cloned());
                bound.extend(rest_param.iter().cloned());
                // A default reads what is bound before it (`->(label = prefix) { … }` closes over `prefix`).
                let mut ok = true;
                for param in extra_params {
                    if let Some(default) = &param.default {
                        ok = ok && free(default, bound);
                    }
                    bound.push(param.name.clone());
                }
                bound.extend(block_param.iter().cloned());
                let ok = ok && free(body, bound);
                bound.truncate(depth);
                return ok;
            }
            _ => {}
        }
        let mut ok = true;
        e.node.for_each_child(&mut |c| ok = ok && free(c, bound));
        ok
    }
    free(e, &mut Vec::new())
}

/// A literal (or an array/hash of literals): a value that reads no other
/// constant or class variable, so its place in the class body is free.
fn is_literal_value(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(is_literal_value),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| is_literal_value(k) && is_literal_value(v)),
        _ => false,
    }
}

/// Synthetic mattr nil seeds, or source `@@attr = nil` for a declared
/// mattr/cattr attr — safe to fold from `module ClassMethods` onto the
/// enclosing module with the Class-receiver methods.
fn is_relocatable_mattr_seed(expr: &Expr, class_attributes: &HashSet<Symbol>) -> bool {
    if expr.span.is_synthetic() {
        return true;
    }
    matches!(
        &*expr.node,
        ExprNode::Assign {
            target: LValue::Var { name, .. },
            value,
        } if name.as_str().strip_prefix("@@").is_some_and(|bare| {
            class_attributes.iter().any(|attr| attr.as_str() == bare)
        }) && matches!(&*value.node, ExprNode::Lit { value: Literal::Nil })
    )
}

/// A load-time conditional's record (`ConditionalDefinitions`), its
/// branches' methods pushed onto `methods`: each `def`, each accessor
/// half, and the methods of the conditionals nested in a branch.
fn conditional_definitions(
    statement: &ruby_prism::Node<'_>,
    owner: &ClassId,
    file: &str,
    class_side: bool,
    visibility: &Visibility,
    methods: &mut Vec<MethodDef>,
) -> IngestResult<crate::dialect::ConditionalDefinitions> {
    let (negated, arms) = visibility::conditional_definition(statement).expect("a conditional definition");
    let mut record = crate::dialect::ConditionalDefinitions {
        span: super::util::node_span(statement, file),
        negated,
        arms: Vec::new(),
    };
    let recv = if class_side { MethodReceiver::Class } else { MethodReceiver::Instance };
    for (condition, stmts) in arms {
        let mut arm = crate::dialect::ConditionalArm {
            condition: condition.map(|c| ingest_expr(&c, file)).transpose()?,
            methods: Vec::new(),
            nested: Vec::new(),
            declarations: Vec::new(),
            statements: Vec::new(),
        };
        for stmt in stmts {
            if visibility::self_write(&stmt).is_some() || visibility::branch_load(&stmt).is_some() {
                arm.statements.push(ingest_expr(&stmt, file)?);
                continue;
            }
            // Its library class is ingested by `conditional_declaration_classes`.
            let declared = stmt
                .as_class_node()
                .and_then(|c| class_name_path(&c))
                .or_else(|| stmt.as_module_node().and_then(|m| module_name_path(&m)));
            if let Some(path) = declared {
                arm.declarations.push(crate::dialect::ConditionalDeclaration {
                    name: ClassId(Symbol::from(format!("{}::{}", owner.0.as_str(), path.join("::")))),
                    start: stmt.location().start_offset() as u32,
                });
                continue;
            }
            if visibility::conditional_definition(&stmt).is_some() {
                arm.nested.push(conditional_definitions(&stmt, owner, file, class_side, visibility, methods)?);
                continue;
            }
            if let Some(call) = visibility::conditional_accessor(&stmt) {
                let kw = constant_id_str(&call.name());
                let name_span = super::util::node_span(&stmt, file);
                for arg in call.arguments().into_iter().flat_map(|a| a.arguments().iter()) {
                    let Some(name) = super::util::symbol_or_string_value(&arg) else { continue };
                    let name = Symbol::from(name);
                    let mut halves = Vec::new();
                    if kw != "attr_writer" {
                        halves.push(synth_attr_reader(owner, &name, recv));
                    }
                    if kw != "attr_reader" {
                        halves.push(synth_attr_writer(owner, &name, recv));
                    }
                    for mut method in halves {
                        method.name_span = name_span;
                        visibility.apply(&stmt, &mut method);
                        arm.methods.push(crate::dialect::ConditionalMember::of(&method));
                        methods.push(method);
                    }
                }
                continue;
            }
            let Some(def) = visibility::definition(&stmt) else { continue };
            let mut m = ingest_library_method(&def, owner, file)?;
            visibility.apply(&stmt, &mut m);
            if class_side {
                m.receiver = MethodReceiver::Class;
            }
            arm.methods.push(crate::dialect::ConditionalMember::of(&m));
            methods.push(m);
        }
        record.arms.push(arm);
    }
    Ok(record)
}

/// The library classes a file-level `if` / `unless` declares (in any
/// branch, `elsif`s and nested branches too), with what each nests: a gem
/// file's program loads each only where its branch runs
/// (`ProgramItem::Branch`). The finders of `ingest_library_classes` do not
/// reach them.
pub(super) fn ingest_file_branch_classes(source: &[u8], file: &str) -> IngestResult<Vec<LibraryClass>> {
    fn branch_statements<'pr>(node: &ruby_prism::Node<'pr>) -> Vec<ruby_prism::Node<'pr>> {
        let mut out = Vec::new();
        let mut take = |s: Option<ruby_prism::StatementsNode<'pr>>| out.extend(s.map(|s| s.body().iter().collect::<Vec<_>>()).unwrap_or_default());
        if let Some(branch) = node.as_if_node() {
            if branch.end_keyword_loc().is_none() {
                return Vec::new();
            }
            take(branch.statements());
            let mut next = branch.subsequent();
            while let Some(sub) = next {
                if let Some(elsif) = sub.as_if_node() {
                    take(elsif.statements());
                    next = elsif.subsequent();
                } else {
                    take(sub.as_else_node().and_then(|e| e.statements()));
                    next = None;
                }
            }
        } else if let Some(branch) = node.as_unless_node() {
            if branch.end_keyword_loc().is_none() {
                return Vec::new();
            }
            take(branch.statements());
            take(branch.else_clause().and_then(|e| e.statements()));
        }
        out
    }
    let result = super::prism::parse(source, file);
    let root = result.node();
    let Some(program) = root.as_program_node() else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    let mut pending: Vec<ruby_prism::Node<'_>> = program.statements().body().iter().flat_map(|s| branch_statements(&s)).collect();
    while let Some(stmt) = pending.pop() {
        if stmt.as_class_node().is_some() || stmt.as_module_node().is_some() {
            for (scope, class) in find_all_classes_with_scope(&stmt) {
                let (lc, base) = library_class_and_struct_base(&class, &scope, file)?;
                out.extend(base);
                out.push(lc);
            }
            for (scope, module) in find_all_modules_with_scope(&stmt) {
                out.push(library_class_from_module_node_with_scope(&module, &scope, file)?);
            }
        } else {
            pending.extend(branch_statements(&stmt));
        }
    }
    Ok(out)
}

/// The library classes the `class` / `module` statements in a class or
/// module body's load-time conditionals declare (`visibility::
/// conditional_definition`), with what each nests, qualified by where
/// the conditional stands. Conditionals nested in a branch are walked too.
fn conditional_declaration_classes(root: &ruby_prism::Node<'_>, file: &str) -> IngestResult<Vec<LibraryClass>> {
    fn declarations(
        node: &ruby_prism::Node<'_>,
        scope: &[String],
        file: &str,
        out: &mut Vec<LibraryClass>,
    ) -> IngestResult<()> {
        let take = |decl: &ruby_prism::Node<'_>, scope: &[String], out: &mut Vec<LibraryClass>| -> IngestResult<()> {
            for (inner, class) in find_all_classes_with_scope(decl) {
                let full: Vec<String> = scope.iter().cloned().chain(inner).collect();
                let (lc, base) = library_class_and_struct_base(&class, &full, file)?;
                out.extend(base);
                out.push(lc);
            }
            for (inner, module) in find_all_modules_with_scope(decl) {
                let full: Vec<String> = scope.iter().cloned().chain(inner).collect();
                out.push(library_class_from_module_node_with_scope(&module, &full, file)?);
            }
            Ok(())
        };
        fn arms_of<'pr>(stmt: &ruby_prism::Node<'pr>) -> Vec<ruby_prism::Node<'pr>> {
            visibility::conditional_definition(stmt).map(|(_, arms)| arms.into_iter().flat_map(|(_, s)| s).collect()).unwrap_or_default()
        }
        let (path, body) = if let Some(c) = node.as_class_node() {
            (class_name_path(&c), c.body())
        } else if let Some(m) = node.as_module_node() {
            (module_name_path(&m), m.body())
        } else {
            return Ok(());
        };
        let Some(path) = path else { return Ok(()) };
        let inner: Vec<String> = scope.iter().cloned().chain(path).collect();
        let Some(body) = body else { return Ok(()) };
        for stmt in flatten_statements(body) {
            if stmt.as_class_node().is_some() || stmt.as_module_node().is_some() {
                declarations(&stmt, &inner, file, out)?;
                continue;
            }
            let mut pending = arms_of(&stmt);
            while let Some(arm_stmt) = pending.pop() {
                if arm_stmt.as_class_node().is_some() || arm_stmt.as_module_node().is_some() {
                    take(&arm_stmt, &inner, out)?;
                    declarations(&arm_stmt, &inner, file, out)?;
                } else {
                    pending.extend(arms_of(&arm_stmt));
                }
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    if let Some(program) = root.as_program_node() {
        for stmt in program.statements().body().iter() {
            declarations(&stmt, &[], file, &mut out)?;
        }
    }
    Ok(out)
}

/// A receiver that is `self`, or a call chain on `self` (`self.logger`,
/// `self.config.settings`) or on a bare `singleton_class`: what a class
/// body's statement writes or calls through is the class's own.
fn receiver_rooted_at_self(receiver: &ruby_prism::Node<'_>) -> bool {
    let mut node = receiver.as_call_node();
    if node.is_none() {
        return receiver.as_self_node().is_some();
    }
    while let Some(call) = node {
        match call.receiver() {
            Some(inner) if inner.as_self_node().is_some() => return true,
            Some(inner) => node = inner.as_call_node(),
            None => return constant_id_str(&call.name()) == "singleton_class" && call.arguments().is_none() && call.block().is_none(),
        }
    }
    false
}

/// Receiverless class-body calls that are NOT safe to capture into
/// `LibraryClass::calls`, because their meaning depends on where they sit
/// relative to the method definitions around them — and a
/// `LibraryClass` has no source-ordered body, so a captured call
/// replays ahead of every method. `private` replayed at the top of the
/// class body would make the whole class private rather than its tail.
///
/// `require` / `require_relative` are here for a different reason: the
/// emitted tree builds its own require graph (spinel's AOT stage
/// resolves it statically), so replaying a source require inside a
/// class body would point at a path that doesn't exist in the output.
/// `extend T::Sig` and its siblings — the mixins whose whole surface is
/// the annotations dropped above. `T::Sig` provides `sig`, `T::Helpers`
/// provides `abstract!`/`interface!`, `T::Generic` provides
/// `type_member`; with none of those left in the emit, the mixin is a
/// `NameError` waiting at load time and nothing more.
///
/// `include T::Struct::ActsAsComparable` is deliberately NOT here: it
/// gives a struct its `==`, which is behavior, and it goes when the
/// struct itself is lowered.
pub(super) fn is_sorbet_annotation_mixin(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = call.name();
    if !matches!(constant_id_str(&name), "extend" | "include") {
        return false;
    }
    let Some(arguments) = call.arguments() else { return false };
    let args: Vec<_> = arguments.arguments().iter().collect();
    let [only] = args.as_slice() else { return false };
    let Some(path) = only.as_constant_path_node() else { return false };
    let written = constant_path_written(&path);
    matches!(written.as_str(), "T::Sig" | "T::Helpers" | "T::Generic")
}

/// `T::Sig` — the constant path as written.
fn constant_path_written(path: &ruby_prism::ConstantPathNode<'_>) -> String {
    let mut out = match path.parent() {
        Some(parent) => match parent.as_constant_read_node() {
            Some(read) => format!("{}::", constant_id_str(&read.name())),
            None => match parent.as_constant_path_node() {
                Some(inner) => format!("{}::", constant_path_written(&inner)),
                None => String::new(),
            },
        },
        None => String::new(),
    };
    if let Some(name) = path.name() {
        out.push_str(constant_id_str(&name));
    }
    out
}

/// sorbet-runtime's pure ANNOTATIONS: they carry types and nothing
/// else, and roundhouse has already read them (`ingest::sorbet_sig`)
/// by the time a class body is walked.
///
/// Dropped from the emit rather than round-tripped, because keeping
/// them would be the one thing this project exists not to do: a `sig`
/// makes sorbet-runtime wrap the method and re-check its types on
/// every call, which is per-request work whose answer cannot differ
/// between requests. The emitted tree carries no sorbet-runtime, so a
/// surviving `sig` is also a `NameError` waiting at load time.
///
/// `T::Struct` and `T::Enum` are NOT here: `const :name, String` is a
/// constructor and a reader, not an annotation, and deleting it would
/// leave a class that cannot be built. Those need lowering, not
/// dropping.
pub(super) const SORBET_ANNOTATIONS: &[&str] = &[
    "sig",
    "abstract!",
    "interface!",
    "final!",
    "sealed!",
    "type_parameters",
];

const POSITION_SENSITIVE_MARKERS: &[&str] = &[
    "private_constant",
    "public_constant",
    "require",
    "require_relative",
];

/// `def self.included(klass); class << klass; def foo; …; end; end; end`
/// — the vanilla-Ruby spelling of ActiveSupport::Concern's `class_methods
/// do … end` / `module ClassMethods` sugar (handled below in
/// [`walk_decl_body`] and mirrored in [`ingest_concern_class_method_spans`]).
/// Procore's shared search concerns (`app/concerns/search_engine/
/// {indexed,procore_search,tool_search,incrementally_backfillable}.rb`
/// and more) skip `ActiveSupport::Concern` entirely and open the
/// includer's singleton directly from the `Module#included` callback.
/// Semantically identical to Concern's `base.extend ClassMethods`: the
/// hook's own parameter IS the including class, so `class << klass`
/// reaches the same object. Without recognizing this shape, the
/// `SingletonClassNode` lands in the general expression walker (via
/// `ingest_library_method`'s body), which has no arm for a singleton
/// class opened on a local variable and hits the "unsupported
/// expression node" catch-all — failing the WHOLE file's ingest and
/// fanning out into thousands of downstream unresolved-type notes for
/// every reference into these widely-included concerns.
///
/// Deliberately narrow — only the `included` hook, only a single
/// required parameter and nothing else in the signature, and the
/// singleton must open exactly that parameter (not a differently-named
/// local or an ivar) — so this never mis-attributes unrelated method-
/// body metaprogramming as includer class methods (invariant 6).
pub(super) fn included_hook_class_methods_body<'pr>(
    def: &ruby_prism::DefNode<'pr>,
    in_singleton_class: bool,
) -> Option<ruby_prism::Node<'pr>> {
    let param_name = included_hook_parameter(def, in_singleton_class)?;
    let stmts = flatten_statements(def.body()?);
    let [stmt] = &stmts[..] else { return None };
    let sc = stmt.as_singleton_class_node()?;
    let lv = sc.expression().as_local_variable_read_node()?;
    if constant_id_str(&lv.name()) != param_name {
        return None;
    }
    sc.body()
}

/// The single parameter of a `Module#included` hook. Ruby spells the hook
/// two ways: `def self.included(base)` in the module body, or
/// `def included(base)` inside the module's own `class << self`
/// (`in_singleton_class`), as action_policy's policy modules do.
fn included_hook_parameter(def: &ruby_prism::DefNode<'_>, in_singleton_class: bool) -> Option<String> {
    match def.receiver() {
        Some(receiver) if !in_singleton_class => {
            receiver.as_self_node()?;
        }
        None if in_singleton_class => {}
        _ => return None,
    }
    // `append_features(base)` with its `super` is the hook `included` runs after: Ruby's include, then the extend.
    if !matches!(constant_id_str(&def.name()), "included" | "append_features") {
        return None;
    }
    let params = def.parameters()?;
    if params.optionals().iter().next().is_some()
        || params.keywords().iter().next().is_some()
        || params.rest().is_some()
        || params.keyword_rest().is_some()
        || params.posts().iter().next().is_some()
        || params.block().is_some()
    {
        return None;
    }
    let mut requireds = params.requireds().iter();
    let only_param = requireds.next()?.as_required_parameter_node()?;
    if requireds.next().is_some() {
        return None;
    }
    Some(constant_id_str(&only_param.name()).to_string())
}

/// The complete vanilla-Ruby ClassMethods bridge. The carrier splice
/// replaces its only effect; retaining it would reference the nested
/// module that ingestion flattened away. Extra statements are NOT safe
/// to consume, nor is an extend of any other constant or receiver.
fn is_class_methods_bridge(def: &ruby_prism::DefNode<'_>, in_singleton_class: bool) -> bool {
    let Some(param_name) = included_hook_parameter(def, in_singleton_class) else { return false };
    let Some(body) = def.body() else { return false };
    let stmts = flatten_statements(body);
    let stmt = match &stmts[..] {
        [stmt] if constant_id_str(&def.name()) == "included" => stmt,
        [first, stmt] if constant_id_str(&def.name()) == "append_features" && first.as_forwarding_super_node().is_some() => stmt,
        _ => return false,
    };
    let Some(call) = stmt.as_call_node() else { return false };
    if constant_id_str(&call.name()) != "extend" || call.block().is_some() {
        return false;
    }
    let Some(recv) = call.receiver().and_then(|r| r.as_local_variable_read_node()) else { return false };
    if constant_id_str(&recv.name()) != param_name {
        return false;
    }
    let Some(args) = call.arguments() else { return false };
    let args: Vec<_> = args.arguments().iter().collect();
    matches!(args.as_slice(), [arg] if arg.as_constant_read_node()
        .is_some_and(|c| constant_id_str(&c.name()) == "ClassMethods"))
}

/// An `included` hook that does more than the bridge: its
/// `base.extend ClassMethods` is the carrier splice's job, as in the
/// complete bridge, and the rest of the hook still runs. AASM writes
/// `base.extend AASM::ClassMethods` and then registers `base`.
fn drop_class_methods_extend(
    def: &ruby_prism::DefNode<'_>,
    in_singleton_class: bool,
    owner: &ClassId,
    m: &mut MethodDef,
) {
    let Some(param) = included_hook_parameter(def, in_singleton_class) else { return };
    let owner: Vec<&str> = owner.0.as_str().trim_start_matches("::").split("::").collect();
    let is_redundant = |stmt: &Expr| {
        let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*stmt.node else { return false };
        if method.as_str() != "extend" || !matches!(&*recv.node, ExprNode::Var { name, .. } if name.as_str() == param) {
            return false;
        }
        let [arg] = args.as_slice() else { return false };
        let ExprNode::Const { path } = &*arg.node else { return false };
        let path: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
        let Some((last, scope)) = path.split_last() else { return false };
        *last == "ClassMethods" && owner.ends_with(scope)
    };
    if let ExprNode::Seq { exprs } = &mut *m.body.node {
        exprs.retain(|stmt| !is_redundant(stmt));
    } else if is_redundant(&m.body) {
        m.body = Expr::new(m.body.span, ExprNode::Lit { value: Literal::Nil });
    }
}

/// `if enabled; attr_reader :token; end` is a declaration this walk
/// would lower when it stands alone. Inside a branch it sometimes runs,
/// which a synthesized method cannot express. Reject it rather than
/// drop the name. A modifier (`return x if x`) has no statement body,
/// so it is not this shape.
fn reject_conditional_accessor(node: &ruby_prism::Node<'_>, file: &str) -> IngestResult<()> {
    if super::visibility::console_only(node) {
        return Ok(());
    }
    fn body_declares(body: Option<ruby_prism::Node<'_>>) -> bool {
        body.is_some_and(|body| {
            flatten_statements(body).iter().any(|stmt| {
                stmt.as_call_node().is_some_and(|call| {
                    call.receiver().is_none()
                        && matches!(
                            constant_id_str(&call.name()),
                            "attr_reader"
                                | "attr_writer"
                                | "attr_accessor"
                                | "cattr_reader"
                                | "cattr_writer"
                                | "cattr_accessor"
                                | "mattr_reader"
                                | "mattr_writer"
                                | "mattr_accessor"
                        )
                })
            })
        })
    }
    let declares = if let Some(branch) = node.as_if_node() {
        body_declares(branch.statements().map(|s| s.as_node()))
            || branch.subsequent().is_some_and(|sub| {
                sub.as_else_node()
                    .and_then(|e| e.statements())
                    .is_some_and(|s| body_declares(Some(s.as_node())))
                    || sub.as_if_node().is_some_and(|inner| {
                        body_declares(inner.statements().map(|s| s.as_node()))
                    })
            })
    } else if let Some(branch) = node.as_unless_node() {
        body_declares(branch.statements().map(|s| s.as_node()))
            || branch
                .else_clause()
                .and_then(|clause| clause.statements())
                .is_some_and(|s| body_declares(Some(s.as_node())))
    } else {
        false
    };
    if declares {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: "conditional attr_reader, attr_writer, attr_accessor, cattr_*, or mattr_* \
                      is not a declaration this walk can keep"
                .into(),
        });
    }
    Ok(())
}

pub(super) fn walk_decl_body<'pr>(
    body: Option<ruby_prism::Node<'pr>>,
    owner: &ClassId,
    file: &str,
    mode: DeclBodyMode,
) -> IngestResult<DeclBody> {
    let visibility = Visibility::resolve_library_carrying(body.as_ref(), file, None, Some(owner))?;
    walk_decl_body_with_visibility(body, owner, file, mode, &visibility)
}

/// A `class << self` an `included do` block may hoist: nothing in it but
/// `def`s, visibility markers and `define_method` loops the decl walk
/// unrolls (`define_method_loop`). Any other statement the walk would drop.
fn only_defs(body: Option<ruby_prism::Node<'_>>) -> bool {
    body.is_none_or(|body| {
        // The walk unrolls a loop only before any bare visibility marker;
        // one after it would be hoisted and then dropped.
        let mut bare_marker = false;
        let statements = flatten_statements(body);
        let named = super::define_method_loop::named_visibility(&statements);
        statements.iter().all(|stmt| {
            if let Some(call) = stmt.as_call_node().filter(|c| visibility::marker(c)) {
                bare_marker |= call.arguments().is_none();
                return true;
            }
            visibility::definition(stmt).is_some()
                || stmt.as_def_node().is_some()
                || (!bare_marker && super::define_method_loop::unrollable(stmt, &named))
        })
    })
}

/// Names declared in `class_methods do` / `module ClassMethods` on a concern.
fn concern_carrier_def_names(body: Option<ruby_prism::Node<'_>>, names: &mut HashSet<String>) {
    let Some(body) = body else { return };
    for stmt in flatten_statements(body) {
        let definition = visibility::definition(&stmt).map(|d| d.as_node());
        let Some(def) = definition.as_ref().unwrap_or(&stmt).as_def_node() else { continue };
        if def.receiver().is_none() {
            names.insert(constant_id_str(&def.name()).to_string());
        }
    }
}

/// Collect a declaration's methods, constants, and supported DSL expansions
/// using its resolved visibility. Custom Data constants retain only their call
/// heads here; the factory collector owns lifting and validating their blocks.
fn walk_decl_body_with_visibility<'pr>(
    body: Option<ruby_prism::Node<'pr>>,
    owner: &ClassId,
    file: &str,
    mode: DeclBodyMode,
    visibility: &Visibility,
) -> IngestResult<DeclBody> {
    walk_decl_body_hosted(body, owner, file, mode, visibility, None)
}

/// `walk_decl_body_with_visibility` for a `class_eval` loop's string in a concern body (#2278): `host_defs` are
/// that body's own `def` names, which the string's `included do` hoist treats as the body's, as it does for the
/// body's own `included do`.
fn walk_decl_body_hosted<'pr>(
    body: Option<ruby_prism::Node<'pr>>,
    owner: &ClassId,
    file: &str,
    mode: DeclBodyMode,
    visibility: &Visibility,
    host_defs: Option<&HashSet<String>>,
) -> IngestResult<DeclBody> {
    let mut out = DeclBody::default();
    let mut class_attributes: HashSet<Symbol> = HashSet::default();
    let mut class_attr_defaults: IndexMap<Symbol, Expr> = IndexMap::new();
    // `module_function` (called bare inside a module body) marks every
    // subsequent direct `def` as a module-function — both a private
    // instance method AND a public class method. The def becomes the
    // class method and a private copy goes to `module_function_copies`.
    // Doesn't affect nested `class`/`module` bodies — they get their own
    // walk_decl_body recursion.
    let mut module_function_active = false;
    // `extend self` exposes methods with their instance visibility; unlike
    // module_function, it neither makes a public copy nor ends at `private`.
    let mut extend_self_active = false;
    // Names from the `module_function :a, :b` form, plus the positions
    // of the direct `def`s in this body they may promote. Tracking
    // positions (rather than searching `methods` by name at the end)
    // keeps a `class << self` block's methods out of reach — those are
    // appended to the same vec but belong to a different scope.
    let mut module_function_named: Vec<String> = Vec::new();
    let mut direct_def_positions: Vec<usize> = Vec::new();
    let mut module_function_copies = Vec::new();
    // Class-method copies of the instance defs, aliases and attribute accessors an `extend self` reaches.
    let mut extend_self_copies: Vec<MethodDef> = Vec::new();
    // Where in `out.methods` an instance method stands that `extend self` keeps in its class-method form alone.
    let mut extend_self_promoted: Vec<usize> = Vec::new();

    let Some(b) = body else {
        return Ok(out);
    };

    let statements = inline_version_gates(inline_load_time_definers(flatten_statements(b)));
    // Not in `class << self`, where the string defines on the singleton.
    let (statements, evaled) = if matches!(mode, DeclBodyMode::Instance | DeclBodyMode::ClassMethods) { unroll_class_eval_loops(statements) } else { (statements, Vec::new()) };
    // This body's literal constants, for the `define_method` loops in it
    // and in the bodies it encloses (`class << self`, `included do`).
    let _constants = super::define_method_loop::Scope::enter(super::define_method_loop::ConstTable::of(owner, &statements));
    let mut bare_visibility_marker = false;
    let named_visibility = super::define_method_loop::named_visibility(&statements);
    // Instance method names the body defines anywhere, for an alias of a
    // builtin: a `def`, an `attr_reader`/`attr_accessor`, a
    // `define_method(:name)`, or an `alias`/`alias_method` to that name.
    let defined_instance_methods: HashSet<String> = statements
        .iter()
        .flat_map(|stmt| {
            let definition = visibility::definition(stmt).map(|d| d.as_node());
            let node = definition.as_ref().unwrap_or(stmt);
            let mut names = Vec::new();
            if let Some(def) = node.as_def_node()
                && def.receiver().is_none()
            {
                names.push(constant_id_str(&def.name()).to_string());
            }
            // `alias to_s to_s` rebinds the method it names: not a definition.
            if let Some(alias) = node.as_alias_method_node()
                && let Some(name) = alias_keyword_name(&alias.new_name())
                && alias_keyword_name(&alias.old_name()) != Some(name.clone())
            {
                names.push(name.as_str().to_string());
            }
            if let Some(call) = node.as_call_node()
                && call.receiver().is_none_or(|r| r.as_self_node().is_some())
            {
                let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                match constant_id_str(&call.name()) {
                    "attr_reader" | "attr_accessor" => names.extend(args.iter().filter_map(|a| symbol_value(a))),
                    "define_method" | "alias_method" => names.extend(args.first().and_then(|a| symbol_value(a))),
                    _ => {}
                }
            }
            names
        })
        .collect();
    // An `include`/`prepend` (or `self.include`) anywhere in the body: the module may define a
    // builtin's name, so an alias of that builtin captured something the
    // delegation can't reproduce.
    let mixes_in = statements.iter().any(|stmt| {
        stmt.as_call_node().is_some_and(|c| {
            c.receiver().is_none_or(|r| r.as_self_node().is_some())
                && matches!(constant_id_str(&c.name()), "include" | "prepend")
        })
    });
    // Comparable as the body's one mixin: an alias of its method captures Comparable's, which reads the body's `<=>`.
    let comparable_only = mixes_in
        && statements.iter().all(|stmt| {
            stmt.as_call_node().is_none_or(|c| {
                !(c.receiver().is_none_or(|r| r.as_self_node().is_some())
                    && matches!(constant_id_str(&c.name()), "include" | "prepend"))
                    || (constant_id_str(&c.name()) == "include"
                        && c.arguments().is_some_and(|a| {
                            let args: Vec<_> = a.arguments().iter().collect();
                            matches!(args.as_slice(), [arg] if arg.as_constant_read_node().is_some_and(|r| constant_id_str(&r.name()) == "Comparable"))
                        }))
            })
        });
    if let Some(name) = super::util::hoisted_name_collision(&statements) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "`{name}` is declared both in this body and inside its `class << self`; \
                 the two are different constants in Ruby and are not kept apart"
            ),
        });
    }
    let has_class_methods = statements.iter().any(|stmt| stmt.as_module_node()
        .is_some_and(|m| module_name_path(&m).as_deref() == Some(&["ClassMethods".to_string()])))
        || matches!(mode, DeclBodyMode::SingletonClass { has_class_methods: true, .. });
    let hook_in_singleton_class = matches!(mode, DeclBodyMode::SingletonClass { included_hook: true, .. });
    // An ActiveSupport::Concern's `included do def x … end end` defines `x`
    // on every includer. Hoisted into the module's own instance methods it
    // is found by the same lookup, unless the module also defines `x`
    // directly: there the includer's copy wins in Ruby and the hoist
    // would flip it, so a colliding name keeps its nested-def refusal.
    // A model also gets them as its own methods (the concern splice).
    // ponytail: a non-model includer's `def x` written ABOVE its `include`
    // loses to the block in Ruby but wins over the hoisted copy; unchecked.
    let concern_direct_defs: Option<HashSet<String>> = (mode == DeclBodyMode::Instance
        && statements.iter().any(|stmt| {
            stmt.as_call_node().is_some_and(|call| {
                call.receiver().is_none()
                    && constant_id_str(&call.name()) == "extend"
                    && call.arguments().is_some_and(|args| {
                        args.arguments().iter().any(|arg| {
                            constant_path_of(&arg).is_some_and(|path| path.join("::") == "ActiveSupport::Concern")
                        })
                    })
            })
        }))
    .then(|| {
        statements
            .iter()
            .filter_map(|stmt| {
                let definition = visibility::definition(stmt).map(|d| d.as_node());
                let def = definition.as_ref().unwrap_or(stmt).as_def_node()?;
                def.receiver().is_none().then(|| constant_id_str(&def.name()).to_string())
            })
            .chain(host_defs.into_iter().flatten().cloned())
            .collect()
    });
    let concern_class_defs: Option<HashSet<String>> = concern_direct_defs.as_ref().map(|_| {
        let mut names = HashSet::default();
        for stmt in &statements {
            if let Some(m) = stmt.as_module_node()
                && module_name_path(&m).as_deref() == Some(&["ClassMethods".to_string()])
            {
                concern_carrier_def_names(m.body(), &mut names);
            }
            if let Some(call) = stmt.as_call_node()
                && call.receiver().is_none()
                && constant_id_str(&call.name()) == "class_methods"
                && let Some(block) = call.block().and_then(|b| b.as_block_node())
            {
                concern_carrier_def_names(block.body(), &mut names);
            }
        }
        names
    });
    // A module mixed in before `X = … unless defined?(X)` may hold `X` already.
    let mut mixed_in = false;
    let const_locals = constant_body_locals(&statements);
    // `extend self` closing the body (auto_html's `TagHelper`) reaches the defs above it: Ruby looks a singleton method up when it is called.
    // Those defs keep their instance form (the module may be included as well) and gain a class-method copy; the defs
    // below the line took the class-method form alone before this and still do.
    let extend_self_ahead = statements.iter().any(|stmt| {
        stmt.as_call_node().is_some_and(|call| {
            call.receiver().is_none()
                && constant_id_str(&call.name()) == "extend"
                && call.arguments().is_some_and(|a| {
                    let args: Vec<_> = a.arguments().iter().collect();
                    args.len() == 1 && args[0].as_self_node().is_some()
                })
        })
    });
    let class_side = super::multi_constants::ClassSide::of(owner, &statements);
    let mut local_history: Vec<Expr> = Vec::new();
    for statement in statements {
        out.note();
        // Not dropped with the body's other locals: a constant built from them (fugit's `NHOURS = sixties[0, 13]…`) replays their writes ahead of its value.
        if !const_locals.is_empty()
            && statement.as_constant_write_node().is_none()
            && !statement.as_multi_write_node().is_some_and(|write| super::multi_constants::names_constant(&write))
            && statement.as_def_node().is_none()
            && reads_local(&statement, &const_locals)
        {
            local_history.push(ingest_expr(&statement, file)?);
            continue;
        }
        if let Some(cw) = statement.as_constant_write_node()
            && reads_local(&cw.value(), &const_locals)
        {
            let mut exprs = local_history.clone();
            exprs.push(ingest_expr(&cw.value(), file)?);
            let span = exprs.last().map(|e| e.span).unwrap_or_else(crate::span::Span::synthetic);
            out.constants.push((Symbol::from(constant_id_str(&cw.name())), Expr::new(span, ExprNode::Seq { exprs })));
            continue;
        }
        if reads_local(&statement, &const_locals)
            && replays_apart(&statement, &local_history, &const_locals)
            && let Some(writes) = class_side.local_multi_write(&statement)
        {
            for (name, value) in writes {
                let mut exprs = if reads_local(&value, &const_locals) { local_history.clone() } else { Vec::new() };
                exprs.push(ingest_expr(&value, file)?);
                let span = exprs.last().map(|e| e.span).unwrap_or_else(crate::span::Span::synthetic);
                out.constants.push((name, Expr::new(span, ExprNode::Seq { exprs })));
            }
            continue;
        }
        if let Some(writes) = computed_constant_multi_write(&statement, file)? {
            out.constants.extend(writes);
            continue;
        }
        if let Some(writes) = class_side.destructured_constants(&statement, file)? {
            out.constants.extend(writes);
            continue;
        }
        // An `if` / `unless` around a `def`, a visibility marker, or an
        // accessor this walk would otherwise lower is not a statement it
        // can keep. Check the source statement, before a visibility
        // wrapper replaces it with its inner `def`. An accessor in the
        // branch has neither a `def` nor a marker, so reject it here:
        // skipping it would drop `attr_reader :token` with no error.
        // Not an unmodeled conditional: when the class body runs, a constant it has not written yet is undefined, so svg-graph's `DEFAULT_SHAPE = … unless defined? DEFAULT_SHAPE` is the write.
        if statement.as_call_node().is_some_and(|c| {
            c.receiver().is_none_or(|r| r.as_self_node().is_some()) && matches!(constant_id_str(&c.name()), "include" | "extend" | "prepend")
        }) {
            mixed_in = true;
        }
        if !mixed_in
            && let Some(cw) = constant_write_unless_defined(&statement)
            && !out.constants.iter().any(|(n, _)| n.as_str() == constant_id_str(&cw.name()))
        {
            let name = Symbol::from(constant_id_str(&cw.name()));
            let value = ingest_expr(&cw.value(), file)?;
            CONDITIONAL_CONSTANTS.with(|c| c.borrow_mut().insert(value.span));
            out.constants.push((name, value));
            continue;
        }
        // A load-time conditional whose branches define methods: each is
        // a method of this class, and the record says which branch
        // defines it (`ConditionalDefinitions`).
        if visibility.admits_conditionals() && visibility::conditional_definition(&statement).is_some() {
            let class_side = mode.is_class_side() || module_function_active || extend_self_active;
            let record = conditional_definitions(&statement, owner, file, class_side, visibility, &mut out.methods)?;
            out.conditional_definitions.push(record);
            continue;
        }
        // `ruby2_keywords(:m) if respond_to?(:ruby2_keywords, true)` (view_component's `set_slot`): every Ruby this runs
        // on answers it, so the call is the class's, replayed where it stands, after the `def` it flags.
        if let Some(call) = ruby2_keywords_guarded(&statement) {
            let mut expr = ingest_expr(&call, file)?;
            expr.decisions |= crate::expr::REPLAYED_CLASS_BODY;
            out.unknown_calls.push(expr);
            continue;
        }
        if statement.as_if_node().is_some() || statement.as_unless_node().is_some() {
            Visibility::reject_conditional_declaration(&statement, file)?;
            reject_conditional_accessor(&statement, file)?;
            continue;
        }
        let definition = visibility::definition(&statement).map(|d| d.as_node());
        let stmt = definition.as_ref().unwrap_or(&statement);
        if stmt.as_def_node().is_none() && statement.as_call_node().is_some_and(|c| visibility::marker(&c)) {
            // Only bare instance-visibility markers end Ruby's module_function
            // mode. Named and inline forms don't change that lexical mode.
            let call = statement.as_call_node().unwrap();
            if call.arguments().is_none()
                && matches!(constant_id_str(&call.name()), "public" | "protected" | "private")
            {
                module_function_active = false;
                bare_visibility_marker = true;
            }
            if visibility.names_inherited(&statement)
                || (!mode.is_class_side()
                    && visibility::is_direct_named_visibility_marker(&statement))
            {
                out.unknown_calls.push(ingest_expr(&statement, file)?);
            }
            continue;
        }
        // `MAP.each do |k, v| define_method(…) { … } end`: the `def`s it
        // makes. Not after a bare visibility marker, whose reach into a
        // block's `define_method` this does not model, nor under
        // `module_function` / `extend self`.
        if !bare_visibility_marker
            && !module_function_active
            && !extend_self_active
            && let Some(methods) = super::define_method_loop::unroll(
                &statement,
                owner,
                file,
                if mode.is_class_side() { MethodReceiver::Class } else { MethodReceiver::Instance },
                &named_visibility,
                false,
            )
        {
            out.methods.extend(methods);
            continue;
        }
        // `enums do Fill = new("fill") end` — sorbet-runtime's `T::Enum`
        // declares its members inside a block, so the constants are one
        // level deeper than every other class-body constant. They are
        // constants of this class all the same, and reading them is what
        // lets `Mode::Fill` type as a Mode rather than as a class nobody
        // defined.
        if let Some(call) = stmt.as_call_node() {
            let name = call.name();
            if constant_id_str(&name) == "enums" && call.receiver().is_none() {
                if let Some(block) = call.block().and_then(|b| b.as_block_node()) {
                    if let Some(block_body) = block.body() {
                        for member in flatten_statements(block_body) {
                            let Some(cw) = member.as_constant_write_node() else { continue };
                            let name = Symbol::from(constant_id_str(&cw.name()));
                            let mut value = ingest_expr(&cw.value(), file)?;
                            // `Fill = new("fill")` — inside the class
                            // body, the receiverless `new` IS
                            // `Mode.new`, and spelling it out is what
                            // lets the constant registry type the
                            // member as an instance of its enum rather
                            // than leaving it untyped. (T::Enum makes
                            // the constructor private at run time; this
                            // is the ingest's reading of it, not an
                            // emitted call.)
                            if let ExprNode::Send { recv: recv @ None, method, .. } =
                                &mut *value.node
                            {
                                if method.as_str() == "new" {
                                    *recv = Some(Expr::new(
                                        crate::span::Span::synthetic(),
                                        ExprNode::Const {
                                            path: owner
                                                .0
                                                .as_str()
                                                .split("::")
                                                .map(Symbol::from)
                                                .collect(),
                                        },
                                    ));
                                }
                            }
                            out.constants.push((name, value));
                        }
                    }
                    continue;
                }
            }
        }
        // Class-level constant `NAME = <expr>` (e.g. `STORIES_PER_PAGE = 25`).
        if let Some(cw) = stmt.as_constant_write_node() {
            if is_sorbet_type_alias(&cw.value()) {
                continue;
            }
            let name = Symbol::from(constant_id_str(&cw.name()));
            let value = if let Some((left, exclusive, _)) = visibility::endless_range_bare_marker(&statement) {
                module_function_active = false;
                bare_visibility_marker = true;
                let begin = left.as_ref().map(|n| ingest_expr(n, file)).transpose()?;
                Expr::new(
                    super::util::node_span(&cw.value(), file),
                    ExprNode::Range { begin, end: None, exclusive },
                )
            } else if let Some(call) = super::data_factory::declaration(&stmt) {
                if matches!(mode, DeclBodyMode::SingletonClass { .. }) {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: "Data.define block inside `class << self` is not modeled".into(),
                    });
                }
                super::data_factory::head(&call, file)?
            } else {
                ingest_expr(&cw.value(), file)?
            };
            out.constants.push((name, value));
            continue;
        }
        // `APPROVED, DECLINED = 1, "declined"`: one constant per target, in
        // order, as the single writes above.
        if let Some(writes) = class_side.constant_multi_write(&stmt) {
            for (name, value) in writes {
                out.constants.push((name, ingest_expr(&value, file)?));
            }
            continue;
        }
        // `$loaded = true`: a global write runs where it stands as the
        // body loads (`ingest::body_statements` marks it for the Ruby
        // family; every other target refuses it by name).
        if stmt.as_global_variable_write_node().is_some() {
            if let Ok(e) = ingest_expr(&stmt, file) {
                out.unknown_calls.push(e);
            }
            continue;
        }
        // A direct write initializes this class/module object. Inside
        // `class << self` the receiver is its singleton class instead.
        if !mode.is_class_side()
            && (stmt.as_instance_variable_write_node().is_some()
                || stmt.as_instance_variable_or_write_node().is_some()
                || stmt.as_instance_variable_and_write_node().is_some()
                || stmt.as_instance_variable_operator_write_node().is_some())
        {
            out.unknown_calls.push(ingest_expr(&stmt, file)?);
            continue;
        }
        // `self.strict ||= :on`: a compound write through a class-side
        // writer, captured like `self.strict = :on` below rather than
        // dropped without a word.
        let self_receiver = |r: Option<ruby_prism::Node<'_>>| r.is_some_and(|r| receiver_rooted_at_self(&r));
        if stmt.as_call_or_write_node().is_some_and(|w| self_receiver(w.receiver()))
            || stmt.as_call_and_write_node().is_some_and(|w| self_receiver(w.receiver()))
            || stmt.as_call_operator_write_node().is_some_and(|w| self_receiver(w.receiver()))
        {
            if let Ok(e) = ingest_expr(&stmt, file) {
                out.unknown_calls.push(e);
            }
            continue;
        }
        // `CACHE[key] ||= 0`, `+=`, `&&=`: a compound write through `[]`,
        // captured like `CACHE[key] = 0` (a call to `[]=`) rather than
        // dropped without a word.
        if stmt.as_index_or_write_node().is_some()
            || stmt.as_index_and_write_node().is_some()
            || stmt.as_index_operator_write_node().is_some()
        {
            if let Ok(e) = ingest_expr(&stmt, file) {
                out.unknown_calls.push(e);
            }
            continue;
        }
        // `@@helpers << Devise::Controllers::Helpers`: not a call the replay rules carry, which dropped it without a word; it is the initializer's next step.
        if stmt.as_call_node().is_some_and(|call| call.receiver().is_some_and(|r| r.as_class_variable_read_node().is_some()) && call.block().is_none()) {
            let mutation = ingest_expr(&stmt, file)?;
            if !is_cvar_mutation(&mutation) {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: "class-variable mutation with a non-literal argument".into(),
                });
            }
            out.variable(mutation);
            continue;
        }
        // Retain native nil initialization in source order. Only a declared
        // cattr/mattr storage approximation may drop it, after the whole body
        // has been walked. Non-nil initializers remain outside this slice.
        if stmt.as_class_variable_write_node().is_some() {
            let initializer = ingest_expr(&stmt, file)?;
            // Not any value: one that reads other state would observe the order the emitted body runs in
            if !matches!(&*initializer.node, ExprNode::Assign { value, .. } if is_order_safe_value(value)) {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: "class-variable initializer with a non-literal value".into(),
                });
            }
            out.variable(initializer);
            continue;
        }
        if let Some(def) = stmt.as_def_node() {
            // `def self.included(klass); class << klass ... end; end` —
            // see `included_hook_class_methods_body`. Folds into the
            // same class-receiver-methods bucket as `class_methods do`
            // / `module ClassMethods`, and (like those) contributes no
            // `included` method of its own.
            if let Some(singleton_body) = included_hook_class_methods_body(&def, hook_in_singleton_class) {
                out.extend(walk_decl_body_with_visibility(Some(singleton_body), owner, file, DeclBodyMode::ClassMethods, visibility)?);
                continue;
            }
            if has_class_methods && is_class_methods_bridge(&def, hook_in_singleton_class) {
                continue;
            }
            let mut m = ingest_library_method(&def, owner, file)?;
            if has_class_methods {
                drop_class_methods_extend(&def, hook_in_singleton_class, owner, &mut m);
            }
            visibility.apply(&statement, &mut m);
            if module_function_active && m.receiver == MethodReceiver::Instance {
                let mut copy = m.clone();
                copy.visibility = crate::dialect::MethodVisibility::Private;
                module_function_copies.push((out.methods.len(), copy));
                // The retained singleton copy is public even if the original
                // instance definition is private/protected, unless
                // `private_class_method` / `public_class_method` already
                // recorded a class-side change at this def. extend self
                // shares the original method instead and must retain its
                // visibility.
                let class_visibility_changed = visibility.class_side_changed(m.name.as_str());
                if !class_visibility_changed {
                    m.visibility = crate::dialect::MethodVisibility::Public;
                }
            }
            let promoted = extend_self_active && !mode.is_class_side() && m.receiver == MethodReceiver::Instance;
            if mode.is_class_side() || module_function_active || extend_self_active {
                m.receiver = MethodReceiver::Class;
            } else if extend_self_ahead && m.receiver == MethodReceiver::Instance {
                // As below: a real `def` replaces the copy of an `attr_*` half of the name.
                extend_self_copies.retain(|copy| copy.name != m.name || copy.kind == crate::dialect::AccessorKind::Method);
                extend_self_copies.push(class_side_copy(&m));
            }
            // A real `def` replaces a synthesized attr_* half of the
            // same name (Ruby last-definition-wins for
            // `attr_accessor :x` then `def x; … end`). An earlier real
            // `def` is kept as duplicate evidence — `initialize` hooks
            // and visibility tests rely on both surviving ingest. Match
            // `push_user_methods`: only unsigned bare-ivar attr halves.
            if let Some(idx) = out
                .methods
                .iter()
                .rposition(|e| e.name == m.name && e.receiver == m.receiver)
            {
                let existing = &out.methods[idx];
                let existing_is_attr_half = existing.signature.is_none()
                    && match existing.kind {
                        crate::dialect::AccessorKind::AttributeReader => {
                            matches!(
                                &*existing.body.node,
                                ExprNode::Ivar { name } if name == &existing.name
                            )
                        }
                        crate::dialect::AccessorKind::AttributeWriter => {
                            let base = existing
                                .name
                                .as_str()
                                .strip_suffix('=')
                                .unwrap_or(existing.name.as_str());
                            matches!(
                                &*existing.body.node,
                                ExprNode::Assign {
                                    target: LValue::Ivar { name },
                                    ..
                                } if name.as_str() == base
                            )
                        }
                        crate::dialect::AccessorKind::Method => false,
                    };
                if existing_is_attr_half {
                    out.methods[idx] = m;
                    if promoted {
                        extend_self_promoted.push(idx);
                    }
                    if !direct_def_positions.iter().any(|p| *p == idx) {
                        direct_def_positions.push(idx);
                    }
                } else {
                    // Duplicate real `def` — keep both.
                    if promoted {
                        extend_self_promoted.push(out.methods.len());
                    }
                    direct_def_positions.push(out.methods.len());
                    out.methods.push(m);
                }
            } else {
                if promoted {
                    extend_self_promoted.push(out.methods.len());
                }
                direct_def_positions.push(out.methods.len());
                out.methods.push(m);
            }
            continue;
        }
        // `class << self ... end` — singleton class block. Body
        // defines class-level methods on the enclosing scope.
        if let Some(sc) = stmt.as_singleton_class_node() {
            let own = mode == DeclBodyMode::Instance && sc.expression().as_self_node().is_some();
            let mode = DeclBodyMode::SingletonClass {
                included_hook: mode == DeclBodyMode::Instance,
                has_class_methods: mode == DeclBodyMode::Instance && has_class_methods,
            };
            let captured = super::inherited_alias::captured();
            let mut inner = walk_decl_body_with_visibility(sc.body(), owner, file, mode, visibility)?;
            // An alias in another object's singleton is not the class's.
            if !own && let Some(span) = super::inherited_alias::captured_since(captured) {
                let err = IngestError::Unsupported { file: file.into(), message: super::inherited_alias::REFUSAL.into() };
                super::error_site::note(&err, span.start as usize, span.end as usize);
                return Err(err);
            }
            // `alias_method :unescape, :unencode` in the singleton names a
            // `def self.unencode` the class body defined before it
            // (addressable's URI): the singleton walk saw only its own defs.
            if own {
                let mut kept = Vec::new();
                for call in std::mem::take(&mut inner.unknown_calls) {
                    let pair = match &*call.node {
                        crate::expr::ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "alias_method" => {
                            match args.as_slice() {
                                [to, from] => match (&*to.node, &*from.node) {
                                    (
                                        crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value: to } },
                                        crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value: from } },
                                    ) => Some((to.as_str().to_string(), from.as_str().to_string())),
                                    _ => None,
                                },
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    // Not a def written after the alias: Ruby's alias_method copies what exists at its line.
                    let source = pair.as_ref().and_then(|(_, from)| {
                        out.methods.iter().chain(inner.methods.iter()).rev().find(|m| {
                            m.name.as_str() == from
                                && m.receiver == MethodReceiver::Class
                                && (m.name_span.file != call.span.file || m.name_span.start < call.span.start)
                        })
                    });
                    match (pair.as_ref(), source) {
                        (Some((to, _)), Some(source)) => {
                            let mut copy = copy_aliased_method(source, to);
                            copy.name_span = call.span;
                            inner.methods.push(copy);
                            super::inherited_alias::resolved(call.span);
                        }
                        _ => kept.push(call),
                    }
                }
                inner.unknown_calls = kept;
            }
            // The class's own singleton: its statements run, and its
            // constants live, there (`expr::SINGLETON_BODY`). Rewritten
            // `include M` -> `extend M` calls target the enclosing class
            // body, so they move out without `SINGLETON_BODY`.
            let mut hoisted_class_calls = std::mem::take(&mut inner.class_body_calls);
            // Another object's singleton (`class << registry`) is not the class's to prepend to.
            if !own {
                hoisted_class_calls.retain(|call| {
                    let prepends = super::singleton_mixins::mixed_in(call).is_some();
                    if prepends {
                        super::prism::push(crate::diagnostic::Diagnostic::unsupported(call.span, None, "prepend", "it prepends to the singleton class of another object"));
                    }
                    !prepends
                });
            }
            if own {
                for call in &mut inner.unknown_calls {
                    call.decisions |= crate::expr::SINGLETON_BODY;
                }
                for (_, value) in &mut inner.constants {
                    value.decisions |= crate::expr::SINGLETON_BODY;
                }
            }
            out.unknown_calls.extend(hoisted_class_calls);
            out.extend(inner);
            continue;
        }
        // `module ClassMethods … end` — ActiveSupport::Concern's OTHER
        // spelling for the class side, and the one campfire's
        // `User::Bot` uses for `create_bot!`/`authenticate_bot`.
        // `class_methods do` (below) is sugar that Concern turns into
        // exactly this module, so both have to arrive at the same
        // place: Class-receiver methods of the enclosing module, which
        // the registry's concern fold copies onto every includer.
        // `ingest_library_classes` skips the nested module for this
        // reason — otherwise the same defs would emit twice.
        if let Some(m) = stmt.as_module_node() {
            if module_name_path(&m).as_deref() == Some(&["ClassMethods".to_string()]) {
                let class_methods = walk_decl_body_with_visibility(m.body(), owner, file, DeclBodyMode::ClassMethods, visibility)?;
                // ClassMethods methods materialize on the enclosing module.
                // Mattr/cattr `@@attr = nil` seeds (synthetic or matching a
                // declared class attribute) relocate with them. Any other
                // native initializer stays owned by ClassMethods — refuse.
                if class_methods.ran.variables().any(|expr| {
                    !is_relocatable_mattr_seed(expr, &class_methods.class_attributes)
                }) {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: "class-variable initialization in module ClassMethods is not modeled".into(),
                    });
                }
                out.extend(class_methods);
                continue;
            }
        }
        if let Some(alias) = stmt.as_alias_method_node() {
            let to = alias_keyword_name(&alias.new_name());
            let from = alias_keyword_name(&alias.old_name());
            let receiver = if mode.is_class_side() { MethodReceiver::Class } else { MethodReceiver::Instance };
            if let Some((to, from)) = to.zip(from) {
                // `alias read_attribute_for_serialization send`: a method
                // every object answers, unless the body defines that name
                // or mixes in a module, or the class has a superclass
                // (`library_class_and_struct_base`). Ruby's alias captured
                // the method as it stood, and a delegation would reach the
                // body's, the module's or the superclass's definition.
                // `alias to_s to_s` rebinds the method it names: a no-op.
                if to == from && OBJECT_BUILTINS.iter().any(|(name, _, _)| *name == from.as_str()) {
                    continue;
                }
                if receiver == MethodReceiver::Instance
                    && comparable_only
                    && COMPARABLE_METHODS.iter().any(|(name, _, _)| *name == from.as_str())
                    && !out.methods.iter().any(|method| method.name.as_str() == from && method.receiver == receiver)
                    && !defined_instance_methods.contains(from.as_str())
                {
                    let span = Span {
                        file: super::sources::file_id(file),
                        start: alias.location().start_offset() as u32,
                        end: alias.location().end_offset() as u32,
                    };
                    let mut method = mixin_alias_method(to.as_str(), from.as_str(), COMPARABLE_METHODS, owner, file, span)?;
                    visibility.apply(&statement, &mut method);
                    out.methods.push(method);
                    continue;
                }
                if receiver == MethodReceiver::Instance
                    && !mixes_in
                    && OBJECT_BUILTINS.iter().any(|(name, _, _)| *name == from.as_str())
                    && !out.methods.iter().any(|method| method.name.as_str() == from && method.receiver == receiver)
                    && !defined_instance_methods.contains(from.as_str())
                {
                    let span = Span {
                        file: super::sources::file_id(file),
                        start: alias.location().start_offset() as u32,
                        end: alias.location().end_offset() as u32,
                    };
                    let mut method = builtin_alias_method(to.as_str(), from.as_str(), owner, file, span)?;
                    visibility.apply(&statement, &mut method);
                    out.methods.push(method);
                    continue;
                }
                // A def below `extend self` is kept in its class-method form alone (chunky_png's
                // `alias from_hsb from_hsv` in `module Color; extend self`), which the alias copies; a `def self.` of
                // the name is another method, which Ruby's alias does not see. Not under `module_function`, whose
                // includer keeps the private instance alias the class form would lose.
                if let Some(source) = alias_source_named(&from, &out.methods, receiver, &extend_self_promoted) {
                    let mut copy = copy_aliased_method(&out.methods[source], to.as_str());
                    copy.name_span = Span {
                        file: super::sources::file_id(file),
                        start: alias.location().start_offset() as u32,
                        end: alias.location().end_offset() as u32,
                    };
                    visibility.apply(&statement, &mut copy);
                    if extend_self_promoted.contains(&source) {
                        extend_self_promoted.push(out.methods.len());
                    } else if extend_self_ahead && copy.receiver == MethodReceiver::Instance {
                        queue_alias_class_copy(&mut out.methods, &copy, &extend_self_promoted, &mut extend_self_copies);
                    }
                    out.methods.push(copy);
                    continue;
                }
                // A forwarder an earlier `delegate` of this body declares: `delegate` expands later, and the alias
                // becomes a forwarder of its own there (`delegate_declarations`).
                // Not one the body makes private or protected (`private :count_all`): the forwarder `delegate` expands
                // is public, so such an alias stays refused rather than emitted public.
                // Nor a name the body defines itself: a marker on it is recorded against that definition, which the
                // forwarder would not carry.
                if receiver == MethodReceiver::Instance
                    && !visibility.changes_undefined(to.as_str())
                    && !out.methods.iter().any(|method| method.name.as_str() == to && method.receiver == receiver)
                    && out.unknown_calls.iter().any(|call| super::delegate::declarations::declares_forwarder(call, from.as_str()))
                {
                    let span = Span {
                        file: super::sources::file_id(file),
                        start: alias.location().start_offset() as u32,
                        end: alias.location().end_offset() as u32,
                    };
                    let sym = |name: &str| crate::expr::Expr::new(span, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value: Symbol::from(name) } });
                    out.unknown_calls.push(crate::expr::Expr::new(span, crate::expr::ExprNode::Send {
                        recv: None,
                        method: Symbol::from("alias_method"),
                        args: vec![sym(&to), sym(&from)],
                        block: None,
                        parenthesized: false,
                    }));
                    continue;
                }
                // One an ancestor may define: the support walk captures
                // it as the call it is, and `inherited_alias::settle`
                // looks the original up once every file is walked.
                let span = Span {
                    file: super::sources::file_id(file),
                    start: alias.location().start_offset() as u32,
                    end: alias.location().end_offset() as u32,
                };
                if super::inherited_alias::is_capturing()
                    && matches!(mode, DeclBodyMode::Instance | DeclBodyMode::SingletonClass { included_hook: true, .. })
                {
                    out.unknown_calls.push(super::inherited_alias::capture(to.as_str(), from.as_str(), span));
                    continue;
                }
            }
            return Err(super::error_site::at(
                IngestError::Unsupported { file: file.into(), message: super::inherited_alias::REFUSAL.into() },
                &alias.as_node(),
            ));
        }
        // `alias_method :name, :forwarded` over a definition of `name` above it: the delegate expansion would add a
        // forwarder beside that definition, whose markers it would not carry (the keyword `alias` refuses the same).
        if let Some(call) = stmt.as_call_node()
            && call.receiver().is_none()
            && constant_id_str(&call.name()) == "alias_method"
            && !mode.is_class_side()
            && let Some(args) = call.arguments()
            && let [to, from] = args.arguments().iter().collect::<Vec<_>>().as_slice()
            && let (Some(to), Some(from)) = (symbol_value(to), symbol_value(from))
            && out.methods.iter().any(|method| method.name.as_str() == to && method.receiver == MethodReceiver::Instance)
            // Not where a `def` of the source replaced the forwarder: the alias copies that definition, as before.
            && !out.methods.iter().any(|method| method.name.as_str() == from && method.receiver == MethodReceiver::Instance)
            && out.unknown_calls.iter().any(|c| super::delegate::declarations::declares_forwarder(c, from.as_str()))
        {
            return Err(super::error_site::at(
                IngestError::Unsupported { file: file.into(), message: super::inherited_alias::REFUSAL.into() },
                &call.as_node(),
            ));
        }
        if let Some(call) = stmt.as_call_node() {
            // `singleton_class.attr_accessor :on` (and `attr_reader` / `attr_writer`,
            // bare or `self.singleton_class.attr_*`): Ruby 3 shorthand for
            // `class << self; attr_accessor :on; end`.
            if call.block().is_none()
                && call.receiver().and_then(|r| r.as_call_node()).is_some_and(|rc| {
                    constant_id_str(&rc.name()) == "singleton_class"
                        && rc.receiver().is_none_or(|rr| rr.as_self_node().is_some())
                        && rc.arguments().is_none()
                        && rc.block().is_none()
                })
                && matches!(
                    constant_id_str(&call.name()),
                    "attr_reader" | "attr_writer" | "attr_accessor"
                )
            {
                let kw = constant_id_str(&call.name());
                let mut names: Vec<Symbol> = Vec::new();
                let mut all_symbols = true;
                if let Some(args) = call.arguments() {
                    for arg in args.arguments().iter() {
                        if let Some(s) = symbol_value(&arg) {
                            names.push(Symbol::from(s));
                        } else {
                            all_symbols = false;
                        }
                    }
                }
                if all_symbols && !names.is_empty() {
                    let name_span = Span {
                        file: super::sources::file_id(file),
                        start: call.location().start_offset() as u32,
                        end: call.location().end_offset() as u32,
                    };
                    let want_reader = kw.ends_with("_reader") || kw.ends_with("_accessor");
                    let want_writer = kw.ends_with("_writer") || kw.ends_with("_accessor");
                    for name in &names {
                        if want_reader {
                            let mut method = synth_attr_reader(owner, name, MethodReceiver::Class);
                            method.name_span = name_span;
                            visibility.apply(&statement, &mut method);
                            if !out.methods.iter().any(|e| e.name == method.name && e.receiver == method.receiver) {
                                out.methods.push(method);
                            }
                        }
                        if want_writer {
                            let mut method = synth_attr_writer(owner, name, MethodReceiver::Class);
                            method.name_span = name_span;
                            visibility.apply(&statement, &mut method);
                            if !out.methods.iter().any(|e| e.name == method.name && e.receiver == method.receiver) {
                                out.methods.push(method);
                            }
                        }
                    }
                    continue;
                }
            }
            // `include X` and `self.include(X)` are the same call: the
            // explicit-self spelling is how a file that must satisfy a
            // type checker writes it (`self #: as untyped` on the line
            // before `.include(Rails.application.routes.url_helpers)`),
            // and it means the body's own self, exactly as the bare form.
            if call.receiver().is_none_or(|r| r.as_self_node().is_some()) {
                let kw = constant_id_str(&call.name());
                // `class_methods do … end` — ActiveSupport::Concern's
                // class-side block: its defs become class methods of
                // every includer (`Account.find_local!`). Capture them
                // as Class-receiver methods of the module; the
                // registry's concern fold copies them onto includers.
                if kw == "class_methods" {
                    if let Some(block) = call.block().and_then(|blk| blk.as_block_node()) {
                        out.extend(walk_decl_body_with_visibility(block.body(), owner, file, DeclBodyMode::ClassMethods, visibility)?);
                        continue;
                    }
                }
                if kw == "included"
                    && call.arguments().is_none()
                    && let Some(direct_defs) = &concern_direct_defs
                    && let Some(block) = call.block().and_then(|blk| blk.as_block_node())
                    && block.parameters().is_none()
                    && let Some(block_body) = block.body()
                    && let inner_stmts = flatten_statements(block_body)
                {
                    let mut block_includes = Vec::new();
                    for inner in &inner_stmts {
                        collect_block_includes(inner, &mut block_includes);
                    }
                    let mut hoisted: Vec<(u32, u32)> = Vec::new();
                    let readers = block_attr_readers(&inner_stmts);
                    let alias_targets = block_alias_targets(&inner_stmts, &readers);
                    let mut hoisted_alias = false;
                    for inner in inner_stmts {
                        // `attr_reader :name` here defines the reader on the includer: the module's reader, so its ivar is typed.
                        if hoisted_alias_target(&inner, &alias_targets)
                            && let Some(call) = inner.as_call_node()
                        {
                            let span = Span {
                                file: super::sources::file_id(file),
                                start: call.location().start_offset() as u32,
                                end: call.location().end_offset() as u32,
                            };
                            for name in call.arguments().into_iter().flat_map(|a| a.arguments().iter()).filter_map(|a| a.as_symbol_node()) {
                                let name = String::from_utf8_lossy(name.unescaped()).into_owned();
                                let mut m = reader_alias_method(&name, &name, owner, file, span)?;
                                visibility.apply(&inner, &mut m);
                                out.methods.push(m);
                            }
                            hoisted.push((inner.location().start_offset() as u32, inner.location().end_offset() as u32));
                            hoisted_alias = true;
                            continue;
                        }
                        // `alias to_s name` of an `attr_reader :name` the block declares: Ruby's alias is that reader.
                        if let Some(alias) = inner.as_alias_method_node()
                            && let Some((to, from)) = alias_keyword_name(&alias.new_name()).zip(alias_keyword_name(&alias.old_name()))
                            && alias_targets.contains(&from)
                        {
                            let span = Span {
                                file: super::sources::file_id(file),
                                start: alias.location().start_offset() as u32,
                                end: alias.location().end_offset() as u32,
                            };
                            let mut m = reader_alias_method(&to, &from, owner, file, span)?;
                            visibility.apply(&inner, &mut m);
                            out.methods.push(m);
                            hoisted.push((inner.location().start_offset() as u32, inner.location().end_offset() as u32));
                            hoisted_alias = true;
                            continue;
                        }
                        // `class << self` here opens the includer's singleton:
                        // class methods, as from `class_methods do`.
                        if let Some(sc) = inner.as_singleton_class_node()
                            && sc.expression().as_self_node().is_some()
                            && only_defs(sc.body())
                            && concern_class_defs.as_ref().is_none_or(|carrier| {
                                let Some(body) = sc.body() else { return true };
                                !flatten_statements(body).iter().any(|stmt| {
                                    let definition = visibility::definition(stmt).map(|d| d.as_node());
                                    let Some(def) = definition.as_ref().unwrap_or(stmt).as_def_node() else {
                                        return false;
                                    };
                                    def.receiver().is_none()
                                        && carrier.contains(constant_id_str(&def.name()))
                                })
                            })
                        {
                            let mode = DeclBodyMode::SingletonClass { included_hook: false, has_class_methods: false };
                            out.extend(walk_decl_body_with_visibility(sc.body(), owner, file, mode, visibility)?);
                            hoisted.push((inner.location().start_offset() as u32, inner.location().end_offset() as u32));
                            continue;
                        }
                        let definition = visibility::definition(&inner).map(|d| d.as_node());
                        let Some(def) = definition.as_ref().unwrap_or(&inner).as_def_node() else { continue };
                        let class_side = def.receiver().is_some_and(|r| r.as_self_node().is_some());
                        let name = constant_id_str(&def.name());
                        if (def.receiver().is_some() && !class_side)
                            || (!class_side && direct_defs.contains(name))
                            || (class_side && concern_class_defs.as_ref().is_some_and(|c| c.contains(name)))
                        {
                            continue;
                        }
                        let mut m = ingest_library_method(&def, owner, file)?;
                        visibility.apply(&inner, &mut m);
                        if class_side {
                            m.receiver = MethodReceiver::Class;
                        } else if !block_includes.is_empty() {
                            INCLUDED_HOISTS.with(|h| {
                                h.borrow_mut().push(IncludedHoist {
                                    owner: owner.0.as_str().to_string(),
                                    name: m.name.clone(),
                                    span: m.name_span,
                                    includes: block_includes.clone(),
                                })
                            });
                        }
                        out.methods.push(m);
                        hoisted.push((inner.location().start_offset() as u32, inner.location().end_offset() as u32));
                    }
                    // The rest of the block is kept as before; only the
                    // hoisted statements leave it.
                    // Rebuilt from what stays after a hoisted `alias`: the keyword is no expression, so the whole block would not ingest.
                    let ingested: IngestResult<Expr> = if !hoisted_alias {
                        ingest_expr(&stmt, file)
                    } else {
                        let kept: Vec<_> = block.body().map(flatten_statements).unwrap_or_default()
                            .into_iter()
                            .filter(|x| !hoisted.iter().any(|&(s, e)| s <= x.location().start_offset() as u32 && x.location().end_offset() as u32 <= e))
                            .map(|x| ingest_expr(&x, file))
                            .collect::<Result<_, _>>()?;
                        let shell = super::prism::parse_silent(b"included do\nend\n");
                        let call = shell
                            .node()
                            .as_program_node()
                            .and_then(|p| p.statements().body().iter().next())
                            .ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "included block".into() })?;
                        let mut e = ingest_expr(&call, file)?;
                        e.span = Span {
                            file: super::sources::file_id(file),
                            start: stmt.location().start_offset() as u32,
                            end: stmt.location().end_offset() as u32,
                        };
                        if let ExprNode::Send { block: Some(blk), .. } = &mut *e.node
                            && let ExprNode::Lambda { body, .. } = &mut *blk.node
                        {
                            *body = Expr::new(e.span, ExprNode::Seq { exprs: kept });
                        }
                        Ok(e)
                    };
                    // Not dropped when it does not ingest: the block's macros (an `attr_reader`, an `alias`) then never reach
                    // the includer, and the check would pass over a program that answers differently.
                    {
                        let mut e = ingested?;
                        if let ExprNode::Send { block: Some(blk), .. } = &mut *e.node
                            && let ExprNode::Lambda { body, .. } = &mut *blk.node
                        {
                            // By range: `class << self` ingests as its body's span.
                            let inside = |x: &Expr| hoisted.iter().any(|&(s, e)| s <= x.span.start && x.span.end <= e);
                            if let ExprNode::Seq { exprs } = &mut *body.node {
                                exprs.retain(|x| !inside(x));
                            } else if inside(body) {
                                *body = Expr::new(body.span, ExprNode::Lit { value: Literal::Nil });
                            }
                        }
                        // `self.included do` is the same call, and its readers match the bare one
                        if let ExprNode::Send { recv, .. } = &mut *e.node {
                            *recv = None;
                        }
                        out.unknown_calls.push(e);
                    }
                    continue;
                }
                match kw {
                    "prepend" | "send" | "public_send"
                        if matches!(mode, DeclBodyMode::SingletonClass { .. })
                            && let Some(args) = call.arguments()
                            && let args = args.arguments().iter().collect::<Vec<_>>()
                            && let modules = if kw == "prepend" { &args[..] } else { &args[1..] }
                            && (kw == "prepend" || symbol_value(&args[0]).as_deref() == Some("prepend"))
                            && !modules.is_empty()
                            && modules.iter().all(|arg| constant_path_of(arg).is_some()) =>
                    {
                        out.class_body_calls.push(super::singleton_mixins::on_singleton_class(ingest_expr(&stmt, file)?));
                    }
                    "include" => {
                        if let Some(args) = call.arguments() {
                            let args: Vec<_> = args.arguments().iter().collect();
                            // Not the module's own include: in `class_methods do`, it is the ClassMethods module's.
                            if matches!(mode, DeclBodyMode::ClassMethods)
                                && !args.is_empty()
                                && args.iter().all(|arg| constant_path_of(arg).is_some())
                            {
                                let mut expr = ingest_expr(&stmt, file)?;
                                expr.decisions |= crate::expr::CLASS_METHODS_INCLUDE;
                                out.unknown_calls.push(expr);
                                continue;
                            }
                            if matches!(mode, DeclBodyMode::SingletonClass { .. })
                                && args.iter().all(|arg| constant_path_of(arg).is_some())
                            {
                                let mut expr = ingest_expr(&stmt, file)?;
                                if let ExprNode::Send { method, .. } = &mut *expr.node {
                                    *method = Symbol::from("extend");
                                }
                                out.class_body_calls.push(expr);
                                continue;
                            }
                            // `include Resolvers.for(:product)`: a module
                            // computed at load time. Dropping it emitted
                            // the class without its mixin and told every
                            // reader the class had only its own methods.
                            // Kept as an unknown call: the Ruby family
                            // replays it, the rest see a class body they
                            // cannot model.
                            if args.iter().any(|arg| {
                                constant_path_of(&arg).is_none()
                                    && !crate::ingest::util::is_rails_url_helpers_chain(&arg)
                                    && !crate::ingest::util::is_rails_mounted_helpers_chain(&arg)
                            }) {
                                if let Ok(mut e) = ingest_expr(&stmt, file) {
                                    // Not a marker the include list drops: replayed, its namespace is one no target ships.
                                    if let ExprNode::Send { args, .. } = &mut *e.node {
                                        args.retain(|a| !matches!(&*a.node, ExprNode::Const { path } if crate::ingest::util::is_serialization_marker_include(&path.iter().map(|p| p.as_str()).collect::<Vec<_>>())));
                                    }
                                    out.unknown_calls.push(e);
                                }
                            }
                            for arg in args {
                                if let Some(path) = constant_path_of(&arg) {
                                    // lobsters' `TimeSeries` includes
                                    // `ActionView::Helpers::NumberHelper`
                                    // and calls one member, which emit
                                    // qualifies to `ActionView::
                                    // ViewHelpers.number_with_delimiter`
                                    // anyway. `ActiveModel::*` does NOT
                                    // drop here — see the predicate's
                                    // sibling.
                                    let segs: Vec<&str> =
                                        path.iter().map(|p| p.as_str()).collect();
                                    if crate::ingest::util::is_view_helper_marker_include(&segs)
                                        || crate::ingest::util::is_serialization_marker_include(&segs)
                                        || crate::ingest::util::is_concern_marker_include(&segs)
                                    {
                                        continue;
                                    }
                                    out.includes.push(ClassId(Symbol::from(path.join("::"))));
                                    // The `include` call's own span, not
                                    // the argument's: a refusal should
                                    // point at `include` even when the
                                    // module name sits on a continuation
                                    // line (`include\n  X`).
                                    out.include_spans.push(super::util::node_span(&stmt, file));
                                } else if crate::ingest::util::is_rails_url_helpers_chain(&arg) {
                                    // `include Rails.application.routes.
                                    // url_helpers` (lobsters' Routes class,
                                    // inside `class << self`) — the whole
                                    // route-helper surface. Recorded as an
                                    // include of our generated RouteHelpers
                                    // module: the analyzer registers the
                                    // helper names off this marker and the
                                    // ruby emit rewrites `X.<helper>` call
                                    // sites through RouteHelpers.
                                    out.includes.push(ClassId(Symbol::from("RouteHelpers")));
                                    out.include_spans.push(super::util::node_span(&stmt, file));
                                } else if crate::ingest::util::is_rails_mounted_helpers_chain(&arg) {
                                    // Not an unresolved include: `routes.mounted_helpers` is the module answering `main_app` (route_set.rb).
                                    out.includes.push(ClassId(Symbol::from("ActionDispatch::Routing::MountedHelpers")));
                                    out.include_spans.push(super::util::node_span(&stmt, file));
                                }
                            }
                        }
                    }
                    "send" | "public_send"
                        if matches!(mode, DeclBodyMode::SingletonClass { .. })
                            && call.arguments().is_some_and(|args| {
                                args.arguments().iter().next().is_some_and(|arg| {
                                    symbol_value(&arg).as_deref() == Some("include")
                                })
                            }) =>
                    {
                        if let Ok(mut expr) = ingest_expr(&stmt, file) {
                            if let ExprNode::Send { method, args, .. } = &mut *expr.node {
                                if args.len() > 1
                                    && args[1..].iter().all(|a| matches!(&*a.node, ExprNode::Const { .. }))
                                {
                                    *method = Symbol::from("extend");
                                    args.remove(0);
                                } else if let Some(first) = args.first_mut() {
                                    first.node = Box::new(ExprNode::Lit {
                                        value: crate::expr::Literal::Sym { value: Symbol::from("extend") },
                                    });
                                }
                            }
                            out.class_body_calls.push(expr);
                        }
                    }
                    "attr_reader" | "attr_writer" | "attr_accessor"
                    | "cattr_reader" | "cattr_writer" | "cattr_accessor"
                    | "mattr_reader" | "mattr_writer" | "mattr_accessor"
                    | "identified_by" => {
                        // Lower to method definitions at ingest time
                        // (per the YAGNI-on-round-trip decision):
                        //   attr_reader :foo  → def foo; @foo; end
                        //   attr_writer :foo  → def foo=(v); @foo = v; end
                        //   attr_accessor :foo → both
                        //   identified_by :foo (ActionCable::Connection) → attr_accessor :foo
                        // The `cattr_*` / `mattr_*` (ActiveSupport class- and
                        // module-level attribute accessors) use @@ storage
                        // shared across the class hierarchy. We model the
                        // class form (Rails also makes instance-level
                        // copies; models synthesize those separately).
                        let is_identified_by = kw == "identified_by";
                        let is_class_attr =
                            kw.starts_with("cattr_") || kw.starts_with("mattr_");
                        let mut names: Vec<Symbol> = Vec::new();
                        let mut unread_splat = false;
                        if let Some(args) = call.arguments() {
                            for arg in args.arguments().iter() {
                                if let Some(s) = symbol_value(&arg) {
                                    names.push(Symbol::from(s));
                                } else if is_identified_by {
                                    unread_splat = true;
                                } else if let Some(splat) = arg.as_splat_node() {
                                    // `attr_reader *PROPERTIES` (mission_control's JobsRelation): the names a constant of the
                                    // body above holds as a literal list. Not dropped where it holds no such list.
                                    // Nor read off its value where the body changes it (`PROPERTIES.replace(…)`).
                                    let held = splat.expression().and_then(|e| e.as_constant_read_node()).and_then(|c| {
                                        let name = constant_id_str(&c.name()).to_string();
                                        let own = owner.0.as_str().rsplit("::").next().unwrap_or_default().to_string();
                                        if out.unknown_calls.iter().any(|e| calls_on_constant(e, &name, &own))
                                            || out.methods.iter().any(|m| mutates_constant(&m.body, &name))
                                        {
                                            return None;
                                        }
                                        out.constants.iter().rev().find(|(n, _)| n.as_str() == name).and_then(|(_, v)| literal_symbols(v))
                                    });
                                    match held {
                                        Some(list) => names.extend(list),
                                        None => unread_splat = true,
                                    }
                                }
                            }
                        }
                        if unread_splat || (is_identified_by && names.is_empty()) {
                            if let Ok(e) = ingest_expr(&stmt, file) {
                                out.unknown_calls.push(e);
                            }
                            continue;
                        }
                        // Unmodeled mattr/cattr options (instance_*, splats,
                        // uningestible defaults) stay as unknown_calls — same
                        // honesty as model expand returning None — so a model
                        // file's dual library pass cannot abort ingest.
                        if is_class_attr {
                            match library_mattr_claim(&call, file)? {
                                LibraryMattrClaim::Unmodeled => {
                                    if let Ok(e) = ingest_expr(&stmt, file) {
                                        out.unknown_calls.push(e);
                                    }
                                    continue;
                                }
                                LibraryMattrClaim::Plain => {}
                                LibraryMattrClaim::Default(expr) => {
                                    for name in &names {
                                        class_attr_defaults.insert(name.clone(), expr.clone());
                                    }
                                }
                            }
                            class_attributes.extend(names.iter().cloned());
                            out.class_attributes.extend(names.iter().cloned());
                        }
                        let recv = if is_class_attr || mode.is_class_side() {
                            MethodReceiver::Class
                        } else {
                            MethodReceiver::Instance
                        };
                        // Keep generated accessors at their source declaration when
                        // initializers and methods are emitted in body order.
                        let name_span = Span {
                            file: super::sources::file_id(file),
                            start: call.location().start_offset() as u32,
                            end: call.location().end_offset() as u32,
                        };
                        for name in &names {
                            let want_reader = is_identified_by || kw.ends_with("_reader") || kw.ends_with("_accessor");
                            let want_writer = is_identified_by || kw.ends_with("_writer") || kw.ends_with("_accessor");
                            if want_reader {
                                let mut method = if is_class_attr {
                                    synth_mattr_reader(owner, name, recv)
                                } else {
                                    synth_attr_reader(owner, name, recv)
                                };
                                method.name_span = name_span;
                                visibility.apply(&statement, &mut method);
                                place_accessor(&mut out.methods, method, extend_self_ahead, &extend_self_promoted, &mut extend_self_copies);
                            }
                            if want_writer {
                                let mut method = if is_class_attr {
                                    synth_mattr_writer(owner, name, recv)
                                } else {
                                    synth_attr_writer(owner, name, recv)
                                };
                                method.name_span = name_span;
                                visibility.apply(&statement, &mut method);
                                place_accessor(&mut out.methods, method, extend_self_ahead, &extend_self_promoted, &mut extend_self_copies);
                            }
                            // Rails' instance copies, which a module's includer or extender calls (Doorkeeper's
                            // `extend Registry` then `register`, which reads `flows`): the owner's value.
                            if is_class_attr && !mode.is_class_side() {
                                let (instance_reader, instance_writer) = mattr_instance_options(&call);
                                for (wanted, writer) in [(want_reader && instance_reader, false), (want_writer && instance_writer, true)] {
                                    if !wanted {
                                        continue;
                                    }
                                    let mut method = synth_mattr_instance_accessor(owner, name, writer);
                                    method.name_span = name_span;
                                    visibility.apply(&statement, &mut method);
                                    if !out.methods.iter().any(|e| e.name == method.name && e.receiver == method.receiver) {
                                        out.methods.push(method);
                                    }
                                }
                            }
                        }
                    }
                    // `alias_method :eql?, :==` copies the method as it
                    // stands, so a copy of the def already walked is
                    // exact (a later redefinition of the original does
                    // not reach the alias in Ruby either). Shopify core
                    // has dozens; dropped, every call to the alias was a
                    // NoMethodError. One naming a method this body does
                    // not define (an inherited or gem method) is still
                    // captured below.
                    "alias_method"
                        if alias_source(&call, &out.methods, mode.is_class_side(), &extend_self_promoted).is_some() =>
                    {
                        let (to, source) =
                            alias_source(&call, &out.methods, mode.is_class_side(), &extend_self_promoted).unwrap();
                        let mut copy = copy_aliased_method(&out.methods[source], to.as_str());
                        copy.name_span = Span {
                            file: super::sources::file_id(file),
                            start: call.location().start_offset() as u32,
                            end: call.location().end_offset() as u32,
                        };
                        visibility.apply(&statement, &mut copy);
                        if extend_self_promoted.contains(&source) {
                            extend_self_promoted.push(out.methods.len());
                        } else if extend_self_ahead && copy.receiver == MethodReceiver::Instance {
                            queue_alias_class_copy(&mut out.methods, &copy, &extend_self_promoted, &mut extend_self_copies);
                        }
                        out.methods.push(copy);
                    }
                    // `extend self` — the spelling campfire's
                    // `RestrictedHTTP::PrivateNetworkGuard` uses. Ruby
                    // makes every instance method a singleton method
                    // too, so `PrivateNetworkGuard.resolve(host)` reaches
                    // the `def resolve` below it. Dropped, the module
                    // emitted its methods as instance-only and every
                    // dotted call was a NoMethodError — which is what
                    // left `Opengraph::Metadata.from_url` fetching
                    // nothing at all.
                    //
                    // Our targets retain only the class-method form, but
                    // unlike module_function, it keeps instance visibility.
                    "extend"
                        if call
                            .arguments()
                            .map(|a| {
                                let args: Vec<_> = a.arguments().iter().collect();
                                args.len() == 1 && args[0].as_self_node().is_some()
                            })
                            .unwrap_or(false) =>
                    {
                        extend_self_active = true;
                    }
                    "module_function" => {
                        // Bare `module_function` (no args) — flip the
                        // flag for every subsequent direct `def` in
                        // this body.
                        if call.arguments().is_none() {
                            module_function_active = true;
                        } else if let Some(names) =
                            crate::runtime_src::module_function_arg_names(&stmt)
                        {
                            // `module_function :foo, :bar` names its
                            // methods rather than flipping a mode. Ruby
                            // requires them to be defined already (it
                            // copies the existing definition), so the
                            // promotion is retroactive — recorded here
                            // and applied after the body walk, which
                            // also makes it order-independent.
                            module_function_named.extend(names);
                        }
                    }
                    _ => {
                        // A call this walk doesn't model. Capture it so
                        // the targets that CAN replay a class-body DSL
                        // do (`LibraryClass::ran`); the
                        // position-sensitive markers stay dropped
                        // because a capture would replay them in the
                        // wrong place.
                        //
                        // An expression we can't even ingest is left
                        // dropped rather than failing the whole class:
                        // the class still has its methods, and the emit
                        // side reports the gap. That keeps a single
                        // exotic call in one library class from taking
                        // the app's ingest down.
                        if !POSITION_SENSITIVE_MARKERS.contains(&kw)
                            && !SORBET_ANNOTATIONS.contains(&kw)
                            && !is_sorbet_annotation_mixin(&call)
                        {
                            if let Ok(e) = ingest_expr(&stmt, file) {
                                out.unknown_calls.push(e);
                            }
                        }
                    }
                }
            } else if call.receiver().is_some_and(|r| receiver_rooted_at_self(&r)) {
                // `self.default_success = Success` — a class-level
                // attribute write. The whole branch above requires NO
                // receiver, so this never reached the capture and was
                // dropped without even the diagnostic a dropped
                // receiverless call gets.
                //
                // It matters for the same classes the replay rule
                // exists for: a base roundhouse does not model, whose
                // DSL IS the class body. A gem that validates its own
                // subclasses at load time (`must explicitly call
                // self.default_success = …`) rejects the emitted class
                // outright, so the tree stops there.
                //
                // So is a write through what a class-side reader answers
                // (`self.logger.progname = "Gem"`, after `self.logger =
                // ::Logger.new(...)`), which reached neither branch.
                if let Ok(e) = ingest_expr(&stmt, file) {
                    out.unknown_calls.push(e);
                }
            } else if call.block().is_none()
                && call.receiver().is_some_and(|r| r.as_constant_read_node().is_some() || r.as_constant_path_node().is_some())
            {
                // A call on a constant (`Format.register_lazy(:json, …)`
                // in `module ActKit`): Ruby runs it as the body loads.
                // Captured like the others; `app_extension_calls` marks
                // the ones the app's own class answers, and the rest are
                // reported as dropped rather than lost without a word. A
                // call with a block is not one the replay carries whole
                // (a require loop is the file program's).
                if let Ok(e) = ingest_expr(&stmt, file) {
                    out.unknown_calls.push(e);
                }
            } else if call.block().is_some_and(|b| b.as_block_node().is_some()) && !requires_files(&stmt) {
                // A loop (`%w(month year).each do |m| class_eval … end`):
                // Ruby runs it as the body loads. Captured for the Ruby
                // family, which writes it back where it stands when what
                // it runs on the class is Ruby's own (`body_statements`);
                // reported where it is dropped. A loop of requires is the
                // file program's.
                if let Ok(e) = ingest_expr(&stmt, file) {
                    out.unknown_calls.push(e);
                }
            }
        }
        // Nested class/module declarations also fall through here; they
        // surface as separate entries via the plural API.
        // An `if` / `unless` that wraps a `def` or a visibility marker
        // is not one of those. Leaving it unrecorded dropped the method
        // with no diagnostic. A modifier (`return x if x`) has no `def`
        // in its body and stays an ordinary expression.
    }

    // `module_function :a, :b` promotions, applied before the classvar
    // finalization so a named method gets exactly what the bare
    // form's methods get (the flag there is set before the def is even
    // pushed, so it is already Class by this point).
    //
    // Ruby keeps BOTH copies — a module method plus a private instance
    // method — and lobsters uses both spellings of the same name
    // (`EmailBlocklistValidation.email_on_blocklist?` from a mailer and
    // a view; a bare `email_on_blocklist?(email)` from the sibling
    // validation method that runs on an includer instance; parslet's
    // `match` / `str` called bare inside a parser's rules). Both are kept:
    // the promoted method here, and a private instance copy appended at
    // the end. The promoted copy's sibling bare calls are retargeted to
    // the module spelling, since its `self` is the module.
    out.note();
    if !module_function_named.is_empty() {
        let mut promoted: Vec<Symbol> = Vec::new();
        for pos in &direct_def_positions {
            if module_function_named
                .iter()
                .any(|n| n == out.methods[*pos].name.as_str())
            {
                let mut copy = out.methods[*pos].clone();
                copy.visibility = crate::dialect::MethodVisibility::Private;
                module_function_copies.push((*pos, copy));
                out.methods[*pos].receiver = MethodReceiver::Class;
                // Same rule as the bare marker: the copy starts public,
                // and a later `private_class_method :name` keeps the
                // visibility already recorded for that def.
                if !visibility.class_side_changed(out.methods[*pos].name.as_str()) {
                    out.methods[*pos].visibility = crate::dialect::MethodVisibility::Public;
                }
                promoted.push(out.methods[*pos].name.clone());
            }
        }
        if !promoted.is_empty() {
            for m in &mut out.methods {
                // The promoted method's own body is included: a
                // self-recursive call needs the same retarget.
                retarget_module_function_calls(&mut m.body, owner, &promoted);
            }
        }
    }

    // Not kept beside an earlier instance method of the name (an `attr_reader :value`): the module function replaces it, and only a later `def` wins.
    // A copy appended here is older than the next copy of its name, which replaces it.
    let appended = out.methods.len();
    for (at, copy) in module_function_copies {
        match out.methods.iter().position(|e| e.name == copy.name && e.receiver == MethodReceiver::Instance) {
            Some(existing) if existing < at || existing >= appended => out.methods[existing] = copy,
            Some(_) => {}
            None => out.methods.push(copy),
        }
    }
    // A class-method def of the body's own wins over a copy. Every copy of a name is queued, in order, as a repeated
    // instance `def` is: the last one is the one Ruby runs.
    let own_class_side: Vec<_> = out.methods.iter().filter(|e| e.receiver == MethodReceiver::Class).map(|e| e.name.clone()).collect();
    for copy in extend_self_copies {
        if !own_class_side.contains(&copy.name) {
            out.methods.push(copy);
        }
    }

    // The `def`s a `class_eval` string loop makes, after the body's own: Ruby runs the loop where it stands, and a
    // later `def` of the body replaces one of them only by name, which no target here orders by.
    let mut from_eval: Vec<usize> = Vec::new();
    // The loops whose first element gave the concern its `included` block.
    let mut hooked_loops: Vec<u32> = Vec::new();
    for ((start, end), source) in evaled {
        // In a body that extends ActiveSupport::Concern the string runs there too, so its `included do` is the
        // concern's hook (#2278): the wrapper extends it as well, and its body is walked with this body's own `def`
        // names (`walk_decl_body_hosted`), so the hoist keeps a colliding hook def in the block, as it does for
        // this body's own `included do`. The wrapper's `extend` is not the string's.
        let (wrapped, (includes, string_include_spans, string_statements, mut unknown_calls, mut methods, constants)) = match &concern_direct_defs {
            Some(direct) => {
                let prefix = "class RoundhouseClassEval\nextend ActiveSupport::Concern\n";
                let wrapped = format!("{prefix}{source}\nend\n");
                let (walked, _) = super::prism::scope(|| -> IngestResult<Option<DeclBody>> {
                    let parsed = super::prism::parse(wrapped.as_bytes(), file);
                    let root = parsed.node();
                    let Some(class) = root.as_program_node().and_then(|p| p.statements().body().iter().find_map(|s| s.as_class_node())) else {
                        return Ok(None);
                    };
                    let owner = ClassId(Symbol::from("RoundhouseClassEval"));
                    let visibility = Visibility::resolve_library_carrying(class.body().as_ref(), file, None, Some(&owner))?;
                    walk_decl_body_hosted(class.body(), &owner, file, DeclBodyMode::Instance, &visibility, Some(direct)).map(Some)
                });
                let Some(mut walked) = walked? else { continue };
                // As a class body's are: its `@x = …` statements are not class-body calls.
                take_class_ivar_initializers(&mut walked.unknown_calls);
                walked.unknown_calls.retain(|call| call.span.is_synthetic() || call.span.start >= prefix.len() as u32);
                (wrapped, (walked.includes, walked.include_spans, walked.include_statements, walked.unknown_calls, walked.methods, walked.constants))
            }
            None => {
                let wrapped = format!("class RoundhouseClassEval\n{source}\nend\n");
                let (parsed, _) = super::prism::scope(|| super::ingest_library_classes(wrapped.as_bytes(), file));
                let mut classes = parsed?;
                let Some(class) = classes.pop() else { continue };
                (wrapped, (class.includes, class.include_spans, class.include_statements, class.ran.calls().cloned().collect(), class.methods, class.constants))
            }
        };
        // The string's `included` blocks, at their offsets in it, and a span inside the loop's own for them and the
        // defs hoisted out of them: a `def` the string writes beside the block stays at the loop's span, which the
        // block's no longer holds, so it is not read as the hook's (`in_included_hook`).
        let hooks: Vec<Span> = unknown_calls
            .iter()
            .filter(|call| {
                concern_direct_defs.is_some()
                    && matches!(&*call.node, ExprNode::Send { recv: None, method, block: Some(_), .. } if method.as_str() == "included")
            })
            .map(|call| call.span)
            .collect();
        let in_hook = |at: Span| hooks.iter().any(|h| h.start <= at.start && at.end <= h.end);
        let at_hook = Span { file: super::sources::file_id(file), start: start + 1, end };
        // Each element's block has the same source location, so ActiveSupport keeps the first and ignores the rest.
        if !hooks.is_empty() && hooked_loops.contains(&start) {
            unknown_calls.retain(|call| !in_hook(call.span));
            methods.retain(|method| !in_hook(method.name_span));
        } else if !hooks.is_empty() {
            hooked_loops.push(start);
        }
        let hook_places = LoopHookPlaces::of(&wrapped, at_hook);
        let in_hook_places = |at: Span| at.file == at_hook.file && at.end == end && at.start > start && at.start < end;
        // Not its methods alone: an `include` or another class-body call the string makes is the body's too.
        // Each has the loop's span, as it runs there: a name the string spells (`include Leaf`, the host's nested
        // `Leaf`) is looked up in the loop, and an `extend` it makes runs after the includes written ahead of the
        // loop. The includes come where the loop stands: after the ones written before it, ahead of an ordinary
        // `include` written after it, which Ruby runs later.
        let at_loop = Span { file: super::sources::file_id(file), start, end };
        let spanned = out.include_spans.len() == out.includes.len();
        let mut at = if spanned {
            out.include_spans.iter().take_while(|span| span.is_synthetic() || span.start < end).count()
        } else {
            out.includes.len()
        };
        // Every statement the strings run has the loop's span, so each `include` statement is told apart by its id
        // (`include_statements`, #2278): one element's after the previous element's, `include A` then `include B`
        // in one string, and `include A, B` as one statement, as the wrapped string's own spans group them. The
        // body's includes written before get theirs from their spans, as the include statements reader would read
        // them.
        if spanned && out.include_statements.len() != out.includes.len() {
            out.include_statements = crate::dialect::include_statements::of_spans(&out.include_spans);
        }
        let mut id = crate::dialect::include_statements::fresh(&out.include_statements);
        // The string's own statements: its record when it has one in step (a loop the string runs itself, whose
        // statements all have that inner loop's span), else read from its spans.
        let string_ids = if !string_statements.is_empty() && string_statements.len() == includes.len() {
            Some(string_statements)
        } else {
            (string_include_spans.len() == includes.len()).then(|| crate::dialect::include_statements::of_spans(&string_include_spans))
        };
        for (i, include) in includes.iter().enumerate() {
            if i > 0 && string_ids.as_ref().is_none_or(|ids| ids[i] != ids[i - 1]) {
                id += 1;
            }
            if spanned {
                out.includes.insert(at, include.clone());
                out.include_spans.insert(at, at_loop);
                out.include_statements.insert(at, id);
                at += 1;
            } else {
                out.includes.push(include.clone());
                out.include_spans.push(at_loop);
            }
        }
        if !spanned {
            out.include_statements.clear();
        }
        // Not looked up at their own spans: those offsets are the wrapped string's, not the file's, so a constant is read as written.
        fn mark_constants(e: &mut crate::expr::Expr) {
            if matches!(&*e.node, crate::expr::ExprNode::Const { .. }) {
                e.decisions |= crate::expr::GENERATED_CONST_REF;
            }
            e.node.for_each_child_mut(&mut mark_constants);
        }
        // `alias_method :to, :from` at the string's top level naming a `def` the body wrote before the loop (#2278):
        // the walked string doesn't have that `def`, so its walk left the call unread. Ruby copies the method as it
        // stands at the loop, as `alias_method` in the body would; a `def` written after the loop isn't one yet. In a
        // concern, only the body's own `def`s: a hook's are the includer's. The keyword `alias` is refused in the walk.
        // Left unread as before: one not a statement of the string's own (in its `class << self`, the module's own
        // singleton side, or its `class_methods do` or another nested body, not the includer's instances), one whose `from` could be a copy a loop made (loop copies sit after the body's `def`s, so
        // which is latest isn't known here), and one naming a method the body defines after the loop, which replaces
        // the alias in Ruby. One the body defined before the loop is replaced by the copy.
        let receiver = if mode.is_class_side() { MethodReceiver::Class } else { MethodReceiver::Instance };
        let top_level = string_top_level_starts(&wrapped);
        let definers = string_top_level_definers(&wrapped, &constants, &unknown_calls);
        // This string's copies, by method index, with their `alias_method`'s offset in it: a `def` the string
        // writes before the alias doesn't replace the copy (#2410).
        let mut aliased_here: Vec<(usize, u32)> = Vec::new();
        let mut unknown_calls = unknown_calls;
        unknown_calls.retain(|call| {
            if in_hook(call.span) || call.decisions & crate::expr::SINGLETON_BODY != 0 || !top_level.contains(&call.span.start) {
                return true;
            }
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else { return true };
            if method.as_str() != "alias_method" {
                return true;
            }
            let [to, from] = args.as_slice() else { return true };
            let (ExprNode::Lit { value: crate::expr::Literal::Sym { value: to } }, ExprNode::Lit { value: crate::expr::Literal::Sym { value: from } }) =
                (&*to.node, &*from.node)
            else {
                return true;
            };
            let own = |name: &str| concern_direct_defs.as_ref().is_none_or(|direct| direct.contains(name));
            let eligible = |m: &MethodDef| {
                m.name.as_str() == from.as_str() && m.receiver == receiver && !m.name_span.is_synthetic() && m.name_span.start < start
            };
            let Some(source) = out.methods.iter().rposition(eligible) else {
                return true;
            };
            let loop_made = out.methods.iter().enumerate().any(|(at, m)| eligible(m) && from_eval.contains(&at));
            let existing = out.methods.iter().position(|m| m.name.as_str() == to.as_str() && m.receiver == receiver);
            // (not one this loop made: an earlier element's copy or `def` ran before this element's alias)
            let replaced_later = existing.is_some_and(|at| {
                let span = out.methods[at].name_span;
                !from_eval.contains(&at) && (span.is_synthetic() || span.start >= start)
            });
            if !own(from.as_str()) || loop_made || replaced_later {
                return true;
            }
            let mut copy = copy_aliased_method(&out.methods[source], to.as_str());
            copy.name_span = at_loop;
            // A loop's copy, as its `def`s are: a `def` of the name the string writes after it replaces it.
            match existing {
                Some(at) => {
                    out.methods[at] = copy;
                    if !from_eval.contains(&at) {
                        from_eval.push(at);
                    }
                    aliased_here.push((at, call.span.start));
                }
                None => {
                    from_eval.push(out.methods.len());
                    aliased_here.push((out.methods.len(), call.span.start));
                    out.methods.push(copy);
                }
            }
            false
        });
        out.unknown_calls.extend(unknown_calls.iter().map(|call| {
            let mut call = call.clone();
            if in_hook(call.span) {
                call.node.for_each_child_mut(&mut |child| hook_places.place(child));
                call.span = at_hook;
            } else {
                call.span = at_loop;
            }
            mark_constants(&mut call);
            call
        }));
        for mut method in methods {
            // (where the string writes it, before the span moves to the loop's)
            let written = method.name_span;
            mark_constants(&mut method.body);
            for param in &mut method.params {
                if let Some(default) = param.default.as_mut() {
                    mark_constants(default);
                }
            }
            // A `module ClassMethods` body's methods are the includer's class side, as its own `def`s are.
            if matches!(mode, DeclBodyMode::ClassMethods) && method.receiver == MethodReceiver::Instance {
                method.receiver = MethodReceiver::Class;
            }
            // At the loop: the carrier spans (`ingest_concern_class_method_spans`) name it, as they do the body's `def`s.
            // A hook's instance `def`s each at its own statement's place: the hook's `alias_method` copies the one above it (#2420).
            method.name_span = match in_hook(written) {
                true if method.receiver == MethodReceiver::Instance => {
                    Span { end, ..hook_places.at(written).unwrap_or(at_hook) }
                }
                true => at_hook,
                false => at_loop,
            };
            match out.methods.iter().position(|m| m.name == method.name && m.receiver == method.receiver) {
                // This string's `alias_method` ran last among its own statements that define the name: its copy
                // stands (#2410). One written after it (a `def`, a second `attr_reader` the walk folded) replaces it.
                Some(at)
                    if !in_hook(written)
                        && aliased_here.iter().any(|&(copied, alias_at)| {
                            copied == at && !definers.iter().any(|(name, def_at)| name.as_deref().is_none_or(|name| name == method.name.as_str()) && *def_at > alias_at)
                        }) => {}
                // A hook's `def` of a name the hook defined above stands beside it, as a body's own `included do` keeps
                // both: an `alias_method` between the two copies the first.
                Some(at) if in_hook(written) && in_hook_places(out.methods[at].name_span) => {
                    from_eval.push(out.methods.len());
                    out.methods.push(method);
                }
                // A later string's `def` replaces an earlier string's, as Ruby runs them in order.
                Some(at) if from_eval.contains(&at) => out.methods[at] = method,
                Some(_) => {}
                None => {
                    from_eval.push(out.methods.len());
                    out.methods.push(method);
                }
            }
        }
    }
    // What a `class_eval` loop's strings gave it is placed at the loop.
    out.note_late();
    out.finalize_classvars(&class_attributes, &class_attr_defaults, file)?;
    Ok(out)
}

/// `%w[uid info].each do |fetcher| class_eval <<-RUBY, __FILE__, __LINE__ + 1 … RUBY end` (OmniAuth's
/// `Strategy::ClassMethods`): the string once per element, its interpolations the loop's variable alone, as the class
/// body Ruby evaluates it in. The loop leaves the body; each string's source comes back to be walked as one.
// Not a loop over anything but a literal of Strings or Symbols, nor a string that reads anything else: the text is
// known now only then.
fn unroll_class_eval_loops<'pr>(statements: Vec<ruby_prism::Node<'pr>>) -> (Vec<ruby_prism::Node<'pr>>, Vec<((u32, u32), String)>) {
    let mut kept = Vec::with_capacity(statements.len());
    let mut evaled = Vec::new();
    let lists = class_attribute_lists(&statements);
    for s in statements {
        match class_eval_loop_sources(&s, &lists) {
            Some(sources) => {
                let at = (s.location().start_offset() as u32, s.location().end_offset() as u32);
                evaled.extend(sources.into_iter().map(|source| (at, source)));
            }
            None => kept.push(s),
        }
    }
    (kept, evaled)
}

/// Where each statement of a loop string's `included do` stands in the file (#2420). The string's own offsets are
/// not the file's, so the statements take one place each inside the loop's span, from its second character on: in
/// order, apart, and none the loop's own.
pub(super) struct LoopHookPlaces {
    /// The statements' offsets in the parsed text.
    statements: Vec<(u32, u32)>,
    hook: Span,
}

impl LoopHookPlaces {
    /// `text` is the string, wrapped in a class or bare; `hook` the loop's span from its second character on.
    fn of(text: &str, hook: Span) -> Self {
        let statements = super::prism::scope(|| {
            let parsed = super::prism::parse_silent(text.as_bytes());
            let root = parsed.node();
            let wrapper = root.as_program_node().and_then(|p| p.statements().body().iter().find_map(|s| s.as_class_node()));
            let block = match wrapper.filter(|_| text.starts_with("class RoundhouseClassEval\n")) {
                Some(class) => class.body().and_then(|body| included_block(&body)),
                None => included_block(&root),
            };
            block
                .and_then(|block| block.body())
                .map(flatten_statements)
                .unwrap_or_default()
                .iter()
                .map(|stmt| (stmt.location().start_offset() as u32, stmt.location().end_offset() as u32))
                .collect()
        })
        .0;
        LoopHookPlaces { statements, hook }
    }

    /// The place of the statement that holds `written`; none for more statements than the loop has characters.
    pub(super) fn at(&self, written: Span) -> Option<Span> {
        let index = self.statements.iter().position(|(start, end)| *start <= written.start && written.end <= *end)?;
        let start = self.hook.start + index as u32;
        (start + 1 < self.hook.end).then_some(Span { start, end: start + 1, ..self.hook })
    }

    pub(super) fn place(&self, e: &mut Expr) {
        if !e.span.is_synthetic() {
            e.span = self.at(e.span).unwrap_or(self.hook);
        }
        e.node.for_each_child_mut(&mut |child| self.place(child));
    }
}

/// The first `included do` written at the top of `body`.
fn included_block<'pr>(body: &ruby_prism::Node<'pr>) -> Option<ruby_prism::BlockNode<'pr>> {
    let statements = match body.as_program_node() {
        Some(program) => program.statements().body().iter().collect(),
        None => body.as_statements_node()?.body().iter().collect::<Vec<_>>(),
    };
    statements.iter().find_map(|stmt| {
        let call = stmt.as_call_node().filter(|c| super::util::on_self(c) && constant_id_str(&c.name()) == "included")?;
        call.block()?.as_block_node()
    })
}

/// Reads the `included do` a concern body's `class_eval` loop writes, where `stmt` is such a loop: `f` has the
/// block's node and its statements' places. The first element's only: ActiveSupport ignores the later ones.
pub(super) fn read_loop_hook<R>(
    stmt: &ruby_prism::Node<'_>,
    siblings: &[ruby_prism::Node<'_>],
    file: &str,
    f: impl FnOnce(&ruby_prism::BlockNode<'_>, &LoopHookPlaces) -> R,
) -> Option<R> {
    if constant_id_str(&stmt.as_call_node()?.name()) != "each" {
        return None;
    }
    let source = class_eval_loop_sources(stmt, &class_attribute_lists(siblings))?.into_iter().find(|source| string_writes_included_hook(source))?;
    let at = super::util::node_span(stmt, file);
    let places = LoopHookPlaces::of(&source, Span { start: at.start + 1, ..at });
    super::prism::scope(|| {
        let parsed = super::prism::parse_silent(source.as_bytes());
        included_block(&parsed.node()).map(|block| f(&block, &places))
    })
    .0
}

/// The offsets of the statements a wrapped `class_eval` string runs at its own top level, in the wrapped text: a
/// call the walk flattened out of a `class_methods do` or a nested module or class body is not one of them.
fn string_top_level_starts(wrapped: &str) -> Vec<u32> {
    super::prism::scope(|| {
        let parsed = super::prism::parse_silent(wrapped.as_bytes());
        let root = parsed.node();
        let Some(class) = root.as_program_node().and_then(|p| p.statements().body().iter().find_map(|s| s.as_class_node())) else {
            return Vec::new();
        };
        let Some(body) = class.body().and_then(|b| b.as_statements_node()) else { return Vec::new() };
        body.body().iter().map(|stmt| stmt.location().start_offset() as u32).collect()
    })
    .0
}

/// The instance-method names a wrapped `class_eval` string's own top-level statements define, each with the
/// statement's offset in the wrapped text: a `def`, an `attr_reader`/`attr_accessor`/`attr_writer`, an
/// `alias_method` or `alias`, a `define_method` of a literal name. A string can define one name more than once;
/// the walk keeps only one of them, so these say which ran last (#2410).
/// Where a string's top-level statements define names, by name: `None` where the statement may define any
/// name. Only the forms read here count as defining nothing else: a `def`, `alias`, accessor, `alias_method`
/// or `define_method` with names it can read, a constant write, and a visibility call on symbols. Any other
/// statement (`mattr_reader`, `delegate`, a block, a splat) is `None`, so a copy gives way to it, as on main.
///
/// A splat of a constant the string assigns (`attr_reader *READERS`) names what the walk read it as: the walk keeps
/// one it could not read among `LibraryClass::calls` (#2426).
fn string_top_level_definers(wrapped: &str, constants: &[(Symbol, Expr)], unknown_calls: &[Expr]) -> Vec<(Option<String>, u32)> {
    super::prism::scope(|| {
        let parsed = super::prism::parse_silent(wrapped.as_bytes());
        let root = parsed.node();
        let Some(class) = root.as_program_node().and_then(|p| p.statements().body().iter().find_map(|s| s.as_class_node())) else {
            return Vec::new();
        };
        let Some(body) = class.body() else { return Vec::new() };
        let mut out = Vec::new();
        // As the walk reads them: a met `with_minimum_ruby` gate's `def`s are the string's own.
        for stmt in inline_version_gates(inline_load_time_definers(flatten_statements(body))) {
            let at = stmt.location().start_offset() as u32;
            if let Some(def) = visibility::definition(&stmt) {
                if def.receiver().is_none() {
                    out.push((Some(constant_id_str(&def.name()).to_string()), at));
                }
            } else if let Some(alias) = stmt.as_alias_method_node() {
                out.push((alias_keyword_name(&alias.new_name()), at));
            } else if let Some(call) = stmt.as_call_node()
                && call.receiver().is_none_or(|r| r.as_self_node().is_some())
            {
                let args: Vec<_> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
                match call.name().as_slice() {
                    b"attr_reader" | b"attr_accessor" | b"attr_writer" => {
                        let (reader, writer) = match call.name().as_slice() {
                            b"attr_reader" => (true, false),
                            b"attr_writer" => (false, true),
                            _ => (true, true),
                        };
                        // A name this can't read (`attr_reader *READERS`) may be any of them: the walk's
                        // method replaces the copy, as on main.
                        let read = !unknown_calls.iter().any(|call| call.span.start == at);
                        let splatted = |arg: &ruby_prism::Node<'_>| {
                            let constant = arg.as_splat_node()?.expression()?.as_constant_read_node()?;
                            let name = constant_id_str(&constant.name()).to_string();
                            // The value it has at this statement, not one the string assigns below.
                            let held = constants.iter().rev().find(|(n, value)| n.as_str() == name && value.span.start < at)?;
                            literal_symbols(&held.1).filter(|_| read)
                        };
                        if args.iter().any(|arg| symbol_value(arg).is_none() && splatted(arg).is_none()) {
                            out.push((None, at));
                        }
                        let names = args.iter().flat_map(|arg| match symbol_value(arg) {
                            Some(name) => vec![name],
                            None => splatted(arg).unwrap_or_default().iter().map(|n| n.to_string()).collect(),
                        });
                        for name in names {
                            if reader {
                                out.push((Some(name.clone()), at));
                            }
                            if writer {
                                out.push((Some(format!("{name}=")), at));
                            }
                        }
                    }
                    b"alias_method" | b"define_method" => out.push((args.first().and_then(symbol_value), at)),
                    b"private" | b"public" | b"protected" if args.iter().all(|arg| arg.as_symbol_node().is_some()) => {}
                    _ => out.push((None, at)),
                }
            } else if stmt.as_constant_write_node().is_none() {
                out.push((None, at));
            }
        }
        out
    })
    .0
}

/// Whether a `class_eval` string writes an `included do` at its own top level: a receiverless `included` call with a
/// block, as the decl walk reads the string's hook. A `def included_items`, `def self.included(base)` or the word in
/// a string is not one.
fn string_writes_included_hook(source: &str) -> bool {
    super::prism::scope(|| {
        let parsed = super::prism::parse_silent(source.as_bytes());
        let root = parsed.node();
        let Some(program) = root.as_program_node() else { return false };
        program.statements().body().iter().any(|stmt| {
            stmt.as_call_node().is_some_and(|call| {
                super::util::on_self(&call) && constant_id_str(&call.name()) == "included" && call.block().is_some_and(|b| b.as_block_node().is_some())
            })
        })
    })
    .0
}

/// Whether a module body extends ActiveSupport::Concern and runs a `class_eval` loop `unroll_class_eval_loops`
/// evaluates: the loop's string runs in the concern, and an `included do` it writes is the concern's hook (#2278),
/// so the module is kept although it writes no `def` of its own. A plain module is where the string includes a module.
pub(super) fn concern_body_evaluates_class_eval_loop(statements: &[ruby_prism::Node<'_>]) -> bool {
    let extends_concern = statements.iter().any(|stmt| {
        stmt.as_call_node().is_some_and(|call| {
            call.receiver().is_none_or(|r| r.as_self_node().is_some())
                && constant_id_str(&call.name()) == "extend"
                && call.arguments().is_some_and(|args| {
                    args.arguments().iter().any(|arg| constant_path_of(&arg).is_some_and(|path| path.join("::") == "ActiveSupport::Concern"))
                })
        })
    });
    let lists = class_attribute_lists(statements);
    let includes = |source: &String| {
        let parsed = super::prism::parse_silent(source.as_bytes());
        parsed.node().as_program_node().is_some_and(|p| {
            p.statements().body().iter().any(|s| s.as_call_node().is_some_and(|c| super::util::on_self(&c) && constant_id_str(&c.name()) == "include"))
        })
    };
    statements.iter().any(|stmt| class_eval_loop_sources(stmt, &lists).is_some_and(|sources| extends_concern || super::prism::scope(|| sources.iter().any(includes)).0))
}

/// Rails 8's `FormBuilder.field_helpers`, also the list without a lockfile; Rails 7 spells two of them
/// `text_area`/`check_box`, which 8 keeps as aliases of `textarea`/`checkbox`.
pub(crate) const FORM_BUILDER_FIELD_HELPERS: [&str; 24] = [
    "fields_for", "fields", "label", "text_field", "password_field", "hidden_field", "file_field", "textarea", "checkbox",
    "radio_button", "color_field", "search_field", "telephone_field", "phone_field", "date_field", "time_field",
    "datetime_field", "datetime_local_field", "month_field", "week_field", "url_field", "email_field", "number_field",
    "range_field",
];

fn form_builder_field_helpers() -> Vec<String> {
    let rails7 = ACTIONVIEW_MAJOR.with(|m| m.get()).is_some_and(|major| major < 8);
    FORM_BUILDER_FIELD_HELPERS
        .iter()
        .map(|h| match *h {
            "textarea" if rails7 => "text_area".to_string(),
            "checkbox" if rails7 => "check_box".to_string(),
            other => other.to_string(),
        })
        .collect()
}

/// The literal list a node names: an Array of Strings or Symbols, a FormBuilder's `field_helpers` (unless the class
/// defines its own), or one list less another (`field_helpers - [:label]`, maybe's `StyledFormBuilder`). Each name
/// keeps whether it was a Symbol, as `Array#-` compares by `eql?`.
fn static_name_list(node: &ruby_prism::Node<'_>, framework_helpers: bool) -> Option<Vec<(bool, String)>> {
    if let Some(array) = node.as_array_node() {
        return array
            .elements()
            .iter()
            .map(|e| {
                e.as_string_node()
                    .map(|n| (false, String::from_utf8_lossy(n.unescaped()).into_owned()))
                    .or_else(|| e.as_symbol_node().map(|n| (true, String::from_utf8_lossy(n.unescaped()).into_owned())))
            })
            .collect();
    }
    let call = node.as_call_node()?;
    let name = constant_id_str(&call.name());
    if name == "field_helpers" && framework_helpers && call.receiver().is_none() && call.arguments().is_none() && call.block().is_none() {
        return Some(form_builder_field_helpers().into_iter().map(|s| (true, s)).collect());
    }
    if name == "-" {
        let left = static_name_list(&call.receiver()?, framework_helpers)?;
        let args: Vec<_> = call.arguments()?.arguments().iter().collect();
        let [right] = args.as_slice() else { return None };
        let right = static_name_list(right, framework_helpers)?;
        return Some(left.into_iter().filter(|n| !right.contains(n)).collect());
    }
    None
}

/// `class_attribute :text_field_helpers, default: field_helpers - [...]`: the attributes whose default is a literal
/// list, which a loop over the reader (`text_field_helpers.each`) walks as the body loads.
// Not an attribute declared twice, written (`self.x =`), handed to any call but `each`, or given a reader of the
// class's own: the loop would then read another list than the default.
/// `self`, or `(self)`: the parentheses change nothing about the receiver.
fn is_self(node: &ruby_prism::Node<'_>) -> bool {
    if node.as_self_node().is_some() {
        return true;
    }
    let Some(parens) = node.as_parentheses_node() else { return false };
    let Some(body) = parens.body() else { return false };
    let inner = flatten_statements(body);
    matches!(inner.as_slice(), [only] if is_self(only))
}

fn class_attribute_lists(statements: &[ruby_prism::Node<'_>]) -> HashMap<String, Vec<String>> {
    let mut declared: HashMap<String, Option<Vec<(bool, String)>>> = HashMap::default();
    let mut redefined: HashSet<String> = HashSet::default();
    let writes_field_helpers = |s: &ruby_prism::Node<'_>| {
        s.as_call_node().is_some_and(|c| constant_id_str(&c.name()) == "field_helpers=")
            || s.as_call_operator_write_node().is_some_and(|w| constant_id_str(&w.read_name()) == "field_helpers")
            || s.as_call_or_write_node().is_some_and(|w| constant_id_str(&w.read_name()) == "field_helpers")
    };
    let framework_helpers = !statements.iter().any(|s| {
        s.as_def_node().is_some_and(|d| constant_id_str(&d.name()) == "field_helpers")
            || writes_field_helpers(s)
            || s.as_call_node().is_some_and(|c| {
                c.receiver().is_none()
                    && matches!(constant_id_str(&c.name()).as_ref(), "class_attribute" | "cattr_accessor" | "cattr_reader")
                    && c.arguments().is_some_and(|a| a.arguments().iter().any(|a| a.as_symbol_node().is_some_and(|n| n.unescaped() == b"field_helpers")))
            })
    });
    fn note_uses(node: &ruby_prism::Node<'_>, redefined: &mut HashSet<String>) {
        // `self.list += [:x]`, `||=` and `&&=` write the attribute too, though they are no CallNode.
        // Not only `self`: a local may hold the class (`owner = self`); a constant names another one.
        let own = |r: Option<ruby_prism::Node<'_>>| r.is_none_or(|r| r.as_constant_read_node().is_none() && r.as_constant_path_node().is_none());
        if let Some(name) = node.as_call_operator_write_node().filter(|w| own(w.receiver())).map(|w| w.read_name())
            .or_else(|| node.as_call_or_write_node().filter(|w| own(w.receiver())).map(|w| w.read_name()))
            .or_else(|| node.as_call_and_write_node().filter(|w| own(w.receiver())).map(|w| w.read_name()))
        {
            redefined.insert(constant_id_str(&name).to_string());
            return;
        }
        let Some(call) = node.as_call_node() else { return };
        let name = constant_id_str(&call.name()).to_string();
        if let Some(attr) = name.strip_suffix('=')
            && call.receiver().is_some_and(|r| r.as_self_node().is_some())
        {
            redefined.insert(attr.to_string());
        }
        if let Some(reader) = call.receiver().and_then(|r| r.as_call_node())
            && reader.receiver().is_none_or(|r| r.as_self_node().is_some())
            && reader.arguments().is_none()
            && (name != "each" || reader.receiver().is_some())
        {
            redefined.insert(constant_id_str(&reader.name()).to_string());
        }
    }
    // Not a write's list for a loop before it, which ran over the list as it was then.
    let mut walked: HashSet<String> = HashSet::default();
    for s in statements {
        if let Some(def) = s.as_def_node() {
            redefined.insert(constant_id_str(&def.name()).trim_end_matches('=').to_string());
            continue;
        }
        if let Some(call) = s.as_call_node()
            && constant_id_str(&call.name()) == "each"
            && let Some(reader) = call.receiver().and_then(|r| r.as_call_node())
            && reader.receiver().is_none()
            && reader.arguments().is_none()
        {
            walked.insert(constant_id_str(&reader.name()).to_string());
        }
        // `self.list += [:x]` / `-= [:x]` with a literal list changes the list the later loop walks, as the body runs.
        if let Some(write) = s.as_call_operator_write_node()
            && write.receiver().is_some_and(|r| is_self(&r))
            && let Some(Some(list)) = declared.get_mut(&*constant_id_str(&write.read_name()))
            && let Some(right) = static_name_list(&write.value(), framework_helpers)
        {
            // Not applied after the loop walked the list: that loop ran over the list as it was.
            if walked.contains(&*constant_id_str(&write.read_name())) && matches!(&*constant_id_str(&write.binary_operator()), "+" | "-") {
                continue;
            }
            match &*constant_id_str(&write.binary_operator()) {
                "+" => {
                    list.extend(right);
                    continue;
                }
                "-" => {
                    list.retain(|n| !right.contains(n));
                    continue;
                }
                _ => {}
            }
        }
        note_uses(s, &mut redefined);
        let Some(call) = s.as_call_node() else { continue };
        if call.receiver().is_some() {
            continue;
        }
        let Some(args) = call.arguments() else { continue };
        let args: Vec<_> = args.arguments().iter().collect();
        if constant_id_str(&call.name()) != "class_attribute" {
            for a in &args {
                if let Some(name) = a.as_symbol_node() {
                    redefined.insert(String::from_utf8_lossy(name.unescaped()).into_owned());
                }
            }
            continue;
        }
        let default = args.iter().find_map(|a| a.as_keyword_hash_node()).and_then(|options| {
            options.elements().iter().find_map(|e| {
                let pair = e.as_assoc_node()?;
                let key = pair.key().as_symbol_node()?;
                (key.unescaped() == b"default").then(|| pair.value())
            })
        });
        let list = default.as_ref().and_then(|d| static_name_list(d, framework_helpers));
        for name in args.iter().filter_map(|a| a.as_symbol_node()) {
            let name = String::from_utf8_lossy(name.unescaped()).into_owned();
            if declared.insert(name.clone(), list.clone()).is_some() {
                redefined.insert(name);
            }
        }
    }
    declared
        .into_iter()
        .filter(|(name, _)| !redefined.contains(name))
        .filter_map(|(name, list)| Some((name, list?.into_iter().map(|(_, n)| n).collect())))
        .collect()
}

/// The strings a `class_eval` loop [`unroll_class_eval_loops`] unrolls evaluates, one per element.
fn class_eval_loop_sources(s: &ruby_prism::Node<'_>, lists: &HashMap<String, Vec<String>>) -> Option<Vec<String>> {
    let unrolled = |s: &ruby_prism::Node<'_>| -> Option<Vec<String>> {
        let call = s.as_call_node()?;
        if constant_id_str(&call.name()) != "each" || call.arguments().is_some() {
            return None;
        }
        let receiver = call.receiver()?;
        let elements: Vec<String> = match receiver.as_call_node() {
            Some(reader) if reader.receiver().is_none() && reader.arguments().is_none() && reader.block().is_none() => {
                lists.get(&*constant_id_str(&reader.name()))?.clone()
            }
            _ => receiver
                .as_array_node()
                .and_then(|_| static_name_list(&receiver, false))?
                .into_iter()
                .map(|(_, n)| n)
                .collect(),
        };
        let block = call.block()?.as_block_node()?;
        let params: Vec<_> = block.parameters()?.as_block_parameters_node()?.parameters()?.requireds().iter().collect();
        let [param] = params.as_slice() else { return None };
        let var = constant_id_str(&param.as_required_parameter_node()?.name()).to_string();
        let inner = flatten_statements(block.body()?);
        let [eval] = inner.as_slice() else { return None };
        let eval = eval.as_call_node()?;
        if !matches!(constant_id_str(&eval.name()).as_ref(), "class_eval" | "module_eval")
            || eval.receiver().is_some_and(|r| r.as_self_node().is_none())
            || eval.block().is_some()
        {
            return None;
        }
        let args: Vec<_> = eval.arguments()?.arguments().iter().collect();
        let template = args.first()?;
        // The pieces of the string, with `None` where the loop's variable goes.
        let mut pieces: Vec<Option<String>> = Vec::new();
        if let Some(plain) = template.as_string_node() {
            pieces.push(Some(String::from_utf8_lossy(plain.unescaped()).into_owned()));
        } else {
            for part in template.as_interpolated_string_node()?.parts().iter() {
                if let Some(text) = part.as_string_node() {
                    pieces.push(Some(String::from_utf8_lossy(text.unescaped()).into_owned()));
                    continue;
                }
                let embedded = part.as_embedded_statements_node()?;
                let stmts: Vec<_> = embedded.statements()?.body().iter().collect();
                let [read] = stmts.as_slice() else { return None };
                if read.as_local_variable_read_node().is_none_or(|r| constant_id_str(&r.name()) != var) {
                    return None;
                }
                pieces.push(None);
            }
        }
        Some(elements.iter().map(|el| pieces.iter().map(|p| p.clone().unwrap_or_else(|| el.clone())).collect()).collect())
    };
    unrolled(s)
}

/// Outcome of claiming a library-class `mattr_*` / `cattr_*` declaration.
enum LibraryMattrClaim {
    /// No `default:` / block — expand accessors and nil-seed.
    Plain,
    /// Representable `default:` / block — expand and seed that value.
    Default(Expr),
    /// Options we do not model (splats, `instance_*`, uningestible
    /// defaults). Leave the call in `LibraryClass::calls` rather than nil-seed
    /// over a dropped value.
    Unmodeled,
}

/// Parse a library-class `mattr_*` / `cattr_*` `default:` / block.
fn library_mattr_claim(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
) -> IngestResult<LibraryMattrClaim> {
    let mut default: Option<Expr> = None;
    let mut other_kwargs = false;
    let mut unmodeled = false;
    if let Some(args) = call.arguments() {
        for arg in args.arguments().iter() {
            if symbol_value(&arg).is_some() {
                continue;
            }
            if let Some(hash) = arg.as_keyword_hash_node() {
                for element in hash.elements().iter() {
                    let Some(assoc) = element.as_assoc_node() else {
                        unmodeled = true;
                        break;
                    };
                    match symbol_value(&assoc.key()).as_deref() {
                        Some("default") if default.is_none() => {
                            // Strict top-level + nested survey recovery:
                            // recursive `ingest_expr` can still substitute
                            // nil under survey — reject if the collector grew.
                            let before = super::survey::recorded().len();
                            match ingest_expr_strict(&assoc.value(), file) {
                                Ok(expr)
                                    if !super::survey::is_active()
                                        || super::survey::recorded().len() == before =>
                                {
                                    default = Some(expr);
                                }
                                Ok(_) => unmodeled = true,
                                Err(err) => {
                                    if super::survey::is_active() {
                                        super::survey::record(&err);
                                    }
                                    unmodeled = true;
                                }
                            }
                        }
                        Some("default") => unmodeled = true,
                        // Not another option: these only leave the instance copies out, which
                        // `mattr_instance_options` reads (view_component's `mattr_accessor :cache, instance_reader:
                        // false, instance_accessor: false do Set.new end`).
                        Some("instance_reader" | "instance_writer" | "instance_accessor") if assoc.value().as_false_node().is_some() => {}
                        // Other options are ignored when no default is claimed; mixed with `default:` they would
                        // silently drop half the declaration.
                        _ => other_kwargs = true,
                    }
                }
                continue;
            }
            unmodeled = true;
        }
    }
    if let Some(block) = call.block() {
        let Some(block_node) = block.as_block_node() else {
            return Ok(LibraryMattrClaim::Unmodeled);
        };
        if block_node.parameters().is_some() || default.is_some() {
            return Ok(LibraryMattrClaim::Unmodeled);
        }
        let Some(body) = block_node.body() else {
            return Ok(LibraryMattrClaim::Unmodeled);
        };
        let before = super::survey::recorded().len();
        match ingest_expr_strict(&body, file) {
            Ok(expr)
                if !super::survey::is_active()
                    || super::survey::recorded().len() == before =>
            {
                default = Some(expr);
            }
            Ok(_) => return Ok(LibraryMattrClaim::Unmodeled),
            Err(err) => {
                if super::survey::is_active() {
                    super::survey::record(&err);
                }
                return Ok(LibraryMattrClaim::Unmodeled);
            }
        }
    }
    if unmodeled || (default.is_some() && other_kwargs) {
        return Ok(LibraryMattrClaim::Unmodeled);
    }
    // Other kwargs without a default stay expanded (pre-existing library
    // surface); only a claimed default forces the unmodeled gate above.
    Ok(match default {
        Some(expr) => LibraryMattrClaim::Default(expr),
        None => LibraryMattrClaim::Plain,
    })
}

/// For `alias_method :new, :old`: the new name, and the index of the
/// last `old` already walked on the same side (instance, or class inside
/// `class << self`). None when either name is not a literal symbol or
/// the body has not defined `old`.
pub(super) fn alias_keyword_name(node: &ruby_prism::Node<'_>) -> Option<String> {
    if let Some(symbol) = symbol_value(node) {
        return Some(symbol);
    }
    node.as_call_node()
        .filter(|call| call.receiver().is_none() && call.arguments().is_none())
        .map(|call| constant_id_str(&call.name()).to_string())
}

/// The new name an `alias_method` call gives, and where in `methods` the method it copies stands.
/// `promoted` are the positions `extend self` keeps in class-method form alone: instance methods in Ruby, so an
/// instance alias copies one.
pub(super) fn alias_source(
    call: &ruby_prism::CallNode<'_>,
    methods: &[MethodDef],
    class_side: bool,
    promoted: &[usize],
) -> Option<(String, usize)> {
    let args: Vec<String> =
        call.arguments()?.arguments().iter().filter_map(|a| super::util::symbol_or_string_value(&a)).collect();
    let [to, from] = args.as_slice() else { return None };
    let receiver = if class_side { MethodReceiver::Class } else { MethodReceiver::Instance };
    let source = alias_source_named(from, methods, receiver, promoted)?;
    Some((to.clone(), source))
}

/// The last definition of `from` an alias on the `receiver` side copies (`alias_source`).
fn alias_source_named(from: &str, methods: &[MethodDef], receiver: MethodReceiver, promoted: &[usize]) -> Option<usize> {
    (0..methods.len()).rev().find(|at| {
        methods[*at].name.as_str() == from && (methods[*at].receiver == receiver || promoted.contains(at))
    })
}

fn queue_alias_class_copy(methods: &mut Vec<MethodDef>, copy: &MethodDef, extend_self_promoted: &[usize], extend_self_copies: &mut Vec<MethodDef>) {
    admit_class_copy(methods, class_side_copy(copy), extend_self_promoted, extend_self_copies);
}

/// The class-side form `extend self` gives an instance method written after the line.
fn admit_class_copy(methods: &mut Vec<MethodDef>, copy: MethodDef, extend_self_promoted: &[usize], extend_self_copies: &mut Vec<MethodDef>) {
    // Not queued behind a def below `extend self` of the name, whose class form the final filter would keep as an explicit `def self.`; nor written over it, which a source-ordered `BEFORE = target` between the two still calls.
    if extend_self_promoted.iter().any(|at| methods[*at].name == copy.name) {
        methods.push(copy);
    } else {
        extend_self_copies.push(copy);
    }
}

fn place_accessor(
    methods: &mut Vec<MethodDef>,
    method: MethodDef,
    extend_self_ahead: bool,
    extend_self_promoted: &[usize],
    extend_self_copies: &mut Vec<MethodDef>,
) {
    let existing = methods.iter().rposition(|e| e.name == method.name && e.receiver == method.receiver);
    let queue_copy = extend_self_ahead && method.receiver == MethodReceiver::Instance;
    match existing {
        None => {
            if queue_copy {
                extend_self_copies.retain(|copy| copy.name != method.name);
                admit_class_copy(methods, class_side_copy(&method), extend_self_promoted, extend_self_copies);
            }
            methods.push(method);
        }
        // Not skipped after a real `def`: Ruby's `attr_reader` replaces it. Nor replaced in place: a source-ordered body can call the def between the two (`BEFORE = x`), and `module_function :name` already copied it, so both stay and the later one wins. An accessor half, or a def below `extend self` kept in its class-method form alone, keeps the earlier walk.
        Some(idx) if methods[idx].kind == crate::dialect::AccessorKind::Method && !extend_self_promoted.contains(&idx) => {
            if queue_copy {
                admit_class_copy(methods, class_side_copy(&method), extend_self_promoted, extend_self_copies);
            }
            methods.push(method);
        }
        Some(_) => {}
    }
}

/// The class-method form `extend self` gives an instance method, beside the instance form.
fn class_side_copy(method: &MethodDef) -> MethodDef {
    let mut copy = method.clone();
    copy.receiver = MethodReceiver::Class;
    copy
}

/// The method an `alias` or `alias_method` copies: `source` under
/// `new_name`. Callers keep their own rules for which definition is
/// eligible, and for the alias span and visibility. A body that calls
/// `super` is still copied; model ingest refuses that case first,
/// because a renamed copy would reach its own super method.
/// Methods every Ruby object answers (Ruby 4.0.7's `Object` / `Kernel`
/// public instance methods), which an `alias` may name without the class
/// defining them. Each has a row in `tests/alias_builtin.rs`.
/// Each with its parameters and the call's arguments, the builtin's own
/// arity (`Object.instance_method(:to_s).arity` is 0, so `label(1)`
/// raises as `to_s(1)` does).
pub(crate) const OBJECT_BUILTINS: &[(&str, &str, &str)] = &[
    ("send", "*args, &block", "*args, &block"),
    ("public_send", "*args, &block", "*args, &block"),
    ("__send__", "*args, &block", "*args, &block"),
    ("to_s", "", ""),
    ("inspect", "", ""),
    ("class", "", ""),
    ("itself", "", ""),
    ("object_id", "", ""),
    ("hash", "", ""),
    ("frozen?", "", ""),
    ("nil?", "", ""),
    ("equal?", "other", "other"),
    ("is_a?", "klass", "klass"),
    ("kind_of?", "klass", "klass"),
    ("instance_of?", "klass", "klass"),
    ("respond_to?", "name, include_all = false", "name, include_all"),
];

/// Whether a synthesized builtin alias's call is in `e` (`BUILTIN_ALIAS`).
/// The builtin a `builtin_alias_method` copy calls: the alias's original.
fn builtin_delegate_target(e: &Expr) -> Option<String> {
    if e.decisions & crate::expr::BUILTIN_ALIAS != 0
        && let crate::expr::ExprNode::Send { method, .. } = &*e.node
    {
        return Some(method.as_str().to_string());
    }
    let mut found = None;
    e.node.for_each_child(&mut |c| {
        if found.is_none() {
            found = builtin_delegate_target(c);
        }
    });
    found
}

fn delegates_to_builtin(e: &Expr) -> bool {
    if e.decisions & crate::expr::BUILTIN_ALIAS != 0 {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || delegates_to_builtin(c));
    found
}

/// `alias to from` for a builtin `from`: `def to(<params>) =
/// self.from(<args>)` with the builtin's own arity, every span the alias's,
/// and the call marked `BUILTIN_ALIAS`. Through the `send` family, keyword
/// arguments reach the target as a trailing Hash (library methods do not
/// keep `**`/`...`).
pub(crate) const COMPARABLE_METHODS: &[(&str, &str, &str)] = &[
    ("==", "other", "other"),
    ("<", "other", "other"),
    ("<=", "other", "other"),
    (">", "other", "other"),
    (">=", "other", "other"),
    ("between?", "min, max", "min, max"),
    ("clamp", "*args", "*args"),
];

/// The names an `attr_reader` / `attr_accessor` of these statements declares, with literal Symbol arguments.
fn block_attr_readers(stmts: &[ruby_prism::Node<'_>]) -> crate::det::HashSet<String> {
    let mut out = crate::det::HashSet::default();
    for stmt in stmts {
        let Some(call) = stmt.as_call_node() else { continue };
        if call.receiver().is_some() || !matches!(constant_id_str(&call.name()), "attr_reader" | "attr_accessor") {
            continue;
        }
        for arg in call.arguments().into_iter().flat_map(|a| a.arguments().iter()) {
            if let Some(sym) = arg.as_symbol_node() {
                out.insert(String::from_utf8_lossy(sym.unescaped()).into_owned());
            }
        }
    }
    out
}

/// The readers an `alias` of the same block names: only those are hoisted with it, so every other `attr_reader` stays
/// as the includer's own call.
fn block_alias_targets(stmts: &[ruby_prism::Node<'_>], readers: &crate::det::HashSet<String>) -> crate::det::HashSet<String> {
    // The method each name is bound to at each alias, in source order: an alias copies what is current there, so a
    // `def` of the name between the reader and the alias (or any `def` of it in the block) is not the reader.
    let mut bound: crate::det::HashMap<String, bool> = Default::default();
    let mut redefined: crate::det::HashSet<String> = Default::default();
    let mut out = crate::det::HashSet::default();
    for stmt in stmts {
        if let Some(def) = visibility::definition(stmt).map(|d| d.as_node()).as_ref().unwrap_or(stmt).as_def_node() {
            let name = constant_id_str(&def.name()).to_string();
            bound.insert(name.clone(), false);
            redefined.insert(name);
        } else if let Some(call) = stmt.as_call_node()
            && call.receiver().is_none()
            && matches!(constant_id_str(&call.name()), "attr_reader" | "attr_accessor")
        {
            for name in call.arguments().into_iter().flat_map(|a| a.arguments().iter()).filter_map(|a| a.as_symbol_node()) {
                bound.insert(String::from_utf8_lossy(name.unescaped()).into_owned(), true);
            }
        } else if let Some(alias) = stmt.as_alias_method_node()
            && let Some(from) = alias_keyword_name(&alias.old_name())
            && readers.contains(&from)
            && bound.get(&from).copied().unwrap_or(false)
        {
            out.insert(from);
        }
    }
    // Not a reader the block also defines by `def`: hoisting the reader would move it past that definition.
    out.retain(|name| !redefined.contains(name));
    out
}

/// An `attr_reader` (not `attr_accessor`, whose writer stays the includer's) every name of which an alias targets.
fn hoisted_alias_target(stmt: &ruby_prism::Node<'_>, targets: &crate::det::HashSet<String>) -> bool {
    let Some(call) = stmt.as_call_node() else { return false };
    if call.receiver().is_some() || constant_id_str(&call.name()) != "attr_reader" {
        return false;
    }
    let names: Vec<String> = call
        .arguments()
        .into_iter()
        .flat_map(|a| a.arguments().iter())
        .map(|a| a.as_symbol_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned()))
        .collect::<Option<_>>()
        .unwrap_or_default();
    !names.is_empty() && names.iter().all(|n| targets.contains(n))
}

/// `alias to from` of an attribute reader: a reader of the same ivar under the new name.
fn reader_alias_method(to: &str, from: &str, owner: &ClassId, file: &str, span: Span) -> IngestResult<MethodDef> {
    let source = format!("def {to}\n  @{from}\nend\n");
    let parsed = super::prism::parse_silent(source.as_bytes());
    let def = parsed
        .node()
        .as_program_node()
        .and_then(|program| program.statements().body().iter().next())
        .and_then(|stmt| stmt.as_def_node())
        .ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "alias names a reader this block has not declared".into() })?;
    let mut method = ingest_library_method(&def, owner, file)?;
    method.name_span = span;
    fn respan(e: &mut Expr, span: Span) {
        e.span = span;
        e.node.for_each_child_mut(&mut |c| respan(c, span));
    }
    respan(&mut method.body, span);
    Ok(method)
}

fn builtin_alias_method(to: &str, from: &str, owner: &ClassId, file: &str, span: Span) -> IngestResult<MethodDef> {
    mixin_alias_method(to, from, OBJECT_BUILTINS, owner, file, span)
}

fn mixin_alias_method(to: &str, from: &str, table: &[(&str, &str, &str)], owner: &ClassId, file: &str, span: Span) -> IngestResult<MethodDef> {
    let (_, params, args) = table.iter().find(|(name, _, _)| *name == from).expect("a builtin");
    // `self.`: a bare `class(…)` is the keyword.
    let source = format!("def {to}({params})\n  self.{from}({args})\nend\n");
    let parsed = super::prism::parse_silent(source.as_bytes());
    let def = parsed
        .node()
        .as_program_node()
        .and_then(|program| program.statements().body().iter().next())
        .and_then(|stmt| stmt.as_def_node())
        .ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "alias names a method this body has not defined".into() })?;
    let mut method = ingest_library_method(&def, owner, file)?;
    method.name_span = span;
    fn respan(e: &mut Expr, span: Span, from: &str) {
        e.span = span;
        if let crate::expr::ExprNode::Send { method, .. } = &*e.node
            && method.as_str() == from
        {
            e.decisions |= crate::expr::BUILTIN_ALIAS;
        }
        e.node.for_each_child_mut(&mut |c| respan(c, span, from));
    }
    respan(&mut method.body, span, from);
    Ok(method)
}

pub(crate) fn copy_aliased_method(source: &MethodDef, new_name: &str) -> MethodDef {
    let mut copy = source.clone();
    copy.name = Symbol::from(new_name);
    copy
}

/// Synthesize `def <name>; @<name>; end` (instance receiver) or
/// `def self.<name>; @<name>; end` (class receiver).
pub(crate) fn synth_attr_reader(owner: &ClassId, name: &Symbol, receiver: MethodReceiver) -> MethodDef {
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Ivar { name: name.clone() },
    );
    MethodDef {
        name_span: crate::span::Span::synthetic(),
        name: name.clone(),
        receiver,
        visibility: crate::dialect::MethodVisibility::Public,
        params: Vec::new(),
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: crate::dialect::AccessorKind::AttributeReader,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// Class-variable name for a `mattr_*` / `cattr_*` attribute (`@@channel`).
pub(crate) fn mattr_cvar_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("@@{}", attr.as_str()))
}

/// Rails `mattr_*` / `cattr_*` seed: `@@attr = <value>`.
pub(crate) fn mattr_seed(attr: &Symbol, value: Expr) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var {
                id: VarId(0),
                name: mattr_cvar_name(attr),
            },
            value,
        },
    )
}

/// Rails `mattr_*` / `cattr_*` nil seed: `@@attr = nil` only when the
/// class variable is not already defined. Matches
/// `Module#mattr_reader`'s `class_variable_set` guard so a subclass
/// redeclaration does not wipe an inherited value.
///
/// Uses `defined?(@@attr)` (not bare `class_variable_defined?`) so the
/// class-body seed types cleanly without a Module-protocol receiver.
pub(crate) fn mattr_nil_seed(attr: &Symbol) -> Expr {
    let span = Span::synthetic();
    let cvar = mattr_cvar_name(attr);
    let assign = mattr_seed(
        attr,
        Expr::new(
            span,
            ExprNode::Lit {
                value: Literal::Nil,
            },
        ),
    );
    let defined = Expr::new(
        span,
        ExprNode::Defined {
            operand: Expr::new(
                span,
                ExprNode::Var {
                    id: VarId(0),
                    name: cvar,
                },
            ),
        },
    );
    Expr::new(
        span,
        ExprNode::If {
            cond: defined,
            then_branch: Expr::new(span, ExprNode::Lit { value: Literal::Nil }),
            else_branch: assign,
        },
    )
}

/// `def self.<name>; @@<name>; end` — Rails mattr/cattr class reader
/// (shared across the inheritance hierarchy).
pub(crate) fn synth_mattr_reader(owner: &ClassId, name: &Symbol, receiver: MethodReceiver) -> MethodDef {
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Var {
            id: VarId(0),
            name: mattr_cvar_name(name),
        },
    );
    MethodDef {
        name_span: Span::synthetic(),
        name: name.clone(),
        receiver,
        visibility: crate::dialect::MethodVisibility::Public,
        params: Vec::new(),
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: crate::dialect::AccessorKind::AttributeReader,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// The `ruby2_keywords(...)` call of `ruby2_keywords(...) if respond_to?(:ruby2_keywords, true)`.
fn ruby2_keywords_guarded<'pr>(statement: &Node<'pr>) -> Option<Node<'pr>> {
    let branch = statement.as_if_node()?;
    if branch.subsequent().is_some() {
        return None;
    }
    let guard = branch.predicate().as_call_node()?;
    let asks = constant_id_str(&guard.name()) == "respond_to?"
        && guard.receiver().is_none()
        && guard.arguments().is_some_and(|a| {
            // Not `respond_to?(:ruby2_keywords)` alone: without `true` it skips the private method, and the branch never runs.
            let args: Vec<_> = a.arguments().iter().collect();
            matches!(args.as_slice(), [name, all] if name.as_symbol_node().is_some_and(|s| s.unescaped() == b"ruby2_keywords") && all.as_true_node().is_some())
        });
    if !asks {
        return None;
    }
    let mut body: Vec<Node<'pr>> = branch.statements()?.body().iter().collect();
    if body.len() != 1 {
        return None;
    }
    let only = body.remove(0);
    let call = only.as_call_node()?;
    (constant_id_str(&call.name()) == "ruby2_keywords" && call.receiver().is_none()).then_some(only)
}

/// Whether a `mattr_*` keeps its instance reader and writer: Rails leaves them out for `instance_accessor: false`, and
/// each for its own `instance_reader: false` / `instance_writer: false`.
fn mattr_instance_options(call: &ruby_prism::CallNode<'_>) -> (bool, bool) {
    let (mut reader, mut writer) = (true, true);
    for arg in call.arguments().iter().flat_map(|a| a.arguments().iter()) {
        let Some(hash) = arg.as_keyword_hash_node() else { continue };
        for element in hash.elements().iter() {
            let Some(assoc) = element.as_assoc_node() else { continue };
            if assoc.value().as_false_node().is_none() {
                continue;
            }
            match symbol_value(&assoc.key()).as_deref() {
                Some("instance_accessor") => (reader, writer) = (false, false),
                Some("instance_reader") => reader = false,
                Some("instance_writer") => writer = false,
                _ => {}
            }
        }
    }
    (reader, writer)
}

/// `def <name>; Owner.<name>; end` and `def <name>=(value); Owner.<name> = value; end`: Rails' instance-level copies
/// of a mattr/cattr, which read and write the declaring module's value.
pub(crate) fn synth_mattr_instance_accessor(owner: &ClassId, name: &Symbol, writer: bool) -> MethodDef {
    let mut reader = synth_mattr_reader(owner, name, MethodReceiver::Instance);
    let module = Expr::new(Span::synthetic(), ExprNode::Const { path: owner.0.as_str().split("::").map(Symbol::from).collect() });
    if writer {
        let value_param = Symbol::from("value");
        reader.name = Symbol::from(format!("{}=", name.as_str()));
        reader.params = synth_mattr_writer(owner, name, MethodReceiver::Instance).params;
        let value = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: value_param });
        reader.body = Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(module), method: Symbol::from(format!("{}=", name.as_str())), args: vec![value], block: None, parenthesized: true });
    } else {
        reader.body = Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(module), method: name.clone(), args: vec![], block: None, parenthesized: false });
    }
    // Not an attribute accessor: it reads the module's value, not an instance variable of its own (Doorkeeper's
    // `mapping[name] = @mapping[name]`, where `@mapping` is another object).
    reader.kind = crate::dialect::AccessorKind::Method;
    reader
}

/// `def self.<name>=(value); @@<name> = value; end` — Rails mattr/cattr
/// writer; subclass writes update the declaring class's value.
pub(crate) fn synth_mattr_writer(owner: &ClassId, name: &Symbol, receiver: MethodReceiver) -> MethodDef {
    let value_param = Symbol::from("value");
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var {
                id: VarId(0),
                name: mattr_cvar_name(name),
            },
            value: Expr::new(
                Span::synthetic(),
                ExprNode::Var {
                    id: VarId(0),
                    name: value_param.clone(),
                },
            ),
        },
    );
    MethodDef {
        name_span: Span::synthetic(),
        name: Symbol::from(format!("{}=", name.as_str())),
        receiver,
        visibility: crate::dialect::MethodVisibility::Public,
        params: vec![Param::positional(value_param)],
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: crate::dialect::AccessorKind::AttributeWriter,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// Rewrite receiver-less calls to a `module_function`-promoted name
/// into `<Owner>.name(...)`.
///
/// Only bare sends match, so an explicit receiver (`other.foo`) is left
/// alone. A local variable shadowing the name would be a `Var` node,
/// not a `Send`, so it can't be caught here either.
fn retarget_module_function_calls(expr: &mut Expr, owner: &ClassId, promoted: &[Symbol]) {
    expr.node
        .for_each_child_mut(&mut |c| retarget_module_function_calls(c, owner, promoted));
    let ExprNode::Send { recv, method, .. } = &mut *expr.node else {
        return;
    };
    if recv.is_some() || !promoted.iter().any(|p| p == method) {
        return;
    }
    // The owner was never written at this call, so the borrowed span is
    // no evidence of a source reference for the resolver to require.
    let mut owner_ref = Expr::new(
        expr.span,
        ExprNode::Const {
            path: vec![owner.0.clone()],
        },
    );
    owner_ref.decisions |= crate::expr::GENERATED_CONST_REF;
    *recv = Some(owner_ref);
}

/// Synthesize the writer pair for `attr_writer` / `attr_accessor`,
/// honoring the receiver (Instance vs Class).
pub(crate) fn synth_attr_writer(owner: &ClassId, name: &Symbol, receiver: MethodReceiver) -> MethodDef {
    let value_param = Symbol::from("value");
    let rhs = Expr::new(
        Span::synthetic(),
        ExprNode::Var {
            id: VarId(0),
            name: value_param.clone(),
        },
    );
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Ivar { name: name.clone() },
            value: rhs,
        },
    );
    let setter_name = Symbol::from(format!("{}=", name.as_str()));
    MethodDef {
        name_span: crate::span::Span::synthetic(),
        name: setter_name,
        receiver,
        visibility: crate::dialect::MethodVisibility::Public,
        params: vec![Param::positional(value_param)],
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: crate::dialect::AccessorKind::AttributeWriter,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// Ingest a method with the ordinary library keyword-flattening policy.
/// Callers that need to retain the keyword contract use the explicit variant.
pub(super) fn ingest_library_method(
    def: &ruby_prism::DefNode<'_>,
    owner: &ClassId,
    file: &str,
) -> IngestResult<crate::dialect::MethodDef> {
    ingest_library_method_inner(def, owner, file, false, false)
}

/// Ingest a test-class helper method: keeps keywords intact when an optional
/// keyword before another keyword (or `**rest`) has a non-context-free default
/// (e.g. `since: NOW - 10_800`) that call-site flattening cannot inline.
pub(super) fn ingest_test_helper_method(
    def: &ruby_prism::DefNode<'_>,
    owner: &ClassId,
    file: &str,
) -> IngestResult<crate::dialect::MethodDef> {
    let preserve_kw = def.parameters().is_some_and(|pn| {
        !pn.keywords().is_empty() && pn.keyword_rest().is_some()
    });
    ingest_library_method_inner(def, owner, file, preserve_kw, true)
}

/// Ingest a library method, optionally retaining keyword parameters even where
/// ordinary library ingestion would flatten them. Data initializers require this
/// to preserve Ruby's keyword binding and forwarding through `super`.
pub(super) fn ingest_library_method_with_keywords(
    def: &ruby_prism::DefNode<'_>,
    owner: &ClassId,
    file: &str,
    preserve_keywords: bool,
) -> IngestResult<crate::dialect::MethodDef> {
    ingest_library_method_inner(def, owner, file, preserve_keywords, false)
}

fn ingest_library_method_inner(
    def: &ruby_prism::DefNode<'_>,
    owner: &ClassId,
    file: &str,
    preserve_keywords: bool,
    keep_non_literal_kw_defaults: bool,
) -> IngestResult<crate::dialect::MethodDef> {
    use crate::dialect::{MethodDef, MethodReceiver};

    let formals = super::forwarding::parse(def);
    // The forwarded `*` is a named rest on library methods: compute the
    // effective support decision once so positional destructuring temporaries
    // and body unpacking stay in sync with `unsupported_formals`.
    let unsupported_formals = match formals.unsupported {
        Some(crate::dialect::UnsupportedFormal::AnonymousRest) if formals.forwarded_rest_name.is_some() => None,
        other => other,
    };
    let name = Symbol::from(constant_id_str(&def.name()));
    let receiver = if def.receiver().is_some() {
        MethodReceiver::Class
    } else {
        MethodReceiver::Instance
    };

    // Collect parameters across all kinds Ruby supports. Mirrors
    // runtime_src::method_params; the flat list loses the kind
    // distinction (re-derived from the def node when needed by emit).
    // Bodies under app/models/ legitimately use optionals (`attrs = {}`)
    // and keywords (`columns:`); the model ingest doesn't need them yet
    // but library classes do.
    let mut params: Vec<Param> = Vec::new();
    if let Some(pn) = def.parameters() {
        for req in pn.requireds().iter() {
            if let Some(rp) = req.as_required_parameter_node() {
                params.push(Param::positional(Symbol::from(constant_id_str(&rp.name()))));
            } else if unsupported_formals.is_none()
                && let Some(tmp) = super::expr::destructured_param_temp(&req)
            {
                params.push(Param::positional(tmp));
            }
        }
        for opt in pn.optionals().iter() {
            if let Some(op) = opt.as_optional_parameter_node() {
                let name = Symbol::from(constant_id_str(&op.name()));
                // Capture the default Expr so per-target emit can
                // produce `name: T = <default>` signatures. Without
                // it, `def label(field, opts = {})` lowers to
                // `label(field, opts?: Record<...>)` and callers
                // omitting `opts` see `undefined`, breaking
                // downstream `Object.entries(opts)` /
                // `opts.merge(...)` chains in framework code.
                let mut default = ingest_expr(&op.value(), file)?;
                if unsupported_formals.is_none() {
                    default = super::expr::bind_destructured_locals_in_default(&pn, default);
                }
                params.push(Param::with_default(name, default));
            }
        }
        if let Some(rest) = pn.rest() {
            if let Some(rp) = rest.as_rest_parameter_node() {
                if let Some(loc) = rp.name() {
                    if let Ok(s) = std::str::from_utf8(loc.as_slice()) {
                        params.push(Param::rest(Symbol::from(s)));
                    }
                } else if let Some(name) = formals.anonymous_rest_name.as_ref().or(formals.forwarded_rest_name.as_ref()) {
                    // An anonymous `*`, forwarded or not: see `forwarding`'s
                    // module doc.
                    params.push(Param::rest(name.clone()));
                }
            }
        }
        for post in pn.posts().iter() {
            if let Some(pp) = post.as_required_parameter_node() {
                params.push(Param::positional(Symbol::from(constant_id_str(&pp.name()))));
            } else if unsupported_formals.is_none()
                && let Some(tmp) = super::expr::destructured_param_temp(&post)
            {
                params.push(Param::positional(tmp));
            }
        }
        // An optional keyword can only take the positional-with-default
        // approximation below when nothing else in the signature forces
        // Ruby's ordering rules. Two shapes do, and campfire has one of
        // each: a REQUIRED keyword beside it (`def initialize(name:,
        // text: nil)` → `(name:, text = nil)`, Sound::Image) and a rest
        // param before it (`def f(*messages, count: 1)` → `(*messages,
        // count = 1)`). Neither parses. Keep the keyword group honest
        // in those defs; elsewhere the approximation stands, because
        // the trailing-kwargs normalize path depends on it.
        //
        // A `**kwrest` BESIDE an optional keyword (`def f(x, style:
        // :time, **attributes)`) parses fine flattened, so it stays on
        // the approximation — but the two adjacent positionals are
        // indistinguishable to a caller forwarding a bundle, which
        // silently binds the keyword instead of the rest. That is why
        // both flattenings are MARKED below: `lower::kwrest_forward`
        // repairs the call, and the marks are the only record that
        // these slots were not positional in the source.
        fn is_context_free_default(node: &ruby_prism::Node<'_>) -> bool {
            if node.as_nil_node().is_some()
                || node.as_true_node().is_some()
                || node.as_false_node().is_some()
                || node.as_integer_node().is_some()
                || node.as_float_node().is_some()
                || node.as_string_node().is_some()
                || node.as_symbol_node().is_some()
                || node.as_constant_read_node().is_some()
                || node.as_constant_path_node().is_some()
            {
                return true;
            }
            if let Some(arr) = node.as_array_node() {
                return arr.elements().iter().all(|e| is_context_free_default(&e));
            }
            if let Some(h) = node.as_hash_node() {
                return h.elements().iter().all(|e| {
                    e.as_assoc_node().is_some_and(|a| {
                        is_context_free_default(&a.key()) && is_context_free_default(&a.value())
                    })
                });
            }
            false
        }
        let kw_count = pn.keywords().len();
        let has_kwrest = pn.keyword_rest().is_some();
        let keeps_keywords = preserve_keywords || params.iter().any(|p| p.rest)
            // Nameless `**` must keep the adjacent keyword group too:
            // a flattened optional would otherwise bind its default
            // while the keyword disappears into this rest slot.
            || formals.anonymous == Some(super::forwarding::AnonymousFormal::KeywordRest)
            || pn
                .keywords()
                .iter()
                .any(|kw| kw.as_required_keyword_parameter_node().is_some())
            // A keyword named after a Ruby reserved word (`next: nil`)
            // cannot be flattened: such a parameter is only legal as a
            // keyword — `def f(next = nil)` does not parse, while
            // `def f(next: nil)` does.
            || pn.keywords().iter().any(|kw| {
                let Some(okp) = kw.as_optional_keyword_parameter_node() else { return false };
                let name = okp.name();
                std::str::from_utf8(name.as_slice())
                    .is_ok_and(|s| crate::ruby_core::is_keyword(s.trim_end_matches(':')))
            })
            // In test helpers, an optional keyword before another keyword (or
            // `**rest`) whose default is not context-free (e.g. `since: NOW - 3.hours`)
            // cannot be inlined at call sites that skip it (`helper_kwargs::respell`),
            // so keep keyword form rather than flattening to positional slots.
            || (keep_non_literal_kw_defaults
                && pn.keywords().iter().enumerate().any(|(idx, kw)| {
                    let Some(okp) = kw.as_optional_keyword_parameter_node() else { return false };
                    (idx + 1 < kw_count || has_kwrest) && !is_context_free_default(&okp.value())
                }));
        for kw in pn.keywords().iter() {
            if let Some(rkp) = kw.as_required_keyword_parameter_node() {
                if let Ok(s) = std::str::from_utf8(rkp.name().as_slice()) {
                    // Marked keyword so passes that cannot forward
                    // kwargs positionally (mailer/job class-side
                    // wrappers) see the truth and ledger instead of
                    // synthesizing a mis-binding wrapper. (The
                    // optional-keyword branch below deliberately stays
                    // positional-with-default — the trailing-kwargs
                    // normalize path depends on that shape.)
                    params.push(Param::keyword(
                        Symbol::from(s.trim_end_matches(':')),
                        None,
                    ));
                }
            } else if let Some(okp) = kw.as_optional_keyword_parameter_node() {
                if let Ok(s) = std::str::from_utf8(okp.name().as_slice()) {
                    // Capture the default Expr so emit can produce
                    // `status: T = :found` rather than `status?: T`
                    // (which binds undefined when the caller omits
                    // the kwarg). action_controller/base.rb's
                    // `redirect_to(path, notice: nil, alert: nil,
                    // status: :found)` is the load-bearing case —
                    // without the default, every redirect loses
                    // its 302 status and the test client sees 200.
                    let mut default = ingest_expr(&okp.value(), file)?;
                    if unsupported_formals.is_none() {
                        default = super::expr::bind_destructured_locals_in_default(&pn, default);
                    }
                    params.push(if keeps_keywords {
                        Param::keyword(Symbol::from(s), Some(default))
                    } else {
                        // Flattened to a positional-with-default, and
                        // MARKED as flattened: the emitted shape says
                        // "an optional positional you may fill", which
                        // the original Ruby did not offer. A caller that
                        // appears to fill it is an erased `**`, and
                        // `lower::kwrest_forward` needs that fact.
                        let mut p = Param::with_default(Symbol::from(s), default);
                        p.from_keyword = true;
                        p
                    });
                }
            }
        }
        if let Some(krest) = pn.keyword_rest() {
            if let Some(krp) = krest.as_keyword_rest_parameter_node() {
                if let Some(loc) = krp.name() {
                    if let Ok(s) = std::str::from_utf8(loc.as_slice()) {
                        // `**options` is OPTIONAL in Ruby — it binds to
                        // `{}` when the caller passes no keywords — and
                        // the trailing positional it becomes here has to
                        // say so, or every bare call is an ArgumentError.
                        // campfire's `avatar_tag(user, **options)` is
                        // called with one argument from the message row,
                        // the user list and the sidebar.
                        // `target(**params)` forwards. `skip_before_action :name,
                        // **options` consumes the hash as filter options and
                        // must keep the flattened positional binding.
                        let body_forwards_rest = def.body().is_some_and(|body| {
                            let text = String::from_utf8_lossy(body.location().as_slice());
                            text.contains(&format!("(**{s})")) || text.contains(&format!(", **{s})"))
                        });
                        if keeps_keywords || body_forwards_rest {
                            // The keyword group is kept in this def, so
                            // `**rest` stays a keyword-rest: flattened to
                            // `rest = {}` after a `name:` it does not parse
                            // and dropping it beside `*args` changes the
                            // rest array even when the keyword-rest is unread.
                            let mut p = Param::keyword(Symbol::from(s), None);
                            p.rest = true;
                            params.push(p);
                        } else {
                            let mut p = Param::with_default(
                                Symbol::from(s),
                                Expr::new(
                                    Span::synthetic(),
                                    ExprNode::Hash { entries: vec![], kwargs: false },
                                ),
                            );
                            p.from_kwrest = true;
                            params.push(p);
                        }
                    }
                }
            }
        }
    }

    // `&block` rides in `MethodDef.block_param`, not the flat list —
    // it occupies the call-site `block:` slot, never `args:`. Mirrors
    // the runtime_src split (see runtime_src::method_params).
    let block_param = def
        .parameters()
        .and_then(|pn| super::prism_api::block_parameter(&pn))
        .map(|block| {
            let name = block
                .name()
                .and_then(|loc| std::str::from_utf8(loc.as_slice()).ok())
                // Ruby 3.4 anonymous block param (`def f(&)`) — synthesize a
                // name so body-side bare-`&` forwarding (`__blk`) binds.
                .unwrap_or("__blk");
            Param::positional(Symbol::from(name))
        });

    let body = match def.body() {
        Some(b) => super::expr::with_block_param(super::expr::def_block_param(block_param.as_ref().map(|p| p.name.clone()), Some(&b)), || {
            super::expr::with_anonymous_rest(formals.forwarded_rest_name.clone(), || ingest_expr(&b, file))
        })?,
        None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
    };
    let body = match def.parameters() {
        Some(pn) if unsupported_formals.is_none() => {
            super::expr::destructure_method_params(&pn, body, file)?
        }
        _ => body,
    };

    params.extend(formals.anonymous.map(super::forwarding::AnonymousFormal::into_param));

    Ok(MethodDef {
        name_span: super::util::def_name_span(def, file),
        name,
        receiver,
        visibility: crate::dialect::MethodVisibility::Public,
        params,
        unsupported_formals,
        has_anonymous_block: formals.has_anonymous_block,
        body,
        signature: None,
        effects: crate::effect::EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        // Source-defined `def` lands as Method by default; ingest
        // for `attr_*` calls sets AttributeReader/Writer above. A
        // future refinement could pattern-match on body shape
        // (zero-arg `@ivar` body → AttributeReader) for source code
        // that didn't use the attr_* sugar.
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param,
    })
}

/// Literal abstract-class writes in class-body order. A missing receiver
/// path denotes the class itself, including its primary_abstract_class marker.
fn abstract_class_writes(class: &ruby_prism::ClassNode<'_>) -> Vec<(Option<String>, bool)> {
    let mut writes = Vec::new();
    let Some(stmts) = class.body().and_then(|body| body.as_statements_node()) else { return writes };
    for stmt in stmts.body().iter() {
        let Some(call) = stmt.as_call_node() else { continue };
        let Some(recv) = call.receiver() else {
            if call.name().as_slice() == b"primary_abstract_class" {
                writes.push((None, true));
            }
            continue;
        };
        if call.name().as_slice() != b"abstract_class=" { continue; }
        let Some(arg) = call.arguments().and_then(|a| a.arguments().iter().next()) else { continue };
        let value = arg.as_true_node().is_some();
        if !value && arg.as_false_node().is_none() { continue; }
        if recv.as_self_node().is_some() {
            writes.push((None, value));
        } else if let Some(path) = super::model::EnumConstants::path(&recv) {
            writes.push((Some(path), value));
        }
    }
    writes
}

fn abstract_on_self(writes: &[(Option<String>, bool)]) -> bool {
    writes.iter().rev().find(|(recv, _)| recv.is_none()).is_some_and(|(_, value)| *value)
}

#[derive(Debug, Clone)]
struct AbstractClassOpening {
    owners: Vec<String>,
    writes: Vec<(Option<String>, bool)>,
    /// The opening names a superclass (`class X < Y`), so it is the declaration.
    declares: bool,
}

/// The classes an app declares as ActiveRecord bases, resolved
/// transitively.
///
/// `classify_class_file` matched a superclass against two literals, so
/// a model descending through the app's OWN abstract base — the shape
/// Rails' multiple-database guide prescribes, and what an engine or a
/// packwerk package gets by default — was ingested as a plain library
/// class and lost its associations, validations and scopes.
///
/// Seeded with the two names, then closed over the `class X < Y` pairs
/// the pre-pass collects, so a chain of any depth resolves.
#[derive(Debug, Default, Clone)]
pub struct ModelBases {
    names: crate::det::HashSet<String>,
    // A constant receiver on an abstract marker can be resolved once all
    // files have contributed their lexical and inherited names.
    abstract_openings: Vec<AbstractClassOpening>,
    other_superclasses: Vec<BasePair>,
    abstract_classes: crate::det::HashMap<String, bool>,
    /// Tableless models a subclass extends on the model path (see
    /// `record_tableless`).
    tableless: crate::det::HashSet<String>,
    /// Every `class X < Y` under `app/models`: the child, the modules its
    /// parent is looked up through, the parent as written, and whether the child writes its
    /// own `initialize`.
    tableless_pairs: Vec<(String, Vec<String>, Vec<String>, bool)>,
    /// Every concrete model under `app/models`, with the table its body declares (`concrete_model_table`).
    concrete: crate::det::HashMap<String, Option<String>>,
    /// Each concrete model whose parent is one too: Rails' single-table inheritance, on the parent's table.
    concrete_parent: crate::det::HashMap<String, String>,
    concrete_pairs: Vec<(String, Vec<String>, String, Option<String>)>,
    /// The concrete models a source gem's files declare (rails-settings-cached's `RailsSettings::Base`).
    gem_concrete: crate::det::HashSet<String>,
}

impl ModelBases {
    pub fn new() -> Self {
        let mut names = crate::det::HashSet::default();
        names.insert("ApplicationRecord".to_string());
        names.insert("ActiveRecord::Base".to_string());
        // Rails' Action Text abstract base (`ActionText::Record <
        // ActiveRecord::Base; self.abstract_class = true`). The gem
        // file is not ingested, but Writebook's
        // `lib/rails_ext/action_text_markdown.rb` subclasses the
        // lexical bare `Record` under `module ActionText`. Seeding the
        // qualified name lets `classify_class_file` + lexical
        // resolution classify that class as a model rather than a
        // library class that emits `class Markdown < Record`.
        names.insert("ActionText::Record".to_string());
        Self { names, ..Self::default() }
    }

    /// Is `name` (possibly after lexical qualification) an AR base?
    pub fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    /// Superclass name written into emitted model IR. Gem abstract bases
    /// that are seeded for classification but not ingested (today:
    /// `ActionText::Record`) parent as `ApplicationRecord`, matching
    /// RichText synthesis — callers must not special-case the name.
    pub fn emit_superclass(&self, resolved: &str) -> String {
        if resolved == "ActionText::Record" {
            "ApplicationRecord".to_string()
        } else {
            resolved.to_string()
        }
    }

    /// Resolve a superclass path against enclosing modules the way Ruby
    /// constant lookup walks `module_parents`: bare `Record` under
    /// `module ActionText` becomes `ActionText::Record` when that base
    /// is known. Qualified paths are unchanged. Falls back to the
    /// lexical spelling when no enclosing candidate is a known base.
    ///
    /// `::ApplicationRecord` skips the enclosing modules. So does a bare
    /// name that would find the class being declared: its superclass is
    /// evaluated before the constant exists, so `module Ci; class
    /// ApplicationRecord < ApplicationRecord` means the top-level one.
    /// Either way a class is never its own parent, which would send
    /// every walk up the chain around forever.
    pub fn resolve_class_superclass(
        &self,
        scope: &[String],
        nesting: &[String],
        class: &ruby_prism::ClassNode<'_>,
    ) -> Option<String> {
        let node = class.superclass()?;
        let parent_path = constant_path_of(&node)?;
        let joined = parent_path.join("::");
        // Bare names: search enclosing scopes first (Ruby constant
        // lookup). A global `ApplicationRecord` base must not win over
        // a closer `Foo::ApplicationRecord` when both are known.
        if parent_path.len() == 1 && !node.as_constant_path_node().is_some_and(|p| constant_path_is_rooted(&p)) {
            let own = class_name_path(class).map(|path| {
                let mut full = scope.to_vec();
                full.extend(path);
                full.join("::")
            });
            let bare = &parent_path[0];
            for outer in superclass_enclosing(nesting, class) {
                let candidate = format!("{outer}::{bare}");
                // A concrete or tableless model too (`class Local < Base` in `module RailsSettings`), which the bases set does not hold: the
                // nearest class of the name, the app's or a gem's, as Ruby looks it up.
                if own.as_deref() != Some(candidate.as_str()) && (self.contains(&candidate) || self.concrete.contains_key(&candidate) || self.tableless.contains(&candidate)) {
                    return Some(candidate);
                }
            }
        }
        Some(joined)
    }

    /// Collect superclass declarations and markers independently. A reopening
    /// can mark a class abstract without repeating its superclass.
    pub fn record(&mut self, source: &[u8], pairs: &mut Vec<BasePair>) {
        let result = parse(source);
        let root = result.node();
        for (scope, nesting, class) in find_all_classes_with_nesting(&root) {
            let Some(path) = class_name_path(&class) else { continue };
            let mut full = scope.clone();
            full.extend(path);
            let owner = full.join("::");
            let writes = abstract_class_writes(&class);
            if let Some(parent) = self.resolve_class_superclass(&scope, &nesting, &class) {
                let pair = (owner.clone(), parent, superclass_enclosing(&nesting, &class));
                if abstract_on_self(&writes) {
                    pairs.push(pair);
                } else {
                    self.other_superclasses.push(pair);
                }
            }
            if !writes.is_empty() {
                let owners = std::iter::once(owner).chain(nesting).collect();
                let declares = class.superclass().is_some();
                self.abstract_openings.push(AbstractClassOpening { owners, writes, declares });
            }
        }
    }

    pub(super) fn resolve_abstract_bases(&mut self, constants: &super::model::EnumConstants, pairs: &mut Vec<BasePair>) {
        // The declaration's marker decides. A reopening's applies only when the
        // declaration writes none: Rails reads the marker as each subclass is
        // declared, and ingest does not know whether a reopening loaded first.
        let mut reopened = crate::det::HashMap::default();
        for AbstractClassOpening { owners, writes, declares } in self.abstract_openings.drain(..) {
            for (receiver, value) in writes {
                if receiver.as_deref().is_some_and(|path| !constants.names_own_class(path, &owners)) {
                    continue;
                }
                let decided = if declares { &mut self.abstract_classes } else { &mut reopened };
                decided.insert(owners[0].clone(), value);
            }
        }
        for (owner, value) in reopened {
            self.abstract_classes.entry(owner).or_insert(value);
        }
        // Only abstract parents start a new model table. A concrete parent
        // continues through the existing single-table inheritance path.
        let is_abstract = |(owner, _, _): &BasePair| self.abstract_classes.get(owner) == Some(&true);
        pairs.retain(is_abstract);
        pairs.extend(self.other_superclasses.drain(..).filter(is_abstract));
    }

    /// What the prepass decided over all of the class's openings, else its own body's markers.
    pub(super) fn is_abstract(&self, name: &str, class: &ruby_prism::ClassNode<'_>) -> bool {
        self.abstract_classes.get(name).copied().unwrap_or_else(|| abstract_on_self(&abstract_class_writes(class)))
    }

    /// One file's non-abstract `class X < Y` pairs, for `close_over_concrete`.
    pub fn record_concrete(&mut self, source: &[u8], file: &str) {
        let result = parse(source);
        let root = result.node();
        for (scope, nesting, class) in find_all_classes_with_nesting(&root) {
            let Some(path) = class_name_path(&class) else { continue };
            let mut full = scope.clone();
            full.extend(path);
            let owner = full.join("::");
            if self.is_abstract(&owner, &class) {
                continue;
            }
            let Some(parent) = self.resolve_class_superclass(&scope, &nesting, &class) else { continue };
            let table = super::model::table_name_decl(&class, file);
            // A bare parent is kept with the modules it is looked up through ([`superclass_enclosing`]): a concrete `Admin::Base` is found from `module Admin`, and from `module Ledger; class ::Special < Item` its `Ledger::Item`.
            let lexical = if class.superclass().and_then(|n| constant_path_of(&n)).is_some_and(|p| p.len() == 1) { superclass_enclosing(&nesting, &class) } else { Vec::new() };
            if file.contains(super::source_gems::MOUNT) {
                self.gem_concrete.insert(owner.clone());
            }
            self.concrete_pairs.push((owner, lexical, parent, table));
        }
    }

    /// A concrete model a source gem declares, which an app class subclasses as Rails does its own models.
    pub fn is_gem_concrete_model(&self, name: &str) -> bool {
        self.gem_concrete.contains(name) && self.concrete.contains_key(name)
    }

    /// The concrete models: a class whose parent is a base, or (single-table inheritance) another concrete model.
    pub fn close_over_concrete(&mut self) {
        loop {
            let before = self.concrete.len();
            let mut found = Vec::new();
            let mut parents = Vec::new();
            for (child, scope, parent, table) in &self.concrete_pairs {
                if self.concrete.contains_key(child) {
                    continue;
                }
                let lexical = scope.iter().map(|module| format!("{module}::{parent}")).find(|c| self.concrete.contains_key(c));
                let base = self.names.contains(parent);
                if lexical.is_some() || base || self.concrete.contains_key(parent) {
                    if lexical.is_some() || !base {
                        parents.push((child.clone(), lexical.unwrap_or_else(|| parent.clone())));
                    }
                    found.push((child.clone(), table.clone()));
                }
            }
            self.concrete.extend(found);
            self.concrete_parent.extend(parents);
            if self.concrete.len() == before {
                break;
            }
        }
    }

    /// The model whose table `name` is on: `name` itself, or the nearest ancestor of a single-table subclass that
    /// declares one or starts the hierarchy.
    pub fn table_owner<'a>(&'a self, name: &'a str) -> &'a str {
        let mut owner = name;
        for _ in 0..32 {
            match self.concrete_parent.get(owner) {
                Some(parent) if self.concrete.get(owner).is_some_and(|t| t.is_none()) => owner = parent,
                _ => break,
            }
        }
        owner
    }

    /// `Some(declared)` for a concrete model, the table its own body declares or `None` for Rails' default.
    pub fn concrete_model_table(&self, name: &str) -> Option<Option<&str>> {
        self.concrete.get(name).map(|t| t.as_deref())
    }

    /// Close the set: anything whose parent is already a base is one.
    /// Iterated rather than recursive because the pairs arrive in file
    /// order, and a base can be declared after its user.
    ///
    /// `record` stores a bare parent (`MidBase`) when that name is not
    /// yet a known base. After a later iteration inserts the qualified
    /// form (`ActionText::MidBase`), match the stored spelling against
    /// the modules `record` stored with it, the ones
    /// `resolve_class_superclass` looks through.
    pub fn close_over(&mut self, pairs: &[BasePair]) {
        loop {
            let before = self.names.len();
            for (child, parent, enclosing) in pairs {
                if self.parent_is_known_base(child, parent, enclosing) {
                    self.names.insert(child.clone());
                }
            }
            if self.names.len() == before {
                break;
            }
        }
    }

    /// One `app/models` file's tableless model or `class X < Y` pair, for
    /// `close_over_tableless`.
    ///
    /// A superclass-less class that includes `ActiveModel::Model` (or
    /// `Validations`) is a tableless model (`classify_class_file`), and so
    /// is a subclass of one: Rails' child inherits the parent's
    /// attributes, validations and constructor
    /// (`class Admin::AccountAction < Admin::BaseAction`). Ingested as a
    /// library class, the child dropped its own `attribute` and
    /// `validates`.
    ///
    /// A class that writes its own `initialize` is no parent here: its
    /// child's synthesized constructor would shadow the inherited one.
    pub fn record_tableless(&mut self, source: &[u8]) {
        let result = parse(source);
        let root = result.node();
        // The file's primary class only: it is the one `classify_class_file`
        // routes to the model path.
        let Some((scope, nesting, class)) = super::util::primary_class_with_nesting(&root) else { return };
        let Some(path) = class_name_path(&class) else { return };
        let mut full = scope.clone();
        full.extend(path);
        let own_initialize = defines_initialize(&class);
        match class.superclass().and_then(|n| constant_path_of(&n)) {
            None if includes_active_model(&class) && !own_initialize => {
                self.tableless.insert(full.join("::"));
            }
            None => {}
            Some(parent) => {
                self.tableless_pairs.push((full.join("::"), superclass_enclosing(&nesting, &class), parent, own_initialize))
            }
        }
    }

    /// Close the tableless set over subclasses, at any depth and in any
    /// file order.
    pub fn close_over_tableless(&mut self) {
        loop {
            let mut added = false;
            for (child, scope, parent, own_initialize) in &self.tableless_pairs {
                if !*own_initialize
                    && !self.tableless.contains(child)
                    && self.resolve_tableless(scope, parent).is_some()
                {
                    self.tableless.insert(child.clone());
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
    }

    pub fn resolve_tableless(&self, enclosing: &[String], parent_path: &[String]) -> Option<String> {
        let joined = parent_path.join("::");
        if parent_path.len() == 1
            && let Some(found) = enclosing.iter().map(|outer| format!("{outer}::{joined}")).find(|c| self.tableless.contains(c))
        {
            return Some(found);
        }
        self.tableless.contains(&joined).then_some(joined)
    }

    /// Is `name` a tableless model a subclass extends on the model path?
    pub fn is_tableless(&self, name: &str) -> bool {
        self.tableless.contains(name)
    }

    fn parent_is_known_base(&self, child: &str, parent: &str, enclosing: &[String]) -> bool {
        if self.names.contains(parent) {
            return true;
        }
        if parent.contains("::") {
            return false;
        }
        enclosing.iter().any(|outer| {
            let candidate = format!("{outer}::{parent}");
            candidate != child && self.names.contains(&candidate)
        })
    }

}

/// One abstract class for `ModelBases::close_over`: its name, its parent
/// as `record` resolved it, and the modules a bare parent is looked up
/// through ([`superclass_enclosing`]).
pub type BasePair = (String, String, Vec<String>);

// Not every prefix of the class's scope: Ruby opens `Export::Inner` alone for `module Export::Inner`, never `Export`.
pub(super) fn superclass_enclosing(nesting: &[String], class: &ruby_prism::ClassNode<'_>) -> Vec<String> {
    match class.superclass() {
        Some(node) if node.as_constant_path_node().is_some_and(|p| constant_path_is_rooted(&p)) => Vec::new(),
        _ => nesting.to_vec(),
    }
}

/// Whether a module of the file writes a `prepended do`, which a class that prepends it runs (#2278).
fn writes_prepended_block(root: &ruby_prism::Node<'_>) -> bool {
    super::util::find_all_module_declarations_with_scope(root).iter().filter_map(|(_, module)| module.body()).any(|body| {
        flatten_statements(body).iter().any(|stmt| {
            stmt.as_call_node().is_some_and(|call| super::util::on_self(&call) && constant_id_str(&call.name()) == "prepended" && call.block().is_some())
        })
    })
}

pub(super) fn is_model_class(
    scope: &[String],
    nesting: &[String],
    class: &ruby_prism::ClassNode<'_>,
    bases: &ModelBases,
) -> bool {
    let parent_path = bases.resolve_class_superclass(scope, nesting, class);
    match parent_path.as_deref() {
        // Resolved through the app's own bases, not against two
        // literals: `Gauge < PkgRecord < ApplicationRecord` is a model.
        Some(p) if bases.contains(p) => true,
        // A subclass of a concrete model a gem defines (maybe's `Setting < RailsSettings::Base`): a model, on its table.
        // Not the app's own (single-table inheritance has its own path), only a gem's.
        Some(p) if bases.is_gem_concrete_model(p) => true,
        // A superclass-less class that `include`s the ActiveModel
        // validation surface (lobsters' Search) is a tableless model:
        // the model path lowers its `validates` DSL and synthesizes
        // `valid?`/`errors`; the library-class path would drop them.
        None if includes_active_model(class) => true,
        // A subclass of a tableless model is one too (`record_tableless`).
        Some(_)
            if class
                .superclass()
                .and_then(|n| constant_path_of(&n))
                .is_some_and(|p| {
                    bases
                        .resolve_tableless(&superclass_enclosing(nesting, class), &p)
                        .is_some()
                }) =>
        {
            true
        }
        _ => false,
    }
}

/// The file's model class when the file declares one, even if a non-model helper
/// class (e.g. a custom `ActiveModel::Type::Value` subtype) precedes a single
/// concrete model in the same file (`app/models` or source-gem files). Falls
/// back to sibling discovery only when:
/// - the file contains exactly one distinct non-abstract model identity (repeated
///   openings of the same model count as one);
/// - the model is not nested inside a non-wrapper helper class; and
/// - no earlier non-model opening in the file shares the same class name (which
///   `model_reopen::merged` would not fold back in).
pub(super) fn primary_model_class_with_nesting<'pr>(
    root: &ruby_prism::Node<'pr>,
    bases: &ModelBases,
) -> Option<(Vec<String>, Vec<String>, ruby_prism::ClassNode<'pr>)> {
    if let Some((scope, nesting, class)) = super::util::primary_class_with_nesting(root)
        && is_model_class(&scope, &nesting, &class, bases)
    {
        return Some((scope, nesting, class));
    }
    let all = super::util::find_all_classes_with_nesting(root);
    let non_wrapper_spans: Vec<(usize, usize)> = all
        .iter()
        .filter(|(_, _, class)| !super::util::is_namespace_wrapper(class))
        .map(|(_, _, class)| {
            let loc = class.location();
            (loc.start_offset(), loc.end_offset())
        })
        .collect();
    let qualified_name = |scope: &[String], class: &ruby_prism::ClassNode<'_>| -> Option<String> {
        let mut full = scope.to_vec();
        full.extend(class_name_path(class)?);
        Some(full.join("::"))
    };
    let all_names: Vec<(usize, Option<String>)> = all
        .iter()
        .map(|(scope, _, class)| (class.location().start_offset(), qualified_name(scope, class)))
        .collect();
    let mut selected: Option<(String, usize, Vec<String>, Vec<String>, ruby_prism::ClassNode<'pr>)> = None;
    for (scope, nesting, class) in all {
        let loc = class.location();
        let nested_in_real_class = non_wrapper_spans
            .iter()
            .any(|&(start, end)| start < loc.start_offset() && loc.end_offset() <= end);
        if nested_in_real_class || !is_model_class(&scope, &nesting, &class, bases) {
            continue;
        }
        let Some(full_name) = qualified_name(&scope, &class) else { continue };
        if bases.is_abstract(&full_name, &class) {
            continue;
        }
        match &selected {
            None => selected = Some((full_name, loc.start_offset(), scope, nesting, class)),
            Some((existing, _, _, _, _)) if *existing == full_name => {}
            Some(_) => return None,
        }
    }
    let (full_name, first_offset, scope, nesting, class) = selected?;
    // Do not promote when an earlier non-model opening in the same file has the same name:
    // `model_reopen::merged` only merges subsequent openings and beside-class ingestion skips `full_name`.
    let has_earlier_same_name = all_names
        .iter()
        .any(|(offset, name)| *offset < first_offset && name.as_deref() == Some(full_name.as_str()));
    if has_earlier_same_name {
        return None;
    }
    Some((scope, nesting, class))
}

/// What a file's primary class is, wherever the file lives: a model on the
/// model path, or a library class. `None` is a file with no class to ask
/// (a bare constant), which only `app/models` itself says is a model's.
///
/// One answer for `app/models`, the other `app/` layers, `lib/` and a gem's
/// `lib/`: Rails asks what a class descends from and includes, not which
/// directory holds it.
pub fn classify_class_file(source: &[u8], bases: &ModelBases) -> Option<ClassKind> {
    classify_class_file_inner(source, bases, false)
}

/// Like [`classify_class_file`], also promoting a single concrete sibling model
/// declared after a helper class in the same file (for `app/models` and source
/// gem files, leaving app `lib/` support files to primary-class classification).
pub(super) fn classify_class_file_with_siblings(source: &[u8], bases: &ModelBases) -> Option<ClassKind> {
    classify_class_file_inner(source, bases, true)
}

fn classify_class_file_inner(source: &[u8], bases: &ModelBases, allow_sibling_model: bool) -> Option<ClassKind> {
    let result = parse(source);
    let root = result.node();
    let Some((scope, nesting, class)) = super::util::primary_class_with_nesting(&root) else {
        // No class node. A bare top-level module under app/models/
        // (`module InactiveUser; def self.x; …; end`) is a namespace of
        // singleton methods, not a model — classify it as a library
        // class so the module-aware (plural) ingest registers its
        // `def self.x` as dotted-call class methods. (`find_first_class`
        // already descends modules, so a model nested in a namespace
        // module — `module Admin; class User < ApplicationRecord` — is
        // still found above and classified Model.)
        if !find_all_modules_with_scope(&root).is_empty() || has_marker_concern(&root) || writes_prepended_block(&root) {
            return Some(ClassKind::LibraryClass);
        }
        // `Breadcrumb = Data.define(:name, :path)`: the file declares a
        // value class, not a model (see `file_data_class`).
        if root.as_program_node().is_some_and(|program| program.statements().body().iter()
            .any(|stmt| file_data_declaration(&stmt).is_some_and(|(_, call)| data_members(&call).is_some())))
            || file_struct_write(&root).is_some()
        {
            return Some(ClassKind::LibraryClass);
        }
        // `ExampleError = Class.new(StandardError)`: the file declares a
        // class, not a model (see `class_new_factory::constant_classes`).
        if super::class_new_factory::file_has_factory(&root) {
            return Some(ClassKind::LibraryClass);
        }
        // `RemoteThing = Thing`: a file of file-level constants declares
        // those (`ingest_app_library_classes`), not a model.
        let writes_constants = root.as_program_node().is_some_and(|program| {
            program.statements().body().iter().any(|stmt| stmt.as_constant_write_node().is_some())
        });
        return writes_constants.then_some(ClassKind::LibraryClass);
    };
    if is_model_class(&scope, &nesting, &class, bases)
        || (allow_sibling_model && primary_model_class_with_nesting(&root, bases).is_some())
    {
        Some(ClassKind::Model)
    } else {
        Some(ClassKind::LibraryClass)
    }
}

/// `def initialize` in the class body.
fn defines_initialize(class: &ruby_prism::ClassNode<'_>) -> bool {
    let Some(body) = class.body() else { return false };
    let Some(stmts) = body.as_statements_node() else { return false };
    stmts.body().iter().any(|stmt| {
        stmt.as_def_node().is_some_and(|d| d.receiver().is_none() && d.name().as_slice() == b"initialize")
    })
}

pub(super) fn includes_active_model(class: &ruby_prism::ClassNode<'_>) -> bool {
    let Some(body) = class.body() else { return false };
    let Some(stmts) = body.as_statements_node() else { return false };
    stmts.body().iter().any(|stmt| {
        let Some(call) = stmt.as_call_node() else { return false };
        if call.receiver().is_some() || call.name().as_slice() != b"include" {
            return false;
        }
        call.arguments().is_some_and(|args| {
            args.arguments().iter().any(|arg| {
                constant_path_of(&arg).is_some_and(|path| {
                    matches!(path.as_slice(), [ns, leaf] if ns == "ActiveModel"
                        && crate::dialect::ACTIVE_MODEL_VALIDATIONS.contains(&leaf.as_str()))
                })
            })
        })
    })
}

/// Is `parent` one of Rails' own subclassable bases that the runtime
/// does NOT port? A subclass of one is app code the analyzer can read
/// — `check` still types a mailbox's `process` — but no emitted tree
/// can load it: there is no `ActionMailbox` to name, so the file
/// raises `NameError` at require time and, through the `app/models.rb`
/// aggregator, takes the whole app down with it. That is what
/// lobsters' `ApplicationMailbox < ActionMailbox::Base` did the day
/// `app/mailboxes/` became a support root: the tree emitted, then
/// would not boot. `lower::unported_rails_subclasses` drops the class
/// after analysis, out loud.
///
/// Spelled out, and Rails' own only. The ported bases — the ones
/// `runtime/ruby/` defines and the ruby emitter's
/// `require_path_for_parent` anchors — are simply not on it. A gem's
/// base is not on it either, even one parked under a Rails namespace
/// (`ActiveModel::Serializer`, Mastodon's 160 serializers): that is
/// the gem-DSL path, where the class body replays for the gem to run
/// on the ruby lane. An unlisted Rails base is the old behavior, a
/// replay that fails at load; add it here when it turns up.
pub fn is_unported_rails_base(parent: &str) -> bool {
    matches!(
        parent,
        "ActionMailbox::Base"
            | "ActiveJob::Serializers::ObjectSerializer"
            | "ActiveModel::Validator"
            | "ActiveModel::EachValidator"
            | "ActiveRecord::Migration"
            | "Rails::Generators::Base"
            | "Rails::Generators::NamedBase"
            | "Rails::Railtie"
            | "Rails::Engine"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassKind {
    Model,
    LibraryClass,
}

/// Filters declared inside a concern module's `included do` block:
/// `module AccountOwnedConcern … included do before_action :set_account,
/// … end end` → `(AccountOwnedConcern, [Filter(set_account), …])`.
/// Rails evaluates that block in each including class, so these filters
/// belong to every includer — analyze consumes the returned pairs (via
/// `App::concern_filters`) to extend each including controller's filter
/// chain. Modules without an `included do`, and `included do` statements
/// that aren't filter calls, contribute nothing here (the module's
/// method defs are captured separately by [`ingest_library_classes`]).
/// Per module, the names its ActiveSupport::Concern CLASS-SIDE CARRIER
/// declares — `module ClassMethods … end` or `class_methods do … end`.
///
/// `walk_decl_body` flattens both into the parent module as
/// Class-receiver methods, which is right for resolution and loses the
/// one fact an includer needs: whether a given class-side method is
/// inherited. Concern's `append_features` runs `base.extend
/// ClassMethods` and nothing else, so ONLY these cross. A module's own
/// singletons — `module_function :x`, `class << self` — are also
/// Class-receiver methods after the flatten and are NOT inherited.
///
/// Without the distinction, the model concern splice invented
/// `User.email_on_blocklist?` on three lobsters models, from
/// `EmailBlocklistValidation`'s `module_function :email_on_blocklist?`.
///
/// Read with its own parse, like `ingest_concern_filters` and
/// `ingest_concern_model_items` beside it, rather than widening
/// `DeclBody` — the class IR reaches 25 `LibraryClass` construction
/// sites, nearly all of them synthesizing classes that can never have a
/// concern carrier.
/// Every `helper_method :name, …` the file declares.
///
/// Rails' `helper_method` is the app SAYING which controller methods a
/// view may call — campfire's `SetPlatform` exposes `platform`,
/// `Authentication` exposes `signed_in?`, `TrackedRoomVisit` exposes
/// `last_room_visited`, and the room page calls all three. Our views
/// lower to module functions with no controller instance, so a bare
/// `platform` there resolved to nothing and the page died on a
/// NameError.
///
/// A whole-file VISIT rather than a per-module statement scan: the
/// declaration is spelled the same in a controller class body, inside a
/// concern's `included do`, and inside `class_methods do`, and what the
/// call-site rewrite wants is one NAME SET. Rails scopes the exposure to
/// the declaring controller and its descendants; a name is only routed
/// where a view actually calls it, and that rewrite is already shadowed
/// by the module's own methods and its params.
pub fn ingest_helper_method_names(source: &[u8]) -> Vec<Symbol> {
    struct HelperMethodVisitor {
        names: Vec<Symbol>,
        /// Locals bound to a literal list of names, as Devise's `helpers = %w(resource …)` before `helper_method(*helpers)`.
        lists: HashMap<String, Vec<Symbol>>,
    }

    fn literal_name(node: &ruby_prism::Node<'_>) -> Option<Symbol> {
        if let Some(sym) = node.as_symbol_node() {
            return Some(Symbol::from(String::from_utf8_lossy(sym.unescaped()).as_ref()));
        }
        node.as_string_node().map(|s| Symbol::from(String::from_utf8_lossy(s.unescaped()).as_ref()))
    }

    impl<'pr> ruby_prism::Visit<'pr> for HelperMethodVisitor {
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            let name = constant_id_str(&node.name()).to_string();
            let list = node.value().as_array_node().and_then(|a| a.elements().iter().map(|e| literal_name(&e)).collect::<Option<Vec<_>>>());
            match list {
                Some(list) => {
                    self.lists.insert(name, list);
                }
                None => {
                    self.lists.remove(&name);
                }
            }
            ruby_prism::visit_local_variable_write_node(self, node);
        }

        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_none() && constant_id_str(&node.name()) == "helper_method" {
                if let Some(args) = node.arguments() {
                    for arg in args.arguments().iter() {
                        if let Some(name) = literal_name(&arg) {
                            self.names.push(name);
                        } else if let Some(splat) = arg.as_splat_node()
                            && let Some(local) = splat.expression().and_then(|e| e.as_local_variable_read_node())
                            && let Some(list) = self.lists.get(constant_id_str(&local.name()))
                        {
                            self.names.extend(list.iter().cloned());
                        }
                    }
                }
            }
            ruby_prism::visit_call_node(self, node);
        }
    }

    let result = parse(source);
    let mut visitor = HelperMethodVisitor { names: Vec::new(), lists: HashMap::default() };
    ruby_prism::Visit::visit(&mut visitor, &result.node());
    visitor.names
}

/// Definition identities, not just names: a module singleton with the
/// same name as a carrier method is a separate, non-inherited method.
/// Keep bridge identities and actual nested-carrier declarations too,
/// so a bridge can be consumed across reopenings without treating an
/// arbitrary class-side block as proof that `ClassMethods` exists.
pub struct ConcernClassMethodSpans {
    pub owner: ClassId,
    pub methods: Vec<Span>,
    pub bridges: Vec<Span>,
    pub has_nested_carrier: bool,
    /// Literal framework identity and calls that require it to be installed.
    /// Finite configuration uses these; factory bridge splicing is unchanged.
    pub concern_extensions: Vec<Span>,
    pub concern_calls: Vec<Span>,
    pub has_other_extensions: bool,
    /// The module's own `class << self` defs among `methods`: Ruby defines
    /// them on the module itself, which ingest also copies onto includers.
    pub own_singleton: Vec<Span>,
}

pub fn ingest_concern_class_method_spans(
    source: &[u8],
    file: &str,
) -> (Vec<ConcernClassMethodSpans>, HashSet<ClassId>) {
    fn defs_in(body: Option<ruby_prism::Node<'_>>, file: &str, out: &mut Vec<Span>) {
        let Some(body) = body else { return };
        let statements = flatten_statements(body);
        let lists = class_attribute_lists(&statements);
        for stmt in statements {
            // A `define_method` loop's methods carry its name argument's span.
            out.extend(super::define_method_loop::name_spans(&stmt, file));
            // A `class_eval` string loop's, the loop's (`unroll_class_eval_loops`).
            if class_eval_loop_sources(&stmt, &lists).is_some() {
                out.push(Span { file: super::sources::file_id(file), start: stmt.location().start_offset() as u32, end: stmt.location().end_offset() as u32 });
            }
            if let Some(def) = visibility::definition(&stmt) {
                // The carrier's instance definitions become includer
                // class methods. Its own singletons do not cross.
                if def.receiver().is_none() {
                    out.push(super::util::def_name_span(&def, file));
                }
            }
        }
    }

    let result = parse(source);
    let root = result.node();
    let mut out = Vec::new();
    for (scope, module) in find_all_module_declarations_with_scope(&root) {
        let Some(name_path) = module_name_path(&module) else { continue };
        // A nested `ClassMethods` is reported under its PARENT, which is
        // the module an app actually includes.
        if name_path.as_slice() == ["ClassMethods".to_string()] && !scope.is_empty() {
            continue;
        }
        let mut full_path: Vec<String> = scope.clone();
        full_path.extend(name_path);
        let id = ClassId(Symbol::from(full_path.join("::")));

        let Some(body) = module.body() else { continue };
        let _constants = super::define_method_loop::Scope::enter(super::define_method_loop::ConstTable::of(&id, &flatten_statements(module.body().unwrap())));
        let mut spans: Vec<Span> = Vec::new();
        let lists = class_attribute_lists(&flatten_statements(module.body().unwrap()));
        let mut bridges: Vec<Span> = Vec::new();
        let mut has_nested_carrier = false;
        let mut concern_extensions = Vec::new();
        let mut concern_calls = Vec::new();
        let mut has_other_extensions = false;
        let mut own_singleton: Vec<Span> = Vec::new();
        for stmt in flatten_statements(body) {
            if let Some(m) = stmt.as_module_node() {
                if module_name_path(&m).as_deref() == Some(&["ClassMethods".to_string()]) {
                    has_nested_carrier = true;
                    defs_in(m.body(), file, &mut spans);
                }
                continue;
            }
            if let Some(call) = stmt.as_call_node() {
                if call.receiver().is_none() {
                    let loc = call.location();
                    let span = Span {
                        file: super::sources::file_id(file),
                        start: loc.start_offset() as u32,
                        end: loc.end_offset() as u32,
                    };
                    match constant_id_str(&call.name()) {
                        "extend" => {
                            if call.block().is_none() && call.arguments().is_some_and(|args| {
                                args.arguments().len() == 1 && args.arguments().iter().any(|arg| {
                                    constant_path_of(&arg).is_some_and(|p| p.join("::") == "ActiveSupport::Concern")
                                })
                            }) {
                                concern_extensions.push(span);
                            } else {
                                has_other_extensions = true;
                            }
                        }
                        "class_methods" | "include" | "prepend" => concern_calls.push(span),
                        _ => {}
                    }
                }
                if super::util::on_self(&call)
                    && constant_id_str(&call.name()) == "class_methods"
                {
                    if let Some(block) = call.block().and_then(|b| b.as_block_node()) {
                        defs_in(block.body(), file, &mut spans);
                    }
                }
                // `included do class << self … end; def self.x … end end`:
                // the includer's singleton, hoisted by the decl walk.
                if super::util::on_self(&call)
                    && call.arguments().is_none()
                    && constant_id_str(&call.name()) == "included"
                    && let Some(body) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body())
                {
                    for inner in flatten_statements(body) {
                        if let Some(sc) = inner.as_singleton_class_node()
                            && sc.expression().as_self_node().is_some()
                            && only_defs(sc.body())
                        {
                            defs_in(sc.body(), file, &mut spans);
                        } else if let Some(def) = visibility::definition(&inner)
                            && def.receiver().is_some_and(|r| r.as_self_node().is_some())
                        {
                            spans.push(super::util::def_name_span(&def, file));
                        }
                    }
                }
                // A `class_eval` loop string's `included do`: the decl walk gives the `def self.x` it writes the
                // span one past the loop's start (`walk_decl_body_hosted`'s hook span), and it is the includer's
                // (#2278).
                if class_eval_loop_sources(&stmt, &lists).is_some_and(|sources| sources.iter().any(|source| string_writes_included_hook(source))) {
                    let at = stmt.location();
                    spans.push(Span { file: super::sources::file_id(file), start: at.start_offset() as u32 + 1, end: at.end_offset() as u32 });
                }
            }
            // `def self.included(klass); class << klass ... end; end` —
            // see `included_hook_class_methods_body`'s doc comment. The
            // third spelling of Concern's class-side carrier; needs its
            // own arm here (this is a from-scratch parse, deliberately
            // not sharing `walk_decl_body`'s result — see the doc comment
            // above this function) so the concern fold copies these
            // names onto includers exactly as it does for `class_methods
            // do` / `module ClassMethods`.
            if let Some(singleton) = stmt.as_singleton_class_node() {
                // `class << self` is a class-method carrier. Record the
                // defs so an includer receives them. `module_function`
                // is not this node and stays on the module.
                if singleton.expression().as_self_node().is_some() {
                    defs_in(singleton.body(), file, &mut own_singleton);
                    defs_in(singleton.body(), file, &mut spans);
                    // Except the module's own `def included(base)`: that
                    // hook runs when the module is included and is not
                    // copied onto includers, the same as
                    // `def self.included(base)` in the module body.
                    let hooks: Vec<_> = singleton.body().map(flatten_statements).unwrap_or_default()
                        .iter()
                        .filter_map(|stmt| visibility::definition(stmt))
                        .filter(|def| included_hook_parameter(def, true).is_some())
                        .collect();
                    for def in hooks {
                        let hook = super::util::def_name_span(&def, file);
                        spans.retain(|span| *span != hook);
                        if is_class_methods_bridge(&def, true) {
                            bridges.push(hook);
                        }
                        // `class << base` inside the hook defines includer
                        // class methods, as in the `def self.included` form.
                        if let Some(singleton_body) = included_hook_class_methods_body(&def, true) {
                            defs_in(Some(singleton_body), file, &mut spans);
                        }
                    }
                }
            }
            if let Some(def) = super::visibility::definition(&stmt) {
                if let Some(singleton_body) = included_hook_class_methods_body(&def, false) {
                    defs_in(Some(singleton_body), file, &mut spans);
                }
                if is_class_methods_bridge(&def, false) {
                    bridges.push(super::util::def_name_span(&def, file));
                }
            }
        }
        if !spans.is_empty() || !bridges.is_empty() || has_nested_carrier
            || !concern_extensions.is_empty() || has_other_extensions
        {
            out.push(ConcernClassMethodSpans {
                owner: id,
                methods: spans,
                bridges,
                has_nested_carrier,
                concern_extensions,
                concern_calls,
                has_other_extensions,
                own_singleton,
            });
        }
    }
    // Framework identity must not depend on which declarations survive
    // library-shape ingestion. This walk records binding barriers only;
    // it neither evaluates constants nor executes class bodies.
    let mut shadows = HashSet::default();
    framework_shadow_scopes(&root, &mut shadows);
    (out, shadows.into_iter().map(|scope| ClassId(Symbol::from(scope.join("::")))).collect())
}

fn framework_shadow_scopes(
    node: &ruby_prism::Node<'_>,
    out: &mut HashSet<Vec<String>>,
) {
    struct Shadows<'a> {
        scope: Vec<String>,
        out: &'a mut HashSet<Vec<String>>,
    }
    impl Shadows<'_> {
        fn literal_path(node: &ruby_prism::Node<'_>) -> Option<Vec<String>> {
            if let Some(read) = node.as_constant_read_node() {
                return Some(vec![constant_id_str(&read.name()).to_string()]);
            }
            let path = node.as_constant_path_node()?;
            let mut names = path.parent().map_or(Some(Vec::new()), |p| Self::literal_path(&p))?;
            names.push(constant_id_str(&path.name()?).to_string());
            Some(names)
        }
        fn binding(&mut self, node: &ruby_prism::Node<'_>) {
            let name = node.as_constant_write_node().map(|n| n.name())
                .or_else(|| node.as_constant_or_write_node().map(|n| n.name()))
                .or_else(|| node.as_constant_and_write_node().map(|n| n.name()))
                .or_else(|| node.as_constant_operator_write_node().map(|n| n.name()))
                .or_else(|| node.as_constant_target_node().map(|n| n.name()));
            if let Some(name) = name {
                if constant_id_str(&name) == "ActiveSupport" {
                    self.out.insert(self.scope.clone());
                }
                if self.scope == ["ActiveSupport"] && constant_id_str(&name) == "Concern" {
                    self.out.insert(Vec::new());
                }
            }
            let target = node.as_constant_path_write_node().map(|n| n.target().as_node())
                .or_else(|| node.as_constant_path_or_write_node().map(|n| n.target().as_node()))
                .or_else(|| node.as_constant_path_and_write_node().map(|n| n.target().as_node()))
                .or_else(|| node.as_constant_path_operator_write_node().map(|n| n.target().as_node()));
            let (path, name) = if let Some(target) = target {
                (Self::literal_path(&target), target.as_constant_path_node().and_then(|n| n.name()))
            } else if let Some(target) = node.as_constant_path_target_node() {
                let mut path = target.parent().map_or(Some(Vec::new()), |p| Self::literal_path(&p));
                if let (Some(path), Some(name)) = (&mut path, target.name()) {
                    path.push(constant_id_str(&name).to_string());
                }
                (path, target.name())
            } else {
                return;
            };
            let Some(path) = path else {
                if name.is_some_and(|n| matches!(constant_id_str(&n), "ActiveSupport" | "Concern")) {
                    self.out.insert(Vec::new());
                }
                return;
            };
            let parent = match path.as_slice() {
                [parent @ .., name] if name == "ActiveSupport" => Some(parent),
                [parent @ .., namespace, name] if namespace == "ActiveSupport" && name == "Concern" => Some(parent),
                _ => None,
            };
            if let Some(parent) = parent {
                self.out.insert(parent.to_vec());
                let mut relative = self.scope.clone();
                relative.extend_from_slice(parent);
                self.out.insert(relative);
            }
        }
        fn declaration(&mut self, path: ruby_prism::Node<'_>, body: Option<ruby_prism::Node<'_>>, class: bool) {
            use super::util::constant_path_is_rooted;
            let Some(names) = Self::literal_path(&path) else {
                // A dynamic namespace cannot establish a safe lookup scope.
                self.out.insert(Vec::new());
                return;
            };
            let outer = self.scope.clone();
            if path.as_constant_path_node().is_some_and(|p| constant_path_is_rooted(&p)) {
                self.scope.clear();
            }
            self.scope.extend(names);
            // Only a root module reopening preserves the framework identity;
            // nested declarations and class declarations remain barriers.
            if self.scope.last().is_some_and(|name| name == "ActiveSupport")
                && (self.scope.len() > 1 || class)
            {
                self.out.insert(self.scope[..self.scope.len() - 1].to_vec());
            }
            if self.scope.as_slice() == ["ActiveSupport", "Concern"] {
                self.out.insert(Vec::new());
            }
            if let Some(body) = body {
                ruby_prism::Visit::visit(self, &body);
            }
            self.scope = outer;
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Shadows<'_> {
        fn visit_branch_node_enter(&mut self, node: ruby_prism::Node<'pr>) { self.binding(&node); }
        fn visit_leaf_node_enter(&mut self, node: ruby_prism::Node<'pr>) { self.binding(&node); }
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            self.declaration(node.constant_path(), node.body(), false);
        }
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if let Some(superclass) = node.superclass() { self.visit(&superclass); }
            self.declaration(node.constant_path(), node.body(), true);
        }
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            if let Some(receiver) = node.receiver() { self.visit(&receiver); }
        }
    }
    ruby_prism::Visit::visit(&mut Shadows { scope: Vec::new(), out }, node);
}

pub fn ingest_concern_filters(source: &[u8], file: &str) -> ConcernFilterScan {
    let result = super::prism::parse_silent(source);
    let root = result.node();
    let mut out = ConcernFilterScan::default();
    for (scope, module) in find_all_modules_with_scope(&root) {
        let Some(name_path) = module_name_path(&module) else { continue };
        let mut full_path: Vec<String> = scope.clone();
        full_path.extend(name_path);
        let id = ClassId(Symbol::from(full_path.join("::")));

        let Some(body) = module.body() else { continue };
        let mut filters = Vec::new();
        // After every `included do`: Ruby calls the hook once
        // `append_features`, which runs the block, has returned.
        let mut hook_filters = Vec::new();
        let super_is_inert = !singleton_ancestors_beyond_concern(flatten_statements(module.body().unwrap()));
        for stmt in flatten_statements(body) {
            if read_filter_hook(&stmt, &id, file, super_is_inert, &mut hook_filters, &mut out) {
                continue;
            }
            let Some(call) = stmt.as_call_node() else { continue };
            if !super::util::on_self(&call) || constant_id_str(&call.name()) != "included" {
                continue;
            }
            let Some(block) = call.block().and_then(|b| b.as_block_node()) else { continue };
            let Some(block_body) = block.body() else { continue };
            for inner in flatten_statements(block_body) {
                ingest_included_filter_statement(&inner, file, &mut filters, &id, &mut out.refusals);
            }
        }
        filters.extend(hook_filters);
        if !filters.is_empty() {
            out.filters.push((id, filters));
        }
    }
    out
}

/// What one file's `included do` blocks declare for controllers.
#[derive(Default)]
pub struct ConcernFilterScan {
    pub filters: Vec<(ClassId, Vec<crate::dialect::Filter>)>,
    /// `(module, file, message)`, for [`crate::App::concern_filter_refusals`].
    pub refusals: Vec<(ClassId, String, String)>,
    /// See [`crate::App::concern_hook_modules`].
    pub hook_modules: Vec<ClassId>,
    /// See [`crate::App::modelled_included_hooks`].
    pub modelled_hooks: Vec<Span>,
    /// See [`crate::App::unguarded_included_hooks`].
    pub unguarded_hooks: Vec<Span>,
}

fn ingest_included_filter_statement(
    inner: &Node<'_>,
    file: &str,
    filters: &mut Vec<crate::dialect::Filter>,
    module: &ClassId,
    refusals: &mut Vec<(ClassId, String, String)>,
) {
    let refusal = |message: String| (module.clone(), file.to_string(), message);
    match super::controller::parse_filter_call(inner, file) {
        Ok(Some(fs)) => filters.extend(fs),
        // `parse_filter_call` returns `Err` for a scope or condition
        // it cannot read (refused rather than silently applied to
        // every action -- that function's doc comment).
        Err(err) => refusals.push(refusal(match err {
            IngestError::Unsupported { message, .. } => message,
            other => other.to_string(),
        })),
        Ok(None) => {
            if let Some(guarded) = controller_callback_guarded_body(inner) {
                for stmt in guarded {
                    ingest_included_filter_statement(&stmt, file, filters, module, refusals);
                }
            } else if let Some(f) = content_security_policy_filter(inner, file) {
                filters.push(f);
            } else if let Some(f) = block_form_concern_filter(inner, file) {
                filters.push(f);
            } else if let Some(f) = rescue_from_concern_filter(inner, file) {
                filters.push(f);
            } else if let Some(name) = callback_macro_name(inner) {
                // A callback macro `parse_filter_call` does not model
                // (`append_before_action`, `self.before_action`, a forgery
                // declaration with `prepend:` or a custom `store:`) changes
                // how every includer handles requests.
                refusals.push(refusal(format!(
                    "controller concern macro not recognized: `{name}` (its effect is dropped from the output)"
                )));
            } else if let Some(name) = conditional_callback_macro_name(inner) {
                // Whether a filter behind this guard registers is decided
                // as the class loads, and ingest cannot decide it.
                refusals.push(refusal(format!(
                    "controller concern `{name}` under a condition is not modelled (its effect is dropped from the output)"
                )));
            } else if let Some(name) = nested_callback_macro_name(inner) {
                // `%i[a b].each { |f| before_action f }`, `with_options`, ...
                refusals.push(refusal(format!(
                    "controller concern `{name}` inside another statement is not modelled (its effect is dropped from the output)"
                )));
            } else {
                record_concern_csp_divergence(inner, file);
            }
        }
    }
}

/// `stmt` when it defines an include-time hook that registers filters:
/// reads it, or refuses it. False for anything else.
fn read_filter_hook(
    stmt: &Node<'_>,
    module: &ClassId,
    file: &str,
    super_is_inert: bool,
    filters: &mut Vec<crate::dialect::Filter>,
    out: &mut ConcernFilterScan,
) -> bool {
    // The hooks `class << self` opens are refused below, not read.
    if let Some(singleton) = stmt.as_singleton_class_node() {
        if singleton.expression().as_self_node().is_none() {
            return false;
        }
        let names: Vec<_> = singleton
            .body()
            .map(flatten_statements)
            .unwrap_or_default()
            .iter()
            .filter_map(visibility::definition)
            .filter_map(|def| Some((hook_parameter(&def, true)?, def)))
            .filter_map(|(param, def)| hook_callback_macro(&def, &param))
            .collect();
        for name in &names {
            refuse_filter_hook(name, module, file, out);
        }
        return !names.is_empty();
    }
    let Some(def) = visibility::definition(stmt) else { return false };
    let Some(param) = hook_parameter(&def, false) else { return false };
    let Some(name) = hook_callback_macro(&def, &param) else { return false };
    let read = (constant_id_str(&def.name()) == "included").then(|| hook_filters(&def, &param, file, super_is_inert)).flatten();
    let Some((read, unguarded)) = read else {
        refuse_filter_hook(name, module, file, out);
        return true;
    };
    filters.extend(read);
    out.hook_modules.push(module.clone());
    let span = super::util::def_name_span(&def, file);
    out.modelled_hooks.push(span);
    if unguarded {
        out.unguarded_hooks.push(span);
    }
    true
}

fn refuse_filter_hook(name: &str, module: &ClassId, file: &str, out: &mut ConcernFilterScan) {
    out.hook_modules.push(module.clone());
    out.refusals.push((
        module.clone(),
        file.to_string(),
        format!(
            "controller concern `{name}` in a `self.included` hook is not modelled (its effect is dropped from the output)"
        ),
    ));
}

/// The parameter of `self.included`, `self.append_features` or
/// `self.prepended`.
fn hook_parameter(def: &ruby_prism::DefNode<'_>, in_singleton_class: bool) -> Option<String> {
    if constant_id_str(&def.name()) != "prepended" {
        return included_hook_parameter(def, in_singleton_class);
    }
    if def.receiver().is_some_and(|r| r.as_self_node().is_some()) == in_singleton_class {
        return None;
    }
    let params = def.parameters()?;
    let [only] = params.requireds().iter().collect::<Vec<_>>().try_into().ok()?;
    Some(constant_id_str(&only.as_required_parameter_node()?.name()).to_string())
}

/// Every filter a hook registers, and whether one registers with no
/// guard, or `None` unless the whole hook is shapes this reads: a hook
/// kept for its other statements would run the filter's registration
/// again at load.
fn hook_filters(
    def: &ruby_prism::DefNode<'_>,
    param: &str,
    file: &str,
    super_is_inert: bool,
) -> Option<(Vec<crate::dialect::Filter>, bool)> {
    let mut read = HookRead { param, file, super_is_inert, filters: Vec::new(), unguarded: false };
    flatten_statements(def.body()?)
        .iter()
        .all(|stmt| read.statement(stmt, false, false))
        .then_some((read.filters, read.unguarded))
}

struct HookRead<'a> {
    param: &'a str,
    file: &'a str,
    super_is_inert: bool,
    filters: Vec<crate::dialect::Filter>,
    unguarded: bool,
}

impl HookRead<'_> {
    /// One hook statement: a `super` that reaches nothing the emitted
    /// controller would miss, `base.<macro>`, `base.class_eval { ... }`
    /// or `instance_eval`, each optionally under a guard Rails answers
    /// true on a controller. Inside the eval block the receiver of a
    /// macro is implicit, and `self` is `base`.
    fn statement(&mut self, stmt: &Node<'_>, in_eval: bool, guarded: bool) -> bool {
        if stmt.as_forwarding_super_node().is_some() || stmt.as_super_node().is_some() {
            return !in_eval && self.super_is_inert && is_bare_forward(stmt, self.param);
        }
        if let Some(body) = decided_hook_guard_body(stmt, self.param, in_eval) {
            return body.iter().all(|inner| self.statement(inner, in_eval, true));
        }
        let Some(call) = stmt.as_call_node() else { return false };
        if !in_eval && receiver_is_local(call.receiver(), self.param) {
            if let Some(body) = hook_eval_body(&call) {
                return body.iter().all(|inner| self.statement(inner, true, guarded));
            }
        }
        // Outside an eval block only `base.<macro>` reaches the includer: a bare
        // call in the hook runs on the module itself.
        if !in_eval && !receiver_is_local(call.receiver(), self.param) {
            return false;
        }
        let receiver = (!in_eval).then_some(self.param);
        let read = match super::controller::parse_filter_call_on(stmt, self.file, receiver) {
            Ok(Some(read)) => read,
            Ok(None) if in_eval => match block_form_concern_filter(stmt, self.file) {
                Some(filter) => vec![filter],
                None => return false,
            },
            _ => return false,
        };
        self.filters.extend(read);
        self.unguarded |= !guarded;
        true
    }
}

/// `super` or `super(base)`, with no block: what `ActiveSupport::Concern#included`
/// hands on to `Module#included`, which does nothing. `super()` raises
/// without a Concern, and a block is one the Concern keeps.
fn is_bare_forward(stmt: &Node<'_>, param: &str) -> bool {
    if let Some(forward) = stmt.as_forwarding_super_node() {
        return forward.block().is_none();
    }
    let Some(explicit) = stmt.as_super_node() else { return false };
    if explicit.block().is_some() {
        return false;
    }
    let args: Vec<_> = explicit.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    matches!(args.as_slice(), [only] if only.as_local_variable_read_node().is_some_and(|read| constant_id_str(&read.name()) == param))
}

/// Whether a module's singleton class gets more than `ActiveSupport::Concern`:
/// an `extend`, or an `include`/`prepend` in `class << self` or through
/// `singleton_class`. `super` in its `included` reaches that method, and
/// a hook dropped from the emitted module cannot run it.
fn singleton_ancestors_beyond_concern(statements: Vec<Node<'_>>) -> bool {
    statements.iter().any(|stmt| {
        if let Some(singleton) = stmt.as_singleton_class_node() {
            return singleton.expression().as_self_node().is_some()
                && singleton.body().map(flatten_statements).unwrap_or_default().iter().any(|inner| {
                    inner.as_call_node().is_some_and(|call| {
                        call.receiver().is_none()
                            && matches!(constant_id_str(&call.name()), "include" | "prepend" | "extend")
                    })
                });
        }
        let Some(call) = stmt.as_call_node() else { return false };
        let on_singleton_class = call.receiver().and_then(|r| r.as_call_node()).is_some_and(|recv| {
            constant_id_str(&recv.name()) == "singleton_class" && recv.arguments().is_none()
        });
        let on_module = call.receiver().is_none_or(|r| r.as_self_node().is_some());
        on_singleton_class
            || (on_module
                && constant_id_str(&call.name()) == "extend"
                && !call.arguments().is_some_and(|args| {
                    let args: Vec<_> = args.arguments().iter().collect();
                    matches!(args.as_slice(), [only] if constant_path_of(only).is_some_and(|p| p.join("::") == "ActiveSupport::Concern"))
                }))
    })
}

fn receiver_is_local(receiver: Option<Node<'_>>, local: &str) -> bool {
    receiver.is_some_and(|r| {
        r.as_local_variable_read_node().is_some_and(|read| constant_id_str(&read.name()) == local)
    })
}

/// The statements of `base.class_eval do ... end` or `instance_eval`,
/// with a literal block that takes no parameters.
fn hook_eval_body<'pr>(call: &ruby_prism::CallNode<'pr>) -> Option<Vec<Node<'pr>>> {
    if !matches!(constant_id_str(&call.name()), "class_eval" | "instance_eval") || call.arguments().is_some() {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    if block.parameters().is_some() {
        return None;
    }
    Some(block.body().map(flatten_statements).unwrap_or_default())
}

/// The statements under a guard every controller answers true:
/// `respond_to?(:macro)` or `methods.include?(:macro)`, asked of `base`,
/// or of the implicit receiver inside an eval block. A guard with an
/// `else` is not one of these.
fn decided_hook_guard_body<'pr>(stmt: &Node<'pr>, param: &str, in_eval: bool) -> Option<Vec<Node<'pr>>> {
    let if_node = stmt.as_if_node()?;
    if if_node.subsequent().is_some() {
        return None;
    }
    let is_base = |receiver: Option<Node<'_>>| match receiver {
        None => in_eval,
        Some(node) => (in_eval && node.as_self_node().is_some()) || receiver_is_local(Some(node), param),
    };
    let predicate = if_node.predicate().as_call_node()?;
    let asks_base = match constant_id_str(&predicate.name()) {
        "respond_to?" => is_base(predicate.receiver()),
        "include?" => predicate.receiver().and_then(|r| r.as_call_node()).is_some_and(|methods| {
            constant_id_str(&methods.name()) == "methods"
                && methods.arguments().is_none()
                && is_base(methods.receiver())
        }),
        _ => false,
    };
    if !asks_base {
        return None;
    }
    let args: Vec<_> = predicate.arguments()?.arguments().iter().collect();
    let [arg] = args.as_slice() else { return None };
    if !CONTROLLER_CALLBACK_MACROS.contains(&symbol_value(arg)?.as_str()) {
        return None;
    }
    Some(if_node.statements().map(|s| flatten_statements(s.as_node())).unwrap_or_default())
}

/// A callback macro a hook registers on `base`, however it is spelled,
/// including through `send`.
fn hook_callback_macro(def: &ruby_prism::DefNode<'_>, param: &str) -> Option<&'static str> {
    struct Finder<'a> {
        param: &'a str,
        found: Option<&'static str>,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Finder<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if self.found.is_none() {
                let on_param = receiver_is_local(node.receiver(), self.param);
                let name = constant_id_str(&node.name());
                let macro_named = |name: &str| CONTROLLER_CALLBACK_MACROS.iter().find(|m| **m == name).copied();
                self.found = if on_param {
                    macro_named(name)
                } else {
                    callback_macro_name(&node.as_node())
                };
                if self.found.is_none()
                    && (on_param || node.receiver().is_none_or(|r| r.as_self_node().is_some()))
                    && matches!(name, "send" | "public_send" | "__send__")
                {
                    self.found = node
                        .arguments()
                        .and_then(|a| a.arguments().iter().next())
                        .and_then(|first| symbol_value(&first))
                        .and_then(|sent| macro_named(&sent));
                }
            }
            ruby_prism::visit_call_node(self, node);
        }
        fn visit_def_node(&mut self, _: &ruby_prism::DefNode<'pr>) {}
        fn visit_class_node(&mut self, _: &ruby_prism::ClassNode<'pr>) {}
        fn visit_module_node(&mut self, _: &ruby_prism::ModuleNode<'pr>) {}
    }
    let mut finder = Finder { param, found: None };
    ruby_prism::Visit::visit(&mut finder, &def.body()?);
    finder.found
}

/// A callback macro called from anywhere under `stmt`, not counting the
/// bodies of methods and classes it defines.
fn nested_callback_macro_name(stmt: &Node<'_>) -> Option<&'static str> {
    struct Finder(Option<&'static str>);
    impl<'pr> ruby_prism::Visit<'pr> for Finder {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if self.0.is_none() {
                self.0 = callback_macro_name(&node.as_node());
            }
            ruby_prism::visit_call_node(self, node);
        }
        fn visit_def_node(&mut self, _: &ruby_prism::DefNode<'pr>) {}
        fn visit_class_node(&mut self, _: &ruby_prism::ClassNode<'pr>) {}
        fn visit_module_node(&mut self, _: &ruby_prism::ModuleNode<'pr>) {}
    }
    let mut finder = Finder(None);
    ruby_prism::Visit::visit(&mut finder, stmt);
    finder.0
}

/// The class methods `AbstractController::Callbacks` and
/// `RequestForgeryProtection` give every controller.
pub(super) fn is_controller_callback_macro(name: &str) -> bool {
    CONTROLLER_CALLBACK_MACROS.contains(&name)
}

const CONTROLLER_CALLBACK_MACROS: &[&str] = &[
    "before_action",
    "prepend_before_action",
    "append_before_action",
    "skip_before_action",
    "around_action",
    "prepend_around_action",
    "append_around_action",
    "skip_around_action",
    "after_action",
    "prepend_after_action",
    "append_after_action",
    "skip_after_action",
    "protect_from_forgery",
    "skip_forgery_protection",
];

/// The statements under `if respond_to?(:before_action)` (modifier or
/// block form) in an `included` block. Its filters only ever reach a
/// controller (`App::concern_filters`), and a controller class answers
/// true for every callback macro, so the `if` branch is the one Rails runs.
fn controller_callback_guarded_body<'pr>(stmt: &Node<'pr>) -> Option<Vec<Node<'pr>>> {
    let if_node = stmt.as_if_node()?;
    let predicate = if_node.predicate().as_call_node()?;
    if predicate.receiver().is_some_and(|r| r.as_self_node().is_none())
        || constant_id_str(&predicate.name()) != "respond_to?"
    {
        return None;
    }
    let args: Vec<_> = predicate.arguments()?.arguments().iter().collect();
    let [arg] = args.as_slice() else { return None };
    if !CONTROLLER_CALLBACK_MACROS.contains(&symbol_value(arg)?.as_str()) {
        return None;
    }
    Some(if_node.statements().map(|s| flatten_statements(s.as_node())).unwrap_or_default())
}

/// A callback macro anywhere under an `if` / `unless` that
/// `controller_callback_guarded_body` does not decide.
fn conditional_callback_macro_name(stmt: &Node<'_>) -> Option<&'static str> {
    let branches: Vec<Node<'_>> = if let Some(if_node) = stmt.as_if_node() {
        if_node.statements().map(|s| s.as_node()).into_iter().chain(if_node.subsequent()).collect()
    } else if let Some(unless) = stmt.as_unless_node() {
        unless
            .statements()
            .map(|s| s.as_node())
            .into_iter()
            .chain(unless.else_clause().and_then(|e| e.statements()).map(|s| s.as_node()))
            .collect()
    } else if let Some(else_node) = stmt.as_else_node() {
        else_node.statements().map(|s| s.as_node()).into_iter().collect()
    } else {
        return None;
    };
    branches
        .into_iter()
        .flat_map(flatten_statements)
        .find_map(|inner| callback_macro_name(&inner).or_else(|| conditional_callback_macro_name(&inner)))
}

/// A callback macro called receiverless or on `self`; both reach the
/// includer, since Rails runs the `included` block on it.
fn callback_macro_name(stmt: &Node<'_>) -> Option<&'static str> {
    let call = stmt.as_call_node()?;
    if call.receiver().is_some_and(|r| r.as_self_node().is_none()) {
        return None;
    }
    let name = constant_id_str(&call.name());
    CONTROLLER_CALLBACK_MACROS.iter().find(|m| **m == name).copied()
}

/// `content_security_policy if: -> { … } do |policy| … end` inside
/// `included do`. Rails registers that as a before_action which
/// `instance_exec`s the block with the request policy. The lowering
/// inlines a before_action body, so this rewrites the call into that
/// shape and replaces the `|policy|` parameter with
/// `request.content_security_policy` (memoized, so the header writer
/// sees the same object). A bare block of literal directive calls is
/// not rewritten: `record_concern_csp_divergence` records that shape.
fn content_security_policy_filter(
    stmt: &ruby_prism::Node<'_>,
    file: &str,
) -> Option<crate::dialect::Filter> {
    use crate::dialect::{Filter, FilterKind};
    let call = stmt.as_call_node()?;
    if call.receiver().is_some()
        || call.block().is_none()
        || constant_id_str(&call.name()) != "content_security_policy"
    {
        return None;
    }
    let mut expr = ingest_expr(stmt, file).ok()?;
    // A bare block of literal directive calls is main's futamura
    // divergence (`csp_block_is_recognized`): recording it, and not
    // splicing a filter, is what keeps that route on the lowered app
    // without claiming a header. Campfire's concern is
    // `content_security_policy if: -> { … } do |policy|`, which carries
    // arguments, so it still lowers here.
    if call.arguments().is_none() {
        if let crate::expr::ExprNode::Send { block: Some(blk), .. } = &*expr.node {
            if super::app::csp_block_is_recognized(blk) {
                return None;
            }
        }
    }
    if !rewrite_csp_call_to_before_action(&mut expr) {
        return None;
    }
    Some(Filter {
        target_span: crate::span::Span::synthetic(),
        kind: FilterKind::Before,
        target: crate::ident::Symbol::from("__block__"),
        from_concern: None,
        only: Vec::new(),
        except: Vec::new(),
        only_style: crate::expr::ArrayStyle::default(),
        except_style: crate::expr::ArrayStyle::default(),
        if_cond: None,
        unless_cond: None,
        if_cond_expr: None,
        unless_cond_expr: None,
        unread_guard: false,
        unread_options: false,
        only_present: false,
        block: Some(expr),
        prepend: false,
        forgery_strategy: None,
    })
}

fn rewrite_csp_call_to_before_action(expr: &mut crate::expr::Expr) -> bool {
    use crate::expr::ExprNode;
    let ExprNode::Send { method, block, .. } = &mut *expr.node else {
        return false;
    };
    if method.as_str() != "content_security_policy" {
        return false;
    }
    *method = crate::ident::Symbol::from("before_action");
    let Some(block) = block else { return false };
    let ExprNode::Lambda { body, .. } = &mut *block.node else { return false };
    replace_policy_param(body);
    true
}

fn replace_policy_param(expr: &mut crate::expr::Expr) {
    use crate::expr::ExprNode;
    if let ExprNode::Var { name, .. } = &*expr.node {
        if name.as_str() == "policy" {
            let span = expr.span;
            *expr = request_content_security_policy(span);
            return;
        }
    }
    expr.node.for_each_child_mut(&mut |child| replace_policy_param(child));
}

fn request_content_security_policy(span: crate::span::Span) -> crate::expr::Expr {
    use crate::expr::{Expr, ExprNode};
    let request = Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: crate::ident::Symbol::from("request"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    );
    Expr::new(
        span,
        ExprNode::Send {
            recv: Some(request),
            method: crate::ident::Symbol::from("content_security_policy"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    )
}

/// A block-form filter in a concern's `included do` — campfire's
/// `SetCurrentRequest` is nothing but `before_action do Current.request =
/// request end`. `parse_filter_call` returns `None` for it (no symbol
/// target), so it fell off the chain entirely: the splice never carried
/// it into any controller, the trace never listed it, and the emitted
/// controllers never set `Current.request`. Captured here as a `Filter`
/// whose `block` is the whole call, kept IN ORDER among the named
/// filters; the splice turns it back into the `Unknown` body item a
/// controller's own block-form filter is, so one lowering serves both.
/// The `__block__` target is a placeholder the splice never emits.
fn block_form_concern_filter(stmt: &ruby_prism::Node<'_>, file: &str) -> Option<crate::dialect::Filter> {
    use crate::dialect::{Filter, FilterKind};
    let call = stmt.as_call_node()?;
    if call.receiver().is_some() || call.block().is_none() {
        return None;
    }
    let kind = match constant_id_str(&call.name()) {
        "before_action" | "append_before_action" => FilterKind::Before,
        "around_action" | "append_around_action" => FilterKind::Around,
        "after_action" | "append_after_action" => FilterKind::After,
        _ => return None,
    };
    let expr = ingest_expr(stmt, file).ok()?;
    Some(Filter {
        target_span: crate::span::Span::synthetic(),
        kind,
        target: Symbol::from("__block__"),
        from_concern: None,
        only: Vec::new(),
        except: Vec::new(),
        only_style: crate::expr::ArrayStyle::default(),
        except_style: crate::expr::ArrayStyle::default(),
        if_cond: None,
        unless_cond: None,
        if_cond_expr: None,
        unless_cond_expr: None,
        unread_guard: false,
        unread_options: false,
        only_present: false,
        block: Some(expr),
        prepend: false,
        forgery_strategy: None,
    })
}

/// A `rescue_from ExceptionClass, with: :handler` (or block-form `rescue_from`)
/// inside a concern's `included do … end` block. Spliced into every including
/// controller as a `ControllerBodyItem::Unknown` at the `include` site (just
/// like `block_form_concern_filter`), where `collect_rescue_handlers` lowers
/// it identically to a controller-body `rescue_from`.
fn rescue_from_concern_filter(stmt: &ruby_prism::Node<'_>, file: &str) -> Option<crate::dialect::Filter> {
    use crate::dialect::{Filter, FilterKind};
    let call = stmt.as_call_node()?;
    if call.receiver().is_some() || constant_id_str(&call.name()) != "rescue_from" {
        return None;
    }
    let expr = ingest_expr(stmt, file).ok()?;
    Some(Filter {
        target_span: crate::span::Span::synthetic(),
        kind: FilterKind::Before,
        target: Symbol::from("__block__"),
        from_concern: None,
        only: Vec::new(),
        except: Vec::new(),
        only_style: crate::expr::ArrayStyle::default(),
        except_style: crate::expr::ArrayStyle::default(),
        if_cond: None,
        unless_cond: None,
        if_cond_expr: None,
        unless_cond_expr: None,
        unread_guard: false,
        unread_options: false,
        only_present: false,
        block: Some(expr),
        prepend: false,
        forgery_strategy: None,
    })
}

/// A `content_security_policy do |p| … end` statement inside a
/// concern's `included do` block, read the same way a controller's own
/// class-body declaration is (`ingest::app::csp_block_is_recognized`) —
/// INTERIM, rubys/roundhouse#58 CSP option 2: until CSP is modelled, a
/// block whose directives this ingest can read is a recorded
/// divergence rather than a silent drop, and never blocks a route (no
/// item from it is spliced into any includer's body, so there is
/// nothing here for `routes::plan`'s gap-blocking to attribute to one —
/// see that module's doc comment on concern-only gaps). A stranger
/// form is left exactly as every OTHER statement this loop doesn't
/// recognize: dropped with no gap, unchanged from today.
fn record_concern_csp_divergence(stmt: &ruby_prism::Node<'_>, file: &str) {
    let Some(call) = stmt.as_call_node() else { return };
    // `arguments().is_some()` excludes `content_security_policy only:
    // :player do … end` — Rails scopes that policy to one action,
    // which this ingest doesn't model, so it keeps today's (silent)
    // drop regardless of how plain the block looks.
    if call.receiver().is_some()
        || constant_id_str(&call.name()) != "content_security_policy"
        || call.arguments().is_some()
        || call.block().is_none()
    {
        return;
    }
    let Ok(expr) = ingest_expr(stmt, file) else { return };
    let crate::expr::ExprNode::Send { block: Some(blk), .. } = &*expr.node else { return };
    if super::app::csp_block_is_recognized(blk) {
        super::survey::record(&super::IngestError::Unsupported {
            file: file.to_string(),
            message: super::app::CSP_DIVERGENCE_MESSAGE.to_string(),
        });
    }
}

/// Model DSL declared inside a concern module's `included do` block —
/// `Account::Associations` holds `has_many :statuses` etc. — captured
/// as classified [`crate::dialect::ModelBodyItem`]s per module. Rails
/// evaluates the block in each including model's class body, so these
/// items belong to every includer; analyze registers them (via
/// `App::concern_model_items`) exactly like the model's own
/// declarations. Only the DSL shapes (associations, scopes,
/// validations, callbacks) are kept — arbitrary statements stay with
/// the module. `with_options … do` wrappers are descended (their
/// kwargs refine defaults — `dependent:`, `inverse_of:` — that don't
/// affect the association's type); an item the classifier rejects is
/// survey-recorded and skipped so one exotic line doesn't cost the
/// rest of the block.
/// True when an Unknown body item is a receiverless block-form call to
/// a lifecycle hook the callback lowering handles.
fn unknown_is_block_callback(item: &crate::dialect::ModelBodyItem) -> bool {
    let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { return false };
    // The lowering's own recognizer, so a concern keeps exactly the
    // callbacks a model body would: blocks, zero-arity lambda arguments
    // (`before_update -> { @replaced = … }`) and their `on:` hash.
    crate::lower::model_to_library::block_callback_shape(expr).is_some()
}

/// Model-DSL MACROS that a lowering expands back out of the
/// `ModelBodyItem::Unknown` holding pen rather than from a variant of
/// their own — `lower::attached`, `lower::rich_text`,
/// `lower::secure_token`, `lower::secure_password`, `lower::has_json`,
/// `lower::typed_store`, `lower::broadcasts`.
///
/// Each one is per-includer DSL exactly like a `has_many`, so a
/// concern's `included do` has to carry it. It didn't: campfire's
/// `Message::Attachment` declares `has_one_attached :attachment` there,
/// the item was dropped on the floor, and `Message#attachment` was
/// never synthesized — six tests died on `undefined local variable or
/// method 'attachment'` while the concern's own `attachment?`, which
/// calls it, emitted right beside the hole.
///
/// Named, not inferred: `Unknown` is a holding pen for everything the
/// classifier doesn't claim, and most of what lands there really does
/// belong to the module rather than to its includers.
const CONCERN_MODEL_MACROS: &[&str] = &[
    "generates_token_for",
    "has_one_attached",
    "has_many_attached",
    "has_rich_text",
    "has_markdown",
    "has_secure_token",
    "has_secure_password",
    "has_json",
    "typed_store",
    "broadcasts_to",
    "delegate",
    // Devise's scope declaration: `devise :database_authenticatable, …`
    // in a concern's `included do` (Jumpstart's `User::Authenticatable`)
    // makes every includer a Devise scope exactly as a direct call in
    // the model body does; `analyze::registry::controllers` reads it
    // off `model.body` for `current_<scope>` and friends.
    "devise",
    // `included do include Other end` runs on the includer: spliced
    // after the includer's own `include` line, `Other` sits ahead of
    // this concern in the lookup order, as in Ruby.
    "include",
];

/// Unclaimed direct `included do` statements run in each includer's
/// class body. Visibility and definition statements keep their refusal.
fn carries_to_includer(item: &crate::dialect::ModelBodyItem) -> bool {
    use crate::expr::ExprNode;
    let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { return false };
    match &*expr.node {
        // Concern ingestion already records these declaration gaps.
        ExprNode::Send { recv: None, method, block: Some(_), .. }
            if matches!(method.as_str(), "aasm" | "state_machine") =>
        {
            false
        }
        ExprNode::Send { recv: None, method, .. } => !matches!(
            method.as_str(),
            "private"
                | "protected"
                | "public"
                | "private_class_method"
                | "public_class_method"
                | "module_function"
                | "private_constant"
                | "public_constant"
                | "attr_reader"
                | "attr_writer"
                | "attr_accessor"
                | "alias_method"
                | "define_method"
                | "remove_method"
                | "undef_method"
        ),
        _ => true,
    }
}

/// True when an Unknown body item is one of [`CONCERN_MODEL_MACROS`].
/// The block form counts — `has_one_attached :avatar do |attachable|
/// attachable.variant … end` declares variants we don't model, and the
/// attachment half still has to expand.
fn unknown_is_model_macro(item: &crate::dialect::ModelBodyItem) -> bool {
    use crate::expr::ExprNode;
    let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { return false };
    let ExprNode::Send { recv: None, method, .. } = &*expr.node else { return false };
    CONCERN_MODEL_MACROS.contains(&method.as_str())
}

/// Re-export: table payload lives next to [`super::model::EnumExpansion`].
pub use super::model::ConcernEnumDecl;

/// Second return value: `enum` columns declared inside an `included
/// do`, keyed by the concern module. They belong to every includer
/// exactly as the DSL items do; the splice folds them into each
/// including model's own `enums` table (and `enum_defaults` when
/// `default:` is present).
pub type ConcernModelItems = (
    Vec<(ClassId, Vec<crate::dialect::ModelBodyItem>)>,
    Vec<(ClassId, Vec<ConcernEnumDecl>)>,
);

/// Items declared behind a guard on the includer, keyed by module (see
/// [`crate::app::App::concern_guarded_items`]).
pub type ConcernGuardedItems = Vec<(ClassId, Vec<crate::app::ConcernGuardedItem>)>;

/// The class-variable seeds a concern's `included do` block sets, keyed by
/// module: `cattr_accessor :cap, default: 3` there is a `@@cap = 3` on
/// every includer, which the splice gives it (see
/// [`crate::app::App::concern_class_attr_defaults`]).
pub type ConcernClassAttrDefaults = Vec<(ClassId, IndexMap<Symbol, Expr>)>;

/// `X if self == A`, `X unless self == A`, `X if self != A`,
/// `X if in?([A, B])` (also `self.in?`, `A == self`), or the block form
/// `if self == A ... end`: the guard and the guarded statements. `None`
/// for any other `if` / `unless`, or one with an `else`.
fn includer_guarded_stmts<'pr>(
    stmt: &ruby_prism::Node<'pr>,
    file: &str,
) -> Option<Vec<(crate::app::IncluderGuard, Vec<ruby_prism::Node<'pr>>)>> {
    let (predicate, body, otherwise, unless) = if let Some(n) = stmt.as_if_node() {
        let otherwise = match n.subsequent() {
            None => None,
            Some(other) => Some(other.as_else_node()?.statements()?),
        };
        (n.predicate(), n.statements()?, otherwise, false)
    } else if let Some(n) = stmt.as_unless_node() {
        (n.predicate(), n.statements()?, n.else_clause().and_then(|e| e.statements()), true)
    } else {
        return None;
    };
    let body: Vec<_> = body.body().iter().collect();
    if body.is_empty() {
        return None;
    }
    let cond = super::expr::ingest_expr(&predicate, file).ok()?;
    let (guard, negate) = match includer_guard_classes(&cond) {
        Some((classes, negate)) => (crate::app::IncluderGuard { classes, negate: false, asked: None }, negate),
        None => (crate::app::IncluderGuard { classes: Vec::new(), negate: false, asked: Some(includer_predicate(&cond)?) }, false),
    };
    let held = negate != unless;
    let mut out = vec![(crate::app::IncluderGuard { negate: held, ..guard.clone() }, body)];
    if let Some(otherwise) = otherwise {
        out.push((crate::app::IncluderGuard { negate: !held, ..guard }, otherwise.body().iter().collect()));
    }
    Some(out)
}

/// `Module.predicate?(self)`: a module's question about the includer, as Devise's `Devise::Orm.active_record?(self)`.
// Not any such question: one no hook answers would drop both branches without a word, where the statement is otherwise reported.
fn includer_predicate(cond: &crate::expr::Expr) -> Option<(String, String)> {
    use crate::expr::ExprNode;
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*cond.node else { return None };
    let ExprNode::Const { path } = &*recv.node else { return None };
    let module = path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::");
    match args.as_slice() {
        [arg] if matches!(&*arg.node, ExprNode::SelfRef) && super::gem_hooks::asks_of_the_model(&module, method.as_str()) => {
            Some((module, method.as_str().to_string()))
        }
        _ => None,
    }
}

fn includer_guard_classes(cond: &crate::expr::Expr) -> Option<(Vec<String>, bool)> {
    use crate::expr::ExprNode;
    let const_name = |e: &crate::expr::Expr| match &*e.node {
        ExprNode::Const { path } => Some(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")),
        _ => None,
    };
    let is_self = |e: &crate::expr::Expr| matches!(&*e.node, ExprNode::SelfRef);
    let ExprNode::Send { recv, method, args, block: None, .. } = &*cond.node else { return None };
    match (method.as_str(), recv, args.as_slice()) {
        ("==" | "!=", Some(r), [a]) => {
            let name = if is_self(r) { const_name(a)? } else if is_self(a) { const_name(r)? } else { return None };
            Some((vec![name], method.as_str() == "!="))
        }
        ("in?", r, [list]) if r.as_ref().is_none_or(|r| is_self(r)) => {
            let ExprNode::Array { elements, .. } = &*list.node else { return None };
            let names = elements.iter().map(const_name).collect::<Option<Vec<_>>>()?;
            (!names.is_empty()).then_some((names, false))
        }
        _ => None,
    }
}

/// A statement of a concern's `included do` block, or the items a
/// `with_options` block in it merges into (`walk_concern_dsl`).
enum ConcernDsl<'pr> {
    Stmt(ruby_prism::Node<'pr>),
    Merged(Vec<crate::dialect::ModelBodyItem>),
}

/// `walk_dsl_stmts` for a concern's `included do`, with each `with_options`
/// block merged as the model walk merges it (`model::with_options::expand`):
/// flattened, its calls lost their options (`class_name:`), so a
/// `has_many` read a class named after itself. A block that doesn't merge
/// wholly into associations, scopes, validations and callbacks is
/// flattened as before.
fn walk_concern_dsl<'pr>(
    body: ruby_prism::Node<'pr>,
    owner: &ClassId,
    file: &str,
    consts: &super::model::ClassConsts,
    out: &mut Vec<ConcernDsl<'pr>>,
) {
    for stmt in flatten_statements(body) {
        if let Some(call) = stmt.as_call_node()
            && super::model::with_options::is_with_options(&call)
            && call.block().and_then(|b| b.as_block_node()).is_some()
        {
            // A gap `expand` records (a `validates` option it drops) and
            // its warning stay when its items are taken, as the model walk
            // keeps them; the flattened walk ingests the same calls again,
            // so the fallback rewinds both.
            let mark = super::survey::mark();
            let warned = super::prism::mark();
            let merged = super::model::with_options::expand(&call, &[], owner, file, consts);
            match merged {
                Ok(items)
                    if !items.is_empty()
                        && items.iter().all(|item| matches!(item,
                            crate::dialect::ModelBodyItem::Association { .. }
                            | crate::dialect::ModelBodyItem::Scope { .. }
                            | crate::dialect::ModelBodyItem::Validation { .. }
                            | crate::dialect::ModelBodyItem::Callback { .. })) =>
                {
                    out.push(ConcernDsl::Merged(items));
                }
                _ => {
                    super::survey::rewind(mark);
                    super::prism::rewind(warned);
                    let mut flat = Vec::new();
                    walk_dsl_stmts(stmt, &mut flat);
                    out.extend(flat.into_iter().map(ConcernDsl::Stmt));
                }
            }
            continue;
        }
        out.push(ConcernDsl::Stmt(stmt));
    }
}

fn walk_dsl_stmts<'pr>(body: ruby_prism::Node<'pr>, out: &mut Vec<ruby_prism::Node<'pr>>) {
    for stmt in flatten_statements(body) {
        if let Some(call) = stmt.as_call_node() {
            if call.receiver().is_none()
                && constant_id_str(&call.name()) == "with_options"
            {
                if let Some(block) = call.block().and_then(|b| b.as_block_node()) {
                    if let Some(inner) = block.body() {
                        walk_dsl_stmts(inner, out);
                    }
                    continue;
                }
            }
        }
        out.push(stmt);
    }
}

/// Only blocks with a retained candidate have a per-includer refusal gate.
/// Reuse the collector's traversal and IR recognizer, not a broader AST search.
pub(super) fn included_has_accessor(body: ruby_prism::Node<'_>, owner: &ClassId, file: &str) -> bool {
    let mut stmts = Vec::new();
    walk_dsl_stmts(body, &mut stmts);
    // A probe: what it builds is discarded, so is what it reports. Its
    // gaps would otherwise be recorded (and printed) a second time per
    // includer, with no constants to fold, for statements the concern
    // walk lowers.
    let (has, _probe_diags) = super::prism::scope(|| {
        super::survey::without_recording(|| {
            stmts.iter().any(|stmt| {
                super::model::ingest_model_body_items(stmt, owner, file, Vec::new(), None, &super::model::ClassConsts::default())
                    .is_ok_and(|items| items.iter().any(super::concern_accessors::is_candidate))
            })
        })
    });
    has
}

/// Instance methods a concern's `included do` block (re)defines on every
/// includer: `def x`, `alias_method :x, ...`, `define_method :x`,
/// `attr_reader/attr_accessor :x`. The block's other statements become
/// `concern_model_items` (its `def`s too, and the decl walk hoists them onto
/// the module); the analyzer learns which names they replace from here.
pub(in crate::ingest) fn ingest_concern_included_redefs(source: &[u8], file: &str) -> Vec<(ClassId, Symbol)> {
    let _ = file;
    let result = super::prism::parse_silent(source);
    let root = result.node();
    let mut out = Vec::new();
    for (scope, module) in find_all_modules_with_scope(&root) {
        let Some(name_path) = module_name_path(&module) else { continue };
        let mut full_path: Vec<String> = scope.clone();
        full_path.extend(name_path);
        let id = ClassId(Symbol::from(full_path.join("::")));
        let Some(body) = module.body() else { continue };
        for stmt in flatten_statements(body) {
            let Some(call) = stmt.as_call_node() else { continue };
            if !super::util::on_self(&call) || constant_id_str(&call.name()) != "included" {
                continue;
            }
            let Some(block_body) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body()) else {
                continue;
            };
            let mut stmts = Vec::new();
            walk_dsl_stmts(block_body, &mut stmts);
            for inner in stmts {
                if let Some(def) = inner.as_def_node() {
                    if def.receiver().is_none() {
                        out.push((id.clone(), Symbol::from(constant_id_str(&def.name()))));
                    }
                    continue;
                }
                let Some(c) = inner.as_call_node() else { continue };
                if c.receiver().is_some() {
                    continue;
                }
                let name = constant_id_str(&c.name());
                if !matches!(name, "alias_method" | "define_method" | "attr_reader" | "attr_accessor") {
                    continue;
                }
                let take = if name.starts_with("attr_") { usize::MAX } else { 1 };
                if let Some(args) = c.arguments() {
                    for arg in args.arguments().iter().take(take) {
                        if let Some(sym) = arg.as_symbol_node() {
                            out.push((id.clone(), Symbol::from(String::from_utf8_lossy(sym.unescaped()).as_ref())));
                        }
                    }
                }
            }
        }
    }
    out
}

pub fn ingest_concern_model_items(source: &[u8], file: &str) -> ConcernModelItems {
    let scan = ingest_concern_model_items_with_constants(source, file, &super::model::EnumConstants::default());
    (scan.items, scan.enums)
}

/// What one source file's concern blocks contribute to the classes that
/// mix their modules in.
pub(in crate::ingest) struct ConcernModelScan {
    /// `included do` items, keyed by module.
    pub items: Vec<(ClassId, Vec<crate::dialect::ModelBodyItem>)>,
    pub enums: Vec<(ClassId, Vec<ConcernEnumDecl>)>,
    pub guarded: ConcernGuardedItems,
    pub class_attrs: ConcernClassAttrDefaults,
    /// `prepended do` items, keyed by module: the same model DSL, run on
    /// the classes that `prepend` the module instead of including it.
    pub prepended: Vec<(ClassId, Vec<crate::dialect::ModelBodyItem>)>,
    /// A concern's `included do` `alias_method :to, :from` of two literal
    /// symbols, keyed by module: the block runs it on the includer, which the
    /// controller splice gives it to (#2349). Still unclaimed for models.
    pub hook_aliases: Vec<(ClassId, Vec<Expr>)>,
    /// What each statement of a concern's `included do` defines on the
    /// includer, keyed by module ([`hook_statement_definers`]): the
    /// controller splice leaves a hook's alias out where another statement
    /// may define its name (#2349).
    pub hook_definers: Vec<(ClassId, Vec<(Option<Symbol>, Span)>)>,
    /// The statements of a Concern's `included do` that the items above
    /// leave out, keyed by module: each is an error on a model that
    /// includes the module (`included_blocks::finish`).
    pub dropped: Vec<(ClassId, Vec<Span>)>,
}

/// Same as [`ingest_concern_model_items`], with the app-wide constant
/// table so `types: Leafable::TYPES` / bare `TYPES` inside `included do`
/// resolve the way model-side class-body DSL does.
///
/// The `cattr_*` / `mattr_*` seeds the blocks set are reported too:
/// `included do cattr_accessor :cap, default: 3 end` seeds `@@cap` on
/// every includer, as Rails runs the block in the includer's class body.
pub(in crate::ingest) fn ingest_concern_model_items_with_constants(
    source: &[u8],
    file: &str,
    enum_constants: &super::model::EnumConstants,
) -> ConcernModelScan {
    use super::concern_accessors::{decline, is_candidate, is_supported};
    use crate::dialect::ModelBodyItem;

    let result = super::prism::parse_silent(source);
    let root = result.node();
    let mut out = Vec::new();
    let mut enums_out = Vec::new();
    let mut guarded_out: ConcernGuardedItems = Vec::new();
    let mut class_attr_out: ConcernClassAttrDefaults = Vec::new();
    let mut prepended_out: Vec<(ClassId, Vec<ModelBodyItem>)> = Vec::new();
    let mut hook_aliases_out: Vec<(ClassId, Vec<Expr>)> = Vec::new();
    let mut hook_definers_out: Vec<(ClassId, Vec<(Option<Symbol>, Span)>)> = Vec::new();
    let mut dropped_out: Vec<(ClassId, Vec<Span>)> = Vec::new();
    for (scope, module) in super::util::find_all_module_declarations_with_scope(&root) {
        let Some(name_path) = module_name_path(&module) else { continue };
        let mut full_path: Vec<String> = scope.clone();
        full_path.extend(name_path);
        let id = ClassId(Symbol::from(full_path.join("::")));
        let enum_owners = enum_constants
            .nesting
            .get(&(file.to_string(), module.location().start_offset()))
            .cloned()
            .unwrap_or_default();
        let resolve_constant = |node: &ruby_prism::Node<'_>| {
            enum_constants.resolve(node, &enum_owners)
        };

        let Some(body) = module.body() else { continue };
        // `included do` runs in the includer, but its constants resolve
        // lexically, from this module (`DESCRIPTION_LIMIT = 150` in the
        // concern wins over an includer's own, and an includer-only one
        // is a NameError there): the module body's constants, under the
        // class-body folding rules.
        let concern_consts = super::model::ClassConsts::collect(&flatten_statements(module.body().unwrap()), file)
            .for_deferred_hook();
        let block_visibility = super::visibility::Visibility::resolve(Some(&body), file, Some(&id)).ok();
        let _constants = super::define_method_loop::Scope::enter(super::define_method_loop::ConstTable::of(&id, &flatten_statements(module.body().unwrap())));
        let mut items: Vec<ModelBodyItem> = Vec::new();
        let mut enums: Vec<ConcernEnumDecl> = Vec::new();
        // `self.extend ActiveSupport::Concern` is the same `extend` on the module.
        let is_concern = flatten_statements(module.body().unwrap()).iter().any(|stmt| {
            stmt.as_call_node().is_some_and(|call| {
                call.receiver().is_none_or(|r| r.as_self_node().is_some())
                    && call.block().is_none()
                    && constant_id_str(&call.name()) == "extend"
                    && call.arguments().is_some_and(|args| {
                        args.arguments().iter().any(|arg| {
                            constant_path_of(&arg).is_some_and(|path| path.join("::") == "ActiveSupport::Concern")
                        })
                    })
            })
        });
        let mut guarded: Vec<crate::app::ConcernGuardedItem> = Vec::new();
        // The class-variable seeds this module's blocks set on each
        // includer, in declaration order.
        let mut class_attr_defaults: IndexMap<Symbol, Expr> = IndexMap::new();
        let mut prepended_items: Vec<ModelBodyItem> = Vec::new();
        let mut writes_prepended = false;
        let mut hook_aliases: Vec<Expr> = Vec::new();
        let mut hook_definers: Vec<(Option<Symbol>, Span)> = Vec::new();
        // The `included do` statements no includer model is given.
        let mut dropped: Vec<Span> = Vec::new();
        let body_statements = flatten_statements(body);
        for stmt in &body_statements {
            let Some(call) = stmt.as_call_node() else { continue };
            // The `included do` a `class_eval` loop's string writes is the concern's too (#2420). Its `def`s and
            // includes reach the includers from the decl walk; a model is not given the rest.
            if is_concern {
                read_loop_hook(stmt, &body_statements, file, |block, places| {
                    let Some(block_body) = block.body() else { return };
                    let direct = flatten_statements(block_body);
                    let at = |span: Span| places.at(span).unwrap_or(places.hook);
                    hook_definers.extend(hook_statement_definers(&direct, file).into_iter().map(|(name, span)| (name, at(span))));
                    for inner in &direct {
                        let Some(call) = inner.as_call_node().filter(|c| c.receiver().is_none()) else { continue };
                        if matches!(&*constant_id_str(&call.name()), "include" | "extend") || super::visibility::marker(&call) {
                            continue;
                        }
                        dropped.push(at(super::util::node_span(inner, file)));
                        if let Ok(mut expr) = super::expr::ingest_expr(inner, file)
                            && is_literal_alias_method(&expr)
                        {
                            places.place(&mut expr);
                            hook_aliases.push(expr);
                        }
                    }
                });
            }
            if !super::util::on_self(&call) {
                continue;
            }
            // `prepended do` is the same `class_eval` on a class that
            // `prepend`s the module, so its DSL runs there — carried into
            // the prependers' bodies by their own splice.
            let prepended = match constant_id_str(&call.name()) {
                "included" => false,
                "prepended" if is_concern => true,
                _ => continue,
            };
            writes_prepended |= prepended;
            let items: &mut Vec<ModelBodyItem> = if prepended { &mut prepended_items } else { &mut items };
            let Some(block) = call.block().and_then(|b| b.as_block_node()) else { continue };
            let Some(block_body) = block.body() else { continue };
            let direct = flatten_statements(block_body);
            if is_concern && !prepended {
                hook_definers.extend(hook_statement_definers(&direct, file));
            }
            let _named = super::define_method_loop::Scope::enter(super::define_method_loop::ConstTable::named_only(&direct));
            let loop_visibility = super::define_method_loop::named_visibility(&direct);
            let block_start = items.len();
            let mut unclaimed = false;
            // The names the block's `def`s define.
            let mut defined: Vec<Symbol> = Vec::new();
            let mut stmts = Vec::new();
            walk_concern_dsl(block.body().unwrap(), &id, file, &concern_consts, &mut stmts);
            for dsl in stmts {
                let inner = match dsl {
                    ConcernDsl::Merged(merged) => {
                        items.extend(merged);
                        continue;
                    }
                    ConcernDsl::Stmt(inner) => inner,
                };
                // `has_many :x, ... if self == Account`: `included do`
                // runs with `self` bound to the includer, so the guard
                // is a fact each includer answers. Carry the statement's
                // items with the guard; the splice gives them to the
                // includers it admits. Every statement under the guard
                // must be one of those items, or the guard is left to
                // today's handling as a whole.
                if let Some(groups) = includer_guarded_stmts(&inner, file) {
                    // The guard is a question each INCLUDER answers, at
                    // the splice that carries the item into its body. A
                    // prepended block has no such splice, so its guarded
                    // statement is refused rather than handed to every
                    // class that prepends the module.
                    if prepended {
                        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                            super::util::node_span(&inner, file),
                            None,
                            "prepended do",
                            format!("a guarded statement inside `{}` is not carried to the classes that prepend it: the guard is not answered per prepender, so it would run there unconditionally", id.0.as_str()),
                        ));
                        unclaimed = true;
                        continue;
                    }
                    let parsed: Option<Vec<(crate::app::IncluderGuard, Vec<ModelBodyItem>)>> = groups
                        .into_iter()
                        .map(|(guard, stmts)| {
                            let items = stmts.iter().try_fold(Vec::new(), |mut acc, stmt| {
                                let parsed = super::model::ingest_model_body_items(stmt, &id, file, Vec::new(), None, &concern_consts).ok()?;
                                let claimed = !parsed.is_empty()
                                    && parsed.iter().all(|item| matches!(item,
                                        ModelBodyItem::Association { .. }
                                        | ModelBodyItem::Scope { .. }
                                        | ModelBodyItem::Validation { .. }
                                        | ModelBodyItem::Callback { .. }));
                                claimed.then(|| {
                                    acc.extend(parsed);
                                    acc
                                })
                            })?;
                            Some((guard, items))
                        })
                        .collect();
                    if let Some(parsed) = parsed {
                        let at = items.len();
                        for (guard, group) in parsed {
                            guarded.extend(group.into_iter().map(|item| crate::app::ConcernGuardedItem { guard: guard.clone(), item, at }));
                        }
                        continue;
                    }
                }
                // `enum` inside `included do` belongs to every includer
                // exactly like an association does — campfire declares
                // `enum :role, %i[member administrator bot]` in
                // User::Role. Expanded here for the same reason the
                // model walk expands it: one statement, many items.
                if let Some(call) = inner.as_call_node() {
                    match super::model::expand_class_body_dsl(
                        &call,
                        file,
                        &[],
                        &concern_consts,
                        &resolve_constant,
                    ) {
                        Ok(Some(super::model::ClassBodyExpansion::DelegatedType(expanded))) => {
                            items.extend(expanded);
                            continue;
                        }
                        Ok(Some(super::model::ClassBodyExpansion::Enum(expanded))) => {
                            if prepended {
                                // Folded into includers by
                                // `fold_concern_enums_into_models`; a
                                // prepender has no such fold.
                                super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                                    super::util::node_span(&inner, file),
                                    None,
                                    "prepended do",
                                    format!("`enum` inside `{}` is not carried to the classes that prepend it", id.0.as_str()),
                                ));
                                unclaimed = true;
                                continue;
                            }
                            if let Some(mapping) = expanded.mapping {
                                enums.push(ConcernEnumDecl {
                                    column: expanded.column,
                                    mapping,
                                    default: expanded.default,
                                    validated: expanded.validated,
                                });
                            }
                            items.extend(expanded.items);
                            continue;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            super::survey::record(&err);
                            unclaimed = true;
                            dropped.extend((!prepended).then(|| super::util::node_span(&inner, file)));
                            continue;
                        }
                    }
                }
                let is_direct = direct.iter().any(|stmt| {
                    stmt.location().start_offset() == inner.location().start_offset()
                });
                // `included do cattr_accessor :cap, default: 3 end` seeds
                // the includer's class variable and defines both sides
                // there, exactly as the same call in a model's body does:
                // the model-side walk expands it, and the seed travels to
                // the splice beside the accessors. One per module and per
                // block kind: a `prepended do` block's seed is the
                // PREPENDER's class variable, which no map below holds —
                // so a prepended one is refused rather than carried into
                // every includer.
                if is_concern && is_direct && let Some(call) = inner.as_call_node()
                    && call.receiver().is_none()
                    && matches!(constant_id_str(&call.name()),
                        "cattr_accessor" | "cattr_reader" | "cattr_writer"
                        | "mattr_accessor" | "mattr_reader" | "mattr_writer")
                {
                    if prepended {
                        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                            super::util::node_span(&inner, file),
                            None,
                            "prepended do",
                            format!("`{}` inside `{}` is not carried to the classes that prepend it", constant_id_str(&call.name()), id.0.as_str()),
                        ));
                        unclaimed = true;
                        continue;
                    }
                    match super::model::expand_mattr_cattr(
                        &call,
                        &id,
                        file,
                        Vec::new(),
                        Some(&mut class_attr_defaults),
                    ) {
                        Ok(Some(expanded)) => {
                            items.extend(expanded);
                            continue;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            super::survey::record(&err);
                            unclaimed = true;
                            dropped.extend((!prepended).then(|| super::util::node_span(&inner, file)));
                            continue;
                        }
                    }
                }
                // `_items`, plural: a multi-attribute `validates` (or
                // its `validates_presence_of` spelling) declares one
                // per attribute, and a concern splices ALL of them into
                // every includer — keeping only the first would fault
                // one field of several.
                // Its methods are the module's class methods (the decl walk).
                if is_concern
                    && is_direct
                    && inner.as_singleton_class_node().is_some_and(|sc| sc.expression().as_self_node().is_some() && only_defs(sc.body()))
                {
                    continue;
                }
                // Direct named visibility marker (`private :assoc=, :assoc_ids=`)
                // naming a generated or inherited method: carry it to every
                // includer with `INHERITED_VISIBILITY` so model lowering and
                // private-call analysis enforce it on the includer.
                if is_concern
                    && is_direct
                    && !prepended
                    && super::visibility::is_direct_named_visibility_marker(&inner)
                {
                    let unresolved: Vec<&str> = block_visibility
                        .as_ref()
                        .map(|v| v.included_inherited_names(&inner))
                        .unwrap_or_default();
                    if !unresolved.is_empty()
                        && let Ok(mut expr) = super::expr::ingest_expr(&inner, file)
                    {
                        if let crate::expr::ExprNode::Send { args, .. } = &mut *expr.node {
                            args.retain(|arg| match &*arg.node {
                                crate::expr::ExprNode::Lit {
                                    value: crate::expr::Literal::Sym { value },
                                } => unresolved.contains(&value.as_str()),
                                crate::expr::ExprNode::Lit {
                                    value: crate::expr::Literal::Str { value },
                                } => unresolved.contains(&value.as_str()),
                                _ => false,
                            });
                        }
                        expr.decisions |= crate::expr::INHERITED_VISIBILITY;
                        items.push(ModelBodyItem::Unknown {
                            expr,
                            leading_comments: Vec::new(),
                            leading_blank_line: false,
                        });
                    } else {
                        unclaimed = true;
                    }
                    continue;
                }
                // What a model's own body reads beyond one call per item
                // (`class << self`, `alias`, a `define_method` loop), read the
                // same way: the block runs as the includer's class body.
                if is_concern && is_direct && !prepended {
                    let read = super::model::read_body_form(&inner, &inner, &id, file, &items[block_start..], block_visibility.as_ref(), &loop_visibility);
                    match read {
                        Some(Ok(read)) => {
                            // The controller splice claims the alias itself.
                            if let Some(call) = inner.as_call_node()
                                && let Ok(expr) = super::expr::ingest_expr(&call.as_node(), file)
                                && is_literal_alias_method(&expr)
                            {
                                hook_aliases.push(expr);
                            }
                            items.extend(read);
                            continue;
                        }
                        Some(Err(err)) => {
                            super::survey::record(&err);
                            unclaimed = true;
                            dropped.extend((!prepended).then(|| super::util::node_span(&inner, file)));
                            continue;
                        }
                        None => {}
                    }
                }
                match super::model::ingest_model_body_items(&inner, &id, file, Vec::new(), None, &concern_consts) {
                    Ok(parsed) => {
                        for mut item in parsed {
                            match item {
                                ModelBodyItem::Association { .. }
                                | ModelBodyItem::Scope { .. }
                                | ModelBodyItem::Validation { .. }
                                | ModelBodyItem::Callback { .. } => items.push(item),
                                // Block-form lifecycle callbacks
                                // (`after_initialize do … end` —
                                // lobsters' Token concern generates its
                                // unique token there) surface as Unknown
                                // items; keep the ones the callback
                                // lowering understands so the concern
                                // splice carries them into each
                                // includer. Unclaimed direct statements
                                // also run on an ActiveSupport::Concern's
                                // includer, not on the module.
                                ModelBodyItem::Unknown { .. } => {
                                    if is_candidate(&item) {
                                        if !is_supported(&item) {
                                            decline(&mut item, "unsupported accessor shape: only direct, nonempty, literal-Symbol attr_accessor, attr_reader or attr_writer is modeled");
                                        } else if !is_direct {
                                            decline(&mut item, "inside with_options is not modeled");
                                        }
                                    }
                                    if unknown_is_block_callback(&item)
                                        || unknown_is_model_macro(&item)
                                        || is_candidate(&item)
                                    {
                                        items.push(item);
                                    } else if matches!(&item, ModelBodyItem::Unknown { expr, .. }
                                        if matches!(&*expr.node, crate::expr::ExprNode::Lit { .. }))
                                    {
                                    } else if is_concern && is_direct && super::visibility::conditional_definition(&inner).is_some() {
                                        // A conditional definition, as a model's
                                        // own body refuses it (`model::ingest_model`):
                                        // only one branch defines what it holds.
                                        unclaimed = true;
                                        dropped.extend((!prepended).then(|| super::util::node_span(&inner, file)));
                                    } else if is_concern && is_direct && carries_to_includer(&item) {
                                        // Carried in the block's order, where the
                                        // `include` stands, as the includer's body
                                        // would run it: an accessor beside it is
                                        // as admitted as one beside the same
                                        // statement written in the body.
                                        items.push(item);
                                    } else {
                                        if is_concern && is_direct && !prepended
                                            && let ModelBodyItem::Unknown { expr, .. } = &item
                                            && is_literal_alias_method(expr)
                                        {
                                            hook_aliases.push(expr.clone());
                                        }
                                        unclaimed = true;
                                        // A bare marker's effect is the block's
                                        // `def`s' visibility, which they carry
                                        // (`block_visibility`).
                                        let marker = inner.as_call_node().is_some_and(|c| super::visibility::marker(&c) && c.arguments().is_none());
                                        if !prepended && !marker {
                                            dropped.push(super::util::node_span(&inner, file));
                                        }
                                    }
                                }
                                // A direct `def` is `class_eval`ed on each
                                // includer: carried as the model's own
                                // method, it wins over the column reader and
                                // its `super` reaches the column, as in Ruby.
                                ModelBodyItem::Method { ref mut method, .. }
                                    if is_concern
                                        && is_direct
                                        && method.receiver == crate::dialect::MethodReceiver::Instance =>
                                {
                                    if let Some(visibility) = &block_visibility {
                                        visibility.apply(&inner, method);
                                    }
                                    // An accessor of its name is redefined.
                                    defined.push(method.name.clone());
                                    items.push(item);
                                }
                                _ => unclaimed = true,
                            }
                        }
                    }
                    Err(err) => {
                        super::survey::record(&err);
                        unclaimed = true;
                        dropped.extend((!prepended).then(|| super::util::node_span(&inner, file)));
                    }
                }
            }
            // A dropped statement can alter a carried accessor's
            // visibility or definition. Defer the refusal until a
            // model actually includes it; dormant blocks stay inert.
            if (unclaimed || !defined.is_empty()) && items[block_start..].iter().any(is_candidate) {
                let redefines = |item: &ModelBodyItem| {
                    let ModelBodyItem::Unknown { expr, .. } = item else { return true };
                    let crate::expr::ExprNode::Send { args, .. } = &*expr.node else { return true };
                    args.iter().any(|arg| match &*arg.node {
                        crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => {
                            defined.iter().any(|d| d == value || d.as_str() == format!("{}=", value.as_str()))
                        }
                        _ => true,
                    })
                };
                for item in &mut items[block_start..] {
                    if is_candidate(item) && (unclaimed || redefines(item)) {
                        decline(item, "alongside unmodeled included-block statements is not supported");
                    }
                }
            }
        }
        if !enums.is_empty() {
            enums_out.push((id.clone(), enums));
        }
        if !guarded.is_empty() {
            guarded_out.push((id.clone(), guarded));
        }
        if !class_attr_defaults.is_empty() {
            class_attr_out.push((id.clone(), class_attr_defaults));
        }
        // Kept with no items too: a class that is no model reports the block
        if writes_prepended {
            prepended_out.push((id.clone(), prepended_items));
        }
        if !hook_aliases.is_empty() {
            hook_aliases_out.push((id.clone(), hook_aliases));
        }
        if !hook_definers.is_empty() {
            hook_definers_out.push((id.clone(), hook_definers));
        }
        if !dropped.is_empty() {
            dropped_out.push((id.clone(), dropped));
        }
        if !items.is_empty() {
            out.push((id, items));
        }
    }
    ConcernModelScan {
        items: out,
        enums: enums_out,
        guarded: guarded_out,
        class_attrs: class_attr_out,
        prepended: prepended_out,
        hook_aliases: hook_aliases_out,
        hook_definers: hook_definers_out,
        dropped: dropped_out,
    }
}

/// What each statement of a concern's `included do` defines on the includer, read only where the form is known: an
/// instance `def`, the keyword `alias`, `alias_method` or `define_method` of a literal name, `attr_reader`,
/// `attr_writer` or `attr_accessor` of literal symbols (a reader `x`, a writer `x=`), and a `delegate` of literal
/// symbols without `prefix:`. Any other statement gives `None`: it may define any name (#2349). A `def self.x`, a
/// constant write and a `private`, `public` or `protected` of literal symbols define no instance method.
pub(super) fn hook_statement_definers(stmts: &[ruby_prism::Node<'_>], file: &str) -> Vec<(Option<Symbol>, Span)> {
    let mut out: Vec<(Option<Symbol>, Span)> = Vec::new();
    for stmt in stmts {
        let span = super::util::node_span(stmt, file);
        let mut push = |name: Option<String>| out.push((name.map(|n| Symbol::from(n.as_str())), span));
        if let Some(def) = visibility::definition(stmt) {
            if def.receiver().is_none() {
                push(Some(constant_id_str(&def.name()).to_string()));
            }
        } else if let Some(alias) = stmt.as_alias_method_node() {
            push(alias_keyword_name(&alias.new_name()));
        } else if let Some(call) = stmt.as_call_node()
            && call.receiver().is_none()
        {
            let args: Vec<ruby_prism::Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let symbols = || args.iter().all(|arg| arg.as_symbol_node().is_some());
            match constant_id_str(&call.name()).as_ref() {
                name @ ("attr_reader" | "attr_writer" | "attr_accessor") => {
                    if args.is_empty() || !symbols() {
                        push(None);
                    }
                    for attr in args.iter().filter_map(super::util::symbol_value) {
                        if name != "attr_writer" {
                            push(Some(attr.clone()));
                        }
                        if name != "attr_reader" {
                            push(Some(format!("{attr}=")));
                        }
                    }
                }
                "alias_method" | "define_method" => push(args.first().and_then(super::util::symbol_value)),
                "delegate" => {
                    let readable = args.iter().all(|arg| {
                        arg.as_symbol_node().is_some()
                            || arg.as_keyword_hash_node().is_some_and(|hash| {
                                hash.elements().iter().all(|el| {
                                    el.as_assoc_node()
                                        .and_then(|assoc| super::util::symbol_value(&assoc.key()))
                                        .is_some_and(|key| key != "prefix")
                                })
                            })
                    });
                    if !readable {
                        push(None);
                    }
                    for name in args.iter().filter_map(super::util::symbol_value) {
                        push(Some(name));
                    }
                }
                "private" | "public" | "protected" if !args.is_empty() && symbols() => {}
                _ => push(None),
            }
        } else if stmt.as_constant_write_node().is_none() {
            push(None);
        }
    }
    out
}

/// `alias_method :to, :from` with two literal symbols and no block.
fn is_literal_alias_method(expr: &Expr) -> bool {
    use crate::expr::{ExprNode, Literal};
    matches!(&*expr.node, ExprNode::Send { recv: None, method, args, block: None, .. }
        if method.as_str() == "alias_method"
            && args.len() == 2
            && args.iter().all(|arg| matches!(&*arg.node, ExprNode::Lit { value: Literal::Sym { .. } })))
}

/// Does this class's ancestry, as a `sig/**/*.rbs` sidecar states it,
/// reach `T::Props`?
///
/// Transitively, because the real shape is a gem including a module
/// that includes `T::Props` — flattening that by hand at the sidecar
/// would be the app asserting something it did not write.
fn includes_t_props(id: &ClassId, includes: &HashMap<ClassId, Vec<ClassId>>) -> bool {
    let mut seen: HashSet<String> = HashSet::default();
    let mut stack = vec![id.clone()];
    while let Some(current) = stack.pop() {
        if !seen.insert(current.0.as_str().to_string()) {
            continue;
        }
        let Some(modules) = includes.get(&current) else { continue };
        for m in modules {
            if m.0.as_str() == "T::Props" {
                return true;
            }
            stack.push(m.clone());
        }
    }
    false
}

/// One `const` / `prop` call, read back out of `LibraryClass::calls`.
///
/// The prism-side reader (`sorbet_struct_members`) runs while the AST
/// is still in hand. A base known only through a sidecar is not
/// recognizable until the sidecars have been read, which is after the
/// AST is gone — so this reads the same declaration from the `Expr`
/// the replay kept.
fn struct_member_from_expr(call: &Expr) -> Option<SorbetStructMember> {
    let ExprNode::Send { recv: None, method, args, .. } = &*call.node else {
        return None;
    };
    let writable = match method.as_str() {
        "const" => false,
        "prop" => true,
        _ => return None,
    };
    let mut args = args.iter();
    let name = match &*args.next()?.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
        _ => return None,
    };
    // The type belongs to the analyzer; only `T.nilable(…)` matters here.
    let nilable = args.next().is_some_and(|ty| {
        matches!(
            &*ty.node,
            ExprNode::Send { recv: Some(r), method, .. }
                if method.as_str() == "nilable"
                    && matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "T")
        )
    });
    let mut default = None;
    for arg in args {
        let ExprNode::Hash { entries, .. } = &*arg.node else { continue };
        for (key, value) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else {
                continue;
            };
            match key.as_str() {
                "default" => default = Some(value.clone()),
                // `factory: -> { expr }` — the body is the default,
                // evaluated per call, as sorbet evaluates the factory
                // per instance.
                "factory" => {
                    if let ExprNode::Lambda { body, .. } = &*value.node {
                        // A one-statement lambda body IS the value; a
                        // a `Seq` wrapping several is not a default
                        // anything here can use, so it is left alone.
                        default = match &*body.node {
                            ExprNode::Seq { exprs } => exprs.first().cloned(),
                            _ => Some(body.clone()),
                        };
                    }
                }
                _ => {}
            }
        }
    }
    Some(SorbetStructMember { name, writable, default, nilable })
}

/// Expand `const` / `prop` under a base whose ancestry a sidecar says
/// includes `T::Props`.
///
/// `T::Struct` gets this at ingest, matched on the base's NAME. A
/// gem's base is a different name for the same macro, and the tree
/// cannot see inside the gem to know that — so the sidecar supplies
/// the ancestry and this supplies the class, rather than the body
/// being replayed and the macro deferred to load time.
pub(super) fn expand_props_bases(app: &mut crate::App) {
    let includes = app.rbs_includes.clone();
    for lc in app.library_classes.iter_mut() {
        if lc.parent.as_ref().is_some_and(is_sorbet_struct_parent) {
            continue;
        }
        // The ancestry can arrive two ways, and only one of them is
        // the parent's. A class that does `include Vendor::Props` in
        // its OWN body gets `T::Props` without its base having it —
        // and its `const` is the same macro. Checking only the parent
        // left those replayed, which is how this was found: a sidecar
        // claiming the BASE had the module made the emit right for the
        // wrong reason, and the boot census contradicted the claim.
        let reached = lc
            .parent
            .as_ref()
            .is_some_and(|p| includes_t_props(p, &includes))
            || lc.includes.iter().any(|m| {
                m.0.as_str() == "T::Props" || includes_t_props(m, &includes)
            });
        if !reached {
            continue;
        }
        let members: Vec<SorbetStructMember> = lc
            .calls()
            .filter_map(struct_member_from_expr)
            .collect();
        if members.is_empty() {
            continue;
        }
        let comparable = lc
            .includes
            .iter()
            .any(|i| i.0.as_str() == "T::Struct::ActsAsComparable");
        lc.retain_calls(|call| !is_struct_declaration(call));
        let mut synthesized = synth_sorbet_struct_methods(&lc.name, &members, comparable, false);
        synthesized.append(&mut lc.methods);
        lc.methods = synthesized;
    }
}

/// `NAME = value unless defined?(NAME)`, no `else`: the write.
pub(super) fn constant_write_unless_defined<'pr>(stmt: &ruby_prism::Node<'pr>) -> Option<ruby_prism::ConstantWriteNode<'pr>> {
    let unless = stmt.as_unless_node()?;
    if unless.else_clause().is_some() {
        return None;
    }
    let body: Vec<_> = unless.statements()?.body().iter().collect();
    let [only] = body.as_slice() else { return None };
    let write = only.as_constant_write_node()?;
    let tested = unless.predicate().as_defined_node()?.value().as_constant_read_node()?;
    (tested.name().as_slice() == write.name().as_slice()).then_some(write)
}

/// Whether `stmt` calls `require`, `require_relative`, `load` or
/// `autoload` anywhere in it: a loop that loads files.
fn requires_files(stmt: &ruby_prism::Node<'_>) -> bool {
    struct Requires(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Requires {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_none()
                && matches!(constant_id_str(&node.name()), "require" | "require_relative" | "load" | "autoload")
            {
                self.0 = true;
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut found = Requires(false);
    ruby_prism::Visit::visit(&mut found, stmt);
    found.0
}

/// A bare call in the body to a method of a module the body extends, whose
/// body only writes `def self.…` (raabro's `make_includable`), defines those
/// methods on this module as the body loads: each stands in for the call.
/// Hashie's `with_minimum_ruby('2.5.0') do def slice … end end` (`RubyVersionCheck`, which yields when `RUBY_VERSION`
/// is at least the version): its `def`s, in the body's place, where every Ruby the emitted app runs on takes the
/// block. Rails 8.1 needs Ruby 3.2, so a version up to that is met.
// Not a later version: whether the block runs is the running Ruby's, which the body cannot tell.
fn inline_version_gates<'pr>(statements: Vec<ruby_prism::Node<'pr>>) -> Vec<ruby_prism::Node<'pr>> {
    const FLOOR: [u32; 3] = [3, 2, 0];
    // The version a `with_minimum_ruby('v')` / `with_minimum_ruby?('v')` call names, when every Ruby the app runs on meets it.
    let met = |call: &ruby_prism::CallNode<'pr>, name: &str| -> Option<()> {
        if call.receiver().is_some() || constant_id_str(&call.name()) != name {
            return None;
        }
        let args: Vec<_> = call.arguments()?.arguments().iter().collect();
        let [version] = args.as_slice() else { return None };
        let text = String::from_utf8_lossy(version.as_string_node()?.unescaped()).into_owned();
        let parts: Vec<u32> = text.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
        let padded: Vec<u32> = (0..3).map(|i| parts.get(i).copied().unwrap_or(0)).collect();
        (padded.as_slice() <= FLOOR.as_slice()).then_some(())
    };
    let gate = |s: &ruby_prism::Node<'pr>| -> Option<Vec<ruby_prism::Node<'pr>>> {
        // `if with_minimum_ruby?('2.6.0') … else … end`: the branch that runs.
        if let Some(branch) = s.as_if_node() {
            met(&branch.predicate().as_call_node()?, "with_minimum_ruby?")?;
            let inner = flatten_statements(branch.statements()?.as_node());
            return inner.iter().all(|n| n.as_def_node().is_some()).then_some(inner);
        }
        let call = s.as_call_node()?;
        met(&call, "with_minimum_ruby")?;
        let body = call.block()?.as_block_node()?.body()?;
        let inner = flatten_statements(body);
        inner.iter().all(|n| n.as_def_node().is_some()).then_some(inner)
    };
    if !statements.iter().any(|s| gate(s).is_some()) {
        return statements;
    }
    statements.into_iter().flat_map(|s| gate(&s).unwrap_or_else(|| vec![s])).collect()
}

fn inline_load_time_definers<'pr>(statements: Vec<ruby_prism::Node<'pr>>) -> Vec<ruby_prism::Node<'pr>> {
    let extended: Vec<String> = statements
        .iter()
        .filter_map(|s| s.as_call_node())
        .filter(|c| c.receiver().is_none() && constant_id_str(&c.name()) == "extend")
        .flat_map(|c| c.arguments().map(|a| a.arguments().iter().collect::<Vec<_>>()).unwrap_or_default())
        .filter_map(|a| a.as_constant_read_node().map(|r| constant_id_str(&r.name()).to_string()))
        .collect();
    if extended.is_empty() {
        return statements;
    }
    let singleton_defs = |m: &ruby_prism::ModuleNode<'pr>, wanted: Option<&str>| -> Vec<(String, Vec<ruby_prism::Node<'pr>>)> {
        let mut found = Vec::new();
        let Some(body) = m.body() else { return found };
        for def in flatten_statements(body) {
            let Some(d) = def.as_def_node() else { continue };
            let name = constant_id_str(&d.name()).to_string();
            if d.receiver().is_some() || d.parameters().is_some() || wanted.is_some_and(|w| w != name) {
                continue;
            }
            let Some(inner) = d.body() else { continue };
            let defs = flatten_statements(inner);
            if !defs.is_empty() && defs.iter().all(|n| n.as_def_node().is_some_and(|x| x.receiver().is_some_and(|r| r.as_self_node().is_some()))) {
                found.push((name, defs));
            }
        }
        found
    };
    let mut definers: Vec<(String, usize)> = Vec::new();
    for (i, s) in statements.iter().enumerate() {
        let Some(m) = s.as_module_node() else { continue };
        let Some(name) = module_name_path(&m).and_then(|p| (p.len() == 1).then(|| p[0].clone())) else { continue };
        if extended.contains(&name) {
            definers.extend(singleton_defs(&m, None).into_iter().map(|(n, _)| (n, i)));
        }
    }
    if definers.is_empty() {
        return statements;
    }
    let mut replaced: crate::det::HashMap<usize, Vec<ruby_prism::Node<'pr>>> = crate::det::HashMap::default();
    for (i, s) in statements.iter().enumerate() {
        let called = s.as_call_node().filter(|c| c.receiver().is_none() && c.arguments().is_none() && c.block().is_none());
        if let Some((name, at)) = called.and_then(|c| definers.iter().find(|(n, _)| n == constant_id_str(&c.name())))
            && let Some(m) = statements[*at].as_module_node()
        {
            replaced.insert(i, singleton_defs(&m, Some(name)).into_iter().flat_map(|(_, defs)| defs).collect());
        }
    }
    let mut out = Vec::new();
    for (i, s) in statements.into_iter().enumerate() {
        match replaced.remove(&i) {
            Some(defs) => out.extend(defs),
            None => out.push(s),
        }
    }
    out
}

/// Whether each value of `A, B = x, y` may run after the body's locals are written again for it: none is a closure, whose
/// body may look at a target, and none is changed on the way (`base.shift, base.shift`).
fn replays_apart(statement: &ruby_prism::Node<'_>, history: &[Expr], locals: &[String]) -> bool {
    struct Changed<'a>(&'a [String], bool);
    impl<'pr> ruby_prism::Visit<'pr> for Changed<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let on_local = node.receiver().and_then(|r| r.as_local_variable_read_node()).is_some_and(|l| self.0.iter().any(|n| n == constant_id_str(&l.name())));
            let name = constant_id_str(&node.name());
            let changes = matches!(
                name,
                "shift" | "pop" | "push" | "append" | "prepend" | "unshift" | "<<" | "insert" | "concat" | "clear" | "replace" | "delete" | "delete_at"
                    | "delete_if" | "keep_if" | "store" | "[]=" | "update" | "fill" | "next" | "succ!" | "read" | "gets" | "call"
            ) || name.ends_with('!');
            self.1 |= on_local && changes;
            ruby_prism::visit_call_node(self, node);
        }
    }
    let closure = |e: &Expr| match &*e.node {
        ExprNode::Assign { value, .. } => {
            matches!(&*value.node, ExprNode::Lambda { .. })
                || matches!(&*value.node, ExprNode::Send { method, block: Some(_), .. } if matches!(method.as_str(), "lambda" | "proc" | "new"))
        }
        _ => false,
    };
    let mut changed = Changed(locals, false);
    ruby_prism::Visit::visit(&mut changed, statement);
    !changed.1 && !history.iter().any(closure)
}

/// The locals of a class body that one of its constants reads.
fn constant_body_locals(statements: &[ruby_prism::Node<'_>]) -> Vec<String> {
    let written: Vec<String> = statements
        .iter()
        .filter_map(|s| s.as_local_variable_write_node().map(|w| constant_id_str(&w.name()).to_string()))
        .collect();
    if written.is_empty() {
        return Vec::new();
    }
    let mut read = Vec::new();
    for s in statements {
        let several = s.as_multi_write_node().filter(super::multi_constants::names_constant).map(|write| write.value());
        if let Some(value) = s.as_constant_write_node().map(|cw| cw.value()).or(several) {
            for name in &written {
                if !read.contains(name) && reads_local(&value, std::slice::from_ref(name)) {
                    read.push(name.clone());
                }
            }
        }
    }
    // Not only the locals a constant reads: those its locals were built from too (fugit's `sixties` from `one_to_nine`).
    loop {
        let before = read.len();
        for s in statements {
            if let Some(w) = s.as_local_variable_write_node()
                && read.iter().any(|r| r == constant_id_str(&w.name()))
            {
                for name in &written {
                    if !read.contains(name) && reads_local(&w.value(), std::slice::from_ref(name)) {
                        read.push(name.clone());
                    }
                }
            }
        }
        if read.len() == before {
            break;
        }
    }
    read
}

fn reads_local(node: &ruby_prism::Node<'_>, names: &[String]) -> bool {
    struct Reads<'n>(&'n [String], bool);
    impl<'pr> ruby_prism::Visit<'pr> for Reads<'_> {
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            self.1 |= self.0.iter().any(|n| n == constant_id_str(&node.name()));
        }
        fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
            self.1 |= self.0.iter().any(|n| n == constant_id_str(&node.name()));
            ruby_prism::visit_local_variable_write_node(self, node);
        }
        fn visit_def_node(&mut self, _: &ruby_prism::DefNode<'pr>) {}
    }
    if names.is_empty() {
        return false;
    }
    let mut v = Reads(names, false);
    ruby_prism::Visit::visit(&mut v, node);
    v.1
}

/// `A, B = value` whose value is computed (fugit's `INFLA_KEYS, NON_INFLA_KEYS = KEYS.partition { … }`):
/// each constant reads its element, as Ruby's multiple assignment does (the
/// first takes a non-Array value whole, the rest nil).
fn computed_constant_multi_write(stmt: &ruby_prism::Node<'_>, file: &str) -> IngestResult<Option<Vec<(Symbol, Expr)>>> {
    let Some(write) = stmt.as_multi_write_node() else { return Ok(None) };
    if write.rest().is_some() || !write.rights().is_empty() || write.value().as_array_node().is_some() {
        return Ok(None);
    }
    let Some(names) = write
        .lefts()
        .iter()
        .map(|left| {
            left.as_constant_target_node().map(|target| (constant_id_str(&target.name()).to_string(), target.location().end_offset() as u32))
        })
        .collect::<Option<Vec<(String, u32)>>>()
    else {
        return Ok(None);
    };
    let value = ingest_expr(&write.value(), file)?;
    let mut out = Vec::new();
    for (i, (name, name_end)) in names.iter().enumerate() {
        // Not the shared value's span: a constant's declaration is the last name written before its value's start.
        let span = crate::span::Span { start: *name_end, end: *name_end, ..value.span };
        // Not one hidden constant holding the value: it would show in the module's `constants`, so each target evaluates it again.
        let tmp = Symbol::from("__rh_multi");
        let var = || Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: tmp.clone() });
        let send = |recv: Expr, method: &str, args: Vec<Expr>| {
            Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true })
        };
        let lit = |value: Literal| Expr::new(span, ExprNode::Lit { value });
        let assign = Expr::new(
            span,
            ExprNode::Assign { target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: tmp.clone() }, value: value.clone() },
        );
        let pick = Expr::new(
            span,
            ExprNode::If {
                cond: send(var(), "is_a?", vec![{
                    let mut array = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Array")] });
                    // Not resolved from the source at its span: that text is the assigned value.
                    array.decisions |= crate::expr::GENERATED_CONST_REF;
                    array
                }]),
                then_branch: send(var(), "[]", vec![lit(Literal::Int { value: i as i64 })]),
                else_branch: if i == 0 { var() } else { lit(Literal::Nil) },
            },
        );
        let exprs = vec![assign, pick];
        out.push((Symbol::from(name.as_str()), Expr::new(span, ExprNode::Seq { exprs })));
    }
    Ok(Some(out))
}

/// The `LibraryClassOrigin::FileConstants` holder of `file`, named for
/// the constant Rails' autoloader maps the file to (`Labels` in
/// `labels.rb`), so the emitted file keeps that path, or else for its
/// first constant.
fn file_constants_holder(file: &str, constants: &[(Symbol, Expr)]) -> LibraryClass {
    let stem = std::path::Path::new(file).file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
    let mapped = crate::naming::camelize(stem);
    let name = constants.iter().find(|(name, _)| name.as_str() == mapped).unwrap_or(&constants[0]).0.clone();
    LibraryClass {
        origin: Some(crate::dialect::LibraryClassOrigin::FileConstants),
        ..LibraryClass::new(ClassId(name))
    }
}

/// The names an Array literal of Symbols holds (`%i[queue_name status]`, frozen or not); `None` for any other value.
fn literal_symbols(e: &Expr) -> Option<Vec<Symbol>> {
    match &*e.node {
        ExprNode::Array { elements, .. } => elements
            .iter()
            .map(|el| match &*el.node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.clone()),
                _ => None,
            })
            .collect(),
        ExprNode::Send { recv: Some(r), method, args, .. } if method.as_str() == "freeze" && args.is_empty() => literal_symbols(r),
        _ => None,
    }
}

/// Does `e` call a method on the body's own constant `name`, bare or qualified by the class's own name `own` (a class
/// body's `PROPERTIES.replace(…)` or `Probe::PROPERTIES.replace(…)`; not `Other::PROPERTIES`)?
fn calls_on_constant(e: &Expr, name: &str, own: &str) -> bool {
    if let ExprNode::Send { recv: Some(r), .. } = &*e.node
        && let ExprNode::Const { path } = &*r.node
        && path.last().is_some_and(|p| p.as_str() == name)
        && (path.len() == 1 || path[path.len() - 2].as_str() == own)
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |child| found = found || calls_on_constant(child, name, own));
    found
}

/// Does a method body call one that changes the constant `name` on it (`PROPERTIES.replace(…)` in a `configure` the
/// body may run before the `attr_reader`)?
fn mutates_constant(e: &Expr, name: &str) -> bool {
    if let ExprNode::Send { recv: Some(r), method, .. } = &*e.node
        && let ExprNode::Const { path } = &*r.node
        && path.last().is_some_and(|p| p.as_str() == name)
        && (method.as_str().ends_with('!') || matches!(method.as_str(), "<<" | "push" | "append" | "concat" | "replace" | "unshift" | "prepend" | "insert" | "clear" | "delete" | "delete_at" | "delete_if" | "keep_if" | "pop" | "shift" | "fill" | "[]="))
    {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |child| found = found || mutates_constant(child, name));
    found
}

/// The constants a `Data.define` block writes join its owner's, ahead of
/// the factory constant: Ruby defines them while the block runs, before
/// `X = Data.define(…)` assigns. `data_factory::collect` refuses a name the
/// owner writes too; one two blocks write is refused here.
fn hoist_block_constants(lc: &mut LibraryClass, constants: Vec<super::data_factory::BlockConstant>, file: &str) -> IngestResult<()> {
    for (factory, name, value) in constants {
        if lc.constants.iter().any(|(n, _)| *n == name) {
            return Err(IngestError::Unsupported { file: file.into(), message: format!("constant `{name}` written in two Data.define blocks is not modeled") });
        }
        let at = lc.constants.iter().position(|(n, _)| *n == factory).unwrap_or(lc.constants.len());
        lc.constants.insert(at, (name, value));
    }
    crate::class_body::record(lc);
    Ok(())
}

#[cfg(test)]
mod multi_class_model_tests {
    use super::*;

    #[test]
    fn classifies_sibling_model_after_helper_class_in_same_file() {
        let src = br#"
module Tracking
  class CustomType < ActiveModel::Type::Value
    def cast(v)
      v.to_s
    end
  end

  class Entry < ::ActiveRecord::Base
    validates :action, presence: true
  end
end
"#;
        let bases = ModelBases::new();
        assert_eq!(classify_class_file(src, &bases), Some(ClassKind::LibraryClass));
        assert_eq!(classify_class_file_with_siblings(src, &bases), Some(ClassKind::Model));
        let parsed = parse(src);
        let (scope, _, class) = primary_model_class_with_nesting(&parsed.node(), &bases).expect("finds sibling model");
        assert_eq!(scope, vec!["Tracking".to_string()]);
        assert_eq!(class_name_path(&class), Some(vec!["Entry".to_string()]));
        let beside = ingest_library_classes_beside(src, "lib/tracking/entry.rb", "Tracking::Entry")
            .expect("beside helper classes");
        let names: Vec<&str> = beside.iter().map(|c| c.name.0.as_str()).collect();
        assert_eq!(names, vec!["Tracking::CustomType"]);
    }

    #[test]
    fn promotes_model_opened_twice_after_helper_class() {
        let src = br#"
module Tracking
  class CustomType < ActiveModel::Type::Value
  end

  class Entry < ::ActiveRecord::Base
  end

  class Entry < ::ActiveRecord::Base
    def label; "entry"; end
  end
end
"#;
        let bases = ModelBases::new();
        assert_eq!(classify_class_file_with_siblings(src, &bases), Some(ClassKind::Model));
    }

    #[test]
    fn keeps_library_classification_for_earlier_same_name_opening_or_abstract_sibling() {
        let reopened = br#"
class Form
  def greeting
    "hi"
  end
end
class Form
  include ActiveModel::Model
end
"#;
        let bases = ModelBases::new();
        assert_eq!(classify_class_file_with_siblings(reopened, &bases), Some(ClassKind::LibraryClass));
        let parsed = parse(reopened);
        assert!(primary_model_class_with_nesting(&parsed.node(), &bases).is_none());

        let abstract_sib = br#"
class Helper
end
class MidRecord < ApplicationRecord
  self.abstract_class = true
end
"#;
        assert_eq!(classify_class_file_with_siblings(abstract_sib, &bases), Some(ClassKind::LibraryClass));
    }

    #[test]
    fn leaves_file_with_two_sibling_models_to_primary_classification() {
        let src = br#"
module Tracking
  class Helper < Object
  end

  class FirstEntry < ::ActiveRecord::Base
  end

  class SecondEntry < ::ActiveRecord::Base
  end
end
"#;
        let bases = ModelBases::new();
        assert_eq!(classify_class_file_with_siblings(src, &bases), Some(ClassKind::LibraryClass));
    }

    #[test]
    fn does_not_promote_model_nested_inside_non_wrapper_class() {
        let src = br#"
class Wrapper
  def helper
    1
  end

  class NestedEntry < ::ActiveRecord::Base
  end
end
"#;
        let bases = ModelBases::new();
        assert_eq!(classify_class_file_with_siblings(src, &bases), Some(ClassKind::LibraryClass));
        let parsed = parse(src);
        assert!(primary_model_class_with_nesting(&parsed.node(), &bases).is_none());
    }

    #[test]
    fn promoted_sibling_model_keeps_repeated_helper_openings_and_sibling_concerns() {
        let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
            (
                "db/schema.rb",
                "ActiveRecord::Schema.define do\n  create_table \"entries\" do |t|\n    t.string \"name\"\n  end\n  create_table \"items\" do |t|\n    t.string \"name\"\n  end\nend\n",
            ),
            (
                "app/models/application_record.rb",
                "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
            ),
            (
                "app/models/entry.rb",
                "class Helper\n  def first\n    1\n  end\nend\n\nclass Helper\n  def second\n    2\n  end\nend\n\nmodule Rules\n  extend ActiveSupport::Concern\n  included do\n    validates :name, presence: true\n  end\nend\n\nclass Entry < ApplicationRecord\nend\n",
            ),
            (
                "app/models/item.rb",
                "class Item < ApplicationRecord\n  include Rules\nend\n",
            ),
            ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ]
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
        let app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        assert!(app.models.iter().any(|m| m.name.0.as_str() == "Entry"));
        let helper_methods: Vec<&str> = app
            .library_classes
            .iter()
            .filter(|c| c.name.0.as_str() == "Helper")
            .flat_map(|c| c.methods.iter().map(|m| m.name.as_str()))
            .collect();
        assert!(helper_methods.contains(&"first"), "{helper_methods:?}");
        assert!(helper_methods.contains(&"second"), "{helper_methods:?}");
        assert!(
            app.concern_model_items
                .get(&ClassId(Symbol::from("Rules")))
                .is_some_and(|items| !items.is_empty()),
            "expected Rules concern metadata to be registered"
        );
    }

    #[test]
    fn gem_file_beside_preserves_file_level_constants_on_helper() {
        let src = br#"
LIMIT = 3

class Helper
  def self.limit
    LIMIT
  end
end

class Entry < ::ActiveRecord::Base
  alias live? published?
end
"#;
        let (res, captured_aliases) = crate::ingest::inherited_alias::capturing(|| {
            ingest_gem_file_beside(src, "lib/sample/entry.rb", "Entry")
        });
        let (classes, hoisted) = res.expect("gem beside");
        assert!(
            captured_aliases.is_empty(),
            "model aliases must not leak from auxiliary full-file scan: {captured_aliases:?}"
        );
        assert!(hoisted.is_empty(), "{hoisted:?}");
        let helper = classes.iter().find(|c| c.name.0.as_str() == "Helper").expect("Helper class");
        assert!(
            helper.constants.iter().any(|(name, _)| name.as_str() == "LIMIT"),
            "expected LIMIT on Helper, got {:?}",
            helper.constants.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn promoted_sibling_model_records_nested_concern_filters() {
        let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
            (
                "db/schema.rb",
                "ActiveRecord::Schema.define do\n  create_table \"entries\" do |t|\n    t.string \"name\"\n  end\nend\n",
            ),
            (
                "app/models/application_record.rb",
                "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
            ),
            (
                "app/models/entry.rb",
                "class Helper\n  def ping\n    1\n  end\nend\n\nclass Entry < ApplicationRecord\n  module Guard\n    extend ActiveSupport::Concern\n    included do\n      before_action :check_entry\n    end\n  end\nend\n",
            ),
            ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ]
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
        let app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        assert!(
            app.concern_filters.contains_key(&ClassId(Symbol::from("Entry::Guard"))),
            "expected nested concern Entry::Guard filters to be recorded, got {:?}",
            app.concern_filters.keys().collect::<Vec<_>>()
        );
    }
}
