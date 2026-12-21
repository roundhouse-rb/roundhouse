//! Whether a call's positional arguments fit the method the emitted Ruby defines.

use super::{Class, HashMap, HashSet, Index};

/// The positional arguments a `def` takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Formals {
    required: usize,
    /// `None` with a rest parameter.
    most: Option<usize>,
    /// Takes keywords, so a call's `key: value` pairs are no positional Hash.
    keywords: bool,
}

/// What each name of one side of a class takes: one entry per definition
/// (a runtime file and its overlay may both hold one), `None` for one that
/// does not say (`attr_reader`, `alias`, `define_method`).
pub(super) type Signatures = HashMap<String, Vec<Option<Formals>>>;

/// The arguments a call passes.
#[derive(Clone, Copy)]
pub(super) struct Given {
    positional: usize,
    /// Ends in `key: value` pairs.
    pairs: bool,
}

impl Formals {
    pub(super) fn of(def: &ruby_prism::DefNode<'_>) -> Option<Self> {
        let Some(params) = def.parameters() else {
            return Some(Formals { required: 0, most: Some(0), keywords: false });
        };
        // `...` takes anything.
        if params.keyword_rest().is_some_and(|k| k.as_forwarding_parameter_node().is_some()) {
            return None;
        }
        let required = params.requireds().iter().count() + params.posts().iter().count();
        Some(Formals {
            required,
            most: params.rest().is_none().then(|| required + params.optionals().iter().count()),
            keywords: params.keywords().iter().next().is_some() || params.keyword_rest().is_some(),
        })
    }

    fn takes(&self, given: Given) -> bool {
        let count = given.positional + usize::from(given.pairs && !self.keywords);
        count >= self.required && self.most.is_none_or(|most| count <= most)
    }

    fn spelled(&self) -> String {
        match self.most {
            Some(most) if most == self.required => most.to_string(),
            Some(most) => format!("{}..{most}", self.required),
            None => format!("{}+", self.required),
        }
    }
}

impl Given {
    /// `None` where the text does not say how many: a splat, `**opts`, `...`.
    pub(super) fn of(call: &ruby_prism::CallNode<'_>) -> Option<Self> {
        let mut given = Given { positional: 0, pairs: false };
        for arg in call.arguments().iter().flat_map(|a| a.arguments().iter().collect::<Vec<_>>()) {
            if arg.as_splat_node().is_some() || arg.as_forwarding_arguments_node().is_some() {
                return None;
            }
            match arg.as_keyword_hash_node() {
                Some(pairs) if pairs.elements().iter().any(|e| e.as_assoc_splat_node().is_some()) => return None,
                Some(_) => given.pairs = true,
                None => given.positional += 1,
            }
        }
        Some(given)
    }
}

enum Held<'a> {
    By(&'a [Option<Formals>]),
    Nowhere,
    Unknown,
}

impl Index {
    /// Why `target.method` cannot take `given`, where every definition the
    /// tree holds for it refuses.
    pub(super) fn refuses(&self, target: &str, method: &str, given: Given) -> Option<String> {
        let (defined, name) = match self.signatures(target, method, true, &mut HashSet::default()) {
            Held::By(found) => (found, method),
            // `X.new` is `X#initialize`, unless a `new` somewhere up the class answers it.
            Held::Nowhere if method == "new" && !self.is_module(target) && !self.reopens_new() => match self.signatures(target, "initialize", false, &mut HashSet::default()) {
                Held::By(found) => (found, "initialize"),
                _ => return None,
            },
            _ => return None,
        };
        let formals: Vec<Formals> = defined.iter().copied().collect::<Option<_>>()?;
        if formals.iter().any(|f| f.takes(given)) {
            return None;
        }
        let mut takes: Vec<String> = Vec::new();
        for f in &formals {
            if !takes.contains(&f.spelled()) {
                takes.push(f.spelled());
            }
        }
        // A call that only passes pairs reads as right until the method is seen to take no keywords.
        let note = if given.pairs && !formals[0].keywords { ", its keywords read as one Hash" } else { "" };
        let passed = given.positional + usize::from(given.pairs && !formals[0].keywords);
        Some(format!(
            "`{target}.{method}` is given {passed} argument{}{note}, but the emitted `{name}` takes {}",
            if passed == 1 { "" } else { "s" },
            takes.join(" or ")
        ))
    }

