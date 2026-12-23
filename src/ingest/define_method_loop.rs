//! `CONST.each do |key, value| define_method(:"#{key}_ids") { … } end`
//! in a class body, unrolled into the `def`s it makes.
//!
//! Ruby runs the loop when the class body does, so the methods exist by
//! name only at run time. Over a constant the same body assigns a literal
//! Array or Hash (or a literal Array written in place), the names are
//! known now: one `def` per element, its name the template with the
//! element's key, its body the block's with the loop's parameters read as
//! their values. The key is the literal it is. The Hash value is read
//! back as `CONST.fetch(key)`, the object the closure captured, so its
//! identity and frozenness are Ruby's; the literal has the key, so `fetch`
//! answers what `[]` would, without the nil `[]` could. A send whose
//! name the key then spells (`public_send("#{status}_execution")`) names
//! that literal.
//!
//! In a model's class body, `define_singleton_method(…)` (or
//! `self.define_singleton_method`, `singleton_class.define_method`) in
//! the loop makes a class method the same way; inside `class << self`, a
//! plain `define_method` does (`singleton_class::ingest_singleton_body`).
//!
//! What the substitution cannot keep is left alone: a loop it does not
//! recognize stays the statement it was. Refused shapes: a constant
//! whose value is not a literal, a name the key does not decide, a
//! parameter list other than plain required ones, a block that writes a
//! loop parameter or reaches a local outside the loop, `yield` (the
//! defining method's block, not the new method's) and a bare `super`
//! (Ruby refuses implicit arguments from a `define_method` body).

use std::cell::RefCell;
use crate::det::{HashMap, HashSet};

use ruby_prism::{CallNode, Node};

use crate::dialect::{MethodDef, MethodReceiver, Param};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;

use super::util::{constant_id_str, flatten_statements, node_span, shareable_proc_block};
use super::ingest_expr;

/// One element's key: what the loop parameter reads as.
#[derive(Clone, Debug)]
enum Key {
    Sym(String),
    Str(String),
    /// An element of an Integer Range, and its decimal text.
    Int(i64, String),
}

impl Key {
    fn text(&self) -> &str {
        match self {
            Key::Sym(s) | Key::Str(s) | Key::Int(_, s) => s,
        }
    }

    fn expr(&self, span: Span) -> Expr {
        let value = match self {
            Key::Sym(s) => Literal::Sym { value: Symbol::from(s.as_str()) },
            Key::Str(s) => Literal::Str { value: s.clone() },
            Key::Int(i, _) => Literal::Int { value: *i },
        };
        Expr::new(span, ExprNode::Lit { value })
    }
}

#[derive(Clone, Debug)]
enum Entries {
    Array(Vec<Key>),
    Hash(Vec<Key>),
}

/// The literal constants one class or module body assigns, by name, and
/// the names its `private :name`-style markers set the visibility of.
#[derive(Clone, Debug, Default)]
pub(super) struct ConstTable {
    owner: Vec<String>,
    map: HashMap<String, Entries>,
    named: HashSet<String>,
    /// Lookup stops here: the statements read under it (a spliced load
    /// hook's) see none of the enclosing bodies' constants.
    barrier: bool,
}

