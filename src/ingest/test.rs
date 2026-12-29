//! Rails test-file ingestion — `test/models/*_test.rb` and
//! `test/controllers/*_test.rb`. Expects one or more test classes
//! (typically inheriting from `ActiveSupport::TestCase` or
//! `ActionDispatch::IntegrationTest`), at the top level or inside a
//! `module`, whose bodies are sequences of `test "name" do ... end`
//! declarations.

use ruby_prism::Node;

use crate::dialect::{AccessorKind, LibraryClass, MethodDef, MethodReceiver, MethodVisibility, Test, TestModule};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::VarId;
use crate::span::Span;
use crate::ty::{FnTy, Ty};
use crate::{ClassId, Symbol};

use super::expr::ingest_expr;
use super::library_class::{
    ingest_test_helper_method, library_class_from_node, library_class_from_node_with_scope,
};
use super::util::{
    class_name_path, constant_id_str, constant_path_of, flatten_statements, module_name_path,
};
use super::{IngestError, IngestResult};

/// Returns `Ok(None)` if the file doesn't contain a class (e.g. a pure
/// helper or empty file). Unrecognized top-level constructs inside the
/// class are silently skipped — same posture as `ingest_controller`'s
/// `Unknown` fallback but without the surrounding body-item model.
///
/// When the file declares multiple top-level classes — typically a
/// helper model paired with a `*Test` class (see
/// `runtime/ruby/test/action_view/view_helpers_test.rb`'s `Article` +
/// `ViewHelpersTest` pair) — pick the `*Test` class as the test
/// module and ingest the rest as helpers on the returned module's
/// `inner_classes`. This keeps the emit path generic: every per-target
/// emitter already hoists `inner_classes` above the test body, so a
/// top-level helper class lands alongside the test file without
/// per-target plumbing changes.
pub fn ingest_test_file(source: &[u8], file: &str) -> IngestResult<Option<TestModule>> {
    Ok(ingest_test_files(source, file)?.into_iter().next())
}

/// Every test class the file declares, each as its own `TestModule`.
///
/// A Rails test file is usually one class, but not always:
/// campfire's `test/channels/room_messages_channel_test.rb` declares
/// `RoomMessagesChannelTest` and, beside it, `RoomMessagesViaStock-
/// TurboChannelTest` — the second exists to prove the STOCK
/// `Turbo::StreamsChannel` turns the same stream names away, which is
/// a different subject and so a different class. `ingest_test_file`
/// kept only the first and routed the second through
/// `inner_classes`, where a `*Test` class was then skipped on
/// purpose (see the note at the end of `ingest_test_class`): two
/// tests silently absent from every tally. Each class here becomes
/// a module of its own, and the emit names files by class, so they
/// land as two test files the way Minitest would have run them as
/// two suites. Non-test top-level classes are shared by every module
/// as helpers, the way they were for the one.
pub fn ingest_test_files(source: &[u8], file: &str) -> IngestResult<Vec<TestModule>> {
    ingest_test_classes(source, file, true)
}

/// The test classes a support file (`test/test_helper.rb`) defines: only
/// classes that read as test classes, with no single-class fallback, so a
/// helper's plain `class RecordingLogger < Logger` is never mistaken for one.
pub fn ingest_test_bases(source: &[u8], file: &str) -> IngestResult<Vec<TestModule>> {
    ingest_test_classes(source, file, false)
}

fn ingest_test_classes(
    source: &[u8],
    file: &str,
    single_class_fallback: bool,
) -> IngestResult<Vec<TestModule>> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, file);
    let root = result.node();
    let file_requires = collect_migration_requires(&root, file);
    let gem_requires = collect_gem_requires(&root);
    let mut top_classes: Vec<ScopedClass<'_>> = Vec::new();
    collect_top_level_classes(&root, &[], &mut top_classes);
    if top_classes.is_empty() {
        return Ok(Vec::new());
    }
    let top_level_loads = collect_top_level_loads(&root, file)?;
    let (mut test_nodes, helper_nodes): (Vec<_>, Vec<_>) =
        top_classes.into_iter().partition(|(_, c)| is_test_class_node(c));
    // No candidate matches: the historical single-class shape, where
    // the first top-level class is the test whatever it is called. A
    // class inside a module is not a candidate here: a support file
    // in a test directory often declares one, and it has no tests.
    if test_nodes.is_empty() {
        if !single_class_fallback {
            return Ok(Vec::new());
        }
        let mut helper_nodes = helper_nodes;
        let Some(first) = helper_nodes.iter().position(|(scope, _)| scope.is_empty()) else {
            return Ok(Vec::new());
        };
        test_nodes.push(helper_nodes.remove(first));
        return ingest_test_class(&test_nodes[0], &helper_nodes, &top_level_loads, &file_requires, &gem_requires, file).map(|tm| vec![tm]);
    }
    // A later class in this file on one of these (or reopening it) sees
    // it left out or kept. Only for this file: the caller's lists are
    // put back.
    let known = TEST_CONCERNS.with(|c| (c.borrow().unharnessed.len(), c.borrow().harnessed.len()));
    let modules: IngestResult<Vec<TestModule>> = test_nodes
        .iter()
        .map(|class| {
            let tm = ingest_test_class(class, &helper_nodes, &top_level_loads, &file_requires, &gem_requires, file)?;
            let name = tm.name.0.as_str().to_string();
            TEST_CONCERNS.with(|c| {
                let mut c = c.borrow_mut();
                if tm.unharnessed.is_some() { c.unharnessed.push(name) } else { c.harnessed.push(name) }
            });
            Ok(tm)
        })
        .collect();
    TEST_CONCERNS.with(|c| {
        let mut c = c.borrow_mut();
        c.unharnessed.truncate(known.0);
        c.harnessed.truncate(known.1);
    });
    modules
}

pub(super) fn collect_migration_requires(root: &Node<'_>, file: &str) -> Vec<String> {
    let Some(program) = root.as_program_node() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for stmt in program.statements().body().iter() {
        let Some(call) = stmt.as_call_node() else { continue };
        if call.receiver().is_some() {
            continue;
        }
        let Some(args) = call.arguments() else { continue };
        let arg_list: Vec<_> = args.arguments().iter().collect();
        if arg_list.len() != 1 {
            continue;
        }
        let candidate = match call.name().as_slice() {
            b"require" => rails_root_join_path(&arg_list[0]),
            b"require_relative" => arg_list[0]
                .as_string_node()
                .and_then(|s| {
                    std::str::from_utf8(s.unescaped())
                        .ok()
                        .and_then(|rel| resolve_relative_migration_path(file, rel))
                }),
            _ => None,
        };
        if let Some(path) = candidate.and_then(normalize_migration_path)
            && !out.contains(&path)
        {
            out.push(path);
        }
    }
    out
}

