//! What the app's initializers tell Rails' autoloaders:
//!
//! ```ruby
//! module Billing; end
//!
//! [Billing, Reports].each do |namespace|
//!   Rails.autoloaders.main.push_dir(Rails.root.join("app", namespace.name.underscore), namespace: namespace)
//! end
//! Rails.autoloaders.main.ignore(Rails.root.join("lib/rubocop"))
//! ```
//!
//! `push_dir` makes a directory an autoload root whose files are named
//! under the namespace (`app/billing/invoice.rb` is `Billing::Invoice`),
//! and `ignore` takes files out of the autoloader. The compiled app has no
//! autoloader, so these are read at compile time: a pushed directory is
//! walked as the app's other roots are, and an ignored file is left out
//! unless something requires it.
//!
//! A statement of the initializer is read, or one in an `each` over a list
//! or hash written out, with the paths and names the statements build from
//! literals. One this cannot read is an error where it is written: the
//! files it names, or leaves out, are not known.
//!
//! The rules are Zeitwerk's as Rails 8.1.4 runs them: the directory has to
//! exist, the namespace has to be a class or module defined by then, and a
//! file has to define the constant its path names.

use std::path::{Component, Path, PathBuf};

use ruby_prism::Node;

use crate::det::{HashMap, HashSet};
use crate::diagnostic::Diagnostic;
use crate::vfs::Vfs;

use super::gem_shadowed_files::{AutoloadRoot, boot_loaded, constants_in, defined_constants, normalized};
use super::prism_api::PrismLocation;
use super::util::{constant_id_str, constant_path_of, string_value, symbol_value};

/// Stands for `Rails.root` in the paths a file builds.
const ROOT: &str = "/__rails_root__";

#[derive(Default)]
pub(super) struct AutoloadSetup {
    /// The directories `push_dir` adds, relative to the app, each with the
    /// namespace its files are named under.
    pub(super) pushed: Vec<(PathBuf, Option<String>)>,
    /// `ignore`'s and `collapse`'s paths and patterns, relative to the app.
    ignored: Vec<String>,
    collapsed: Vec<String>,
    /// The statements read or refused here, by path and start as the
    /// initializer ledger names them.
    pub(super) taken: Vec<(String, u32)>,
    /// A setting that renames files (`inflector.inflect`, a computed
    /// `collapse`) is not read here, so no file's name is checked.
    renamed: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    /// `Rails.autoloaders`, and one of them.
    Loaders,
    Loader,
    /// The parameter of `Rails.autoloaders.each`.
    EachLoader,
    Text(String),
    Constant(String),
    List(Vec<Value>),
    Hash(Vec<(Value, Value)>),
}

enum Effect {
    Push(PathBuf, Option<String>),
    Ignore(String),
    Collapse(String),
}

/// A statement that cannot be read, where, and why.
struct Refusal {
    span: (usize, usize),
    detail: String,
}

fn refuse(node: &Node<'_>, detail: impl Into<String>) -> Refusal {
    let at = node.location();
    Refusal { span: (at.start_offset(), at.end_offset()), detail: detail.into() }
}

const UNREAD: &str = "is read only as a statement of the initializer, or in an `each` over a list written out, \
    with a path built from literals: the files this one names are decided when the app boots";