impl ConstTable {
    pub(super) fn of(owner: &ClassId, statements: &[Node<'_>]) -> Self {
        let mut map = HashMap::default();
        let mut written: HashMap<String, usize> = HashMap::default();
        for stmt in statements {
            let Some(write) = stmt.as_constant_write_node() else { continue };
            let name = constant_id_str(&write.name()).to_string();
            *written.entry(name.clone()).or_default() += 1;
            if let Some(entries) = literal_entries(&write.value())
                .or_else(|| written_path(&write.value()).and_then(|p| qualified_lookup(&p.join("::"))))
            {
                map.insert(name, entries);
            }
        }
        // Not one the body writes again or changes in place (`KINDS << "b"`): a loop would run over what it holds then.
        let mut mutated = Mutations { names: HashSet::default() };
        for stmt in statements {
            ruby_prism::Visit::visit(&mut mutated, stmt);
        }
        map.retain(|name, _| written.get(name) == Some(&1) && !mutated.names.contains(name));
        ConstTable { owner: owner.0.as_str().split("::").map(str::to_string).collect(), map, named: named_visibility(statements), barrier: false }
    }

    /// A table that hides the enclosing bodies' constants: a load hook
    /// block spliced into a class body reads its initializer's, not the class's.
    pub(super) fn barrier() -> Self {
        ConstTable { barrier: true, ..Default::default() }
    }

    /// The Symbols a literal Array constant of this body holds (`KEYS = %i[a b].freeze`), for a `Struct.new(*KEYS)`
    /// beside it: `None` for a Hash, a String element, or a constant the table does not hold.
    pub(super) fn symbols(&self, name: &str) -> Option<Vec<String>> {
        match self.map.get(name)? {
            Entries::Array(keys) => keys.iter().map(|k| matches!(k, Key::Sym(_)).then(|| k.text().to_string())).collect(),
            Entries::Hash(_) => None,
        }
    }

    /// Only the visibility markers of a body whose constants another table already holds (an `included do` block).
    pub(super) fn named_only(statements: &[Node<'_>]) -> Self {
        ConstTable { named: named_visibility(statements), ..Default::default() }
    }
}

const MUTATORS: &[&str] = &["<<", "push", "append", "concat", "unshift", "prepend", "insert", "[]=", "store", "merge!", "update", "delete", "delete_at", "delete_if", "clear", "replace", "map!", "collect!", "select!", "filter!", "reject!", "compact!", "uniq!", "sort!", "sort_by!", "reverse!", "shuffle!", "rotate!", "flatten!", "shift", "pop", "fill", "keep_if", "slice!", "transform_keys!", "transform_values!"];

/// The constants a call that changes its receiver in place is made on.
struct Mutations {
    names: HashSet<String>,
}

impl<'pr> ruby_prism::Visit<'pr> for Mutations {
    fn visit_call_node(&mut self, node: &CallNode<'pr>) {
        if let Some(read) = node.receiver().and_then(|r| r.as_constant_read_node())
            && MUTATORS.contains(&constant_id_str(&node.name()))
        {
            self.names.insert(constant_id_str(&read.name()).to_string());
        }
        ruby_prism::visit_call_node(self, node);
    }
}

thread_local! {
    /// The enclosing bodies' tables, innermost last: a `class << self` or
    /// an `included do` body reads its module's constants lexically.
    static SCOPES: RefCell<Vec<ConstTable>> = const { RefCell::new(Vec::new()) };
    /// The literal constants another class body assigns, by qualified path (`ActiveJob::JobsRelation::STATUSES`),
    /// for a loop that names one by that path: `None` where two bodies assign the path.
    static QUALIFIED: RefCell<HashMap<String, Option<Entries>>> = RefCell::new(HashMap::default());
}

/// Reads the literal constants the loops under `dirs` name by a qualified path, from whichever file assigns them.
pub(super) fn prepare<V: crate::vfs::Vfs + ?Sized>(vfs: &V, dirs: &[std::path::PathBuf]) {
    let mut files: Vec<(std::path::PathBuf, Vec<u8>)> = Vec::new();
    // (a PATH gem's `lib` is also under the app's `lib`: one copy, or its assignment counts twice)
    let mut seen: HashSet<std::path::PathBuf> = HashSet::default();
    for dir in dirs {
        if !vfs.is_dir(dir) {
            continue;
        }
        let Ok(paths) = super::app::read_rb_files(vfs, dir) else { continue };
        for path in paths {
            if seen.insert(path.clone())
                && let Ok(text) = vfs.read(&path)
            {
                files.push((path, text));
            }
        }
    }
    let has = |text: &[u8], needle: &[u8]| text.windows(needle.len()).any(|w| w == needle);
    // Only paths a loop reads: the rest of the tree is not parsed twice.
    let mut wanted: HashSet<String> = HashSet::default();
    for (_, text) in files.iter().filter(|(_, t)| {
        has(t, b"::")
            && (has(t, b"define_method")
                || (has(t, b".each")
                    && (has(t, b"belongs_to") || has(t, b"has_many") || has(t, b"has_one") || has(t, b"scope"))))
    }) {
        let parsed = super::prism::parse_silent(text);
        let mut loops = QualifiedLoops(&mut wanted);
        ruby_prism::Visit::visit(&mut loops, &parsed.node());
    }
    let mut table: HashMap<String, Option<Entries>> = HashMap::default();
    if !wanted.is_empty() {
        let names: HashSet<String> = wanted.iter().filter_map(|p| p.rsplit("::").next().map(str::to_string)).collect();
        // The written path a full one is, and whether it is that path itself rather than one nested under another
        // module, which a loop written inside that module would read instead.
        let written = |full: &str| -> Vec<(String, bool)> {
            wanted
                .iter()
                .filter_map(|w| {
                    if full == w {
                        Some((w.clone(), true))
                    } else {
                        full.ends_with(&format!("::{w}")).then(|| (w.clone(), false))
                    }
                })
                .collect()
        };
        for (_, text) in files.iter().filter(|(_, t)| names.iter().any(|n| has(t, n.as_bytes()))) {
            let parsed = super::prism::parse_silent(text);
            let root = parsed.node();
            let mut changed = QualifiedMutations(Vec::new());
            ruby_prism::Visit::visit(&mut changed, &root);
            for path in changed.0 {
                for (w, _) in written(&path) {
                    table.insert(w, None);
                }
            }
            let bodies = super::util::find_all_classes_with_scope(&root)
                .into_iter()
                .filter_map(|(scope, c)| Some((scope, super::util::constant_path_of(&c.constant_path())?, c.body()?)))
                .chain(super::util::find_all_module_declarations_with_scope(&root).into_iter().filter_map(|(scope, m)| {
                    Some((scope, super::util::constant_path_of(&m.constant_path())?, m.body()?))
                }));
            for (scope, path, body) in bodies {
                let owner = scope.into_iter().chain(path).collect::<Vec<String>>().join("::");
                let statements = flatten_statements(body);
                let consts = ConstTable::of(&ClassId(Symbol::from(owner.as_str())), &statements);
                let mut mutated = Mutations { names: HashSet::default() };
                for stmt in &statements {
                    ruby_prism::Visit::visit(&mut mutated, stmt);
                }
                for name in &mutated.names {
                    for (w, _) in written(&format!("{owner}::{name}")) {
                        table.insert(w, None);
                    }
                }
                // Every assignment counts, a literal one or not: a second one anywhere leaves the path unread.
                for stmt in &statements {
                    let Some(write) = stmt.as_constant_write_node() else { continue };
                    let name = constant_id_str(&write.name());
                    for (w, exact) in written(&format!("{owner}::{name}")) {
                        let entries = if exact { consts.map.get(name).cloned() } else { None };
                        match table.get_mut(&w) {
                            Some(e) => *e = None,
                            None => {
                                table.insert(w, entries);
                            }
                        }
                    }
                }
            }
        }
    }
    QUALIFIED.with(|q| *q.borrow_mut() = table);
}

/// The qualified constants a call that changes its receiver in place is made on (`StatusList::STATUSES << :x`).
struct QualifiedMutations(Vec<String>);

impl<'pr> ruby_prism::Visit<'pr> for QualifiedMutations {
    fn visit_call_node(&mut self, node: &CallNode<'pr>) {
        if let Some(path) = node.receiver().and_then(|r| written_path(&r))
            && MUTATORS.contains(&constant_id_str(&node.name()))
        {
            self.0.push(path.join("::"));
        }
        ruby_prism::visit_call_node(self, node);
    }
}

/// The qualified constant paths `X::Y.each do … define_method … end` loops read.
struct QualifiedLoops<'a>(&'a mut HashSet<String>);

impl<'pr> ruby_prism::Visit<'pr> for QualifiedLoops<'_> {
    fn visit_call_node(&mut self, node: &CallNode<'pr>) {
        if constant_id_str(&node.name()) == "each"
            && let Some(path) = node.receiver().and_then(|r| written_path(&r))
        {
            self.0.insert(path.join("::"));
        }
        ruby_prism::visit_call_node(self, node);
    }

    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        if let Some(path) = written_path(&node.value()) {
            self.0.insert(path.join("::"));
        }
        ruby_prism::visit_constant_write_node(self, node);
    }
}