fn rails_root_join_path(node: &Node<'_>) -> Option<String> {
    let call = node.as_call_node()?;
    if call.name().as_slice() != b"join" {
        return None;
    }
    let recv = call.receiver()?.as_call_node()?;
    if recv.name().as_slice() != b"root" {
        return None;
    }
    let rails = recv.receiver()?;
    let path = constant_path_of(&rails)?;
    if path.as_slice() != ["Rails"] {
        return None;
    }
    let args = call.arguments()?;
    let mut parts = Vec::new();
    for arg in args.arguments().iter() {
        let s = arg.as_string_node()?;
        parts.push(std::str::from_utf8(s.unescaped()).ok()?.to_string());
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn resolve_relative_migration_path(file: &str, rel: &str) -> Option<String> {
    let base = std::path::Path::new(file).parent().unwrap_or_else(|| std::path::Path::new(""));
    let joined = base.join(rel);
    Some(joined.to_string_lossy().replace('\\', "/"))
}

fn normalize_migration_path(raw: String) -> Option<String> {
    let absolute = raw.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    let joined = stack.join("/");
    let trimmed = joined.strip_suffix(".rb").unwrap_or(&joined);
    let candidate = if trimmed.starts_with("db/migrate/") {
        trimmed
    } else if absolute && let Some(at) = trimmed.rfind("/db/migrate/") {
        &trimmed[at + 1..]
    } else {
        return None;
    };
    if candidate.len() > "db/migrate/".len() {
        Some(candidate.to_string())
    } else {
        None
    }
}

pub(super) fn collect_gem_requires(root: &Node<'_>) -> Vec<String> {
    let Some(program) = root.as_program_node() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for stmt in program.statements().body().iter() {
        let Some(call) = stmt.as_call_node() else { continue };
        if call.receiver().is_some() || call.name().as_slice() != b"require" {
            continue;
        }
        let Some(args) = call.arguments() else { continue };
        let arg_list: Vec<_> = args.arguments().iter().collect();
        if arg_list.len() != 1 {
            continue;
        }
        let Some(s) = arg_list[0].as_string_node() else { continue };
        let Ok(feat) = std::str::from_utf8(s.unescaped()) else { continue };
        let feat = feat.trim();
        if feat.is_empty() || feat.starts_with('/') || feat.starts_with('.') {
            continue;
        }
        let root_name = feat.split('/').next().unwrap_or(feat);
        if matches!(
            root_name,
            "test_helper"
                | "rails_helper"
                | "spec_helper"
                | "application_system_test_case"
                | "rails"
                | "railties"
                | "active_support"
                | "active_model"
                | "active_record"
                | "active_job"
                | "active_storage"
                | "action_controller"
                | "action_dispatch"
                | "action_view"
                | "action_mailer"
                | "action_cable"
                | "action_mailbox"
                | "action_text"
                | "minitest"
                | "mocha"
                | "webmock"
                | "capybara"
                | "selenium"
                | "sqlite3"
                | "bundler"
        ) {
            continue;
        }
        if !out.iter().any(|existing| existing == feat) {
            out.push(feat.to_string());
        }
    }
    out
}

fn ingest_test_class(
    (scope, class): &ScopedClass<'_>,
    top_level_helper_nodes: &[ScopedClass<'_>],
    top_level_loads: &[Expr],
    file_requires: &[String],
    gem_requires: &[String],
    file: &str,
) -> IngestResult<TestModule> {
    let mut name_path = scope.clone();
    name_path.extend(class_name_path(class).ok_or_else(|| IngestError::Unsupported {
        file: file.into(),
        message: "test class name must be a simple constant or path".into(),
    })?);
    let name = ClassId(Symbol::from(name_path.join("::")));

    let parent = class.superclass().and_then(|n| {
        constant_path_of(&n).map(|p| ClassId(Symbol::from(p.join("::"))))
    });

    // Rails convention: `ArticleTest` tests `Article`. Strip the `Test`
    // suffix off the last name-path segment. Unusual naming → None.
    let target = name_path
        .last()
        .and_then(|last| last.strip_suffix("Test"))
        .map(|stem| ClassId(Symbol::from(stem)));

    let mut acc = ClassBody { target, ..ClassBody::default() };
    // A class on a base with no harness is left out whole by the app
    // ingest (`drop_unharnessed`): its body is not read, so a construct
    // in it cannot fail the ingest that only means to report it.
    // The base as written, with the `::` of a rooted `::BaseTest` kept
    // for the lookup (the stored `parent` drops it).
    let written = class.superclass().and_then(|n| {
        let rooted = n.as_constant_path_node().is_some_and(|p| super::util::constant_path_is_rooted(&p));
        parent.as_ref().map(|p| if rooted { format!("::{}", p.0) } else { p.0.to_string() })
    });
    let unharnessed_base = TEST_CONCERNS.with(|c| {
        let c = c.borrow();
        unharnessed_class(scope, name.0.as_str(), written.as_deref(), &c.unharnessed, &c.harnessed)
    });
    let unharnessed = unharnessed_base.is_some();
    // Concerns `test_helper.rb` mixes into `ActiveSupport::TestCase`: a
    // class that derives from a framework base inherits their `included`
    // registrations ahead of its own, as a parent's callbacks run first.
    if !unharnessed && parent.as_ref().is_some_and(|p| is_framework_test_base(p.0.as_str())) {
        for concern in test_case_wide_concerns() {
            apply_test_concern(&concern, &mut acc, &name, 0)?;
        }
    }
    if let Some(class_body) = class.body().filter(|_| !unharnessed) {
        for stmt in flatten_statements(class_body) {
            if !class_body_statement(&stmt, file, &mut acc, &name, 0)? {
                report_dropped_statement(&stmt, file, &name);
            }
        }
    }
    let ClassBody { mut tests, mut setup, mut inner_classes, mut helpers, mut constants, mut includes, mut teardowns, target, prepends, hoisted_modules, .. } = acc;
    // A hoisted module is read by its file-scope name everywhere the class
    // body could name it, and a hook module, now outside the test class,
    // reads the class's own constants through the class.
    if !hoisted_modules.is_empty() || !prepends.is_empty() {
        let owner: Vec<&str> = name.0.as_str().split("::").collect();
        let own_constants: Vec<String> = constants.iter().map(|(c, _)| c.as_str().to_string()).collect();
        let renamed = |leaf: &str| {
            hoisted_modules.iter().find(|(w, _)| w.as_str() == leaf).map(|(_, h)| vec![h.0.clone()])
        };
        let qualified = |leaf: &str| {
            renamed(leaf).or_else(|| {
                own_constants.iter().any(|c| c == leaf).then(|| {
                    owner.iter().map(|s| Symbol::from(*s)).chain(std::iter::once(Symbol::from(leaf))).collect()
                })
            })
        };
        let hooks: Vec<&ClassId> = prepends.iter().map(|(_, m, _)| m).collect();
        for test in &mut tests {
            rewrite_const_reads(&mut test.body, &owner, &|leaf, _| renamed(leaf));
        }
        for body in setup.iter_mut().chain(teardowns.iter_mut()).chain(constants.iter_mut().map(|(_, v)| v)) {
            rewrite_const_reads(body, &owner, &|leaf, _| renamed(leaf));
        }
        for method in &mut helpers {
            rewrite_const_reads(&mut method.body, &owner, &|leaf, _| renamed(leaf));
        }
        // `include Helpers` of a module declared in the class body.
        let rename_include = |inc: &mut ClassId| {
            let path: Vec<Symbol> = inc.0.as_str().split("::").map(Symbol::from).collect();
            if let Some(at) = lexical_head(&path, &owner)
                && path.len() == at + 1
                && let Some(new) = renamed(path[at].as_str())
            {
                *inc = ClassId(new[0].clone());
            }
        };
        includes.iter_mut().for_each(rename_include);
        // A hoisted module's constants, class instance variables and
        // `self.prepended` hook run before the test class exists, so none
        // of them can read the class's constants.
        for class in inner_classes.iter().filter(|c| is_hoisted_module(c, &hoisted_modules, &hooks)) {
            let own: Vec<&str> = class.constants().map(|(c, _)| c.as_str()).collect();
            let reads_owner = |path: &[Symbol]| {
                let Some(at) = lexical_head(path, &owner) else { return false };
                let qualified_here = at > 0;
                path.get(at).is_some_and(|h| (qualified_here || !own.contains(&h.as_str())) && own_constants.iter().any(|c| c == h.as_str()))
            };
            let load_time = class
                .constants()
                .map(|(c, v)| (format!("constant `{}`", c.as_str()), v))
                .chain(class.ran.variables().map(|v| ("a class instance variable".to_string(), v)))
                .chain(
                    class
                        .methods()
                        .filter(|m| m.receiver == MethodReceiver::Class && ["prepended", "included", "extended"].contains(&m.name.as_str()))
                        .map(|m| (format!("`self.{}`", m.name.as_str()), &m.body)),
                );
            for (what, value) in load_time {
                if const_paths(value).iter().any(|p| reads_owner(p)) {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: format!(
                            "{what} of module `{}` in test class `{}` reads the test class's constants, which a module hoisted out of the class cannot read",
                            hoisted_modules.iter().find(|(_, h)| *h == class.name).map(|(w, _)| w.as_str()).unwrap_or(class.name.0.as_str()),
                            name.0.as_str()
                        ),
                    });
                }
            }
        }
        for class in &mut inner_classes {
            class.includes_mut().for_each(rename_include);
            if !is_hoisted_module(class, &hoisted_modules, &hooks) {
                for method in class.methods_mut() {
                    rewrite_const_reads(&mut method.body, &owner, &|leaf, _| renamed(leaf));
                }
                continue;
            }
            // Read as in the class body: the module's own constants first,
            // then the class's modules and constants.
            let own: Vec<String> = class.constants().map(|(c, _)| c.as_str().to_string()).collect();
            // `HookTest::Labels` names the class's, whatever the module has.
            let in_module = |leaf: &str, through_class: bool| {
                if !through_class && own.iter().any(|c| c == leaf) { None } else { qualified(leaf) }
            };
            for method in class.methods_mut() {
                rewrite_const_reads(&mut method.body, &owner, &in_module);
            }
            for (_, value) in class.constants_mut() {
                rewrite_const_reads(value, &owner, &in_module);
            }
            for value in class.ran.variables_mut() {
                rewrite_const_reads(value, &owner, &in_module);
            }
        }
    }
    let body_classes = inner_classes.iter().map(|c| c.name.clone()).collect();

    // ActiveSupport runs `teardown do … end` blocks after every test,
    // passed or failed, after the class's own `def teardown` and in
    // reverse of the order they were declared. The harness calls the
    // test's `teardown` after each test the same way, so the blocks
    // become that method. An early `return` in `def teardown` must not
    // skip the blocks — wrap the method body in `ensure` so they run.
    //
    // Always `super` in a trailing ensure: TestBase's teardown runs
    // `mocha_verify` / stub-slot verifies (see `patch_stub_lifecycle`).
    // A subclass `def teardown` that omits `super` leaves Mocha expects
    // installed, and the next test fails with "unexpected invocation"
    // (campfire's CachedResponsesTest after this ingest landed).
    // Method-level `ensure` (`implicit: true`) is the outer shape; the
    // nested `begin/ensure` around the blocks is explicit so `super`
    // still runs when a block raises.
    //
    // When `def teardown` already calls `super` (including conditionally),
    // mark it at the call site and skip the ensure fallback so mocha
    // verify runs exactly once on every path.
    if !teardowns.is_empty() {
        let blocks = Expr::new(
            Span::synthetic(),
            ExprNode::Seq {
                exprs: teardowns.into_iter().rev().collect(),
            },
        );
        wrap_teardown_blocks(&mut helpers, &name, blocks);
    }

    // Top-level helper classes (e.g. `class Article < ActiveRecord::
    // Base` declared next to `ViewHelpersTest` in the same file) ingest
    // as LibraryClass and flow through the same `inner_classes` channel
    // as body-internal helpers. The per-target emit paths already hoist
    // `inner_classes` to file scope above the test body — same routing,
    // no further per-target changes needed.
    //
    // Additional `*Test`-shaped classes are each a module of their
    // own — `ingest_test_files` splits them before this runs — so
    // every node here is a genuine helper. (They used to be dropped:
    // an inner class does not get the `< Minitest::Test → < TestBase`
    // parent rewrite the test class does, so emitting one inline
    // would have Minitest find it under CRuby and run it against the
    // wrong assertion surface.)
    for (helper_scope, helper_node) in top_level_helper_nodes {
        let lc = library_class_from_node_with_scope(helper_node, helper_scope, file)?;
        inner_classes.push(lc);
    }

    Ok(TestModule {
        name,
        parent,
        target,
        tests,
        setup,
        inner_classes,
        body_classes,
        helpers,
        constants,
        includes,
        prepends,
        unharnessed: unharnessed_base.map(|b| ClassId(Symbol::from(b.as_str()))),
        top_level_loads: top_level_loads.to_vec(),
        file_requires: file_requires.to_vec(),
        gem_requires: gem_requires.to_vec(),
    })
}

/// The record callbacks a test class body may add to a model with a
/// block (`Bid.after_create { … }`): each is the base class's no-op hook
/// method of the same name, which the model's own callbacks override, so
/// the block runs after them as Rails runs a callback registered later.
const TEST_BODY_RECORD_CALLBACKS: &[&str] =
    &["after_validation", "after_save", "after_create", "after_update", "after_destroy"];

/// `Model.prepend(Hooks)`, Hooks a module this test class body declared,
/// and `Model.after_create { … }`, which becomes such a module of its
/// own: a method of the callback's name that runs the model's callbacks
/// (`super`) and then the block, with the record as `self`. Ruby runs
/// both as the class body loads, so the model carries them for every
/// test after; so does the emitted file. `None` when the statement is
/// neither.
fn test_body_prepend(stmt: &Node<'_>, file: &str, acc: &mut ClassBody, name: &ClassId) -> IngestResult<Option<bool>> {
    let Some(call) = stmt.as_call_node() else { return Ok(None) };
    let method = constant_id_str(&call.name()).to_string();
    if method != "prepend" && !TEST_BODY_RECORD_CALLBACKS.contains(&method.as_str()) {
        return Ok(None);
    }
    let Some(receiver) = call.receiver() else { return Ok(None) };
    let Some(model) = constant_path_of(&receiver) else { return Ok(None) };
    // Under a namespaced test class a bare `Bid` may be `Admin::Bid`; the
    // registration, emitted at file scope, would hook `::Bid`. Only a
    // rooted name means the same in both places.
    if name.0.as_str().contains("::") && !super::util::is_rooted(&receiver) {
        return Ok(None);
    }
    let model = ClassId(Symbol::from(model.join("::")));
    let span = super::util::node_span(stmt, file);
    if method == "prepend" {
        let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let [arg] = args.as_slice() else { return Ok(None) };
        if call.block().is_some() {
            return Ok(None);
        }
        let Some(written) = constant_path_of(arg) else { return Ok(None) };
        // `Hooks`, or the class's own path to it (`Admin::HookTest::Hooks`);
        // a rooted `::Hooks` is a top-level module, not the class's.
        let owner: Vec<&str> = name.0.as_str().split("::").collect();
        let mut path: Vec<Symbol> = written.iter().map(|s| Symbol::from(s.as_str())).collect();
        if super::util::is_rooted(arg) {
            path.insert(0, Symbol::from(""));
        }
        let leaf = lexical_head(&path, &owner).filter(|at| path.len() == at + 1).map(|at| path[at].clone());
        let Some((_, module)) = acc.hoisted_modules.iter().find(|(w, _)| Some(w) == leaf.as_ref()) else {
            return Ok(None);
        };
        let module = module.clone();
        acc.prepends.push((model, module, span));
        return Ok(Some(true));
    }
    if call.arguments().is_some() {
        return Ok(None);
    }
    let expr = ingest_expr(stmt, file)?;
    let ExprNode::Send { block: Some(block), .. } = &*expr.node else { return Ok(None) };
    let ExprNode::Lambda { params, rest_param: None, block_param: None, body, extra_params, .. } = &*block.node else {
        return Ok(None);
    };
    if params.len() > 1 || !extra_params.is_empty() {
        return Ok(None);
    }
    // A numbered-parameter block (`{ _1.title = … }`) has no parameter
    // list; `_1` is the record, as `|record|` is. `_2` and up are not
    // passed by Rails.
    let numbered = if params.is_empty() { numbered_reads(body) } else { Vec::new() };
    if numbered.iter().any(|n| n != "_1") {
        return Ok(None);
    }
    let mut params = params.clone();
    let mut body = body.clone();
    if !numbered.is_empty() {
        // `_1` cannot be assigned: the record goes in a local of its own,
        // one no name in the block already is.
        let mut names = Vec::new();
        local_names(&body, &mut names);
        let mut record = "__record".to_string();
        let mut n = 1;
        while names.iter().any(|v| v.as_str() == record) {
            record = format!("__record_{n}");
            n += 1;
        }
        let record = Symbol::from(record);
        rename_numbered_one(&mut body, &record);
        params.push(record);
    }
    // The block becomes a method: a local it reads from the class body
    // around it would be unbound there.
    if captures_outer_local(&body, &params) {
        return Ok(None);
    }
    let syn = Span::synthetic();
    let mut exprs = vec![Expr::new(syn, ExprNode::Super { args: Some(Vec::new()), block: None })];
    // `after_create { |record| … }` is handed the record: here, self.
    if let Some(param) = params.first() {
        exprs.push(Expr::new(
            syn,
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: param.clone() },
                value: Expr::new(syn, ExprNode::SelfRef),
            },
        ));
    }
    // The block's own `next` leaves the callback; in the method, after
    // `super`, that is `return`. A `break`, `redo` or `return` of its own
    // raises LocalJumpError in Rails' proc callback: not modelled.
    if !callback_exits_as_method(&mut body) {
        return Ok(None);
    }
    exprs.push(body);
    // `ConcurrencyTestBidAfterCreate`, numbered from the second of its kind.
    let base = format!(
        "{}{}{}",
        name.0.as_str().replace("::", ""),
        model.0.as_str().replace("::", ""),
        camelize_callback(&method),
    );
    let module = unique_module_name(ClassId(Symbol::from(base)), &acc.inner_classes);
    let hook = MethodDef {
        name_span: span,
        name: Symbol::from(method.as_str()),
        receiver: MethodReceiver::Instance,
        visibility: MethodVisibility::Public,
        params: Vec::new(),
        unsupported_formals: None,
        has_anonymous_block: false,
        body: Expr::new(span, ExprNode::Seq { exprs }),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(module.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    };
    let lc = LibraryClass {
        is_module: true,
        ..LibraryClass::new(module.clone())
    }.with_methods(vec![hook]);
    acc.inner_classes.push(lc);
    acc.prepends.push((model, module, span));
    Ok(Some(true))
}

/// A module declared in test class `owner`'s body, hoisted to file scope
/// under the owner's name (`ConcurrencyTest` + `BidHooks`): under its own
/// bare name it would reopen an app module of that name.
fn hoisted_module_name(owner: &ClassId, written: &Symbol) -> ClassId {
    ClassId(Symbol::from(format!("{}{}", owner.0.as_str().replace("::", ""), written.as_str())))
}

/// The numbered block parameters (`_1` … `_9`) `expr` reads outside any
/// nested block, which has its own.
pub(crate) fn numbered_reads(expr: &Expr) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(expr: &Expr, out: &mut Vec<String>) {
        match &*expr.node {
            ExprNode::Lambda { .. } => return,
            ExprNode::Var { name, .. } => {
                let n = name.as_str();
                if n.len() == 2 && n.starts_with('_') && n.as_bytes()[1].is_ascii_digit() && n != "_0" && !out.iter().any(|o| o == n) {
                    out.push(n.to_string());
                }
            }
            _ => {}
        }
        expr.node.for_each_child(&mut |child| walk(child, out));
    }
    walk(expr, &mut out);
    out
}

/// `_1` read outside any nested block, as `to`.
pub(crate) fn rename_numbered_one(expr: &mut Expr, to: &Symbol) {
    match &mut *expr.node {
        ExprNode::Lambda { .. } => return,
        ExprNode::Var { name, .. } if name.as_str() == "_1" => *name = to.clone(),
        _ => {}
    }
    expr.node.for_each_child_mut(&mut |child| rename_numbered_one(child, to));
}

/// Every local name `expr` reads, assigns or binds as a block parameter.
pub(crate) fn local_names(expr: &Expr, out: &mut Vec<Symbol>) {
    match &*expr.node {
        ExprNode::Var { name, .. } | ExprNode::Assign { target: LValue::Var { name, .. }, .. } => out.push(name.clone()),
        ExprNode::Lambda { params, .. } => out.extend(params.iter().cloned()),
        _ => {}
    }
    expr.node.for_each_child(&mut |child| local_names(child, out));
}

