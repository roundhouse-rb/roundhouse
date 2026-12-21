//! `A, B = x, y` with constant targets in a class or module body.

use crate::det::HashMap;
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol};

use super::util::constant_id_str;
use super::{ingest_expr, IngestResult};

/// What a class or module body's own class-side methods and constants read
/// and call, for deciding whether a call made while the body runs could look
/// at a constant the body is about to write.
#[derive(Default)]
pub(super) struct ClassSide {
    /// The body's own name, without its namespaces.
    owner: String,
    methods: HashMap<String, Mentions>,
    constants: HashMap<String, Mentions>,
}

/// `Kernel` methods that run nothing of the app's but the block they are given, which is read with them.
/// A method of the body's own by one of these names is that one. `format` and `loop` are left out: a
/// superclass or a module it extends may well have its own.
const KERNEL: &[&str] = &["lambda", "proc", "sprintf", "Integer", "Float", "String", "Array", "Hash", "Rational", "raise"];

/// The name before a constant path's last: `X` of `X::A` and of `Y::X::A`.
fn path_parent(node: &ruby_prism::ConstantPathNode<'_>) -> Option<String> {
    let parent = node.parent()?;
    if let Some(read) = parent.as_constant_read_node() {
        return Some(constant_id_str(&read.name()).to_string());
    }
    // `self::A` reads the body's own, and so may a computed parent's.
    parent.as_constant_path_node().map_or(Some(String::new()), |path| path.name().map(|name| constant_id_str(&name).to_string()))
}

/// The names a piece of code mentions.
#[derive(Default)]
struct Mentions {
    /// Each constant read: its last name, and the name before it when it is a path (`X::A`).
    constants: Vec<(Option<String>, String)>,
    /// The constants among them that are handed on as they are, neither a call's receiver nor a path's
    /// parent: `Plan` in `[Plan].sum(&:size)`, whose methods run without being named on it.
    values: Vec<String>,
    /// Calls on no receiver or on `self`: the body's own class side.
    own_calls: Vec<String>,
    /// Calls on a constant, by its last name: `Plan.double` in `Plan` is its own class side too.
    constant_calls: Vec<(String, String)>,
    /// Whether it reads a local bound outside it, and the blocks this walk is inside of.
    outer_local: bool,
    blocks: u32,
    /// Code that could look at any constant, or that this walk cannot follow.
    opaque: bool,
}

impl Mentions {
    fn of(node: &ruby_prism::Node<'_>) -> Self {
        let mut mentions = Self::default();
        ruby_prism::Visit::visit(&mut mentions, node);
        mentions
    }
}

impl Mentions {
    /// The constant a call or a path stands on, which is read but not handed on; its last name. Nothing for another node.
    fn stands_on(&mut self, node: &ruby_prism::Node<'_>) -> Option<String> {
        if let Some(read) = node.as_constant_read_node() {
            let name = constant_id_str(&read.name()).to_string();
            self.constants.push((None, name.clone()));
            return Some(name);
        }
        let path = node.as_constant_path_node()?;
        let name = constant_id_str(&path.name()?).to_string();
        self.constants.push((path_parent(&path), name.clone()));
        if let Some(parent) = path.parent()
            && parent.as_self_node().is_none()
            && self.stands_on(&parent).is_none()
        {
            self.opaque = true;
        }
        Some(name)
    }
}