/// `A::B::C` as written, every segment a constant: not `self.class::C`, whose owner only the run time knows.
fn written_path(node: &Node<'_>) -> Option<Vec<String>> {
    let path = node.as_constant_path_node()?;
    let mut out = match path.parent() {
        None => Vec::new(),
        Some(parent) if parent.as_constant_read_node().is_some() => vec![constant_id_str(&parent.as_constant_read_node()?.name()).to_string()],
        Some(parent) => written_path(&parent)?,
    };
    out.push(constant_id_str(&path.name()?).to_string());
    Some(out)
}

fn qualified_lookup(path: &str) -> Option<Entries> {
    QUALIFIED.with(|q| q.borrow().get(path).cloned().flatten())
}

/// Keeps `table` in scope until dropped.
pub(super) struct Scope;

impl Scope {
    pub(super) fn enter(table: ConstTable) -> Self {
        SCOPES.with(|s| s.borrow_mut().push(table));
        Scope
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        SCOPES.with(|s| s.borrow_mut().pop());
    }
}

/// The constant's qualified path and entries, innermost scope first.
fn lookup(name: &str) -> Option<(Vec<String>, Entries)> {
    SCOPES.with(|s| {
        for t in s.borrow().iter().rev() {
            if let Some(e) = t.map.get(name) {
                let mut path = t.owner.clone();
                path.push(name.to_string());
                return Some((path, e.clone()));
            }
            if t.barrier {
                return None;
            }
        }
        None
    })
}

fn literal_key(node: &Node<'_>) -> Option<Key> {
    if let Some(sym) = node.as_symbol_node() {
        return Some(Key::Sym(String::from_utf8_lossy(sym.unescaped()).into_owned()));
    }
    let s = node.as_string_node()?;
    Some(Key::Str(String::from_utf8_lossy(s.unescaped()).into_owned()))
}

fn literal_entries(value: &Node<'_>) -> Option<Entries> {
    // `{ … }.freeze` / `%i[…].freeze`
    if let Some(call) = value.as_call_node() {
        // `%w[ year month ].collect(&:to_sym)` (fugit's TimeCursor): each key converted as the block converts it.
        if matches!(constant_id_str(&call.name()), "collect" | "map") && call.arguments().is_none() {
            let to = call
                .block()
                .and_then(|b| b.as_block_argument_node())
                .and_then(|b| b.expression())
                .and_then(|e| e.as_symbol_node())
                .map(|s| String::from_utf8_lossy(s.unescaped()).into_owned())?;
            let Entries::Array(keys) = literal_entries(&call.receiver()?)? else { return None };
            let text = |k: &Key| k.text().to_string();
            return match to.as_str() {
                // Not an Integer's: it has no `to_sym`, and the loop raises NoMethodError.
                "to_sym" if keys.iter().any(|k| matches!(k, Key::Int(..))) => None,
                "to_sym" => Some(Entries::Array(keys.iter().map(|k| Key::Sym(text(k))).collect())),
                "to_s" => Some(Entries::Array(keys.iter().map(|k| Key::Str(text(k))).collect())),
                _ => None,
            };
        }
        if constant_id_str(&call.name()) != "freeze" || call.arguments().is_some() || call.block().is_some() {
            return None;
        }
        return literal_entries(&call.receiver()?);
    }
    if let Some(array) = value.as_array_node() {
        return array.elements().iter().map(|e| literal_key(&e)).collect::<Option<Vec<_>>>().map(Entries::Array);
    }
    if let Some(range) = integer_range(value) {
        return Some(Entries::Array(range.map(|i| Key::Int(i, i.to_string())).collect()));
    }
    let hash = value.as_hash_node()?;
    hash.elements()
        .iter()
        .map(|e| literal_key(&e.as_assoc_node()?.key()))
        .collect::<Option<Vec<_>>>()
        .map(Entries::Hash)
}

/// `(1..5)` / `(1...6)`: an Integer Range written with literal ends. Not a
/// longer one: each element is a method of its own.
fn integer_range(value: &Node<'_>) -> Option<std::ops::RangeInclusive<i64>> {
    const MAX_ELEMENTS: i64 = 64;
    let inner = match value.as_parentheses_node() {
        Some(parens) => {
            let body: Vec<Node<'_>> = flatten_statements(parens.body()?);
            let [only] = body.as_slice() else { return None };
            only.as_range_node()?
        }
        None => value.as_range_node()?,
    };
    let end_of = |n: Option<Node<'_>>| super::util::integer_value(&n?);
    let (first, last) = (end_of(inner.left())?, end_of(inner.right())?);
    let last = if inner.is_exclude_end() { last.checked_sub(1)? } else { last };
    (last.checked_sub(first)? >= 0 && last - first < MAX_ELEMENTS).then_some(first..=last)
}

/// A recognized loop: what it iterates and the `define_method`s it runs.
struct Plan<'pr> {
    /// The constant as written, read back where the loop reads it (its
    /// span is a source reference the resolver knows). `None` for a
    /// literal Array written in place.
    constant: Option<(Vec<String>, Span)>,
    entries: Entries,
    key_param: String,
    value_param: Option<String>,
    /// Each `define_method` call, and whether it defines on the class
    /// itself (`define_singleton_method`, `singleton_class.define_method`).
    defines: Vec<(CallNode<'pr>, bool)>,
    /// Class macros the loop runs beside its `define_method`s
    /// (`serialize "on_#{type}", coder: JSON`, `scope kind, -> { … }`),
    /// each once per element. A loop of `scope`s alone is one too.
    macros: Vec<CallNode<'pr>>,
}

