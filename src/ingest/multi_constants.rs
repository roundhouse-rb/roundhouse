//! `A, B = x, y` with constant targets in a class or module body.

use std::rc::Rc;

use crate::det::{HashMap, HashSet};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol, VarId};
use crate::ingest::prism_api::PrismLocation;
use crate::span::Span;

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
    arrays: HashSet<String>,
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

struct Targets<'a> {
    lefts: Vec<ruby_prism::Node<'a>>,
    rest: Option<ruby_prism::Node<'a>>,
    rights: Vec<ruby_prism::Node<'a>>,
}

#[derive(Clone, Copy)]
enum Slot {
    Left { at: usize },
    Rest { lefts: usize, rights: usize },
    Right { lefts: usize, rights: usize, at: usize },
}

enum Held<'a> {
    Element(ruby_prism::Node<'a>),
    List(Vec<Held<'a>>),
    Nil,
    Part(Rc<ruby_prism::Node<'a>>, Vec<Slot>),
}

fn array_elements<'a>(node: &ruby_prism::Node<'a>) -> Option<Vec<ruby_prism::Node<'a>>> {
    let elements: Vec<_> = node.as_array_node()?.elements().iter().collect();
    (!elements.iter().any(|element| element.as_splat_node().is_some())).then_some(elements)
}

// Not a call: what one answers may convert by `to_ary`.
fn is_scalar(node: &ruby_prism::Node<'_>) -> bool {
    node.as_integer_node().is_some()
        || node.as_float_node().is_some()
        || node.as_string_node().is_some()
        || node.as_symbol_node().is_some()
        || node.as_true_node().is_some()
        || node.as_false_node().is_some()
        || node.as_nil_node().is_some()
        || node.as_hash_node().is_some()
}

impl<'a> Targets<'a> {
    fn of_write(write: &ruby_prism::MultiWriteNode<'a>) -> Self {
        Self { lefts: write.lefts().iter().collect(), rest: write.rest(), rights: write.rights().iter().collect() }
    }

    fn of_group(group: &ruby_prism::MultiTargetNode<'a>) -> Self {
        Self { lefts: group.lefts().iter().collect(), rest: group.rest(), rights: group.rights().iter().collect() }
    }

    fn bind(self, value: Held<'a>, out: &mut Vec<(ruby_prism::Node<'a>, Held<'a>)>, dropped: &mut Vec<Held<'a>>) -> Option<()> {
        let (lefts, rights) = (self.lefts.len(), self.rights.len());
        let elements = match value {
            Held::List(items) => Ok(items),
            Held::Nil => Ok(vec![Held::Nil]),
            Held::Element(node) => match array_elements(&node) {
                Some(elements) => Ok(elements.into_iter().map(Held::Element).collect()),
                None if is_scalar(&node) => Ok(vec![Held::Element(node)]),
                None => Err((Rc::new(node), Vec::new())),
            },
            Held::Part(node, slots) => Err((node, slots)),
        };
        let (mut elements, part) = match elements {
            Ok(items) => (items.into_iter(), None),
            Err(part) => (Vec::new().into_iter(), Some(part)),
        };
        let gathered = elements.len().saturating_sub(lefts + rights);
        let slot = |slot: Slot| part.as_ref().map(|(node, slots)| Held::Part(node.clone(), slots.iter().copied().chain([slot]).collect()));
        for (at, target) in self.lefts.into_iter().enumerate() {
            let held = slot(Slot::Left { at }).unwrap_or_else(|| elements.next().unwrap_or(Held::Nil));
            bind_one(target, held, out, dropped)?;
        }
        if let Some(splat) = self.rest.as_ref().and_then(|rest| rest.as_splat_node()) {
            let held = slot(Slot::Rest { lefts, rights }).unwrap_or_else(|| Held::List(elements.by_ref().take(gathered).collect()));
            match splat.expression() {
                Some(target) => bind_one(target, held, out, dropped)?,
                None => dropped.push(held),
            }
        }
        for (at, target) in self.rights.into_iter().enumerate() {
            let held = slot(Slot::Right { lefts, rights, at }).unwrap_or_else(|| elements.next().unwrap_or(Held::Nil));
            bind_one(target, held, out, dropped)?;
        }
        dropped.extend(elements);
        Some(())
    }
}

fn bind_one<'a>(
    target: ruby_prism::Node<'a>,
    held: Held<'a>,
    out: &mut Vec<(ruby_prism::Node<'a>, Held<'a>)>,
    dropped: &mut Vec<Held<'a>>,
) -> Option<()> {
    if let Some(group) = target.as_multi_target_node() {
        return Targets::of_group(&group).bind(held, out, dropped);
    }
    target.as_constant_target_node()?;
    out.push((target, held));
    Some(())
}