/// Whether a callback block reads a local it neither binds (`params`, an
/// assignment, a nested block's parameters, a numbered or `it` one) nor
/// is a global: one captured from the class body.
fn captures_outer_local(body: &Expr, params: &[Symbol]) -> bool {
    let mut bound: Vec<Symbol> = params.to_vec();
    fn binds(expr: &Expr, out: &mut Vec<Symbol>) {
        match &*expr.node {
            ExprNode::Assign { target: LValue::Var { name, .. }, .. } => out.push(name.clone()),
            ExprNode::Lambda { params, .. } => out.extend(params.iter().cloned()),
            _ => {}
        }
        expr.node.for_each_child(&mut |child| binds(child, out));
    }
    binds(body, &mut bound);
    fn reads(expr: &Expr, bound: &[Symbol]) -> bool {
        if let ExprNode::Var { name, .. } = &*expr.node {
            let n = name.as_str();
            let implicit = n == "it" || n.starts_with('$') || (n.len() == 2 && n.starts_with('_') && n.as_bytes()[1].is_ascii_digit());
            if !implicit && !bound.contains(name) {
                return true;
            }
        }
        let mut found = false;
        expr.node.for_each_child(&mut |child| found = found || reads(child, bound));
        found
    }
    reads(body, &bound)
}

/// Where in a `Const` path the name the test class body would resolve
/// sits: 0 for a bare lookup (`Hooks::X`), past the class for a path
/// through it (`HookTest::Hooks::X`, `::HookTest::Hooks::X`). `None` for
/// any other rooted path (`::Hooks`), which names a top-level constant.
fn lexical_head(path: &[Symbol], owner: &[&str]) -> Option<usize> {
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let from = usize::from(rooted);
    let rel = &path[from..];
    let through_owner = rel.len() > owner.len() && rel.iter().zip(owner).all(|(a, b)| a.as_str() == *b);
    match (rooted, through_owner) {
        (_, true) => Some(from + owner.len()),
        (false, false) if !path.is_empty() => Some(0),
        _ => None,
    }
}

/// A module the test class body declared or a callback synthesized, now
/// at file scope: its reads are resolved as the class body would.
fn is_hoisted_module(class: &LibraryClass, hoisted: &[(Symbol, ClassId)], hooks: &[&ClassId]) -> bool {
    hoisted.iter().any(|(_, h)| *h == class.name) || hooks.contains(&&class.name)
}

/// Every `Const` path `expr` reads.
fn const_paths(expr: &Expr) -> Vec<Vec<Symbol>> {
    let mut out = Vec::new();
    fn walk(expr: &Expr, out: &mut Vec<Vec<Symbol>>) {
        if let ExprNode::Const { path } = &*expr.node {
            out.push(path.clone());
        }
        expr.node.for_each_child(&mut |child| walk(child, out));
    }
    walk(expr, &mut out);
    out
}

/// `name`, or `name` numbered from 2, whichever no class or module the
/// test file hoists already has: a declared module and a synthesized
/// callback module must not merge.
fn unique_module_name(name: ClassId, hoisted: &[LibraryClass]) -> ClassId {
    let taken = |candidate: &str| hoisted.iter().any(|c| c.name.0.as_str() == candidate);
    if !taken(name.0.as_str()) {
        return name;
    }
    let mut n = 2;
    while taken(&format!("{}{n}", name.0.as_str())) {
        n += 1;
    }
    ClassId(Symbol::from(format!("{}{n}", name.0.as_str())))
}

/// Whether `expr` holds a `return` anywhere, in nested blocks and loops too:
/// in a block callback each is a LocalJumpError in Rails.
fn holds_return(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::Return { .. }) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |child| found = found || holds_return(child));
    found
}

/// Rewrites a callback block's own `next` (one in no nested block or
/// loop) to `return`. False when the block has a `break` or `redo` of its
/// own, or a `return` anywhere.
fn callback_exits_as_method(expr: &mut Expr) -> bool {
    match &mut *expr.node {
        ExprNode::Lambda { .. } | ExprNode::While { .. } => return !holds_return(expr),
        ExprNode::Break { .. } | ExprNode::Redo | ExprNode::Return { .. } => return false,
        ExprNode::Next { value } => {
            let value = value.take().unwrap_or_else(|| Expr::new(expr.span, ExprNode::Lit { value: Literal::Nil }));
            *expr.node = ExprNode::Return { value };
        }
        _ => {}
    }
    let mut ok = true;
    expr.node.for_each_child_mut(&mut |child| {
        if !callback_exits_as_method(child) {
            ok = false;
        }
    });
    ok
}

/// Each `Const` read whose first name, as the test class body would see
/// it (bare, or under the test class), `to` maps: that name is replaced by
/// `to`'s path and the rest of the path kept (`Hooks::TOKEN` →
/// `ConcurrencyTestHooks::TOKEN`).
fn rewrite_const_reads(expr: &mut Expr, owner: &[&str], to: &dyn Fn(&str, bool) -> Option<Vec<Symbol>>) {
    if let ExprNode::Const { path } = &mut *expr.node
        && let Some(at) = lexical_head(path, owner)
        && let Some(new) = to(path[at].as_str(), at > 0)
    {
        let rest: Vec<Symbol> = path[at + 1..].to_vec();
        *path = new.into_iter().chain(rest).collect();
    }
    // `defined?(Hooks)` names the constant without reading it; the
    // generic walk leaves that operand alone.
    if let ExprNode::Defined { operand } = &mut *expr.node {
        rewrite_const_reads(operand, owner, to);
    }
    expr.node.for_each_child_mut(&mut |child| rewrite_const_reads(child, owner, to));
}

/// `after_create` → `AfterCreate`, for a synthesized module's name.
fn camelize_callback(method: &str) -> String {
    method
        .split('_')
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map(|c| c.to_ascii_uppercase().to_string() + chars.as_str()).unwrap_or_default()
        })
        .collect()
}

/// A test class body statement the ingest does not model, ledgered by
/// name: the emitted class goes without it (`INPUT[:accent] = ACCENT`
/// between two constants, so a later constant built from `INPUT` misses
/// the key).
/// A bare `private` is not one: the helpers below it are called from the
/// class's own tests either way.
fn report_dropped_statement(stmt: &Node, file: &str, class: &ClassId) {
    let construct = match stmt.as_call_node() {
        Some(call) => constant_id_str(&call.name()).to_string(),
        None => "statement".to_string(),
    };
    let bare_marker = stmt.as_call_node().is_some_and(|call| call.receiver().is_none() && call.arguments().is_none());
    if bare_marker && matches!(construct.as_str(), "private" | "protected" | "public") {
        return;
    }
    let line = String::from_utf8_lossy(stmt.location().as_slice()).lines().next().unwrap_or("").to_string();
    super::prism::push(crate::lower::residue_diagnostic(
        "test_class_body",
        &construct,
        super::util::node_span(stmt, file),
        "not modelled",
        format!("`{line}` in the body of test class `{}` is not modelled and is dropped", class.0.as_str()),
    ));
}

/// `self.use_transactional_tests = false` (or `true`) as
/// `def self.use_transactional_tests; <bool>; end`. The shim calls that
/// class method; `TestBase` answers true when the class does not override it.
fn transactional_tests_method(stmt: &Node) -> Option<MethodDef> {
    let call = stmt.as_call_node()?;
    if constant_id_str(&call.name()) != "use_transactional_tests=" {
        return None;
    }
    let recv = call.receiver()?;
    if recv.as_self_node().is_none() {
        return None;
    }
    let args = call.arguments()?;
    let arg = args.arguments().iter().next()?;
    let value = if arg.as_true_node().is_some() {
        true
    } else if arg.as_false_node().is_some() {
        false
    } else {
        return None;
    };
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Lit {
            value: Literal::Bool { value },
        },
    );
    Some(MethodDef {
        name: Symbol::from("use_transactional_tests"),
        receiver: MethodReceiver::Class,
        visibility: MethodVisibility::Public,
        params: Vec::new(),
        unsupported_formals: None,
        has_anonymous_block: false,
        block_param: None,
        name_span: Span::synthetic(),
        body,
        signature: Some(Ty::Fn(Box::new(FnTy {
            params: Vec::new().into(),
            block: None,
            ret: std::sync::Arc::new(Ty::Bool),
            effects: EffectSet::pure(),
        }))),
        effects: EffectSet::pure(),
        enclosing_class: None,
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
    })
}

/// The app-wide `setup do … end` an app's `test/test_helper.rb` puts on
/// `ActiveSupport::TestCase` (reopened there, or nested as `module
/// ActiveSupport; class TestCase`). Rails runs it before every test
/// case's own setup, so the caller splices it ahead of each test
/// module's `setup` — the same move `splice_test_helpers` makes for the
/// helper modules that file includes.
///
/// campfire's is three statements — clear the cable test adapter,
/// replace the web-push pool, forbid network — and the middle one is
/// why this exists: `Room::PushTest` waits on the pool's task counter,
/// which is cumulative, so every test needs the fresh pool the app's
/// own setup gives it. Without the splice the suite's first push test
/// leaves a count the next one's wait is satisfied by before its tasks
/// have run.
///
/// Only the `setup` hook is read. `fixtures :all`, `parallelize`, and
/// the `include` list are the harness's concern (the includes are read
/// by `ingest_test_helper_modules`), and a `teardown` there has no
/// home yet — the emitted `TestBase#teardown` is ours.
pub fn ingest_test_case_setup(source: &[u8], file: &str) -> IngestResult<Option<Expr>> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let mut classes: Vec<ScopedClass<'_>> = Vec::new();
    collect_top_level_classes(&root, &[], &mut classes);
    for (scope, class) in classes {
        let Some(path) = class_name_path(&class) else { continue };
        // Not any `…::TestCase`: an `ActionController::TestCase` reopen's callbacks would run on model tests too.
        let full: Vec<&str> = scope.iter().chain(path.iter()).map(String::as_str).collect();
        if full != ["ActiveSupport", "TestCase"] {
            continue;
        }
        let Some(body) = class.body() else { continue };
        let mut setup: Option<Expr> = None;
        let mut after_fixtures: Vec<Expr> = Vec::new();
        for stmt in flatten_statements(body) {
            if setup.is_none() {
                if let Some(found) = ingest_setup_declaration(&stmt, file)? {
                    setup = Some(found);
                    continue;
                }
            }
            if let Some(stmts) = ingest_load_fixtures_override(&stmt, file)? {
                after_fixtures = stmts;
            }
        }
        if after_fixtures.is_empty() {
            return Ok(setup);
        }
        // The fixture hook's statements run first: Rails loads fixtures
        // in `before_setup`, ahead of every `setup` block, and the
        // harness reloads them per test before this runs.
        let mut exprs = after_fixtures;
        match setup {
            Some(s) => match *s.node {
                ExprNode::Seq { exprs: own } => exprs.extend(own),
                node => exprs.push(Expr::new(s.span, node)),
            },
            None => {}
        }
        return Ok(Some(Expr::new(Span::synthetic(), ExprNode::Seq { exprs })));
    }
    Ok(None)
}

/// App-wide `teardown do … end` blocks declared on `ActiveSupport::TestCase`
/// inside `test/test_helper.rb`, in reverse (ActiveSupport LIFO) order.
pub fn ingest_test_case_teardown(source: &[u8], file: &str) -> IngestResult<Option<Expr>> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    let mut classes: Vec<ScopedClass<'_>> = Vec::new();
    collect_top_level_classes(&root, &[], &mut classes);
    let mut teardowns: Vec<Expr> = Vec::new();
    for (scope, class) in classes {
        let Some(path) = class_name_path(&class) else { continue };
        // Not any `…::TestCase`: an `ActionController::TestCase` reopen's callbacks would run on model tests too.
        let full: Vec<&str> = scope.iter().chain(path.iter()).map(String::as_str).collect();
        if full != ["ActiveSupport", "TestCase"] {
            continue;
        }
        let Some(body) = class.body() else { continue };
        for stmt in flatten_statements(body) {
            if let Some(found) = ingest_teardown_block(&stmt, file)? {
                teardowns.push(found);
            }
        }
    }
    if teardowns.is_empty() {
        return Ok(None);
    }
    teardowns.reverse();
    Ok(Some(Expr::new(Span::synthetic(), ExprNode::Seq { exprs: teardowns })))
}