/// Whether `call` defines a method, and if so whether on the class itself:
/// a receiverless `define_method` defines on the body's own side; with
/// `singletons`, `define_singleton_method` (receiverless or on `self`) and
/// `singleton_class.define_method` define class methods.
fn defining_call(call: &CallNode<'_>, singletons: bool) -> Option<bool> {
    let is_self = |n: &Node<'_>| n.as_self_node().is_some();
    let name = constant_id_str(&call.name());
    match call.receiver() {
        None if name == "define_method" => Some(false),
        None if singletons && name == "define_singleton_method" => Some(true),
        Some(r) if singletons && name == "define_singleton_method" && is_self(&r) => Some(true),
        Some(r) if singletons && name == "define_method" => {
            let sc = r.as_call_node()?;
            (constant_id_str(&sc.name()) == "singleton_class"
                && sc.receiver().is_none_or(|r| is_self(&r))
                && sc.arguments().is_none()
                && sc.block().is_none())
            .then_some(true)
        }
        _ => None,
    }
}

/// A defining call's literal block, written in place or wrapped
/// (`define_method(name, &Ractor.shareable_proc { … })`).
fn define_block<'pr>(define: &CallNode<'pr>) -> Option<ruby_prism::BlockNode<'pr>> {
    let block = define.block()?;
    block.as_block_node().or_else(|| shareable_proc_block(&block).filter(|_| constant_id_str(&define.name()) == "define_method"))
}

fn plan<'pr>(stmt: &Node<'pr>, file: &str, named: &HashSet<String>, allow_macros: bool, singletons: bool) -> Option<Plan<'pr>> {
    let call = stmt.as_call_node()?;
    if constant_id_str(&call.name()) != "each" || call.arguments().is_some() {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    let recv = call.receiver()?;
    let (constant, entries) = if let Some(read) = recv.as_constant_read_node() {
        let name = constant_id_str(&read.name()).to_string();
        let (_, entries) = lookup(&name)?;
        (Some((vec![name], node_span(&recv, file))), entries)
    } else if let Some(path) = written_path(&recv) {
        let entries = qualified_lookup(&path.join("::"))?;
        (Some((path, node_span(&recv, file))), entries)
    } else {
        (None, Entries::Array(literal_entries(&recv).and_then(|e| match e {
            Entries::Array(keys) => Some(keys),
            Entries::Hash(_) => None,
        })?))
    };
    let names = required_params(block.parameters())?;
    let (key_param, value_param) = match (&entries, names.as_slice()) {
        (Entries::Array(_), [key]) => (key.clone(), None),
        (Entries::Hash(_), [key, value]) => (key.clone(), Some(value.clone())),
        _ => return None,
    };
    let body = block.body()?;
    let mut defines: Vec<(CallNode<'pr>, bool)> = Vec::new();
    let mut macros: Vec<CallNode<'pr>> = Vec::new();
    for s in flatten_statements(body) {
        let c = s.as_call_node()?;
        if let Some(on_class) = defining_call(&c, singletons) {
            if !(c.arguments().is_some_and(|a| a.arguments().iter().count() == 1)
                && define_block(&c).is_some())
            {
                return None;
            }
            defines.push((c, on_class));
        } else if c.receiver().is_some() {
            return None;
        } else if allow_macros && c.block().is_none() {
            macros.push(c);
        } else {
            return None;
        }
    }
    if defines.is_empty() && !macros.iter().any(|m| is_scope(m) || is_assoc_macro(m) || is_validates_macro(m)) {
        return None;
    }
    let plan = Plan { constant, entries, key_param, value_param, defines, macros };
    let loop_params: Vec<&str> = std::iter::once(plan.key_param.as_str()).chain(plan.value_param.as_deref()).collect();
    let macros_ok = plan.macros.iter().all(|m| {
        if is_scope(m) {
            return scope_ok(m, &plan, &loop_params);
        }
        if is_assoc_macro(m) {
            return assoc_macro_ok(m, &plan, &loop_params);
        }
        if is_validates_macro(m) {
            return validates_macro_ok(m, &plan, &loop_params);
        }
        let mut check = MacroCheck { loop_params: &loop_params, ok: true };
        ruby_prism::Visit::visit(&mut check, &m.as_node());
        check.ok
    });
    (macros_ok && plan.defines.iter().all(|(d, _)| define_ok(d, &plan, named))).then_some(plan)
}

fn is_scope(call: &CallNode<'_>) -> bool {
    constant_id_str(&call.name()) == "scope"
}

fn is_assoc_macro(call: &CallNode<'_>) -> bool {
    matches!(constant_id_str(&call.name()), "belongs_to" | "has_one" | "has_many")
}

fn is_validates_macro(call: &CallNode<'_>) -> bool {
    constant_id_str(&call.name()) == "validates"
}

/// `validates :"#{kind}_connector", presence: true, if: -> { public_send(:"#{kind}_connector_id").present? }`:
/// the validated attribute name is decided distinctly per element, and any
/// option lambda (`if:` / `unless:`) passes `BodyCheck` over the loop params.
fn validates_macro_ok(call: &CallNode<'_>, plan: &Plan<'_>, loop_params: &[&str]) -> bool {
    let Some(args) = call.arguments() else { return false };
    let args: Vec<Node<'_>> = args.arguments().iter().collect();
    let Some(name) = args.first() else { return false };
    let keys = match &plan.entries {
        Entries::Array(k) | Entries::Hash(k) => k,
    };
    let mut names: Vec<String> = Vec::new();
    for key in keys {
        match name_for(name, &plan.key_param, key.text()) {
            Some(n) if !names.contains(&n) => names.push(n),
            _ => return false,
        }
    }
    struct ValidatesCheck<'a> {
        loop_params: &'a [&'a str],
        ok: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for ValidatesCheck<'_> {
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            if node.depth() != 0 || !self.loop_params.contains(&constant_id_str(&node.name())) {
                self.ok = false;
            }
        }
        fn visit_local_variable_write_node(&mut self, _: &ruby_prism::LocalVariableWriteNode<'pr>) {
            self.ok = false;
        }
        fn visit_local_variable_target_node(&mut self, _: &ruby_prism::LocalVariableTargetNode<'pr>) {
            self.ok = false;
        }
        fn visit_block_node(&mut self, _: &ruby_prism::BlockNode<'pr>) {
            self.ok = false;
        }
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            if node.locals().iter().any(|l| self.loop_params.contains(&constant_id_str(&l)))
                || required_params(node.parameters()).is_none()
            {
                self.ok = false;
                return;
            }
            struct ControlFlowCheck {
                ok: bool,
            }
            impl<'pr> ruby_prism::Visit<'pr> for ControlFlowCheck {
                fn visit_return_node(&mut self, _: &ruby_prism::ReturnNode<'pr>) {
                    self.ok = false;
                }
                fn visit_next_node(&mut self, _: &ruby_prism::NextNode<'pr>) {
                    self.ok = false;
                }
                fn visit_break_node(&mut self, _: &ruby_prism::BreakNode<'pr>) {
                    self.ok = false;
                }
                fn visit_redo_node(&mut self, _: &ruby_prism::RedoNode<'pr>) {
                    self.ok = false;
                }
                fn visit_retry_node(&mut self, _: &ruby_prism::RetryNode<'pr>) {
                    self.ok = false;
                }
            }
            let mut check = BodyCheck { depth: 0, loops: 0, loop_params: self.loop_params, ok: true };
            let mut cf_check = ControlFlowCheck { ok: true };
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(&mut check, &body);
                ruby_prism::Visit::visit(&mut cf_check, &body);
            }
            if !check.ok || !cf_check.ok {
                self.ok = false;
            }
        }
    }
    let mut check = ValidatesCheck { loop_params, ok: true };
    ruby_prism::Visit::visit(&mut check, &call.as_node());
    check.ok
}