/// Read `config/initializers/`, in the order Rails runs it. `gem_defined`
/// answers what the gems compiled from source define.
pub(super) fn read<V: Vfs + ?Sized>(vfs: &V, dir: &Path, gem_defined: impl FnOnce() -> HashSet<String>) -> AutoloadSetup {
    let mut setup = AutoloadSetup::default();
    let initializers = dir.join("config/initializers");
    if !vfs.is_dir(&initializers) {
        return setup;
    }
    let files: Vec<(PathBuf, Vec<u8>)> = super::app::read_rb_files(vfs, &initializers)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|file| vfs.read(&file).ok().map(|bytes| (file, bytes)))
        .collect();
    let mentions = |bytes: &[u8]| bytes.windows(b"autoloaders".len()).any(|at| at == b"autoloaders");
    if !files.iter().any(|(_, bytes)| mentions(bytes)) {
        return setup;
    }
    let mut defined = gem_defined();
    let loaded: Vec<PathBuf> = boot_loaded(vfs, dir).into_iter().collect();
    defined.extend(defined_constants(vfs, &loaded));
    let mut constants = HashMap::default();
    for (path, bytes) in &files {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let file = path.display().to_string();
        let parsed = super::prism::parse_silent(bytes);
        let root = parsed.node();
        let Some(program) = root.as_program_node() else { continue };
        let here = path.parent().and_then(|parent| parent.strip_prefix(dir).ok()).unwrap_or(Path::new("config/initializers"));
        let mut reader =
            Reader { vfs, dir, here: format!("{ROOT}/{}", here.display()), defined: &mut defined, locals: HashMap::default(), constants: &mut constants, renamed: false };
        let mut effects = Vec::new();
        let mut assigned: Vec<(String, Option<Value>, Node<'_>)> = Vec::new();
        let (mut settled, mut left): (Vec<Node<'_>>, Vec<Node<'_>>) = (Vec::new(), Vec::new());
        for statement in program.statements().body().iter() {
            let start = statement.location().start_offset() as u32;
            // Not a plain constant's: `namespace: 1` is no namespace, and one that names a module is read by its value.
            if statement.as_constant_write_node().is_none() {
                reader.defined.extend(constants_in(&statement));
            }
            if let Some(name) = reader.assign(&statement) {
                let value = reader.locals.get(&name).cloned();
                assigned.push((name, value, statement));
                continue;
            }
            let before = effects.len();
            let read = reader.run(&statement, &mut effects).and_then(|read| match reader.unread(&statement) {
                Some(call) if !read => Err(refuse(&call, format!("`{}` {UNREAD}", method_of(&call)))),
                _ => Ok(read),
            });
            match read {
                Ok(true) => {
                    setup.taken.push((super::sources::relative_path(&file), start));
                    settled.push(statement);
                }
                Ok(false) => {
                    effects.truncate(before);
                    reader.forget(&statement);
                    left.push(statement);
                }
                Err(refusal) => {
                    effects.truncate(before);
                    let id = super::sources::register(&file, &text);
                    let span = crate::span::Span { file: id, start: refusal.span.0 as u32, end: refusal.span.1 as u32 };
                    super::prism::push(Diagnostic::unsupported(span, None, "Rails.autoloaders", refusal.detail));
                    setup.taken.push((super::sources::relative_path(&file), start));
                    settled.push(statement);
                }
            }
        }
        setup.renamed |= reader.renamed;
        // A local only the settings read goes with them, not one a statement left to the boot program reads.
        while let Some((name, value, statement)) = assigned.pop() {
            let read_in = |statements: &[Node<'_>]| statements.iter().any(|statement| reads_local(statement, &name));
            let loader = matches!(value, Some(Value::Loader | Value::Loaders));
            if value.is_some() && (loader || read_in(&settled)) && !read_in(&left) {
                setup.taken.push((super::sources::relative_path(&file), statement.location().start_offset() as u32));
                settled.push(statement);
            } else {
                left.push(statement);
            }
        }
        for effect in effects {
            match effect {
                Effect::Push(path, namespace) => {
                    setup.pushed.retain(|(pushed, _)| *pushed != path);
                    setup.pushed.push((path, namespace));
                }
                Effect::Ignore(pattern) => setup.ignored.push(pattern),
                Effect::Collapse(pattern) => setup.collapsed.push(pattern),
            }
        }
    }
    setup
}

fn method_of(node: &Node<'_>) -> String {
    node.as_call_node().map(|call| constant_id_str(&call.name()).to_string()).unwrap_or_default()
}

fn reads_local(node: &Node<'_>, name: &str) -> bool {
    struct Reads<'n>(&'n str, bool);
    impl<'pr> ruby_prism::Visit<'pr> for Reads<'_> {
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            self.1 |= constant_id_str(&node.name()) == self.0;
        }
    }
    let mut reads = Reads(name, false);
    ruby_prism::Visit::visit(&mut reads, node);
    reads.1
}

struct Reader<'a, V: Vfs + ?Sized> {
    vfs: &'a V,
    dir: &'a Path,
    /// The directory of the initializer, for `__dir__`.
    here: String,
    /// The constants defined by the time a statement runs.
    defined: &'a mut HashSet<String>,
    locals: HashMap<String, Value>,
    constants: &'a mut HashMap<String, Value>,
    renamed: bool,
}

