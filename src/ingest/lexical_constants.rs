//! What a bare constant name means in a class's body: the class's own constant, else the top-level one its file writes.
//! Code copied out of the class reads each by its path from the top, so that the class it lands in has no say.

use crate::det::HashMap;
use crate::dialect::{LibraryClass, MethodDef};
use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};

/// Each bare name, and the path from the top it means.
#[derive(Default)]
pub(super) struct LexicalConstants(HashMap<Symbol, Vec<Symbol>>);

impl LexicalConstants {
    pub(super) fn of<'a>(openings: impl IntoIterator<Item = &'a LibraryClass>) -> Self {
        let mut found = Self::default();
        openings.into_iter().for_each(|opening| found.add(opening));
        found
    }

    /// One more opening of the class. The class's own name wins, whichever opening writes it.
    pub(super) fn add(&mut self, opening: &LibraryClass) {
        let root = Symbol::from("");
        for (name, _) in opening.hosted_constants() {
            self.0.entry(name.clone()).or_insert_with(|| vec![root.clone(), name.clone()]);
        }
        for (name, _) in opening.own_constants() {
            let owner = opening.name.0.as_str().split("::").map(Symbol::from);
            self.0.insert(name.clone(), std::iter::once(root.clone()).chain(owner).chain([name.clone()]).collect());
        }
    }

    /// Only a bare name changes meaning when the code moves; one the class does not know is left as written.
    pub(super) fn qualify(&self, expr: &mut Expr) {
        if self.0.is_empty() {
            return;
        }
        expr.node.for_each_child_mut(&mut |child| self.qualify(child));
        if let ExprNode::Const { path } = &mut *expr.node
            && let [name] = path.as_slice()
            && let Some(full) = self.0.get(name)
        {
            *path = full.clone();
        }
    }

    /// The method's body, and its parameters' defaults, which are read in the same scope (#2614).
    pub(super) fn qualify_method(&self, method: &mut MethodDef) {
        self.qualify(&mut method.body);
        method.params.iter_mut().filter_map(|p| p.default.as_mut()).for_each(|default| self.qualify(default));
    }
}

/// The same for every class the app declares.
pub(super) fn by_class(classes: &[LibraryClass]) -> HashMap<ClassId, LexicalConstants> {
    let mut found: HashMap<ClassId, LexicalConstants> = HashMap::default();
    for class in classes {
        found.entry(class.name.clone()).or_default().add(class);
    }
    found
}
