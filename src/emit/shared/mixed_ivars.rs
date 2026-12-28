use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::det::HashMap;
use crate::dialect::LibraryClass;
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::Symbol;
use crate::ty::Ty;

thread_local! {
    static MIXED: RefCell<HashMap<(String, Symbol), Ty>> = RefCell::new(HashMap::default());
    static CURRENT: RefCell<BTreeMap<Symbol, Ty>> = const { RefCell::new(BTreeMap::new()) };
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Text,
    Int,
    Float,
    Bool,
    List,
    Map,
    Time,
    Object,
}

fn kind(ty: &Ty) -> Option<Kind> {
    Some(match ty {
        Ty::Str | Ty::Sym => Kind::Text,
        Ty::Int => Kind::Int,
        Ty::Float => Kind::Float,
        Ty::Bool => Kind::Bool,
        Ty::Array { .. } => Kind::List,
        Ty::Hash { .. } | Ty::Record { .. } => Kind::Map,
        Ty::Time => Kind::Time,
        Ty::Class { id, .. } => match id.0.as_str() {
            "Roundhouse::ParamValue" | "ParamValue" | "Object" | "BasicObject" => return None,
            "String" | "Symbol" => Kind::Text,
            "Integer" => Kind::Int,
            "Float" => Kind::Float,
            "Hash" => Kind::Map,
            "Array" => Kind::List,
            _ => Kind::Object,
        },
        // Not a kind of its own: `@session = session.clear` is untyped here, and the target knows its type.
        _ => return None,
    })
}

fn stored(ty: Option<&Ty>, out: &mut BTreeMap<Kind, Ty>) {
    match ty {
        Some(Ty::Union { variants }) => variants.iter().for_each(|v| stored(Some(v), out)),
        Some(ty) => {
            if let Some(kind) = kind(ty) {
                out.entry(kind).or_insert_with(|| ty.clone());
            }
        }
        None => {}
    }
}

type Stores = BTreeMap<Symbol, Stored>;

#[derive(Default)]
struct Stored {
    kinds: BTreeMap<Kind, Ty>,
    first: Option<Kind>,
}

impl Stored {
    fn add(&mut self, ty: Option<&Ty>) {
        let mut kinds = BTreeMap::new();
        stored(ty, &mut kinds);
        self.first = self.first.or(kinds.keys().next().copied());
        for (kind, ty) in kinds {
            self.kinds.entry(kind).or_insert(ty);
        }
    }
}

fn walk(e: &Expr, out: &mut Stores) {
    match &*e.node {
        ExprNode::Ivar { name } => {
            out.entry(name.clone()).or_default();
        }
        ExprNode::Assign { target: LValue::Ivar { name }, value } | ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } => {
            out.entry(name.clone()).or_default().add(value.ty.as_ref());
        }
        _ => {}
    }
    e.node.for_each_child(&mut |child| walk(child, out));
}

pub fn reset() {
    MIXED.with(|m| m.borrow_mut().clear());
    CURRENT.with(|c| c.borrow_mut().clear());
}

// Not open for an Integer stored in a Float property where the target converts it at the store.
pub fn register(classes: &[LibraryClass], stores_int_as_float: bool) {
    let bare = |name: &str| name.trim_start_matches("::").to_string();
    let mut parents: HashMap<String, String> = HashMap::default();
    let mut stores: BTreeMap<String, Stores> = BTreeMap::new();
    for lc in classes {
        let name = bare(lc.name.0.as_str());
        if let Some(parent) = &lc.parent {
            parents.insert(name.clone(), bare(parent.0.as_str()));
        }
        let own = stores.entry(name).or_default();
        for m in lc.methods() {
            walk(&m.body, own);
        }
    }
    let declarer = |class: &str, ivar: &Symbol| {
        let (mut top, mut at) = (class.to_string(), class.to_string());
        for _ in 0..parents.len() {
            let Some(parent) = parents.get(&at) else { break };
            at = parent.clone();
            if stores.get(&at).is_some_and(|s| s.contains_key(ivar)) {
                top = at.clone();
            }
        }
        top
    };
    let mut merged: BTreeMap<(String, Symbol), BTreeMap<Kind, Ty>> = BTreeMap::new();
    let mut owner: Vec<((String, Symbol), (String, Symbol))> = Vec::new();
    for (class, ivars) in &stores {
        for (ivar, own) in ivars {
            let at = (declarer(class, ivar), ivar.clone());
            let all = merged.entry(at.clone()).or_default();
            for (kind, ty) in &own.kinds {
                all.entry(*kind).or_insert_with(|| ty.clone());
            }
            owner.push(((class.clone(), ivar.clone()), at));
        }
    }
    MIXED.with(|m| {
        let mut m = m.borrow_mut();
        for (site, at) in owner {
            let kinds = &merged[&at];
            let float_first = || stores.get(&at.0).and_then(|s| s.get(&at.1)).is_some_and(|s| s.first == Some(Kind::Float));
            let converted = stores_int_as_float && kinds.keys().eq(&[Kind::Int, Kind::Float]) && float_first();
            if kinds.len() > 1 && !converted {
                let variants: Vec<Ty> = kinds.values().cloned().chain([Ty::Nil]).collect();
                m.insert(site, Ty::Union { variants: variants.into() });
            }
        }
    });
}

pub fn enter(lc: &LibraryClass) {
    let class = lc.name.0.as_str().trim_start_matches("::");
    let found = MIXED.with(|m| {
        m.borrow().iter().filter(|((c, _), _)| c == class).map(|((_, ivar), ty)| (ivar.clone(), ty.clone())).collect()
    });
    CURRENT.with(|c| *c.borrow_mut() = found);
}

pub fn leave() {
    CURRENT.with(|c| c.borrow_mut().clear());
}

pub fn current() -> BTreeMap<Symbol, Ty> {
    CURRENT.with(|c| c.borrow().clone())
}

pub fn narrowed(name: &Symbol, ty: Option<&Ty>) -> Option<Ty> {
    if !CURRENT.with(|c| c.borrow().contains_key(name)) {
        return None;
    }
    let mut kinds = BTreeMap::new();
    stored(ty, &mut kinds);
    (kinds.len() == 1).then(|| ty.cloned()).flatten()
}
