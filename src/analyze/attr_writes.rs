//! Not in the typer's dispatch: a write answers its value whatever the class, and a miss is certain only over the converged types and the class's whole source.

use std::cell::RefCell;
use std::sync::LazyLock;

use ruby_prism::{Node, Visit};

use crate::analyze::ClassInfo;
use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ty::Ty;

/// Not the registry's: it lists few of the writers Rails 8.1.4 (Active Storage and Action Text loaded, recorded) gives a record or its class.
static RECORD_WRITERS: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| include_str!("record_writer_names.txt").lines().filter(|l| !l.is_empty()).collect());

const QUIET: &[&str] = &[
    "after_commit", "after_create", "after_create_commit", "after_destroy", "after_destroy_commit", "after_find",
    "after_initialize", "after_rollback", "after_save", "after_save_commit", "after_touch", "after_update",
    "after_update_commit", "after_validation", "around_create", "around_destroy", "around_save", "around_update",
    "attr_reader", "attr_readonly", "before_create", "before_destroy", "before_save", "before_update",
    "before_validation", "broadcasts", "broadcasts_refreshes", "broadcasts_refreshes_to", "broadcasts_to", "default_scope",
    "encrypts", "module_function", "normalizes", "primary_abstract_class", "private", "private_class_method",
    "private_constant", "protected", "public", "public_class_method", "public_constant", "scope", "serialize", "sig",
    "undef_method", "remove_method", "validate",
];

/// Not quiet: each may define a writer, but only one named after a literal argument.
const NAMED: &[&str] = &[
    "accepts_nested_attributes_for", "alias_attribute", "alias_method", "attr_accessor", "attr_writer", "attribute",
    "belongs_to", "class_attribute", "delegate", "enum", "has_and_belongs_to_many", "has_many", "has_many_attached",
    "has_one", "has_one_attached", "has_rich_text", "has_secure_password", "has_secure_token", "store", "store_accessor",
    "validates", "validates_acceptance_of", "validates_associated", "validates_confirmation_of", "validates_exclusion_of",
    "validates_format_of", "validates_inclusion_of", "validates_length_of", "validates_numericality_of",
    "validates_presence_of", "validates_size_of", "validates_uniqueness_of",
];

const SETTINGS: &[&str] = &[
    "abstract_class=", "ignored_columns=", "implicit_order_column=", "inheritance_column=", "locking_column=",
    "primary_key=", "record_timestamps=", "sequence_name=", "store_full_sti_class=", "strict_loading_by_default=",
    "table_name=",
];

const METAPROGRAMMING: &[&str] = &[
    "attr_accessor", "attr_writer", "class_eval", "class_exec", "define_method", "define_singleton_method", "extend",
    "include", "instance_eval", "instance_exec", "module_eval", "module_exec", "prepend", "singleton_class",
];

struct Write<'a> {
    span: Span,
    method: Symbol,
    recv_ty: &'a Ty,
}

pub(super) fn diagnose(app: &App, classes: &HashMap<ClassId, ClassInfo>) -> Vec<Diagnostic> {
    let mut writes = Vec::new();
    let mut visit = |body: &'_ Expr| {
        let mut found = Vec::new();
        collect(body, false, &mut found);
        writes.extend(
            found.into_iter().filter(|w| lacking(w, classes).is_some()).map(|w| (w.span, w.method, w.recv_ty.clone())),
        );
    };
    crate::lower::for_each_hook_body_ref(app, &mut visit);
    for view in &app.views {
        visit(&view.body);
    }
    if writes.is_empty() {
        return Vec::new();
    }
    let mut subclasses: HashMap<&ClassId, Vec<&ClassId>> = HashMap::default();
    for (id, info) in classes {
        if let Some(parent) = &info.parent {
            subclasses.entry(parent).or_default().push(id);
        }
    }
    let sources = Sources { app, bodies: RefCell::default() };
    let extends = app.sources.iter().any(|f| f.text.contains(".extend(") || f.text.contains(".extend "));
    let mut out = Vec::new();
    for (span, method, recv_ty) in writes {
        let write = Write { span, method, recv_ty: &recv_ty };
        let Some(ids) = lacking(&write, classes) else { continue };
        if !ids.iter().all(|id| settled(id, &write.method, classes, &subclasses, &sources)) || sources.mentions(&write.method)
            || given_elsewhere(&write.method, &ids, extends, classes)
        {
            continue;
        }
        let kind = DiagnosticKind::SendDispatchFailed { method: write.method.clone(), recv_ty: recv_ty.clone() };
        out.push(Diagnostic {
            span,
            severity: Diagnostic::default_severity(&kind),
            kind,
            message: format!("no known method `{}` on {}", write.method.as_str(), crate::ide::render_ty(&recv_ty)),
        });
    }
    out
}