/// Wrap `blocks` into `def teardown` on `helpers`, preserving any existing
/// `def teardown` (running `own` before `blocks`, and `super()` once in an
/// `ensure` clause — matching ActiveSupport/Minitest teardown semantics).
pub(crate) fn wrap_teardown_blocks(helpers: &mut Vec<MethodDef>, class_name: &ClassId, blocks: Expr) {
    let syn = Span::synthetic();
    let super_call = || {
        Expr::new(
            syn,
            ExprNode::Super { args: Some(Vec::new()), block: None },
        )
    };
    let own = helpers.iter().position(|m| m.name.as_str() == "teardown");
    let (name_span, body) = match own.map(|i| helpers.remove(i)) {
        Some(m) => {
            let flag = Symbol::from("__teardown_super_ran");
            let flag_lit = |value: bool| {
                Expr::new(syn, ExprNode::Lit { value: Literal::Bool { value } })
            };
            let flag_var = || {
                Expr::new(
                    syn,
                    ExprNode::Var {
                        id: VarId(0),
                        name: flag.clone(),
                    },
                )
            };
            let assign_flag = |value: bool| {
                Expr::new(
                    syn,
                    ExprNode::Assign {
                        target: LValue::Var {
                            id: VarId(0),
                            name: flag.clone(),
                        },
                        value: flag_lit(value),
                    },
                )
            };
            let mut own_body = m.body;
            // When `own_body` was already wrapped by an earlier `teardown do ... end`
            // pass, its `BeginRescue` had `implicit: true` (eliding `begin`/`end`
            // inside `def teardown`). Nesting it inside another `BeginRescue` must
            // restore explicit `begin ... end` or Ruby sees two `ensure` clauses
            // directly in the `def` body.
            if let ExprNode::BeginRescue { implicit, .. } = &mut *own_body.node {
                *implicit = false;
            }
            mark_teardown_super_ran(&mut own_body, &flag);
            let fallback_super = Expr::new(
                syn,
                ExprNode::If {
                    cond: flag_var(),
                    then_branch: Expr::new(syn, ExprNode::Lit { value: Literal::Nil }),
                    else_branch: super_call(),
                },
            );
            let blocks_then_super = Expr::new(
                syn,
                ExprNode::BeginRescue {
                    body: blocks,
                    rescues: Vec::new(),
                    else_branch: None,
                    ensure: Some(Box::new(fallback_super)),
                    implicit: false,
                },
            );
            (
                m.name_span,
                Expr::new(
                    syn,
                    ExprNode::BeginRescue {
                        body: Expr::new(
                            syn,
                            ExprNode::Seq {
                                exprs: vec![assign_flag(false), own_body],
                            },
                        ),
                        rescues: Vec::new(),
                        else_branch: None,
                        ensure: Some(Box::new(blocks_then_super)),
                        implicit: true,
                    },
                ),
            )
        }
        None => (
            Span::synthetic(),
            Expr::new(
                Span::synthetic(),
                ExprNode::BeginRescue {
                    body: blocks,
                    rescues: Vec::new(),
                    else_branch: None,
                    ensure: Some(Box::new(super_call())),
                    implicit: true,
                },
            ),
        ),
    };
    helpers.push(MethodDef {
        name_span,
        name: Symbol::from("teardown"),
        receiver: crate::dialect::MethodReceiver::Instance,
        visibility: crate::dialect::MethodVisibility::Public,
        params: Vec::new(),
        unsupported_formals: None,
        has_anonymous_block: false,
        body,
        signature: None,
        effects: crate::effect::EffectSet::default(),
        enclosing_class: Some(class_name.0.clone()),
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// Rewrite every `super` in a teardown body to set `__teardown_super_ran`
/// before the call, so the ensure fallback can skip a second inherited
/// teardown. Works for bare `super`, `super(...)`, and conditional forms
/// (`super if x`) — only executed Super sites flip the flag.
fn mark_teardown_super_ran(expr: &mut Expr, flag: &Symbol) {
    if matches!(&*expr.node, ExprNode::Super { .. }) {
        let super_expr = std::mem::replace(
            expr,
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
        );
        *expr = Expr::new(
            super_expr.span,
            ExprNode::Seq {
                exprs: vec![
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Assign {
                            target: LValue::Var {
                                id: VarId(0),
                                name: flag.clone(),
                            },
                            value: Expr::new(
                                Span::synthetic(),
                                ExprNode::Lit {
                                    value: Literal::Bool { value: true },
                                },
                            ),
                        },
                    ),
                    super_expr,
                ],
            },
        );
        return;
    }
    expr.node
        .for_each_child_mut(&mut |child| mark_teardown_super_ran(child, flag));
}

/// `def load_fixtures(config) = (fixtures = super; …; fixtures)` on the
/// app's `ActiveSupport::TestCase` — work to do once fixtures are in
/// the database. campfire repairs `rooms.messages_count` there, because
/// `fixtures :all` inserts messages before the rooms they count:
///
/// ```ruby
/// def load_fixtures(config)
///   fixtures = super
///   Room::MessagesCount.ensure!
///   Room::MessagesCount.backfill!
///   fixtures
/// end
/// ```
///
/// Only that shape — `super` first (bare or assigned), its value last
/// when assigned — is read, as the statements between. The harness
/// loads fixtures itself, so those statements are what the override
/// adds. Any other shape is an error rather than a hook silently left
/// out.
fn ingest_load_fixtures_override(stmt: &Node<'_>, file: &str) -> IngestResult<Option<Vec<Expr>>> {
    let Some(def) = stmt.as_def_node() else { return Ok(None) };
    if std::str::from_utf8(def.name().as_slice()).ok() != Some("load_fixtures") {
        return Ok(None);
    }
    let unsupported = || IngestError::Unsupported {
        file: file.into(),
        message: "a `load_fixtures` override other than `x = super; …; x` is not supported".into(),
    };
    let Some(body) = def.body() else { return Ok(Some(Vec::new())) };
    let body = ingest_expr(&body, file)?;
    let mut stmts = match *body.node {
        ExprNode::Seq { exprs } => exprs,
        node => vec![Expr::new(body.span, node)],
    };
    if stmts.is_empty() {
        return Err(unsupported());
    }
    let first = stmts.remove(0);
    let is_super = |e: &Expr| matches!(&*e.node, ExprNode::Super { .. });
    match &*first.node {
        _ if is_super(&first) => {}
        ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } if is_super(value) => {
            let returns_it = stmts
                .last()
                .is_some_and(|e| matches!(&*e.node, ExprNode::Var { name: n, .. } if n == name));
            if !returns_it {
                return Err(unsupported());
            }
            stmts.pop();
        }
        _ => return Err(unsupported()),
    }
    Ok(Some(stmts))
}

/// Collect every class the file declares outside another class, each
/// with the path of the modules that enclose it. `module Models; class
/// PostTest` gives `(["Models"], PostTest)`, the same class as `class
/// Models::PostTest`. The walk does not go into class bodies: a class
/// inside a test class is a helper of that test class.
fn collect_top_level_classes<'pr>(
    node: &Node<'pr>,
    scope: &[String],
    out: &mut Vec<ScopedClass<'pr>>,
) {
    if let Some(c) = node.as_class_node() {
        out.push((scope.to_vec(), c));
        return;
    }
    if let Some(p) = node.as_program_node() {
        collect_top_level_classes(&p.statements().as_node(), scope, out);
        return;
    }
    if let Some(s) = node.as_statements_node() {
        for stmt in s.body().iter() {
            collect_top_level_classes(&stmt, scope, out);
        }
        return;
    }
    if let Some(m) = node.as_module_node() {
        let mut inner = scope.to_vec();
        // One entry, not one per segment: `module Models::Admin` does not open `Models`.
        inner.push(module_name_path(&m).unwrap_or_default().join("::"));
        if let Some(body) = m.body() {
            collect_top_level_classes(&body, &inner, out);
        }
    }
}

type ScopedClass<'pr> = (Vec<String>, ruby_prism::ClassNode<'pr>);

/// Collect top-level `load` statements (bare `load(...)` or `load(...) unless/if ...`)
/// at file scope in a test file, e.g. `load Rails.root.join("script/tool").to_s unless defined?(Tool)`.
fn collect_top_level_loads(root: &Node<'_>, file: &str) -> IngestResult<Vec<Expr>> {
    fn is_load_call(node: &Node<'_>) -> bool {
        let Some(call) = node.as_call_node() else {
            return false;
        };
        if call.name().as_slice() != b"load" || call.arguments().is_none() {
            return false;
        }
        match call.receiver() {
            None => true,
            Some(r) => constant_path_of(&r).is_some_and(|p| p == ["Kernel"]),
        }
    }
    fn statements_are_load(node: &Node<'_>) -> bool {
        if is_load_call(node) {
            return true;
        }
        if let Some(s) = node.as_statements_node() {
            let body: Vec<_> = s.body().iter().collect();
            return body.len() == 1 && is_load_call(&body[0]);
        }
        false
    }
    fn is_top_level_load_stmt(stmt: &Node<'_>) -> bool {
        if is_load_call(stmt) {
            return true;
        }
        if let Some(u) = stmt.as_unless_node() {
            return u.else_clause().is_none()
                && u.statements().is_some_and(|s| statements_are_load(&s.as_node()));
        }
        if let Some(i) = stmt.as_if_node() {
            return i.subsequent().is_none()
                && i.statements().is_some_and(|s| statements_are_load(&s.as_node()));
        }
        false
    }
    let Some(program) = root.as_program_node() else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for stmt in program.statements().body().iter() {
        if is_top_level_load_stmt(&stmt) {
            out.push(ingest_expr(&stmt, file)?);
        }
    }
    Ok(out)
}

/// Heuristic: a class is "the test class" when its name ends with
/// `Test` (e.g. `ViewHelpersTest`, `InflectorTest`) OR when its parent
/// path's leaf segment is a known test base (`Test`, `TestCase`,
/// `IntegrationTest`). The two conditions together cover both the
/// framework's own `< Minitest::Test` shape and Rails app tests'
/// `< ActiveSupport::TestCase` / `< ActionDispatch::IntegrationTest`.
fn is_test_class_node(c: &ruby_prism::ClassNode<'_>) -> bool {
    if let Some(name_path) = class_name_path(c) {
        if let Some(last) = name_path.last() {
            if last.ends_with("Test") {
                return true;
            }
        }
    }
    if let Some(parent_node) = c.superclass() {
        if let Some(parent_path) = constant_path_of(&parent_node) {
            if let Some(last) = parent_path.last() {
                if matches!(last.as_str(), "Test" | "TestCase" | "IntegrationTest") {
                    return true;
                }
            }
        }
    }
    false
}

/// Recognize `setup do ... end` (Call with method=setup, block body)
/// and `def setup; ...; end` (DefNode named setup). Returns the body
/// expression in either case. Other shapes return Ok(None).
/// What a test class body declares, gathered statement by statement:
/// the class's own and, through `apply_test_concern`, the statements of
/// a test helper Concern's `included` block where it is included.
#[derive(Default)]
struct ClassBody {
    tests: Vec<Test>,
    /// Each test's Ruby method name, beside it in `tests`
    /// (`test "a b"` is `test_a_b`, `def test_a__b` is itself).
    test_methods: Vec<String>,
    setup: Option<Expr>,
    inner_classes: Vec<crate::dialect::LibraryClass>,
    helpers: Vec<MethodDef>,
    constants: Vec<(Symbol, Expr)>,
    includes: Vec<ClassId>,
    teardowns: Vec<Expr>,
    target: Option<ClassId>,
    /// `Model.prepend(Hooks)` statements, see [`TestModule::prepends`].
    prepends: Vec<(ClassId, ClassId, Span)>,
    /// Modules declared in the body, by the name the source gives and the
    /// file-scope name they are hoisted under (see `hoisted_module_name`).
    hoisted_modules: Vec<(Symbol, ClassId)>,
    /// Concerns whose `included` block already ran on this class: Ruby
    /// includes a module once, so a second `include` runs nothing.
    applied: Vec<String>,
}