pub(super) fn names_constant(write: &ruby_prism::MultiWriteNode<'_>) -> bool {
    fn any(targets: Targets<'_>) -> bool {
        let rest = targets.rest.and_then(|rest| rest.as_splat_node()).and_then(|splat| splat.expression());
        targets.lefts.into_iter().chain(rest).chain(targets.rights).any(|target| {
            target.as_constant_target_node().is_some()
                || target.as_constant_path_target_node().is_some()
                || target.as_multi_target_node().is_some_and(|group| any(Targets::of_group(&group)))
        })
    }
    any(Targets::of_write(write))
}

fn forget_arrays(targets: Targets<'_>, arrays: &mut HashSet<String>) {
    let rest = targets.rest.and_then(|rest| rest.as_splat_node()).and_then(|splat| splat.expression());
    for target in targets.lefts.into_iter().chain(rest).chain(targets.rights) {
        if let Some(constant) = target.as_constant_target_node() {
            arrays.remove(constant_id_str(&constant.name()));
        } else if let Some(group) = target.as_multi_target_node() {
            forget_arrays(Targets::of_group(&group), arrays);
        }
    }
}

// Not the parenthesis: the ingested value's span starts inside `(2..3)`.
fn value_starts(node: &ruby_prism::Node<'_>, out: &mut Vec<u32>) {
    out.push(node.location().start_offset() as u32);
    if let Some(body) = node.as_parentheses_node().and_then(|parens| parens.body()).and_then(|body| body.as_statements_node())
        && let [inner] = body.body().iter().collect::<Vec<_>>().as_slice()
    {
        value_starts(inner, out);
    }
}

fn takes_apart(write: &ruby_prism::MultiWriteNode<'_>) -> bool {
    write.rest().is_some() || write.lefts().iter().any(|left| left.as_multi_target_node().is_some())
}

pub(crate) fn element_targets(write: &ruby_prism::MultiWriteNode<'_>) -> Vec<(u32, u32)> {
    let mut bound = Vec::new();
    if !takes_apart(write) || Targets::of_write(write).bind(Held::Element(write.value()), &mut bound, &mut Vec::new()).is_none() {
        return Vec::new();
    }
    bound
        .iter()
        .flat_map(|(target, held)| {
            let mut starts = Vec::new();
            if let Held::Element(node) = held {
                value_starts(node, &mut starts);
            }
            let end = target.location().end_offset() as u32;
            starts.into_iter().map(move |start| (start, end))
        })
        .collect()
}

