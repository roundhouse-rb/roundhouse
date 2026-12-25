//! Resolve local visibility while declaration order and lexical scopes still
//! exist. Never replay these calls from LibraryClass::unknown_calls.

use crate::det::{HashMap, HashSet};

use ruby_prism::{CallNode, Node};

use crate::dialect::{MethodDef, MethodVisibility};
use crate::ident::ClassId;

use super::util::{constant_id_str, flatten_statements, module_name_path, symbol_or_string_value};
use super::{IngestError, IngestResult};

use crate::ingest::prism_api::PrismLocation;

thread_local! {
    /// The statement the walk is at: where a refusal happened
    /// (`super::error_site`).
    static STATEMENT: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}
const PRIVATE_HOOKS: &[&str] = &[
    "initialize", "initialize_copy", "initialize_dup", "initialize_clone",
];

#[derive(Default)]
pub(super) struct Visibility {
    // Source statement + method name also identifies synthesized attr/alias
    // definitions, which have no def-name span.
    values: HashMap<(usize, String), MethodVisibility>,
    known: HashMap<(bool, String), Vec<usize>>,
    changed: HashSet<(bool, String)>,
    accessors: HashSet<(bool, String)>,
    /// Instance methods a `module_function :name` has copied to the class side.
    copied: HashSet<String>,
    defaults: HashMap<usize, MethodVisibility>,
    inherited: Vec<(bool, String, usize)>,
    /// Inherited/generated named visibility markers inside `included do`, kept
    /// separate from the concern module's own `inherited` so `resolve_library`
    /// accepts them while `ingest_concern_model_items_with_constants` carries
    /// them to every includer with `INHERITED_VISIBILITY`.
    included_inherited: Vec<(bool, String, usize)>,
    /// Walking a concern's `ClassMethods` carrier, whose body is the
    /// includers' class side rather than a singleton of its own.
    carrier: bool,
    /// The declaring class's path, which `def Owner.name` spells for `def self.name`.
    owner: Option<String>,
    /// Each def in a load-time conditional's branch: its statement offset
    /// to (the conditional's offset, the branch index). Two definitions
    /// of a name in different branches of one conditional are
    /// alternatives, not a redefinition.
    alternatives: HashMap<usize, (usize, usize)>,
    /// A load-time conditional's offset to its branch count, when it ends
    /// in `else` (some branch always runs).
    exhaustive: HashMap<usize, usize>,
    /// Load-time conditional definitions are admitted: a library class or
    /// module body, whose emit writes the conditional. A model body's is
    /// not, and stays refused.
    conditionals: bool,
}

impl Visibility {
    /// `DataPoint` in svg-graph's `def DataPoint.configure_shape_criteria`, inside `class DataPoint`.
    pub(super) fn names_owner(&self, receiver: &Node<'_>) -> bool {
        let (Some(owner), Some(read)) = (&self.owner, receiver.as_constant_read_node()) else { return false };
        let written = constant_id_str(&read.name());
        owner == written || owner.ends_with(&format!("::{written}"))
    }
}

/// A class-body `if` (with its `elsif`s and `else`) or `unless` (with
/// its `else`), not a ternary or modifier, whose branches hold only
/// method definitions (`def`, or `private def` and the other inline
/// markers), plain accessors, `class` / `module` declarations and nested
/// conditionals of the same shape, at least one: `(unless, [(condition,
/// statements)])`, the `else` branch with no condition. Ruby runs it when
/// the body loads, and only the selected branch defines what it holds.
pub(super) fn conditional_definition<'pr>(node: &Node<'pr>) -> Option<(bool, Vec<(Option<Node<'pr>>, Vec<Node<'pr>>)>)> {
    // Declares nothing in the emitted app (`if defined?(Rails::Console)`).
    if console_only(node) {
        return None;
    }
    let body = |statements: Option<ruby_prism::StatementsNode<'pr>>| -> Vec<Node<'pr>> {
        without_sigs(statements.map(|s| flatten_statements(s.as_node())).unwrap_or_default())
    };
    let mut arms = Vec::new();
    let negated;
    if let Some(branch) = node.as_if_node() {
        // Not a ternary, nor a modifier (`def x = 1 if y`): no `end`.
        branch.if_keyword_loc()?;
        branch.end_keyword_loc()?;
        negated = false;
        arms.push((Some(branch.predicate()), body(branch.statements())));
        let mut next = branch.subsequent();
        while let Some(sub) = next {
            if let Some(elsif) = sub.as_if_node() {
                arms.push((Some(elsif.predicate()), body(elsif.statements())));
                next = elsif.subsequent();
            } else if let Some(other) = sub.as_else_node() {
                arms.push((None, body(other.statements())));
                next = None;
            } else {
                return None;
            }
        }
    } else if let Some(branch) = node.as_unless_node() {
        branch.end_keyword_loc()?;
        negated = true;
        arms.push((Some(branch.predicate()), body(branch.statements())));
        if let Some(other) = branch.else_clause() {
            arms.push((None, body(other.statements())));
        }
    } else {
        return None;
    }
    let defines = arms.iter().any(|(_, stmts)| !stmts.is_empty());
    let only_defs = arms.iter().all(|(_, stmts)| {
        stmts.iter().enumerate().all(|(at, stmt)| {
            definition(stmt).is_some()
                || conditional_accessor(stmt).is_some()
                || self_write(stmt).is_some()
                || (branch_load(stmt).is_some() && marks_an_earlier_def(stmt, &stmts[..at]))
                || conditional_definition(stmt).is_some()
                || stmt.as_class_node().is_some()
                || stmt.as_module_node().is_some()
        })
    });
    (defines && only_defs).then_some((negated, arms))
}

/// A branch's statements without the Sorbet `sig { ... }` that annotates
/// the definition right after it: a type annotation, which the signature
/// reader pairs with that definition (`sorbet_sig`), not a statement the
/// branch runs for the class, as a `sig` beside a `def` in the class body is
/// not (`if Rails.env.development?` / `sig { void }` / `def before_template`).
/// A `sig` followed by anything else stays, and keeps the branch refused,
/// as does one that is more than an annotation (`annotation_sig`).
fn without_sigs(stmts: Vec<Node<'_>>) -> Vec<Node<'_>> {
    let annotates = |at: usize| {
        stmts[at].as_call_node().is_some_and(|call| annotation_sig(&call))
            && stmts.get(at + 1).is_some_and(|next| definition(next).is_some())
    };
    let keep: Vec<bool> = (0..stmts.len()).map(|at| !annotates(at)).collect();
    stmts.into_iter().zip(keep).filter_map(|(stmt, keep)| keep.then_some(stmt)).collect()
}

/// A `sig` that only annotates the definition after it: `sig { ... }`, or
/// `sig(:final) { ... }`. Any other argument is a call the branch makes
/// (`sig(register!) { void }`). An `abstract` one marks its `def` as a
/// declaration with no body to run, which a branch taken here would define
/// as an implementation.
fn annotation_sig(call: &ruby_prism::CallNode<'_>) -> bool {
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let plain = match args.as_slice() {
        [] => true,
        [only] => only.as_symbol_node().is_some() && super::util::symbol_value(only).as_deref() == Some("final"),
        _ => false,
    };
    super::sorbet_sig::is_sig_call(call) && plain && !super::sorbet_sig::sig_is_abstract(&call.as_node())
}

/// A [`conditional_definition`] whose branches only load: each statement an
/// `include` of a constant, a `require` of a string, or a nested conditional
/// of the same kind (#2282). It defines nothing itself.
pub(super) fn load_only_conditional<'pr>(node: &Node<'pr>) -> Option<(bool, Vec<(Option<Node<'pr>>, Vec<Node<'pr>>)>)> {
    let (negated, arms) = conditional_definition(node)?;
    let loads = |stmt: &Node<'_>| {
        branch_load(stmt).is_some_and(|call| matches!(constant_id_str(&call.name()), "include" | "require"))
            || load_only_conditional(stmt).is_some()
    };
    arms.iter().all(|(_, stmts)| stmts.iter().all(loads)).then_some((negated, arms))
}