impl<V: Vfs + ?Sized> Reader<'_, V> {
    /// `name = value` and `NAME = value`: the local's name. A constant's
    /// statement is the boot program's as well.
    fn assign(&mut self, node: &Node<'_>) -> Option<String> {
        if let Some(write) = node.as_constant_write_node() {
            let name = constant_id_str(&write.name()).to_string();
            match self.value(&write.value()) {
                Some(value) => self.constants.insert(name, value),
                None => self.constants.remove(&name),
            };
            return None;
        }
        let write = node.as_local_variable_write_node()?;
        let name = constant_id_str(&write.name()).to_string();
        match self.value(&write.value()) {
            Some(value) => self.locals.insert(name.clone(), value),
            None => self.locals.remove(&name),
        };
        Some(name)
    }

    /// Whether `node` is wholly a setting read here, with what it does.
    fn run(&mut self, node: &Node<'_>, out: &mut Vec<Effect>) -> Result<bool, Refusal> {
        let Some(call) = node.as_call_node() else { return Ok(false) };
        let method = constant_id_str(&call.name());
        let Some(receiver) = call.receiver().and_then(|receiver| self.value(&receiver)) else { return Ok(false) };
        match (&receiver, method) {
            (Value::Loader | Value::EachLoader, "push_dir" | "ignore" | "collapse") if call.block().is_none() => {
                self.configure(node, method, &receiver, &call, out)?;
                Ok(true)
            }
            (Value::Loaders | Value::List(_) | Value::Hash(_), "each") if call.arguments().is_none() => {
                let Some(block) = call.block().and_then(|block| block.as_block_node()) else { return Ok(false) };
                let Some(params) = parameters(&block) else { return Ok(false) };
                let body: Vec<Node<'_>> =
                    block.body().and_then(|body| body.as_statements_node()).map(|body| body.body().iter().collect()).unwrap_or_default();
                let turns: Vec<Vec<Value>> = match receiver {
                    Value::Loaders => vec![vec![Value::EachLoader]],
                    Value::List(values) => values
                        .into_iter()
                        .map(|value| match value {
                            Value::List(parts) if params.len() > 1 => parts,
                            value => vec![value],
                        })
                        .collect(),
                    Value::Hash(pairs) if params.len() == 1 => {
                        pairs.into_iter().map(|(key, value)| vec![Value::List(vec![key, value])]).collect()
                    }
                    Value::Hash(pairs) => pairs.into_iter().map(|(key, value)| vec![key, value]).collect(),
                    _ => return Ok(false),
                };
                // Not kept: a local from outside that the body writes holds another value from the first turn on.
                let written = written_locals(&block.as_node());
                self.locals.retain(|name, _| !written.contains(name));
                let outer = self.locals.clone();
                let read = self.each(&params, turns, &body, out);
                self.locals = outer;
                read
            }
            _ => Ok(false),
        }
    }

    fn each(&mut self, params: &[String], turns: Vec<Vec<Value>>, body: &[Node<'_>], out: &mut Vec<Effect>) -> Result<bool, Refusal> {
        let outer = self.locals.clone();
        let mut configures = false;
        for values in turns {
            self.locals = outer.clone();
            for (at, param) in params.iter().enumerate() {
                match values.get(at) {
                    Some(value) => self.locals.insert(param.clone(), value.clone()),
                    None => self.locals.remove(param),
                };
            }
            let mut other = None;
            for statement in body {
                if let Some(name) = self.assign(statement) {
                    if !self.locals.contains_key(&name) {
                        other = Some(statement);
                    }
                    continue;
                }
                if self.run(statement, out)? {
                    configures = true;
                } else if let Some(call) = self.unread(statement) {
                    return Err(refuse(&call, format!("`{}` {UNREAD}", method_of(&call))));
                } else {
                    other = Some(statement);
                }
            }
            match other {
                Some(statement) if configures => {
                    return Err(refuse(statement, "a loop that configures the autoloaders is read whole, and this statement of it does something else"));
                }
                Some(_) => return Ok(false),
                None => {}
            }
        }
        Ok(configures)
    }

    fn configure(
        &mut self,
        node: &Node<'_>,
        method: &str,
        loader: &Value,
        call: &ruby_prism::CallNode<'_>,
        out: &mut Vec<Effect>,
    ) -> Result<(), Refusal> {
        let mut positional: Vec<Value> = Vec::new();
        let mut namespace: Option<Node<'_>> = None;
        for arg in call.arguments().map(|args| args.arguments().iter().collect::<Vec<_>>()).unwrap_or_default() {
            if let Some(keywords) = arg.as_keyword_hash_node() {
                for element in keywords.elements().iter() {
                    let pair = element.as_assoc_node().filter(|pair| symbol_value(&pair.key()).as_deref() == Some("namespace"));
                    match pair {
                        Some(pair) if method == "push_dir" => namespace = Some(pair.value()),
                        _ => return Err(refuse(&element, format!("`{method}` {UNREAD}"))),
                    }
                }
                continue;
            }
            let splat = arg.as_splat_node().and_then(|splat| splat.expression());
            match self.value(splat.as_ref().unwrap_or(&arg)) {
                Some(Value::List(values)) if method != "push_dir" => positional.extend(values),
                Some(value) if splat.is_none() => positional.push(value),
                _ if method == "collapse" => {
                    self.renamed = true;
                    return Ok(());
                }
                _ => return Err(refuse(&arg, format!("`{method}` {UNREAD}"))),
            }
        }
        let paths = positional
            .iter()
            .map(|value| match value {
                Value::Text(path) => app_relative(path),
                _ => None,
            })
            .collect::<Option<Vec<String>>>()
            .ok_or_else(|| refuse(node, format!("`{method}` takes a path inside the app, written out or built from `Rails.root`")))?;
        if method != "push_dir" {
            out.extend(paths.into_iter().map(if method == "ignore" { Effect::Ignore } else { Effect::Collapse }));
            return Ok(());
        }
        if *loader == Value::EachLoader {
            return Err(refuse(node, "Rails stops at boot: `Rails.autoloaders.each` gives both autoloaders the directory, and one directory can have only one"));
        }
        let [path] = paths.as_slice() else { return Err(refuse(node, "`push_dir` takes one directory")) };
        if path.is_empty() || path == "app" {
            return Err(refuse(node, "`push_dir` of a directory that holds the app's own autoload roots is not read"));
        }
        if !self.vfs.is_dir(&self.dir.join(path)) {
            return Err(refuse(node, format!("Rails stops at boot: the root directory `{path}` does not exist")));
        }
        let namespace = match namespace {
            None => None,
            Some(node) => match self.value(&node) {
                Some(Value::Constant(name)) if name == "Object" => None,
                Some(Value::Constant(name)) if self.defined.contains(&name) => Some(name),
                Some(Value::Constant(name)) => {
                    return Err(refuse(
                        &node,
                        format!("`{name}` is defined by no initializer up to this one, no file the boot requires and no gem compiled from source, and an initializer cannot autoload it"),
                    ));
                }
                Some(Value::Text(_)) => return Err(refuse(&node, "Rails stops at boot: `namespace:` takes a class or module, not its name")),
                _ => return Err(refuse(&node, "the namespace is decided when the app boots")),
            },
        };
        out.push(Effect::Push(PathBuf::from(path), namespace));
        Ok(())
    }

    /// The first `push_dir` or `ignore` of an autoloader in a statement that was not read.
    fn unread<'pr>(&mut self, node: &Node<'pr>) -> Option<Node<'pr>> {
        struct Calls<'l, 'pr> {
            loaders: &'l [String],
            names_loader: bool,
            found: Option<Node<'pr>>,
            renames: bool,
        }
        impl<'pr> ruby_prism::Visit<'pr> for Calls<'_, 'pr> {
            fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
                match constant_id_str(&node.name()) {
                    "autoloaders" => self.names_loader = true,
                    "push_dir" | "ignore" if node.receiver().is_some() && self.found.is_none() => self.found = Some(node.as_node()),
                    "inflect" | "collapse" | "inflector=" => self.renames = true,
                    _ => {}
                }
                ruby_prism::visit_call_node(self, node);
            }
            fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
                self.names_loader |= self.loaders.iter().any(|name| name == constant_id_str(&node.name()));
            }
        }
        let loaders: Vec<String> = self
            .locals
            .iter()
            .filter(|(_, value)| matches!(value, Value::Loader | Value::Loaders | Value::EachLoader))
            .map(|(name, _)| name.clone())
            .collect();
        let mut calls = Calls { loaders: &loaders, names_loader: false, found: None, renames: false };
        ruby_prism::Visit::visit(&mut calls, node);
        self.renamed |= calls.names_loader && calls.renames;
        calls.found.filter(|_| calls.names_loader)
    }

    /// What a statement not read here may change is no longer known: a local it writes, a list it names.
    fn forget(&mut self, node: &Node<'_>) {
        #[derive(Default)]
        struct Names(HashSet<String>);
        impl<'pr> ruby_prism::Visit<'pr> for Names {
            fn visit_leaf_node_enter(&mut self, node: Node<'pr>) {
                if let Some(read) = node.as_local_variable_read_node() {
                    self.0.insert(constant_id_str(&read.name()).to_string());
                } else if let Some(read) = node.as_constant_read_node() {
                    self.0.insert(constant_id_str(&read.name()).to_string());
                } else if let Some(target) = node.as_local_variable_target_node() {
                    self.0.insert(constant_id_str(&target.name()).to_string());
                }
            }
            fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
                let written = node
                    .as_local_variable_write_node()
                    .map(|write| write.name())
                    .or_else(|| node.as_local_variable_or_write_node().map(|write| write.name()))
                    .or_else(|| node.as_local_variable_and_write_node().map(|write| write.name()))
                    .or_else(|| node.as_local_variable_operator_write_node().map(|write| write.name()));
                if let Some(name) = written {
                    self.0.insert(constant_id_str(&name).to_string());
                }
            }
        }
        // A constant write is recorded by `assign`; what it reads is unchanged.
        if node.as_constant_write_node().is_some() || node.as_module_node().is_some() || node.as_class_node().is_some() {
            return;
        }
        let mut names = Names::default();
        ruby_prism::Visit::visit(&mut names, node);
        for name in names.0 {
            if !matches!(self.locals.get(&name), Some(Value::Loader | Value::Loaders)) {
                self.locals.remove(&name);
            }
            self.constants.remove(&name);
        }
    }

    fn text(&self, node: &Node<'_>) -> Option<String> {
        match self.value(node)? {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    fn value(&self, node: &Node<'_>) -> Option<Value> {
        if let Some(text) = string_value(node).or_else(|| symbol_value(node)) {
            return Some(Value::Text(text));
        }
        if let Some(read) = node.as_local_variable_read_node() {
            return self.locals.get(constant_id_str(&read.name())).cloned();
        }
        if let Some(path) = constant_path_of(node) {
            let name = path.iter().filter(|part| !part.is_empty()).cloned().collect::<Vec<_>>().join("::");
            return Some(self.constants.get(&name).cloned().unwrap_or(Value::Constant(name)));
        }
        if let Some(parens) = node.as_parentheses_node() {
            let body: Vec<Node<'_>> = parens.body()?.as_statements_node()?.body().iter().collect();
            let [only] = body.as_slice() else { return None };
            return self.value(only);
        }
        if let Some(array) = node.as_array_node() {
            return array.elements().iter().map(|element| self.value(&element)).collect::<Option<_>>().map(Value::List);
        }
        if let Some(hash) = node.as_hash_node() {
            return hash
                .elements()
                .iter()
                .map(|element| {
                    let pair = element.as_assoc_node()?;
                    Some((self.value(&pair.key())?, self.value(&pair.value())?))
                })
                .collect::<Option<_>>()
                .map(Value::Hash);
        }
        if let Some(string) = node.as_interpolated_string_node() {
            let mut out = String::new();
            for part in string.parts().iter() {
                out.push_str(&match part.as_embedded_statements_node() {
                    Some(embedded) => {
                        let body: Vec<Node<'_>> = embedded.statements()?.body().iter().collect();
                        let [only] = body.as_slice() else { return None };
                        match self.value(only)? {
                            Value::Text(text) | Value::Constant(text) => text,
                            _ => return None,
                        }
                    }
                    None => string_value(&part)?,
                });
            }
            return Some(Value::Text(out));
        }
        self.call(&node.as_call_node()?)
    }

    fn call(&self, call: &ruby_prism::CallNode<'_>) -> Option<Value> {
        if call.block().is_some() || call.is_safe_navigation() {
            return None;
        }
        let method = constant_id_str(&call.name());
        let args: Vec<Node<'_>> = call.arguments().map(|args| args.arguments().iter().collect()).unwrap_or_default();
        let text = |value: String| Some(Value::Text(value));
        let Some(receiver) = call.receiver() else {
            return match (method, args.as_slice()) {
                ("__dir__", []) => text(self.here.clone()),
                ("Pathname", [path]) => self.text(path).and_then(text),
                _ => None,
            };
        };
        if let Some(path) = constant_path_of(&receiver) {
            let name = path.iter().filter(|part| !part.is_empty()).cloned().collect::<Vec<_>>().join("::");
            match (name.as_str(), method, args.as_slice()) {
                ("Rails", "root", []) => return text(ROOT.to_string()),
                ("Rails", "autoloaders", []) => return Some(Value::Loaders),
                ("Pathname", "new", [path]) => return self.text(path).and_then(text),
                ("File", "join", [_, ..]) => {
                    return args.iter().map(|arg| self.text(arg)).collect::<Option<Vec<_>>>().and_then(|parts| text(parts.join("/")));
                }
                ("File", "expand_path", [path]) => return self.text(path).and_then(text),
                ("File", "expand_path", [path, base]) => return joined(&self.text(base)?, &self.text(path)?).map(Value::Text),
                _ => {}
            }
        }
        match (self.value(&receiver)?, method, args.as_slice()) {
            (Value::Loaders, "main" | "once", []) => Some(Value::Loader),
            (value, "freeze" | "dup" | "itself", []) => Some(value),
            (Value::Constant(name), "name" | "to_s", []) => text(name),
            (Value::Text(value), "to_s" | "to_str" | "to_path" | "to_sym" | "name" | "cleanpath", []) => text(value),
            (Value::Text(value), "underscore", []) => text(crate::naming::underscore(&value)),
            (Value::Text(value), "downcase", []) => text(value.to_lowercase()),
            (Value::Text(value), "camelize", []) => text(crate::naming::camelize_path(&value)),
            (Value::Text(value), "constantize" | "safe_constantize", []) => Some(Value::Constant(value.trim_start_matches("::").to_string())),
            (Value::Text(value), "/", [part]) => joined(&value, &self.text(part)?).map(Value::Text),
            (Value::Text(value), "join", [_, ..]) => {
                args.iter().try_fold(value, |path, part| joined(&path, &self.text(part)?)).map(Value::Text)
            }
            (Value::Text(value), "+", [part]) => {
                let part = self.text(part)?;
                // Not `Pathname#+`, which puts the separator in.
                if value == ROOT && !part.starts_with('/') { joined(&value, &part).map(Value::Text) } else { text(value + &part) }
            }
            (Value::List(mut values), "+", [more]) => match self.value(more)? {
                Value::List(more) => {
                    values.extend(more);
                    Some(Value::List(values))
                }
                _ => None,
            },
            _ => None,
        }
    }
}

/// `Pathname#join` of a relative part; an absolute one replaces the path.
fn joined(path: &str, part: &str) -> Option<String> {
    (!part.starts_with('~')).then(|| if part.starts_with('/') { part.to_string() } else { format!("{path}/{part}") })
}

/// `path` relative to the app, `None` for one outside it. Zeitwerk expands
/// a relative path from the working directory, which is the app's root.
fn app_relative(path: &str) -> Option<String> {
    let relative = match path.strip_prefix(ROOT) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.trim_start_matches('/'),
        Some(_) => return None,
        None if path.starts_with('/') || path.starts_with('~') || path.is_empty() => return None,
        None => path,
    };
    let clean = normalized(Path::new(relative));
    if clean.components().any(|part| matches!(part, Component::ParentDir)) {
        return None;
    }
    Some(clean.to_str()?.to_string())
}