    /// The definitions a call of `name` on `class` reaches, the nearest
    /// first, as Ruby looks it up.
    fn signatures(&self, class: &str, name: &str, class_side: bool, seen: &mut HashSet<String>) -> Held<'_> {
        let Some(info) = self.classes.get(class) else { return Held::Unknown };
        if !seen.insert(class.to_string()) {
            return Held::Nowhere;
        }
        // Not the class's own definition where a prepended module may answer first.
        if !class_side && info.prepends.iter().any(|m| {
            self.resolve(m, &info.namespace).is_none_or(|(key, _)| !matches!(self.signatures(key, name, false, &mut HashSet::default()), Held::Nowhere))
        }) {
            return Held::Unknown;
        }
        let side = |class: &'_ Class, class_side: bool| if class_side { class.singleton.contains(name) } else { class.instance.contains(name) };
        // A `def self.x` answers before the `x` that `extend self` adds.
        let own_singleton = class_side && side(info, true);
        let own_instance = class_side && info.extends_self && side(info, false);
        if side(info, class_side) || own_instance {
            let table = if own_singleton { &info.singleton_signatures } else { &info.instance_signatures };
            return table.get(name).map_or(Held::Unknown, |found| Held::By(found));
        }
        if info.open || (class_side && info.open_singleton) || self.runs_a_definer(class) {
            return Held::Unknown;
        }
        let mixins = if class_side { &info.extends } else { &info.includes };
        let mut mixed_in = Held::Nowhere;
        for mixin in mixins {
            let Some((key, _)) = self.resolve(mixin, &info.namespace) else { return Held::Unknown };
            match self.signatures(key, name, false, seen) {
                Held::Nowhere => {}
                // Which of two answers depends on the order and grouping of the `include`s, which the index does not keep.
                found if matches!(mixed_in, Held::Nowhere) => mixed_in = found,
                _ => return Held::Unknown,
            }
        }
        if !matches!(mixed_in, Held::Nowhere) {
            return mixed_in;
        }
        match &info.parent {
            Some(parent) => match self.resolve(parent, &info.namespace) {
                Some((key, _)) => self.signatures(key, name, class_side, seen),
                None => Held::Unknown,
            },
            None => Held::Nowhere,
        }
    }

    /// Whether the tree's own reopen of a class every class inherits from defines `new`.
    fn reopens_new(&self) -> bool {
        ["Class", "Module", "Object", "Kernel"].iter().any(|root| self.classes.get(*root).is_some_and(|c| c.instance.contains("new")))
    }

    /// Whether a body on the way up from `class` calls a method there that
    /// defines others as it runs (`configure`, an `included` hook): what it
    /// defines may answer before an ancestor's method of the same name.
    fn runs_a_definer(&self, class: &str) -> bool {
        let mut calls: HashSet<&str> = ["included", "prepended", "extended"].into_iter().collect();
        let mut definers: HashSet<&str> = HashSet::default();
        let mut seen = HashSet::default();
        let mut todo = vec![class];
        while let Some(key) = todo.pop() {
            let Some(info) = self.classes.get(key) else { continue };
            if !seen.insert(key) {
                continue;
            }
            calls.extend(info.body_calls.iter().map(String::as_str));
            definers.extend(info.definers.iter().map(String::as_str));
            let ancestors = info.includes.iter().chain(&info.extends).chain(&info.parent);
            todo.extend(ancestors.filter_map(|a| self.resolve(a, &info.namespace)).map(|(key, _)| key));
        }
        !calls.is_disjoint(&definers)
    }
}