/// A class-body `if` / `unless` whose branches define a method but hold
/// a statement [`conditional_definition`] does not admit: that statement,
/// and why it keeps the conditional refused.
fn refused_conditional_definition<'pr>(node: &Node<'pr>) -> Option<(Node<'pr>, &'static str)> {
    if console_only(node) || conditional_definition(node).is_some() {
        return None;
    }
    let mut arms: Vec<Vec<Node<'pr>>> = Vec::new();
    let body = |statements: Option<ruby_prism::StatementsNode<'pr>>| -> Vec<Node<'pr>> {
        without_sigs(statements.map(|s| flatten_statements(s.as_node())).unwrap_or_default())
    };
    if let Some(branch) = node.as_if_node() {
        branch.if_keyword_loc()?;
        branch.end_keyword_loc()?;
        arms.push(body(branch.statements()));
        let mut next = branch.subsequent();
        while let Some(sub) = next {
            if let Some(elsif) = sub.as_if_node() {
                arms.push(body(elsif.statements()));
                next = elsif.subsequent();
            } else {
                arms.push(body(sub.as_else_node()?.statements()));
                next = None;
            }
        }
    } else if let Some(branch) = node.as_unless_node() {
        branch.end_keyword_loc()?;
        arms.push(body(branch.statements()));
        if let Some(other) = branch.else_clause() {
            arms.push(body(other.statements()));
        }
    } else {
        return None;
    }
    if !arms.iter().flatten().any(|stmt| definition(stmt).is_some()) {
        return None;
    }
    let admitted = |stmt: &Node<'_>| {
        definition(stmt).is_some()
            || conditional_accessor(stmt).is_some()
            || self_write(stmt).is_some()
            || conditional_definition(stmt).is_some()
            || stmt.as_class_node().is_some()
            || stmt.as_module_node().is_some()
    };
    let stmt = arms.into_iter().flatten().find(|stmt| !admitted(stmt))?;
    let why = if stmt.as_call_node().is_some_and(|c| c.receiver().is_none() && marker(&c)) {
        "a visibility declaration inside a load-time conditional definition is not modeled \
         (the visibility in effect after it would depend on the branch taken)"
    } else if stmt.as_if_node().is_some() || stmt.as_unless_node().is_some() || stmt.as_case_node().is_some() {
        "a conditional nested in a load-time conditional definition is not modeled"
    } else if stmt.as_singleton_class_node().is_some() {
        "`class << self` inside a load-time conditional definition is not modeled"
    } else if stmt.as_constant_write_node().is_some() {
        "a constant assigned in a load-time conditional definition is not modeled"
    } else if stmt.as_alias_method_node().is_some()
        || stmt.as_call_node().is_some_and(|c| {
            c.receiver().is_none() && matches!(constant_id_str(&c.name()), "attr_reader" | "attr_writer" | "attr_accessor" | "alias_method")
        })
    {
        "an accessor or alias declared in a load-time conditional definition is not modeled"
    } else {
        "a load-time conditional definition whose branch holds a statement other than a `def` is not modeled"
    };
    Some((stmt, why))
}

/// `self.error_status = :ok`: a write through the class's own writer, as a branch runs it.
/// `include Mod` (of a constant) or `require "lib"` in a load-time conditional's branch (method_source's
/// `include ReeSourceLocation` / `require 'java'`): it runs only when the branch does, as a `def` there does.
pub(super) fn branch_load<'pr>(stmt: &Node<'pr>) -> Option<CallNode<'pr>> {
    let call = stmt.as_call_node()?;
    if call.receiver().is_some() || call.block().is_some() {
        return None;
    }
    let args: Vec<_> = call.arguments()?.arguments().iter().collect();
    let [arg] = args.as_slice() else { return None };
    match constant_id_str(&call.name()).as_ref() {
        "include" => (arg.as_constant_read_node().is_some() || arg.as_constant_path_node().is_some()).then_some(call),
        "require" => arg.as_string_node().is_some().then_some(call),
        // `private :trace_func` after the branch's `def`: the visibility it gives, where the branch runs.
        "private" | "public" | "protected" => arg.as_symbol_node().is_some().then_some(call),
        _ => None,
    }
}

/// A branch's `private :name` names a method the branch defined before it: Ruby raises NameError for one not yet
/// defined, which the output, writing the class's own methods first, would not.
fn marks_an_earlier_def(stmt: &Node<'_>, before: &[Node<'_>]) -> bool {
    let Some(call) = stmt.as_call_node() else { return true };
    if !matches!(constant_id_str(&call.name()).as_ref(), "private" | "public" | "protected") {
        return true;
    }
    let Some(sym) = call.arguments().and_then(|a| a.arguments().iter().next()).and_then(|a| a.as_symbol_node()) else { return false };
    let name = sym.unescaped();
    before.iter().any(|b| definition(b).is_some_and(|d| d.receiver().is_none() && d.name().as_slice() == name))
}

pub(super) fn self_write<'pr>(stmt: &Node<'pr>) -> Option<CallNode<'pr>> {
    let call = stmt.as_call_node()?;
    let name = constant_id_str(&call.name());
    (call.receiver().is_some_and(|r| r.as_self_node().is_some())
        && call.block().is_none()
        && name.ends_with('=')
        && !matches!(name, "==" | "!=" | "<=" | ">=" | "===")
        && call.arguments().is_some_and(|a| a.arguments().iter().count() == 1))
    .then_some(call)
}

/// A bare `attr_reader` / `attr_writer` / `attr_accessor` of literal
/// names. In a load-time conditional's branch it defines its methods
/// only when the branch runs, as a `def` there does (activemerchant
/// 1.137.0's `Connection` has `attr_accessor :min_version` under `if
/// Net::HTTP.instance_methods.include?(:min_version=)`).
pub(super) fn conditional_accessor<'pr>(stmt: &Node<'pr>) -> Option<CallNode<'pr>> {
    let call = stmt.as_call_node()?;
    (call.receiver().is_none()
        && call.block().is_none()
        && matches!(constant_id_str(&call.name()), "attr_reader" | "attr_writer" | "attr_accessor")
        && call.arguments().is_some_and(|args| args.arguments().iter().all(|arg| symbol_or_string_value(&arg).is_some())))
    .then_some(call)
}

/// Whether `node` declares only for the Rails console
/// (`if defined?(Rails::Console)`), which the emitted app never runs.
pub(super) fn console_only_node(node: &Node<'_>) -> bool {
    console_only(node)
}

/// `CONST = expr..\n\nprivate` (or `protected`/`public` with no args):
/// because Ruby's `..`/`...` continues across newlines, Prism parses the
/// following bare visibility keyword as the range's end expression. At run
/// time `Module#private` / `protected` / `public` with no arguments returns
/// `nil` (yielding an endless range) and updates the lexical default visibility.
pub(super) fn endless_range_bare_marker<'pr>(
    node: &Node<'pr>,
) -> Option<(Option<Node<'pr>>, bool, MethodVisibility)> {
    let cw = node.as_constant_write_node()?;
    let range = cw.value().as_range_node()?;
    let right = range.right()?;
    let call = right.as_call_node()?;
    if call.receiver().is_some() || call.arguments().is_some() || call.block().is_some() {
        return None;
    }
    let visibility = match constant_id_str(&call.name()) {
        "private" => MethodVisibility::Private,
        "protected" => MethodVisibility::Protected,
        "public" => MethodVisibility::Public,
        _ => return None,
    };
    Some((range.left(), range.is_exclude_end(), visibility))
}

pub(super) fn marker(call: &CallNode<'_>) -> bool {
    matches!(
        constant_id_str(&call.name()),
        "public" | "protected" | "private" | "public_class_method" | "private_class_method"
    )
}

pub(super) fn validate_data(body: Option<Node<'_>>, file: &str, methods: &[MethodDef], owner: &ClassId) -> IngestResult<()> {
    let inherited = Visibility::resolve_library_carrying(body.as_ref(), file, None, Some(owner)).ok();
    fn collect<'pr>(body: Option<Node<'pr>>, singleton: bool, names: &mut HashSet<String>, calls: &mut Vec<CallNode<'pr>>, mixin: &mut bool) {
        for stmt in body.map(flatten_statements).unwrap_or_default() {
            if let Some(class) = stmt.as_singleton_class_node() {
                collect(class.body(), true, names, calls, mixin);
            }
            if let Some(def) = definition(&stmt) {
                if singleton || def.receiver().is_some() { names.insert(constant_id_str(&def.name()).to_string()); }
            }
            if let Some(call) = stmt.as_call_node() {
                let name = constant_id_str(&call.name()).to_string();
                *mixin |= matches!(name.as_str(), "include" | "extend" | "prepend");
                if marker(&call) || matches!(name.as_str(), "private_constant" | "public_constant" | "module_function") { calls.push(call); }
            }
        }
    }
    let mut names = methods.iter().filter(|method| method.receiver == crate::dialect::MethodReceiver::Class)
        .map(|method| method.name.to_string()).collect();
    let (mut calls, mut mixin) = (Vec::new(), false);
    collect(body, false, &mut names, &mut calls, &mut mixin);
    for call in calls {
        let name = constant_id_str(&call.name()).to_string();
        if !names.contains(&name) && inherited.as_ref().is_some_and(|visibility| !visibility.inherited.iter().any(|(side, name, at)| *side && matches!(name.as_str(), "new" | "[]" | "allocate") && *at == call.location().start_offset())) { continue; }
        if mixin || names.contains(&name) || call.receiver().is_some() || call.block().is_some()
            || !matches!(name.as_str(), "private" | "public" | "protected" | "private_class_method")
            || call.arguments().is_some_and(|args| args.arguments().iter().any(|arg| arg.as_symbol_node().is_none())) {
            return Err(super::error_site::at(IngestError::Unsupported { file: file.into(), message: format!("Data visibility macro `{name}` requires a built-in static declaration with literal symbols") }, &call.as_node()));
        }
    }
    Ok(())
}

/// `private def helper … end` defines a method, not a default for later
/// definitions. Leave all other forms alone for the resolution/error gate.
pub(super) fn definition<'pr>(node: &Node<'pr>) -> Option<ruby_prism::DefNode<'pr>> {
    if let Some(call) = node.as_call_node() {
        if marker(&call) && call.receiver().is_none() && call.block().is_none() {
            if let Some(args) = call.arguments() {
                let args: Vec<_> = args.arguments().iter().collect();
                if let [arg] = args.as_slice() {
                    return arg.as_def_node();
                }
            }
        }
    }
    node.as_def_node()
}