impl<'pr> ruby_prism::Visit<'pr> for Mentions {
    fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
        let name = self.stands_on(&node.as_node());
        self.values.extend(name);
    }
    fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
        match self.stands_on(&node.as_node()) {
            Some(name) => self.values.push(name),
            None => self.opaque = true,
        }
    }
    /// The class itself handed on (`[self].sum(&:size)`, `klass = self`): its methods run without being named on it.
    fn visit_self_node(&mut self, _: &ruby_prism::SelfNode<'pr>) {
        self.opaque = true;
    }
    /// Not the `self` of `def self.x`.
    fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
        if let Some(parameters) = node.parameters() {
            self.visit(&parameters.as_node());
        }
        if let Some(body) = node.body() {
            self.visit(&body);
        }
    }
    fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
        self.outer_local |= node.depth() >= self.blocks;
    }
    fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
        self.blocks += 1;
        ruby_prism::visit_block_node(self, node);
        self.blocks -= 1;
    }
    fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
        self.blocks += 1;
        ruby_prism::visit_lambda_node(self, node);
        self.blocks -= 1;
    }
    fn visit_defined_node(&mut self, _: &ruby_prism::DefinedNode<'pr>) {
        self.opaque = true;
    }
    fn visit_super_node(&mut self, _: &ruby_prism::SuperNode<'pr>) {
        self.opaque = true;
    }
    fn visit_forwarding_super_node(&mut self, _: &ruby_prism::ForwardingSuperNode<'pr>) {
        self.opaque = true;
    }
    fn visit_yield_node(&mut self, _: &ruby_prism::YieldNode<'pr>) {
        self.opaque = true;
    }
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let name = constant_id_str(&node.name());
        if name.starts_with("const")
            || matches!(
                name,
                "autoload?" | "autoload" | "binding" | "eval" | "module_eval" | "class_eval" | "instance_eval" | "class_exec" | "module_exec"
                    | "instance_exec" | "send" | "public_send" | "__send__" | "method" | "public_method" | "singleton_method" | "instance_method"
            )
        {
            self.opaque = true;
        }
        match node.receiver() {
            Some(receiver) if receiver.as_self_node().is_none() => match self.stands_on(&receiver) {
                Some(constant) => self.constant_calls.push((constant, name.to_string())),
                None => self.visit(&receiver),
            },
            _ => self.own_calls.push(name.to_string()),
        }
        if let Some(arguments) = node.arguments() {
            self.visit(&arguments.as_node());
        }
        if let Some(block) = node.block() {
            self.visit(&block);
        }
    }
}

fn define(names: &mut HashMap<String, Mentions>, name: &str, def: &ruby_prism::Node<'_>) {
    // A second definition of a name: which of the two a call reaches depends on where it stands.
    names.entry(name.to_string()).and_modify(|earlier| earlier.opaque = true).or_insert_with(|| Mentions::of(def));
}

/// `module_function` or `extend self`: the body's instance methods are its class side too.
fn shares_instance_methods(statement: &ruby_prism::Node<'_>) -> bool {
    statement.as_call_node().is_some_and(|call| match constant_id_str(&call.name()) {
        "module_function" => true,
        "extend" => call.arguments().is_some_and(|args| args.arguments().iter().any(|arg| arg.as_self_node().is_some())),
        _ => false,
    })
}

/// The names and values of `A, B = x, y`: each target a bare constant, the
/// value a list of as many elements.
fn pairs<'a>(stmt: &ruby_prism::Node<'a>) -> Option<Vec<(String, ruby_prism::Node<'a>)>> {
    let write = stmt.as_multi_write_node()?;
    if write.rest().is_some() || !write.rights().is_empty() {
        return None;
    }
    let names: Vec<String> = write
        .lefts()
        .iter()
        .map(|left| left.as_constant_target_node().map(|target| constant_id_str(&target.name()).to_string()))
        .collect::<Option<_>>()?;
    let elements: Vec<ruby_prism::Node<'a>> = write.value().as_array_node()?.elements().iter().collect();
    if elements.len() != names.len() || elements.iter().any(|element| element.as_splat_node().is_some()) {
        return None;
    }
    Some(names.into_iter().zip(elements).collect())
}

/// [`pairs`] for reading a constant's value off its literal
/// (`validates :title, length: { minimum: MIN }`), which the order of the
/// writes does not change as long as no element names a target.
pub(super) fn pairs_to_fold<'a>(stmt: &ruby_prism::Node<'a>) -> Option<Vec<(String, ruby_prism::Node<'a>)>> {
    pairs(stmt).filter(|pairs| {
        pairs.iter().all(|(_, value)| Mentions::of(value).constants.iter().all(|(_, read)| pairs.iter().all(|(name, _)| name != read)))
    })
}