/// `belongs_to :"#{kind}_connector", class_name: "Connector", optional: true`
/// (and `has_one` / `has_many`): the association name is decided distinctly per
/// element and all arguments pass `MacroCheck`.
fn assoc_macro_ok(call: &CallNode<'_>, plan: &Plan<'_>, loop_params: &[&str]) -> bool {
    let Some(args) = call.arguments() else { return false };
    let args: Vec<Node<'_>> = args.arguments().iter().collect();
    let Some(name) = args.first() else { return false };
    let keys = match &plan.entries {
        Entries::Array(k) | Entries::Hash(k) => k,
    };
    let mut names: Vec<String> = Vec::new();
    for key in keys {
        match name_for(name, &plan.key_param, key.text()) {
            Some(n) if !names.contains(&n) => names.push(n),
            _ => return false,
        }
    }
    let mut check = MacroCheck { loop_params, ok: true };
    ruby_prism::Visit::visit(&mut check, &call.as_node());
    check.ok
}

/// `scope kind, -> { where(kind: kind) }` (or `"#{kind}_ones"`): a name
/// the key decides, distinct per element, and a lambda of plain required
/// parameters whose body reads the loop's parameters as a `define_method`
/// body may, so each element's scope is the lambda with its key in place.
fn scope_ok(call: &CallNode<'_>, plan: &Plan<'_>, loop_params: &[&str]) -> bool {
    let Some(args) = call.arguments() else { return false };
    let args: Vec<Node<'_>> = args.arguments().iter().collect();
    let [name, body] = args.as_slice() else { return false };
    let Some(lambda) = body.as_lambda_node() else { return false };
    if lambda.locals().iter().any(|l| loop_params.contains(&constant_id_str(&l))) || required_params(lambda.parameters()).is_none() {
        return false;
    }
    let keys = match &plan.entries {
        Entries::Array(k) | Entries::Hash(k) => k,
    };
    let mut names: Vec<String> = Vec::new();
    for key in keys {
        match name_for(name, &plan.key_param, key.text()) {
            Some(n) if !names.contains(&n) => names.push(n),
            _ => return false,
        }
    }
    let mut check = BodyCheck { depth: 0, loops: 0, loop_params, ok: true };
    if let Some(body) = lambda.body() {
        ruby_prism::Visit::visit(&mut check, &body);
    }
    check.ok
}

/// Plain required parameter names, or `None` for any other shape.
fn required_params(params: Option<Node<'_>>) -> Option<Vec<String>> {
    let Some(params) = params else { return Some(Vec::new()) };
    let params = params.as_block_parameters_node()?;
    if params.locals().iter().next().is_some() {
        return None;
    }
    let Some(list) = params.parameters() else { return Some(Vec::new()) };
    if list.optionals().iter().next().is_some()
        || list.rest().is_some()
        || list.posts().iter().next().is_some()
        || list.keywords().iter().next().is_some()
        || list.keyword_rest().is_some()
        || list.block().is_some()
    {
        return None;
    }
    list.requireds()
        .iter()
        .map(|r| Some(constant_id_str(&r.as_required_parameter_node()?.name()).to_string()))
        .collect()
}

fn define_ok(define: &CallNode<'_>, plan: &Plan<'_>, named: &HashSet<String>) -> bool {
    let Some(block) = define_block(define) else { return false };
    let Some(params) = required_params(block.parameters()) else { return false };
    let loop_params: Vec<&str> = std::iter::once(plan.key_param.as_str()).chain(plan.value_param.as_deref()).collect();
    if params.iter().any(|p| loop_params.contains(&p.as_str())) {
        return false;
    }
    let names = plan_names(define, plan);
    // A name a `private :name`-style marker in the same body sets the
    // visibility of is not one this tracks: refused, not left public.
    if names.as_ref().is_none_or(|n| {
        n.iter().any(|name| !super::model_macros::valid_def_name(&Symbol::from(name.as_str())) || named.contains(name))
    }) {
        return false;
    }
    let mut check = BodyCheck { depth: 0, loops: 0, loop_params: &loop_params, ok: true };
    if let Some(body) = block.body() {
        ruby_prism::Visit::visit(&mut check, &body);
    }
    check.ok
}