/// One statement of a test class body. Returns whether it is one the
/// class body models; the class's own unrecognized statements are
/// skipped, as they always were, and a Concern block's are refused.
fn class_body_statement(
    stmt: &Node<'_>,
    file: &str,
    acc: &mut ClassBody,
    name: &ClassId,
    depth: usize,
) -> IngestResult<bool> {
    if let Some(test) = ingest_test_declaration(&stmt, file)? {
        let method = match stmt.as_def_node() {
            Some(def) => constant_id_str(&def.name()).to_string(),
            None => test_method_name(&test.name),
        };
        if let Err(err) = add_test(acc, test, method, stmt.as_def_node().is_some(), file) {
            super::survey::continue_or_fail(err)?;
        }
        return Ok(true);
    }
    if let Some(body) = ingest_teardown_block(&stmt, file)? {
        acc.teardowns.push(body);
        return Ok(true);
    }
    if let Some(body) = ingest_setup_hoisting(&stmt, file, Some(&mut acc.inner_classes))? {
        // Multiple setup hooks compose in source order — append
        // by wrapping in a Seq. Rare in practice; first wins
        // when stored as Option, so accumulate.
        acc.setup = Some(match acc.setup.take() {
            None => body,
            Some(prev) => {
                let prev_stmts = match &*prev.node {
                    ExprNode::Seq { exprs } => exprs.clone(),
                    _ => vec![prev],
                };
                let body_stmts = match &*body.node {
                    ExprNode::Seq { exprs } => exprs.clone(),
                    _ => vec![body],
                };
                let mut all = prev_stmts;
                all.extend(body_stmts);
                Expr::new(Span::synthetic(), ExprNode::Seq { exprs: all })
            }
        });
        return Ok(true);
    }
    // Inline class declaration inside the test class —
    // `class Validatable; include ActiveRecord::Validations;
    // ...; end`. Captured per-test-module so the emit can
    // hoist them to file scope above the lowered test class.
    if let Some(inner) = stmt.as_class_node() {
        let lc = library_class_from_node(&inner, file)?;
        // Not a second definition beside a setup's hoisted one: Ruby runs the body before setup, so setup's wins.
        if acc.inner_classes.iter().any(|c| c.name == lc.name) {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("class `{}` is defined twice in the test class", lc.name.0),
            });
        }
        acc.inner_classes.push(lc);
        return Ok(true);
    }
    // A module declared in the test class body, for a `prepend` below it
    // (`module BidHooks … end` then `Bid.prepend(BidHooks)`). Hoisted to
    // file scope beside the inner classes.
    if depth == 0
        && let Some(module) = stmt.as_module_node()
    {
        let mut lc = super::library_class::library_class_from_module_node_with_scope(&module, &[], file)?;
        if acc.hoisted_modules.iter().any(|(written, _)| *written == lc.name.0) {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("module `{}` is defined twice in the test class", lc.name.0),
            });
        }
        let hoisted = unique_module_name(hoisted_module_name(name, &lc.name.0), &acc.inner_classes);
        acc.hoisted_modules.push((lc.name.0.clone(), hoisted.clone()));
        for method in lc.methods_mut() {
            method.enclosing_class = Some(hoisted.0.clone());
        }
        lc.name = hoisted;
        acc.inner_classes.push(lc);
        return Ok(true);
    }
    if depth == 0
        && let Some(taken) = test_body_prepend(stmt, file, acc, name)?
    {
        return Ok(taken);
    }
    // Non-test, non-setup `def` — instance helper method
    // (e.g. `setup_adapter_with_stub_row(id)`). Capture as
    // an ordinary method on the test class so test bodies
    // can `self.<helper>(...)` it. Definitions of `def
    // setup` and `def test_*` already short-circuited above.
    if let Some(def) = stmt.as_def_node() {
        let mut m = ingest_test_helper_method(&def, name, file)?;
        // `helper_kwargs` cannot flatten call sites of methods with `*rest` or
        // `**kwrest` alongside other parameters (e.g. `def inbox_params(card = @card, **extra)`
        // called as `inbox_params(to: @done.id)`), so keep their source Ruby keyword params.
        // A bare consuming `def foo(**details)` with no other parameters still flattens as
        // `kwsplat_lowering` expects.
        if m.params.len() > 1 && m.params.iter().any(|p| p.from_kwrest || p.rest) {
            for p in &mut m.params {
                if p.from_keyword {
                    p.from_keyword = false;
                    p.keyword = true;
                } else if p.from_kwrest {
                    p.from_kwrest = false;
                    p.keyword = true;
                    p.rest = true;
                    p.default = None;
                }
            }
        }
        acc.helpers.push(m);
        return Ok(true);
    }
    // `{ … }.each do |name, url| test "#{name} …" do … end end`: the
    // tests a class-body loop declares, one per element. A loop it
    // cannot unroll is reported, not skipped with its tests.
    match ingest_test_loop(stmt, file) {
        Ok(None) => {}
        Ok(Some(tests)) => {
            // All of the loop's tests or none of them.
            let before = acc.tests.len();
            for test in tests {
                let method = test_method_name(&test.name);
                if let Err(err) = add_test(acc, test, method, false, file) {
                    acc.tests.truncate(before);
                    acc.test_methods.truncate(before);
                    super::survey::continue_or_fail(err)?;
                    break;
                }
            }
            return Ok(true);
        }
        Err(err) => {
            super::survey::continue_or_fail(err)?;
            return Ok(true);
        }
    }
    // A `test` call `ingest_test_declaration` did not read: its name is
    // not a string literal (`test "#{KIND} works"`).
    if declares_test(stmt) {
        super::survey::continue_or_fail(IngestError::Unsupported {
            file: file.into(),
            message: "a test whose name is not a string literal is not emitted".into(),
        })?;
        return Ok(true);
    }
    // `include ModName` at class-body scope. Captured for
    // the spinel emit to replay verbatim so bare-name refs
    // (`Router`, `FormBuilder`) resolve under CRuby. TS emit
    // ignores these — its framework-namespace import-stripper
    // handles the same refs by a different mechanism.
    if let Some(call) = stmt.as_call_node() {
        // `tests RoomMessagesChannel` — ActionCable's channel
        // and connection test cases (and ActionController::
        // TestCase) name their subject with this macro when
        // the class name does not: `RoomMessagesViaStock-
        // TurboChannelTest` tests `Turbo::StreamsChannel`. It
        // overrides the `FooTest` → `Foo` convention above.
        if call.receiver().is_none() && constant_id_str(&call.name()) == "tests" {
            if let Some(args) = call.arguments() {
                if let Some(arg) = args.arguments().iter().next() {
                    if let Some(path) = constant_path_of(&arg) {
                        acc.target = Some(ClassId(Symbol::from(path.join("::"))));
                    }
                }
            }
            return Ok(true);
        }
        if call.receiver().is_none()
            && matches!(
                constant_id_str(&call.name()).as_ref(),
                "attr_reader" | "attr_writer" | "attr_accessor"
            )
            && call.block().is_none()
        {
            let macro_name = constant_id_str(&call.name());
            let want_reader = matches!(macro_name.as_ref(), "attr_reader" | "attr_accessor");
            let want_writer = matches!(macro_name.as_ref(), "attr_writer" | "attr_accessor");
            if let Some(args) = call.arguments() {
                for arg in args.arguments().iter() {
                    let attr = super::util::symbol_value(&arg)
                        .or_else(|| super::util::string_value(&arg))
                        .map(Symbol::from);
                    let Some(attr) = attr else { continue };
                    let span = Span::synthetic();
                    if want_reader {
                        acc.helpers.push(MethodDef {
                            visibility: crate::dialect::MethodVisibility::Public,
                            unsupported_formals: None,
                            has_anonymous_block: false,
                            name_span: span,
                            name: attr.clone(),
                            receiver: MethodReceiver::Instance,
                            params: Vec::new(),
                            body: Expr::new(span, ExprNode::Ivar { name: attr.clone() }),
                            signature: None,
                            effects: EffectSet::default(),
                            enclosing_class: Some(name.0.clone()),
                            kind: AccessorKind::Method,
                            is_async: false,
                            mutates_self: false,
                            block_param: None,
                        });
                    }
                    if want_writer {
                        let val = Symbol::from("value");
                        acc.helpers.push(MethodDef {
                            visibility: crate::dialect::MethodVisibility::Public,
                            unsupported_formals: None,
                            has_anonymous_block: false,
                            name_span: span,
                            name: Symbol::from(format!("{}=", attr.as_str())),
                            receiver: MethodReceiver::Instance,
                            params: vec![crate::dialect::Param::positional(val.clone())],
                            body: Expr::new(
                                span,
                                ExprNode::Assign {
                                    target: LValue::Ivar { name: attr.clone() },
                                    value: Expr::new(
                                        span,
                                        ExprNode::Var { id: crate::ident::VarId(0), name: val },
                                    ),
                                },
                            ),
                            signature: None,
                            effects: EffectSet::default(),
                            enclosing_class: Some(name.0.clone()),
                            kind: AccessorKind::Method,
                            is_async: false,
                            mutates_self: true,
                            block_param: None,
                        });
                    }
                }
            }
            return Ok(true);
        }
        if call.receiver().is_none()
            && constant_id_str(&call.name()) == "include"
        {
            if let Some(args) = call.arguments() {
                for arg in args.arguments().iter() {
                    if let Some(path) = constant_path_of(&arg) {
                        let included = path.join("::");
                        acc.includes.push(ClassId(Symbol::from(included.as_str())));
                        if let Some(concern) = test_concern(&included) {
                            apply_test_concern(&concern, acc, name, depth)?;
                        }
                    }
                }
            }
            return Ok(true);
        }
    }
    // `self.use_transactional_tests = false` — Rails' per-class
    // opt-out of the fixture transaction. Kept as a class method
    // so the autorun shim can ask the class. Anything else in
    // the class body is still skipped.
    if let Some(method) = transactional_tests_method(&stmt) {
        acc.helpers.push(method);
        return Ok(true);
    }
    // Class-level constant assignment — `TABLE = [...]`,
    // `Article = Struct.new(...)`. Captured here so the test
    // emit can hoist them to file scope as `const NAME =
    // <value>`, which matches Ruby's lexical constant
    // resolution for bare references inside test methods.
    // A block-bodied `X = Struct.new(…) do def … end end` or
    // `X = Data.define(…) do def … end end` lifts into `inner_classes` under
    // a unique hoisted top-level name and binds `X = <Hoisted>` inside the
    // test class so both bare `X` and `TestClass::X` resolve without colliding
    // with app models.
    if let Some(cw) = stmt.as_constant_write_node()
        && let Ok(raw_name) = std::str::from_utf8(cw.name().as_slice())
    {
        let const_name = Symbol::from(raw_name);
        let hoisted = unique_module_name(hoisted_module_name(name, &const_name), &acc.inner_classes);
        if let Some(classes) = super::library_class::test_value_class_of(stmt, &hoisted, file) {
            acc.inner_classes.extend(classes);
            acc.constants.push((
                const_name,
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Const { path: vec![hoisted.0] },
                ),
            ));
            return Ok(true);
        }
    }
    if let Some(cw) = stmt.as_constant_write_node() {
        let const_name = std::str::from_utf8(cw.name().as_slice())
            .ok()
            .map(Symbol::from);
        if let Some(const_name) = const_name {
            let value = ingest_expr(&cw.value(), file)?;
            acc.constants.push((const_name, value));
        }
        return Ok(true);
    }
    // Tests declared inside a statement it does not model (`if ENV[…]`,
    // `define_method("test_#{x}")`): reported, never skipped with it.
    if contains_test(stmt) {
        super::survey::continue_or_fail(IngestError::Unsupported {
            file: file.into(),
            message: "tests declared inside this class-body statement are not emitted".into(),
        })?;
        return Ok(true);
    }

    Ok(false)
}

/// A test helper `ActiveSupport::Concern` (`test/test_helpers/`, or a
/// module-only file in a test folder) whose `included do` block a test
/// class runs when it includes the module.
#[derive(Clone, Debug)]
pub struct TestConcern {
    pub name: String,
    pub file: String,
    pub source: Vec<u8>,
}

/// The app's test helper Concerns, and the names `test/test_helper.rb`
/// includes into `ActiveSupport::TestCase` (every test case's).
#[derive(Clone, Debug, Default)]
pub struct TestConcerns {
    pub concerns: Vec<TestConcern>,
    pub case_wide: Vec<String>,
    /// App test bases left out for a base with no harness (one
    /// `test/test_helper.rb` defines on `ActionMailer::TestCase`): a
    /// class on one has its body skipped as on a framework one.
    pub unharnessed: Vec<String>,
    /// Test classes kept so far: a base resolved to one has a harness,
    /// and shadows a left-out class of that name further out.
    pub harnessed: Vec<String>,
}

thread_local! {
    static TEST_CONCERNS: std::cell::RefCell<TestConcerns> = std::cell::RefCell::new(TestConcerns::default());
}

/// Ingest test files with `concerns` known: an `include` of one runs its
/// `included` block's statements on the including class.
pub fn with_test_concerns<R>(concerns: TestConcerns, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<TestConcerns>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take().unwrap_or_default();
            TEST_CONCERNS.with(|c| *c.borrow_mut() = prev);
        }
    }
    let _restore = Restore(Some(TEST_CONCERNS.with(|c| c.replace(concerns))));
    f()
}

fn test_concern(name: &str) -> Option<TestConcern> {
    let name = name.trim_start_matches("::");
    TEST_CONCERNS.with(|c| c.borrow().concerns.iter().find(|tc| tc.name == name).cloned())
}

fn test_case_wide_concerns() -> Vec<TestConcern> {
    TEST_CONCERNS.with(|c| {
        let c = c.borrow();
        c.case_wide.iter().filter_map(|n| c.concerns.iter().find(|tc| &tc.name == n).cloned()).collect()
    })
}

/// Framework test-case bases the emitted test harness does not define
/// (`runtime/spinel/test/test_helper.rb` has `ActiveSupport::TestCase`'s,
/// the integration, controller, view and cable ones).
pub(crate) const UNHARNESSED_TEST_BASES: [&str; 3] = [
    "ActionMailer::TestCase",
    "ActionMailbox::TestCase",
    "ActionDispatch::SystemTestCase",
];

/// The base test class `name` (on `parent` as written, inside the modules
/// `scope`) is left out for, or `name` itself when it is in `left_out`
/// already (a reopen): a framework base in [`UNHARNESSED_TEST_BASES`], or
/// a class in `left_out`. A parent written relative to the enclosing
/// modules (`Base` inside `module Mailers`) is looked up innermost module
/// first, as Ruby does: the first candidate in `left_out`
/// or in `kept` (test classes with a harness) decides, so a kept inner
/// class shadows a left-out outer one.
fn unharnessed_class(
    scope: &[String],
    name: &str,
    parent: Option<&str>,
    left_out: &[String],
    kept: &[String],
) -> Option<String> {
    let is_left_out = |class: &str| left_out.iter().any(|u| u == class);
    if is_left_out(name) {
        return Some(name.to_string());
    }
    let parent = parent?;
    if let Some(rooted) = parent.strip_prefix("::") {
        return (UNHARNESSED_TEST_BASES.contains(&rooted) || is_left_out(rooted)).then(|| rooted.to_string());
    }
    for depth in (0..=scope.len()).rev() {
        let candidate = scope[..depth].iter().map(String::as_str).chain([parent]).collect::<Vec<_>>().join("::");
        if is_left_out(&candidate) {
            return Some(candidate);
        }
        if kept.contains(&candidate) {
            return None;
        }
    }
    UNHARNESSED_TEST_BASES.contains(&parent).then(|| parent.to_string())
}

/// A framework test case: one `ActiveSupport::TestCase` is, or derives
/// from, so a Concern included into it reaches the class.
fn is_framework_test_base(parent: &str) -> bool {
    matches!(
        parent.trim_start_matches("::"),
        "ActiveSupport::TestCase"
            | "ActionDispatch::IntegrationTest"
            | "ActionController::TestCase"
            | "ActionMailer::TestCase"
            | "ActionView::TestCase"
            | "ActiveJob::TestCase"
            | "ActionCable::Channel::TestCase"
            | "ActionCable::Connection::TestCase"
            | "ActionDispatch::SystemTestCase"
    )
}

/// Every module in `source` that is a Concern with an `included do`
/// block, by its full name (`Widgets::ReadHelper`).
pub fn concern_modules(source: &[u8], file: &str) -> Vec<String> {
    let result = super::prism::parse(source, file);
    let mut out = Vec::new();
    fn walk(node: &Node<'_>, scope: &[String], out: &mut Vec<String>) {
        let Some(stmts) = node.as_statements_node() else { return };
        for stmt in stmts.body().iter() {
            let Some(m) = stmt.as_module_node() else { continue };
            let Some(path) = module_name_path(&m) else { continue };
            let mut full = scope.to_vec();
            full.extend(path);
            if included_block_body(&m).is_some() {
                out.push(full.join("::"));
            }
            if let Some(body) = m.body() {
                walk(&body, &full, out);
            }
        }
    }
    if let Some(program) = result.node().as_program_node() {
        walk(&program.statements().as_node(), &[], &mut out);
    }
    out
}

/// The body of a Concern module's `included do … end`: the module must
/// `extend ActiveSupport::Concern`, which is what gives `included` a
/// block to run on the includer.
fn included_block_body<'pr>(m: &ruby_prism::ModuleNode<'pr>) -> Option<Option<Node<'pr>>> {
    let body = m.body()?;
    let stmts = flatten_statements(body);
    let concern = stmts.iter().any(|stmt| {
        stmt.as_call_node().is_some_and(|call| {
            call.receiver().is_none()
                && constant_id_str(&call.name()) == "extend"
                && call.arguments().is_some_and(|args| {
                    args.arguments().iter().any(|a| {
                        constant_path_of(&a).is_some_and(|p| p.join("::").trim_start_matches("::") == "ActiveSupport::Concern")
                    })
                })
        })
    });
    if !concern {
        return None;
    }
    stmts.iter().find_map(|stmt| {
        let call = stmt.as_call_node()?;
        if !super::util::on_self(&call) || constant_id_str(&call.name()) != "included" || call.arguments().is_some() {
            return None;
        }
        let block = call.block()?.as_block_node()?;
        Some(block.body())
    })
}