/// Does this `included do … end` body mix a visibility marker (bare or
/// named — either spelling makes the marker's reach matter) with some
/// OTHER receiverless call this file's visibility tracking does not
/// itself attribute a method to? `def`s and the marker calls themselves
/// are always fine; `attr_reader`/`attr_writer`/`attr_accessor`,
/// `alias_method`, and nested `class_methods`/`included`/
/// `module_function` are the declaration forms `Visibility::walk`
/// already tracks, so they're fine too. Anything else — `delegate`,
/// `scope`, `has_many`, an arbitrary DSL block — might generate a
/// method whose visibility this walk cannot verify, so its presence
/// alongside a marker is reported, not silently accepted.
/// Declaration forms `Visibility::walk` already attributes a method
/// (or methods) to, besides a plain `def`. Anything else — `delegate`,
/// `scope`, `has_many`, an arbitrary DSL — might generate a method
/// whose visibility this walk cannot verify.
const TRACKED_DECLARATIONS: &[&str] = &[
    "attr_reader",
    "attr_writer",
    "attr_accessor",
    "alias_method",
    "class_methods",
    "included",
    "module_function",
];

/// Thor's command-annotation DSL: these describe the NEXT command and
/// define no methods of their own, so a visibility marker coexisting
/// with one is never the soundness hole `marker_mixed_with_unmodeled_call`
/// otherwise guards against — but only the bare, receiverless spelling
/// Thor's own DSL uses; see [`marker_mixed_with_unmodeled_call`] for why
/// a self-qualified or conditionally-guarded one still isn't exempt.
const THOR_DSL_ANNOTATIONS: &[&str] = &["desc", "long_desc", "option", "method_option", "class_option"];

/// Does this `included do … end` body mix a visibility marker (bare or
/// named — either spelling makes the marker's reach matter) with some
/// OTHER call, ANYWHERE in the body (including inside `if`/`unless`
/// branches, and however deeply elsif-chained), that this file's
/// visibility tracking does not itself attribute a method to? `def`s
/// and the marker calls themselves are always fine, on any receiver;
/// [`TRACKED_DECLARATIONS`] are fine too, but ONLY when sent to the
/// includer itself — bare (implicit `self`) or an explicit `self.` —
/// since a call on some OTHER receiver (`Other.attr_accessor`) cannot
/// be generating a method on THIS class regardless of what it's named.
///
/// A top-level, bare [`THOR_DSL_ANNOTATIONS`] call is ALSO exempt — but
/// narrowly: only that exact shape. `self.desc …` isn't a spelling
/// Thor's DSL itself produces, so it stays an ordinary unmodeled call
/// (same bucket as any other `self.`-qualified mystery), and one nested
/// inside an `if`/`unless` reaches [`statement_has_unmodeled_call`]
/// through [`branch_has_unmodeled_call`]'s own recursion, never through
/// this exemption, so it stays refused too — conditionally annotating a
/// Thor command isn't a shape its DSL produces either.
///
/// When a bare marker (`private` / `protected` / `public` with no arguments)
/// is present, it changes the default visibility for every statement after it,
/// so an unmodeled call at or after the first bare marker stays refused.
/// A named marker (`private :items=, :item_ids=`) only targets its named
/// methods (carried to includers via `INHERITED_VISIBILITY` in `walk_included`)
/// and does not alter the default visibility of surrounding DSL calls such as
/// `has_many`, `before_validation`, or `before_save`.
const MODELED_INCLUDED_MODEL_DSL: &[&str] = &[
    "has_many",
    "has_one",
    "belongs_to",
    "has_and_belongs_to_many",
    "validates",
    "validate",
    "validates_presence_of",
    "validates_uniqueness_of",
    "validates_format_of",
    "validates_length_of",
    "validates_size_of",
    "validates_inclusion_of",
    "validates_exclusion_of",
    "validates_numericality_of",
    "validates_acceptance_of",
    "validates_confirmation_of",
    "validates_associated",
    "validates_with",
    "validates_each",
    "before_validation",
    "after_validation",
    "before_save",
    "after_save",
    "around_save",
    "before_create",
    "after_create",
    "around_create",
    "before_update",
    "after_update",
    "around_update",
    "before_destroy",
    "after_destroy",
    "around_destroy",
    "after_commit",
    "after_create_commit",
    "after_update_commit",
    "after_destroy_commit",
    "after_save_commit",
    "after_rollback",
    "after_initialize",
    "after_find",
    "after_touch",
    "scope",
    "default_scope",
    "enum",
    "delegate",
    "include",
    "extend",
    "prepend",
    "serialize",
    "store",
    "store_accessor",
    "normalizes",
    "attribute",
    "encrypts",
    "has_one_attached",
    "has_many_attached",
    "has_rich_text",
    "has_secure_password",
    "has_secure_token",
    "accepts_nested_attributes_for",
    "attr_readonly",
    "alias_attribute",
    "broadcasts",
    "broadcasts_to",
    "broadcasts_refreshes",
    "broadcasts_refreshes_to",
    "composed_of",
    "ignored_columns",
    "table_name=",
    "inheritance_column=",
    "primary_key=",
];

fn is_modeled_included_dsl_call(stmt: &Node<'_>) -> bool {
    stmt.as_call_node().is_some_and(|c| {
        c.receiver().is_none_or(|r| r.as_self_node().is_some())
            && MODELED_INCLUDED_MODEL_DSL.contains(&constant_id_str(&c.name()))
    })
}

