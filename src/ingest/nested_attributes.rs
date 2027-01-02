//! `accepts_nested_attributes_for :assoc, …` on a model (#1335, parts 1
//! and 2: building new records, and updating or destroying existing ones).
//!
//! Rails (activerecord 8.1.4) defines `<assoc>_attributes=` for each
//! association named. For a has_many it takes an Array of hashes or a hash
//! of hashes (`{"0" => {…}}`); for a has_one or a belongs_to, one hash. An
//! entry without an `id` builds a record; one with an `id` updates that
//! record of the association (`RecordNotFound` when it is not one), and,
//! under `allow_destroy: true`, a truthy `_destroy` destroys it. The
//! records are validated with the parent (an invalid one fails the
//! parent's `save`, its errors under the association: "Comments body can't
//! be blank") and saved with it: a has_many/has_one record after the
//! parent, carrying its foreign key; a belongs_to record before it, the
//! parent then carrying its id.
//!
//! On the ruby family the declaration becomes ordinary model source,
//! ingested like the app's own: the writer, a `validate` method and save
//! callbacks per association. An updated record is assigned
//! through `assign_attributes`, as in Rails: each key by the record's writer. `reject_if:`
//! (`:all_blank`, a method name or a one-parameter lambda) skips an entry,
//! #1335 part 3. `update_only:` gives an entry the `id` of the record there.
//! A has_many `through:` a plain join is written by `through_source`.
//! Another option keeps the whole declaration a reported gap, as does a name that is not a plain
//! has_many/has_one/belongs_to of this model. Other targets keep the
//! declaration as the reported gap it was.
//!
//! Part 4: the generated items take the declaration's place, so the
//! association's errors list before a later `validates`'s, and a child's
//! error is added to the owner once however many children have it. A
//! has_many also autosaves, as Rails' nested attributes imply: the loaded
//! children the app changed are validated with the owner and saved after
//! it (`autosave_source`), the reader keeping what it loads. `has_many …,
//! autosave: true` without nested attributes gets the same
//! (`expand_autosave`).