// Not a `self.x =` in a block: the method the block is given to may rebind `self`.
fn collect<'a>(expr: &'a Expr, block: bool, out: &mut Vec<Write<'a>>) {
    let mut push = |span: Span, recv: &'a Expr, method: Symbol| {
        let on_self = match &*recv.node {
            ExprNode::SelfRef => true,
            ExprNode::Cast { value, .. } => matches!(&*value.node, ExprNode::SelfRef),
            _ => false,
        };
        // Not `is_synthetic`: generated code has offsets of its own, in file 0.
        if let Some(recv_ty) = recv.ty.as_ref().filter(|_| span.file.0 != 0 && !(block && on_self)) {
            out.push(Write { span, method, recv_ty });
        }
    };
    let writer = |name: &Symbol| Symbol::from(format!("{}=", name.as_str()));
    match &*expr.node {
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if args.len() == 1 && super::is_setter_name(method) =>
        {
            push(expr.span, recv, method.clone());
        }
        ExprNode::Assign { target: LValue::Attr { recv, name }, .. }
        | ExprNode::OpAssign { target: LValue::Attr { recv, name }, .. } => push(expr.span, recv, writer(name)),
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let LValue::Attr { recv, name } = target {
                    push(recv.span, recv, writer(name));
                }
            }
        }
        _ => {}
    }
    let block = block || matches!(&*expr.node, ExprNode::Lambda { .. });
    expr.node.for_each_child(&mut |child| collect(child, block, out));
}

fn lacking<'a>(write: &Write<'a>, classes: &HashMap<ClassId, ClassInfo>) -> Option<Vec<&'a ClassId>> {
    let variants = match write.recv_ty {
        Ty::Union { variants } => variants.iter().filter(|v| !matches!(v, Ty::Nil)).collect(),
        ty => vec![ty],
    };
    let ids = variants
        .into_iter()
        .map(|v| match v {
            Ty::Class { id, .. } => chain(id, classes)?.iter().all(|c| lacks(&classes[*c], &write.method)).then_some(id),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!ids.is_empty()).then_some(ids)
}

fn chain<'a>(id: &'a ClassId, classes: &'a HashMap<ClassId, ClassInfo>) -> Option<Vec<&'a ClassId>> {
    let mut out = vec![id];
    let mut current = classes.get(id)?.parent.as_ref();
    while let Some(parent) = current.filter(|p| !is_root(p.0.as_str())) {
        if out.contains(&parent) {
            return None;
        }
        current = classes.get(parent)?.parent.as_ref();
        out.push(parent);
    }
    Some(out)
}

// Not in the receiver's chain, and still its writer: one the app gives every object, or a module's that an object is extended with.
fn given_elsewhere(method: &Symbol, ids: &[&ClassId], extends: bool, classes: &HashMap<ClassId, ClassInfo>) -> bool {
    let record = ids.iter().any(|id| {
        let root = chain(id, classes).and_then(|c| classes[*c.last()?].parent.as_ref());
        root.is_some_and(|p| p.0.as_str().trim_start_matches("::") == "ActiveRecord::Base")
    });
    classes.iter().any(|(id, info)| {
        let name = id.0.as_str().trim_start_matches("::");
        let every_object = matches!(name, "Object" | "Kernel" | "BasicObject") || record && name == "ActiveRecord::Base";
        (every_object || extends && info.is_module)
            && (info.instance_methods.contains_key(method) || info.source_instance_methods.contains(method))
    })
}