fn written_locals(node: &Node<'_>) -> HashSet<String> {
    struct Writes(HashSet<String>);
    impl<'pr> ruby_prism::Visit<'pr> for Writes {
        fn visit_leaf_node_enter(&mut self, node: Node<'pr>) {
            if let Some(target) = node.as_local_variable_target_node() {
                self.0.insert(constant_id_str(&target.name()).to_string());
            }
        }
        fn visit_branch_node_enter(&mut self, node: Node<'pr>) {
            let written = node
                .as_local_variable_write_node()
                .map(|write| write.name())
                .or_else(|| node.as_local_variable_or_write_node().map(|write| write.name()))
                .or_else(|| node.as_local_variable_and_write_node().map(|write| write.name()))
                .or_else(|| node.as_local_variable_operator_write_node().map(|write| write.name()));
            self.0.extend(written.map(|name| constant_id_str(&name).to_string()));
        }
    }
    let mut writes = Writes(HashSet::default());
    ruby_prism::Visit::visit(&mut writes, node);
    writes.0
}

/// The names of a block's plain parameters.
fn parameters(block: &ruby_prism::BlockNode<'_>) -> Option<Vec<String>> {
    let params = block.parameters()?.as_block_parameters_node()?.parameters()?;
    if !params.optionals().is_empty() || params.rest().is_some() || !params.posts().is_empty() || !params.keywords().is_empty() {
        return None;
    }
    params.requireds().iter().map(|param| Some(constant_id_str(&param.as_required_parameter_node()?.name()).to_string())).collect()
}