/// `Concern#append_features`: the `included` block runs on the
/// includer where the `include` stands. Its statements go through the
/// same class-body reading as the class's own, and one the class body
/// does not model is refused by name rather than dropped, since the
/// registration it made would otherwise never run.
fn apply_test_concern(concern: &TestConcern, acc: &mut ClassBody, name: &ClassId, depth: usize) -> IngestResult<()> {
    if acc.applied.iter().any(|n| n == &concern.name) {
        return Ok(());
    }
    acc.applied.push(concern.name.clone());
    let refuse = |message: String| IngestError::Unsupported { file: concern.file.clone(), message };
    if depth > 8 {
        return Err(refuse(format!("test helper `{}`: included blocks nest too deeply", concern.name)));
    }
    let result = super::prism::parse(&concern.source, &concern.file);
    let path: Vec<&str> = concern.name.split("::").collect();
    fn find<'pr>(node: &Node<'pr>, path: &[&str]) -> Option<ruby_prism::ModuleNode<'pr>> {
        let stmts = node.as_statements_node()?;
        for stmt in stmts.body().iter() {
            let Some(m) = stmt.as_module_node() else { continue };
            let Some(own) = module_name_path(&m) else { continue };
            if path.len() < own.len() || path[..own.len()].iter().zip(&own).any(|(a, b)| a != b) {
                continue;
            }
            if path.len() == own.len() {
                return Some(m);
            }
            if let Some(found) = m.body().and_then(|body| find(&body, &path[own.len()..])) {
                return Some(found);
            }
        }
        None
    }
    let program = result.node();
    let Some(module) = program.as_program_node().and_then(|p| find(&p.statements().as_node(), &path)) else {
        return Ok(());
    };
    let Some(body) = included_block_body(&module) else { return Ok(()) };
    for stmt in body.map(flatten_statements).unwrap_or_default() {
        if !class_body_statement(&stmt, &concern.file, acc, name, depth + 1)? {
            let line = String::from_utf8_lossy(stmt.location().as_slice()).lines().next().unwrap_or("").to_string();
            return Err(refuse(format!(
                "test helper `{}`'s included block: `{line}` is not modeled on a test class",
                concern.name
            )));
        }
    }
    Ok(())
}

/// `setup :a, :b` / `teardown :a`: callbacks naming the test's own
/// methods, run in the order named. Options (`prepend: true`, `if:`)
/// are refused by name.
fn named_callbacks(call: &ruby_prism::CallNode<'_>, kind: &str, file: &str) -> IngestResult<Expr> {
    let mut exprs = Vec::new();
    for arg in call.arguments().into_iter().flat_map(|a| a.arguments().iter()) {
        let Some(sym) = arg.as_symbol_node() else {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("test {kind} not modeled: only method names (`{kind} :name`) are, not options"),
            });
        };
        let method = Symbol::from(String::from_utf8_lossy(sym.unescaped()).as_ref());
        exprs.push(Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: None, method, args: vec![], block: None, parenthesized: false },
        ));
    }
    Ok(Expr::new(Span::synthetic(), ExprNode::Seq { exprs }))
}

fn ingest_setup_declaration(
    stmt: &Node<'_>,
    file: &str,
) -> IngestResult<Option<Expr>> {
    ingest_setup_hoisting(stmt, file, None)
}

/// A class whose body only declares (`include`, `extend`, `attr_*`, `def`): one `setup do` may define, since running
/// it again reopens the same class to the same effect. Ruby puts it in the test class's lexical scope, as the class
/// body's own inline classes are.
fn static_class_body(class: &ruby_prism::ClassNode<'_>) -> bool {
    let Some(body) = class.body() else { return true };
    flatten_statements(body).iter().all(|stmt| {
        stmt.as_def_node().is_some()
            || stmt.as_call_node().is_some_and(|call| {
                call.receiver().is_none()
                    && call.block().is_none()
                    && matches!(constant_id_str(&call.name()).as_ref(), "include" | "extend" | "attr_reader" | "attr_writer" | "attr_accessor")
            })
    })
}

fn ingest_setup_hoisting(
    stmt: &Node<'_>,
    file: &str,
    mut hoisted: Option<&mut Vec<LibraryClass>>,
) -> IngestResult<Option<Expr>> {
    // `setup do ... end` form.
    if let Some(call) = stmt.as_call_node() {
        if call.receiver().is_some() {
            return Ok(None);
        }
        if constant_id_str(&call.name()) != "setup" {
            return Ok(None);
        }
        if let Some(block_ref) = call.block() {
            if let Some(block) = block_ref.as_block_node() {
                let body = match block.body() {
                    Some(body_node) => match hoisted.as_deref_mut() {
                        // maybe's `setup do class MockProcessor; include PlaidAccount::TypeMappable; end … end`.
                        Some(sink) => {
                            let mut exprs = Vec::new();
                            for inner in flatten_statements(body_node) {
                                match inner.as_class_node() {
                                    // Not a second definition of a class one already holds: run in order, the two
                                    // would redefine its methods between them.
                                    Some(class) if static_class_body(&class) && {
                                        let lc = library_class_from_node(&class, file)?;
                                        let fresh = !sink.iter().any(|c| c.name == lc.name);
                                        if fresh {
                                            sink.push(lc);
                                        }
                                        fresh
                                    } => {}
                                    _ => exprs.push(ingest_expr(&inner, file)?),
                                }
                            }
                            Expr::new(Span::synthetic(), ExprNode::Seq { exprs })
                        }
                        None => ingest_expr(&body_node, file)?,
                    },
                    None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
                };
                return Ok(Some(body));
            }
        }
        if call.block().is_none() && call.arguments().is_some() {
            return named_callbacks(&call, "setup", file).map(Some);
        }
        return Ok(None);
    }
    // `def setup; ...; end` form.
    if let Some(def) = stmt.as_def_node() {
        let name_bytes = def.name().as_slice();
        if std::str::from_utf8(name_bytes).ok() != Some("setup") {
            return Ok(None);
        }
        super::forwarding::reject_entrypoint(&def, file, "test setup hook")?;
        let body = match def.body() {
            Some(body_node) => ingest_expr(&body_node, file)?,
            None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
        };
        return Ok(Some(body));
    }
    Ok(None)
}

/// `teardown do … end`: the block's body. Any other `teardown` call
/// (`teardown :close_files`, a block argument, `self.teardown do`) is
/// refused by name: it would otherwise fall to the unrecognized-statement
/// drop below and its cleanup would silently never run.
fn ingest_teardown_block(stmt: &Node<'_>, file: &str) -> IngestResult<Option<Expr>> {
    let Some(call) = stmt.as_call_node() else { return Ok(None) };
    if constant_id_str(&call.name()) != "teardown" {
        return Ok(None);
    }
    // Receiverless `teardown do` is the ActiveSupport form. `self.teardown
    // do` is the same callback in some suites; refuse it rather than drop.
    if let Some(recv) = call.receiver() {
        let is_self = recv.as_self_node().is_some();
        if is_self {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: "test teardown not modeled: only receiverless `teardown do … end` runs after each test".into(),
            });
        }
        return Ok(None);
    }
    if call.block().is_none() && call.arguments().is_some() {
        return named_callbacks(&call, "teardown", file).map(Some);
    }
    let block = call.block().and_then(|b| b.as_block_node());
    match block {
        Some(block) if call.arguments().is_none() => Ok(Some(match block.body() {
            // Not the block body as written: composed into `def teardown`, a `next` would leave the method, skipping the other callbacks.
            Some(body_node) => super::controller::restructure_next_in_block(&ingest_expr(&body_node, file)?).ok_or_else(|| {
                IngestError::Unsupported {
                    file: file.into(),
                    message: "test teardown not modeled: a `next` the teardown block cannot end at as an if/unless".into(),
                }
            })?,
            None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
        })),
        _ => Err(IngestError::Unsupported {
            file: file.into(),
            message: "test teardown not modeled: only `teardown do … end` runs after each test".into(),
        }),
    }
}

/// Recognize a single test declaration. Two shapes are supported:
///
///   `test "name" do ... end`  — Rails AS::TestCase DSL. Test name is the
///                                string argument verbatim.
///   `def test_*; ...; end`    — vanilla Minitest. Test name is the
///                                method name with the `test_` prefix
///                                stripped and underscores replaced with
///                                spaces (mirrors how Minitest reports
///                                them; keeps the two shapes
///                                indistinguishable downstream).
///
/// Returns `None` for any other statement shape (intentional — we
/// silently drop unrecognized body items rather than error; they'll
/// surface when the test tries to reference something that isn't
/// emitted).
fn ingest_test_declaration(
    stmt: &Node<'_>,
    file: &str,
) -> IngestResult<Option<Test>> {
    // `def test_*; ...; end` form (vanilla Minitest). `def self.test_order`
    // is a class method, not a test.
    if let Some(def) = stmt.as_def_node().filter(|d| d.receiver().is_none()) {
        let name_bytes = def.name().as_slice();
        let Some(method_name) = std::str::from_utf8(name_bytes).ok() else {
            return Ok(None);
        };
        let Some(stem) = method_name.strip_prefix("test_") else {
            return Ok(None);
        };
        super::forwarding::reject_entrypoint(&def, file, "test entrypoint")?;
        let name = stem.replace('_', " ");
        let body = match def.body() {
            Some(body_node) => ingest_expr(&body_node, file)?,
            None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
        };
        return Ok(Some(Test { name, body }));
    }

    let Some(call) = stmt.as_call_node() else {
        return Ok(None);
    };
    // Must be a bare-name `test(...)` call.
    if call.receiver().is_some() {
        return Ok(None);
    }
    let method = constant_id_str(&call.name()).to_string();
    if method != "test" {
        return Ok(None);
    }

    // First positional argument: the test's name as a string literal.
    let Some(args) = call.arguments() else {
        return Ok(None);
    };
    let args_iter = args.arguments();
    let Some(first_arg) = args_iter.iter().next() else {
        return Ok(None);
    };
    let Some(string_node) = first_arg.as_string_node() else {
        return Ok(None);
    };
    let name = String::from_utf8_lossy(string_node.unescaped()).into_owned();

    // The block body — Prism exposes it via `call.block()` when present.
    let body = match call.block() {
        Some(block_ref) => match block_ref.as_block_node() {
            Some(block) => match block.body() {
                Some(body_node) => ingest_expr(&body_node, file)?,
                None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
            },
            None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
        },
        None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
    };

    Ok(Some(Test { name, body }))
}

/// Whether `stmt` declares a test: `test "name" do` or `def test_name`.
fn declares_test(stmt: &Node<'_>) -> bool {
    if let Some(def) = stmt.as_def_node() {
        return constant_id_str(&def.name()).starts_with("test_");
    }
    stmt.as_call_node()
        .is_some_and(|c| c.receiver().is_none() && constant_id_str(&c.name()) == "test")
}

/// Whether `node` declares a test anywhere inside it, as Ruby would run
/// it with the class body: a `test` call, a `def test_*`, or a
/// `define_method` whose name starts `test_`. A nested class or module
/// body is its own.
fn contains_test(node: &Node<'_>) -> bool {
    struct Find(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Find {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let name = constant_id_str(&node.name());
            let test_name = || {
                node.arguments().and_then(|a| a.arguments().iter().next()).is_some_and(|arg| {
                    // A name it cannot read (`define_method(name)`,
                    // `"#{prefix}_x"`) may be a test's, so it counts.
                    let whole = |t: &[u8]| t.starts_with(b"test_");
                    // An interpolation's leading text may stop short of `test_`.
                    let lead = |t: &[u8]| whole(t) || b"test_".starts_with(t);
                    let parts = if let Some(s) = arg.as_symbol_node() {
                        return whole(s.unescaped());
                    } else if let Some(s) = arg.as_string_node() {
                        return whole(s.unescaped());
                    } else if let Some(s) = arg.as_interpolated_string_node() {
                        s.parts()
                    } else if let Some(s) = arg.as_interpolated_symbol_node() {
                        s.parts()
                    } else {
                        return true;
                    };
                    parts.iter().next().and_then(|p| p.as_string_node()).is_none_or(|s| lead(s.unescaped()))
                })
            };
            // Rails' `test` takes a name and a block (a blockless one
            // flunks); `Kernel#test(?e, path)` takes two or more and none.
            let declares = node.block().is_some() || node.arguments().is_some_and(|a| a.arguments().iter().count() == 1);
            if node.receiver().is_none()
                && ((name == "test" && declares) || (name == "define_method" && test_name()))
            {
                self.0 = true;
            }
            ruby_prism::visit_call_node(self, node);
        }
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            if node.receiver().is_none() && constant_id_str(&node.name()).starts_with("test_") {
                self.0 = true;
            }
        }
        // `class << self; def test_order` is the class's own method,
        // as a nested class or module body is its own.
        fn visit_singleton_class_node(&mut self, _: &ruby_prism::SingletonClassNode<'pr>) {}
        fn visit_class_node(&mut self, _: &ruby_prism::ClassNode<'pr>) {}
        fn visit_module_node(&mut self, _: &ruby_prism::ModuleNode<'pr>) {}
    }
    let mut find = Find(false);
    ruby_prism::Visit::visit(&mut find, node);
    find.0
}

/// The tests a class-body loop declares, one per element:
///
/// ```ruby
/// { "short" => "Hi", "long" => "Hello" }.each do |label, title|
///   test "a #{label} title is kept" do
///     assert_equal title, Article.new(title: title).title
///   end
/// end
/// ```
///
/// Minitest runs the loop when the class body does, so each `test`
/// call defines one method per element, named by its interpolated
/// string. Over a literal Array (or Array of Arrays, destructured) or
/// a literal Hash of plain literals, the names are known now: one test
/// per element, its body the block's with each loop parameter it reads
/// bound to the element's literal first, the value its closure saw.
///
/// `Ok(None)` for a statement that is no loop declaring tests. A loop
/// that declares them in any other shape is an error naming the file,
/// never a silent drop of its tests.
fn ingest_test_loop(stmt: &Node<'_>, file: &str) -> IngestResult<Option<Vec<Test>>> {
    let Some(call) = stmt.as_call_node() else { return Ok(None) };
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else { return Ok(None) };
    let statements = block.body().map(flatten_statements).unwrap_or_default();
    if !block.body().is_some_and(|b| contains_test(&b)) {
        return Ok(None);
    }
    let method = constant_id_str(&call.name()).to_string();
    let refuse = |why: &str| IngestError::Unsupported {
        file: file.into(),
        message: format!(
            "tests declared inside a class-body `{method}` block are not emitted: {why}; \
             only `each` over a literal Array or Hash of plain literals is unrolled"
        ),
    };
    let rows = literal_each(&call, &block).map_err(refuse)?;
    let mut tests = Vec::new();
    for row in &rows {
        for s in &statements {
            let Some(test) = s.as_call_node().filter(|c| declares_test(s) && c.arguments().is_some()) else {
                return Err(refuse("its block holds more than `test` declarations"));
            };
            // Only the name: Ruby would evaluate any further argument.
            let args: Vec<Node<'_>> = test.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let [name_node] = args.as_slice() else {
                return Err(refuse("a test takes other than one name argument"));
            };
            let name = test_name(name_node, row).ok_or_else(|| refuse("a test name is not a string the loop's parameters complete"))?;
            // A blockless `test` is Rails' `flunk`; a forwarded block
            // (`&body`) is not one this reads.
            let Some(body) = test.block().and_then(|b| b.as_block_node()) else {
                return Err(refuse("a test has no literal block"));
            };
            if body.parameters().is_some() {
                return Err(refuse("a test block takes parameters"));
            }
            let mut exprs = Vec::new();
            if let Some(body) = &body.body() {
                exprs = loop_bindings(body, row, file)?
                    .ok_or_else(|| refuse("a test body writes a loop parameter or reaches another outer local"))?;
                exprs.push(ingest_expr(body, file)?);
            }
            // Rails refuses a second test of one method name at load.
            if tests.iter().any(|t: &Test| test_method_name(&t.name) == test_method_name(&name)) {
                return Err(refuse(&format!("two elements name the same test `{name}`")));
            }
            tests.push(Test { name, body: Expr::new(Span::synthetic(), ExprNode::Seq { exprs }) });
        }
    }
    Ok(Some(tests))
}

/// One parameter of an unrolled loop, for one element: its name, the
/// literal it is bound to, and what `"#{name}"` reads.
pub(super) struct LoopParam<'pr> {
    name: String,
    value: Node<'pr>,
    text: String,
    /// A Hash's String key, which Ruby freezes.
    frozen: bool,
}