// Not the source as written: Rubydex v0.4.2 declares only the targets ahead of a splat and outside a group (`visit_multi_write_node`).
pub(crate) fn flat_targets(text: &str) -> Option<String> {
    let may_have = text.lines().any(|line| {
        let ahead = line.split('=').next().unwrap_or_default();
        (ahead.len() < line.len() || ahead.trim_end().ends_with(',')) && ahead.contains(['*', '(', ')']) && ahead.contains(|c: char| c.is_ascii_uppercase())
    });
    if !may_have {
        return None;
    }
    struct Blanks<'t> {
        text: &'t [u8],
        at: Vec<usize>,
    }
    impl Blanks<'_> {
        fn comma_after(&mut self, from: usize) {
            let next = (from..self.text.len()).find(|&i| !self.text[i].is_ascii_whitespace() && self.text[i] != b')');
            self.at.extend(next.filter(|&i| self.text[i] == b','));
        }
        fn targets(&mut self, targets: Targets<'_>) {
            if let Some(rest) = &targets.rest {
                let (start, end) = (rest.location().start_offset(), rest.location().end_offset());
                match rest.as_splat_node().map(|splat| splat.expression()) {
                    Some(Some(_)) => self.at.push(start),
                    Some(None) => {
                        self.at.push(start);
                        self.comma_after(end);
                    }
                    None => self.comma_after(end),
                }
            }
            let rest = targets.rest.and_then(|rest| rest.as_splat_node()).and_then(|splat| splat.expression());
            for target in targets.lefts.into_iter().chain(rest).chain(targets.rights) {
                if let Some(group) = target.as_multi_target_node() {
                    let parens = group.lparen_loc().into_iter().chain(group.rparen_loc());
                    self.at.extend(parens.map(|paren| paren.start_offset()));
                    self.targets(Targets::of_group(&group));
                }
            }
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Blanks<'_> {
        fn visit_multi_write_node(&mut self, node: &ruby_prism::MultiWriteNode<'pr>) {
            if takes_apart(node) && names_constant(node) {
                self.targets(Targets::of_write(node));
            }
            ruby_prism::visit_multi_write_node(self, node);
        }
    }
    let parsed = ruby_prism::parse(text.as_bytes());
    if parsed.errors().next().is_some() {
        return None;
    }
    let mut blanks = Blanks { text: text.as_bytes(), at: Vec::new() };
    ruby_prism::Visit::visit(&mut blanks, &parsed.node());
    if blanks.at.is_empty() {
        return None;
    }
    let mut flat = text.as_bytes().to_vec();
    blanks.at.iter().for_each(|&at| flat[at] = b' ');
    String::from_utf8(flat).ok()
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
                let name = constant_id_str(&write.name());
                let value = write.value();
                let unfrozen = value.as_call_node().filter(|call| call.name().as_slice() == b"freeze" && call.arguments().is_none()).and_then(|call| call.receiver());
                if unfrozen.unwrap_or(value).as_array_node().is_some() && !side.constants.contains_key(name) {
                    side.arrays.insert(name.to_string());
                } else {
                    side.arrays.remove(name);
                }
                define(&mut side.constants, name, &write.value());
            }
            for (name, value) in pairs(statement).unwrap_or_default() {
                define(&mut side.constants, &name, &value);
            }
            if let Some(write) = statement.as_multi_write_node() {
                forget_arrays(Targets::of_write(&write), &mut side.arrays);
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
        // A body local is not written with the constant: [`ClassSide::local_multi_write`] is for that.
        Mentions::of(element).outer_local || self.may_look_at(element, targets)
    }

    fn may_look_at(&self, element: &ruby_prism::Node<'_>, targets: &[String]) -> bool {
        let start = Mentions::of(element);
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

    /// [`Self::constant_multi_write`] for values that read the body's locals, whose writes go with each constant (fugit's
    /// `INFLA_KEYS, NON_INFLA_KEYS = kes.select { … }, kes.select { … }`).
    pub(super) fn local_multi_write<'a>(&self, stmt: &ruby_prism::Node<'a>) -> Option<Vec<(Symbol, ruby_prism::Node<'a>)>> {
        let (names, elements): (Vec<String>, Vec<ruby_prism::Node<'a>>) = pairs(stmt)?.into_iter().unzip();
        if elements.iter().any(|element| self.may_look_at(element, &names)) {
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

    pub(super) fn destructured_constants(&self, stmt: &ruby_prism::Node<'_>, file: &str) -> IngestResult<Option<Vec<(Symbol, Expr)>>> {
        let Some(write) = stmt.as_multi_write_node().filter(|write| takes_apart(write) && names_constant(write)) else { return Ok(None) };
        let (mut bound, mut dropped) = (Vec::new(), Vec::new());
        let refuse = |why: &str| {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(super::util::node_span(stmt, file), None, "multiple assignment", why));
            Ok(Some(Vec::new()))
        };
        if Targets::of_write(&write).bind(Held::Element(write.value()), &mut bound, &mut dropped).is_none() {
            return refuse("it writes a constant beside a target that is not a bare constant, so none of its constants is written");
        }
        let names: Vec<String> =
            bound.iter().filter_map(|(target, _)| target.as_constant_target_node()).map(|target| constant_id_str(&target.name()).to_string()).collect();
        if !bound.iter().all(|(_, held)| self.settled(held, &names)) || !dropped.iter().all(|held| self.inert(held, &names, &bound)) {
            return refuse("its value may read the constants it writes, or runs code no constant holds the answer of, so none of them is written");
        }
        let mut out = Vec::with_capacity(bound.len());
        for (name, (target, held)) in names.iter().zip(&bound) {
            // Not the value's span: a constant's declaration is the last name written before its value's start.
            let end = target.location().end_offset() as u32;
            let span = Span { start: end, end, ..super::util::node_span(target, file) };
            out.push((Symbol::from(name.as_str()), self.written(held, span, file)?));
        }
        Ok(Some(out))
    }

    fn settled(&self, held: &Held<'_>, names: &[String]) -> bool {
        match held {
            Held::Element(node) => self.inert_value(node, names) || !self.may_observe(node, names),
            Held::Part(node, _) => self.inert_value(node, names) || !self.may_observe(node, names),
            Held::List(items) => items.iter().all(|item| self.settled(item, names)),
            Held::Nil => true,
        }
    }

    // Not `settled`: Ruby evaluates an element no target takes all the same.
    fn inert(&self, held: &Held<'_>, names: &[String], bound: &[(ruby_prism::Node<'_>, Held<'_>)]) -> bool {
        fn reads(held: &Held<'_>, value: &Rc<ruby_prism::Node<'_>>) -> bool {
            match held {
                Held::Part(node, _) => std::ptr::eq(Rc::as_ptr(node).cast::<u8>(), Rc::as_ptr(value).cast::<u8>()),
                Held::List(items) => items.iter().any(|item| reads(item, value)),
                Held::Element(_) | Held::Nil => false,
            }
        }
        match held {
            Held::Element(node) => self.inert_value(node, names),
            Held::List(items) => items.iter().all(|item| self.inert(item, names, bound)),
            Held::Part(node, _) => self.inert_value(node, names) || bound.iter().any(|(_, held)| reads(held, node)),
            Held::Nil => true,
        }
    }

    fn written(&self, held: &Held<'_>, span: Span, file: &str) -> IngestResult<Expr> {
        let new = |node: ExprNode| Expr::new(span, node);
        let (node, slots) = match held {
            Held::Element(node) => return ingest_expr(node, file),
            Held::Nil => return Ok(new(ExprNode::Lit { value: Literal::Nil })),
            Held::List(items) => {
                let elements = items.iter().map(|item| self.written(item, span, file)).collect::<IngestResult<Vec<Expr>>>()?;
                return Ok(new(ExprNode::Array { elements, style: Default::default() }));
            }
            Held::Part(node, slots) => (node, slots),
        };
        let value = ingest_expr(node, file)?;
        let send = |recv: Expr, method: &str, args: Vec<Expr>| {
            let parenthesized = !args.is_empty() && !matches!(method, "<" | "-");
            new(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized })
        };
        let int = |value: i64| new(ExprNode::Lit { value: Literal::Int { value } });
        let mut exprs = Vec::new();
        let is_array = node.as_constant_read_node().is_some_and(|read| self.arrays.contains(constant_id_str(&read.name())));
        let mut at = value;
        for (level, slot) in slots.iter().enumerate() {
            if level > 0 || !is_array {
                let local = |stem: &str| Symbol::from(format!("__rh_{stem}_{level}"));
                let read = |name: &Symbol| new(ExprNode::Var { id: VarId(0), name: name.clone() });
                let (whole, converted, array) = (local("multi"), local("converted"), local("array"));
                let mut assign = |name: &Symbol, value: Expr| {
                    exprs.push(new(ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value }));
                };
                assign(&whole, at);
                // Not an indexed constant read: the source did not write this `Array`.
                let array_class = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Array")] });
                assign(&converted, send(array_class, "try_convert", vec![read(&whole)]));
                assign(&array, new(ExprNode::If {
                    cond: send(read(&converted), "nil?", Vec::new()),
                    then_branch: new(ExprNode::Array { elements: vec![read(&whole)], style: Default::default() }),
                    else_branch: read(&converted),
                }));
                at = read(&array);
            }
            let short = |lefts: usize, rights: usize| send(send(at.clone(), "length", Vec::new()), "<", vec![int((lefts + rights) as i64)]);
            at = match *slot {
                Slot::Left { at: index } => send(at, "[]", vec![int(index as i64)]),
                Slot::Rest { lefts, rights: 0 } => send(at, "drop", vec![int(lefts as i64)]),
                Slot::Rest { lefts, rights } => {
                    let count = new(ExprNode::If {
                        cond: short(lefts, rights),
                        then_branch: int(0),
                        else_branch: send(send(at.clone(), "length", Vec::new()), "-", vec![int((lefts + rights) as i64)]),
                    });
                    send(send(at, "drop", vec![int(lefts as i64)]), "take", vec![count])
                }
                Slot::Right { lefts: 0, rights: 1, .. } => send(at, "[]", vec![int(-1)]),
                Slot::Right { lefts, rights, at: index } => new(ExprNode::If {
                    cond: short(lefts, rights),
                    then_branch: send(at.clone(), "[]", vec![int((lefts + index) as i64)]),
                    else_branch: send(at, "[]", vec![int(index as i64 - rights as i64)]),
                }),
            };
        }
        if exprs.is_empty() {
            return Ok(Expr::new(span, *at.node));
        }
        exprs.push(at);
        Ok(new(ExprNode::Seq { exprs }))
    }

    /// The constants of a multiple assignment as one constant write per target, for
    /// a body kept as expressions (a model's, a controller's).
    pub(super) fn constant_writes(&self, stmt: &ruby_prism::Node<'_>, file: &str) -> IngestResult<Option<Vec<Expr>>> {
        let writes = match self.constant_multi_write(stmt) {
            Some(writes) => writes.into_iter().map(|(name, value)| Ok((name, ingest_expr(&value, file)?))).collect::<IngestResult<Vec<_>>>()?,
            None => match self.destructured_constants(stmt, file)? {
                Some(writes) => writes,
                None => return Ok(None),
            },
        };
        let assign = |(name, value): (Symbol, Expr)| Expr::new(value.span, ExprNode::Assign { target: LValue::Const { path: vec![name] }, value });
        Ok(Some(writes.into_iter().map(assign).collect()))
    }
}