impl AutoloadSetup {
    /// The directory itself: one below a collapsed directory still names a namespace.
    fn collapses(&self, dir: &Path, path: &Path) -> bool {
        path.strip_prefix(dir).ok().and_then(Path::to_str).is_some_and(|path| self.collapsed.iter().any(|pattern| super::path_glob::names(pattern, path)))
    }

    /// Does an `ignore` cover `file`? Not one of a directory above the file's own root: Zeitwerk stops at a root.
    fn ignores(&self, dir: &Path, roots: &[AutoloadRoot], file: &Path) -> bool {
        let depth = |path: &Path| path.strip_prefix(dir).map_or(0, |rel| rel.components().count());
        let root = roots.iter().filter(|root| file.starts_with(&root.dir)).map(|root| depth(&root.dir)).max().unwrap_or(1);
        file.strip_prefix(dir)
            .ok()
            .and_then(Path::to_str)
            .is_some_and(|path| self.ignored.iter().any(|pattern| super::path_glob::covers_from(pattern, path, root)))
    }

    /// Is `name` a pushed directory's namespace, or one around it?
    pub(super) fn names_under(&self, name: &str) -> bool {
        self.pushed.iter().filter_map(|(_, namespace)| namespace.as_deref()).any(|namespace| {
            namespace.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
        })
    }