/// Extract `(class_side, method_name, start_offset)` for methods generated by
/// modeled DSL declarations inside an `included do` block so named visibility
/// markers reject forward-only or opposite-side targets.
fn included_dsl_generated_methods(stmts: &[Node<'_>]) -> Vec<(bool, String, usize)> {
    let mut out: Vec<(bool, String, usize)> = Vec::new();
    for stmt in stmts {
        let Some(call) = stmt.as_call_node() else { continue };
        if !call.receiver().is_none_or(|r| r.as_self_node().is_some()) {
            continue;
        }
        let Some(arg_list) = call.arguments() else { continue };
        let args: Vec<Node<'_>> = arg_list.arguments().iter().collect();
        let pos = stmt.location().start_offset();
        let method = constant_id_str(&call.name());
        match method {
            "has_many" | "has_and_belongs_to_many" => {
                if let Some(name) = args.first().and_then(symbol_or_string_value) {
                    let singular = crate::naming::singularize(&name);
                    out.push((false, name.clone(), pos));
                    out.push((false, format!("{name}="), pos));
                    out.push((false, format!("{singular}_ids"), pos));
                    out.push((false, format!("{singular}_ids="), pos));
                }
            }
            "has_one" | "belongs_to" => {
                if let Some(name) = args.first().and_then(symbol_or_string_value) {
                    out.push((false, name.clone(), pos));
                    out.push((false, format!("{name}="), pos));
                    out.push((false, format!("build_{name}"), pos));
                    out.push((false, format!("create_{name}"), pos));
                    out.push((false, format!("create_{name}!"), pos));
                    out.push((false, format!("reload_{name}"), pos));
                }
            }
            "scope" => {
                if let Some(name) = args.first().and_then(symbol_or_string_value) {
                    out.push((true, name, pos));
                }
            }
            "delegate" => {
                let mut to_name: Option<String> = None;
                let mut prefix_opt: Option<Option<String>> = None;
                for arg in &args {
                    if let Some(kw) = arg.as_keyword_hash_node() {
                        for elem in kw.elements().iter() {
                            let Some(assoc) = elem.as_assoc_node() else { continue };
                            let Some(k) = symbol_or_string_value(&assoc.key()) else { continue };
                            match k.as_str() {
                                "to" => to_name = symbol_or_string_value(&assoc.value()),
                                "prefix" => {
                                    if assoc.value().as_true_node().is_some() {
                                        prefix_opt = Some(None);
                                    } else if let Some(p) = symbol_or_string_value(&assoc.value()) {
                                        prefix_opt = Some(Some(p));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                let prefix = match prefix_opt {
                    Some(Some(p)) => Some(p),
                    Some(None) => to_name.map(|t| t.trim_start_matches('@').to_string()),
                    None => None,
                };
                for arg in &args {
                    if arg.as_keyword_hash_node().is_some() {
                        continue;
                    }
                    if let Some(name) = symbol_or_string_value(arg) {
                        let full = match &prefix {
                            Some(p) if !p.is_empty() => format!("{p}_{name}"),
                            _ => name,
                        };
                        out.push((false, full, pos));
                    }
                }
            }
            "has_one_attached" | "has_many_attached" => {
                if let Some(name) = args.first().and_then(symbol_or_string_value) {
                    out.push((false, name.clone(), pos));
                    out.push((false, format!("{name}="), pos));
                }
            }
            "has_rich_text" | "alias_attribute" | "attribute" => {
                if let Some(name) = args.first().and_then(symbol_or_string_value) {
                    out.push((false, name.clone(), pos));
                    out.push((false, format!("{name}="), pos));
                    out.push((false, format!("{name}?"), pos));
                }
            }
            "enum" => {
                if let Some(name) = args.first().and_then(symbol_or_string_value) {
                    out.push((false, name.clone(), pos));
                    out.push((false, format!("{name}="), pos));
                    out.push((true, crate::naming::pluralize(&name), pos));
                }
            }
            "store_accessor" => {
                for arg in args.iter().skip(1) {
                    if let Some(name) = symbol_or_string_value(arg) {
                        out.push((false, name.clone(), pos));
                        out.push((false, format!("{name}="), pos));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn marker_mixed_with_unmodeled_call(body: &Node<'_>) -> bool {
    let Some(statements) = body.as_statements_node() else { return false };
    let stmts = flatten_statements(statements.as_node());
    let is_marker = |stmt: &Node<'_>| stmt.as_call_node().is_some_and(|c| c.receiver().is_none() && marker(&c));
    if !stmts.iter().any(is_marker) {
        return false;
    }
    let is_bare_marker = |stmt: &Node<'_>| {
        stmt.as_call_node().is_some_and(|c| c.receiver().is_none() && marker(&c) && c.arguments().is_none())
    };
    if let Some(first_bare_marker) = stmts.iter().position(is_bare_marker)
        && stmts[first_bare_marker..]
            .iter()
            .any(|stmt| !is_bare_thor_annotation(stmt) && statement_has_unmodeled_call(stmt))
    {
        return true;
    }
    let has_named_marker = stmts.iter().any(|stmt| is_marker(stmt) && !is_bare_marker(stmt));
    has_named_marker
        && stmts.iter().any(|stmt| {
            !is_bare_thor_annotation(stmt)
                && !is_modeled_included_dsl_call(stmt)
                && statement_has_unmodeled_call(stmt)
        })
}

/// A direct top-level named visibility marker (`private :a, :b`, `protected :a`,
/// `public :a`, `private_class_method :a`, `public_class_method :a`) whose every
/// argument is a literal Symbol or String.
pub(super) fn is_direct_named_visibility_marker(stmt: &Node<'_>) -> bool {
    stmt.as_call_node().is_some_and(|c| {
        c.receiver().is_none()
            && c.block().is_none()
            && marker(&c)
            && c.arguments().is_some_and(|args| {
                !args.arguments().is_empty()
                    && args.arguments().iter().all(|arg| symbol_or_string_value(&arg).is_some())
            })
    })
}

/// A direct, receiverless call naming one of [`THOR_DSL_ANNOTATIONS`] —
/// the one shape Thor's own DSL produces. Checked only at the top level
/// of an `included do` body; see `marker_mixed_with_unmodeled_call`'s
/// doc comment for why a self-qualified or nested spelling does not
/// qualify.
fn is_bare_thor_annotation(stmt: &Node<'_>) -> bool {
    stmt.as_call_node().is_some_and(|c| {
        c.receiver().is_none() && THOR_DSL_ANNOTATIONS.contains(&constant_id_str(&c.name()))
    })
}

/// A single statement, or (recursively) anything reachable through an
/// `if`/`unless` branch it opens — an includer guard around a
/// method-generating call is exactly as effective as one written
/// directly in the block.
fn statement_has_unmodeled_call(stmt: &Node<'_>) -> bool {
    if stmt.as_def_node().is_some() {
        return false;
    }
    if let Some(call) = stmt.as_call_node() {
        if marker(&call) {
            return false;
        }
        let targets_includer = call.receiver().is_none_or(|r| r.as_self_node().is_some());
        if !targets_includer {
            return false;
        }
        return !TRACKED_DECLARATIONS.contains(&constant_id_str(&call.name())) && class_side_attribute_names(&call).is_none();
    }
    branch_has_unmodeled_call(stmt)
}

/// `class_attribute :a, :b, instance_accessor: false, instance_predicate: false`: the names, whose only methods are
/// the class side's public `a`, `a=` and `a?`. Not one with an instance accessor or predicate, whose visibility a
/// bare marker before it may or may not reach.
fn class_side_attribute_names(call: &ruby_prism::CallNode<'_>) -> Option<Vec<String>> {
    if constant_id_str(&call.name()) != "class_attribute" || call.block().is_some() {
        return None;
    }
    let mut names = Vec::new();
    let (mut accessor_off, mut predicate_off) = (false, false);
    for arg in call.arguments()?.arguments().iter() {
        if let Some(options) = arg.as_keyword_hash_node() {
            for element in options.elements().iter() {
                let pair = element.as_assoc_node()?;
                match symbol_or_string_value(&pair.key())?.as_str() {
                    "instance_accessor" => accessor_off = pair.value().as_false_node().is_some(),
                    "instance_predicate" => predicate_off = pair.value().as_false_node().is_some(),
                    "default" => {}
                    _ => return None,
                }
            }
            continue;
        }
        names.push(symbol_or_string_value(&arg)?);
    }
    (accessor_off && predicate_off && !names.is_empty()).then_some(names)
}

/// Descend into an `if`/`unless` node's branches (both arms, and an
/// elsif chain) looking for [`statement_has_unmodeled_call`]. Anything
/// that is not itself an `if`/`unless` node is not a branch at all —
/// `false`, same as `statement_has_unmodeled_call`'s own fallthrough.
fn branch_has_unmodeled_call(node: &Node<'_>) -> bool {
    let body_has = |body: Option<ruby_prism::StatementsNode<'_>>| {
        body.is_some_and(|s| flatten_statements(s.as_node()).iter().any(statement_has_unmodeled_call))
    };
    if let Some(branch) = node.as_if_node() {
        body_has(branch.statements())
            || branch.subsequent().is_some_and(|sub| {
                if let Some(else_node) = sub.as_else_node() {
                    body_has(else_node.statements())
                } else {
                    // `elsif` — another `IfNode`, chained via `subsequent`.
                    branch_has_unmodeled_call(&sub)
                }
            })
    } else if let Some(branch) = node.as_unless_node() {
        body_has(branch.statements())
            || branch.else_clause().is_some_and(|clause| body_has(clause.statements()))
    } else {
        false
    }
}

impl Visibility {
    /// Recover lexical defaults for source declarations that a later pass
    /// synthesizes into methods. Parse and walk each class body once per file.
    pub(super) fn declaration_defaults(
        source: &str,
        file: &str,
    ) -> HashMap<usize, MethodVisibility> {
        // Classification re-parse: primary ingest already reported syntax
        // errors via `prism::parse`. Reporting again under the same
        // `prism::scope` would duplicate located Parse diagnostics.
        let parsed = super::prism::parse_silent(source.as_bytes());
        let root = parsed.node();
        let mut defaults = HashMap::default();
        let bodies = super::util::find_all_classes_with_scope(&root)
            .into_iter()
            .filter_map(|(_, class)| class.body())
            .chain(
                super::util::find_all_module_declarations_with_scope(&root)
                    .into_iter()
                    .filter_map(|(_, module)| module.body()),
            );
        for body in bodies {
            // Not `resolve`: forem's `private :has_role?` names a method rolify defines, which
            // refuses the class body there but leaves the default at every later line known.
            // Nor a body whose load-time conditional definitions only a library class admits (view_component's
            // `Base`): the defaults at its other lines are known all the same.
            if let Ok(visibility) = Self::resolve_carrying_inherited(Some(&body), file, None)
                .or_else(|_| Self::resolve_carrying_inherited_with(Some(&body), file, None, None, true))
            {
                defaults.extend(visibility.defaults);
            }
            let statements = flatten_statements(body);
            for statement in &statements {
                // `X = Struct.new(…) do … end`: the block is that class's body, with defaults of its own.
                if let Some(cw) = statement.as_constant_write_node()
                    && (super::library_class::struct_constant_block(statement, &statements)
                        || super::data_factory::declaration(&statement).is_some())
                {
                    let block_body = cw.value().as_call_node().and_then(|c| c.block()).and_then(|b| b.as_block_node()).and_then(|b| b.body());
                    if let Ok(visibility) = Self::resolve_carrying_inherited(block_body.as_ref(), file, None) {
                        defaults.extend(visibility.defaults);
                    }
                    continue;
                }
                let Some(call) = statement.as_call_node() else { continue };
                if call.receiver().is_some() || constant_id_str(&call.name()) != "included" {
                    continue;
                }
                let block_body = call
                    .block()
                    .and_then(|block| block.as_block_node())
                    .and_then(|block| block.body());
                if let Ok(visibility) = Self::resolve(block_body.as_ref(), file, None) {
                    defaults.extend(visibility.defaults);
                }
            }
        }
        defaults
    }

    pub(super) fn resolve(
        body: Option<&Node<'_>>,
        file: &str,
        module_owner: Option<&ClassId>,
    ) -> IngestResult<Self> {
        Self::resolve_owned(body, file, module_owner, None)
    }

    /// [`Self::resolve_owned`] for a library class or module body, whose
    /// load-time conditional definitions are admitted
    /// (`conditional_definition`).
    pub(super) fn resolve_library(
        body: Option<&Node<'_>>,
        file: &str,
        module_owner: Option<&ClassId>,
        owner: Option<&ClassId>,
    ) -> IngestResult<Self> {
        let out = Self::resolve_carrying_inherited_with(body, file, module_owner, owner, true)?;
        match out.inherited.first() {
            Some((_, name, at)) => {
                let err = Self::undefined(file, name);
                super::error_site::note(&err, *at, *at + 1);
                Err(err)
            }
            None => Ok(out),
        }
    }

    /// Data supplies these class methods before evaluating its block. Keep
    /// their visibility calls for native replay instead of inventing defs.
    pub(super) fn resolve_data(body: Option<&Node<'_>>, file: &str, owner: &ClassId) -> IngestResult<Self> {
        let out = Self::resolve_library_carrying(body, file, None, Some(owner))?;
        fn private_constructors(body: Option<&Node<'_>>, at: usize) -> bool {
            body.and_then(|body| body.as_statements_node()).is_some_and(|body| body.body().iter().any(|stmt| {
                if let Some(singleton) = stmt.as_singleton_class_node() {
                    return private_constructors(singleton.body().as_ref(), at);
                }
                let Some(call) = stmt.as_call_node().filter(|_| stmt.location().start_offset() == at) else { return false };
                if !matches!(constant_id_str(&call.name()), "private_class_method" | "private") { return false; }
                let names = call.arguments().map(|args| args.arguments().iter()
                    .filter_map(|arg| symbol_or_string_value(&arg)).collect::<Vec<_>>()).unwrap_or_default();
                ["new", "[]", "allocate"].iter().all(|name| names.iter().any(|n| n == name))
                    && names.iter().all(|name| matches!(name.as_str(), "new" | "[]" | "allocate"))
            }))
        }
        if let Some((_, name, at)) = out.inherited.iter().find(|(side, name, at)| {
            !*side || !matches!(name.as_str(), "new" | "[]" | "allocate")
                || !private_constructors(body, *at)
        }) {
            let err = Self::undefined(file, name);
            super::error_site::note(&err, *at, *at + 1);
            return Err(err);
        }
        Ok(out)
    }

    /// [`Self::resolve_library`] for a class body whose walk carries a marker naming an inherited method as a body
    /// statement (Hashie's `private :_regular_reader` after `alias _regular_reader []`), which the Ruby family writes
    /// back and Ruby resolves along the ancestors.
    /// [`Self::resolve_library`] for a class body whose walk carries a marker naming an inherited method as a body
    /// statement (Hashie's `private :_regular_reader` after `alias _regular_reader []`), which the Ruby family writes
    /// back and Ruby resolves along the ancestors.
    pub(super) fn resolve_library_carrying(
        body: Option<&Node<'_>>,
        file: &str,
        module_owner: Option<&ClassId>,
        owner: Option<&ClassId>,
    ) -> IngestResult<Self> {
        Self::resolve_carrying_inherited_with(body, file, module_owner, owner, true)
    }

    /// Whether this body's load-time conditional definitions are admitted.
    pub(super) fn admits_conditionals(&self) -> bool {
        self.conditionals
    }

    pub(super) fn resolve_owned(
        body: Option<&Node<'_>>,
        file: &str,
        module_owner: Option<&ClassId>,
        owner: Option<&ClassId>,
    ) -> IngestResult<Self> {
        let out = Self::resolve_carrying_inherited_owned(body, file, module_owner, owner)?;
        match out.inherited.first() {
            Some((_, name, _)) => Err(Self::undefined(file, name)),
            None => Ok(out),
        }
    }

    pub(super) fn resolve_carrying_inherited(
        body: Option<&Node<'_>>,
        file: &str,
        module_owner: Option<&ClassId>,
    ) -> IngestResult<Self> {
        Self::resolve_carrying_inherited_owned(body, file, module_owner, None)
    }

    fn resolve_carrying_inherited_owned(
        body: Option<&Node<'_>>,
        file: &str,
        module_owner: Option<&ClassId>,
        owner: Option<&ClassId>,
    ) -> IngestResult<Self> {
        Self::resolve_carrying_inherited_with(body, file, module_owner, owner, false)
    }

    fn resolve_carrying_inherited_with(
        body: Option<&Node<'_>>,
        file: &str,
        module_owner: Option<&ClassId>,
        owner: Option<&ClassId>,
        conditionals: bool,
    ) -> IngestResult<Self> {
        let mut out = Self { owner: owner.map(|o| o.0.to_string()), conditionals, ..Self::default() };
        if let Some(body) = body {
            let Some(statements) = body.as_statements_node() else {
                return Err(Self::unsupported(
                    file,
                    "visibility requires a static declaration body",
                ));
            };
            out.walk(Some(statements.as_node()), false, file, module_owner)?;
        }
        // Ruby raises NameError at the marker for a later `def` or one only on the other side, so those are no inherited method.
        if let Some((_, name, at)) = out.inherited.iter().find(|(class_side, name, _)| {
            out.known.contains_key(&(*class_side, name.clone())) || out.known.contains_key(&(!*class_side, name.clone()))
        }) {
            let err = Self::undefined(file, name);
            super::error_site::note(&err, *at, *at + 1);
            return Err(err);
        }
        Ok(out)
    }

    // Not dropped with the nested scope that wrote it: `class << self; private :recent; end` has no body statement to carry it.
    pub(super) fn uncarried_inherited(&self, carried: &crate::det::HashSet<usize>, file: &str) -> IngestResult<()> {
        match self.inherited.iter().find(|(_, _, at)| !carried.contains(at)) {
            Some((_, name, _)) => Err(Self::undefined(file, name)),
            None => Ok(()),
        }
    }

    pub(super) fn names_inherited(&self, statement: &Node<'_>) -> bool {
        let offset = statement.location().start_offset();
        self.inherited.iter().any(|(_, _, at)| *at == offset)
    }

    pub(super) fn included_inherited_names(&self, statement: &Node<'_>) -> Vec<&str> {
        let offset = statement.location().start_offset();
        self.included_inherited
            .iter()
            .filter(|(_, _, at)| *at == offset)
            .map(|(_, name, _)| name.as_str())
            .collect()
    }

    fn undefined(file: &str, name: &str) -> IngestError {
        Self::unsupported(
            file,
            format!("visibility change for `{name}` requires an already defined local method (not forward or inherited)"),
        )
    }

    /// `private_class_method` / `public_class_method` named this method
    /// after `module_function` copied it to the class side.
    pub(super) fn class_side_changed(&self, name: &str) -> bool {
        self.changed.contains(&(true, name.to_string()))
    }

    pub(super) fn apply(&self, statement: &Node<'_>, method: &mut MethodDef) {
        let offset = statement.location().start_offset();
        let name = method.name.to_string();
        // A `module_function` class copy is recorded one past the def so an
        // instance `private :name` cannot overwrite it. Prefer that copy
        // only after a class-method visibility change named this method.
        if self.class_side_changed(&name) {
            if let Some(value) = self.values.get(&(offset.wrapping_add(1), name.clone())) {
                method.visibility = *value;
                return;
            }
        }
        if let Some(value) = self.values.get(&(offset, name)) {
            method.visibility = *value;
        }
    }

    /// Whether a named marker of the body (`private :name`) changes an instance method `name` the body does not
    /// define itself.
    pub(super) fn changes_undefined(&self, name: &str) -> bool {
        self.inherited.iter().any(|(class_side, n, _)| !*class_side && n == name)
    }

    /// Whether any name a statement declares was given a visibility other than public.
    pub(super) fn restricted_at(&self, statement: &Node<'_>) -> bool {
        let offset = statement.location().start_offset();
        self.values.iter().any(|((at, _), value)| *at == offset && *value != MethodVisibility::Public)
    }

    pub(super) fn check_model_item(&self, statement: &Node<'_>, file: &str) -> IngestResult<()> {
        if self.values.iter().any(|((offset, _), value)| {
            *offset == statement.location().start_offset() && *value != MethodVisibility::Public
        }) {
            return Err(Self::unsupported(
                file,
                "visibility of model accessors or aliases requires a local MethodDef",
            ));
        }
        Ok(())
    }

    fn unsupported(file: &str, message: impl Into<String>) -> IngestError {
        let err = IngestError::Unsupported {
            file: file.into(),
            message: message.into(),
        };
        if let Some((start, end)) = STATEMENT.get() {
            super::error_site::note(&err, start, end);
        }
        err
    }

    fn define(
        &mut self,
        offset: usize,
        name: String,
        class_side: bool,
        visibility: MethodVisibility,
        file: &str,
    ) -> IngestResult<()> {
        let key = (class_side, name.clone());
        let alternative = |a: usize, b: usize| {
            matches!((self.alternatives.get(&a), self.alternatives.get(&b)), (Some((sa, ba)), Some((sb, bb))) if sa == sb && ba != bb)
        };
        if let Some(previous) = self.known.get(&key).filter(|previous| !previous.iter().all(|p| alternative(*p, offset))) {
            // A redefinition under the visibility every earlier definition
            // has (two `def`s below one `private`) is the same method
            // replaced: each `def` takes the visibility in effect where it
            // is, so they agree. Keep the pre-existing duplicate bodies so
            // semantic consumers (e.g. Alba's evidence gate) can reject them;
            // a named marker or a different visibility is still ambiguous.
            if self.changed.contains(&key)
                || previous
                    .iter()
                    .any(|p| self.values[&(*p, name.clone())] != visibility)
            {
                return Err(Self::unsupported(
                    file,
                    format!("ambiguous visibility for redefined method `{name}`"),
                ));
            }
        }
        self.known.entry(key).or_default().push(offset);
        self.values.insert((offset, name), visibility);
        Ok(())
    }

    fn change(
        &mut self,
        name: String,
        class_side: bool,
        visibility: MethodVisibility,
        file: &str,
        statement: usize,
    ) -> IngestResult<()> {
        let key = (class_side, name.clone());
        let Some(positions) = self.known.get(&key) else {
            self.inherited.push((class_side, name, statement));
            return Ok(());
        };
        // Every definition in a different branch of one conditional: the
        // change applies to whichever branch ran.
        // Only when every branch defines it and some branch always runs:
        // otherwise Ruby raises NameError here when the branch that
        // defines it did not.
        if positions.iter().any(|p| self.alternatives.contains_key(p)) {
            let statement = self.alternatives.get(&positions[0]).map(|(s, _)| *s);
            let same = positions.iter().all(|p| self.alternatives.get(p).map(|(s, _)| *s) == statement);
            let branches: HashSet<usize> = positions.iter().filter_map(|p| self.alternatives.get(p).map(|(_, b)| *b)).collect();
            let covered = statement.and_then(|s| self.exhaustive.get(&s)).is_some_and(|n| branches.len() == *n && branches.len() == positions.len());
            if !same {
                return Err(Self::unsupported(file, "conditional or dynamic visibility declarations are not modeled"));
            }
            if !covered {
                return Err(Self::unsupported(
                    file,
                    format!("visibility change for `{name}`, which a load-time conditional defines in only some branches, is not modeled"),
                ));
            }
        }
        let alternatives = positions.len() > 1 && positions.iter().all(|p| self.alternatives.contains_key(p));
        if alternatives {
            for position in positions.clone() {
                self.values.insert((position, name.clone()), visibility);
            }
            self.changed.insert(key);
            return Ok(());
        }
        let [position] = positions.as_slice() else {
            return Err(Self::unsupported(
                file,
                format!("ambiguous visibility for redefined method `{name}`"),
            ));
        };
        self.values.insert((*position, name), visibility);
        self.changed.insert(key);
        Ok(())
    }

    /// A load-time conditional's definitions (and those of the
    /// conditionals nested in its branches): each takes the visibility in
    /// effect at the statement, or its inline marker's, and the defs in
    /// different branches of one conditional are alternatives.
    fn walk_conditional(&mut self, statement: &Node<'_>, class_side: bool, default: MethodVisibility, file: &str) -> IngestResult<()> {
        let offset = statement.location().start_offset();
        let Some((_, arms)) = conditional_definition(statement) else { return Ok(()) };
        if arms.last().is_some_and(|(condition, _)| condition.is_none()) {
            self.exhaustive.insert(offset, arms.len());
        }
        for (index, (_, stmts)) in arms.iter().enumerate() {
            for stmt in stmts {
                let at = stmt.location().start_offset();
                STATEMENT.set(Some((at, stmt.location().end_offset())));
                self.defaults.insert(at, default);
                if conditional_definition(stmt).is_some() {
                    self.walk_conditional(stmt, class_side, default, file)?;
                    continue;
                }
                // A declaration has its own pass and namespace, but not
                // one on the singleton class.
                if stmt.as_class_node().is_some() || stmt.as_module_node().is_some() {
                    if class_side {
                        return Err(Self::unsupported(
                            file,
                            "a class or module declared in a load-time conditional inside `class << self` is not modeled",
                        ));
                    }
                    continue;
                }
                if let Some(call) = conditional_accessor(stmt) {
                    let kw = constant_id_str(&call.name());
                    for arg in call.arguments().into_iter().flat_map(|a| a.arguments().iter()) {
                        let Some(name) = symbol_or_string_value(&arg) else { continue };
                        self.alternatives.insert(at, (offset, index));
                        if kw != "attr_writer" {
                            self.define(at, name.clone(), class_side, default, file)?;
                        }
                        if kw != "attr_reader" {
                            self.define(at, format!("{name}="), class_side, default, file)?;
                        }
                    }
                    continue;
                }
                let Some(def) = definition(stmt) else { continue };
                let inline = stmt.as_call_node().filter(marker).map(|call| match constant_id_str(&call.name()) {
                    "public" | "public_class_method" => MethodVisibility::Public,
                    "protected" => MethodVisibility::Protected,
                    _ => MethodVisibility::Private,
                });
                if def.receiver().is_some_and(|r| r.as_self_node().is_none() && !self.names_owner(&r)) || (class_side && def.receiver().is_some()) {
                    return Err(Self::unsupported(file, "visibility of a definition on a foreign receiver is not modeled"));
                }
                let name = constant_id_str(&def.name()).to_string();
                let side = class_side || def.receiver().is_some();
                let visibility = inline.unwrap_or_else(|| {
                    if !side && PRIVATE_HOOKS.contains(&name.as_str()) {
                        MethodVisibility::Private
                    } else if def.receiver().is_some() {
                        MethodVisibility::Public
                    } else {
                        default
                    }
                });
                self.alternatives.insert(at, (offset, index));
                self.define(at, name, side, visibility, file)?;
            }
        }
        Ok(())
    }

    fn walk_carrier(&mut self, body: Option<Node<'_>>, file: &str) -> IngestResult<()> {
        // A Concern's ClassMethods module is NOT the concern's own singleton
        // class. Their methods only share a bucket after flattening.
        let mut carrier = Self { carrier: true, ..Self::default() };
        carrier.walk(body, true, file, None)?;
        if let Some((_, name, _)) = carrier.inherited.first() {
            return Err(Self::undefined(file, name));
        }
        self.values.extend(carrier.values);
        Ok(())
    }

    /// `included do … end` runs under `class_eval` on the includer: its
    /// defs land on the includer's INSTANCE side, not a singleton of
    /// their own. Walk it as its own lexical scope that starts public —
    /// the same bucket-isolation `walk_carrier` gives `class_methods do
    /// … end`, just on the instance side (`class_side: false`).
    ///
    /// Narrowly scoped to defs and the markers themselves (plus the
    /// declaration helpers `walk` already tracks — `attr_*`,
    /// `alias_method`, nested `class_methods`/`included`/
    /// `module_function`): a marker's effect on anything else this body
    /// might generate a method from (`delegate :email, to: :author`,
    /// `scope`, `has_many`, an arbitrary DSL) is NOT modeled, and
    /// silently proceeding would risk shipping that method PUBLIC where
    /// the source marks it private — `attachment_model_lowering.rs`'s
    /// `a_private_delegate_in_an_included_block_is_rejected_at_ingest`
    /// is exactly that case. So a marker coexisting with any other
    /// receiverless, non-marker call keeps the same blanket rejection
    /// this whole block used to raise for ANY marker, same as a named
    /// marker (`private :helper`) naming something NOT defined within
    /// this same `included do` (the one-sided-accessor shape a
    /// separate, already-deferred gap owns) — any error here folds back
    /// to that one message rather than surfacing a new, more specific
    /// one that would read as a second construct now being claimed
    /// supported.
    fn walk_included(&mut self, body: Option<Node<'_>>, file: &str, allow_carried_named: bool) -> IngestResult<()> {
        if body.as_ref().is_some_and(marker_mixed_with_unmodeled_call) {
            return Err(Self::unsupported(
                file,
                "conditional or dynamic visibility declarations are not modeled",
            ));
        }
        // Only direct top-level named markers (`private :foo, :bar`) inside a
        // module's own top-level `included` block are carried to includers by
        // `ingest_concern_model_items_with_constants`.
        let direct_named_offsets: HashSet<usize> = if allow_carried_named {
            body.as_ref()
                .and_then(|b| b.as_statements_node())
                .map(|s| {
                    flatten_statements(s.as_node())
                        .into_iter()
                        .filter(is_direct_named_visibility_marker)
                        .map(|stmt| stmt.location().start_offset())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            HashSet::default()
        };
        // Collect methods generated by modeled DSL declarations in this
        // `included do` block (`has_many`, `has_one`, `belongs_to`,
        // `delegate`, `scope`, `has_one_attached`, `has_many_attached`,
        // `has_rich_text`, `alias_attribute`, `attribute`, `enum`,
        // `store_accessor`) with their receiver side and source offset so
        // forward-only or opposite-side targets are rejected just like defs.
        let dsl_generated: Vec<(bool, String, usize)> = if allow_carried_named {
            body.as_ref()
                .and_then(|b| b.as_statements_node())
                .map(|s| included_dsl_generated_methods(&flatten_statements(s.as_node())))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut included = Self::default();
        included
            .walk(body, false, file, None)
            .map_err(|_| Self::unsupported(file, "conditional or dynamic visibility declarations are not modeled"))?;
        if !included.inherited.is_empty() {
            // Ruby raises NameError at the marker for a later `def`/DSL or one on
            // the opposite side; refuse those just like `resolve_carrying_inherited_with`.
            let invalid_target = included.inherited.iter().any(|(class_side, name, at)| {
                if included.known.contains_key(&(*class_side, name.clone()))
                    || included.known.contains_key(&(!*class_side, name.clone()))
                {
                    return true;
                }
                let has_dsl_before = dsl_generated
                    .iter()
                    .any(|(side, n, pos)| *side == *class_side && n == name && *pos < *at);
                if has_dsl_before {
                    return false;
                }
                let has_dsl_after_or_opposite = dsl_generated
                    .iter()
                    .any(|(side, n, pos)| n == name && (*side != *class_side || *pos > *at));
                has_dsl_after_or_opposite
            });
            let uncarried = included
                .inherited
                .iter()
                .any(|(_, _, at)| !direct_named_offsets.contains(at));
            if invalid_target || uncarried {
                return Err(Self::unsupported(file, "conditional or dynamic visibility declarations are not modeled"));
            }
            self.included_inherited.extend(included.inherited);
        }
        self.values.extend(included.values);
        Ok(())
    }

    pub(super) fn reject_conditional_declaration(node: &Node<'_>, file: &str) -> IngestResult<()> {
        Self::reject_dynamic_declarations(node, file)
    }

    /// An `if` / `unless` whose body holds a `def` or a visibility marker.
    /// A modifier (`return x if x`) does not.
    pub(super) fn hides_declaration(node: &Node<'_>) -> bool {
        struct Declarations {
            invalid: bool,
        }
        impl<'pr> ruby_prism::Visit<'pr> for Declarations {
            fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
                let body_hides = |body: Option<Node<'pr>>| {
                    body.is_some_and(|body| {
                        super::util::flatten_statements(body).iter().any(|stmt| {
                            stmt.as_def_node().is_some()
                                || stmt.as_call_node().is_some_and(|c| c.receiver().is_none() && marker(&c))
                        })
                    })
                };
                self.invalid |= if let Some(branch) = node.as_if_node() {
                    body_hides(branch.statements().map(|s| s.as_node()))
                        || branch.subsequent().is_some_and(|sub| {
                            sub.as_else_node()
                                .and_then(|e| e.statements())
                                .is_some_and(|s| body_hides(Some(s.as_node())))
                                || sub.as_if_node().is_some()
                        })
                } else if let Some(branch) = node.as_unless_node() {
                    body_hides(branch.statements().map(|s| s.as_node()))
                        || branch
                            .else_clause()
                            .and_then(|clause| clause.statements())
                            .is_some_and(|s| body_hides(Some(s.as_node())))
                } else {
                    false
                };
            }
            fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {}
        }
        let mut declarations = Declarations { invalid: false };
        ruby_prism::Visit::visit(&mut declarations, node);
        declarations.invalid
    }

    fn reject_dynamic_declarations(node: &Node<'_>, file: &str) -> IngestResult<()> {
        if console_only(node) {
            return Ok(());
        }
        struct Declarations {
            invalid: bool,
            reject_defs: bool,
            in_block: usize,
        }
        impl<'pr> ruby_prism::Visit<'pr> for Declarations {
            fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
                // A modifier (`return value if value.is_a?(Kind)`) is one
                // expression, not a declaration that sometimes runs. Only a
                // branch whose body can hold a visibility marker is dynamic.
                let body_has_marker = |body: Option<Node<'pr>>| {
                    body.is_some_and(|body| {
                        super::util::flatten_statements(body).iter().any(|stmt| {
                            stmt.as_call_node().is_some_and(|c| c.receiver().is_none() && marker(&c))
                        })
                    })
                };
                self.invalid |= if let Some(branch) = node.as_if_node() {
                    body_has_marker(branch.statements().map(|s| s.as_node()))
                        || branch.subsequent().is_some_and(|sub| {
                            sub.as_else_node()
                                .and_then(|e| e.statements())
                                .is_some_and(|s| body_has_marker(Some(s.as_node())))
                                || sub.as_else_node().is_none() && body_has_marker(Some(sub))
                        })
                } else if let Some(branch) = node.as_unless_node() {
                    // `statements` is the body; `else_clause` is the else.
                    body_has_marker(branch.statements().map(|s| s.as_node()))
                        || branch
                            .else_clause()
                            .and_then(|clause| clause.statements())
                            .is_some_and(|s| body_has_marker(Some(s.as_node())))
                } else {
                    node.as_call_node().is_some_and(|c| c.receiver().is_none() && marker(&c) && (self.in_block == 0 || c.arguments().is_some()))
                };
            }
            fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {
                // DSL blocks (e.g. has_many extensions) own their defs, not
                // the enclosing class. Never inspect ordinary def bodies.
                self.invalid |= self.reject_defs;
            }
            // Not a named marker (`with_options do protected :x= end` sets the class's `x=`): a bare one in a call's block sets the visibility of the block's own `def`s only, which whoever reads that block models or refuses.
            fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
                self.in_block += !self.reject_defs as usize;
                ruby_prism::visit_block_node(self, node);
                self.in_block -= !self.reject_defs as usize;
            }
        }
        // A def inside a call's block belongs to that block's owner, not
        // to this class: a DSL block (has_many extensions), or the class
        // a constant is assigned from — `ContentKey = Data.define(:digest)
        // do def cache_key … end end` (campfire's FragmentCache),
        // `Struct.new(…) do … end`.
        let owns_defs = node.as_call_node().is_some()
            || node
                .as_constant_write_node()
                .is_some_and(|w| w.value().as_call_node().is_some_and(|c| c.block().is_some()));
        let mut declarations = Declarations {
            invalid: false,
            reject_defs: !owns_defs,
            in_block: 0,
        };
        ruby_prism::Visit::visit(&mut declarations, node);
        if declarations.invalid {
            return Err(Self::unsupported(
                file,
                "conditional or dynamic visibility declarations are not modeled",
            ));
        }
        Ok(())
    }

    /// Resolve static method visibility within one lexical body, starting public.
    /// Nested classes and recognized Data factory blocks have separate declaration
    /// passes, so their methods and visibility markers do not affect this scope.
    fn walk(
        &mut self,
        body: Option<Node<'_>>,
        class_side: bool,
        file: &str,
        module_owner: Option<&ClassId>,
    ) -> IngestResult<()> {
        let outer = STATEMENT.get();
        let walked = self.walk_statements(body, class_side, file, module_owner);
        STATEMENT.set(outer);
        walked
    }

    fn walk_statements(
        &mut self,
        body: Option<Node<'_>>,
        class_side: bool,
        file: &str,
        module_owner: Option<&ClassId>,
    ) -> IngestResult<()> {
        let Some(body) = body else { return Ok(()) };
        // A new lexical body always starts public. A marker in the enclosing
        // class must not privatize def self.x or leak into class_methods.
        let mut default = MethodVisibility::Public;
        let mut module_function = false;
        let statements = flatten_statements(body);
        for statement in &statements {
            STATEMENT.set(Some((statement.location().start_offset(), statement.location().end_offset())));
            let offset = statement.location().start_offset();
            self.defaults.insert(offset, default);
            // A load-time conditional's definitions take the visibility in
            // effect at the statement, or their inline marker's.
            if self.conditionals && conditional_definition(&statement).is_some() {
                self.walk_conditional(&statement, class_side, default, file)?;
                continue;
            }
            let def = definition(&statement);
            let node = &statement;
            let mut inline = None;
            if let Some(call) = statement.as_call_node().filter(marker) {
                if call.receiver().is_some() || call.block().is_some() {
                    return Err(Self::unsupported(
                        file,
                        "visibility requires a receiverless, static declaration",
                    ));
                }
                let kw = call.name();
                let kw = constant_id_str(&kw);
                let visibility = match kw {
                    "public" | "public_class_method" => MethodVisibility::Public,
                    "protected" => MethodVisibility::Protected,
                    _ => MethodVisibility::Private,
                };
                let named_class = kw.ends_with("_class_method");
                if class_side && named_class {
                    // `class << self` has no further singleton to address.
                    // A module's `def self` is already that singleton, so
                    // `private_class_method :jwks` after it is the same
                    // change a class body makes.
                    if module_owner.is_none() {
                        return Err(Self::unsupported(
                            file,
                            "class-method visibility on a nested singleton level is not modeled",
                        ));
                    }
                }
                if let Some(def) = &def {
                    let side = class_side || def.receiver().is_some();
                    if side != (class_side || named_class) {
                        return Err(Self::unsupported(
                            file,
                            "visibility wrapper targets the wrong method receiver",
                        ));
                    }
                    inline = Some(visibility);
                } else if let Some(args) = call.arguments() {
                    for arg in args.arguments().iter() {
                        if arg.as_call_node().is_some_and(|call| call.receiver().is_none() && marker(&call)) {
                            break;
                        }
                        let Some(name) = symbol_or_string_value(&arg) else {
                            return Err(Self::unsupported(
                                file,
                                "visibility method names must be literal symbols or strings",
                            ));
                        };
                        // `private_class_method :name` after `def self.name`.
                        // The instance-side lookup misses that normal order.
                        // A forward reference and an instance-only name still fail.
                        let class_copy = named_class
                            && !self.known.contains_key(&(false, name.clone()))
                            && self.known.contains_key(&(true, name.clone()));
                        self.change(name, class_side || named_class || class_copy, visibility, file, offset)?;
                    }
                    continue;
                } else {
                    if named_class {
                        return Err(Self::unsupported(
                            file,
                            "class-method visibility requires local method names",
                        ));
                    }
                    default = visibility;
                    if !class_side && !named_class {
                        // A bare public/protected/private ends Ruby's
                        // module_function mode. The library walker stops
                        // promoting later defs; copy tracking must stop too.
                        module_function = false;
                    }
                    continue;
                }
            }
            if let Some(def) = def {
                // The module's own `class << self` (not a ClassMethods
                // carrier) is where `def included(base)` is the hook.
                let in_singleton_class = class_side && !self.carrier;
                if let Some(inner) = super::library_class::included_hook_class_methods_body(&def, in_singleton_class) {
                    self.walk_carrier(Some(inner), file)?;
                    continue;
                }
                if let Some(receiver) = def.receiver() {
                    if receiver.as_self_node().is_none() && !self.names_owner(&receiver) {
                        return Err(Self::unsupported(
                            file,
                            "visibility of a definition on a foreign receiver is not modeled",
                        ));
                    }
                    if class_side {
                        return Err(Self::unsupported(
                            file,
                            "nested singleton method definition is not modeled",
                        ));
                    }
                }
                let name = constant_id_str(&def.name()).to_string();
                let side = class_side || def.receiver().is_some();
                let key = (side, name.clone());
                // `module_function :name` copied the definition so far: a later `def` replaces the instance
                // method alone, but the library walk promotes every `def` of the name.
                if !side && self.copied.contains(&name) {
                    return Err(Self::unsupported(file, format!("ambiguous visibility for redefined method `{name}`")));
                }
                // The established attr-reader → custom-def override is
                // unambiguous, unlike multiple source defs around markers.
                if self.accessors.remove(&key) && !self.changed.contains(&key) {
                    self.known.remove(&key);
                }
                let visibility = inline.unwrap_or_else(|| {
                    if !side && PRIVATE_HOOKS.contains(&name.as_str()) {
                        MethodVisibility::Private
                    } else if def.receiver().is_some() {
                        MethodVisibility::Public
                    } else {
                        default
                    }
                });
                self.define(offset, name.clone(), side, visibility, file)?;
                if module_function && !side {
                    // The library walk keeps one class-side method and looks
                    // visibility up by the def offset. A later instance
                    // `private :name` must not clobber that class copy, so
                    // the copy lives at the next offset and `apply` prefers
                    // it once `private_class_method` names the method.
                    self.define(
                        offset.wrapping_add(1),
                        name,
                        true,
                        MethodVisibility::Public,
                        file,
                    )?;
                }
                continue;
            }
            if let Some(sc) = node.as_singleton_class_node() {
                if self.carrier && class_side && sc.expression().as_self_node().is_some() {
                    // Not the includers' class side: the carrier module's
                    // own singleton, whose hooks Ruby runs when
                    // `ActiveSupport::Concern` extends an includer with it.
                    return Err(Self::unsupported(
                        file,
                        "`class << self` in a concern's `ClassMethods` defines the carrier module's own \
                         singleton methods (such as an `extended` hook), which are not modeled",
                    ));
                }
                if class_side || sc.expression().as_self_node().is_none() {
                    return Err(Self::unsupported(
                        file,
                        "visibility of a foreign or nested singleton class is not modeled",
                    ));
                }
                self.walk(sc.body(), true, file, None)?;
                continue;
            }
            // Nested classes have their own declaration pass and namespace.
            if node.as_class_node().is_some() {
                continue;
            }
            if super::data_factory::declaration(node).is_some() {
                continue;
            }
            if let Some(module) = node.as_module_node() {
                if module_name_path(&module).as_deref() == Some(&["ClassMethods".to_string()]) {
                    self.walk_carrier(module.body(), file)?;
                }
                continue;
            }
            let Some(call) = node.as_call_node() else {
                if let Some((left, _, visibility)) = endless_range_bare_marker(node) {
                    if let Some(left) = left {
                        Self::reject_dynamic_declarations(&left, file)?;
                    }
                    default = visibility;
                    if !class_side {
                        module_function = false;
                    }
                    continue;
                }
                // `X = Data.define(:a) do def … end` defines X's methods,
                // not this body's; `library_class::data_block_classes`
                // gives them a class of their own.
                if node.as_constant_write_node().is_some_and(|cw| super::library_class::data_define_block(&cw.value()).is_some())
                    || super::library_class::struct_constant_block(node, &statements)
                {
                    continue;
                }
                // A `def` is handled above. Anything else — an `if` that
                // wraps a definition, a modifier that does not — still
                // has to be rejected when it hides a marker or a `def`;
                // a conditional definition says which statement keeps it
                // refused.
                if let Err(err) = Self::reject_dynamic_declarations(node, file) {
                    return Err(match self.conditionals.then(|| refused_conditional_definition(node)).flatten() {
                        Some((at, message)) => super::error_site::at(Self::unsupported(file, message), &at),
                        None => err,
                    });
                }
                continue;
            };
            if call.receiver().is_some() {
                continue;
            }
            let name = call.name();
            let name = constant_id_str(&name);
            if !class_side && name == "module_function" && call.arguments().is_none() {
                module_function = true;
                continue;
            }
            if !class_side && name == "module_function" {
                // `module_function :a, :b` copies already-defined instance
                // methods onto the class side. Record those names so a
                // following `private_class_method :a` addresses the copy
                // the library walk actually keeps.
                if let Some(args) = call.arguments() {
                    for arg in args.arguments().iter() {
                        let Some(copied) = symbol_or_string_value(&arg) else {
                            continue;
                        };
                        if self.known.contains_key(&(false, copied.clone())) {
                            self.copied.insert(copied.clone());
                        }
                        if self.known.contains_key(&(false, copied.clone()))
                            && !self.known.contains_key(&(true, copied.clone()))
                        {
                            let positions = self.known[&(false, copied.clone())].clone();
                            let copies: Vec<usize> =
                                positions.iter().map(|p| p.wrapping_add(1)).collect();
                            self.known.insert((true, copied.clone()), copies.clone());
                            for position in copies {
                                self.values
                                    .insert((position, copied.clone()), MethodVisibility::Public);
                            }
                        }
                    }
                }
                continue;
            }
            if class_side && name == "module_function" {
                // Its public copy belongs to the carrier itself, not to the
                // includer whose methods we retain after flattening.
                return Err(Self::unsupported(
                    file,
                    "module_function on a nested singleton level or class-method carrier is not modeled",
                ));
            }
            // Only collector-owned candidates have a replacement refusal gate:
            // their unclaimed block context is diagnosed per includer. Do not
            // exempt candidate-free blocks or singleton/class-method carriers.
            if name == "included" && module_owner.is_some_and(|owner| {
                call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body())
                    .is_some_and(|body| super::library_class::included_has_accessor(body, owner, file))
            }) {
                continue;
            }
            if name == "class_methods" {
                if let Some(block) = call.block().and_then(|b| b.as_block_node()) {
                    self.walk_carrier(block.body(), file)?;
                }
            } else if name == "included" {
                // The accessor-shape special case above already handled
                // (and skipped) its candidate; any other `included do …
                // end` is a plain lexical scope on the includer's
                // instance side. A bodyless `included` (no block) has
                // nothing to walk and falls back to the dynamic-marker
                // check, same as any other unrecognized call.
                if let Some(block) = call.block().and_then(|b| b.as_block_node()) {
                    self.walk_included(block.body(), file, module_owner.is_some() && !class_side && !self.carrier)?;
                } else {
                    Self::reject_dynamic_declarations(node, file)?;
                }
            } else if let Some(attributes) = class_side_attribute_names(&call) {
                // Rails defines them on the singleton class, public whatever marker stands before.
                for attr in attributes {
                    for method in [attr.clone(), format!("{attr}="), format!("{attr}?")] {
                        self.define(offset, method, true, MethodVisibility::Public, file)?;
                    }
                }
            } else if matches!(name, "attr_reader" | "attr_writer" | "attr_accessor") {
                if let Some(args) = call.arguments() {
                    for arg in args.arguments().iter() {
                        if let Some(attr) = symbol_or_string_value(&arg) {
                            if name != "attr_writer" {
                                self.define(offset, attr.clone(), class_side, default, file)?;
                                self.accessors.insert((class_side, attr.clone()));
                            }
                            if name != "attr_reader" {
                                self.define(offset, format!("{attr}="), class_side, default, file)?;
                                self.accessors.insert((class_side, format!("{attr}=")));
                            }
                        }
                    }
                }
            } else if name == "alias_method" {
                if let Some(args) = call.arguments() {
                    let args: Vec<_> = args.arguments().iter().collect();
                    if let [to, from] = args.as_slice() {
                        if let (Some(to), Some(from)) =
                            (symbol_or_string_value(to), symbol_or_string_value(from))
                        {
                            if let Some(positions) = self.known.get(&(class_side, from.clone())) {
                                let visibility = self.values[&(*positions.last().unwrap(), from)];
                                self.define(offset, to, class_side, visibility, file)?;
                            }
                        }
                    }
                }
            } else if statement.as_def_node().is_none() {
                Self::reject_dynamic_declarations(node, file)?;
            }
        }
        Ok(())
    }
}

/// `if defined?(Rails::Console) … end` with no `else`: what it declares
/// exists only under `rails console`, never in the app a target emits
/// (a server or its tests), so the branch declares nothing there.
pub(super) fn console_only(node: &Node<'_>) -> bool {
    let Some(branch) = node.as_if_node() else { return false };
    if branch.subsequent().is_some() {
        return false;
    }
    let Some(defined) = branch.predicate().as_defined_node() else { return false };
    let Some(path) = defined.value().as_constant_path_node() else { return false };
    let parent_is_rails = path.parent().is_some_and(|p| {
        p.as_constant_read_node().is_some_and(|c| c.name().as_slice() == b"Rails")
            || p.as_constant_path_node().is_some_and(|cp| cp.parent().is_none() && cp.name().is_some_and(|n| n.as_slice() == b"Rails"))
    });
    parent_is_rails && path.name().is_some_and(|n| n.as_slice() == b"Console")
}