use crate::app::App;
use crate::dialect::{Association, Dependent, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

/// What a declaration's options ask for.
#[derive(Clone, Default)]
struct Options {
    allow_destroy: bool,
    reject_if: Option<RejectIf>,
    /// `update_only: true`, which Rails reads for a one-to-one association only.
    update_only: bool,
    /// `limit:`: an Integer, a method's name, or an expression the class body evaluates.
    limit: Option<Expr>,
}

/// `reject_if:` (Rails 8.1.4): `:all_blank` skips an entry whose values,
/// `_destroy` aside, are all blank; a Symbol names a method of the model
/// called with the entry; a lambda is called with it. The entry they see
/// is indifferent (`attributes['text']` and `attributes[:text]` both
/// read). An entry marked for destruction is never rejected.
#[derive(Clone)]
enum RejectIf {
    AllBlank,
    /// The model's method, and whether it takes the entry: Rails'
    /// `call_reject_if` sends it bare when its arity is 0.
    Method(String, bool),
    /// The lambda's parameter and body. Rails calls it with the class as
    /// `self`, so a body that calls a method without a receiver or reads
    /// `self` is not taken (`reads_implicit_self`).
    Lambda(Symbol, Expr),
}

/// The associations one declaration names, when every one of them and
/// every option is reproduced.
fn declaration(expr: &Expr) -> Option<(Vec<Symbol>, Options)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "accepts_nested_attributes_for" {
        return None;
    }
    let mut names = Vec::new();
    let mut options = Options::default();
    for arg in args {
        match &*arg.node {
            ExprNode::Lit { value: Literal::Sym { value } } => names.push(value.clone()),
            ExprNode::Hash { entries, .. } => {
                for (key, value) in entries {
                    let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else { return None };
                    match (key.as_str(), &*value.node) {
                        ("allow_destroy", ExprNode::Lit { value: Literal::Bool { value } }) => options.allow_destroy = *value,
                        ("update_only", ExprNode::Lit { value: Literal::Bool { value } }) => options.update_only = *value,
                        // Rails calls a Symbol's method on the record; a Proc it calls bare, which here would see the
                        // record as `self`, so it stays reported.
                        ("limit", ExprNode::Lit { value: Literal::Sym { value: sym } }) => {
                            options.limit = Some(Expr::new(value.span, ExprNode::Send {
                                recv: None,
                                method: sym.clone(),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            }));
                        }
                        ("limit", ExprNode::Lit { value: Literal::Int { .. } }) => options.limit = Some(value.clone()),
                        // Only a call that answers an Integer: a constant may hold a Symbol, which Rails would send.
                        ("limit", ExprNode::Send { recv: Some(_), method, args, block: None, .. })
                            if args.is_empty() && matches!(method.as_str(), "size" | "length" | "count") && !reads_implicit_self(value) =>
                        {
                            options.limit = Some(value.clone())
                        }
                        ("reject_if", ExprNode::Lit { value: Literal::Sym { value } }) => {
                            options.reject_if = Some(if value.as_str() == "all_blank" {
                                RejectIf::AllBlank
                            } else {
                                RejectIf::Method(value.as_str().to_string(), true)
                            });
                        }
                        ("reject_if", ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. })
                            if params.len() == 1 && extra_params.is_empty() && !reads_implicit_self(body) =>
                        {
                            options.reject_if = Some(RejectIf::Lambda(params[0].clone(), body.clone()));
                        }
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    (!names.is_empty()).then_some((names, options))
}

/// The associations a subclass's declaration names, when it can stand in the model above it (`sti_validations`): not with
/// a method's name, which the model may not have.
pub(super) fn moved_names(expr: &Expr) -> Option<Vec<Symbol>> {
    let (names, options) = declaration(expr)?;
    let own = matches!(options.reject_if, Some(RejectIf::Method(..))) || options.limit.is_some_and(|limit| matches!(&*limit.node, ExprNode::Send { .. }));
    (!own).then_some(names)
}

/// Whether `e` calls a method without a receiver, or reads `self` or an instance variable, or sets one (the class body's, moved into an instance method).
pub(super) fn reads_implicit_self(e: &Expr) -> bool {
    let sets = |target: &crate::expr::LValue| matches!(target, crate::expr::LValue::Ivar { .. });
    let set = match &*e.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => sets(target),
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(sets),
        _ => false,
    };
    if set || matches!(&*e.node, ExprNode::SelfRef | ExprNode::Ivar { .. } | ExprNode::Send { recv: None, .. }) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || reads_implicit_self(c));
    found
}

/// The lambda's body with its parameter renamed to the generated
/// method's own (`attributes`).
fn renamed(body: &Expr, from: &Symbol, to: &Symbol) -> Expr {
    let mut body = body.clone();
    fn walk(e: &mut Expr, from: &Symbol, to: &Symbol) {
        if let ExprNode::Var { name, .. } = &mut *e.node
            && name == from
        {
            *name = to.clone();
        }
        e.node.for_each_child_mut(&mut |c| walk(c, from, to));
    }
    walk(&mut body, from, to);
    body
}

fn is_declaration(item: &ModelBodyItem) -> bool {
    matches!(item, ModelBodyItem::Unknown { expr, .. }
        if matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "accepts_nested_attributes_for"))
}

/// One association a declaration names, as the generated source needs it.
struct Target {
    name: String,
    class: String,
    foreign_key: String,
    kind: Kind,
    /// The target's belongs_to back to the parent (by foreign key), whose
    /// "must exist" Rails never reports for a record it builds here.
    inverse: Option<String>,
    /// `allow_destroy: true`: a truthy `_destroy` marks the record.
    allow_destroy: bool,
    reject_if: Option<RejectIf>,
    /// `as:`: the target's `<as>_type` column and the value Rails writes
    /// there, the owner's `polymorphic_name`.
    polymorphic_type: Option<(String, String)>,
    /// has_one: what an entry without an `id` does to the record already
    /// there, by the association's `dependent:`.
    replace: Replace,
    /// A collection's `limit:` (Rails checks it in the collection writer only).
    limit: Option<Expr>,
    /// `update_only: true`: a one-to-one writer assigns to the record there, whatever `id` it is given.
    update_only: bool,
}

/// Rails' has_one replacement (`HasOneAssociation#remove_target!`).
#[derive(PartialEq, Clone, Copy)]
enum Replace {
    /// has_many / belongs_to: nothing is replaced.
    No,
    Destroy,
    Delete,
    /// No `dependent:`, `:nullify` or a `:restrict_*`: the old record's
    /// key (and `as:` type) is set to nil and saved.
    Nullify,
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    HasMany,
    /// A has_many `through:` a join that `has_many_hold` writes the rows of.
    Through,
    HasOne,
    BelongsTo,
}

/// The child's `belongs_to` that Rails sets to the owner when a record of the owner's association `name` is built
/// or assigned.
pub(super) fn inverse_name(
    model: &Model,
    name: &Symbol,
    foreign_key: &Symbol,
    as_interface: Option<&Symbol>,
    target_model: &Model,
    sources: &[crate::span::SourceFile],
) -> Option<String> {
    target_model.associations().find_map(|a| match (a, as_interface) {
        (Association::BelongsTo { name, polymorphic: true, .. }, Some(as_name)) if name == as_name => {
            Some(name.as_str().to_string())
        }
        // The owner's reflection decides, as `build` sets the
        // inverse from it: an `inverse_of:` name there, or
        // Rails' inference, which neither side's `foreign_key:`
        // nor `inverse_of: false` allows. The child's own
        // `inverse_of:` name doesn't. Without one, a child built
        // on a new owner is validated without its owner, so its
        // "must exist" stands.
        (Association::BelongsTo { name: inverse_name, foreign_key: fk, polymorphic: false, .. }, None) if fk == foreign_key => {
            let span_of = |m: &Model, n: &Symbol| m.spanned_associations().find(|(_, a)| a.name() == n).map(|(s, _)| s);
            let owner_span = span_of(model, name);
            let child_span = span_of(target_model, inverse_name);
            let option = |span: Option<crate::span::Span>, key: &str| span.and_then(|s| declared_value(sources, s, key));
            let owner_inverse = option(owner_span, "inverse_of");
            let child_inverse = option(child_span, "inverse_of");
            let has = |span: Option<crate::span::Span>, key: &str| option(span, key).is_some();
            let inferred = owner_inverse.is_none()
                && !has(owner_span, "foreign_key")
                && !has(child_span, "foreign_key")
                && child_inverse != Some(OptionValue::Off);
            let named = owner_inverse == Some(OptionValue::Name(inverse_name.as_str().to_string()));
            (inferred || named).then(|| inverse_name.as_str().to_string())
        }
        _ => None,
    })
}

fn targets(
    model: &Model,
    names: &[Symbol],
    options: &Options,
    models: &[Model],
    sti_bases: &crate::det::HashMap<String, String>,
    sources: &[crate::span::SourceFile],
) -> Option<Vec<Target>> {
    // A Symbol `reject_if:` names one of the model's own instance
    // methods; one it doesn't define (inherited, or from a concern not
    // spliced in) keeps the declaration a reported gap.
    let resolved_reject_if = match &options.reject_if {
        Some(RejectIf::Method(method, _)) => {
            let def = model
                .methods()
                .find(|m| m.name.as_str() == method && m.receiver == crate::dialect::MethodReceiver::Instance)?;
            Some(RejectIf::Method(method.clone(), !def.params.is_empty()))
        }
        other => other.clone(),
    };
    names
        .iter()
        .map(|name| {
            let assoc = model.associations().find(|a| a.name() == name)?;
            // A custom `primary_key:` on either side keys the record by
            // another column than the `id` the generated source reads.
            let (kind, class, foreign_key, as_interface, replace) = match assoc {
                Association::HasMany { target, foreign_key, through: None, primary_key: None, as_interface, .. } => {
                    (Kind::HasMany, target, foreign_key, as_interface, Replace::No)
                }
                Association::HasMany { target, foreign_key, through: Some(_), .. }
                    if super::has_many_hold::plain_join(models, model, assoc).is_some() && models.iter().any(|m| &m.name == target) =>
                {
                    (Kind::Through, target, foreign_key, &None, Replace::No)
                }
                Association::HasOne { target, foreign_key, through: None, primary_key: None, as_interface, dependent, .. } => {
                    let replace = match dependent {
                        Dependent::Destroy => Replace::Destroy,
                        Dependent::Delete => Replace::Delete,
                        Dependent::None
                        | Dependent::Nullify
                        | Dependent::RestrictWithException
                        | Dependent::RestrictWithError => Replace::Nullify,
                        Dependent::DestroyAsync | Dependent::DeleteAll => return None,
                    };
                    (Kind::HasOne, target, foreign_key, as_interface, replace)
                }
                Association::BelongsTo { target, foreign_key, polymorphic: false, primary_key: None, .. } => {
                    // `update_only:` there assigns to a record the owner may have only in memory, which this does not follow.
                    if options.update_only {
                        return None;
                    }
                    (Kind::BelongsTo, target, foreign_key, &None, Replace::No)
                }
                _ => return None,
            };
            // The target is one of the app's models (its constructor and
            // `save!` are the ones the generated source calls).
            // An STI subclass (a library class under a model) is built as itself, keyed and inversed as its base.
            let target_model = models.iter().find(|m| &m.name == class).or_else(|| {
                let base = sti_bases.get(class.0.as_str())?;
                models.iter().find(|m| m.name.0.as_str() == base)
            })?;
            // A model keyed by another column (`self.primary_key = …`) too.
            let custom_key = |m: &Model| m.primary_key.as_ref().is_some_and(|k| k.as_str() != "id");
            if custom_key(model) || custom_key(target_model) {
                return None;
            }
            // `as: :addressable`: the target's `belongs_to :addressable,
            // polymorphic: true` is the inverse, and its `_type` column holds
            // the owner's `polymorphic_name` (its STI base class).
            let inverse = matches!(kind, Kind::HasMany | Kind::HasOne)
                .then(|| inverse_name(model, name, foreign_key, as_interface.as_ref(), target_model, sources))
                .flatten();
            let polymorphic_type = as_interface.as_ref().map(|as_name| {
                // An STI subclass is a library class inheriting this
                // writer, so the declaring model is the base Rails names.
                (format!("{}_type", as_name.as_str()), model.name.0.as_str().to_string())
            });
            Some(Target {
                name: name.as_str().to_string(),
                class: class.0.as_str().to_string(),
                foreign_key: foreign_key.as_str().to_string(),
                kind,
                inverse,
                allow_destroy: options.allow_destroy,
                reject_if: resolved_reject_if.clone(),
                polymorphic_type,
                replace,
                limit: if matches!(kind, Kind::HasMany | Kind::Through) { options.limit.clone() } else { None },
                update_only: options.update_only,
            })
        })
        .collect()
}

/// `"comments"` → `"Comments"`, as `humanize` reads an association name.
pub(super) fn humanize(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// A child's errors added to its owner under the association, as Rails
/// imports them: "Comments body can't be blank", key `comments.body`,
/// each distinct message once (`added`, the calling method's list of the
/// messages it has added).
pub(super) fn copied_errors(name: &str, human: &str, skip_inverse: &str) -> String {
    format!(
        "      child.errors.each do |error|\n        attribute = error.attribute.to_s\n{skip_inverse}        full = \"{human} \" + attribute.tr(\"_\", \" \") + \" \" + error.message\n        next if added.include?(full)\n        added << full\n        errors << full\n        error_details << ActiveRecord::ErrorDetail.new(\"{name}.\" + attribute, error.type.to_s, error.message, full, !error.type.is_a?(String), true)\n      end\n"
    )
}

/// The autosave half of a has_many (Rails' `autosave: true`, which
/// `accepts_nested_attributes_for` implies): the loaded children the app
/// changed are validated with the owner and saved after it. The
/// `__autosave_<name>_save` marker makes the reader keep what it loads
/// (`lower::model_to_library::associations`), so once `<name>_loaded?`
/// the reader answers those objects, the ones the app edited, without a
/// query; read through it, the children are typed. A child marked for
/// destruction is not validated, is destroyed ahead of the others' saves
/// and leaves the collection.
pub(crate) fn autosave_source(name: &str, class: &str, human: &str, skip_inverse: &str, staged: bool) -> String {
    let copied = copied_errors(name, human, skip_inverse);
    // Under nested attributes, a loaded child the writer holds is checked by
    // `__nested_<name>_valid`, and one it marked for destruction is neither
    // checked nor saved, but destroyed (`__nested_<name>_destroy`).
    let (skip_valid, skip_save) = if staged {
        (
            format!("      next if !@__nested_{name}.nil? && @__nested_{name}.include?(child)\n      next if !@__nested_{name}_destroy.nil? && @__nested_{name}_destroy.include?(child)\n"),
            format!("      next if !@__nested_{name}_destroy.nil? && @__nested_{name}_destroy.include?(child)\n"),
        )
    } else {
        (String::new(), String::new())
    };
    format!(
        "  def __autosave_{name}_valid\n    return unless {name}_loaded?\n    added = []\n    {name}.each do |entry|\n      next unless entry.is_a?({class})\n      child = entry\n{skip_valid}      next if child.marked_for_destruction?\n      next unless child.changed?\n      next if child.valid?\n{copied}    end\n  end\n\n  validate :__autosave_{name}_valid\n\n  def __autosave_{name}_save\n    return unless {name}_loaded?\n    __rh_kept = []\n    __rh_gone = []\n    {name}.each {{ |child| child.marked_for_destruction? ? __rh_gone << child : __rh_kept << child }}\n    unless __rh_gone.empty?\n      __rh_gone.each {{ |child| child.destroy! if child.persisted? }}\n      _preload_{name}(__rh_kept)\n    end\n    {name}.each do |child|\n{skip_save}      child.save! if child.changed?\n    end\n  end\n\n  after_save :__autosave_{name}_save\n\n"
    )
}

/// The model source for one association.
///
/// An entry without an `id` builds a record; one with an `id` updates
/// that record of the association (`RecordNotFound` when it is not one),
/// its attributes assigned now and saved with the parent; with
/// `allow_destroy: true` a truthy `_destroy` (ActiveModel's boolean cast)
/// destroys it instead, and an entry without an `id` so marked builds
/// nothing. A has_one record built replaces the one already there, by
/// `dependent:`, before the parent saves; a required belongs_to marked
/// for destruction fails the parent's "must exist" (`__nested_<name>_marked`,
/// read by the required check). Held records are validated with the parent, then saved:
/// has_many/has_one ones after it, with their foreign key, belongs_to
/// ones before it, the parent carrying the id.
fn source(target: &Target) -> String {
    let Target { update_only, name, class, foreign_key, kind, inverse, allow_destroy, reject_if, polymorphic_type, replace, limit } = target;
    let ivar = format!("@__nested_{name}");
    let doomed = format!("@__nested_{name}_destroy");
    let replaced = format!("@__nested_{name}_replaced");
    let built = format!("@__nested_{name}_built");
    let human = humanize(name);
    let destroy = if *allow_destroy {
        "!attrs[:_destroy].nil? && ![\"\", \"0\", \"f\", \"F\", \"false\", \"FALSE\", \"off\", \"OFF\"].include?(attrs[:_destroy].to_s)"
    } else {
        "false"
    };
    let not_found = format!(
        "raise ActiveRecord::RecordNotFound, \"Couldn't find {class} with ID=#{{id}} for #{{self.class.name}} with ID=#{{self.id}}\""
    );
    // Rejection reads the whole entry, `id` included, before it is split;
    // a marked entry is never rejected.
    let indifferent = "seen = {}\n      attrs.each { |key, value| seen[key.to_s] = value; seen[key] = value }\n      ";
    let rejected = match reject_if {
        None => String::new(),
        Some(RejectIf::AllBlank) => "rejected = !destroy && attrs.all? { |key, value| key == :_destroy || value.nil? || value == false || value.to_s.strip.empty? }\n      ".to_string(),
        Some(RejectIf::Method(method, true)) => format!("{indifferent}rejected = !destroy && {method}(seen)\n      "),
        Some(RejectIf::Method(method, false)) => format!("rejected = !destroy && {method}\n      "),
        Some(RejectIf::Lambda(..)) => format!("{indifferent}rejected = !destroy && __nested_{name}_reject(seen)\n      "),
    };
    // Rails looks the `id` up first: an entry naming a record the
    // association lacks raises `RecordNotFound` even when rejected. So
    // the skip sits at the start of the build branch and after the
    // lookup, not before the `id` is read.
    let skip = |indent: &str| match (reject_if.is_some(), matches!(kind, Kind::HasMany | Kind::Through)) {
        (false, _) => String::new(),
        (true, true) => format!("{indent}next if rejected\n"),
        (true, false) => format!("{indent}return if rejected\n"),
    };
    let skip_outer = skip("      ");
    let skip_inner = skip("        ");
    let decode = format!(
        "attrs = {{}}\n      entry.each {{ |key, value| attrs[key.to_sym] = value }}\n      destroy = {destroy}\n      {rejected}attrs.delete(:_destroy)\n      id = attrs.delete(:id)\n"
    );
    // A child built on a saved owner has its key, as Rails' association
    // build gives it (a belongs_to's key is the owner's own).
    let set_key = if *kind == Kind::HasOne {
        format!("          built.{foreign_key} = self.id unless new_record?\n")
    } else {
        String::new()
    };
    // Rails' `check_record_limit!`, ahead of any entry.
    let limit_check = if limit.is_some() {
        format!("    limit = __nested_{name}_limit\n    raise ActiveRecord::NestedAttributes::TooManyRecords, \"Maximum #{{limit}} records are allowed. Got #{{entries.size}} records instead.\" if limit && entries.size > limit\n")
    } else {
        String::new()
    };
    let writer = if *kind == Kind::Through {
        format!(
            "  def {name}_attributes=(attributes)\n    entries = attributes.is_a?(Hash) ? attributes.values : attributes\n{limit_check}    entries.each do |entry|\n      {decode}      if id.nil? || id.to_s.empty?\n{skip_inner}        {name}.build(attrs) unless destroy\n      else\n        # Not read without keeping it: each read of the list makes its records again.\n        _preload_{name}({name}.to_a) unless {name}_loaded?\n        existing = nil\n        {name}.each {{ |record| existing = record if record.id.to_s == id.to_s }}\n        {not_found} if existing.nil?\n{skip_inner}        if destroy\n          existing.mark_for_destruction\n        else\n          existing.assign_attributes(attrs)\n        end\n      end\n    end\n  end\n\n"
        )
    } else if *kind == Kind::HasMany {
        format!(
            "  def {name}_attributes=(attributes)\n    {ivar} = [] if {ivar}.nil?\n    {doomed} = [] if {doomed}.nil?\n    entries = attributes.is_a?(Hash) ? attributes.values : attributes\n{limit_check}    entries.each do |entry|\n      {decode}      if id.nil? || id.to_s.empty?\n{skip_inner}        unless destroy\n          child = {class}.new(attrs)\n          child.{foreign_key} = self.id unless new_record?\n          {ivar} << child\n        end\n      else\n        existing = nil\n        {name}.each {{ |record| existing = record if record.id.to_s == id.to_s }}\n        {not_found} if existing.nil?\n{skip_inner}        if destroy\n          existing.mark_for_destruction\n          {doomed} << existing\n        else\n          existing.assign_attributes(attrs)\n          {ivar} << existing\n        end\n      end\n    end\n  end\n\n"
        )
    } else {
        // has_one: the record already there is replaced by the one built.
        // A new owner has no record to replace: Rails' reader answers
        // nil without a query, where ours would match a row keyed 0.
        let replace_old = if *replace == Replace::No {
            String::new()
        } else {
            format!("          {replaced} = {name} unless new_record?\n")
        };
        // Whatever `id` the entry has, or none; one `build_x` left there is assigned to, and one an entry built is below.
        let find_there = if *update_only {
            format!("    id = nil unless built.nil?\n    if built.nil? && (!new_record? || {name}_loaded?)\n      there = {name}\n      if !there.nil? && there.new_record?\n{}        there.assign_attributes(attrs) unless destroy\n        return\n      end\n      id = there.id unless there.nil?\n    end\n", skip("        "))
        } else {
            String::new()
        };
        // The record built is the association's target until the save,
        // as Rails' `build_<name>` makes it: a later entry without an `id`
        // assigns to it, and one with an `id` matches nothing. What is
        // pending is reset only once the entry is accepted, so an entry
        // that raises `RecordNotFound` changes nothing.
        format!(
            "  def {name}_attributes=(attributes)\n    entry = attributes\n    built = {built}\n    {decode}{find_there}    if id.nil? || id.to_s.empty?\n{skip_outer}      {ivar} = []\n      {doomed} = []\n      unless destroy\n        if built.nil?\n          built = {class}.new(attrs)\n{set_key}          {built} = built\n{replace_old}        else\n          built.assign_attributes(attrs)\n        end\n      end\n      {ivar} << built unless built.nil?\n    else\n      {not_found} unless built.nil?\n      existing = {name}\n      {not_found} if existing.nil? || existing.id.to_s != id.to_s\n{skip_outer}      {ivar} = []\n      {doomed} = []\n      if destroy\n        existing.mark_for_destruction\n        {doomed} << existing\n      else\n        existing.assign_attributes(attrs)\n        {ivar} << existing\n      end\n    end\n  end\n\n"
        )
    };
    let skip_inverse = inverse
        .as_ref()
        .map(|inverse| format!("        next if attribute == \"{inverse}\" && error.type.to_s == \"blank\"\n"))
        .unwrap_or_default();
    let copied = copied_errors(name, &human, &skip_inverse);
    let validate = if *kind == Kind::Through { String::new() } else { format!(
        "  def __nested_{name}_valid\n    return if {ivar}.nil?\n    added = []\n    {ivar}.each do |entry|\n      next unless entry.is_a?({class})\n      child = entry\n      next if child.marked_for_destruction?\n      next if child.valid?\n{copied}    end\n  end\n\n  validate :__nested_{name}_valid\n\n"
    ) };
    let validate = if *kind == Kind::HasMany { validate + &autosave_source(name, class, &human, &skip_inverse, true) } else { validate };
    // Rails destroys a has_many's records with `destroy!`, so one that refuses rolls the save back, and a singular
    // target with `destroy`.
    let destroy_call = if *kind == Kind::HasMany { "destroy!" } else { "destroy" };
    // Not one whose mark `reload` took off. A singular target still loaded is destroyed below, once.
    let still_doomed = if *kind == Kind::HasMany {
        "record.marked_for_destruction? && !record.destroyed?".to_string()
    } else {
        format!("record.marked_for_destruction? && !record.destroyed? && !({name}_loaded? && record.equal?(self.{name}))")
    };
    let destroy_doomed = format!(
        "    unless {doomed}.nil?\n      __rh_gone = {doomed}\n      {doomed} = nil\n      __rh_gone.each {{ |record| record.{destroy_call} if {still_doomed} }}\n    end\n"
    );
    // A singular target the app itself marked: nested attributes autosave it.
    let destroy_marked = |clear: &str, destroy: &str| format!(
        "    if {name}_loaded?\n      __rh_target = {name}\n      if !__rh_target.nil? && __rh_target.marked_for_destruction?\n{clear}        {destroy}\n      end\n    end\n"
    );
    // Not left cleared where a child's save raises: the rollback undoes the others' too, and the next save writes them all.
    let save = match kind {
        Kind::BelongsTo => format!(
            "  def __nested_{name}_save\n    unless {ivar}.nil?\n      children = {ivar}\n      {ivar} = nil\n      begin\n        children.each do |child|\n          next if child.marked_for_destruction?\n          child.save!\n          self.{foreign_key} = child.id\n        end\n      rescue StandardError\n        {ivar} = children\n        raise\n      end\n    end\n{destroy_target}    self.{foreign_key} = nil if !{doomed}.nil? && {doomed}.any? {{ |record| record.marked_for_destruction? }}\n  end\n\n  before_save :__nested_{name}_save\n\n  def __nested_{name}_destroy\n{destroy_doomed}  end\n\n  after_save :__nested_{name}_destroy\n\n  def __nested_{name}_given\n    !{ivar}.nil? && {ivar}.any? {{ |record| !record.marked_for_destruction? }}\n  end\n\n  def __nested_{name}_marked\n    return true if !{doomed}.nil? && {doomed}.any? {{ |record| record.marked_for_destruction? }}\n    return false unless {name}_loaded?\n    __rh_target = {name}\n    !__rh_target.nil? && __rh_target.marked_for_destruction?\n  end\n\n",
            destroy_target = destroy_marked(&format!("        self.{foreign_key} = nil\n"), "throw :abort if __rh_target.persisted? && !__rh_target.destroy")
        ),
        Kind::Through => through_source(name, &copied),
        Kind::HasMany | Kind::HasOne => {
            // Not on every save: Rails leaves a list alone that the save was given nothing for, unread or as it was read.
            let given = if *kind == Kind::HasMany { format!("    __rh_given = !{ivar}.nil? || !{doomed}.nil?\n") } else { String::new() };
            let reset = if *kind == Kind::HasMany { format!("    reload_{name} if __rh_given\n") } else { destroy_marked("", "__rh_target.destroy if __rh_target.persisted?") };
            let set_type = polymorphic_type
                .as_ref()
                .map(|(column, owner_type)| format!("        child.{column} = \"{owner_type}\"\n"))
                .unwrap_or_default();
            let clear_type = polymorphic_type
                .as_ref()
                .map(|(column, _)| format!("      old.{column} = nil\n"))
                .unwrap_or_default();
            let remove = match replace {
                Replace::No => String::new(),
                Replace::Destroy => "      old.destroy\n".to_string(),
                Replace::Delete => "      old.delete\n".to_string(),
                Replace::Nullify => format!(
                    "      old.{foreign_key} = nil\n{clear_type}      raise ActiveRecord::RecordNotSaved, \"Failed to remove the existing associated {name}. The record failed to save after its foreign key was set to nil.\" unless old.save\n"
                ),
            };
            let replace_old = if remove.is_empty() {
                String::new()
            } else {
                // Before the save: a failing nullify raises with nothing
                // written, as Rails' rollback leaves it.
                format!(
                    "  def __nested_{name}_replace\n    unless {replaced}.nil?\n      old = {replaced}\n      {replaced} = nil\n{remove}    end\n  end\n\n  before_save :__nested_{name}_replace\n\n"
                )
            };
            replace_old + &format!(
                "  def __nested_{name}_save\n{given}    unless {ivar}.nil?\n      children = {ivar}\n      {ivar} = nil\n      begin\n        children.each do |child|\n          next if child.marked_for_destruction?\n          child.{foreign_key} = id\n{set_type}          child.save!\n        end\n      rescue StandardError\n        {ivar} = children\n        raise\n      end\n    end\n{destroy_doomed}{reset}  end\n\n  after_save :__nested_{name}_save\n\n"
            )
        }
    };
    // The save ends the built record's time as the pending target.
    let save = if matches!(kind, Kind::HasMany | Kind::Through) {
        save
    } else {
        save.replacen(&format!("  def __nested_{name}_save\n"), &format!("  def __nested_{name}_save\n    __rh_built = {built}\n    {built} = nil\n"), 1).replacen(
            &format!("        {ivar} = children\n"),
            &format!("        {ivar} = children\n        {built} = __rh_built\n"),
            1,
        )
    };
    // The lambda's body replaces this placeholder's once ingested
    // (`expand`).
    let reject_method = if matches!(reject_if, Some(RejectIf::Lambda(..))) {
        format!("  def __nested_{name}_reject(attributes)\n    false\n  end\n\n")
    } else {
        String::new()
    };
    // The declaration's limit replaces this placeholder's body once ingested (`expand`).
    let limit_method = if limit.is_some() { format!("  def __nested_{name}_limit\n    0\n  end\n\n") } else { String::new() };
    writer + &reject_method + &limit_method + &validate + &save
}

/// The checks and the save of a list through a join, whose new records and rows `has_many_hold` keeps. `__nested_<name>_save` is
/// called back from there, before the new records are saved, as Rails takes the marked ones off first.
fn through_source(name: &str, copied: &str) -> String {
    format!(
        r#"  def __nested_{name}_valid
    return if @__nested_{name}_validating
    @__nested_{name}_validating = true
    begin
      added = []
      known = __known_{name}
      (known + __unsaved_{name}.reject {{ |one| known.any? {{ |other| other.equal?(one) }} }}).each do |child|
        next if child.destroyed? || child.marked_for_destruction?
        next unless new_record? || child.new_record? || child.changed?
        next if child.valid?
{copied}      end
    ensure
      @__nested_{name}_validating = false
    end
  end

  validate :__nested_{name}_valid

  def __nested_{name}_save
    # Not `destroy` on the record: only its row in the join goes.
    __known_{name}.select {{ |child| child.marked_for_destruction? }}.each {{ |child| {name}.destroy(child) }}
    __known_{name}.each {{ |child| child.save! if !child.new_record? && child.changed? }}
  end

"#
    )
}

/// Expand every reproducible declaration into model source, in place.
/// Run for a target whose runtime the generated source is verified on
/// (`BuildTarget::lowers_nested_attributes`), after ingest, so a concern's
/// `included do` declaration has been spliced into its includers.
pub(crate) fn expand(app: &mut App) {
    let snapshot: Vec<Model> = app.models.clone();
    let sti_bases = sti_bases(app);
    for model in &mut app.models {
        // Each declaration's generated items, keyed by its index: they take
        // its place, as Rails adds the validation and save callbacks where
        // `accepts_nested_attributes_for` is called (an association's errors
        // list before a later `validates`'s).
        let mut generated: Vec<(usize, Vec<ModelBodyItem>)> = Vec::new();
        for (index, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let Some((targets, mut items)) = expansion(model, expr, &snapshot, &sti_bases, &app.sources) else { continue };
            for target in &targets {
                let Some(limit) = &target.limit else { continue };
                let method_name = format!("__nested_{}_limit", target.name);
                for item in &mut items {
                    if let ModelBodyItem::Method { method, .. } = item
                        && method.name.as_str() == method_name
                    {
                        method.body = limit.clone();
                    }
                }
            }
            for target in &targets {
                let Some(RejectIf::Lambda(param, body)) = &target.reject_if else { continue };
                let method_name = format!("__nested_{}_reject", target.name);
                for item in &mut items {
                    if let ModelBodyItem::Method { method, .. } = item
                        && method.name.as_str() == method_name
                    {
                        method.body = renamed(body, param, &Symbol::from("attributes"));
                    }
                }
            }
            generated.push((index, items));
        }
        if generated.is_empty() {
            continue;
        }
        let body = std::mem::take(&mut model.body);
        for (index, item) in body.into_iter().enumerate() {
            match generated.iter().position(|(i, _)| *i == index) {
                Some(at) if is_declaration(&item) => model.body.append(&mut generated[at].1),
                _ => model.body.push(item),
            }
        }
    }
}

/// The associations `expr`, a declaration in `model`'s body, names, and the items that take its place.
fn expansion(
    model: &Model,
    expr: &Expr,
    models: &[Model],
    sti_bases: &crate::det::HashMap<String, String>,
    sources: &[crate::span::SourceFile],
) -> Option<(Vec<Target>, Vec<ModelBodyItem>)> {
    let (names, options) = declaration(expr)?;
    let targets = targets(model, &names, &options, models, sti_bases, sources)?;
    let src = format!("class {}\n{}end\n", model.name.0.as_str().replace("::", "__"), targets.iter().map(source).collect::<String>());
    let items = ingest_source(&src, &model.name)?;
    Some((targets, items))
}

/// Whether [`expand`] takes `expr`, a statement of `model`'s body.
pub(crate) fn expands(app: &App, model: &Model, expr: &Expr) -> bool {
    declaration(expr).is_some() && expansion(model, expr, &app.models, &sti_bases(app), &app.sources).is_some()
}

/// One error per declaration [`expand`] would take, on a target that does not expand it: nothing else reports it there.
pub(crate) fn refuse(app: &App, target: &str) -> Vec<crate::diagnostic::Diagnostic> {
    let mut out = Vec::new();
    for model in &app.models {
        for item in &model.body {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            if expands(app, model, expr) {
                out.push(crate::diagnostic::Diagnostic::unsupported(
                    expr.span,
                    Some(Symbol::from(target)),
                    "accepts_nested_attributes_for",
                    format!("`accepts_nested_attributes_for` in `{}` runs only on the Ruby family, so it would be dropped from the output", model.name.0.as_str()),
                ));
            }
        }
    }
    out
}

/// Each library class whose ancestry reaches a model, to that model: an STI subclass and its base.
fn sti_bases(app: &App) -> crate::det::HashMap<String, String> {
    let models: crate::det::HashSet<&str> = app.models.iter().map(|m| m.name.0.as_str()).collect();
    let parents: crate::det::HashMap<&str, &str> = app
        .library_classes
        .iter()
        .filter(|c| !c.is_module)
        .filter_map(|c| c.parent.as_ref().map(|p| (c.name.0.as_str(), p.0.as_str())))
        .collect();
    let mut out = crate::det::HashMap::default();
    for (&class, _) in &parents {
        let mut current = class;
        let mut steps = 0;
        while let Some(&parent) = parents.get(current) {
            if models.contains(parent) {
                out.insert(class.to_string(), parent.to_string());
                break;
            }
            current = parent;
            steps += 1;
            if steps > 16 {
                break;
            }
        }
    }
    out
}

/// `has_many :x, autosave: true` (without `accepts_nested_attributes_for`,
/// which already generates it) and `belongs_to :x, autosave: true`: the
/// same validation and save of the loaded target the app changed, after
/// the declaration.
pub(crate) fn expand_autosave(app: &mut App) {
    let sources = app.sources.clone();
    let snapshot: Vec<Model> = app.models.clone();
    // Anywhere in the app: the target may be of a subclass, or have it from a parent or a concern.
    let is_save = |m: &crate::dialect::MethodDef| m.name.as_str() == "save" && m.receiver == crate::dialect::MethodReceiver::Instance;
    let own_save = snapshot.iter().any(|m| m.methods().any(is_save)) || app.library_classes.iter().any(|c| c.methods().any(is_save));
    for model in &mut app.models {
        let body = std::mem::take(&mut model.body);
        let defined: Vec<String> = body
            .iter()
            .filter_map(|item| match item {
                ModelBodyItem::Method { method, .. } => Some(method.name.as_str().to_string()),
                _ => None,
            })
            .collect();
        for item in body {
            let generated = match &item {
                ModelBodyItem::Association { assoc: crate::dialect::Association::HasMany { name, target, through: None, .. }, .. }
                    if !defined.iter().any(|d| *d == format!("__autosave_{}_save", name.as_str()))
                        && declares_autosave(&sources, item.span()) =>
                {
                    let src = format!(
                        "class {}\n{}end\n",
                        model.name.0.as_str().replace("::", "__"),
                        autosave_source(name.as_str(), target.0.as_str(), &humanize(name.as_str()), "", false)
                    );
                    ingest_source(&src, &model.name)
                }
                ModelBodyItem::Association {
                    assoc: crate::dialect::Association::BelongsTo { name, target, foreign_key, primary_key, polymorphic: false, .. },
                    ..
                } if !defined.iter().any(|d| *d == format!("__autosave_{}_save", name.as_str()))
                    && declares_autosave(&sources, item.span()) =>
                {
                    let skip_validate = declared_option(&sources, item.span(), "validate") == Some(false);
                    let assoc_pk = crate::lower::scope_chain::association_primary_key(&snapshot, target, primary_key.as_ref());
                    let src = format!(
                        "class {}\n{}end\n",
                        model.name.0.as_str().replace("::", "__"),
                        belongs_to_autosave_source(
                            name.as_str(),
                            foreign_key.as_str(),
                            assoc_pk.as_str(),
                            &humanize(name.as_str()),
                            skip_validate,
                            own_save,
                        )
                    );
                    ingest_source(&src, &model.name)
                }
                _ => None,
            };
            model.body.push(item);
            if let Some(items) = generated {
                model.body.extend(items);
            }
        }
    }
}

/// The autosave half of a `belongs_to ..., autosave: true`: a loaded
/// parent that is new or changed is validated with the owner (unless
/// `validate: false`) and saved before the owner so the owner carries
/// its configured association key. Not validated again by that save, and
/// the owner is not saved where it is refused, as in Rails. One the owner has no key of is saved whatever it is: what it
/// saves with it (`lamps_attributes=`) does not show in `changed?`. One destroyed since is left alone.
fn belongs_to_autosave_source(name: &str, foreign_key: &str, assoc_pk: &str, human: &str, skip_validate: bool, own_save: bool) -> String {
    let valid_block = if skip_validate {
        String::new()
    } else {
        let copied = copied_errors(name, human, "");
        format!(
            "  def __autosave_{name}_valid\n    return if @__autosave_{name}_validating\n    return unless {name}_loaded?\n    child = self.{name}\n    return if child.nil?\n    return if child.marked_for_destruction?\n    return unless child.new_record? || child.changed?\n    @__autosave_{name}_validating = true\n    begin\n      return if child.valid?\n      added = []\n{copied}    ensure\n      @__autosave_{name}_validating = false\n    end\n  end\n\n  validate :__autosave_{name}_valid\n\n"
        )
    };
    // `save(validate: false)` is lowered to a call that no `save` of the app's sees.
    let save = if own_save && !skip_validate { "save" } else { "save(validate: false)" };
    format!(
        "{valid_block}  def __autosave_{name}_save\n    return unless {name}_loaded?\n    child = self.{name}\n    return if child.nil? || child.destroyed?\n    if child.marked_for_destruction?\n      self.{foreign_key} = nil\n      throw :abort if child.persisted? && !child.destroy\n      return\n    end\n    __rh_keyed = !self.{foreign_key}.nil? && self.{foreign_key} != 0\n    __rh_changed = child.new_record? || child.changed?\n    __rh_saves = __rh_changed || !__rh_keyed\n    __rh_saved = __rh_saves ? child.{save} : true\n    throw :abort if __rh_changed && !__rh_saved\n    if __rh_saves && self.{foreign_key} != child.{assoc_pk}\n      self.{foreign_key} = child.{assoc_pk}\n      @{name}_cache = child\n      @{name}_loaded = true\n    end\n  end\n\n  before_save :__autosave_{name}_save\n\n  def __autosave_{name}_marked\n    return false unless {name}_loaded?\n    child = self.{name}\n    !child.nil? && child.marked_for_destruction?\n  end\n\n"
    )
}

/// Does the declaration at `span` pass `autosave: true`?
pub(crate) fn declares_autosave(sources: &[crate::span::SourceFile], span: crate::span::Span) -> bool {
    declared_option(sources, span, "autosave") == Some(true)
}

/// The declaration at `span`'s `key:` option: `Some(true)` for a `true`
/// literal, `Some(false)` for any other value, `None` when it isn't given.
fn declared_option(sources: &[crate::span::SourceFile], span: crate::span::Span, key: &str) -> Option<bool> {
    option_value(sources, span, key, |value| value.as_true_node().is_some())
}

/// `autosave: false`. Not `nil`, which Rails reads as the option left out.
pub(crate) fn declares_no_autosave(sources: &[crate::span::SourceFile], span: crate::span::Span) -> bool {
    option_value(sources, span, "autosave", |value| value.as_false_node().is_some()) == Some(true)
}

fn option_value<T>(sources: &[crate::span::SourceFile], span: crate::span::Span, key: &str, read: impl Fn(&ruby_prism::Node<'_>) -> T) -> Option<T> {
    let file = (span.file.0 as usize).checked_sub(1).and_then(|i| sources.get(i))?;
    let text = file.text.get(span.start as usize..span.end as usize)?;
    let result = ruby_prism::parse(text.as_bytes());
    let root = result.node();
    let call = root.as_program_node().and_then(|p| p.statements().body().iter().next()).and_then(|n| n.as_call_node())?;
    let args = call.arguments()?;
    args.arguments().iter().filter_map(|a| a.as_keyword_hash_node()).find_map(|hash| {
        hash.elements().iter().filter_map(|e| e.as_assoc_node()).find_map(|assoc| {
            assoc.key().as_symbol_node().is_some_and(|k| k.unescaped() == key.as_bytes()).then(|| read(&assoc.value()))
        })
    })
}

/// A declaration option's value, as the inverse rule reads it.
#[derive(Debug, PartialEq)]
enum OptionValue {
    /// A Symbol or String literal.
    Name(String),
    /// `false` or `nil`.
    Off,
    /// Anything else.
    Other,
}

/// Whether the owner's association `name` is declared with `inverse_of: false`.
pub(super) fn inverse_off(model: &Model, name: &Symbol, sources: &[crate::span::SourceFile]) -> bool {
    model
        .spanned_associations()
        .filter(|(_, a)| a.name() == name)
        .last()
        .is_some_and(|(span, _)| declared_value(sources, span, "inverse_of") == Some(OptionValue::Off))
}

/// The declaration at `span`'s `key:` option, `None` when it isn't given.
fn declared_value(sources: &[crate::span::SourceFile], span: crate::span::Span, key: &str) -> Option<OptionValue> {
    let file = (span.file.0 as usize).checked_sub(1).and_then(|i| sources.get(i))?;
    let text = file.text.get(span.start as usize..span.end as usize)?;
    let result = ruby_prism::parse(text.as_bytes());
    let root = result.node();
    let call = root.as_program_node().and_then(|p| p.statements().body().iter().next()).and_then(|n| n.as_call_node())?;
    let args = call.arguments()?;
    args.arguments().iter().filter_map(|a| a.as_keyword_hash_node()).find_map(|hash| {
        hash.elements().iter().filter_map(|e| e.as_assoc_node()).find_map(|assoc| {
            assoc.key().as_symbol_node().is_some_and(|k| k.unescaped() == key.as_bytes()).then(|| {
                let value = assoc.value();
                if value.as_false_node().is_some() || value.as_nil_node().is_some() {
                    OptionValue::Off
                } else if let Some(name) = super::util::symbol_or_string_value(&value) {
                    OptionValue::Name(name)
                } else {
                    OptionValue::Other
                }
            })
        })
    })
}

/// The body items of `src`'s one class, ingested as model source under
/// its own isolated scope (as `delegate` forwarders are).
fn ingest_source(src: &str, owner: &crate::ident::ClassId) -> Option<Vec<ModelBodyItem>> {
    let (items, diags) = crate::ingest::prism::scope(|| -> Option<Vec<ModelBodyItem>> {
        let result = crate::ingest::prism::parse(src.as_bytes(), "<nested_attributes>");
        let root = result.node();
        let class = root.as_program_node()?.statements().body().iter().next()?.as_class_node()?;
        let body = class.body()?;
        let mut out = Vec::new();
        for stmt in super::util::flatten_statements(body) {
            out.extend(
                super::model::ingest_model_body_items(&stmt, owner, "<nested_attributes>", Vec::new(), None, &Default::default())
                    .ok()?,
            );
        }
        Some(out)
    });
    if !diags.is_empty() {
        return None;
    }
    items
}