    /// The pushed directories no other walk of the app's files reaches.
    pub(super) fn support_roots(&self, app_roots: &[PathBuf]) -> Vec<String> {
        self.pushed
            .iter()
            .map(|(path, _)| path)
            .filter(|path| {
                !path.starts_with("lib") && !path.starts_with("extras")
                    && !app_roots.iter().filter_map(|root| path.strip_prefix(root).ok()).any(|rel| {
                        // Not the views, whose walk reads templates.
                        !rel.starts_with("views") && !rel.starts_with("assets") && !rel.starts_with("javascript")
                    })
            })
            .map(|path| path.display().to_string())
            .collect()
    }

    /// The ignored files of `roots` that nothing requires. Ruby still loads a required one.
    pub(super) fn hidden<V: Vfs + ?Sized>(&self, vfs: &V, dir: &Path, roots: &[AutoloadRoot]) -> HashSet<PathBuf> {
        if self.ignored.is_empty() {
            return HashSet::default();
        }
        let mut dirs: Vec<PathBuf> = roots.iter().map(|root| root.dir.clone()).collect();
        dirs.extend([dir.join("lib"), dir.join("extras")]);
        let ignored = |file: &Path| self.ignores(dir, roots, file);
        let files = dirs.iter().filter(|dir| vfs.is_dir(dir)).flat_map(|dir| super::app::read_rb_files(vfs, dir).unwrap_or_default());
        let (hidden, kept): (Vec<PathBuf>, Vec<PathBuf>) = files.partition(|file| ignored(file));
        let mut required: HashSet<PathBuf> = boot_loaded(vfs, dir);
        required.extend(super::app::required_ignored_lib_files(vfs, dir, kept, &ignored));
        hidden.into_iter().filter(|file| !required.contains(file)).collect()
    }