fn is_root(name: &str) -> bool {
    matches!(name.trim_start_matches("::"), "Object" | "ActiveRecord::Base")
}

// Not the instance side alone: a class object and its instances share one type.
fn lacks(info: &ClassInfo, method: &Symbol) -> bool {
    let answers = |name: &Symbol| {
        info.instance_methods.contains_key(name)
            || info.class_methods.contains_key(name)
            || info.source_instance_methods.contains(name)
            || info.source_class_methods.contains(name)
            || info.class_side_hook_methods.contains(name)
    };
    let attribute = Symbol::from(method.as_str().trim_end_matches('='));
    info.app_declared
        && !info.is_module
        && !info.open
        && !info.gem_boundary
        && !info.unresolved_include
        && !info.unknown_class_side_hook
        && info.missing_readers.is_empty()
        && info.includes.is_empty()
        && info.class_method_extensions.is_empty()
        && info.hook_extensions.is_empty()
        && !info.attributes.fields.contains_key(&attribute)
        && !info.class_vars.contains_key(&attribute)
        && !answers(method)
        && !answers(&Symbol::from("method_missing"))
        && !answers(&Symbol::from("respond_to_missing?"))
}

// Not the class and its superclasses alone: the value may be an instance of a subclass.
fn settled(
    id: &ClassId,
    method: &Symbol,
    classes: &HashMap<ClassId, ClassInfo>,
    subclasses: &HashMap<&ClassId, Vec<&ClassId>>,
    sources: &Sources<'_>,
) -> bool {
    let Some(ancestors) = chain(id, classes) else { return false };
    let mut record = false;
    for (i, class) in ancestors.iter().enumerate() {
        let Some(root) = sources.body_settled(class, method, i + 1 == ancestors.len()) else { return false };
        record |= root;
    }
    if record
        && (RECORD_WRITERS.contains(method.as_str())
            || ancestors.iter().all(|c| classes[*c].attributes.fields.is_empty())
            || sources.may_hold(method))
    {
        return false;
    }
    let mut below: Vec<&ClassId> = subclasses.get(id).cloned().unwrap_or_default();
    let mut seen = HashSet::default();
    while let Some(class) = below.pop() {
        if !seen.insert(class) {
            continue;
        }
        if !lacks(&classes[class], method) || sources.body_settled(class, method, false).is_none() {
            return false;
        }
        below.extend(subclasses.get(class).into_iter().flatten());
    }
    true
}

struct Opening {
    superclass: Option<String>,
    /// `None` when a statement may define any writer.
    names: Option<Vec<String>>,
}

struct Sources<'a> {
    app: &'a App,
    bodies: RefCell<HashMap<ClassId, Vec<Opening>>>,
}