/// The name each element gives, or `None` when the key does not decide it.
fn plan_names(define: &CallNode<'_>, plan: &Plan<'_>) -> Option<Vec<String>> {
    let arg = define.arguments()?.arguments().iter().next()?;
    let keys = match &plan.entries {
        Entries::Array(k) | Entries::Hash(k) => k,
    };
    let mut names: Vec<String> = Vec::new();
    for key in keys {
        let name = name_for(&arg, &plan.key_param, key.text())?;
        if names.contains(&name) {
            return None;
        }
        names.push(name);
    }
    Some(names)
}

fn name_for(arg: &Node<'_>, key_param: &str, key: &str) -> Option<String> {
    let is_key = |n: &Node<'_>| n.as_local_variable_read_node().is_some_and(|r| r.depth() == 0 && constant_id_str(&r.name()) == key_param);
    if is_key(arg) {
        return Some(key.to_string());
    }
    let parts: Vec<Node<'_>> = if let Some(s) = arg.as_interpolated_symbol_node() {
        s.parts().iter().collect()
    } else if let Some(s) = arg.as_interpolated_string_node() {
        s.parts().iter().collect()
    } else {
        return None;
    };
    let mut out = String::new();
    let mut used_key = false;
    for part in parts {
        if let Some(s) = part.as_string_node() {
            out.push_str(&String::from_utf8_lossy(s.unescaped()));
        } else {
            let embedded = part.as_embedded_statements_node()?;
            let stmts: Vec<Node<'_>> = embedded.statements()?.body().iter().collect();
            let [only] = stmts.as_slice() else { return None };
            if !is_key(only) {
                return None;
            }
            out.push_str(key);
            used_key = true;
        }
    }
    used_key.then_some(out)
}

/// A `define_method` body the substitution keeps: loop parameters are
/// only read, no other outer local is reached, and nothing in it means
/// something else once it is a `def`.
/// A macro run once per element reads only the loop's parameters, and opens no scope of its own.
struct MacroCheck<'a> {
    loop_params: &'a [&'a str],
    ok: bool,
}

impl<'pr> ruby_prism::Visit<'pr> for MacroCheck<'_> {
    fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
        if node.depth() != 0 || !self.loop_params.contains(&constant_id_str(&node.name())) {
            self.ok = false;
        }
    }
    fn visit_local_variable_write_node(&mut self, _: &ruby_prism::LocalVariableWriteNode<'pr>) {
        self.ok = false;
    }
    fn visit_local_variable_target_node(&mut self, _: &ruby_prism::LocalVariableTargetNode<'pr>) {
        self.ok = false;
    }
    fn visit_block_node(&mut self, _: &ruby_prism::BlockNode<'pr>) {
        self.ok = false;
    }
    fn visit_lambda_node(&mut self, _: &ruby_prism::LambdaNode<'pr>) {
        self.ok = false;
    }
}

struct BodyCheck<'a> {
    /// Blocks and lambdas entered inside the `define_method` block.
    depth: u32,
    /// `while` / `until` / `for` loops entered inside it.
    loops: u32,
    loop_params: &'a [&'a str],
    ok: bool,
}

impl BodyCheck<'_> {
    /// Whether a local `depth` scopes up from the current one lies outside
    /// the `define_method` block, and whether that is the loop's block.
    fn outer(&self, depth: u32) -> Option<bool> {
        (depth > self.depth).then_some(depth == self.depth + 1)
    }

    fn write(&mut self, depth: u32) {
        if self.outer(depth).is_some() {
            self.ok = false;
        }
    }
}

impl<'pr> ruby_prism::Visit<'pr> for BodyCheck<'_> {
    fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
        match self.outer(node.depth()) {
            Some(true) if self.loop_params.contains(&constant_id_str(&node.name())) => {}
            Some(_) => self.ok = false,
            None => {}
        }
    }
    fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
        self.write(node.depth());
        ruby_prism::visit_local_variable_write_node(self, node);
    }
    fn visit_local_variable_operator_write_node(&mut self, node: &ruby_prism::LocalVariableOperatorWriteNode<'pr>) {
        self.write(node.depth());
        ruby_prism::visit_local_variable_operator_write_node(self, node);
    }
    fn visit_local_variable_or_write_node(&mut self, node: &ruby_prism::LocalVariableOrWriteNode<'pr>) {
        self.write(node.depth());
        ruby_prism::visit_local_variable_or_write_node(self, node);
    }
    fn visit_local_variable_and_write_node(&mut self, node: &ruby_prism::LocalVariableAndWriteNode<'pr>) {
        self.write(node.depth());
        ruby_prism::visit_local_variable_and_write_node(self, node);
    }
    fn visit_local_variable_target_node(&mut self, node: &ruby_prism::LocalVariableTargetNode<'pr>) {
        self.write(node.depth());
    }
    fn visit_yield_node(&mut self, _: &ruby_prism::YieldNode<'pr>) {
        self.ok = false;
    }
    fn visit_forwarding_super_node(&mut self, _: &ruby_prism::ForwardingSuperNode<'pr>) {
        self.ok = false;
    }
    fn visit_def_node(&mut self, _: &ruby_prism::DefNode<'pr>) {
        self.ok = false;
    }
    // `next` / `break` / `redo` at the block's own level leave the
    // `define_method` block; inside a `def` they do not parse.
    fn visit_next_node(&mut self, node: &ruby_prism::NextNode<'pr>) {
        if self.depth == 0 && self.loops == 0 {
            self.ok = false;
        }
        ruby_prism::visit_next_node(self, node);
    }
    fn visit_break_node(&mut self, node: &ruby_prism::BreakNode<'pr>) {
        if self.depth == 0 && self.loops == 0 {
            self.ok = false;
        }
        ruby_prism::visit_break_node(self, node);
    }
    fn visit_redo_node(&mut self, _: &ruby_prism::RedoNode<'pr>) {
        if self.depth == 0 && self.loops == 0 {
            self.ok = false;
        }
    }
    fn visit_while_node(&mut self, node: &ruby_prism::WhileNode<'pr>) {
        self.loops += 1;
        ruby_prism::visit_while_node(self, node);
        self.loops -= 1;
    }
    fn visit_until_node(&mut self, node: &ruby_prism::UntilNode<'pr>) {
        self.loops += 1;
        ruby_prism::visit_until_node(self, node);
        self.loops -= 1;
    }
    fn visit_for_node(&mut self, node: &ruby_prism::ForNode<'pr>) {
        self.loops += 1;
        ruby_prism::visit_for_node(self, node);
        self.loops -= 1;
    }
    fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
        // A nested block naming a loop parameter would shadow it.
        if node.locals().iter().any(|l| self.loop_params.contains(&constant_id_str(&l))) {
            self.ok = false;
        }
        self.depth += 1;
        ruby_prism::visit_block_node(self, node);
        self.depth -= 1;
    }
    fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
        if node.locals().iter().any(|l| self.loop_params.contains(&constant_id_str(&l))) {
            self.ok = false;
        }
        self.depth += 1;
        ruby_prism::visit_lambda_node(self, node);
        self.depth -= 1;
    }
}