    /// Report each file under a pushed namespace that does not define the
    /// constant its path names, where Rails' eager load stops, and answer
    /// the namespaces its directories make (`Billing::Tax` of
    /// `app/billing/tax/rate.rb`), which no file defines.
    pub(super) fn check_names<V: Vfs + ?Sized>(&self, vfs: &V, dir: &Path, roots: &[AutoloadRoot]) -> Vec<String> {
        let mut implicit: Vec<String> = Vec::new();
        let mut defined: HashSet<String> = HashSet::default();
        for (pushed, namespace) in &self.pushed {
            let Some(namespace) = namespace else { continue };
            for file in super::app::read_rb_files(vfs, &dir.join(pushed)).unwrap_or_default() {
                // Not a file `ignore` takes and the boot requires: nothing names it by its path.
                if self.ignores(dir, roots, &file) {
                    continue;
                }
                let Some(name) = self.name_of(roots, dir, &file).filter(|name| name.starts_with(&format!("{namespace}::"))) else { continue };
                let written = defined_constants(vfs, std::slice::from_ref(&file));
                if !self.renamed && !written.contains(&name) {
                    let path = file.display().to_string();
                    let id = super::sources::register(&path, &vfs.read_to_string(&file).unwrap_or_default());
                    let mut found: Vec<&String> = written.iter().collect();
                    found.sort();
                    let found = found.first().map_or("nothing".to_string(), |name| format!("`{name}`"));
                    super::prism::push(Diagnostic::unsupported(
                        crate::span::Span { file: id, start: 0, end: 0 },
                        None,
                        "Rails.autoloaders",
                        format!(
                            "Rails stops here: `push_dir` puts `{}` under `{namespace}`, so this file has to define `{name}`, and it defines {found}",
                            pushed.display()
                        ),
                    ));
                }
                defined.extend(written);
                let parts: Vec<&str> = name[namespace.len() + 2..].split("::").collect();
                for end in 1..parts.len() {
                    let outer = format!("{namespace}::{}", parts[..end].join("::"));
                    if !implicit.contains(&outer) {
                        implicit.push(outer);
                    }
                }
            }
        }
        implicit.retain(|name| !defined.contains(name));
        implicit
    }