impl Sources<'_> {
    // Not the registry's word for the superclass: it holds none for one it does not know.
    fn body_settled(&self, class: &ClassId, method: &Symbol, root: bool) -> Option<bool> {
        if !self.bodies.borrow().contains_key(class) {
            let found = self.openings(class);
            self.bodies.borrow_mut().insert(class.clone(), found);
        }
        let bodies = self.bodies.borrow();
        let openings = &bodies[class];
        let attribute = method.as_str().trim_end_matches('=');
        let superclass = openings.iter().find_map(|o| o.superclass.as_deref());
        let superclass_known = if root { superclass.is_none_or(is_root) } else { superclass.is_some() };
        let quiet = openings.iter().all(|o| {
            o.names.as_ref().is_some_and(|names| !names.iter().any(|n| !n.is_empty() && attribute.contains(n.as_str())))
        });
        (!openings.is_empty() && superclass_known && quiet)
            .then(|| root && superclass.is_some_and(|s| s.trim_start_matches("::") == "ActiveRecord::Base"))
    }

    fn openings(&self, class: &ClassId) -> Vec<Opening> {
        let name = class.0.as_str();
        let short = name.rsplit("::").next().unwrap_or(name);
        let mut out = Vec::new();
        for file in self.app.sources.iter().filter(|f| f.text.contains(short)) {
            if calls_on(&file.text, short) {
                out.push(Opening { superclass: None, names: None });
            }
            if file.path.ends_with(".rb") && file.text.contains("class") {
                let parsed = ruby_prism::parse(file.text.as_bytes());
                Openings { wanted: name, scope: Vec::new(), out: &mut out }.visit(&parsed.node());
            }
        }
        out
    }

    // Not only the class's own source: a computed definition, a delegation or a `respond_to?` names the writer anywhere.
    fn mentions(&self, method: &Symbol) -> bool {
        let forms = [format!(":{}", method.as_str()), format!("\"{}\"", method.as_str()), format!("'{}'", method.as_str())];
        self.app.sources.iter().any(|f| forms.iter().any(|form| f.text.contains(form.as_str())))
    }

    // Not the table alone: a query's `AS` adds an attribute, and the schema may be read without a column of an unknown type.
    fn may_hold(&self, method: &Symbol) -> bool {
        let attribute = method.as_str().trim_end_matches('=');
        let selected = [format!(" as {attribute}"), format!(" AS {attribute}")];
        self.app.sources.iter().any(|f| {
            selected.iter().any(|form| f.text.contains(form.as_str())) || in_db(&f.path) && has_word(&f.text, attribute)
        })
    }
}

fn in_db(path: &str) -> bool {
    path.starts_with("db/") || path.contains("/db/")
}

fn has_word(text: &str, word: &str) -> bool {
    let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    text.match_indices(word).any(|(at, _)| !part(text[..at].chars().next_back()) && !part(text[at + word.len()..].chars().next()))
}

fn calls_on(text: &str, short: &str) -> bool {
    text.match_indices(short).any(|(at, _)| {
        let Some(rest) = text[at + short.len()..].trim_start().strip_prefix('.') else { return false };
        let rest = rest.trim_start();
        let called = &rest[..rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len())];
        METAPROGRAMMING.contains(&called) || matches!(called, "send" | "public_send" | "__send__")
    })
}

struct Openings<'a> {
    wanted: &'a str,
    scope: Vec<String>,
    out: &'a mut Vec<Opening>,
}

impl Openings<'_> {
    fn enter(&mut self, name: &Node<'_>, inside: impl FnOnce(&mut Self, bool)) {
        let written = text(name);
        let full = match written.strip_prefix("::") {
            Some(top) => vec![top.to_string()],
            None => self.scope.iter().cloned().chain([written.clone()]).collect(),
        };
        let wanted = full.join("::") == self.wanted;
        let outer = std::mem::replace(&mut self.scope, full);
        inside(self, wanted);
        self.scope = outer;
    }
}

impl<'pr> Visit<'pr> for Openings<'_> {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        self.enter(&node.constant_path(), |this, wanted| {
            if wanted {
                this.out.push(Opening { superclass: node.superclass().map(|s| text(&s)), names: names_in(node.body()) });
            }
            if let Some(body) = node.body() {
                this.visit(&body);
            }
        });
    }

    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        self.enter(&node.constant_path(), |this, _| {
            if let Some(body) = node.body() {
                this.visit(&body);
            }
        });
    }
}

fn text(node: &Node<'_>) -> String {
    String::from_utf8_lossy(node.location().as_slice()).into_owned()
}

fn attribute_name(written: &[u8]) -> String {
    String::from_utf8_lossy(written).trim_end_matches('=').to_string()
}

fn names_in(body: Option<Node<'_>>) -> Option<Vec<String>> {
    let mut names = Vec::new();
    let Some(body) = body else { return Some(names) };
    for statement in &body.as_statements_node()?.body() {
        statement_names(&statement, &mut names)?;
    }
    Some(names)
}