/// The parameters of an `each` over a literal Array or Hash of plain
/// literals, one row per element. `Err` says why the loop is not one.
/// Shared with the RSpec reader (`ingest::spec`).
pub(super) fn literal_each<'pr>(
    call: &ruby_prism::CallNode<'pr>,
    block: &ruby_prism::BlockNode<'pr>,
) -> Result<Vec<Vec<LoopParam<'pr>>>, &'static str> {
    let Some(recv) = call.receiver().filter(|_| constant_id_str(&call.name()) == "each" && call.arguments().is_none()) else {
        return Err("the loop is not `each` over a literal");
    };
    let params: Vec<String> = match block.parameters().map(|p| p.as_block_parameters_node()) {
        None => Vec::new(),
        Some(Some(p)) if p.locals().iter().next().is_none() => match p.parameters() {
            None => Vec::new(),
            Some(list)
                if list.optionals().iter().next().is_none()
                    && list.rest().is_none()
                    && list.posts().iter().next().is_none()
                    && list.keywords().iter().next().is_none()
                    && list.keyword_rest().is_none()
                    && list.block().is_none() =>
            {
                let names: Option<Vec<String>> = list
                    .requireds()
                    .iter()
                    .map(|r| Some(constant_id_str(&r.as_required_parameter_node()?.name()).to_string()))
                    .collect();
                names.ok_or("its block parameters are not plain names")?
            }
            Some(_) => return Err("its block parameters are not plain names"),
        },
        _ => return Err("its block parameters are not plain names"),
    };
    // Each element as the values its parameters read, in order.
    let rows: Option<Vec<Vec<Node<'_>>>> = if let Some(array) = recv.as_array_node() {
        array
            .elements()
            .iter()
            .map(|e| match params.len() {
                // Nothing reads the element, but Ruby still evaluates it.
                0 => literal_text(&e).map(|_| Vec::new()),
                1 => Some(vec![e]),
                n => e.as_array_node().map(|a| a.elements().iter().collect::<Vec<_>>()).filter(|v| v.len() == n),
            })
            .collect()
    } else if let Some(hash) = recv.as_hash_node() {
        let rows: Option<Vec<Vec<Node<'_>>>> = (params.len() == 2)
            .then(|| {
                hash.elements()
                    .iter()
                    .map(|e| e.as_assoc_node().map(|a| vec![a.key(), a.value()]))
                    .collect()
            })
            .flatten();
        // `{ "x" => 1, "x" => 2 }` iterates one entry, the last value.
        let kind = |n: &Node<'_>| {
            [n.as_string_node().is_some(), n.as_symbol_node().is_some(), n.as_integer_node().is_some()]
                .iter()
                .position(|is| *is)
        };
        let keys: Vec<(Option<usize>, Option<String>)> =
            rows.iter().flatten().map(|row| (kind(&row[0]), literal_text(&row[0]))).collect();
        if keys.iter().enumerate().any(|(i, k)| k.1.is_some() && keys[..i].contains(k)) {
            return Err("its Hash repeats a key");
        }
        rows
    } else {
        None
    };
    let rows = rows.ok_or("it does not iterate a literal its parameters destructure")?;
    let texts: Vec<Vec<String>> = rows
        .iter()
        .map(|row| row.iter().map(literal_text).collect::<Option<Vec<_>>>())
        .collect::<Option<_>>()
        .ok_or("an element is not a plain literal")?;
    Ok(rows
        .into_iter()
        .zip(texts)
        .map(|(row, texts)| {
            params
                .iter()
                .zip(row)
                .zip(texts)
                .enumerate()
                .map(|(i, ((name, value), text))| {
                    let frozen = i == 0 && recv.as_hash_node().is_some() && value.as_string_node().is_some();
                    LoopParam { name: name.clone(), value, text, frozen }
                })
                .collect()
        })
        .collect())
}

/// What a loop's block has to run ahead of `body` for one element: each
/// loop parameter `body` reads, bound to the element's literal. `None`
/// when `body` does more with the loop's scope than read its parameters.
pub(super) fn loop_bindings(body: &Node<'_>, row: &[LoopParam<'_>], file: &str) -> IngestResult<Option<Vec<Expr>>> {
    let names: Vec<&str> = row.iter().map(|p| p.name.as_str()).collect();
    if !super::define_method_loop::closure_reads_only(body, &names) {
        return Ok(None);
    }
    let reads = local_reads(body);
    let mut exprs = Vec::new();
    for param in row.iter().filter(|p| reads.contains(&p.name)) {
        let name = Symbol::from(param.name.as_str());
        let mut value = ingest_expr(&param.value, file)?;
        if param.frozen {
            value = Expr::new(
                value.span,
                ExprNode::Send { recv: Some(value), method: Symbol::from("freeze"), args: Vec::new(), block: None, parenthesized: false },
            );
        }
        exprs.push(Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name }, value }));
    }
    Ok(Some(exprs))
}

/// The parameter whose String one of `bodies` changes in place (`s << "x"`)
/// and another reads: Ruby hands both the element itself, while
/// `loop_bindings` gives each its own.
pub(super) fn shared_mutation<'r>(bodies: &[&Node<'_>], row: &'r [LoopParam<'_>]) -> Option<&'r str> {
    struct Mutates<'a>(&'a str, bool);
    impl<'pr> ruby_prism::Visit<'pr> for Mutates<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            self.1 |= super::expr::is_string_mutator(constant_id_str(&node.name()))
                && node
                    .receiver()
                    .and_then(|r| super::expr::without_grouping(r).as_local_variable_read_node())
                    .is_some_and(|r| constant_id_str(&r.name()) == self.0);
            ruby_prism::visit_call_node(self, node);
        }
    }
    row.iter()
        .filter(|p| p.value.as_string_node().is_some() && !p.frozen)
        .find(|p| {
            let mut mutates = Mutates(&p.name, false);
            bodies.iter().for_each(|b| ruby_prism::Visit::visit(&mut mutates, b));
            mutates.1 && bodies.iter().filter(|b| local_reads(b).contains(&p.name)).count() > 1
        })
        .map(|p| p.name.as_str())
}

/// The method Rails' `test "name"` defines: `test_#{name.gsub(/\s+/, "_")}`.
fn test_method_name(name: &str) -> String {
    let mut out = String::from("test_");
    let mut in_space = false;
    for c in name.chars() {
        // Ruby's `\s`.
        if matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r') {
            if !in_space {
                out.push('_');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

/// Add a test the class body declares as Ruby method `method`. A second
/// `def` of one method replaces the first, as Ruby does; a second `test`
/// of one is refused, as Rails raises at load. Two different methods the
/// emit would name alike (`"YouTube"` and `"youtube"` are both
/// `test_youtube` there) are refused too: one would replace the other.
fn add_test(acc: &mut ClassBody, test: Test, method: String, redefine: bool, file: &str) -> IngestResult<()> {
    if let Some(at) = acc.test_methods.iter().position(|m| *m == method) {
        if redefine {
            acc.tests[at] = test;
            return Ok(());
        }
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("`{method}` is declared twice, which Rails refuses at load"),
        });
    }
    let emitted = crate::lower::test_module_to_library::sanitize_test_name(&test.name);
    if let Some(other) = acc.tests.iter().find(|t| crate::lower::test_module_to_library::sanitize_test_name(&t.name) == emitted) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "the tests `{}` and `{}` would both be emitted as `test_{emitted}`, so one would replace the other",
                other.name, test.name
            ),
        });
    }
    acc.tests.push(test);
    acc.test_methods.push(method);
    Ok(())
}