    /// The constant Rails' autoloader names `file` for: by its path under
    /// the innermost root, in that root's namespace.
    pub(super) fn name_of(&self, roots: &[AutoloadRoot], dir: &Path, file: &Path) -> Option<String> {
        let (root, rel) = roots
            .iter()
            .filter_map(|root| file.strip_prefix(&root.dir).ok().map(|rel| (root, rel)))
            .min_by_key(|(_, rel)| rel.components().count())?;
        let mut at = root.dir.clone();
        let mut kept = PathBuf::new();
        for part in rel.components() {
            at.push(part);
            if at == file || !self.collapses(dir, &at) || self.renamed {
                kept.push(part);
            }
        }
        let name = crate::naming::camelize_path(kept.to_str()?.strip_suffix(".rb")?);
        Some(match &root.namespace {
            Some(namespace) => format!("{namespace}::{name}"),
            None => name,
        })
    }
}

/// The module a directory under a pushed namespace makes, which no file
/// defines.
pub(super) fn implicit_module(name: &str) -> crate::dialect::LibraryClass {
    crate::dialect::LibraryClass {
        ran: Default::default(),
        name: crate::ident::ClassId(crate::ident::Symbol::from(name)),
        is_module: true,
        parent: None,
        parent_span: Default::default(),
        includes: Vec::new(),
        include_spans: Vec::new(),
        include_statements: Vec::new(),
        methods: Vec::new(),
        nullable_columns: Vec::new(),
        unopened_name_segments: Vec::new(),
        origin: None,
        constants: Vec::new(),
        conditional_definitions: Vec::new(),
        unknown_calls: Vec::new(),
    }
}
