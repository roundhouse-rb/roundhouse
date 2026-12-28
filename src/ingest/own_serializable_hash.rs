//! A model's own `serializable_hash`, through which Rails writes every JSON of the record:
//!
//! ```ruby
//! def serializable_hash(options = nil)
//!   super.except("business_management_token")
//! end
//! ```
//!
//! Each such model gets `ANSWER`, which `ActiveRecord::Base#as_json` asks first, so an `as_json` of the app's own that calls
//! super holds nothing the method takes out; and, where it has no `as_json`, one that asks it too, which every reader of a
//! model's own `as_json` (`render json:`'s writers, a Relation's, `to_json`) takes. Its `super` is
//! `ActiveRecord::Base#serializable_hash`: the columns' own hash is generated under another name (`COLUMNS`), where it hides
//! nothing. A module's counts as the class's, and a parent's; a model's subclass may write its own.
//!
//! The strict targets write a record's JSON from its columns, so there it is an error: what the method hides would be
//! written.

use crate::app::App;
use crate::dialect::{MethodDef, MethodReceiver};
use crate::ident::{ClassId, Symbol};

const NAME: &str = "serializable_hash";

/// The generated hash of a model's columns, for the Ruby family.
pub(crate) const COLUMNS: &str = "_serializable_columns";

/// What the class's own `serializable_hash` answers, as JSON; nil from `ActiveRecord::Base`.
pub(crate) const ANSWER: &str = "_own_serializable_json";

fn instance(method: &MethodDef, name: &str) -> bool {
    method.receiver == MethodReceiver::Instance && method.name.as_str() == name
}

/// `name` as one of `modules` defines it, or a module those include.
fn from_modules<'a>(app: &'a App, modules: Vec<ClassId>, name: &str) -> Option<&'a MethodDef> {
    let mut pending = modules;
    let mut seen: Vec<ClassId> = Vec::new();
    while let Some(id) = pending.pop() {
        if seen.contains(&id) {
            continue;
        }
        if let Some(module) = app.library_classes.iter().find(|lc| lc.is_module && lc.name == id) {
            if let Some(found) = module.methods().find(|m| instance(m, name)) {
                return Some(found);
            }
            pending.extend(module.includes().cloned());
        }
        seen.push(id);
    }
    None
}

/// `class`'s `name`, its modules' or a parent's, whichever home (`models`, `library_classes`) each class has.
fn defined<'a>(app: &'a App, class: &ClassId, name: &str) -> Option<&'a MethodDef> {
    let mut at = Some(class.clone());
    // Bounded: a parent chain written in a circle has no end.
    for _ in 0..32 {
        let id = at?;
        if let Some(model) = app.models.iter().find(|m| m.name == id) {
            let own = model.methods().find(|m| instance(m, name));
            if let Some(found) = own.or_else(|| from_modules(app, crate::analyze::model_includes(model), name)) {
                return Some(found);
            }
            at = model.parent.clone();
        } else {
            let class = app.library_classes.iter().find(|lc| !lc.is_module && lc.name == id)?;
            let own = class.methods().find(|m| instance(m, name));
            if let Some(found) = own.or_else(|| from_modules(app, class.includes().cloned().collect(), name)) {
                return Some(found);
            }
            at = class.parent.clone();
        }
    }
    None
}

/// Whether the class is a model or descends from one.
fn is_record(app: &App, class: &ClassId) -> bool {
    let mut at = Some(class.clone());
    for _ in 0..32 {
        let Some(id) = at else { return false };
        if app.models.iter().any(|m| m.name == id) {
            return true;
        }
        at = app.library_classes.iter().find(|lc| lc.name == id).and_then(|lc| lc.parent.clone());
    }
    false
}

/// The records' classes that serialize themselves, each with whether it answers an `as_json` too.
fn found(app: &App) -> Vec<(ClassId, bool)> {
    let classes = app.models.iter().map(|m| &m.name).chain(app.library_classes.iter().filter(|lc| !lc.is_module).map(|lc| &lc.name));
    classes
        .filter(|id| is_record(app, id) && defined(app, id, NAME).is_some())
        .map(|id| (id.clone(), defined(app, id, "as_json").is_some()))
        .collect()
}

/// Rails' `serializable_hash` leaves out the column that names a row's class, unless `only:` asks for it.
fn leave_out_the_class_column(app: &mut App) {
    let columns: Vec<Option<Symbol>> = app.models.iter().map(|m| crate::lower::sti_scope::inheritance_column(app, m)).collect();
    for (model, column) in app.models.iter_mut().zip(columns) {
        let Some(column) = column else { continue };
        let source = format!("class Generated\n  def self._json_left_out\n    _unserialized_columns + [:{}]\n  end\nend\n", column.as_str());
        if let Some(items) = super::validates_with::ingest_source(&source, &model.name) {
            model.body.extend(items);
        }
    }
}

pub(crate) fn expand(app: &mut App) {
    leave_out_the_class_column(app);
    for (id, answers) in found(app) {
        let as_json = if answers { String::new() } else { format!("  def as_json(options = nil)\n    {ANSWER}(options)\n  end\n") };
        let source = format!("class Generated\n  def {ANSWER}(options)\n    _json_of(serializable_hash(options))\n  end\n{as_json}end\n");
        let Some(items) = super::validates_with::ingest_source(&source, &id) else { continue };
        if let Some(model) = app.models.iter_mut().find(|m| m.name == id) {
            model.body.extend(items);
        } else if let Some(class) = app.library_classes.iter_mut().find(|lc| lc.name == id) {
            class.add_methods(items.into_iter().filter_map(|item| match item {
                crate::dialect::ModelBodyItem::Method { method, .. } => Some(method),
                _ => None,
            }));
        }
    }
}

pub(crate) fn refuse(app: &App, target: &str) -> Vec<crate::diagnostic::Diagnostic> {
    let mut named: Vec<&MethodDef> = Vec::new();
    for (id, _) in found(app) {
        // Once for each definition, not for each class that inherits it.
        if let Some(method) = defined(app, &id, NAME)
            && !named.iter().any(|m| m.name_span == method.name_span)
        {
            named.push(method);
        }
    }
    named
        .into_iter()
        .map(|method| {
            crate::diagnostic::Diagnostic::unsupported(
                method.name_span,
                Some(Symbol::from(target)),
                "a model's own serializable_hash",
                "this target writes a record's JSON from its columns, what the method hides among them; the ruby and spinel targets ask it",
            )
        })
        .collect()
}