/// What `"#{node}"` reads for a plain literal, or `None` for anything
/// else (a Float's text is Ruby's to decide, not its source's).
fn literal_text(node: &Node<'_>) -> Option<String> {
    if let Some(s) = node.as_string_node() {
        return Some(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    if let Some(s) = node.as_symbol_node() {
        return Some(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    if let Some(i) = node.as_integer_node() {
        let text = String::from_utf8_lossy(i.location().as_slice()).replace('_', "");
        // `010` (and `-010`) is octal in Ruby; only plain decimal text
        // reads as written.
        let digits = text.trim_start_matches(['-', '+']);
        if digits.len() > 1 && digits.starts_with('0') {
            return None;
        }
        return text.parse::<i64>().ok().map(|n| n.to_string());
    }
    if node.as_true_node().is_some() {
        return Some("true".into());
    }
    if node.as_false_node().is_some() {
        return Some("false".into());
    }
    node.as_nil_node().map(|_| String::new())
}

/// A loop test's name: a plain string, a parameter holding a String, or
/// a string interpolating only the loop's parameters, read with this
/// element's texts.
pub(super) fn test_name(node: &Node<'_>, row: &[LoopParam<'_>]) -> Option<String> {
    if let Some(s) = node.as_string_node() {
        return Some(String::from_utf8_lossy(s.unescaped()).into_owned());
    }
    if let Some(read) = node.as_local_variable_read_node().filter(|r| r.depth() == 0) {
        let param = row.iter().find(|p| p.name == constant_id_str(&read.name()))?;
        // `test kind` names the test by the String itself; Rails'
        // `name.gsub` raises for anything else.
        return param.value.as_string_node().map(|_| param.text.clone());
    }
    let mut out = String::new();
    for part in node.as_interpolated_string_node()?.parts().iter() {
        if let Some(s) = part.as_string_node() {
            out.push_str(&String::from_utf8_lossy(s.unescaped()));
            continue;
        }
        let stmts: Vec<Node<'_>> = part.as_embedded_statements_node()?.statements()?.body().iter().collect();
        let [only] = stmts.as_slice() else { return None };
        let read = only.as_local_variable_read_node().filter(|r| r.depth() == 0)?;
        out.push_str(&row.iter().find(|p| p.name == constant_id_str(&read.name()))?.text);
    }
    Some(out)
}

/// The names of the locals `node` reads, at any depth.
fn local_reads(node: &Node<'_>) -> Vec<String> {
    struct Reads(Vec<String>);
    impl<'pr> ruby_prism::Visit<'pr> for Reads {
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            self.0.push(constant_id_str(&node.name()).to_string());
        }
    }
    let mut reads = Reads(Vec::new());
    ruby_prism::Visit::visit(&mut reads, node);
    reads.0
}

#[cfg(test)]
mod tests {
    use super::*;

    // campfire's `test/channels/room_messages_channel_test.rb`: two
    // `< ActionCable::Channel::TestCase` classes in one file, the
    // second naming its subject with `tests Turbo::StreamsChannel`.
    // Before `ingest_test_files`, the second class was demoted to a
    // helper and then skipped for being a test — two tests in no
    // tally.
    const TWO_CLASSES: &str = r#"
require "test_helper"

class RoomMessagesChannelTest < ActionCable::Channel::TestCase
  tests RoomMessagesChannel

  setup do
    @room = rooms(:designers)
  end

  test "a member may subscribe" do
    assert true
  end

  test "an outsider may not" do
    assert true
  end
end

class RoomMessagesViaStockTurboChannelTest < ActionCable::Channel::TestCase
  tests Turbo::StreamsChannel

  test "the stock channel refuses a room message stream" do
    assert true
  end
end
"#;

    /// A hoisted module's constants are set before the test class exists:
    /// one set from the class's constants is refused, not emitted to raise
    /// NameError. Its own constants, and ones its methods read, are fine.
    #[test]
    fn a_hoisted_module_constant_set_from_the_test_class_is_refused() {
        let src = |copy: &str| format!(r#"
class HookTest < ActiveSupport::TestCase
  TOKEN = "hooked"

  module Hooks
    OWN = "own"
    COPY = {copy}

    def after_create
      self.title = TOKEN
    end
  end

  Bid.prepend(Hooks)

  test "x" do
    assert true
  end
end
"#);
        for refused in ["HookTest::TOKEN", "::HookTest::TOKEN", "TOKEN"] {
            let err = ingest_test_files(src(refused).as_bytes(), "hook_test.rb").expect_err(refused);
            assert!(format!("{err:?}").contains("constant `COPY` of module `Hooks`"), "{err:?}");
        }
        let tms = ingest_test_files(src("OWN").as_bytes(), "hook_test.rb").expect("own constant");
        assert_eq!(tms[0].prepends.len(), 1);
        // A class instance variable and a `self.prepended` hook also run
        // when the module is defined and prepended.
        for load_time in ["@copy = TOKEN", "def self.prepended(base)\n      TOKEN\n    end"] {
            let src = src("OWN").replace("    OWN = \"own\"", &format!("    OWN = \"own\"\n    {load_time}"));
            let err = ingest_test_files(src.as_bytes(), "hook_test.rb").expect_err(load_time);
            assert!(format!("{err:?}").contains("reads the test class's constants"), "{err:?}");
        }
    }

    fn paths_in(tm: &TestModule, class: &str) -> Vec<String> {
        let lc = tm.inner_classes.iter().find(|c| c.name.0.as_str() == class).expect(class);
        lc.methods()
            .map(|m| &m.body)
            .chain(lc.constants().map(|(_, v)| v))
            .flat_map(const_paths)
            .map(|p| p.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"))
            .collect()
    }

    /// Hoisted modules keep the class body's lexical reads: their own
    /// constants first, then the class's modules (in `include`, initializers
    /// and `defined?` too) and constants.
    #[test]
    fn hoisted_modules_read_as_the_class_body_did() {
        let src = r#"
class HookTest < ActiveSupport::TestCase
  TOKEN = "hooked"

  module Labels
    TOKEN = "label"
  end

  module Helpers
    def self.marker
      TOKEN
    end
  end

  module Hooks
    Labels = "inner"
    COPY = HookTest::Labels::TOKEN

    def after_create
      self.title = Labels
    end
  end

  include Helpers
  Bid.prepend(Hooks)

  test "x" do
    assert defined?(Hooks)
  end
end
"#;
        let tm = &ingest_test_files(src.as_bytes(), "hook_test.rb").expect("ingest")[0];
        assert!(tm.includes.iter().any(|i| i.0.as_str() == "HookTestHelpers"), "{:?}", tm.includes);
        assert_eq!(paths_in(tm, "HookTestHelpers"), ["HookTest::TOKEN"]);
        let hooks = paths_in(tm, "HookTestHooks");
        assert!(hooks.contains(&"Labels".to_string()) && hooks.contains(&"HookTestLabels::TOKEN".to_string()), "{hooks:?}");
        let body = format!("{:?}", tm.tests[0].body);
        assert!(body.contains("\"HookTestHooks\"") && !body.contains("Symbol(\"Hooks\")"), "{body}");
    }

    /// Which registrations stay test-local hooks, and which are left to the
    /// not-modelled report.
    #[test]
    fn prepend_and_callback_registrations_resolve_as_ruby_does() {
        let in_class = |body: &str| format!("class HookTest < ActiveSupport::TestCase\n  module Hooks\n  end\n{body}\n  test \"x\" do\n    assert true\n  end\nend\n");
        let prepends = |src: String| ingest_test_files(src.as_bytes(), "hook_test.rb").expect("ingest")[0].prepends.len();
        assert_eq!(prepends(in_class("  Bid.prepend(HookTest::Hooks)")), 1);
        assert_eq!(prepends(in_class("  Bid.prepend(::Hooks)")), 0);
        assert_eq!(prepends(in_class("  label = \"x\"\n  Bid.after_create { |r| r.title = label }")), 0);
        assert_eq!(prepends(in_class("  Bid.after_create { |r| t = \"x\"; r.title = [t].map { |s| s }.first }")), 1);
        let nested = |body: &str| format!("module Admin\n  class HookTest < ActiveSupport::TestCase\n    module Hooks\n    end\n{body}\n    test \"x\" do\n      assert true\n    end\n  end\nend\n");
        assert_eq!(prepends(nested("    Bid.after_create { title }")), 0);
        assert_eq!(prepends(nested("    ::Bid.after_create { title }")), 1);
        assert_eq!(prepends(nested("    ::Bid.prepend(Admin::HookTest::Hooks)")), 1);
        // `_1` goes in a local no name of the block already is.
        let src = in_class("  Bid.after_create { __record = \"t\"; _1.title = __record }");
        let tm = &ingest_test_files(src.as_bytes(), "hook_test.rb").expect("ingest")[0];
        let body = format!("{:?}", tm.inner_classes.iter().find(|c| c.name.0.as_str() == "HookTestBidAfterCreate").unwrap().method_at(0).body);
        assert!(body.contains("\"__record_1\""), "{body}");
    }

    #[test]
    fn every_test_class_in_a_file_is_its_own_module() {
        let tms = ingest_test_files(TWO_CLASSES.as_bytes(), "room_messages_channel_test.rb")
            .expect("ingest");
        let names: Vec<&str> = tms.iter().map(|tm| tm.name.0.as_str()).collect();
        assert_eq!(
            names,
            ["RoomMessagesChannelTest", "RoomMessagesViaStockTurboChannelTest"]
        );
        assert_eq!(tms[0].tests.len(), 2);
        assert_eq!(tms[1].tests.len(), 1);
        // Neither is the other's helper.
        assert!(tms.iter().all(|tm| tm.inner_classes.is_empty()));
        // The first module still carries its own setup.
        assert!(tms[0].setup.is_some());
        assert!(tms[1].setup.is_none());
    }

    #[test]
    fn tests_macro_names_the_subject() {
        let tms = ingest_test_files(TWO_CLASSES.as_bytes(), "room_messages_channel_test.rb")
            .expect("ingest");
        let targets: Vec<&str> = tms
            .iter()
            .map(|tm| tm.target.as_ref().map(|t| t.0.as_str()).unwrap_or(""))
            .collect();
        assert_eq!(targets, ["RoomMessagesChannel", "Turbo::StreamsChannel"]);
    }

    #[test]
    fn single_class_wrapper_still_answers_the_first() {
        let tm = ingest_test_file(TWO_CLASSES.as_bytes(), "room_messages_channel_test.rb")
            .expect("ingest")
            .expect("a test class");
        assert_eq!(tm.name.0.as_str(), "RoomMessagesChannelTest");
    }

    // A test class that a `module` wraps is the same class as
    // `class Models::PostTest`. Ingest used to read only the file's
    // top-level classes, so it lost this one and reported nothing.
    #[test]
    fn a_test_class_inside_a_module_keeps_its_namespace() {
        let src = r#"
module Models
  class Helper
  end

  class PostTest < ActiveSupport::TestCase
    class Inner
    end

    test "truth" do
      assert true
    end
  end
end
"#;
        let tms = ingest_test_files(src.as_bytes(), "post_test.rb").expect("ingest");
        let names: Vec<&str> = tms.iter().map(|tm| tm.name.0.as_str()).collect();
        assert_eq!(names, ["Models::PostTest"]);
        assert_eq!(tms[0].target.as_ref().map(|t| t.0.as_str()), Some("Post"));
        assert_eq!(tms[0].tests.len(), 1);
        let helpers: Vec<&str> =
            tms[0].inner_classes.iter().map(|lc| lc.name.0.as_str()).collect();
        assert_eq!(helpers, ["Inner", "Models::Helper"]);
    }

    // Ingest reads every `.rb` file in the test directories, so a
    // support class in a module reaches it too. It is not a test.
    #[test]
    fn a_support_class_inside_a_module_is_not_a_test() {
        let src = "module Support\n  class Thing\n    def x\n      1\n    end\n  end\nend\n";
        let tms = ingest_test_files(src.as_bytes(), "thing.rb").expect("ingest");
        assert!(tms.is_empty());
    }

    // When no class looks like a test, the first top-level class is
    // the test. A class inside a module does not take its place.
    #[test]
    fn the_fallback_test_class_is_a_top_level_class() {
        let src = r#"
module Fakes
  class Client
  end
end

class ProbeChecks < Minitest::Unit
  def test_x
    assert true
  end
end
"#;
        let tms = ingest_test_files(src.as_bytes(), "probe_checks.rb").expect("ingest");
        let names: Vec<&str> = tms.iter().map(|tm| tm.name.0.as_str()).collect();
        assert_eq!(names, ["ProbeChecks"]);
        let helpers: Vec<&str> =
            tms[0].inner_classes.iter().map(|lc| lc.name.0.as_str()).collect();
        assert_eq!(helpers, ["Fakes::Client"]);
    }

    fn loop_test_names(src: &str) -> IngestResult<Vec<String>> {
        let tms = ingest_test_files(src.as_bytes(), "loop_test.rb")?;
        Ok(tms[0].tests.iter().map(|t| t.name.clone()).collect())
    }

    // A test per element, as Minitest defines them when the class body
    // runs the loop. They used to be skipped with the loop.
    #[test]
    fn a_class_body_loop_declares_a_test_per_element() {
        let src = r##"
class LoopTest < ActiveSupport::TestCase
  { "short" => "Hi", "long" => "Hello" }.each do |label, title|
    test "a #{label} title" do
      assert_equal title, title.dup
    end
  end

  [[:one, 1], [:two, 2]].each do |name, n|
    test "#{name} is #{n}" do
      assert n
    end
  end

  %w[a b].each do |letter|
    test "letter #{letter}" do
    end
  end
end
"##;
        let names = loop_test_names(src).expect("ingest");
        assert_eq!(names, ["a short title", "a long title", "one is 1", "two is 2", "letter a", "letter b"]);
    }

    // Rails names `def test_a__b` itself and `test "a b"` `test_a_b`:
    // two tests, and a second `def` only redefines the first.
    #[test]
    fn test_methods_keep_their_ruby_names() {
        let src = "class NamesTest < ActiveSupport::TestCase\n  def test_a__b\n    assert false\n  end\n  def test_a__b\n  end\n  test \"a b c\" do\n  end\nend\n";
        assert_eq!(loop_test_names(src).expect("ingest"), ["a  b", "a b c"]);
    }

    // Neither is a test: Minitest's `self.test_order`, and `Kernel#test`.
    #[test]
    fn methods_named_like_tests_are_not_refused() {
        let src = "class OrderTest < ActiveSupport::TestCase\n  class << self\n    def test_order\n      :alphabetical\n    end\n  end\n  READY = test(?e, __FILE__)\n  [1].each { |n| test(?d, n.to_s) }\n  define_method(:t) { 1 }\n  def self.test_order\n    :alpha\n  end\n\n  test \"runs\" do\n  end\n  test \"order\" do\n  end\n  { 1 => \"one\", \"1\" => \"string one\" }.each do |k, v|\n    test v do\n    end\n  end\nend\n";
        assert_eq!(loop_test_names(src).expect("ingest"), ["runs", "order", "one", "string one"]);
    }

    // A loop it cannot unroll is an error naming the file, not a drop.
    #[test]
    fn a_loop_it_cannot_unroll_is_reported() {
        for (shape, why) in [
            ("KINDS.each do |kind|\n    test \"#{kind}\" do\n    end\n  end", "does not iterate a literal"),
            ("2.times do |n|\n    test \"#{n}\" do\n    end\n  end", "not `each` over a literal"),
            ("%w[a b].each do |kind|\n    test \"same\" do\n    end\n  end", "two elements name the same test"),
            ("%w[a b].each do |kind|\n    test \"#{kind.upcase}\" do\n    end\n  end", "not a string the loop's parameters complete"),
            ("test \"#{KIND} works\" do\n  end", "not a string literal"),
            ("[\"a b\", \"a  b\"].each do |kind|\n    test kind do\n    end\n  end", "two elements name the same test"),
            ("[010].each do |n|\n    test \"n#{n}\" do\n    end\n  end", "not a plain literal"),
            ("test \"one\" do\n  end\n  %w[one].each do |n|\n    test n do\n    end\n  end", "declared twice"),
            ("[prepare].each do\n    test \"ready\" do\n    end\n  end", "does not iterate a literal"),
            ("%w[a].each do |n|\n    test(n, &BODY)\n    test \"#{n} 2\" do\n    end\n  end", "no literal block"),
            ("%w[a].each do |n|\n    test \"#{n} pending\"\n    test \"#{n}\" do\n    end\n  end", "no literal block"),
            ("%w[a b].each do |n|\n    test \"#{n} pending\"\n  end", "no literal block"),
            ("{ \"x\" => 1, \"x\" => 2 }.each do |k, v|\n    test \"#{k} #{v}\" do\n    end\n  end", "repeats a key"),
            ("[:test_generated].each do |m|\n    define_method(m) do\n    end\n  end", "holds more than `test` declarations"),
            ("%w[YouTube youtube].each do |n|\n    test n do\n    end\n  end", "would both be emitted as `test_youtube`"),
            ("[1].each do |n|\n    test \"#{n}\", (raise \"bad\") do\n    end\n  end", "other than one name argument"),
            // One Ruby method; then two Ruby methods the emit names alike.
            ("def test_a__b\n  end\n  test \"a__b\" do\n  end", "`test_a__b` is declared twice"),
            ("def test_a__b\n  end\n  test \"a b\" do\n  end", "would both be emitted as `test_a_b`"),
            ("%w[one].each do |n|\n    test n do\n    end\n  end\n  test \"one\" do\n  end", "declared twice"),
            ("[-010].each do |n|\n    test \"n#{n}\" do\n    end\n  end", "not a plain literal"),
            ("%w[a b].each do |x|\n    %w[c d].each do |y|\n      test \"#{x}#{y}\" do\n      end\n    end\n  end", "holds more than `test` declarations"),
            ("%w[a b].each do |x|\n    if x\n      test x do\n      end\n    end\n  end", "holds more than `test` declarations"),
            ("if ENV[\"SLOW\"]\n    test \"slow\" do\n    end\n  end", "inside this class-body statement"),
            ("define_method(\"test_dynamic\") do\n  end", "inside this class-body statement"),
        ] {
            let src = format!("class LoopTest < ActiveSupport::TestCase\n  {shape}\nend\n");
            let err = loop_test_names(&src).expect_err(shape);
            let IngestError::Unsupported { file, message } = err else { panic!("{err:?}") };
            assert_eq!(file, "loop_test.rb");
            assert!(message.contains(why), "{shape}: {message}");
        }
    }
}