/// Whether a block `body` one scope inside a loop's block keeps its
/// meaning as a body of its own: the loop's `params` are only read, no
/// other outer local is reached, and nothing in it leaves the block.
/// The test-class loop (`ingest::test`) holds its `test` blocks to this.
pub(super) fn closure_reads_only(body: &Node<'_>, params: &[&str]) -> bool {
    let mut check = BodyCheck { depth: 0, loops: 0, loop_params: params, ok: true };
    ruby_prism::Visit::visit(&mut check, body);
    check.ok
}

/// Whether `stmt` is a loop this unrolls, with the enclosing bodies' tables
/// in scope.
pub(super) fn unrollable(stmt: &Node<'_>, named: &HashSet<String>) -> bool {
    plan(stmt, "", named, false, false).is_some()
}

/// The names `private :a, :b`-style markers in `statements` set the
/// visibility of.
pub(super) fn named_visibility(statements: &[Node<'_>]) -> HashSet<String> {
    statements
        .iter()
        .filter_map(|s| s.as_call_node())
        .filter(|c| c.receiver().is_none() && super::visibility::marker(c))
        .flat_map(|c| c.arguments().map(|a| a.arguments().iter().filter_map(|n| literal_key(&n).map(|k| k.text().to_string())).collect::<Vec<_>>()).unwrap_or_default())
        .collect()
}

/// The `def`s the loop makes, or `None` when it is not one this unrolls.
/// `receiver` is the side a receiverless `define_method` defines on; with
/// `singletons` (a model's class body), the loop's class-method forms
/// (`define_singleton_method`, `singleton_class.define_method`) unroll too.
pub(super) fn unroll(
    stmt: &Node<'_>,
    owner: &ClassId,
    file: &str,
    receiver: MethodReceiver,
    named: &HashSet<String>,
    singletons: bool,
) -> Option<Vec<MethodDef>> {
    unroll_with(stmt, owner, file, receiver, named, None, singletons)
}

/// [`unroll`], also taking a loop that runs class macros beside its
/// `define_method`s: each macro once per element, in `macros`, with the
/// element's key in place of the loop's parameter.
pub(super) fn unroll_with_macros(
    stmt: &Node<'_>,
    owner: &ClassId,
    file: &str,
    macros: &mut Vec<Expr>,
) -> Option<Vec<MethodDef>> {
    let named: HashSet<String> = SCOPES.with(|s| s.borrow().iter().flat_map(|t| t.named.iter().cloned()).collect());
    unroll_with(stmt, owner, file, MethodReceiver::Instance, &named, Some(macros), true)
}

fn unroll_with(
    stmt: &Node<'_>,
    owner: &ClassId,
    file: &str,
    receiver: MethodReceiver,
    named: &HashSet<String>,
    macros: Option<&mut Vec<Expr>>,
    singletons: bool,
) -> Option<Vec<MethodDef>> {
    let plan = plan(stmt, file, named, macros.is_some(), singletons)?;
    let keys = match &plan.entries {
        Entries::Array(k) | Entries::Hash(k) => k.clone(),
    };
    if let Some(macros) = macros {
        let calls: Vec<Expr> = plan.macros.iter().map(|m| ingest_expr(&m.as_node(), file).ok()).collect::<Option<_>>()?;
        for key in &keys {
            for call in &calls {
                let mut call = call.clone();
                substitute(&mut call, &plan, key);
                fold_literal_interpolation(&mut call);
                macros.push(call);
            }
        }
    }
    let mut defines = Vec::new();
    for (define, on_class) in &plan.defines {
        let receiver = if *on_class { MethodReceiver::Class } else { receiver };
        let names = plan_names(define, &plan)?;
        let block = define_block(define)?;
        let params: Vec<Param> = required_params(block.parameters())?
            .into_iter()
            .map(|p| Param::positional(Symbol::from(p.as_str())))
            .collect();
        let name_node = define.arguments()?.arguments().iter().next()?;
        let name_span = node_span(&name_node, file);
        let body = match block.body() {
            // A body it cannot ingest leaves the loop to the walk, as an
            // unrecognized loop is.
            Some(b) => ingest_expr(&b, file).ok()?,
            None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
        };
        defines.push((receiver, names, params, name_span, body));
    }
    // In the order Ruby runs them, each element's definitions in turn, so a
    // name two definitions spell is the later one's.
    let mut out = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        for (receiver, names, params, name_span, body) in &defines {
            let mut body = body.clone();
            substitute(&mut body, &plan, key);
            fold_send_names(&mut body);
            out.push(MethodDef {
                name_span: *name_span,
                name: Symbol::from(names[i].as_str()),
                receiver: *receiver,
                visibility: crate::dialect::MethodVisibility::Public,
                params: params.clone(),
                unsupported_formals: None,
                has_anonymous_block: false,
                body,
                signature: None,
                effects: crate::effect::EffectSet::default(),
                enclosing_class: Some(owner.0.clone()),
                kind: crate::dialect::AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
        }
    }
    // A definition a later one replaces never answers a call: only the last stays.
    let mut seen = HashSet::default();
    out.reverse();
    out.retain(|m| seen.insert((m.name.clone(), m.receiver)));
    out.reverse();
    Some(out)
}

/// `"on_#{"finish"}"` once the key is in place: the String it spells, as a
/// macro reads a literal name; `:"#{"small"}_ones"` (ingested as `"…".to_sym`)
/// the Symbol.
fn fold_literal_interpolation(expr: &mut Expr) {
    expr.node.for_each_child_mut(&mut fold_literal_interpolation);
    if let Some(text) = literal_interpolation(expr) {
        *expr.node = ExprNode::Lit { value: Literal::Str { value: text } };
    }
    if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node
        && method.as_str() == "to_sym"
        && args.is_empty()
        && let ExprNode::Lit { value: Literal::Str { value } } = &*recv.node
    {
        let value = Literal::Sym { value: Symbol::from(value.as_str()) };
        *expr.node = ExprNode::Lit { value };
    }
}

/// The text of an interpolation whose every piece is a literal.
fn literal_interpolation(expr: &Expr) -> Option<String> {
    let ExprNode::StringInterp { parts } = &*expr.node else { return None };
    let mut text = String::new();
    for part in parts {
        match part {
            crate::expr::InterpPart::Text { value } => text.push_str(value),
            crate::expr::InterpPart::Expr { expr } => match &*expr.node {
                ExprNode::Lit { value: Literal::Str { value } } => text.push_str(value),
                ExprNode::Lit { value: Literal::Sym { value } } => text.push_str(value.as_str()),
                ExprNode::Lit { value: Literal::Int { value } } => text.push_str(&value.to_string()),
                _ => return None,
            },
        }
    }
    Some(text)
}

/// `public_send("#{"ready"}_execution")` once the key is in place (solid_queue's
/// `Job::Executable`): the send names the literal it spells, `:"…"` a Symbol.
/// Only a send's name: a String the body keeps is a new one at each call,
/// which a literal in its place is not.
fn fold_send_names(expr: &mut Expr) {
    expr.node.for_each_child_mut(&mut fold_send_names);
    let ExprNode::Send { method, args, .. } = &mut *expr.node else { return };
    if !matches!(method.as_str(), "send" | "public_send" | "__send__") {
        return;
    }
    let Some(name) = args.first_mut() else { return };
    let folded = match &*name.node {
        ExprNode::StringInterp { .. } => literal_interpolation(name).map(|value| Literal::Str { value }),
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if method.as_str() == "to_sym" && args.is_empty() => {
            literal_interpolation(recv).map(|value| Literal::Sym { value: Symbol::from(value.as_str()) })
        }
        _ => None,
    };
    if let Some(value) = folded {
        *name.node = ExprNode::Lit { value };
    }
}

/// Each read of a loop parameter becomes the element's key, or for the
/// Hash value `CONST.fetch(key)`. `BodyCheck` proved no nested scope rebinds them.
fn substitute(expr: &mut Expr, plan: &Plan<'_>, key: &Key) {
    if let ExprNode::Var { name, .. } = &*expr.node {
        let span = expr.span;
        if name.as_str() == plan.key_param {
            *expr = key.expr(span);
            return;
        }
        if plan.value_param.as_deref() == Some(name.as_str())
            && let Some((constant, constant_span)) = &plan.constant
        {
            // The constant read where the loop reads it: its span is a
            // source reference, so it resolves (and a concern splice
            // qualifies it) as the loop's own receiver does.
            let recv = Expr::new(*constant_span, ExprNode::Const { path: constant.iter().map(|s| Symbol::from(s.as_str())).collect() });
            *expr = Expr::new(
                span,
                ExprNode::Send { recv: Some(recv), method: Symbol::from("fetch"), args: vec![key.expr(span)], block: None, parenthesized: true },
            );
            return;
        }
    }
    expr.node.for_each_child_mut(&mut |child| substitute(child, plan, key));
}

/// The spans an unrolled loop's methods carry (the `define_method` name
/// argument), for a scan that records a carrier's methods by span. Shape
/// only: a loop that does not unroll defines no method with these spans.
pub(super) fn name_spans(stmt: &Node<'_>, file: &str) -> Vec<Span> {
    let Some(call) = stmt.as_call_node() else { return Vec::new() };
    if constant_id_str(&call.name()) != "each" {
        return Vec::new();
    }
    let Some(body) = call.block().and_then(|b| b.as_block_node()).and_then(|b| b.body()) else { return Vec::new() };
    flatten_statements(body)
        .iter()
        .filter_map(|s| {
            let c = s.as_call_node()?;
            (constant_id_str(&c.name()) == "define_method").then(|| c.arguments()?.arguments().iter().next().map(|a| node_span(&a, file)))?
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries_of(src: &str) -> Option<Vec<String>> {
        let parsed = ruby_prism::parse(src.as_bytes());
        let program = parsed.node();
        let stmt = program.as_program_node()?.statements().body().iter().next()?;
        match literal_entries(&stmt)? {
            Entries::Array(keys) => Some(keys.iter().map(|k| k.text().to_string()).collect()),
            Entries::Hash(_) => None,
        }
    }

    #[test]
    fn an_integer_range_iterates_its_elements_up_to_the_cap() {
        assert_eq!(entries_of("(1..3)").unwrap(), ["1", "2", "3"]);
        assert_eq!(entries_of("(1...3)").unwrap(), ["1", "2"]);
        assert_eq!(entries_of("(1..64)").map(|k| k.len()), Some(64));
        assert!(entries_of("(1..65)").is_none());
        assert!(entries_of("(3..1)").is_none());
        // Not a wrapped difference: the full i64 span is refused, not read as one element.
        assert!(entries_of("(-9223372036854775808..9223372036854775807)").is_none());
    }

    #[test]
    fn an_integer_range_has_no_to_sym_but_has_to_s() {
        assert!(entries_of("(1..3).map(&:to_sym)").is_none());
        assert_eq!(entries_of("(1..2).map(&:to_s)").unwrap(), ["1", "2"]);
        assert_eq!(entries_of("%w[a b].map(&:to_sym)").unwrap(), ["a", "b"]);
    }
}