fn statement_names(node: &Node<'_>, names: &mut Vec<String>) -> Option<()> {
    if node.as_class_node().is_some() || node.as_module_node().is_some() {
        return Some(());
    }
    if let Some(alias) = node.as_alias_method_node() {
        names.push(attribute_name(alias.new_name().as_symbol_node()?.unescaped()));
        return Some(());
    }
    if let Some(singleton) = node.as_singleton_class_node() {
        names.extend(names_in(singleton.body())?);
        return Some(());
    }
    if let Some(def) = node.as_def_node() {
        let answers_any = matches!(def.name().as_slice(), b"method_missing" | b"respond_to_missing?");
        return (!answers_any && !metaprograms(node)).then_some(());
    }
    if node.as_constant_write_node().is_some()
        || node.as_class_variable_write_node().is_some()
        || node.as_class_variable_or_write_node().is_some()
        || node.as_instance_variable_write_node().is_some()
        || node.as_string_node().is_some()
        || node.as_symbol_node().is_some()
        || node.as_nil_node().is_some()
    {
        return (!metaprograms(node)).then_some(());
    }
    if let Some(write) = node.as_call_operator_write_node() {
        let setting = format!("{}=", String::from_utf8_lossy(write.read_name().as_slice()));
        let on_self = write.receiver().is_some_and(|r| r.as_self_node().is_some());
        return (on_self && SETTINGS.contains(&setting.as_str())).then_some(());
    }
    let call = node.as_call_node()?;
    let name = String::from_utf8_lossy(call.name().as_slice()).into_owned();
    if let Some(receiver) = call.receiver() {
        return (receiver.as_self_node().is_some() && SETTINGS.contains(&name.as_str())).then_some(());
    }
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    if name == "extend" {
        return args.iter().all(|a| text(a).trim_start_matches("::") == "T::Sig").then_some(());
    }
    let named = NAMED.contains(&name.as_str());
    if !(named || QUIET.contains(&name.as_str())) || call.block().is_some_and(|b| metaprograms(&b)) {
        return None;
    }
    for arg in &args {
        if !named && (arg.as_def_node().is_some() || arg.as_call_node().is_some_and(|c| c.receiver().is_none())) {
            statement_names(arg, names)?;
        } else if metaprograms(arg) {
            return None;
        } else if named {
            literal_names(arg, names)?;
        }
    }
    if name == "has_secure_password" {
        names.push("password".to_string());
    }
    Some(())
}

fn literal_names(arg: &Node<'_>, names: &mut Vec<String>) -> Option<()> {
    if let Some(symbol) = arg.as_symbol_node() {
        let name = attribute_name(symbol.unescaped());
        // Not the name alone: `has_many :tags` writes `tag_ids` too.
        names.push(crate::naming::singularize(&name));
        names.push(name);
    } else if let Some(string) = arg.as_string_node() {
        names.push(attribute_name(string.unescaped()));
    } else if let Some(array) = arg.as_array_node() {
        for element in &array.elements() {
            literal_names(&element, names)?;
        }
    } else if let Some(options) = arg.as_keyword_hash_node() {
        return options.elements().iter().all(|e| e.as_assoc_node().is_some()).then_some(());
    } else if arg.as_lambda_node().is_none() {
        return None;
    }
    Some(())
}

fn metaprograms(node: &Node<'_>) -> bool {
    struct Finder(bool);
    impl<'pr> Visit<'pr> for Finder {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let names = |name: &[u8]| METAPROGRAMMING.iter().any(|m| m.as_bytes() == name);
            // Not by the call's own name alone: `public_send(:attr_accessor, :total)`.
            let sent = matches!(node.name().as_slice(), b"send" | b"public_send" | b"__send__")
                && node.arguments().and_then(|a| a.arguments().iter().next()).is_some_and(|first| {
                    first.as_symbol_node().map(|s| names(s.unescaped())).or_else(|| first.as_string_node().map(|s| names(s.unescaped()))).unwrap_or(true)
                });
            self.0 = self.0 || sent || names(node.name().as_slice());
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut finder = Finder(false);
    finder.visit(node);
    finder.0
}