impl ClassSide {
    pub(super) fn of(owner: &ClassId, statements: &[ruby_prism::Node<'_>]) -> Self {
        // Only a body with a multiple write asks.
        if !statements.iter().any(|statement| statement.as_multi_write_node().is_some()) {
            return Self::default();
        }
        let owner = owner.0.as_str();
        let mut side = Self { owner: owner.rsplit("::").next().unwrap_or(owner).to_string(), ..Self::default() };
        let shared = statements.iter().any(shares_instance_methods);
        for statement in statements {
            if let Some(def) = statement.as_def_node() {
                let on_self = def.receiver().map_or(shared, |receiver| receiver.as_self_node().is_some());
                if on_self {
                    define(&mut side.methods, constant_id_str(&def.name()), statement);
                }
            }
            if let Some(singleton) = statement.as_singleton_class_node()
                && singleton.expression().as_self_node().is_some()
            {
                for inner in singleton.body().map(super::util::flatten_statements).unwrap_or_default() {
                    if let Some(def) = inner.as_def_node() {
                        define(&mut side.methods, constant_id_str(&def.name()), &inner);
                    }
                }
            }
            if let Some(write) = statement.as_constant_write_node() {
                define(&mut side.constants, constant_id_str(&write.name()), &write.value());
            }
            for (name, value) in pairs(statement).unwrap_or_default() {
                define(&mut side.constants, &name, &value);
            }
            // A class of its own can read a target by its bare name.
            let nested = statement.as_class_node().map(|class| class.name()).or_else(|| statement.as_module_node().map(|module| module.name()));
            if let Some(name) = nested {
                side.constants.insert(constant_id_str(&name).to_string(), Mentions { opaque: true, ..Mentions::default() });
            }
        }
        side
    }

    /// Whether evaluating `element` could look at one of `targets`: it, or
    /// a method or constant of this body it reaches, names one, asks about
    /// constants by reflection, hands this class on (`[self]`, `[Plan]`), or
    /// calls a method on it, as `self` or by its name (`Plan.double`), that
    /// this body does not define: a superclass's may read `self::A`. `new` is
    /// such a method, so no instance of this class is about either, whose
    /// methods could.
    /// A call on another class is not followed; it is taken not to come back
    /// to this one.
    fn may_observe(&self, element: &ruby_prism::Node<'_>, targets: &[String]) -> bool {
        let start = Mentions::of(element);
        // A body local is not written with the constant ([`constant_body_locals`] replays them for single writes only).
        if start.outer_local {
            return true;
        }
        let (mut read, mut called): (Vec<&str>, Vec<&str>) = Default::default();
        let mut pending = vec![&start];
        while let Some(mentions) = pending.pop() {
            if mentions.opaque || mentions.values.contains(&self.owner) {
                return true;
            }
            for (parent, name) in &mentions.constants {
                if !self.is_own(parent.as_deref()) {
                    continue;
                }
                if targets.contains(name) {
                    return true;
                }
                if let Some(value) = self.constants.get(name).filter(|_| !read.contains(&name.as_str())) {
                    read.push(name);
                    pending.push(value);
                }
            }
            let bare = mentions.own_calls.iter().map(|call| (call, KERNEL.contains(&call.as_str())));
            let by_name = mentions.constant_calls.iter().filter(|(class, _)| *class == self.owner).map(|(_, call)| (call, false));
            for (call, harmless) in bare.chain(by_name) {
                match self.methods.get(call) {
                    Some(_) if called.contains(&call.as_str()) => {}
                    Some(method) => {
                        called.push(call);
                        pending.push(method);
                    }
                    None if harmless => {}
                    None => return true,
                }
            }
        }
        false
    }

    /// `A, B = x, y` in a class or module body: each target a bare constant,
    /// the value a list of as many elements. Ruby evaluates every element
    /// before it assigns any target, so the pairs written one by one, in
    /// order, are the same writes as long as no element can observe a target:
    /// it runs no code ([`inert_value`]), or the code it runs neither names a
    /// target nor asks about constants ([`ClassSide::may_observe`]). Anything
    /// else (a splat, a nested target, a value array computed as a whole) is
    /// not this shape.
    ///
    /// Ported from Shopify/roundhouse-1, by Tobi Lütke.
    pub(super) fn constant_multi_write<'a>(&self, stmt: &ruby_prism::Node<'a>) -> Option<Vec<(Symbol, ruby_prism::Node<'a>)>> {
        let (names, elements): (Vec<String>, Vec<ruby_prism::Node<'a>>) = pairs(stmt)?.into_iter().unzip();
        if !elements.iter().all(|element| self.inert_value(element, &names) || !self.may_observe(element, &names)) {
            return None;
        }
        Some(names.into_iter().map(Symbol::from).zip(elements).collect())
    }

    /// A value whose evaluation runs no method of the app's: a literal, an
    /// array or hash of them, `.freeze` of one, or a constant read naming
    /// none of `targets`. A method call could look at a target
    /// (`const_defined?(:A)`) before Ruby has assigned any.
    fn inert_value(&self, node: &ruby_prism::Node<'_>, targets: &[String]) -> bool {
        let names_target = |name: &ruby_prism::ConstantId<'_>| targets.iter().any(|t| t == constant_id_str(name));
        if node.as_integer_node().is_some()
            || node.as_float_node().is_some()
            || node.as_rational_node().is_some()
            || node.as_imaginary_node().is_some()
            || node.as_string_node().is_some()
            || node.as_symbol_node().is_some()
            || node.as_nil_node().is_some()
            || node.as_true_node().is_some()
            || node.as_false_node().is_some()
        {
            return true;
        }
        if let Some(read) = node.as_constant_read_node() {
            return !names_target(&read.name());
        }
        if let Some(path) = node.as_constant_path_node() {
            return !self.path_names_target(&path, targets) && path.parent().is_none_or(|parent| self.inert_value(&parent, targets));
        }
        if let Some(array) = node.as_array_node() {
            return array.elements().iter().all(|e| self.inert_value(&e, targets));
        }
        if let Some(hash) = node.as_hash_node() {
            return hash.elements().iter().all(|e| {
                e.as_assoc_node().is_some_and(|pair| self.inert_value(&pair.key(), targets) && self.inert_value(&pair.value(), targets))
            });
        }
        node.as_call_node().is_some_and(|call| {
            constant_id_str(&call.name()) == "freeze"
                && call.arguments().is_none()
                && call.block().is_none()
                && call.receiver().is_some_and(|r| self.inert_value(&r, targets))
        })
    }

    /// Whether a constant read may be of this body's: a bare name, and a
    /// path only through this body's own name. `Other::LIMIT` beside a
    /// target `LIMIT` is another constant.
    fn is_own(&self, parent: Option<&str>) -> bool {
        parent.is_none_or(|parent| parent.is_empty() || parent == self.owner)
    }

    fn path_names_target(&self, path: &ruby_prism::ConstantPathNode<'_>, targets: &[String]) -> bool {
        path.name()
            .is_none_or(|name| self.is_own(path_parent(path).as_deref()) && targets.iter().any(|target| target == constant_id_str(&name)))
    }

    /// [`Self::constant_multi_write`] as one constant write per target, for
    /// a body kept as expressions (a model's, a controller's).
    pub(super) fn constant_writes(&self, stmt: &ruby_prism::Node<'_>, file: &str) -> IngestResult<Option<Vec<Expr>>> {
        let Some(writes) = self.constant_multi_write(stmt) else { return Ok(None) };
        writes
            .into_iter()
            .map(|(name, value)| {
                let value = ingest_expr(&value, file)?;
                Ok(Expr::new(value.span, ExprNode::Assign { target: LValue::Const { path: vec![name] }, value }))
            })
            .collect::<IngestResult<Vec<Expr>>>()
            .map(Some)
    }
}
