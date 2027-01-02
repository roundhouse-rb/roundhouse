//! Send handling for the body-typer.
//!
//! Everything the `ExprNode::Send` arm of `compute` needs beyond
//! `analyze_expr`'ing the receiver/args/block: dispatch against a
//! receiver's `ClassInfo` or the primitive method tables, seed block
//! parameters from the receiver-aware signature, and propagate block
//! return types back to the call's result type.
//!
//! The primitive method tables (`array_method`, `hash_method`,
//! `str_method`, `int_method`) are the main growth surface here —
//! every method from Ruby's core we want to type for a target lives
//! in one of them. This file owns that catalog.

use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};
use crate::ty::{FnTy, Ty};

use super::{BodyTyper, ClassInfo, Ctx, union_many, union_of, unknown};

pub(super) fn literal_array_extreme_ty(recv: &Expr, method: &Symbol, args: &[Expr], has_block: bool) -> Option<Ty> {
    if !matches!(method.as_str(), "max" | "min") || !args.is_empty() || has_block {
        return None;
    }
    let array = match &*recv.node {
        ExprNode::Array { .. } => recv,
        ExprNode::Send { recv: Some(array), method, args, block: None, .. }
            if method.as_str() == "compact" && args.is_empty() => array,
        _ => return None,
    };
    let ExprNode::Array { elements, .. } = &*array.node else { return None };
    if elements.is_empty() || elements.iter().any(|element| matches!(&*element.node, ExprNode::Splat { .. })) {
        return None;
    }
    if !elements.iter().any(|element| element.ty.as_ref().is_some_and(definitely_present)) {
        return None;
    }
    let Some(Ty::Array { elem }) = recv.ty.as_ref() else { return None };
    Some((**elem).clone().strip_nil())
}

/// `URI::RFC2396_PARSER.extract` with a block yields each URL and answers nil.
/// A literal block (or `&:sym`) is a Lambda here; a forwarded `&blk` may be
/// nil at runtime, which answers the URLs, so it can be either.
pub(super) fn uri_extract_block_ty(recv_ty: Option<&Ty>, method: &Symbol, block: Option<&Expr>) -> Option<Ty> {
    let block = block?;
    // A parser that may be nil is still the parser where the call returns.
    if method.as_str() != "extract"
        || !matches!(recv_ty?.clone().strip_nil(), Ty::Class { id, .. } if id.0.as_str() == "URI::RFC2396_Parser")
    {
        return None;
    }
    if matches!(&*block.node, ExprNode::Lambda { .. }) {
        return Some(Ty::Nil);
    }
    Some(union_of(Ty::Array { elem: std::sync::Arc::new(Ty::Str) }, Ty::Nil))
}

fn definitely_present(ty: &Ty) -> bool {
    match ty {
        Ty::Nil | Ty::Bottom | Ty::Untyped | Ty::Var { .. } => false,
        Ty::Union { variants } => variants.iter().all(definitely_present),
        _ => true,
    }
}

/// Hash methods that yield one `[key, value]` pair (CRuby 4.0.5). The
/// others `block_params_for` types for a Hash (`select`, `filter`,
/// `reject`) yield two values, so a lone parameter gets the key.
const HASH_PAIR_METHODS: [&str; 22] = [
    "each", "each_pair", "reverse_each", "map", "collect", "flat_map", "collect_concat", "any?", "all?",
    "none?", "count", "find", "detect", "sort_by", "min_by", "max_by", "group_by",
    "partition", "sum", "filter_map", "minmax_by", "find_all",
];

/// The Enumerator a blockless Hash method answers (`h.transform_values`), read where `with_index` chains onto it.
/// Without a block those methods type as the Hash itself, which has no `with_index`.
pub(crate) struct HashEnumerator<'e> {
    method: &'e str,
    key: &'e Ty,
    value: &'e Ty,
}

impl<'e> HashEnumerator<'e> {
    /// The enumerator under `recv.with_index { … }` or `recv.each_with_index { … }`.
    pub(crate) fn walked_by(recv: Option<&'e Expr>, method: &Symbol) -> Option<Self> {
        if !matches!(method.as_str(), "with_index" | "each_with_index") {
            return None;
        }
        let ExprNode::Send { recv: Some(hash), method, args, block: None, .. } = &*recv?.node else { return None };
        let Some(Ty::Hash { key, value }) = hash.ty.as_ref() else { return None };
        let method = method.as_str();
        let known = matches!(method, "transform_values" | "transform_values!" | "transform_keys" | "transform_keys!"
            | "select" | "filter" | "reject" | "each" | "each_pair");
        (known && args.is_empty()).then_some(HashEnumerator { method, key, value })
    }

    /// What the block is given: what the method yields, and its index.
    fn block_params(&self) -> Vec<Ty> {
        let yielded = match self.method {
            "transform_values" | "transform_values!" => self.value.clone(),
            "transform_keys" | "transform_keys!" => self.key.clone(),
            _ => Ty::Tuple { elems: vec![self.key.clone(), self.value.clone()].into() },
        };
        vec![yielded, Ty::Int]
    }

    /// The walk answers what the method does with that block.
    pub(super) fn answer(&self, block_ret: Ty) -> Ty {
        let (key, value) = match self.method {
            "transform_values" | "transform_values!" => (self.key.clone(), block_ret),
            "transform_keys" | "transform_keys!" => (block_ret, self.value.clone()),
            _ => (self.key.clone(), self.value.clone()),
        };
        Ty::Hash { key: std::sync::Arc::new(key), value: std::sync::Arc::new(value) }
    }
}

/// What a yield supplies one optional parameter of its block.
#[derive(Clone, Debug)]
pub(super) enum OptionalSlot {
    /// A value on every yield: the default is never used.
    Given(Ty),
    /// A value, or nothing, which leaves the default.
    Maybe(Ty),
}

impl OptionalSlot {
    pub(super) fn bind(&self, default: Ty) -> Ty {
        match self {
            OptionalSlot::Given(ty) | OptionalSlot::Maybe(ty) if ty.is_open() => default,
            OptionalSlot::Given(ty) => ty.clone(),
            OptionalSlot::Maybe(ty) => union_of(ty.clone(), default),
        }
    }
}

impl<'a> BodyTyper<'a> {
    /// `record[:column]` / `read_attribute(:column)` (and their writer
    /// twins) are schema-indexed APIs.  The generic ActiveRecord catalog
    /// can only describe their fallback shape, but a literal key and a
    /// concrete model receiver make the exact column type available.
    ///
    /// Only an ActiveRecord record's, or a graphql-ruby input object's
    /// (whose `[]` reads the argument of the key's name): another class's
    /// `[]` is its own method, whatever a method of the key's name answers.
    /// A gem's `self[:dn].first`, with `[]` answering an Array, read `dn`'s
    /// String.
    pub(super) fn column_attribute_access_ty(
        &self,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        args: &[Expr],
    ) -> Option<Ty> {
        let model = match recv_ty? {
            Ty::Class { id, .. } => id,
            _ => return None,
        };
        let key_arg = match method.as_str() {
            "[]" | "read_attribute" if args.len() == 1 => &args[0],
            "[]=" | "write_attribute" if args.len() == 2 => &args[0],
            _ => return None,
        };
        let info = self.classes().get(model)?;
        if !info.active_record_model && !info.reads_arguments_by_key {
            return None;
        }
        let methods = &info.instance_methods;
        let entry = match &*key_arg.node {
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => methods.get(value),
            ExprNode::Lit { value: crate::expr::Literal::Str { value } } => {
                methods.get(&Symbol::from(value.as_str()))
            }
            _ => None,
        }?;
        // A reader declared as a method (an RBS or Sorbet signature, an
        // input object's argument) is its return type, not the method.
        Some(match entry {
            Ty::Fn(fn_ty) => (*fn_ty.ret).clone(),
            other => other.clone(),
        })
    }

    /// `Book.find(ids)`, on a receiver `lower::scope_chain` can ask as a relation: not `self.class`, nor a class held in a
    /// variable, whose finder takes one id.
    pub(super) fn list_find_of_a_class(&self, expr: &crate::expr::Expr, ty: Ty, ctx: &Ctx) -> Ty {
        let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else { return ty };
        let Ty::Class { id, .. } = &ty else { return ty };
        let on_class = match recv.as_ref().map(|r| &*r.node) {
            None | Some(ExprNode::SelfRef) => ctx.class_side && matches!(ctx.self_ty.as_ref(), Some(Ty::Class { id: own, .. }) if own == id),
            Some(ExprNode::Const { .. }) => matches!(recv.as_ref().and_then(|r| r.ty.as_ref()), Some(Ty::Class { id: own, .. }) if own == id),
            _ => false,
        };
        if on_class
            && method.as_str() == "find"
            && array_find(method, args, None)
            && !matches!(&*args[0].node, ExprNode::Splat { .. })
            && !self.one_composite_key(id, args)
            && super::ClassInfo::active_record_class(self.classes(), id)
            && !super::ClassInfo::source_class_method(self.classes(), id, method)
        {
            return Ty::Array { elem: std::sync::Arc::new(ty) };
        }
        ty
    }

    /// `Book.find(params[:ids])` where the call made on it is a list's and no record's: the request sent a list.
    pub(super) fn found_by_a_sent_list(&self, found: &crate::expr::Expr, asked: &Symbol, ctx: &Ctx) -> Option<Ty> {
        let ExprNode::Send { recv, method, args, block: None, .. } = &*found.node else { return None };
        let (Some(Ty::Class { id, .. }), [key]) = (found.ty.as_ref(), args.as_slice()) else { return None };
        if recv.is_none() && !(ctx.class_side && matches!(ctx.self_ty.as_ref(), Some(Ty::Class { id: own, .. }) if own == id)) {
            return None;
        }
        let sent = match key.ty.as_ref()? {
            Ty::Untyped => true,
            Ty::Union { variants } if variants.iter().all(|v| matches!(v, Ty::Untyped | Ty::Var { .. } | Ty::Nil)) => true,
            // `params.require(:ids)`, whose value is a Hash's unless a list was sent.
            Ty::Class { id, .. } if id.0.as_str() == "ActionController::Parameters" => true,
            Ty::Var { .. } => true,
            ty => is_request_row(ty),
        };
        let composite = || self.classes().get(id).is_some_and(|cls| matches!(cls.class_methods.get(&Symbol::from("primary_key")).map(unwrap_fn_ret), Some(Ty::Array { .. })));
        (method.as_str() == "find"
            // How many a splat gives decides between a record and a list.
            && !matches!(&*key.node, ExprNode::Splat { .. })
            && sent
            && (matches!(asked.as_str(), "each" | "size" | "length") || ENUMERABLE_METHODS.contains(&asked.as_str()))
            && super::ClassInfo::active_record_class(self.classes(), id)
            && !super::ClassInfo::source_class_method(self.classes(), id, method)
            && !self.declares_instance_method(id, asked)
            && !self.declares_instance_method(id, &Symbol::from("method_missing"))
            && !self.reads_generated(id, asked)
            && !composite())
        .then(|| Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: id.clone(), args: vec![].into() }) })
    }

    /// `find([1, 2])` of a model keyed on several columns: the list is one key, not two.
    fn one_composite_key(&self, model: &ClassId, args: &[Expr]) -> bool {
        fn is_key(ty: &Ty) -> bool {
            match ty {
                Ty::Array { .. } | Ty::Tuple { .. } => true,
                Ty::Union { variants } => !variants.is_empty() && variants.iter().all(is_key),
                _ => false,
            }
        }
        if matches!(args.first().map(|a| &*a.node), Some(ExprNode::Array { elements, .. }) if elements.is_empty()) {
            return false;
        }
        self.classes().get(model).is_some_and(|cls| matches!(cls.class_methods.get(&Symbol::from("primary_key")).map(unwrap_fn_ret), Some(Ty::Array { .. })))
            && !matches!(args.first().and_then(|a| a.ty.as_ref()), Some(Ty::Array { elem }) if is_key(elem))
    }

    /// `pluck(:col)` / `pick(:col)` on a relation over a known model.
    ///
    /// The class-side registration in `analyze/mod.rs` types these
    /// `Array<Untyped>` because "column type unknowable from the name
    /// alone" — true of the METHOD, false of the CALL. Here the column
    /// is a literal Symbol or String and the model is known, so the schema
    /// answers: `sessions.pluck(:ip_address)` is `Array[Str]`, not an
    /// open var.
    ///
    /// That distinction is what `compact_blank` needs. `lower::blank`
    /// grounds ActiveSupport's blank family through the ELEMENT type
    /// and files residue when it cannot; campfire's
    /// `sessions.pluck(:ip_address).compact_blank.uniq` was the residue
    /// entry, and an untyped element is exactly the receiver every
    /// strict target cannot compile ([[feedback_types_are_performance_
    /// avoid_bags]]).
    ///
    /// Multiple columns produce a tuple in argument order, preserving
    /// each column's type even when the columns have different types.
    fn column_projection(
        &self,
        model: &ClassId,
        method: &Symbol,
        args: &[Expr],
    ) -> Option<Ty> {
        if !matches!(method.as_str(), "pluck" | "pick") {
            return None;
        }
        if args.is_empty() {
            return None;
        }
        let cls = self.classes().get(model)?;
        let columns = args
            .iter()
            .map(|arg| {
                let name = match &*arg.node {
                    ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.clone(),
                    ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Symbol::from(value.as_str()),
                    _ => return None,
                };
                let name = crate::schema::pluck_argument(
                    name,
                    cls.attributes.fields.contains_key(&Symbol::from("id")),
                    cls.primary_key.as_ref(),
                );
                // Not the reader's type, which the app may have replaced: a query answers the label whatever it does.
                if cls.label_columns.contains(&name) {
                    return Some(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() });
                }
                if cls.attributes.fields.is_empty() {
                    cls.instance_methods.get(&name).cloned()
                } else {
                    cls.attributes.fields.get(&name).cloned()
                }
            })
            .collect::<Option<Vec<_>>>()?;
        let col_ty = if columns.len() == 1 {
            columns.into_iter().next()?
        } else {
            Ty::Tuple { elems: columns.into() }
        };
        Some(match method.as_str() {
            // `pick` is `pluck(...).first` — the column value, or nil
            // when the relation is empty.
            "pick" => Ty::Union { variants: vec![col_ty, Ty::Nil].into() },
            _ => Ty::Array { elem: std::sync::Arc::new(col_ty) },
        })
    }

    /// `reader_projection` where the reader is surely the column's: `Enumerable#pluck` reads `record[:name]`, which no `def name`
    /// answers, and nil for a name that is no column.
    pub(super) fn plain_column_projection(&self, recv: &Ty, columns: &[Symbol]) -> Option<Ty> {
        let Ty::Array { elem } = recv else { return None };
        // Not a nil element's own answer: the read raises on it, as Rails' does.
        let elem = match &**elem {
            Ty::Union { variants } => {
                let mut records = variants.iter().filter(|variant| !matches!(variant, Ty::Nil));
                records.next().filter(|_| records.next().is_none())?
            }
            elem => elem,
        };
        let Ty::Class { id, .. } = elem else { return None };
        let model = self.classes().get(id).filter(|class| class.active_record_model)?;
        if !columns.iter().all(|name| model.has_schema_column(name) && !self.defines_reader(id, name, 0)) {
            return None;
        }
        self.reader_projection(&Ty::Array { elem: std::sync::Arc::new(elem.clone()) }, columns)
    }

    fn defines_reader(&self, id: &ClassId, name: &Symbol, depth: usize) -> bool {
        let Some(class) = self.classes().get(id) else { return false };
        depth > 32
            || class.overridden_attributes.contains(name)
            || class.source_instance_methods.contains(name)
            || class.includes.iter().chain(&class.parent).any(|above| self.defines_reader(above, name, depth + 1))
    }

    pub(super) fn defines_update(&self, id: &ClassId, depth: usize) -> bool {
        let Some(class) = self.classes().get(id) else { return false };
        depth > 32
            || ["update", "update!"].iter().any(|name| class.source_instance_methods.contains(&Symbol::from(*name)))
            || class.includes.iter().chain(&class.parent).any(|above| self.defines_update(above, depth + 1))
    }

    pub(super) fn reader_projection(&self, recv: &Ty, columns: &[Symbol]) -> Option<Ty> {
        let id = match recv {
            Ty::Array { elem } => match elem.as_ref() {
                Ty::Class { id, .. } => id,
                _ => return None,
            },
            Ty::Relation { of } => of,
            Ty::Union { variants } => {
                let projected = variants.iter().map(|ty| self.reader_projection(ty, columns))
                    .collect::<Option<Vec<_>>>()?;
                return Some(union_many(projected));
            }
            _ => return None,
        };
        let fields = columns.iter().map(|name| {
            let mut current = Some(id);
            for _ in 0..32 {
                let class = self.classes().get(current?)?;
                if let Some(ty) = class.instance_methods.get(name) {
                    return Some(match ty {
                        Ty::Fn(fn_ty) => fn_ty.ret.as_ref().clone(),
                        value => value.clone(),
                    });
                }
                current = class.parent.as_ref();
            }
            None
        }).collect::<Option<Vec<_>>>()?;
        let elem = if fields.len() == 1 { fields.into_iter().next()? } else { Ty::Tuple { elems: fields.into() } };
        Some(Ty::Array { elem: std::sync::Arc::new(elem) })
    }

    /// Rails' per-column dynamic finders (`find_by_<attr>`,
    /// `find_by_<attr>!`) are generated at runtime for any real column —
    /// the same shape `find_by`/`find_by!` already type, just spelled
    /// with the attribute baked into the method name instead of passed
    /// as a keyword. Column existence is checked against the model's
    /// actual schema table (`ClassInfo::has_schema_column` — the same
    /// check the arel lowerer's `normalize_dynamic_finder_send` makes,
    /// #558): an attribute no known column backs isn't a dynamic
    /// finder (and the pipeline has no runtime for inventing one), so
    /// it falls through to "no known method" rather than guessing. This
    /// runs only once the caller has already checked `class_methods`
    /// for the name (see the call site), so a real class method of this
    /// shape — a `has_secure_password` token finder, say — still wins.
    fn dynamic_finder_ty(&self, model: &ClassId, method: &Symbol) -> Option<Ty> {
        if ClassInfo::class_method_ownership_unknown(self.classes(), model, method)
            || self.source_class_side(model, method)
            || self.source_class_side(model, &Symbol::from("method_missing"))
        {
            return None;
        }
        let (base, bang) = match method.as_str().strip_suffix('!') {
            Some(base) => (base, true),
            None => (method.as_str(), false),
        };
        let attr = base.strip_prefix("find_by_")?;
        if attr.is_empty() {
            return None;
        }
        if ClassInfo::schema_column_owner(self.classes(), model, &Symbol::from(attr)).is_none() {
            return None;
        }
        // Rails' generated method delegates to find_by / find_by!. A
        // source delegate owns the return, even when its body is not yet
        // harvested; never replace that unknown with a record promise.
        for delegate in if bang { &["find_by!", "find_by"][..] } else { &["find_by"][..] } {
            let delegate = Symbol::from(*delegate);
            if ClassInfo::source_class_method(self.classes(), model, &delegate) {
                let ret = ClassInfo::source_class_method_type(self.classes(), model, &delegate)
                    .map(unwrap_fn_ret).unwrap_or(Ty::Untyped);
                return Some(if bang && delegate.as_str() == "find_by" { ret.strip_nil() } else { ret });
            }
        }
        let kind = if bang {
            crate::catalog::ReturnKind::SelfType
        } else {
            crate::catalog::ReturnKind::SelfOrNil
        };
        Some(crate::analyze::instantiate_return_kind(kind, model))
    }

    /// `rel.group(:col).count` — Rails' GROUPED count, a Hash of
    /// group-key => COUNT rather than the scalar Integer.
    ///
    /// The pipeline already handles this shape end to end:
    /// `lower::group_count` renames the terminal to `group_count`
    /// (splitting the name is what keeps both returns monomorphic — a
    /// `count` answering Integer-or-Hash is the polymorphic-API shape
    /// the runtime avoids), and `ActiveRecord::Relation#group_count`
    /// builds the `SELECT … GROUP BY` and hydrates the Hash. But that
    /// lowering runs on the POST-ANALYZE hook, so the typer still sees
    /// the source spelling `count` and the catalog answers `Int` —
    /// `.keys` on the result then read as a dispatch failure against a
    /// feature the pipeline fully supports (issue #75).
    ///
    /// The shape test mirrors `lower::group_count::rewrite` — zero-arg,
    /// block-less `count` whose receiver chain contains `group(...)`,
    /// walking the same refiners (`having`, `distinct`, `select`, …) —
    /// so the type this reports and the method the lowering actually
    /// emits cannot disagree. `average` switches to a grouped Hash in
    /// Rails too, but no runtime method answers it, so
    /// `analyze::diagnostics` refuses it.
    ///
    /// The key type is the grouped COLUMN's, read off the schema the
    /// same way `column_projection` does — `group(:feed_id).count.keys`
    /// wants `Array[Int]`, not `Array[Untyped]`. Anything the schema
    /// cannot answer (a multi-column group, a String or expression
    /// argument, an unknown column) falls back to `Untyped`, matching
    /// `relation.rbs`'s `Hash[untyped, Integer]`.
    pub(super) fn grouped_count_ty(
        &self,
        recv: Option<&Expr>,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        args: &[Expr],
        block: Option<&Expr>,
    ) -> Option<Ty> {
        let counts = match method.as_str() {
            "count" => args.is_empty() || crate::lower::group_count::takes_column(args),
            "size" => args.is_empty(),
            _ => false,
        };
        if !counts || block.is_some() {
            return None;
        }
        self.grouped_count_hash(recv?, recv_ty?)
    }

    /// The Hash a grouped count answers when `recv` is a grouped
    /// relation chain; `None` when it is not grouped.
    fn grouped_count_hash(&self, recv: &Expr, recv_ty: &Ty) -> Option<Ty> {
        // The receiver of `count` is the `group(...)` result, so its
        // type names the model whose schema owns the grouped column.
        let model = Self::relation_model(recv_ty)?;
        let key = self.chain_group(recv, model)?.and_then(|args| self.grouped_key_ty(model, args)).unwrap_or(Ty::Untyped);
        Some(Ty::Hash { key: std::sync::Arc::new(key), value: std::sync::Arc::new(Ty::Int) })
    }

    /// The one `group(...)` of a chain, past the model's own scopes: `Some(None)` where there are several, or a scope's own,
    /// whose key is no single column's here.
    fn chain_group<'e>(&self, expr: &'e Expr, model: &ClassId) -> Option<Option<&'e [Expr]>> {
        let cls = self.classes().get(model);
        let mut groups: Vec<Option<&[Expr]>> = Vec::new();
        let mut at = Some(expr);
        while let Some(ExprNode::Send { recv, method, args, block: None, .. }) = at.map(|e| &*e.node) {
            if method.as_str() == "group" {
                groups.push(Some(args));
            } else if crate::lower::group_count::drops_groups(method.as_str(), args) {
                break;
            } else if !crate::lower::group_count::keeps_groups(method.as_str(), args) {
                let Some(cls) = cls.filter(|cls| Self::scope_of(cls, model, method)) else { break };
                if cls.grouping_scopes.contains(method) {
                    groups.push(None);
                }
            }
            at = recv.as_ref();
        }
        match groups[..] {
            [] => None,
            [one] => Some(one),
            _ => Some(None),
        }
    }

    /// Whether `method` is a scope of the model's, or a class method that answers a relation of it.
    fn scope_of(cls: &ClassInfo, model: &ClassId, method: &Symbol) -> bool {
        !cls.materializing_scopes.contains(method)
            && cls.class_methods.get(method).is_some_and(|ty| matches!(unwrap_fn_ret(ty), Ty::Relation { of } if of == *model))
    }

    /// The model a relation-typed value is over. Both relation
    /// representations reach here: an inline `Model.where(...)` chain
    /// carries the Array shape, a scope or association read carries
    /// `Ty::Relation`.
    fn relation_model(ty: &Ty) -> Option<&ClassId> {
        match ty {
            Ty::Relation { of } => Some(of),
            Ty::Array { elem } => match &**elem {
                Ty::Class { id, .. } => Some(id),
                _ => None,
            },
            _ => None,
        }
    }

    /// `relation.async_count(column)` — Rails' `count` as an
    /// `ActiveRecord::Promise` of the count: an Integer, or the Hash a
    /// grouped relation counts into, read as `grouped_count_ty` reads
    /// it. The runtime's `Relation#async_count` picks the same two by
    /// the relation's groups. A receiver whose chain cannot be read (a
    /// local or a named scope may hold a grouped relation) counts into
    /// either, so its value stays untyped, as `relation_extreme_ty`
    /// leaves such a receiver's extrema.
    pub(super) fn async_count_ty(
        &self,
        recv: Option<&Expr>,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        args: &[Expr],
        block: Option<&Expr>,
        instance_self: Option<&Ty>,
    ) -> Option<Ty> {
        if method.as_str() != "async_count" || args.len() > 1 || block.is_some() {
            return None;
        }
        let recv_ty = recv_ty?;
        let model = Self::relation_model(recv_ty)?;
        let recv = recv?;
        let count = match self.grouped_count_hash(recv, recv_ty) {
            Some(hash) => hash,
            None if self.direct_relation_chain(recv, model, instance_self) => Ty::Int,
            None => Ty::Untyped,
        };
        Some(crate::analyze::promise::of(count))
    }

    fn group_args_in_count_chain(expr: &Expr) -> Option<&[Expr]> {
        crate::lower::group_count::group_in_relation_chain(expr).map(|g| g.group_args)
    }

    /// The column type a single-symbol `group(:col)` groups by, when the
    /// model's schema answers it. `None` for every other argument shape.
    fn grouped_key_ty(&self, model: &ClassId, args: &[Expr]) -> Option<Ty> {
        let [arg] = args else { return None };
        let ExprNode::Lit { value: crate::expr::Literal::Sym { value: col } } = &*arg.node else {
            return None;
        };
        self.classes().get(model)?.instance_methods.get(col).cloned()
    }

    /// Schema-indexed type for `minimum(:column)` / `maximum(:column)`.
    /// Scalar extrema can return nil for an empty relation; grouped extrema
    /// return a Hash keyed by the recognized group column instead.
    pub(super) fn relation_extreme_ty(
        &self,
        recv: Option<&Expr>,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        args: &[Expr],
        instance_self: Option<&Ty>,
    ) -> Option<Ty> {
        if !matches!(method.as_str(), "minimum" | "maximum" | "average") {
            return None;
        }
        let model = match recv_ty? {
            Ty::Relation { of } => of,
            Ty::Array { elem } => match &**elem {
                Ty::Class { id, .. } => id,
                _ => return None,
            },
            Ty::Class { id, .. } if recv.is_some_and(|r| matches!(&*r.node, ExprNode::Const { .. })) => id,
            _ => return None,
        };
        let [column_arg] = args else { return None };
        let column = match &*column_arg.node {
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.clone(),
            ExprNode::Lit { value: crate::expr::Literal::Str { value } } => {
                Symbol::from(value.as_str())
            }
            _ => return None,
        };
        let class = self.classes().get(model)?;
        let mut value_ty = class.attributes.fields.get(&column)?.clone();
        // Not the text a lowered model stores a date or time as: the relation casts it, as the reader does.
        if *value_ty.peel_nilable() == Ty::Str {
            let read = match class.instance_methods.get(&column) {
                Some(Ty::Fn(f)) => Some(&*f.ret),
                other => other,
            };
            if let Some(read) = read.map(Ty::peel_nilable)
                && matches!(read, Ty::Time | Ty::Date)
            {
                value_ty = read.clone();
            }
        }
        if method.as_str() == "average" {
            if matches!(recv_ty, Some(Ty::Class { .. })) && super::ClassInfo::source_class_method(self.classes(), model, method) {
                return None;
            }
            // Not a grouped one, which no runtime computes: `diagnose_grouped_calculations` reports it.
            // Preserve the shared Spinel `Float | Nil` result while including `BigDecimal`
            // for decimal columns where the CRuby overlay returns a `BigDecimal`.
            let is_decimal = match &value_ty {
                Ty::Class { id, .. } => id.0.as_str() == "BigDecimal",
                Ty::Union { variants } => variants.iter().any(|v| matches!(v, Ty::Class { id, .. } if id.0.as_str() == "BigDecimal")),
                _ => false,
            };
            return recv.and_then(Self::group_args_in_count_chain).is_none().then(|| {
                let base = union_of(Ty::Float, Ty::Nil);
                if is_decimal {
                    union_of(Ty::Class { id: crate::ident::ClassId(Symbol::from("BigDecimal")), args: vec![].into() }, base)
                } else {
                    base
                }
            });
        }
        if let Some(group_args) = recv.and_then(Self::group_args_in_count_chain) {
            let key_ty = self.schema_grouped_key_ty(model, group_args).unwrap_or(Ty::Untyped);
            return Some(Ty::Hash { key: std::sync::Arc::new(key_ty), value: std::sync::Arc::new(value_ty) });
        }
        // A local variable or named scope may already represent a grouped
        // relation. Without retained grouping provenance, do not guess that
        // it is scalar; the catalog deliberately supplies no fallback type.
        // The runtime reads the groups itself and answers a Hash or a value.
        if !recv.is_some_and(|expr| self.direct_relation_chain(expr, model, instance_self)) {
            let relation = matches!(recv_ty, Some(Ty::Relation { .. }))
                || recv.is_some_and(|expr| self.relation_behind_scopes(expr, model, instance_self));
            return relation.then_some(Ty::Untyped);
        }
        Some(union_of(value_ty, Ty::Nil))
    }

    /// Schema-indexed type for `Model.sum(:column)` / `relation.sum(:column)`.
    /// Integer and bigint columns return `Integer` (never nil: `sum_integer`
    /// casts empty SQL SUM to 0); float/decimal columns and SQL string
    /// expressions return `Float`. A grouped chain answers a Hash of those
    /// (`lower::group_count` renames it to `group_sum`).
    pub(super) fn relation_sum_ty(
        &self,
        recv: Option<&Expr>,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        args: &[Expr],
        block: Option<&Expr>,
        instance_self: Option<&Ty>,
    ) -> Option<Ty> {
        if method.as_str() != "sum" || block.is_some() {
            return None;
        }
        let [column_arg] = args else { return None };
        let (model, is_const_class) = match recv_ty? {
            Ty::Relation { of } => (of, false),
            Ty::Array { elem } => match &**elem {
                Ty::Class { id, .. } => (id, false),
                _ => return None,
            },
            Ty::Class { id, .. }
                if recv.is_some_and(|r| matches!(&*r.node, ExprNode::Const { .. }))
                    && !self.class_side_defines(id, method) =>
            {
                (id, true)
            }
            _ => return None,
        };
        if let Some(group) = recv.and_then(|recv| self.chain_group(recv, model)) {
            let value = self.classes().get(model).and_then(|cls| self.sum_column_ty(cls, column_arg)).unwrap_or(Ty::Float);
            let key = group.and_then(|args| self.schema_grouped_key_ty(model, args)).unwrap_or(Ty::Untyped);
            return Some(Ty::Hash { key: std::sync::Arc::new(key), value: std::sync::Arc::new(value) });
        }
        if !is_const_class && !recv.is_some_and(|expr| self.direct_relation_chain(expr, model, instance_self)) {
            return None;
        }
        self.sum_column_ty(self.classes().get(model)?, column_arg)
    }

    /// What one sum over `column_arg` of `cls`'s table answers.
    fn sum_column_ty(&self, cls: &ClassInfo, column_arg: &Expr) -> Option<Ty> {
        if cls.attributes.fields.is_empty() {
            return None;
        }
        let (column, is_str) = match &*column_arg.node {
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => (Some(value.clone()), false),
            ExprNode::Lit { value: crate::expr::Literal::Str { value } } => (
                crate::lower::sum_symbol::normalize_sum_column(
                    value,
                    cls.table.as_ref().map(|t| t.0.as_str()),
                ),
                true,
            ),
            _ => return None,
        };
        if let Some(column) = column
            && let Some(field_ty) = cls.attributes.fields.get(&column)
        {
            return Self::numeric_sum_ty(field_ty);
        }
        if is_str {
            return Some(Ty::Float);
        }
        None
    }

    fn numeric_sum_ty(field_ty: &Ty) -> Option<Ty> {
        match field_ty {
            Ty::Int => Some(Ty::Int),
            Ty::Float => Some(Ty::Float),
            Ty::Class { id, .. } if id.0.as_str() == "BigDecimal" => Some(Ty::Float),
            Ty::Union { variants } => {
                let non_nil: Vec<&Ty> = variants.iter().filter(|v| !matches!(v, Ty::Nil)).collect();
                match non_nil.as_slice() {
                    [only] => Self::numeric_sum_ty(only),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn schema_grouped_key_ty(&self, model: &ClassId, args: &[Expr]) -> Option<Ty> {
        let [arg] = args else { return None };
        let ExprNode::Lit { value: crate::expr::Literal::Sym { value: col } } = &*arg.node else {
            return None;
        };
        // An enum's comes back as its label.
        if self.classes().get(model)?.label_columns.contains(col) {
            return self.grouped_key_ty(model, args);
        }
        self.classes().get(model)?.attributes.fields.get(col).cloned()
    }

    fn direct_relation_chain(&self, expr: &Expr, model: &ClassId, instance_self: Option<&Ty>) -> bool {
        match &*expr.node {
            // An association reader carries no grouping, unlike a named scope or a local.
            ExprNode::Send { recv, method, args, block: None, .. }
                if args.is_empty()
                    && recv.as_ref().is_none_or(|owner| {
                        matches!(&*owner.node, ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::SelfRef)
                            || crate::lower::scope_chain::owner_reads_once(owner)
                    })
                    && self.has_many_reader(
                        match recv {
                            Some(owner) => owner.ty.as_ref(),
                            None => instance_self,
                        },
                        method,
                    ) =>
            {
                true
            }
            ExprNode::Const { path } => {
                path.iter().map(|part| part.as_str()).collect::<Vec<_>>().join("::")
                    == model.0.as_str()
            }
            ExprNode::Send { method, .. } if method.as_str() == "group" => false,
            ExprNode::Send { recv: Some(recv), method, block: None, .. }
                if method.as_str() == "all"
                    || method.as_str() == "unscoped"
                    || crate::catalog::lookup(
                        method.as_str(),
                        crate::catalog::ReceiverContext::Relation,
                    )
                    .is_some_and(|entry| entry.chain == crate::catalog::ChainKind::Builder) =>
            {
                self.direct_relation_chain(recv, model, instance_self)
            }
            _ => false,
        }
    }

    /// A direct chain with the model's own scopes, or class methods that answer a relation, along it.
    fn relation_behind_scopes(&self, expr: &Expr, model: &ClassId, instance_self: Option<&Ty>) -> bool {
        let ExprNode::Send { recv: Some(recv), method, block: None, .. } = &*expr.node else { return false };
        let Some(cls) = self.classes().get(model) else { return false };
        let scope = Self::scope_of(cls, model, method);
        let builder = crate::catalog::lookup(method.as_str(), crate::catalog::ReceiverContext::Relation)
            .is_some_and(|entry| entry.chain == crate::catalog::ChainKind::Builder);
        (scope || builder) && (self.direct_relation_chain(recv, model, instance_self) || self.relation_behind_scopes(recv, model, instance_self))
    }

    /// `owner.<assoc>` where `<assoc>` is a has_many of the owner's model
    /// that `lower::scope_chain` can seed as a relation (`direct_has_many`;
    /// the owner's shape is checked by the caller, as `assoc_read_target`
    /// and `owner_reads_once` admit it).
    fn has_many_reader(&self, owner_ty: Option<&Ty>, assoc: &Symbol) -> bool {
        let declares = |id: &ClassId| -> bool {
            let mut current = Some(id);
            for _ in 0..32 {
                let Some(cid) = current else { return false };
                let Some(cls) = self.classes().get(cid) else { return false };
                if cls.direct_has_many.contains(assoc) {
                    return true;
                }
                current = cls.parent.as_ref();
            }
            false
        };
        match owner_ty {
            Some(Ty::Class { id, .. }) => declares(id),
            // A nil owner fails on the reader itself, which is that call's diagnostic, not this one's.
            Some(Ty::Union { variants }) => {
                let owners: Vec<&ClassId> = variants
                    .iter()
                    .filter_map(|v| match v {
                        Ty::Class { id, .. } => Some(id),
                        _ => None,
                    })
                    .collect();
                !owners.is_empty()
                    && owners.len() + 1 >= variants.len()
                    && variants.iter().all(|v| matches!(v, Ty::Class { .. } | Ty::Nil))
                    && owners.iter().all(|id| declares(id))
            }
            _ => false,
        }
    }

    /// Does the owner model itself HOLD `assoc` (`ClassInfo::held_has_many`)?
    /// Only what `lower::scope_chain` rewrites: a model that declares the
    /// held has_many itself (the rewrite looks the association up on the
    /// owner's own model, not its ancestors), or a nilable union of that
    /// one model.
    fn held_has_many(&self, owner_ty: Option<&Ty>, assoc: &Symbol) -> bool {
        let declares =
            |id: &ClassId| self.classes().get(id).is_some_and(|cls| cls.held_has_many.contains(assoc));
        match owner_ty {
            Some(Ty::Class { id, .. }) => declares(id),
            Some(Ty::Union { variants }) => {
                let mut owners = variants.iter().filter_map(|v| match v {
                    Ty::Class { id, .. } => Some(id),
                    _ => None,
                });
                let Some(first) = owners.next() else { return false };
                variants.iter().all(|v| matches!(v, Ty::Class { .. } | Ty::Nil))
                    && owners.all(|id| id == first)
                    && declares(first)
            }
            _ => false,
        }
    }

    /// `owner.items.update(attrs)` — the collection proxy's bulk update
    /// over the records a has_many holds. `lower::scope_chain` rewrites
    /// it to the generated `__<name>_update`, which answers the records,
    /// so the call types as the reader does. Only a has_many the owner
    /// model HOLDS is rewritten, so only that case is typed here: any
    /// other receiver keeps the Array dispatch and its "no known method"
    /// refusal, which is what the emitted program would raise.
    pub(super) fn assoc_bulk_update_ty(
        &self,
        recv: Option<&Expr>,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        args: &[Expr],
        block: Option<&Expr>,
        instance_self: Option<&Ty>,
    ) -> Option<Ty> {
        if method.as_str() != "update"
            || block.is_some()
            || !matches!(args, [arg] if matches!(&*arg.node, ExprNode::Hash { .. }))
        {
            return None;
        }
        let ExprNode::Send { recv: owner, method: assoc, args: assoc_args, block: None, .. } =
            &*recv?.node
        else {
            return None;
        };
        if !assoc_args.is_empty() {
            return None;
        }
        let owner_ty = match owner {
            Some(owner) => owner.ty.as_ref(),
            None => instance_self,
        };
        if !self.has_many_reader(owner_ty, assoc) || !self.held_has_many(owner_ty, assoc) {
            return None;
        }
        recv_ty.cloned()
    }

    /// Build the Ctx used to analyze a block passed to `recv.method(...) { |p1, p2| ... }`.
    /// True when `id` is an app `CurrentAttributes` class (without a custom
    /// `def self.set`) and `args` matches the literal non-empty keyword hash
    /// that `lower::current_set` lowers, with every named attribute backed by
    /// a known writer on `id` or its mixins/ancestors.
    pub(super) fn current_set_attrs_valid(&self, id: &ClassId, args: &[Expr]) -> bool {
        let Some(cls) = self.classes().get(id) else {
            return false;
        };
        if !cls.is_current_attributes || cls.source_class_methods.contains(&Symbol::from("set")) {
            return false;
        }
        let [opts] = args else { return false };
        let ExprNode::Hash { entries, .. } = &*opts.node else {
            return false;
        };
        if entries.is_empty() {
            return false;
        }
        let has_writer = |writer: &Symbol| -> bool {
            let mut seen = crate::det::HashSet::default();
            let mut queue = vec![id.clone()];
            while let Some(cid) = queue.pop() {
                if !seen.insert(cid.clone()) {
                    continue;
                }
                let Some(info) = self.classes().get(&cid) else {
                    continue;
                };
                if info.source_class_methods.contains(writer)
                    || info.class_methods.contains_key(writer)
                    || info.source_instance_methods.contains(writer)
                    || info.instance_methods.contains_key(writer)
                {
                    return true;
                }
                if let Some(parent) = &info.parent {
                    queue.push(parent.clone());
                }
                for inc in &info.includes {
                    queue.push(inc.clone());
                }
            }
            false
        };
        entries.iter().all(|(k, _)| {
            let attr = match &*k.node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.as_str()),
                ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.as_str()),
                _ => None,
            };
            attr.is_some_and(|name| has_writer(&Symbol::from(format!("{name}="))))
        })
    }

    /// Seeds the block's local_bindings with parameter types derived from the receiver
    /// and method (e.g. `array.each { |x| }` binds `x` to the array's element type).
    pub(super) fn block_ctx_for(
        &self,
        outer: &Ctx,
        recv: Option<&Expr>,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        args: &[Expr],
        class_object_receiver: bool,
        block: &Expr,
    ) -> Ctx {
        if (crate::lower::range_enumerable::THROUGH_ARRAY.contains(&method.as_str())
            || crate::lower::range_enumerable::ANSWERS_RANGE.contains(&method.as_str()))
            && let Some(elem) = crate::lower::range_enumerable::iterated_elem(recv_ty)
        {
            let array = Ty::Array { elem: std::sync::Arc::new(elem) };
            return self.block_ctx_for(outer, None, Some(&array), method, args, class_object_receiver, block);
        }
        if let Some(value) = recv_ty.and_then(crate::analyze::indifferent::value_of) {
            let hash = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(value.clone()) };
            return self.block_ctx_for(outer, None, Some(&hash), method, args, class_object_receiver, block);
        }
        let mut new_ctx = outer.clone();
        // Required parameters come first, so the extra ones (optional,
        // keyword, keyword rest) leave their positions alone; the Lambda
        // arm binds the extras themselves from their defaults, and an
        // optional one from what `block_optionals` says the yield supplies.
        self.block_optionals.take();
        let ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } = &*block.node else {
            return new_ctx;
        };
        let optionals: Vec<&Symbol> = extra_params.iter().filter(|p| !p.keyword && !p.rest).map(|p| &p.name).collect();
        for name in params
            .iter()
            .chain(rest_param.iter())
            .chain(block_param.iter())
            .chain(block_locals.iter())
        {
            new_ctx.local_bindings.remove(name);
            new_ctx.class_objects.remove(name);
            new_ctx.query_class_objects.remove(name);
        }
        super::forget_class_object_writes(block, &mut new_ctx);
        if class_object_receiver && matches!(method.as_str(), "tap" | "then" | "yield_self")
            && !self.owns_operator(recv_ty, method, true)
        {
            if let Some(name) = params.first() { *self.block_class_param.borrow_mut() = Some(name.clone()); }
        }
        // `form_with model: product do |form|` / `form_for @product do
        // |f|`: the builder is parameterized by the record the form is
        // for, so `form.object` (and `form.object.errors`) answer it.
        if matches!(method.as_str(), "form_with" | "form_for" | "simple_form_for") {
            // `form_with ..., builder: CustomFormBuilder` yields THAT
            // builder, not the stock one. An app that adds field helpers
            // on a FormBuilder subclass (a very common Rails shape)
            // otherwise has every `f.my_field` go unresolved. The builder
            // is honoured even when the model's type is unknown — an
            // untyped `@record` (assigned through a gem roundhouse does
            // not model) must not cost the app its own builder methods.
            if let Some(name) = params.first() {
                let model = Self::form_model_ty(method, args);
                // simple_form's own builder, which its `simple_form_for` passes `form_for` (`options[:builder] ||=
                // SimpleForm::FormBuilder`), when the gem's source is the app's.
                let builder = Self::form_builder_id(args).or_else(|| {
                    let own = ClassId(Symbol::from("SimpleForm::FormBuilder"));
                    (method.as_str() == "simple_form_for" && self.classes().contains_key(&own)).then_some(own)
                });
                if model.is_some() || builder.is_some() {
                    let id = builder.unwrap_or_else(|| {
                        ClassId(Symbol::from("ActionView::Helpers::FormBuilder"))
                    });
                    new_ctx.local_bindings.insert(
                        name.clone(),
                        Ty::Class { id, args: model.into_iter().collect() },
                    );
                    return new_ctx;
                }
            }
        }
        // `fields_for "loan[cards][0]", card do |f|` or `fields :scope, model: card do |f|`
        // on nothing: the stock builder, over the record given, or the one its
        // first argument (or `model:` keyword for `fields`) is.
        // Skip `fields` when the application defines its own `fields` helper so
        // its block parameter keeps the helper's yield type.
        let app_defined_fields = method.as_str() == "fields"
            && self.classes().get(&ClassId(Symbol::from("ActionView::Base"))).is_some_and(|av| {
                av.source_instance_methods.contains(method)
                    || av.includes.iter().any(|m| {
                        self.classes()
                            .get(m)
                            .is_some_and(|c| c.source_instance_methods.contains(method))
                    })
            });
        if matches!(method.as_str(), "fields_for" | "fields")
            && !app_defined_fields
            && recv_ty.is_none_or(|ty| matches!(ty, Ty::Class { id, .. } if id.0.as_str() == "ActionView::Base"))
            && let Some(name) = params.first()
        {
            let record = if method.as_str() == "fields" {
                args.iter().find_map(|a| match &*a.node {
                    ExprNode::Hash { entries, .. } => entries.iter().find_map(|(k, v)| {
                        matches!(&*k.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "model").then_some(v)
                    }),
                    _ => None,
                })
            } else {
                args.get(1).filter(|a| !matches!(&*a.node, ExprNode::Hash { .. })).or(args.first())
            };
            let record = record.and_then(|r| r.ty.as_ref()).map(super::narrowing::remove_nil).filter(|ty| matches!(ty, Ty::Class { .. }));
            let id = ClassId(Symbol::from("ActionView::Helpers::FormBuilder"));
            new_ctx.local_bindings.insert(name.clone(), Ty::Class { id, args: record.into_iter().collect() });
            return new_ctx;
        }
        // `form.fields_for :detail do |detail|`: Rails builds the nested builder, of the parent's class, for the record a
        // nested-attributes association answers (each record of a collection), or for the object given after the name.
        if method.as_str() == "fields_for"
            && let Some(Ty::Class { id, args: model_args }) = recv_ty.map(super::narrowing::remove_nil).as_ref()
            && let [model] = model_args.as_slice()
            && let Some(name) = params.first()
            && let Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value: assoc } }) = args.first().map(|a| &*a.node)
        {
            let given = args.get(1).filter(|a| !matches!(&*a.node, ExprNode::Hash { .. }));
            let record = match given {
                Some(object) => object.ty.clone(),
                None => Some(self.dispatch_on(Some(model), assoc, None, &[], true)),
            };
            // Rails' `nested_attributes_association?`: only then is a collection's builder each record's; otherwise the
            // builder is the collection's own.
            let writer = Symbol::from(format!("{}_attributes=", assoc.as_str()));
            let nested = matches!(model, Ty::Class { id, .. } if {
                let mut seen = crate::det::HashSet::default();
                let mut queue = vec![id.clone()];
                let mut found = false;
                while let Some(cid) = queue.pop() {
                    if !seen.insert(cid.clone()) { continue; }
                    let Some(info) = self.classes().get(&cid) else { continue };
                    if info.source_instance_methods.contains(&writer) || info.instance_methods.contains_key(&writer) {
                        found = true;
                        break;
                    }
                    queue.extend(info.parent.iter().cloned());
                    queue.extend(info.includes.iter().cloned());
                }
                found
            });
            // Without nested attributes and no object given, Rails' nested builder holds nil.
            let record = if nested || given.is_some() { record } else { None };
            let child = record.map(|t| match super::narrowing::remove_nil(&t) {
                Ty::Relation { of } if nested => Ty::Class { id: of.clone(), args: vec![].into() },
                Ty::Array { elem } if nested => (*elem).clone(),
                other => other,
            });
            if let Some(child @ Ty::Class { .. }) = child {
                new_ctx.local_bindings.insert(name.clone(), Ty::Class { id: id.clone(), args: vec![child].into() });
                return new_ctx;
            }
        }
        // `each_with_object(memo) { |elem, memo| … }` yields the seed object itself beside each element.
        if !class_object_receiver
            && matches!(method.as_str(), "each_with_object" | "with_object")
            && let ([elem, memo], [seed]) = (params.as_slice(), args)
            && let Some(seed_ty) = seed.ty.clone()
        {
            let elem_ty = match recv_ty.map(super::narrowing::remove_nil) {
                Some(Ty::Hash { key, value }) => Some(Ty::Tuple { elems: vec![(*key).clone(), (*value).clone()].into() }),
                other => other.as_ref().and_then(|r| self.block_params_for(Some(r), &Symbol::from("each"), false)).and_then(|v| v.first().cloned()),
            };
            if let Some(elem_ty) = elem_ty {
                new_ctx.local_bindings.insert(elem.clone(), elem_ty);
            }
            new_ctx.local_bindings.insert(memo.clone(), seed_ty);
            return new_ctx;
        }
        // `Thread.new(state) { |state| ... }` forwards constructor
        // arguments to the block. Unlike iterator methods, the yielded
        // values come from this call's positional arguments rather than
        // from the receiver's element type.
        if class_object_receiver
            && matches!(method.as_str(), "new")
            && matches!(recv_ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "Thread")
        {
            for (name, arg) in params.iter().zip(args.iter()) {
                if let Some(ty) = &arg.ty {
                    new_ctx.local_bindings.insert(name.clone(), ty.clone());
                }
            }
            return new_ctx;
        }
        // `Current.set(attr: val) { |context| ... }` yields `Current.instance`,
        // matching `lower::current_set` (which lowers parameterized blocks via
        // `Current.instance.then`).
        if class_object_receiver
            && method.as_str() == "set"
            && let Some(Ty::Class { id, .. }) = recv_ty
            && self.current_set_attrs_valid(id, args)
        {
            if let Some(name) = params.first() {
                new_ctx.local_bindings.insert(
                    name.clone(),
                    Ty::Class { id: id.clone(), args: vec![].into() },
                );
            }
            return new_ctx;
        }
        // The sidekiq-bulk gem's `Worker.push_bulk(items) { |item| … }` yields each of `items`, as `items.each` would
        // (`lower::sidekiq_native` folds it to that loop).
        if class_object_receiver
            && method.as_str() == "push_bulk"
            && let Some(Ty::Class { id, .. }) = recv_ty
            && self.classes().get(id).is_some_and(|c| c.class_methods.contains_key(&Symbol::from("perform_async")))
            && !self.source_class_side(id, method)
            && let (Some(name), Some(items)) = (params.first(), args.first())
            // Not a Hash's: its one block parameter is the whole pair, where `each`'s first parameter is the key.
            && matches!(items.ty, Some(Ty::Array { .. }))
            && let Some(item) = items
                .ty
                .as_ref()
                .and_then(|t| self.block_params_for(Some(t), &Symbol::from("each"), false))
                .and_then(|v| v.into_iter().next())
        {
            new_ctx.local_bindings.insert(name.clone(), item);
            return new_ctx;
        }
        // `ActiveSupport::Notifications.subscribe` and `.monotonic_subscribe` dispatch
        // by the subscriber block's signature: an exact 1-parameter block receives an
        // `ActiveSupport::Notifications::Event`, while multi-arg / rest / optional forms
        // receive the 5 positional arguments `(name, start, finish, id, payload)`.
        if class_object_receiver
            && matches!(method.as_str(), "subscribe" | "monotonic_subscribe")
            && let Some(Ty::Class { id, .. }) = recv_ty
            && id.0.as_str() == "ActiveSupport::Notifications"
            && !self.source_class_side(id, method)
        {
            let exact_one = params.len() == 1
                && extra_params.is_empty()
                && rest_param.is_none()
                && block_param.is_none();
            if exact_one {
                new_ctx.local_bindings.insert(
                    params[0].clone(),
                    Ty::Class {
                        id: ClassId(Symbol::from("ActiveSupport::Notifications::Event")),
                        args: vec![].into(),
                    },
                );
                return new_ctx;
            }
            // Shapes with 1 required positional plus optionals, keywords, keyword-rest, or `&block`
            // (e.g. `|a, b = 1|`, `|a, k: 1|`, `|a, **|`, `|a, &b|`) have Ruby `arity == 1` with
            // `parameters.length > 1`. CRuby uses Rails' `parameters.length == 1` check, while targets
            // lacking `Proc#parameters` fall back to `arity == 1`; leave them unbound rather than
            // asserting a type that could disagree with Spinel.
            if params.len() == 1 && rest_param.is_none() {
                return new_ctx;
            }
            // Rails `subscribe` has no `monotonic:` keyword: `subscribe` always yields wall-clock `Time`
            // (first-class `Ty::Time`, not `Ty::Class("Time")`), `monotonic_subscribe` yields `Float` seconds.
            let ts_ty = if method.as_str() == "monotonic_subscribe" { Ty::Float } else { Ty::Time };
            let yield_tys = [
                Ty::Str,
                ts_ty.clone(),
                ts_ty,
                union_of(Ty::Str, Ty::Nil),
                Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) },
            ];
            for (i, name) in params.iter().enumerate() {
                // Required positional params past the 5 yielded arguments receive `nil` in Ruby procs.
                let ty = yield_tys.get(i).cloned().unwrap_or(Ty::Nil);
                new_ctx.local_bindings.insert(name.clone(), ty);
            }
            // Optional positional params within the 5 yielded positions receive the yielded type;
            // optionals at index >= 5 are omitted here so they keep their default value's type.
            *self.block_optionals.borrow_mut() = optionals
                .into_iter()
                .enumerate()
                .filter_map(|(offset, name)| {
                    yield_tys.get(params.len() + offset).cloned().map(|ty| (name.clone(), OptionalSlot::Given(ty)))
                })
                .collect();
            return new_ctx;
        }
        // Untyped receiver: bind every block param to `Untyped` (the
        // gradual choice extends to the destructured params). Without
        // this, `untyped_hash.each { |k, v| ... }` would give k=Untyped
        // and v=Var since block_params_for returns a single-Untyped vec.
        if matches!(recv_ty, Some(Ty::Untyped)) {
            for name in params {
                new_ctx.local_bindings.insert(name.clone(), Ty::Untyped);
            }
            *self.block_optionals.borrow_mut() =
                optionals.into_iter().map(|name| (name.clone(), OptionalSlot::Given(Ty::Untyped))).collect();
            return new_ctx;
        }
        // A Hash yields ONE `[key, value]` Array to these methods, which a
        // two-parameter block destructures and a one-parameter block
        // receives whole. `block_params_for` answers the destructured
        // pair, so a lone parameter would otherwise bind the key. Only a
        // lone REQUIRED one: an optional or a rest after it makes Ruby
        // splat the pair (`|k, v = 0|` binds the key). Keywords don't.
        // The unnamed rest of `|row, *|` takes the pair of row and index apart
        // where an enumerator yields it, and that is typed as its list.
        let of_enumerator = matches!(recv.map(|r| &*r.node), Some(ExprNode::Send { method, block: None, .. })
            if matches!(method.as_str(), "each_with_index" | "with_index" | "each_value" | "each_key"));
        // A lambda passed as a block (`&->(row, unused = nil) { … }`,
        // `&lambda { |row, unused = nil| … }`) keeps its arity and does
        // not splat: `row` is the whole Array there (CRuby 4.0.7).
        let strict_lambda = matches!(block.hint(), Some(crate::expr::IrHint::StrictLambdaBlock));
        // `|row = 0|` takes the Array whole, as `|row|` does.
        let positionals = params.len() + optionals.len();
        let splats = !strict_lambda
            && (positionals >= 2
                || rest_param.is_some()
                || block.hint() == &Some(crate::expr::IrHint::TakesRowApart) && !of_enumerator);
        let lone = params.first().or(optionals.first().copied()).filter(|_| !splats && params.len() < 2);
        if let Some(name) = lone {
            if let Some(Ty::Hash { key, value }) = recv_ty.map(super::narrowing::remove_nil) {
                if HASH_PAIR_METHODS.contains(&method.as_str()) {
                    let pair = Ty::Tuple { elems: vec![(*key).clone(), (*value).clone()].into() };
                    if params.is_empty() {
                        self.block_optionals.borrow_mut().push((name.clone(), OptionalSlot::Given(pair)));
                    } else {
                        new_ctx.local_bindings.insert(name.clone(), pair);
                    }
                    return new_ctx;
                }
            }
        }
        let yielded = match HashEnumerator::walked_by(recv, method) {
            Some(walk) => Some(walk.block_params()),
            None if class_object_receiver && is_csv(recv_ty) && matches!(method.as_str(), "parse" | "foreach") => {
                Some(vec![csv_row(args).unwrap_or(Ty::Untyped)])
            }
            None => self.block_params_for(recv_ty, method, class_object_receiver),
        };
        let Some(mut param_tys) = yielded else {
            return new_ctx;
        };
        // A block that takes more than one parameter splats ONE yielded
        // Array across them (`pairs.each { |field, key, value| … }` over
        // `[[..., ..., ...], …]`): Ruby binds each parameter to an element,
        // never the first to the whole Array. Binding it whole typed
        // `field` as an Array, and a method that received it was signed
        // `Array[...]` for what is a String at run time.
        let mut slots: Vec<OptionalSlot> = param_tys.iter().skip(params.len()).cloned().map(OptionalSlot::Given).collect();
        if param_tys.len() == 1 && splats && positionals >= 1 {
            let single = &param_tys[0];
            let unwrapped = super::narrowing::remove_nil(single);
            let nilable = &unwrapped != single;
            let with_nil = |ty: Ty| if nilable { union_of(ty, Ty::Nil) } else { ty };
            // A nil yielded for the row leaves an optional parameter its default.
            let optional = |ty: Ty| if nilable { OptionalSlot::Maybe(ty) } else { OptionalSlot::Given(ty) };
            match unwrapped {
                Ty::Tuple { elems } => {
                    slots = elems.iter().skip(params.len()).cloned().map(optional).collect();
                    param_tys = (0..params.len())
                        .map(|i| with_nil(elems.get(i).cloned().unwrap_or(Ty::Nil)))
                        .collect();
                }
                Ty::Array { elem } => {
                    // Not a slice's rows: it yields the list's elements, not each one's.
                    let rows = if matches!(method.as_str(), "each_slice" | "each_cons") { None } else { Self::literal_array_rows(recv) };
                    slots = (params.len()..positionals)
                        .map(|i| match &rows {
                            Some(rows) => Self::literal_row_slot(rows, i),
                            None => OptionalSlot::Maybe((*elem).clone()),
                        })
                        .collect();
                    param_tys = match rows.and_then(|rows| Self::literal_row_slot_tys(&rows, params.len())) {
                        Some(tys) => tys.into_iter().map(with_nil).collect(),
                        None => vec![with_nil((*elem).clone()); params.len()],
                    };
                }
                // Not the default's: what one of these holds past its first element is unknown.
                Ty::Untyped => slots = vec![OptionalSlot::Given(Ty::Untyped); optionals.len()],
                Ty::Union { variants }
                    if variants.iter().any(|v| matches!(v, Ty::Tuple { .. } | Ty::Array { .. } | Ty::Untyped)) =>
                {
                    slots = vec![OptionalSlot::Given(Ty::Untyped); optionals.len()];
                }
                // Anything else is no row: the first positional takes it.
                _ => {}
            }
        }
        *self.block_optionals.borrow_mut() = optionals.into_iter().cloned().zip(slots).collect();
        for (name, ty) in params.iter().zip(param_tys.iter()) {
            new_ctx.local_bindings.insert(name.clone(), ty.clone());
        }
        new_ctx
    }

    /// The rows of a literal Array of literal Arrays (possibly mixed with
    /// `nil` entries), whose positions are known exactly.
    fn literal_array_rows(recv: Option<&Expr>) -> Option<Vec<&[Expr]>> {
        let ExprNode::Array { elements, .. } = &*recv?.node else {
            return None;
        };
        if elements.is_empty() {
            return None;
        }
        elements
            .iter()
            .map(|elem| match &*elem.node {
                ExprNode::Array { elements: inner, .. }
                    if !inner.iter().any(|item| matches!(&*item.node, ExprNode::Splat { .. })) =>
                {
                    Some(inner.as_slice())
                }
                ExprNode::Lit { value: crate::expr::Literal::Nil } => Some(&[][..]),
                _ => None,
            })
            .collect()
    }

    /// Exact per-position parameter types — including `Ty::Nil` for any slot
    /// absent from a shorter row (e.g. `[[1]].map { |a, b| b }` binds `b` to
    /// `Nil`, not `Int`).
    fn literal_row_slot_tys(rows: &[&[Expr]], slot_count: usize) -> Option<Vec<Ty>> {
        (0..slot_count)
            .map(|idx| {
                rows.iter()
                    .map(|row| row.get(idx).map_or(Some(Ty::Nil), |expr| expr.ty.clone()))
                    .collect::<Option<Vec<_>>>()
                    .map(union_many)
            })
            .collect()
    }

    /// An optional parameter's slot: a row too short for it leaves the default.
    fn literal_row_slot(rows: &[&[Expr]], idx: usize) -> OptionalSlot {
        let given: Vec<Ty> = rows.iter().filter_map(|row| row.get(idx)?.ty.clone()).collect();
        let every_row = given.len() == rows.len();
        let ty = union_many(given);
        if every_row { OptionalSlot::Given(ty) } else { OptionalSlot::Maybe(ty) }
    }

    /// Form options can still carry source keyword provenance during inference.
    /// Borrow their value without projecting or consuming the call argument.
    fn form_option<'e>(args: &'e [Expr], name: &str) -> Option<&'e Expr> {
        args.iter().find_map(|a| {
            let a = match &*a.node {
                ExprNode::KeywordSplat { value } => value,
                _ => a,
            };
            let ExprNode::Hash { entries, .. } = &*a.node else { return None };
            entries.iter().find_map(|(k, v)| match &*k.node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } }
                    if value.as_str() == name =>
                {
                    Some(v)
                }
                _ => None,
            })
        })
    }

    /// The class named by a `builder:` keyword, when the call carries one
    /// and it is a plain constant. `::Foo` and `Foo` name the same class.
    fn form_builder_id(args: &[Expr]) -> Option<ClassId> {
        let expr = Self::form_option(args, "builder")?;
        let ExprNode::Const { path } = &*expr.node else { return None };
        let joined = path
            .iter()
            .map(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("::");
        (!joined.is_empty()).then(|| ClassId(Symbol::from(joined.as_str())))
    }

    /// The record a form helper is building for: `form_with`'s `model:`
/// kwarg (a record, or `[parent, child]` — the last element), or
/// `form_for`'s first positional argument. Nil is peeled: a
/// `Product?` still builds a form for a Product. `None` for URL forms.
    fn form_model_ty(method: &Symbol, args: &[Expr]) -> Option<Ty> {
    let model_expr = if method.as_str() == "form_with" {
        Self::form_option(args, "model")?
    } else {
        args.first().filter(|a| !matches!(&*a.node, ExprNode::Hash { .. }))?
    };
    let ty = match &*model_expr.node {
        // `[product, Subscriber.new]` — the form is for the last one.
        ExprNode::Array { elements, .. } => elements.last()?.ty.clone()?,
        _ => model_expr.ty.clone()?,
    };
    let peeled = super::narrowing::remove_nil(&ty);
    matches!(peeled, Ty::Class { .. }).then_some(peeled)
}

/// Per-param types a block yields, given the receiver type and method.
    /// `None` means "no binding info available" — params stay unknown.
    /// `class_object_receiver` picks class-method block contracts before
    /// instance ones, matching ordinary dispatch on a class/module object.
    pub(super) fn block_params_for(
        &self,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        class_object_receiver: bool,
    ) -> Option<Vec<Ty>> {
        let original = recv_ty?;
        let bound = original.nominal_bound().map(|id| crate::rbs::map_class_instance(id.0.as_str(), Vec::new()));
        let recv_ty = bound.as_ref().unwrap_or(original);
        if !class_object_receiver && let Some(view) = self.enumerable_view(Some(recv_ty), method) {
            return self.block_params_for(Some(&view), method, false);
        }
        if !class_object_receiver && let Ty::Class { id, .. } = recv_ty {
            match (id.0.as_str(), method.as_str()) {
                ("CSV::Table", "each") => return Some(vec![csv_class("CSV::Row")]),
                ("CSV::Row", "each" | "each_pair") => return Some(vec![Ty::Untyped, Ty::Untyped]),
                _ => {}
            }
        }
        // A Promise's `then` yields its value, not the Promise (Kernel's).
        if method.as_str() == "then" && let Some(value) = crate::analyze::promise::value_of(recv_ty) {
            return Some(vec![value.clone()]);
        }
        if matches!(method.as_str(), "with" | "then") && let Some(held) = crate::analyze::pool::held_by(recv_ty) {
            return Some(vec![held.clone()]);
        }
        if matches!(recv_ty, Ty::Class { id, .. } if id.0.as_str() == PARAM_VALUE) {
            return match method.as_str() {
                "each_with_index" | "with_index" | "each_with_object" => Some(vec![param_value_ty(), Ty::Int]),
                "each" | "each_pair" | "map" | "collect" | "flat_map" | "filter_map" | "select"
                | "filter" | "reject" | "any?" | "all?" | "none?" | "count" | "find" | "detect"
                | "each_value" | "each_key" | "sort_by" | "group_by" | "partition" | "sum" => {
                    Some(vec![param_value_ty(), param_value_ty()])
                }
                _ => None,
            };
        }
        // `ActiveSupport::Notifications.instrument(name, payload) { |payload| … }` yields its payload Hash, as Rails' does (and solid_queue's `SolidQueue.instrument` through it).
        if method.as_str() == "instrument"
            && matches!(recv_ty, Ty::Class { id, .. } if matches!(id.0.as_str(), "ActiveSupport::Notifications" | "SolidQueue"))
        {
            return Some(vec![Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) }]);
        }
        // `then` / `yield_self` / `tap` yield the RECEIVER itself, on
        // every type — Kernel methods, not container ones, so they are
        // answered before the shape match rather than repeated inside
        // each arm. campfire's `Opengraph::Location.new(url).then { |l|
        // l.read_html }` is the shape: without this the block parameter
        // is unbound and every read through it goes unresolved.
        // A class that defines its own `then` is not Kernel's: a promise's
        // `then` yields the fulfilled value, which no signature names, so
        // its parameters stay unbound.
        if matches!(method.as_str(), "then" | "yield_self" | "tap") {
            if !self.owns_operator(Some(recv_ty), method, class_object_receiver) {
                return Some(vec![original.clone()]);
            }
            if bound.is_none() { return None; }
        }
        // The batch iterators run on a model's rows, from the class
        // (`Post.find_each`), a relation or a has_many reader. Each yields
        // its own shape: `find_each` a record, `find_in_batches` an Array
        // of records, `in_batches` a relation. The app's own class method
        // of the name answers a class-side call instead, and may yield
        // anything; a relation still runs Rails' batches.
        if matches!(method.as_str(), "find_each" | "find_in_batches" | "in_batches") {
            // An STI subclass is a library class on its parent's table, so the table is read up the chain.
            let is_model = |id: &ClassId| {
                let mut at = self.classes().get(id);
                for _ in 0..32 {
                    match at {
                        Some(c) if c.table.is_some() => return true,
                        Some(c) => at = c.parent.as_ref().and_then(|p| self.classes().get(p)),
                        None => return false,
                    }
                }
                false
            };
            let of = match recv_ty {
                Ty::Relation { of } => Some(of.clone()),
                Ty::Array { elem } => match &**elem {
                    Ty::Class { id, .. } if is_model(id) => Some(id.clone()),
                    _ => None,
                },
                Ty::Class { id, .. } if class_object_receiver && is_model(id) => {
                    (!self.source_class_side(id, method)).then(|| id.clone())
                }
                _ => None,
            };
            if let Some(of) = of {
                let record = Ty::Class { id: of.clone(), args: vec![].into() };
                return Some(vec![match method.as_str() {
                    "find_each" => record,
                    "find_in_batches" => Ty::Array { elem: std::sync::Arc::new(record) },
                    _ => Ty::Relation { of },
                }]);
            }
        }
        if let Ty::Tuple { elems } = recv_ty {
            let as_array = Ty::Array {
                elem: std::sync::Arc::new(elems.iter().cloned().reduce(union_of).unwrap_or(Ty::Untyped)),
            };
            return self.block_params_for(Some(&as_array), method, class_object_receiver);
        }
        // The controller's cookie jar iterates names and values, both
        // Strings (runtime/ruby/action_controller/cookies.rb, `each` over
        // `to_h`).
        if matches!(recv_ty, Ty::Class { id, .. } if id.0.as_str() == "ActionDispatch::Cookies::CookieJar")
            && method.as_str() == "each"
        {
            return Some(vec![Ty::Str, Ty::Str]);
        }
        match recv_ty {
            Ty::Str if method.as_str() == "bytes" => Some(vec![Ty::Int]),
            Ty::Str if matches!(method.as_str(), "gsub" | "sub") => Some(vec![Ty::Str]),
            Ty::Array { elem } => match method.as_str() {
                "each" | "map" | "collect" | "flat_map" | "collect_concat"
                | "select" | "filter" | "find_all" | "reject" | "reverse_each"
                | "find" | "detect" | "sort_by" | "group_by" | "min_by" | "max_by" | "minmax_by"
                | "partition" | "sum" | "filter_map" | "map!" | "collect!"
                | "index" | "find_index"
                | "any?" | "all?" | "none?" | "one?"
                | "to_h" => Some(vec![(**elem).clone()]),
                "each_with_index" | "with_index" => Some(vec![(**elem).clone(), Ty::Int]),
                // Not one element as `minmax_by`: its block compares two.
                "minmax" | "sort" | "sort!" | "max" | "min" => Some(vec![(**elem).clone(), (**elem).clone()]),
                "each_slice" | "each_cons" => Some(vec![recv_ty.clone()]),
                "with_object" => Some(vec![(**elem).clone(), Ty::Untyped]),
                "sort_by!" | "select!" | "reject!" | "keep_if" | "delete_if" => Some(vec![(**elem).clone()]),
                _ => None,
            },
            Ty::Int => match method.as_str() {
                "times" | "upto" | "downto" | "step" => Some(vec![Ty::Int]),
                _ => None,
            },
            // A relation iterates its element model — same block
            // surface as `Array<of>`, so delegate to the Array arm
            // with the materialized element type.
            Ty::Relation { of } => {
                let as_array = Ty::Array {
                    elem: std::sync::Arc::new(Ty::Class { id: of.clone(), args: vec![].into() }),
                };
                self.block_params_for(Some(&as_array), method, class_object_receiver)
            }
            Ty::Record { row } => {
                let (key, value) = record_hash_kv(row);
                let as_hash = Ty::Hash {
                    key: std::sync::Arc::new(key),
                    value: std::sync::Arc::new(value),
                };
                self.block_params_for(Some(&as_hash), method, class_object_receiver)
            }
            Ty::Hash { key, value } => match method.as_str() {
                "each" | "each_pair" | "reverse_each" | "map" | "collect"
                | "flat_map" | "collect_concat"
                | "select" | "filter" | "reject"
                | "any?" | "all?" | "none?"
                | "count" | "find" | "detect" | "sort_by" | "min_by" | "max_by" | "minmax_by" | "find_all"
                | "group_by" | "partition" | "sum" | "filter_map" | "to_h" => {
                    Some(vec![(**key).clone(), (**value).clone()])
                }
                "each_with_index" => Some(vec![Ty::Tuple { elems: vec![(**key).clone(), (**value).clone()].into() }, Ty::Int]),
                // `transform_values { |v| ... }` — block receives just the value.
                "transform_values" => Some(vec![(**value).clone()]),
                // `transform_keys { |k| ... }` — block receives just the key.
                "transform_keys" => Some(vec![(**key).clone()]),
                _ => None,
            },
            Ty::Class { id, .. } if id.0.as_str() == "CSV" && method.as_str() == "generate" => {
                Some(vec![recv_ty.clone()])
            }
            // `PTY.spawn(...) { |r, w, pid| ... }` yields the same three
            // values the non-block form answers as a Tuple.
            Ty::Class { id, .. }
                if class_object_receiver
                    && id.0.as_str() == "PTY"
                    && method.as_str() == "spawn" =>
            {
                let file = Ty::Class { id: ClassId(Symbol::from("File")), args: vec![].into() };
                Some(vec![file.clone(), file, Ty::Int])
            }
            // ActiveModel::Errors iteration yields an Error to the block.
            Ty::Class { id, .. } if id.0.as_str() == "ActiveModel::Errors" => {
                match method.as_str() {
                    m if crate::lower::errors_index::ERROR_ITERATORS.contains(&m) => Some(vec![Ty::Class {
                        id: ClassId(Symbol::from("ActiveModel::Error")),
                        args: vec![].into(),
                    }]),
                    _ => None,
                }
            }
            // Generic class-registry lookup: when the method is
            // registered with a Ty::Fn whose `block` field is set, use
            // that as the block-param type. Lets framework stubs
            // declare what their block yields (form_with → FormBuilder,
            // ErrorCollection.each → Str) without hardcoding each one
            // in this match. Single-param yield only — multi-param
            // destructure isn't expressible in Ty::Fn::block today.
            Ty::Class { id, .. } => {
                // Walk the class + parent chain (and includes) for a
                // registered method whose `Ty::Fn` declares a block param,
                // so a block-yielding helper registered on a base class
                // binds the param for subclasses too (`respond_to` on
                // ApplicationController, `form_with` on ActionView::Base).
                // Mirrors the parent walk in result dispatch. A method
                // found without block info stops the walk (it shadows).
                let mut current = Some(id.clone());
                let mut depth = 0usize;
                while let Some(cid) = current {
                    depth += 1;
                    if depth > 32 {
                        break;
                    }
                    let cls = self.classes().get(&cid)?;
                    // Own methods, then included modules — both ahead of
                    // the parent in Ruby's ancestor order.
                    for c in std::iter::once(cls)
                        .chain(cls.includes.iter().filter_map(|m| self.classes().get(m)))
                    {
                        // Prefer the receiver-side table. The fixpoint
                        // often seeds that side with a bare return
                        // (`Nil` / `Str` / …) while the RBS block
                        // contract still lives on the other side —
                        // take the other side's block-bearing Fn only
                        // then. A real receiver-side `Fn` without a
                        // block must not steal the opposite method's
                        // block (dispatch still picks the receiver
                        // side). Dual-name both-sides-with-block keeps
                        // the receiver side.
                        let (preferred, other) = if class_object_receiver {
                            (&c.class_methods, &c.instance_methods)
                        } else {
                            (&c.instance_methods, &c.class_methods)
                        };
                        let return_seed = |ty: &Ty| !matches!(ty, Ty::Fn(_));
                        let has_block = |ty: &Ty| matches!(ty, Ty::Fn(fn_ty) if fn_ty.block.is_some());
                        let fallback = other.get(method).filter(|_| bound.is_none());
                        let sig = match (preferred.get(method), fallback) {
                            (Some(s), _) if has_block(s) => Some(s),
                            (pref, Some(s))
                                if has_block(s) && pref.map_or(true, return_seed) =>
                            {
                                Some(s)
                            }
                            (Some(s), _) => Some(s),
                            (None, o) => o,
                        };
                        if let Some(sig) = sig {
                            // The block's yield may name the receiver
                            // (`{ (instance) -> void }`); substitute
                            // against the class the walk started from,
                            // as dispatch does.
                            let self_ty = original;
                            return match sig {
                                // A block that yields SEVERAL values
                                // names them in its own `Ty::Fn`
                                // params — `{ (String, String) -> bool }`
                                // for an authenticator yielding a
                                // username and a password. Spread them,
                                // or the second parameter binds nothing
                                // and everything read from it is
                                // untyped. A block of ONE parameter
                                // yields that parameter's type and a
                                // block of none yields nothing: the
                                // block's `Ty::Fn` is its signature,
                                // not the value it yields. (A stub
                                // that registers the yielded type
                                // itself has a non-`Fn` block and
                                // takes the last arm.)
                                Ty::Fn(sig_fn) if let Some(block_ty) = &sig_fn.block => match &**block_ty {
                                    Ty::Fn(fn_ty) => {
                                        let FnTy { params, .. } = &**fn_ty;
                                        Some(
                                            params
                                                .iter()
                                                .map(|p| p.ty.subst_receiver(&cid, self_ty))
                                                .collect(),
                                        )
                                    },
                                    _ => Some(vec![block_ty.subst_receiver(&cid, self_ty)]),
                                },
                                _ => None,
                            };
                        }
                    }
                    current = cls.parent.clone();
                }
                None
            }
            // Union receivers (typically `T | Nil` from RBS optionals or
            // flow-sensitive ivar reads): each concrete variant the block
            // runs on yields its own element — `(Hash[K,V] | Nil).each
            // { |k, v| ... }` yields `[K, V]`. Skip Nil/Var variants; they
            // don't carry block-shape information.
            // Not the first variant alone: lobsters' search results are a
            // Story or Comment relation or a hydrator yielding Comments,
            // and the block runs on each.
            Ty::Union { variants } => {
                let mut out: Option<Vec<Ty>> = None;
                for v in variants {
                    if matches!(v, Ty::Nil | Ty::Var { .. }) {
                        continue;
                    }
                    let Some(params) = self.block_params_for(Some(v), method, class_object_receiver) else { continue };
                    out = Some(match out {
                        None => params,
                        Some(prev) => {
                            let len = prev.len().max(params.len());
                            (0..len)
                                .map(|i| match (prev.get(i), params.get(i)) {
                                    (Some(a), Some(b)) if a == b => a.clone(),
                                    (Some(a), Some(b)) => union_of(a.clone(), b.clone()),
                                    (Some(a), None) | (None, Some(a)) => a.clone(),
                                    (None, None) => Ty::Untyped,
                                })
                                .collect()
                        }
                    });
                }
                out
            }
            // RBS-declared `untyped` receiver: a method call like
            // `untyped.each { |x| ... }` passes through with the block
            // param also typed `Untyped`, propagating the gradual choice
            // through the block body. Without this case the block param
            // would type as `Var` (inference gap), which is the wrong
            // signal — the gradual escape was authored, not inferred.
            // We don't know how many params the block takes (the
            // receiver type doesn't tell us); return a single-Untyped
            // shape, which covers the common `each { |x| }` case. Block
            // bodies that destructure with `|k, v|` will see `v` typed
            // as Untyped (right answer) but `k` will be missing
            // (analyzer fallback to Var); that residual is acceptable
            // — the caller has signed out of typing here.
            Ty::Untyped => Some(vec![Ty::Untyped]),
            _ => None,
        }
    }

    /// Walk the resolved method's signature and flip a trailing
    /// `kwargs: true` Hash to `kwargs: false` when the last param is
    /// positional (Required/Optional) with `Ty::Hash` type. Ruby's
    /// implicit kwargs-to-Hash collection doesn't survive into Crystal/
    /// strict targets — the IR has to commit one way or the other.
    /// Methods declared with `Keyword`/`KeywordRest` last params stay
    /// kwargs (the bare named-args call shape); methods declared with
    /// `opts = {}` (positional Hash) get the rewrite.
    /// `room.memberships.grant_to(users)` — an association EXTENSION
    /// method, resolved from the receiver's SHAPE because its type
    /// cannot carry the answer: the association read is
    /// `Array<Membership>`, and `Membership` has no `grant_to` (nor
    /// does `Room`). Reading the two hops here is the same thing the
    /// emit-time flattening reads when it rewrites the call to
    /// `room.memberships_grant_to(users)`.
    ///
    /// The owner has to be a KNOWN class and the pair has to be
    /// registered, so this resolves declared extension methods and
    /// nothing else — `room.memberships.no_such_thing` still lands in
    /// the ledger.
    pub(super) fn assoc_extension_ty(
        &self,
        recv: Option<&crate::expr::Expr>,
        method: &Symbol,
        self_ty: Option<&Ty>,
    ) -> Option<Ty> {
        let ExprNode::Send { recv: owner, method: assoc, block: None, .. } = &*recv?.node else {
            return None;
        };
        // A bare `memberships.grant_to(users)` reads the model's own.
        let owner_ty = match owner {
            Some(owner) => owner.ty.as_ref(),
            None => self_ty,
        };
        // Peel a nilable owner: `Room.first.memberships.grant_to(u)`
        // has a `Room | Nil` receiver, and the extension is the same
        // one either way — the nil case is a NoMethodError in Rails
        // too, reported (if at all) about `memberships`, not about the
        // extension.
        let id = match owner_ty? {
            Ty::Class { id, .. } => id,
            Ty::Union { variants } => variants.iter().find_map(|v| match v {
                Ty::Class { id, .. } => Some(id),
                _ => None,
            })?,
            _ => return None,
        };
        // Walk the parent chain: an STI subclass declares no
        // associations of its own, so campfire's `@room` — a
        // `Rooms::Closed` after `becomes!` — reaches `memberships`
        // and its extension block through `Room`.
        let key = (assoc.clone(), method.clone());
        let mut current = Some(id);
        for _ in 0..32 {
            let cls = self.classes().get(current?)?;
            if let Some(ty) = cls.assoc_extensions.get(&key) {
                return Some(ty.clone());
            }
            current = cls.parent.as_ref();
        }
        None
    }

    /// `message.boosts.loaded?` — Rails AssociationProxy spelling.
    ///
    /// The has_many reader types as `Array[Boost]`, which has no
    /// `loaded?`. Emit lowers the two-hop onto the synthesized
    /// `boosts_loaded?` Bool (`lower::assoc_loaded`), but `check` /
    /// LSP analyze without that pass and would otherwise residual the
    /// tip Campfire view. Mirror the rewrite's admission here: only
    /// when the owner actually has `<assoc>_loaded?` (has_many was
    /// synthesized) answer Bool — never catalog Relation `#loaded?`
    /// (invariant 6: no silent runtime gap).
    ///
    /// View locals are often `Untyped`; then fall back to the same
    /// unique-name rule `assoc_loaded` uses for non-model owners.
    pub(super) fn assoc_loaded_ty(
        &self,
        recv: Option<&crate::expr::Expr>,
        method: &Symbol,
        self_ty: Option<&Ty>,
    ) -> Option<Ty> {
        if method.as_str() != "loaded?" {
            return None;
        }
        let ExprNode::Send {
            recv: owner,
            method: assoc,
            args,
            block: None,
            ..
        } = &*recv?.node
        else {
            return None;
        };
        // A reader with no receiver is the enclosing model's own (`recurring_executions.loaded?`), as `lower::assoc_loaded` resolves it.
        let owner_ty = match owner {
            Some(owner) => owner.ty.as_ref(),
            None => self_ty,
        };
        // `association(:name).loaded?` — the reflection spelling of the
        // same question, for any association with a flat predicate.
        let assoc = if assoc.as_str() == "association" && args.len() == 1 {
            match &*args[0].node {
                ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value,
                _ => return None,
            }
        } else if args.is_empty() {
            assoc
        } else {
            return None;
        };
        let flat = Symbol::from(format!("{}_loaded?", assoc.as_str()));
        let has_flat = |id: &ClassId| -> bool {
            let mut current = Some(id);
            for _ in 0..32 {
                let Some(cid) = current else { return false };
                let Some(cls) = self.classes().get(cid) else { return false };
                if cls.instance_methods.contains_key(&flat) {
                    return true;
                }
                current = cls.parent.as_ref();
            }
            false
        };
        // Mirror `lower::assoc_loaded::owner_from_typed_recv`: a single
        // Class admits when it has `<assoc>_loaded?`; a Union admits
        // only when *every* class alternative does (no first-member
        // find_map — that would quiet check while emit still refuses).
        // Typed owners that miss the flat predicate return None — do
        // not fall through to the unique-name path (that is for
        // untyped view locals only).
        match owner_ty {
            Some(Ty::Class { id, .. }) => {
                return has_flat(id).then_some(Ty::Bool);
            }
            Some(Ty::Union { variants }) => {
                let ids: Vec<&ClassId> = variants
                    .iter()
                    .filter_map(|v| match v {
                        Ty::Class { id, .. } => Some(id),
                        _ => None,
                    })
                    .collect();
                return (!ids.is_empty() && ids.iter().all(|id| has_flat(id)))
                    .then_some(Ty::Bool);
            }
            _ => {}
        }
        // Untyped / missing owner type (view local): unique `<assoc>_loaded?`
        // across modeled classes, matching `lower::assoc_loaded`'s
        // unique-name path for views.
        let mut found = false;
        for cls in self.classes().values() {
            if cls.instance_methods.contains_key(&flat) {
                if found {
                    return None;
                }
                found = true;
            }
        }
        found.then_some(Ty::Bool)
    }

    pub(super) fn normalize_trailing_kwargs(
        &self,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        args: &mut [crate::expr::Expr],
    ) {
        use crate::expr::ExprNode;
        use crate::ty::ParamKind;
        // Producer provenance must survive until the source declaration
        // selects native forwarding or the ordinary lowering projection.
        if args.iter().any(|a| matches!(&*a.node, ExprNode::KeywordSplat { .. })) {
            return;
        }
        let arg_count = args.len();
        let Some(last) = args.last_mut() else { return };
        if !matches!(&*last.node, ExprNode::Hash { kwargs: true, .. }) {
            return;
        }
        let Some(Ty::Class { id, .. }) = recv_ty else { return };
        let mut current_id: Option<&ClassId> = Some(id);
        let mut seen = 0usize;
        // For `Class.new(…)` calls, the actual signature lives on
        // `initialize` (Ruby/Crystal auto-generate `new` to forward
        // to `initialize`). Look up under `initialize` instead so
        // the kwargs-flip fires for typed `def initialize(opts =
        // {})` model constructors.
        let lookup_name = if method.as_str() == "new" {
            Symbol::from("initialize")
        } else {
            method.clone()
        };
        let sig: Option<&Ty> = loop {
            let Some(cid) = current_id else { break None };
            seen += 1;
            if seen > 32 {
                break None;
            }
            let Some(cls) = self.classes().get(cid) else { break None };
            if let Some(s) = cls.instance_methods.get(&lookup_name) {
                if cls.from_keyword_instance_methods.contains(&lookup_name) {
                    return;
                }
                break Some(s);
            }
            if let Some(s) = cls.class_methods.get(&lookup_name) {
                if cls.from_keyword_class_methods.contains(&lookup_name) {
                    return;
                }
                break Some(s);
            }
            current_id = cls.parent.as_ref();
        };
        // The same substitution dispatch makes, for the same reason:
        // a signature that declares `(instance) -> bool` (`==`,
        // `<=>`) must present a concrete param type to the check
        // below, not a self type it cannot classify.
        let sig = sig.map(|s| s.subst_self(&Ty::Class { id: id.clone(), args: Vec::new().into() }));
        let Some(Ty::Fn(fn_ty)) = sig else { return };
        let FnTy { params, .. } = *fn_ty;
        let Some(last_param) = params.last() else { return };
        // Only rewrite trailing kwargs `f(a, k: v)` into a positional Hash
        // `f(a, { k: v })` when the callee has no keyword params and the
        // trailing Hash actually lands on that last Hash parameter (not on an
        // earlier optional parameter, e.g. `def f(a, b = nil, opts = {})`
        // called as `f(x, b: 1)`).
        let has_keyword_params = params
            .iter()
            .any(|p| matches!(p.kind, ParamKind::Keyword { .. } | ParamKind::KeywordRest));
        let last_kind_positional = matches!(
            last_param.kind,
            ParamKind::Required | ParamKind::Optional
        );
        let last_ty_is_hash = matches!(*last_param.ty, Ty::Hash { .. });
        let lands_on_last = arg_count == params.len()
            && params[..params.len() - 1]
                .iter()
                .all(|p| matches!(p.kind, ParamKind::Required | ParamKind::Optional));
        if !has_keyword_params && last_kind_positional && last_ty_is_hash && lands_on_last {
            if let ExprNode::Hash { kwargs, .. } = &mut *last.node {
                *kwargs = false;
            }
            last.decisions |= crate::expr::NORMALIZED_TRAILING_KWARGS;
        }
    }

    fn ancestor_defining_class_method(&self, of: &ClassId, method: &Symbol) -> Option<ClassId> {
        let own = self.classes().get(of)?;
        if own.class_methods.contains_key(method) {
            return None;
        }
        let mut current = own.parent.clone();
        for _ in 0..32 {
            let id = current?;
            let cls = self.classes().get(&id)?;
            if cls.table.is_some() && cls.class_methods.contains_key(method) {
                return Some(id);
            }
            current = cls.parent.clone();
        }
        None
    }

    /// Whether the app defines `method` on `of`'s class side: a
    /// `def self.…` on it or a superclass, or in the `class_methods` of a
    /// concern either includes.
    fn source_class_side(&self, of: &ClassId, method: &Symbol) -> bool {
        ClassInfo::source_class_method(self.classes(), of, method)
    }

    /// Whether `of` is a program subclass of `Time` (tzinfo's `TimeWithOffset`).
    fn time_subclass(&self, of: &ClassId) -> bool {
        let mut current = self.classes().get(of).and_then(|c| c.parent.clone());
        for _ in 0..32 {
            let Some(id) = current else { return false };
            if id.0.as_str() == "Time" {
                return true;
            }
            current = self.classes().get(&id).and_then(|c| c.parent.clone());
        }
        false
    }

    fn source_ancestor(&self, of: &ClassId, method: &Symbol) -> Option<ClassId> {
        let mut current = self.classes().get(of)?.parent.clone();
        for _ in 0..32 {
            let id = current?;
            let cls = self.classes().get(&id)?;
            if cls.source_class_methods.contains(method) {
                return Some(id);
            }
            current = cls.parent.clone();
        }
        None
    }

    /// Whether source defines `method` on `of`'s instances (own, included or inherited), harvested or not.
    pub(super) fn declares_instance_method(&self, of: &ClassId, method: &Symbol) -> bool {
        let mut stack = vec![of];
        let mut seen = crate::det::HashSet::default();
        while let Some(id) = stack.pop() {
            let Some(cls) = self.classes().get(id).filter(|_| seen.insert(id)) else { continue };
            if cls.source_instance_methods.contains(method) {
                return true;
            }
            stack.extend(cls.includes.iter().chain(cls.parent.iter()));
        }
        false
    }

    /// Whether `of`'s records answer `method` with a reader made for them: a column's (`size`) or an association's.
    fn reads_generated(&self, of: &ClassId, method: &Symbol) -> bool {
        let mut at = Some(of);
        for _ in 0..32 {
            let Some(cls) = at.and_then(|id| self.classes().get(id)) else { return false };
            if cls.instance_methods.contains_key(method) {
                return true;
            }
            at = cls.parent.as_ref();
        }
        false
    }

    /// The return types of `method` as the strict subclasses of `of` define it, each its own first definition below
    /// `of`; empty when none does.
    fn descendant_instance_answers(&self, of: &ClassId, method: &Symbol) -> Vec<Ty> {
        self.descendant_instance_answers_known(of, method).unwrap_or_default()
    }

    /// [`Self::descendant_instance_answers`], with `None` where a subclass's answer is not known (a mixin's, a
    /// `method_missing`'s, or an untyped one) rather than absent.
    fn descendant_instance_answers_known(&self, of: &ClassId, method: &Symbol) -> Option<Vec<Ty>> {
        let classes = self.classes();
        let mut out: Vec<Ty> = Vec::new();
        for id in self.strict_descendants(of).iter() {
            let Some(cls) = classes.get(id) else { continue };
            // Not a subclass whose answer comes from a module it mixes in: dispatch reads it in an order this does not.
            if !cls.instance_methods.contains_key(method) && cls.includes.iter().any(|m| self.lookup_in_module(m, method).is_some()) {
                return None;
            }
            // Nor one whose `method_missing` answers it: that answer is not among the typed ones.
            let missing = Symbol::from("method_missing");
            if !cls.instance_methods.contains_key(method)
                && (cls.instance_methods.contains_key(&missing) || cls.includes.iter().any(|m| self.lookup_in_module(m, &missing).is_some()))
            {
                return None;
            }
            if let Some(ty) = cls.instance_methods.get(method) {
                let ty = unwrap_fn_ret(&ty.subst_self(&Ty::Class { id: id.clone(), args: Vec::new().into() }));
                // Not an answer bounded by the typed ones where one is untyped: it may be declared so, or not typed
                // yet (an earlier round's, which a later round answers).
                if matches!(ty, Ty::Untyped | Ty::Var { .. }) {
                    return None;
                }
                if !out.contains(&ty) {
                    out.push(ty);
                }
            }
        }
        Some(out)
    }

    /// Does `of` or an ancestor define `method` class-side (a scope, a
    /// `def self.…`, a runtime-declared class method)?
    pub(super) fn class_side_defines(&self, of: &ClassId, method: &Symbol) -> bool {
        let mut current = Some(of.clone());
        for _ in 0..32 {
            let Some(id) = current else { return false };
            let Some(cls) = self.classes().get(&id) else { return false };
            if cls.class_methods.contains_key(method) {
                return true;
            }
            current = cls.parent.clone();
        }
        false
    }

    /// Whether no value of `ty` answers `method`: each variant is a class whose chain the program
    /// defines, without it, up to a core class that does not answer it either.
    pub(super) fn never_responds(&self, ty: &Ty, method: &Symbol) -> bool {
        let variants: Vec<&Ty> = match ty {
            Ty::Union { variants } => variants.iter().collect(),
            t => vec![t],
        };
        !variants.is_empty()
            && variants.iter().all(|v| match v {
                Ty::Class { id, .. } => self.chain_lacks(id, method),
                _ => false,
            })
    }

    fn chain_lacks(&self, of: &ClassId, method: &Symbol) -> bool {
        const CORE: &[&str] = &["Object", "BasicObject", "StandardError", "Exception", "RuntimeError", "ArgumentError"];
        const EXCEPTION_METHODS: &[&str] = &["message", "backtrace", "backtrace_locations", "full_message", "detailed_message", "cause", "set_backtrace", "exception"];
        let mut current = Some(of.clone());
        for _ in 0..32 {
            let Some(id) = current else { return !crate::ruby_core::instance_methods::object_reaches_with_stdlib(method.as_str()) };
            let Some(cls) = self.classes().get(&id) else {
                return CORE.contains(&id.0.as_str().trim_start_matches("::"))
                    && !crate::ruby_core::instance_methods::object_reaches_with_stdlib(method.as_str())
                    && !EXCEPTION_METHODS.contains(&method.as_str());
            };
            // Not settled past a module the program does not define, or a `method_missing`: either may answer it.
            // Nor an open class: a gem the program does not model may define the method on it.
            // Nor one the source defines whose signature is not harvested yet.
            if cls.open
                || cls.instance_methods.contains_key(method)
                || cls.source_instance_methods.contains(method)
                || cls.instance_methods.contains_key(&Symbol::from("method_missing"))
                || cls.instance_methods.contains_key(&Symbol::from("respond_to_missing?"))
                || cls.includes.iter().any(|m| {
                    self.classes().get(m).is_none()
                        || self.lookup_in_module(m, method).is_some()
                        // A module's `method_missing` answers for its includer too.
                        || self.lookup_in_module(m, &Symbol::from("method_missing")).is_some()
                        || self.lookup_in_module(m, &Symbol::from("respond_to_missing?")).is_some()
                })
            {
                return false;
            }
            current = cls.parent.clone();
        }
        false
    }

    /// Whether `of`'s chain ends at `Object`, whose `try` (Active Support's) answers nil for a method it lacks.
    pub(super) fn reaches_object(&self, of: &ClassId) -> bool {
        let mut current = Some(of.clone());
        for _ in 0..32 {
            let Some(id) = current else { return true };
            if id.0.as_str().trim_start_matches("::") == "BasicObject" {
                return false;
            }
            let Some(cls) = self.classes().get(&id) else { return id.0.as_str().trim_start_matches("::") == "Object" };
            current = cls.parent.clone();
        }
        false
    }

    /// Whether the receiver's class writes `method` itself (a source `def`, on either side: the class object and its
    /// instances are one `Ty::Class`), whose return need not be the value assigned.
    pub(super) fn defines_writer_body(&self, recv: Option<&Ty>, method: &Symbol) -> bool {
        match recv {
            // (any class a union may hold, nil aside)
            Some(Ty::Union { variants }) => variants.iter().any(|v| self.defines_writer_body(Some(v), method)),
            Some(Ty::Class { id, .. }) => {
                if self.declares_instance_method(id, method) {
                    return true;
                }
                let mut stack = vec![id];
                let mut seen = crate::det::HashSet::default();
                while let Some(c) = stack.pop() {
                    let Some(cls) = self.classes().get(c).filter(|_| seen.insert(c)) else { continue };
                    if cls.source_class_methods.contains(method)
                        || cls.class_method_extensions.iter().chain(&cls.hook_extensions).any(|m| self.declares_instance_method(m, method))
                    {
                        return true;
                    }
                    stack.extend(cls.parent.iter());
                }
                false
            }
            _ => false,
        }
    }

    fn defines_instance_method(&self, of: &ClassId, method: &Symbol) -> bool {
        let mut current = Some(of.clone());
        for _ in 0..32 {
            let Some(id) = current else { return false };
            let Some(cls) = self.classes().get(&id) else { return false };
            if cls.instance_methods.contains_key(method)
                || cls.includes.iter().any(|m| self.lookup_in_module(m, method).is_some())
            {
                return true;
            }
            current = cls.parent.clone();
        }
        false
    }

    // The controller writer is the only setter whose assignment path
    // moves past dispatch. Leave other Ruby writers on their existing path.
    pub(super) fn controller_writer_receiver(&self, recv: &Ty) -> bool {
        match recv {
            Ty::Union { variants } => variants.iter().any(|ty| self.controller_writer_receiver(ty)),
            Ty::Class { id, .. } => {
                let mut current = Some(id.clone());
                for _ in 0..32 {
                    let Some(id) = current else { return false };
                    if id.0.as_str() == "ActionController::Base" { return true; }
                    current = self.classes().get(&id).and_then(|cls| cls.parent.clone());
                }
                false
            }
            _ => false,
        }
    }

    // Method existence is separate evidence from its return type. In
    // particular, an app writer may exist while its body is unresolved.
    pub(super) fn defines_writer_surface(&self, recv: &Ty, method: &Symbol, instance_receiver: bool) -> bool {
        match recv {
            Ty::Union { variants } => !variants.is_empty()
                && variants.iter().all(|ty| self.defines_writer_surface(ty, method, instance_receiver)),
            Ty::Class { id, .. } if instance_receiver => self.defines_instance_method(id, method),
            Ty::Class { id, .. } => {
                let mut current = Some(id.clone());
                for _ in 0..32 {
                    let Some(id) = current else { return false };
                    let Some(cls) = self.classes().get(&id) else { return false };
                    if cls.class_methods.contains_key(method) { return true; }
                    current = cls.parent.clone();
                }
                false
            }
            _ => false,
        }
    }

    pub(super) fn writer_has_missing_arm(&self, recv: &Ty, method: &Symbol,
        block_ret: Option<&Ty>, args: &[Expr], receiver_is_instance: bool) -> bool
    {
        let Ty::Union { variants } = recv else { return false };
        variants.iter().any(|arm| {
            // An unknown arm cannot turn a known instance into a class
            // receiver. Apply the shape check to this arm independently.
            let instance_receiver = receiver_is_instance && super::instance_shaped(arm);
            match arm {
                Ty::Union { .. } => self.writer_has_missing_arm(arm, method, block_ret, args, receiver_is_instance),
                Ty::Var { .. } | Ty::Untyped => false,
                Ty::Class { id, .. } if self.open_classes.is_some_and(|o| o.open(id, !instance_receiver).is_some()) => false,
                _ => matches!(self.dispatch_on(Some(arm), method, block_ret, args, instance_receiver), Ty::Var { .. })
                    && !self.defines_writer_surface(arm, method, instance_receiver),
            }
        })
    }

    /// What an `include Comparable` instance answers `method` as against
    /// `operand`: a Bool, when the instance answers it through Comparable
    /// ([`Self::comparable_owner`]) and the operand is one the app's `<=>`
    /// can read: of the receiver's class hierarchy, or not known. Any
    /// other operand stays unknown: the `<=>` would read a method the
    /// operand lacks.
    pub(super) fn comparable_view(&self, recv_ty: Option<&Ty>, method: &Symbol, operand: Option<&Ty>) -> Option<Ty> {
        let Some(Ty::Class { id, .. }) = recv_ty else { return None };
        if !self.comparable_owner(recv_ty, method) {
            return None;
        }
        let related = |from: &ClassId, to: &ClassId| {
            let mut current = Some(from);
            for _ in 0..32 {
                let Some(cid) = current else { return false };
                if cid == to {
                    return true;
                }
                current = self.classes().get(cid).and_then(|c| c.parent.as_ref());
            }
            false
        };
        let accepted = crate::emit::shared::operand::is_gradual_operand(operand)
            || matches!(operand, Some(Ty::Class { id: other, .. }) if related(other, id) || related(id, other));
        accepted.then_some(Ty::Bool)
    }

    /// Whether an `include Comparable` instance answers `method` through
    /// Comparable: nothing nearer the instance defines `method`, and the
    /// app defines the instance `<=>` Comparable reads, on the class, an
    /// ancestor or a module either includes. Without that `<=>`, Ruby's
    /// comparison raises. Only the methods Spinel's Comparable answers as
    /// CRuby's does on such a class. The strict targets refuse the class's
    /// `def <=>` itself.
    pub(super) fn comparable_owner(&self, recv_ty: Option<&Ty>, method: &Symbol) -> bool {
        let Some(Ty::Class { id, .. }) = recv_ty else { return false };
        if !COMPARABLE_VIEW_METHODS.contains(&method.as_str()) {
            return false;
        }
        let classes = self.classes();
        let spaceship = Symbol::from("<=>");
        let defines = |c: &ClassInfo, name: &Symbol| c.instance_methods.contains_key(name);
        let mut comparable = false;
        let mut has_spaceship = false;
        let mut current = Some(id.clone());
        let mut seen = 0;
        while let Some(cid) = current {
            seen += 1;
            let Some(info) = classes.get(&cid) else { return false };
            if seen > 64 || (info.open && !(comparable && has_spaceship)) {
                return false;
            }
            if !comparable && defines(info, method) {
                return false;
            }
            has_spaceship |= defines(info, &spaceship);
            for module in &info.includes {
                if !comparable && module_has_comparable(classes, module) {
                    comparable = true;
                } else if !comparable && classes.get(module).is_some_and(|m| defines(m, method)) {
                    return false;
                }
                // An instance method: a module's `self.<=>` is not the instance's.
                has_spaceship |= module.0.as_str() != "Comparable" && self.instance_method_in_module(module, &spaceship).is_some();
            }
            current = info.parent.clone();
        }
        comparable && has_spaceship
    }

    /// What an `include Enumerable` instance answers `method` as: the
    /// Array its `each` iterates, when the class's own `each` hands its
    /// block to that collection's (`ClassInfo::each_forwards_block`) and
    /// nothing nearer the instance defines `method`. Only the methods
    /// Spinel's Enumerable answers as CRuby's does on such a class.
    pub(super) fn enumerable_view(&self, recv_ty: Option<&Ty>, method: &Symbol) -> Option<Ty> {
        let Some(Ty::Class { id, .. }) = recv_ty else { return None };
        if !ENUMERABLE_METHODS.contains(&method.as_str()) {
            return None;
        }
        let classes = self.classes();
        // The csv library's own two: a Table is its rows, and a Row its pairs of header and field, not Strings: a converter answers any.
        if let Some(elem) = match id.0.as_str() {
            "CSV::Table" => Some(csv_class("CSV::Row")),
            "CSV::Row" => Some(Ty::Tuple { elems: vec![Ty::Untyped, Ty::Untyped].into() }),
            _ => None,
        } && !classes.get(id).is_some_and(|c| c.instance_methods.contains_key(method))
        {
            return Some(Ty::Array { elem: elem.into() });
        }
        let owns = |c: &ClassInfo| c.instance_methods.contains_key(method) || c.class_methods.contains_key(method);
        let mut current = Some(id.clone());
        let mut elem = None;
        let mut seen = 0;
        while let Some(cid) = current {
            seen += 1;
            let info = classes.get(&cid)?;
            if seen > 64 || owns(info) || info.open {
                return None;
            }
            if elem.is_none() && info.instance_methods.contains_key(&Symbol::from("each")) {
                if !info.each_forwards_block {
                    return None;
                }
                elem = match unwrap_fn_ret(&info.instance_methods[&Symbol::from("each")]) {
                    Ty::Array { elem } => Some(elem),
                    _ => return None,
                };
            }
            for module in &info.includes {
                if module_has_enumerable(classes, module, 0) {
                    return elem.map(|elem| Ty::Array { elem });
                }
                if classes.get(module).is_some_and(owns) {
                    return None;
                }
            }
            current = info.parent.clone();
        }
        None
    }

    pub(super) fn dispatch(
        &self,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        block_ret: Option<&Ty>,
        args: &[crate::expr::Expr],
    ) -> Ty {
        self.dispatch_on(recv_ty, method, block_ret, args, false)
    }

    // The class object and its instances are the same `Ty::Class`, so only the caller, which sees the receiver expression, can tell the side.
    pub(super) fn dispatch_on(
        &self,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        block_ret: Option<&Ty>,
        args: &[crate::expr::Expr],
        instance_receiver: bool,
    ) -> Ty {
        // A bound selects the instance method table, but RBS `self` still
        // denotes the original parameter. An explicit return of the bound
        // (e.g. Entry) must remain distinct from that parameter.
        let original_receiver = recv_ty;
        let bound;
        let (recv_ty, instance_receiver, bounded_self) =
            if let Some(param) = recv_ty && let Some(id) = param.nominal_bound()
            {
                if matches!(method.as_str(), "dup" | "clone" | "itself" | "freeze" | "tap")
                    && !self.defines_instance_method(id, method)
                {
                    return param.clone();
                }
                // A nominal bound describes instances. The universal
                // Class#new fallback does not apply to a value of T.
                if method.as_str() == "new" && !self.defines_instance_method(id, method) {
                    return unknown();
                }
                bound = crate::rbs::map_class_instance(id.0.as_str(), Vec::new());
                (Some(&bound), true, Some(param))
            } else {
                (recv_ty, instance_receiver, None)
            };
        if !instance_receiver
            && (matches!(method.as_str(), "find_by" | "find_by!") || method.as_str().starts_with("find_by_"))
            && let Some(Ty::Class { id, .. }) = recv_ty
        {
            if ClassInfo::class_method_ownership_unknown(self.classes(), id, method) { return Ty::Untyped; }
            if let Some(ty) = ClassInfo::source_class_method_type(self.classes(), id, method) { return unwrap_fn_ret(ty); }
        }
        if let Some(recv) = recv_ty
            && crate::lower::attached::finds_attachment_by_id(recv, method, args, block_ret.is_some())
        {
            return crate::lower::attached::found_attachment_ty();
        }
        // Not untyped for a `map` of an unknown list to Hashes: `create(rows)` of it answers records, not one.
        if method.as_str() == "map"
            && args.is_empty()
            && matches!(recv_ty, Some(Ty::Untyped | Ty::Var { .. }))
            && let Some(row @ Ty::Hash { .. }) = block_ret
        {
            return Ty::Array { elem: std::sync::Arc::new(row.clone()) };
        }
        // A typed Promise answers its value, and `then` a Promise of the
        // block's value (`analyze::promise`).
        if let Some(value) = recv_ty.and_then(crate::analyze::promise::value_of) {
            match method.as_str() {
                "value" if args.is_empty() => return value.clone(),
                "then" => return crate::analyze::promise::of(block_ret.cloned().unwrap_or(Ty::Untyped)),
                _ => {}
            }
        }
        if let Some(held) = recv_ty.and_then(crate::analyze::pool::held_by) {
            match method.as_str() {
                "with" | "then" => return block_ret.cloned().unwrap_or(Ty::Untyped),
                "checkout" => return held.clone(),
                _ => {}
            }
        }
        if method.as_str() == "new"
            && !instance_receiver
            && let Some(Ty::Class { id, .. }) = recv_ty
            && id.0.as_str() == crate::analyze::pool::CLASS
            && self.classes().contains_key(&ClassId(Symbol::from("ConnectionPool::PoolShuttingDownError")))
            && let Some(held) = block_ret
        {
            return crate::analyze::pool::of(held.clone());
        }
        // A model class's own `create` / `create!` of an Array of attribute Hashes, unless the app defines it.
        if !instance_receiver
            && creates_rows(method, args)
            && let Some(Ty::Class { id, .. }) = recv_ty
            && self.is_model_class(recv_ty)
            && !self.source_class_side(id, method)
        {
            return Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: id.clone(), args: vec![].into() }) };
        }
        let controller_writer = method.as_str() == "content_type="
            && recv_ty.is_some_and(|ty| self.controller_writer_receiver(ty));
        // Not the stdlib's String form too: the port reads `other.octets`, which a String lacks.
        if let Some(Ty::Class { id, .. }) = recv_ty
            && id.0.as_str() == "IPAddr"
            && instance_receiver
            && method.as_str() == "include?"
            && let [other] = args
            && matches!(other.ty.as_ref(), Some(Ty::Class { id: o, .. }) if o.0.as_str() == "IPAddr")
            && other.decisions & crate::expr::CLASS_OBJECT_VALUE == 0
        {
            return Ty::Bool;
        }
        // `Parameters` is a Hash-shaped bag: what its own class does not
        // answer (`fetch`, `each`, `map`, `count`, ...) is the Hash
        // reading over Symbol -> param value. Done here,
        // not only where a `params` receiver is typed, so the Parameters
        // arm of an element read's union answers the same surface.
        if let Some(Ty::Class { id, .. }) = recv_ty {
            if id.0.as_str() == "ActionController::Parameters"
                && !matches!(method.as_str(), "new" | "tap")
                && !self.classes().get(id).is_some_and(|c| {
                    c.instance_methods.contains_key(method) || c.class_methods.contains_key(method)
                })
            {
                let as_hash = params_as_hash();
                return self.dispatch(Some(&as_hash), method, block_ret, args);
            }
        }
        // An app class under a core collection (discourse's `class Enum < Hash`): what its own chain does not define is
        // the core class's, over values the analysis does not follow.
        // Not the class object's own calls (`Ordinal.name`), nor a method answering the receiver itself, which keeps its
        // class (`freeze`, `tap`).
        if let Some(Ty::Class { id, .. }) = recv_ty
            && instance_receiver
            && !matches!(method.as_str(), "freeze" | "itself" | "tap" | "dup" | "clone")
            && let Some(core) = self.core_ancestor(id, method)
        {
            // Not dispatched as a String: the subclass keeps its nominal type, which the rewrite to `Time.zone.parse` does not see.
            if core == "String" && method.as_str() == "in_time_zone" {
                return unknown();
            }
            let as_core = match core {
                "Hash" => Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) },
                "Array" => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
                _ => Ty::Str,
            };
            return self.dispatch(Some(&as_core), method, block_ret, args);
        }
        // What `errors` does not answer itself it delegates to its Array of `ActiveModel::Error`, as Rails' Enumerable does.
        if let Some(Ty::Class { id, .. }) = recv_ty {
            if id.0.as_str() == "ActiveModel::Errors"
                && crate::lower::errors_index::ERROR_ITERATORS.contains(&method.as_str())
                && (method.as_str() != "partition" || block_ret.is_some())
                && !self.classes().get(id).is_some_and(|c| c.instance_methods.contains_key(method))
            {
                let as_array = Ty::Array {
                    elem: std::sync::Arc::new(Ty::Class { id: ClassId(Symbol::from("ActiveModel::Error")), args: vec![].into() }),
                };
                return self.dispatch(Some(&as_array), method, block_ret, args);
            }
        }
        // Not on a class object: `Clock < Base` there is Module#<, the subclass relation.
        if instance_receiver
            && let [operand] = args
            && let Some(ty) = self.comparable_view(recv_ty, method, operand.ty.as_ref())
        {
            return ty;
        }
        let csv_rows = matches!(recv_ty, Some(Ty::Class { id, .. }) if matches!(id.0.as_str(), "CSV::Table" | "CSV::Row"));
        if csv_rows
            && block_ret.is_some()
            && matches!(method.as_str(), "each" | "each_pair" | "each_with_index" | "each_slice" | "each_cons" | "reverse_each")
        {
            return recv_ty.cloned().unwrap_or(Ty::Untyped);
        }
        if let Some(view) = self.enumerable_view(recv_ty, method) {
            // Not by the Array rule below, which reads a list of any class as a relation, whose `find` answers a record or raises.
            if csv_rows && method.as_str() == "find" && let Ty::Array { elem } = &view {
                return union_of((**elem).clone(), Ty::Nil);
            }
            return self.dispatch(Some(&view), method, block_ret, args);
        }
        // `self[:generated_at]` / `read_attribute(:generated_at)` read
        // the attribute TYPECAST, so `Time?` for a datetime column and
        // `BigDecimal?` for a decimal one -- the same value the
        // column's own reader answers. The catalog entry for `[]`
        // and `read_attribute` says `String`, the shape of the
        // storage text the lowered model deals in, which is not what
        // the source program reads: `self[:rate] || BigDecimal("1")`
        // was `String`, and `1 / rate` an "Integer / String" error.
        // Only a literal name that IS an attribute is answered; any
        // other key keeps the catalog's answer.
        if let (true, Some(Ty::Class { id, .. })) = (
            matches!(method.as_str(), "[]" | "read_attribute" | "_read_attribute"),
            recv_ty,
        ) {
            if let Some(ty) = self.attribute_by_name(id, args) {
                return ty;
            }
        }
        // Literal indexes can select a known tuple slot. Other array
        // operations and reads after mutation use the union of the slots.
        if let Some(ty @ Ty::Tuple { elems }) = recv_ty {
            if method.as_str() == "[]" && let [index] = args
                && let Some((selection, _)) = ty.tuple_index(index)
            {
                use crate::ty::TupleIndex;
                return match selection {
                    TupleIndex::Field(at) => elems[at].clone(),
                    TupleIndex::Missing => Ty::Nil,
                    TupleIndex::Dynamic => elems.iter().cloned().fold(Ty::Nil, union_of),
                };
            }
            return self.dispatch(Some(&tuple_as_array(elems)), method, block_ret, args);
        }
        // `Class[C]` — a method that returns the class object itself
        // (see `class_object_return_ty`). Dispatch reads it back as
        // `C`, the flattened type a bare `C` constant already has, so
        // a call on the returned class resolves exactly as one written
        // on the constant does.
        if let Some(Ty::Class { id, args: of }) = recv_ty {
            if id.0.as_str() == "Class" && of.len() == 1 {
                return self.dispatch(Some(&of[0]), method, block_ret, args);
            }
            if id.0.as_str() == PARAM_VALUE {
                // Not typed as a String's: a parameter read by `&.` reaches the emitter untyped, where the rewrite to `Time.zone.parse` cannot see it.
                if method.as_str() == "in_time_zone" {
                    return unknown();
                }
                if method.as_str() == "to_date" && args.is_empty() && block_ret.is_none() {
                    return Ty::Union { variants: vec![Ty::Date, Ty::Nil].into() };
                }
                // Each a value of the request again, whose own reads take a Symbol; a row of them for several keys.
                if method.as_str() == "pluck" && !args.is_empty() {
                    return param_pluck(args);
                }
                return param_value_method(method, block_ret).unwrap_or_else(|| str_method(method));
            }
        }
        // Retain the nominal ancestry of class values derived from an
        // exception owner, so a later/aliased constructor cannot erase its refusal.
        if !instance_receiver
            && let Some(ty) = self.derived_storage_class_value(recv_ty, method, args)
        {
            return ty;
        }
        // `obj.class` is receiver-aware: our type system flattens the
        // class object and instances onto the same `Ty::Class { id }`,
        // so `instance_of_Base.class` returns `Ty::Class { Base }`
        // (not the generic `Ty::Class { Class }`). Keeps the type
        // available for chained dispatch like `self.class.table_name`.
        // For non-class receivers (`1.class`, `"x".class`) we still
        // hand back generic `Class` since the per-primitive metaclass
        // isn't represented in the registry.
        // `record.becomes!(Rooms::Closed)` — Rails' STI recast. The
        // answer is named by the ARGUMENT, not the receiver, which no
        // class table can express, so it is resolved here rather than
        // through the registry walk. `lower::sti_scope` rewrites the
        // call to `Rooms::Closed.becomes_from(record)` after analyze;
        // both spellings answer the same class, and without this one
        // campfire's `@room = @room.becomes!(Rooms::Closed)` made
        // `@room` shapeless for every read downstream of the filter
        // that ran it — four in the Closeds controller, two in Opens.
        if matches!(method.as_str(), "becomes" | "becomes!") && args.len() == 1 {
            if let ExprNode::Const { path } = &*args[0].node {
                return Ty::Class {
                    id: ClassId(Symbol::from(
                        path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::").as_str(),
                    )),
                    args: vec![].into(),
                };
            }
        }
        // `recv.try(:m, …)` — the method's answer, or nil when the
        // receiver does not respond. Precise when the registry knows
        // `m` on the receiver's class (walking its parents and mixins);
        // otherwise the gradual answer stands — silence about a method
        // is not a claim that the class lacks it.
        // Kernel#instance_variable_set answers the value it sets (Devise's `@resource = instance_variable_set("@#{name}", record)`).
        if method.as_str() == "instance_variable_set"
            && let [_, value] = args
            && let Some(ty) = value.ty.clone().filter(|t| !t.is_open())
            // Not a receiver whose chain defines its own.
            && !matches!(recv_ty, Some(Ty::Class { id, .. }) if self.chain_defines(id, method))
        {
            return ty;
        }
        if matches!(method.as_str(), "try" | "try!") {
            // A core value answers its own method too (Doorkeeper's `options.try(:dup)` on a Hash): `try` lowers to the
            // direct call (`lower::try_guard`), which a typeless `try` left to fail its dispatch check.
            let nilable = recv_ty.is_some_and(|t| t.clone().strip_nil() != *t);
            let named = match args.first().map(|a| &*a.node) {
                Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => Some(value.clone()),
                Some(ExprNode::Lit { value: crate::expr::Literal::Str { value } }) => Some(Symbol::from(value.as_str())),
                _ => None,
            };
            // Only the name alone, and one that takes no block: an argument or a block changes what a core method
            // answers (`first(2)`, `fetch { }`), and an iterator's blockless form is an Enumerator (`map`).
            let alone = args.len() == 1
                && block_ret.is_none()
                && named.as_ref().is_some_and(|m| {
                    matches!(m.as_str(), "dup" | "clone" | "freeze" | "to_s" | "to_a" | "to_h" | "size" | "length" | "empty?" | "first" | "last" | "keys" | "values" | "compact")
                });
            let core = match (recv_ty.map(|t| t.clone().strip_nil()), &named) {
                (Some(Ty::Hash { key, value }), Some(m)) if alone => Some(hash_method(m, &key, &value, None, &[])),
                (Some(Ty::Array { elem }), Some(m)) if alone => Some(array_method(m, &elem, None)),
                (Some(Ty::Str), Some(m)) if alone => Some(str_method(m)),
                _ => None,
            };
            if let Some(ty) = core.filter(|t| !matches!(t, Ty::Untyped) && !t.is_open()) {
                return if nilable { union_of(ty, Ty::Nil) } else { ty };
            }
            // A nullable receiver (`@user.try(:username)` with `@user:
            // User?`) answers the same: `nil.try` is nil, already in the
            // union below.
            let recv_ty = recv_ty.map(|t| t.clone().strip_nil());
            if let (Some(receiver @ Ty::Class { id, .. }), Some(first)) = (recv_ty.as_ref(), args.first()) {
                // `try(:m)` and `try("m")` name the same method.
                let name = match &*first.node {
                    ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => Some(value.clone()),
                    ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(Symbol::from(value.as_str())),
                    _ => None,
                };
                if let Some(m) = &name {
                    let mut cur = Some(id.clone());
                    let mut depth = 0;
                    while let Some(cid) = cur {
                        let Some(cls) = self.classes().get(&cid) else { break };
                        if let Some(ty) = cls.instance_methods.get(m)
                            .or_else(|| cls.class_methods.get(m).filter(|_| bounded_self.is_none()))
                        {
                            // Same substitution as dispatch, against the
                            // receiver's class: `try(:instance)` on a
                            // subclass answers the subclass.
                            let ty = ty.subst_receiver(&cid, bounded_self.unwrap_or(receiver));
                            return union_of(unwrap_fn_ret(&ty), Ty::Nil);
                        }
                        depth += 1;
                        if depth > 32 {
                            break;
                        }
                        cur = cls.parent.clone();
                    }
                }
            }
        }
        if method.as_str() == "class" {
            return match recv_ty {
                Some(Ty::Class { id, args }) => Ty::Class {
                    id: id.clone(),
                    args: args.clone(),
                },
                // Not the bare Class for a union of classes: each is its own class's (Devise's `resource.class.model_name` over two mappings' models).
                // Nor a union of class objects (`flag ? User : Admin`), whose `.class` is `Class` itself.
                Some(Ty::Union { variants })
                    if !variants.is_empty()
                        && variants.iter().all(|v| matches!(v, Ty::Class { id, .. } if id.0.as_str() != "Class" && !self.defines_instance_method(id, &Symbol::from("class")))) =>
                {
                    Ty::Union { variants: variants.clone() }
                }
                _ => Ty::Class {
                    id: ClassId(Symbol::from("Class")),
                    args: vec![].into(),
                },
            };
        }
        // `freeze` / `itself` are receiver-identity: they return the
        // receiver unchanged. Receiver-aware (so they can't sit in the
        // receiver-agnostic `universal_method` table) and resolved before
        // the per-type tables so they work on every type — most
        // importantly the `CONST = {…}.freeze` idiom, where the trailing
        // `.freeze` must preserve the literal's Hash/Array/Range type for
        // the constant registry. With a known receiver, hand it back; with
        // none, fall through to `unknown()` like any other receiver-less
        // call.
        if bounded_self.is_none() && matches!(method.as_str(), "freeze" | "itself") {
            if let Some(ty) = original_receiver {
                return ty.clone();
            }
        }
        // `tap` is receiver-identity too — the block's value is
        // discarded and the receiver handed back — so it belongs with
        // `freeze`/`itself`, not in the receiver-agnostic
        // `universal_method` table (whose Untyped answer swallowed
        // `create!(…).tap { |room| … }` — the campfire idiom — into
        // the gradual escape). No-receiver falls through like the
        // pair above.
        if bounded_self.is_none() && method.as_str() == "tap" {
            if let Some(ty) = original_receiver {
                return ty.clone();
            }
        }
        // `presence` hands the receiver back or nil, so on a typed
        // receiver it is `T?` — what `lower::blank` stamps on the
        // `blank? ? nil : r` it rewrites the site to. Resolved ahead of
        // the receiver-agnostic table, which answers `Untyped`.
        //
        // Not an Array: a `has_many` reader types as one while the
        // runtime answers a Relation, and `lower::enumerable_ext` reads
        // the untyped half of `rel.presence || [x]` as its sign that
        // the value may be either.
        //
        // A class defining its own `presence` (a helper taking the value,
        // `presence(str)`) is not ActiveSupport's: its declaration answers.
        // ActiveSupport's takes no argument, so a call given one is never
        // it, even before the owner's method table is complete.
        if method.as_str() == "presence" && args.is_empty() && !self.owns_operator(recv_ty, method, !instance_receiver) {
            if let Some(ty) = original_receiver.filter(|ty| {
                !matches!(ty, Ty::Var { .. } | Ty::Array { .. } | Ty::Untyped)
            }) {
                return super::union_of(ty.clone(), Ty::Nil);
            }
        }
        // `.call` on a value TYPED as a function (an RBS `^() -> T`
        // parameter — `broadcast_render(blk)`'s `blk.call` is the
        // runtime site) answers the function's declared return. Only
        // a `Ty::Fn` receiver claims this; anything else keeps its
        // own `call` (a callable app class, an untyped proc).
        if matches!(method.as_str(), "call" | "[]") {
            if let Some(Ty::Fn(fn_ty)) = recv_ty {
                // Not left a type variable: `call` is known, and what the body answers is the body's own sends' to report.
                return match &*fn_ty.ret {
                    Ty::Var { .. } => Ty::Untyped,
                    ret => ret.clone(),
                };
            }
        }
        // `then` / `yield_self` are the receiver-identity pair's mirror:
        // where `tap` discards the block's value and hands the receiver
        // back, these hand the BLOCK's value back. Kernel methods, so
        // they apply to every receiver and have to be resolved here for
        // the same reason `freeze` is — ahead of the per-type tables,
        // which have no arm for a class the analyzer models only as a
        // name. Blockless (`then` returning an Enumerator) is not a
        // shape any corpus app writes; `Untyped` is the honest answer.
        // A class defining its own `then` (a promise's, which yields the
        // fulfilled value and answers a new promise) is not Kernel's: its
        // declaration answers, as `block_params_for` leaves the block's
        // parameters unbound for it.
        if matches!(method.as_str(), "then" | "yield_self")
            && recv_ty.is_some()
            && !self.owns_operator(recv_ty, method, !instance_receiver)
        {
            return block_ret.cloned().unwrap_or(Ty::Untyped);
        }
        // Not the block's value alone: a `throw` without a value leaves Kernel#catch answering nil.
        if method.as_str() == "catch"
            && (recv_ty.is_none() || !self.owns_operator(recv_ty, method, !instance_receiver))
            && let Some(block) = block_ret
        {
            return union_of(block.clone(), Ty::Nil);
        }
        // `Model.transaction { … }` / `ActiveRecord::Base.transaction
        // { … }` returns its block's value (commit) — the registered
        // class-side entry says Untyped ("we don't statically track"),
        // but right here the block's return IS tracked, so hand it
        // back. Class receivers only: that is the AR idiom's shape,
        // and it keeps an app's own instance method named
        // `transaction` out of this arm. Campfire's
        // `Room.create_for` is the beneficiary — `transaction do
        // create!(…).tap { … } end` now answers the model instead of
        // dissolving the whole `find_or_create_for` chain to poly.
        // Only an INFORMATIVE block type is adopted: a `Var` block
        // (e.g. `transaction { @story.save }` over an unmodeled ivar)
        // falls through to the registered `Untyped`, which is the
        // gradual answer and not a dispatch failure.
        if let Some(t) = self.block_value_return(recv_ty, method, block_ret) {
            return t;
        }
        let source_defined_class_method = |ty: Option<&Ty>, name: &Symbol| {
            let Some(Ty::Class { id, .. }) = ty else { return false };
            let mut current = Some(id.clone());
            for _ in 0..32 {
                let Some(cid) = current else { break };
                let Some(cls) = self.classes().get(&cid) else { break };
                if cls.source_class_methods.contains(name)
                    || cls.includes.iter().any(|m| {
                        self.classes()
                            .get(m)
                            .is_some_and(|c| c.source_class_methods.contains(name))
                    })
                {
                    return true;
                }
                current = cls.parent.clone();
            }
            false
        };
        if matches!(method.as_str(), "transaction" | "while_preventing_writes")
            && matches!(recv_ty, Some(Ty::Class { .. }))
            && (method.as_str() == "transaction"
                || (!instance_receiver
                    && !source_defined_class_method(recv_ty, method)
                    && (self.is_model_class(recv_ty)
                        || matches!(recv_ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveRecord::Base"))))
        {
            if let Some(ret) = block_ret {
                if !matches!(ret, Ty::Var { .. }) {
                    return ret.clone();
                }
            }
        }
        // `record.with_lock { ... }` (`ActiveRecord::Locking::Pessimistic`)
        // runs `transaction { lock!; yield }` and answers the block's value.
        // Adopt the informative block type on model instances (mirroring
        // `transaction`) when the model uses the cataloged `Untyped` entry.
        if method.as_str() == "with_lock"
            && instance_receiver
            && self.is_model_class(recv_ty)
            && matches!(
                recv_ty.and_then(|t| match t {
                    Ty::Class { id, .. } => self.classes().get(id).and_then(|c| c.instance_methods.get(method)),
                    _ => None,
                }),
                None | Some(Ty::Untyped)
            )
        {
            if let Some(ret) = block_ret {
                if !matches!(ret, Ty::Var { .. }) {
                    return ret.clone();
                }
            }
        }
        // `recv.send(:m, …)` / `public_send` / `__send__` — Ruby's
        // reflective dispatch. With a LITERAL symbol/string argument
        // it's just a renamed call: dispatch the named method on the
        // receiver (tier 1 — `self.send(:title)` → the `title` method's
        // return). With a dynamic argument it can land on any of the
        // receiver's methods, so bound it by the union of the receiver
        // class's instance-method return types (tier 2), which absorbs
        // to `Untyped` when any is gradual. Either way it resolves —
        // never "no known method `send`". (The argument set is often a
        // literal array iterated by a block, e.g. `as_json`; tightening
        // the dynamic case to that enumerated set is a tier-3 follow-up.)
        if matches!(method.as_str(), "send" | "public_send" | "__send__") {
            if let Some(first) = args.first() {
                let literal_name = match &*first.node {
                    ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => {
                        Some(value.clone())
                    }
                    ExprNode::Lit { value: crate::expr::Literal::Str { value } } => {
                        Some(Symbol::from(value.as_str()))
                    }
                    _ => None,
                };
                // Same receiver, so the same side: an instance's send(:m) is its own m, not a class method m.
                if let Some(name) = literal_name {
                    // A source reflection wrapper owns this call too;
                    // only the builtin send aliases rename the target.
                    if !instance_receiver && (name.as_str().starts_with("find_by_")
                        || matches!(name.as_str(), "find_by" | "find_by!"))
                        && let Some(Ty::Class { id, .. }) = recv_ty
                        && ClassInfo::source_class_method(self.classes(), id, method)
                    {
                        return ClassInfo::source_class_method_type(self.classes(), id, method)
                            .map(unwrap_fn_ret).unwrap_or(Ty::Untyped);
                    }
                    return self.dispatch_on(original_receiver, &name, block_ret, &args[1..], instance_receiver);
                }
            }
            return match recv_ty {
                Some(t) => self.receiver_method_return_union(t, bounded_self.unwrap_or(t)),
                None => Ty::Untyped,
            };
        }
        // The call's arguments, under a name the `Ty::Class { id, args }`
        // pattern below does not shadow.
        let call_args = args;
        // `Module#===`, asked of the class rather than of the value:
        // `ActiveRecord::Base === value`. A boolean, like the `is_a?`
        // it mirrors, and the only form of the question that is not a
        // method on the value — which an app may answer as it likes and
        // a `BasicObject` does not have at all. The class side only:
        // `Proc#===` calls the proc and answers what the proc answers,
        // and `Range#===` / `Regexp#===` are typed with their receivers.
        if method.as_str() == "===" && !instance_receiver && call_args.len() == 1 {
            return Ty::Bool;
        }
        // Universal Ruby methods — available on every object regardless
        // of receiver type. Resolved first so `nil?`, `is_a?`, etc.
        // don't fall through to per-type method tables that would miss.
        // Unoverridden identity methods on a bound already returned T above.
        if !(method.as_str() == "presence" && self.owns_operator(recv_ty, method, !instance_receiver))
            && !(bounded_self.is_some() && matches!(method.as_str(), "tap" | "itself"))
            && let Some(ty) = universal_method(method)
        {
            return ty;
        }
        // Captured before the match: the `Ty::Class { id, args }` arm
        // below shadows the call-args slice with the class's generic
        // type args, so the `format_db_time` intrinsic's arg-
        // optionality probe must read the real first argument here.
        let first_arg_is_plain_time =
            matches!(args.first().and_then(|a| a.ty.as_ref()), Some(Ty::Time));
        match recv_ty {
            None => unknown(),
            // `with_indifferent_access` on a gradual receiver (a json
            // column's reader, `extras || {}`): ActiveSupport answers a
            // String-keyed copy of the Hash whatever it was read from,
            // and `lower::indifferent_access` lowers the call to that
            // conversion. Ahead of the gradual absorption below, which
            // would leave every call chained on it untyped.
            Some(ty) if method.as_str() == "with_indifferent_access" && args.is_empty()
                && crate::analyze::indifferent::from_gradual(ty).is_some() =>
            {
                crate::analyze::indifferent::from_gradual(ty).unwrap()
            }
            // RBS-declared gradual receiver. Method dispatch on
            // `Untyped` returns `Untyped` — the gradual choice
            // propagates through the IR. Author-signed opt-out,
            // distinct from `Var` (inference gap, returns `unknown()`).
            //
            // EXCEPT THE CONVERSIONS, which have a fixed return type
            // whatever the receiver is: `x.to_s` is a String even when
            // nothing is known about `x`. The `Var` arm below already
            // says so; saying it here too is what lets a chain RECOVER
            // from a gradual receiver instead of staying gradual to its
            // end. campfire's `stream_name.to_s.split(":", 2).second`
            // is the case that earned it — `stream_name` is an untyped
            // class-method param, so the whole chain absorbed, `second`
            // reached the emit as a dynamic dispatch, and on a target
            // with no `Array#second` it was a NoMethodError that killed
            // the process on the first cable subscribe.
            //
            // Signing out of typing for a receiver is not signing out
            // of Ruby's own guarantees about the answer.
            Some(Ty::Untyped) => conversion_fallback(method).unwrap_or(Ty::Untyped),
            Some(Ty::TypeParam { .. }) => conversion_fallback(method).unwrap_or_else(unknown),
            Some(receiver @ Ty::Class { id, args }) => {
                // `GlobalID::Locator.locate(…, only: Model)` /
                // `locate_signed(…, only: Model, for:)` — the literal
                // `only:` IS the finder, so the answer is that model
                // (nilable: a bad/mismatched gid is nil). Refined here
                // rather than in the registry: the registry cannot see
                // the call-site kwarg.
                if id.0.as_str() == "GlobalID::Locator"
                    && matches!(method.as_str(), "locate" | "locate_signed")
                {
                    if let Some(model) = locator_only_class(call_args) {
                        return Ty::Union {
                            variants: vec![
                                Ty::Class { id: model, args: vec![].into() },
                                Ty::Nil,
                            ]
                            .into(),
                        };
                    }
                }
                if id.0.as_str() == "Date" {
                    if let Some(ty) = date_constructor(method, call_args) {
                        return ty;
                    }
                }
                // `Range` is modeled as `Ty::Class { id: "Range", args:
                // [elem] }` (see the body-typer's `ExprNode::Range` arm),
                // not a dedicated `Ty` variant, so its methods live in a
                // small table keyed off the element type rather than the
                // class registry. Covers the `CONST = (a..b).freeze` idiom
                // (`SCORE_RANGE_TO_HIDE.include?(score)`, `.first`) and
                // any other range value flowing through dispatch.
                if id.0.as_str() == "Range" {
                    if method.as_str() == "new" && args.is_empty() && (2..=3).contains(&call_args.len())
                        && !call_args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. }))
                    {
                        let elem = call_args[0].ty.clone().or_else(|| call_args[1].ty.clone()).unwrap_or(Ty::Untyped);
                        return Ty::Class { id: id.clone(), args: vec![elem].into() };
                    }
                    if let Some(ty) = range_method(method, args.first()) {
                        return ty;
                    }
                    // Not without a block: the enumerator it answers has no type here.
                    if method.as_str() == "each_with_index" && block_ret.is_some()
                        && crate::lower::range_enumerable::iterated_elem(recv_ty).is_some()
                    {
                        return recv_ty.cloned().unwrap_or_else(unknown);
                    }
                    // Not answered off the Range: `lower::range_enumerable` reads these through `to_a`.
                    if crate::lower::range_enumerable::THROUGH_ARRAY.contains(&method.as_str())
                        && let Some(elem) = crate::lower::range_enumerable::iterated_elem(recv_ty)
                    {
                        let array = Ty::Array { elem: std::sync::Arc::new(elem) };
                        return self.dispatch(Some(&array), method, block_ret, call_args);
                    }
                }
                // `ActiveSupport.parse_db_time(<stored text>)` — the
                // synthesized temporal-column reader intrinsic (see
                // `src/lower/model_to_library/schema.rs`). It parses
                // ISO-8601 storage text into a native `Time` (nilable: a
                // stored value can be absent). Not a real ActiveSupport
                // method — an internal lowering intrinsic each backend
                // renders natively (`parse_db_time` → `RhDateTime.parse`
                // etc.) — so it's resolved here rather than via the class
                // registry, which would leave it an unresolved `Ty::Var`.
                if id.0.as_str() == "ActiveSupport" && matches!(method.as_str(), "parse_db_time" | "parse_db_clock") {
                    return Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() };
                }
                if id.0.as_str() == "ActiveSupport" && method.as_str() == "parse_db_date" {
                    return Ty::Union { variants: vec![Ty::Date, Ty::Nil].into() };
                }
                // Interval-column reader. Storage is whole seconds of text;
                // the value is the Ruby-family Duration class.
                if id.0.as_str() == "ActiveSupport" && method.as_str() == "parse_db_interval" {
                    return Ty::Union {
                        variants: vec![
                            Ty::Class {
                                id: crate::ident::ClassId(crate::ident::Symbol::from("ActiveSupport::Duration")),
                                args: vec![].into(),
                            },
                            Ty::Nil,
                        ].into(),
                    };
                }
                // Write side of an interval column: a Duration becomes its
                // whole-second count. A string or nil can fail to parse.
                if id.0.as_str() == "ActiveSupport" && method.as_str() == "format_db_interval" {
                    let plain_duration = matches!(
                        call_args.first().and_then(|a| a.ty.as_ref()),
                        Some(Ty::Class { id, .. }) if id.0.as_str() == "ActiveSupport::Duration"
                    );
                    return if plain_duration {
                        Ty::Int
                    } else {
                        Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }
                    };
                }
                // The Date calendar intrinsics `time_calendar` lowers to.
                if id.0.as_str() == "ActiveSupport" {
                    match method.as_str() {
                        "date_current"
                        | "date_from_civil"
                        | "date_days_since"
                        | "date_days_ago"
                        | "date_yesterday"
                        | "date_tomorrow"
                        | "date_weeks_since"
                        | "date_weeks_ago"
                        | "date_months_since"
                        | "date_months_ago"
                        | "date_years_since"
                        | "date_years_ago"
                        | "date_beginning_of_week"
                        | "date_end_of_week"
                        | "date_next_week"
                        | "date_prev_week"
                        | "date_beginning_of_month"
                        | "date_end_of_month"
                        | "date_beginning_of_year"
                        | "date_end_of_year"
                        | "date_beginning_of_quarter"
                        | "date_end_of_quarter"
                        | "date_next_quarter"
                        | "date_prev_quarter"
                        | "date_next_weekday"
                        | "date_prev_weekday"
                        | "date_next_occurring"
                        | "date_prev_occurring"
                        | "date_change"
                        | "date_advance" => return Ty::Date,
                        // Nil for nil, as their argument is.
                        "date_in_utc" | "time_beside_date" | "date_of_time" => {
                            let nilable = |answer: Ty| Ty::Union { variants: vec![answer, Ty::Nil].into() };
                            if method.as_str() == "date_of_time" {
                                return nilable(Ty::Date);
                            }
                            return match call_args.first().and_then(|a| a.ty.as_ref()) {
                                Some(Ty::Union { variants }) if variants.contains(&Ty::Nil) => nilable(Ty::Time),
                                _ => Ty::Time,
                            };
                        }
                        "date_at_midnight"
                        | "date_beginning_of_day"
                        | "date_end_of_day" => return Ty::Time,
                        "date_today?"
                        | "date_yesterday?"
                        | "date_tomorrow?"
                        | "date_past?"
                        | "date_future?" => return Ty::Bool,
                        _ => {}
                    }
                }
                if id.0.as_str() == "ActiveSupport" && method.as_str() == "format_db_date" {
                    return if matches!(call_args.first().and_then(|a| a.ty.as_ref()), Some(Ty::Date)) {
                        Ty::Str
                    } else {
                        Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }
                    };
                }
                // `ActiveSupport.db_now` — the write-side sibling:
                // current UTC time in Rails' exact storage form
                // ("YYYY-MM-DD HH:MM:SS.ffffff"). Same internal-intrinsic
                // treatment; `fill_timestamps` stamps with it.
                if id.0.as_str() == "ActiveSupport" && method.as_str() == "db_now" {
                    return Ty::Str;
                }
                if id.0.as_str() == "ActiveSupport" && method.as_str() == "zone_parse" {
                    return Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() };
                }
                // `ActiveSupport.format_db_time(value)` — the write-side
                // normalize sibling: `Time` → the same storage text
                // `db_now` produces, propagating the argument's
                // optionality (a `Time|Nil` arg — nullable column —
                // yields `Str|Nil`; a plain `Time` yields `Str`, which
                // is what lets strict targets assign the result into a
                // NOT NULL column's non-optional storage field). The
                // synthesized public `<col>=` temporal writer
                // normalizes through it (`schema::synth_temporal_
                // writer`).
                if id.0.as_str() == "ActiveSupport" && matches!(method.as_str(), "json_clock" | "clock_text" | "clock_query_text") {
                    return Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
                }
                if id.0.as_str() == "ActiveSupport" && matches!(method.as_str(), "format_db_time" | "format_db_clock") {
                    return if first_arg_is_plain_time {
                        Ty::Str
                    } else {
                        Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }
                    };
                }
                // Walk the parent chain so inherited methods resolve:
                // `Article.last` looks up `last` on Article → Application
                // Record → ActiveRecord::Base (where the RBS-declared
                // signature lives). Without the walk, lookups on the
                // immediate class miss inherited surface and return
                // `Ty::Var`, which downstream strict-target emit can't
                // reason about (no auto-`.not_nil!` on nilable-class
                // returns, etc.). Loop guard caps depth at 32 to match
                // `normalize_trailing_kwargs` (same shape, same cap).
                // `Model.first(n)` — the class-side spelling of the
                // counted terminal. Only where the class carries the AR
                // catalog's `first`/`last` (a model or a library class
                // registered with the same surface); any other class's
                // `first(x)` is its own method.
                if counted_first_last(method, call_args)
                    && self
                        .classes()
                        .get(id)
                        .is_some_and(|c| c.class_methods.contains_key(method))
                {
                    return Ty::Array {
                        elem: std::sync::Arc::new(Ty::Class { id: id.clone(), args: vec![].into() }),
                    };
                }
                // TLS writers belong to an HTTP instance, unless the app owns a class-side override.
                if !instance_receiver && matches!(method.as_str(), "verify_mode=" | "verify_hostname=" | "cert_store=")
                {
                    let mut owner = Some(id);
                    for _ in 0..32 {
                        let Some(current) = owner else { break };
                        let Some(info) = self.classes().get(current) else { break };
                        if info.class_methods.contains_key(method)
                            || info.class_method_extensions.iter().chain(&info.hook_extensions).any(|m| self.declares_instance_method(m, method))
                        { break; }
                        if current.0.as_str() == "Net::HTTP" { return unknown(); }
                        owner = info.parent.as_ref();
                    }
                }
                // A model's class-side relation builder that no class in
                // the chain defines (`Widget.includes(:gadget)`,
                // `Widget.order(:id)`). The analyzer's registry seeds the
                // catalog's builders onto every model; the registry the
                // lowered bodies are typed against carries only what the
                // runtime's `ActiveRecord::Base` declares (`where`, `all`),
                // so a chain that started with any other builder lost its
                // model and `find` answered `untyped`. Same answer as the
                // analyzer, from the same catalog. Ahead of the walk, whose
                // instance-method fallback would otherwise answer with a
                // reader of the same name (`belongs_to :order`); a
                // class-side definition anywhere in the chain still wins,
                // and so does the reader for a zero-argument call (the
                // rule above).
                if !instance_receiver
                    && self.is_model_class(Some(&Ty::Class { id: id.clone(), args: vec![].into() }))
                    && !self.class_side_defines(id, method)
                    && !(call_args.is_empty() && self.defines_instance_method(id, method))
                    && let Some(entry) = crate::catalog::lookup(method.as_str(), crate::catalog::ReceiverContext::Class)
                    && let Some(kind) = entry.return_kind
                {
                    return crate::analyze::instantiate_return_kind(kind, id);
                }
                // Not the class's own `def self.slice` for a record's `slice`: the lowered bodies' registry has none on the instance.
                if instance_receiver
                    && self.is_model_class(Some(&Ty::Class { id: id.clone(), args: vec![].into() }))
                    && self.class_side_defines(id, method)
                    && !self.defines_instance_method(id, method)
                    && crate::catalog::lookup(method.as_str(), crate::catalog::ReceiverContext::Class).is_none()
                    && let Some(entry) = crate::catalog::lookup(method.as_str(), crate::catalog::ReceiverContext::Instance)
                    && let Some(kind) = entry.return_kind
                {
                    return crate::analyze::instantiate_return_kind(kind, id);
                }
                // Class-side defs stay a fallback: a value typed as an instance may still be a class object (`@klass = Post`).
                let instance_side = bounded_self.is_some() || instance_receiver && self.defines_instance_method(id, method);
                // A Kernel-named singleton in an ancestor precedes the instance
                // fallback too; a class object cannot call the child's instance method.
                let kernel_class_side = !instance_receiver
                    && matches!(method.as_str(), "require" | "require_relative" | "load" | "autoload"
                        | "puts" | "print" | "warn" | "format" | "sprintf" | "`")
                    && self.class_side_defines(id, method);
                let mut current_id: Option<&ClassId> = Some(id);
                let mut depth = 0usize;
                // Set when the chain reaches a *named* superclass we don't
                // model (a gem/external class like `SVG::Graph::TimeSeries`).
                // Only meaningful once we've resolved the class itself
                // (`steps > 0`): a modeled class inheriting from an unmodeled
                // gem parent has a genuinely-unknown inherited surface, so an
                // unresolved method is a gradual escape (`Untyped`), not an
                // error. A wholly-unregistered receiver keeps erroring.
                // Jbuilder: `json.title "x"` writes a key and answers the
                // value; `json.author do … end` builds a nested object;
                // `json.array!` the array; the builder mutations
                // (`extract!`, `partial!`, `cache!`, `merge!`, `call`) nil.
                // The compiler interprets every one of these in
                // `lower::jbuilder_to_library`; the analyzer's answer is
                // the value Jbuilder itself returns.
                if id.0.as_str() == "BigDecimal" {
                    return bigdecimal_method(method, call_args).unwrap_or_else(unknown);
                }
                // Ruby answers a Float for Rational arithmetic with a Float operand.
                if instance_receiver
                    && id.0.as_str() == "Rational"
                    && matches!(method.as_str(), "+" | "-" | "*" | "/" | "%" | "**")
                    && call_args.first().is_some_and(|a| matches!(a.ty, Some(Ty::Float)))
                    && !self.classes().get(id).is_some_and(|c| c.source_instance_methods.contains(method))
                {
                    // Not Float for `**`: a negative base to a fractional power answers a Complex.
                    return if method.as_str() == "**" { Ty::Untyped } else { Ty::Float };
                }
                if instance_receiver
                    && id.0.as_str() == "Rational"
                    && matches!(method.as_str(), "+" | "-" | "*" | "/" | "%")
                    && call_args.first().is_some_and(|a| matches!(&a.ty, Some(Ty::Union { variants })
                        if variants.iter().any(|v| matches!(v, Ty::Float)) && variants.iter().all(|v| matches!(v, Ty::Int | Ty::Float))))
                    && !self.classes().get(id).is_some_and(|c| c.source_instance_methods.contains(method))
                {
                    return Ty::Union { variants: vec![Ty::Class { id: id.clone(), args: vec![].into() }, Ty::Float].into() };
                }
                if instance_receiver
                    && id.0.as_str() == "Rational"
                    && matches!(method.as_str(), "round" | "floor" | "ceil" | "truncate")
                    && !self.classes().get(id).is_some_and(|c| c.source_instance_methods.contains(method))
                {
                    return digits_rounding(call_args, Ty::Class { id: id.clone(), args: vec![].into() });
                }
                // OpenStruct answers any name it does not define through
                // `method_missing`: a member read (nil when unset) or write.
                // An instance's member may be named like a class method (`OpenStruct.new(new: "x").new`).
                if id.0.as_str() == "OpenStruct"
                    && !self.classes().get(id).is_some_and(|c| {
                        c.instance_methods.contains_key(method)
                            || (!instance_receiver && c.class_methods.contains_key(method))
                    })
                {
                    return Ty::Untyped;
                }
                if id.0.as_str() == crate::analyze::indifferent::CLASS {
                    // Not `instance_receiver`: the bare `HashWithIndifferentAccess` alias is not marked a resolved class reference.
                    let answer = if let Some(value) = args.first().cloned() {
                        crate::analyze::indifferent::method_ty(&value, method.as_str(), call_args, block_ret, block_ret.is_some(), |m| {
                            hash_method(&Symbol::from(m), &Ty::Str, &value, block_ret, call_args)
                        })
                    } else {
                        match (method.as_str(), call_args) {
                            ("new", []) => Some(crate::analyze::indifferent::of(Ty::Untyped)),
                            ("new", [hash]) if block_ret.is_none() && crate::analyze::indifferent::constructor_args(call_args) => hash.ty.as_ref().and_then(crate::analyze::indifferent::from),
                            _ => None,
                        }
                    };
                    return answer.unwrap_or_else(unknown);
                }
                // Not the catalog's `untyped`: a Symbol read of a filtered indifferent Hash is lowered to its String key by this type.
                if instance_receiver && id.0.as_str() == "ActiveSupport::ParameterFilter" && method.as_str() == "filter"
                    && !self.classes().get(id).is_some_and(|c| c.source_instance_methods.contains(method))
                    && let [given] = call_args
                    && given.ty.as_ref().and_then(crate::analyze::indifferent::value_of).is_some()
                {
                    return crate::analyze::indifferent::of(Ty::Untyped);
                }
                // Not Rails' numeric or TZInfo lookups: only a zone NAME reaches the runtime port's `lookup`.
                if id.0.as_str() == "ActiveSupport::TimeZone" && method.as_str() == "[]" {
                    return match call_args {
                        [name] if matches!(name.ty.as_ref(), Some(Ty::Str | Ty::Var { .. }))
                            || matches!(name.ty.as_ref(), Some(Ty::Union { variants }) if variants.iter().all(|t| matches!(t, Ty::Str | Ty::Nil))) =>
                        {
                            Ty::Union { variants: vec![Ty::Class { id: id.clone(), args: vec![].into() }, Ty::Nil].into() }
                        }
                        _ => unknown(),
                    };
                }
                if instance_receiver
                    && id.0.as_str() == "ActiveStorage::VariantTransformations"
                    && matches!(method.as_str(), "[]" | "fetch")
                    && block_ret.is_none()
                    && call_args.len() == 1
                    && let Some(crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value: key } }) =
                        call_args.first().map(|a| &*a.node)
                {
                    let narrowed = match key.as_str() {
                        "resize_to_limit" | "resize_to_fit" | "resize_to_fill" => {
                            Some(Ty::Array { elem: std::sync::Arc::new(Ty::Int) })
                        }
                        "format" => Some(Ty::Sym),
                        "saver" => Some(Ty::Class {
                            id: ClassId(Symbol::from("ActiveStorage::SaverOptions")),
                            args: vec![].into(),
                        }),
                        _ => None,
                    };
                    if let Some(ty) = narrowed {
                        return if method.as_str() == "[]" { union_of(ty, Ty::Nil) } else { ty };
                    }
                }
                if instance_receiver
                    && id.0.as_str() == "ActiveStorage::SaverOptions"
                    && matches!(method.as_str(), "[]" | "fetch")
                    && block_ret.is_none()
                    && call_args.len() == 1
                    && let Some(crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value: key } }) =
                        call_args.first().map(|a| &*a.node)
                {
                    let narrowed = match key.as_str() {
                        "strip" => Some(Ty::Bool),
                        "quality" => Some(Ty::Int),
                        _ => None,
                    };
                    if let Some(ty) = narrowed {
                        return if method.as_str() == "[]" { union_of(ty, Ty::Nil) } else { ty };
                    }
                }
                if id.0.as_str() == "Jbuilder" {
                    // The class makes a builder, or the JSON of one, where a builder's own `new` or `encode` is a key.
                    if !instance_receiver && matches!(method.as_str(), "new" | "encode") {
                        return if method.as_str() == "new" { Ty::Class { id: id.clone(), args: vec![].into() } } else { Ty::Str };
                    }
                    return match method.as_str() {
                        "array!" => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
                        "target!" => Ty::Str,
                        "attributes!" => Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) },
                        "cache!" | "cache_if!" | "cache_root!" => block_ret.cloned().unwrap_or(Ty::Nil),
                        "extract!" | "partial!" | "merge!" | "ignore_nil!" | "key_format!"
                        | "deep_format_keys!" | "nil!" | "null!" | "call" | "child!" => Ty::Nil,
                        // `json.set! :key, value` / `json.key value [, partial:, as:]`
                        // — the value written. An argument the typer could
                        // not resolve is reported at the argument; the
                        // write's own value is then simply unknown.
                        "set!" => jbuilder_value(call_args.get(1)),
                        _ if block_ret.is_some() => {
                            Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) }
                        }
                        _ => jbuilder_value(call_args.first()),
                    };
                }
                // `form.object` is the record the form was built for —
                // `block_ctx_for` parameterizes the builder from
                // `form_with model: product` (`FormBuilder[Product]`), and
                // the type argument is the answer. Before the registry
                // walk, whose entry is the gradual answer for a builder
                // without one (`form_with url:`).
                if id.0.as_str() == "ActionView::Helpers::FormBuilder"
                    && method.as_str() == "object"
                {
                    if let [model] = args.as_slice() {
                        return model.clone();
                    }
                }
                let mut steps = 0usize;
                let mut unknown_named_ancestor = false;
                // An instance method with a finder-shaped name cannot
                // answer a model-class send. Continue the class-side
                // ancestry walk before trying the framework finder or
                // the application's class-side method_missing.
                let class_dynamic_finder = !instance_receiver
                    && ClassInfo::active_record_class(self.classes(), id)
                    && (matches!(method.as_str(), "find_by" | "find_by!")
                        || method.as_str().strip_suffix('!').unwrap_or(method.as_str()).strip_prefix("find_by_")
                            .is_some_and(|attr| ClassInfo::schema_column_owner(self.classes(), id, &Symbol::from(attr)).is_some()));
                // The first `method_missing` on the ancestor walk (the
                // class's own, then its mixins', then its parents').
                // Ruby consults it only once the WHOLE chain has failed
                // to find the method, so it is held here and applied
                // after the walk, never in place of a real method.
                let mut method_missing_ty: Option<Ty> = None;
                // Whether the walk has been through a class the RBI did not
                // declare: an app class inheriting a gem class gets what the
                // gem's macros generate on top of the declared surface.
                let mut via_undeclared = false;
                while let Some(cid) = current_id {
                    depth += 1;
                    if depth > 32 {
                        break;
                    }
                    let Some(cls) = self.classes().get(cid) else {
                        if steps > 0 {
                            unknown_named_ancestor = true;
                        }
                        break;
                    };
                    steps += 1;
                    if cls.open || (cls.gem_boundary && via_undeclared) {
                        unknown_named_ancestor = true;
                    }
                    if !cls.gem_boundary {
                        via_undeclared = true;
                    }
                    // A signature found ANYWHERE on this walk may name
                    // the receiving class as `instance` /
                    // `T.attached_class` — a fact the declaring class
                    // cannot spell, because it is about its callers.
                    // Substituted here, against the class the walk
                    // STARTED from rather than the one the signature
                    // was found on: an inherited factory answers with
                    // an instance of the subclass that called it. Done
                    // before `unwrap_fn_ret` so a signature's params
                    // are substituted too, and the arity and
                    // kwargs-flip checks see a concrete type.
                    // Not the ancestor's own class either: an inherited scope or finder answers the receiver's (`User.active` is a `Relation[User]`).
                    let subst = |ty: &Ty| {
                        let ty = ty.subst_receiver(&cid, bounded_self.unwrap_or(receiver));
                        let receiver_is_model = self.classes().get(id).is_some_and(|c| c.table.is_some())
                            || (method.as_str() == "new" && ClassInfo::active_record_class(self.classes(), id)
                                && !self.source_class_side(id, method) && !matches!(ty, Ty::Fn { .. }));
                        if cid != id && cls.table.is_some() && receiver_is_model { ty.rebind_class(cid, id) } else { ty }
                    };
                    // The class object and its instances share this one type, so a
                    // name both sides define is ambiguous. The catalog gives every model
                    // the relation builders (`order`, `group`, `limit`, `page`, …)
                    // class-side; an instance may own the same name as a reader
                    // (`belongs_to :order`, `delegated_type` singular `page`, …).
                    // A relation builder called with no arguments is not a useful
                    // query shape here (`Refund.order` is an error; bare
                    // `leaf.page` is the delegated_type reader, not
                    // `Relation[Leaf]`), so the zero-argument call is the
                    // instance reader. Callers that want the builder pass an
                    // argument (`Model.page(2)`, `Model.order(:name)`).
                    if call_args.is_empty()
                        && matches!(
                            method.as_str(),
                            "order"
                                | "group"
                                | "limit"
                                | "offset"
                                | "having"
                                | "joins"
                                | "includes"
                                | "select"
                                | "distinct"
                                | "page"
                                | "per"
                                | "paginate"
                                | "padding"
                                | "without_count"
                        )
                    {
                        if let (Some(cm), Some(im)) =
                            (cls.class_methods.get(method), cls.instance_methods.get(method))
                        {
                            if matches!(unwrap_fn_ret(cm), Ty::Relation { .. }) {
                                return unwrap_fn_ret(&subst(im));
                            }
                        }
                    }
                    if !instance_side && let Some(ty) = cls.class_methods.get(method) {
                        // Same projection the relation arm uses. A source
                        // `def self.pluck` / `pick` declines only this
                        // class send; `Model.all.pluck` is still the
                        // relation method.
                        let source_here = cls.source_class_methods.contains(method);
                        let source_ancestor = self.source_ancestor(id, method);
                        if cid == id
                            && !source_here
                            && source_ancestor.is_none()
                            && let Some(projected) = self.column_projection(id, method, call_args)
                        {
                            return projected;
                        }
                        // The catalog seed lives on every model, so the
                        // walk stops here even when the source method is
                        // an ancestor's. That ancestor's harvested return
                        // is the call.
                        if cid == id
                            && !source_here
                            && let Some(ref defined) = source_ancestor
                            && let Some(ancestor_ty) = self
                                .classes()
                                .get(defined)
                                .and_then(|ancestor| ancestor.class_methods.get(method))
                            && !gradual_array(ancestor_ty)
                        {
                            return unwrap_fn_ret(&subst(ancestor_ty));
                        }
                        // Not Time: `TimeWithOffset.at` builds the subclass, which a seed of Time contradicts on Spinel.
                        if cid.0.as_str() == "Time" && cid != id && matches!(ty, Ty::Time) && time_subclass_constructor(method) {
                            return Ty::Class { id: id.clone(), args: args.clone() };
                        }
                        if cid == id
                            && !instance_receiver
                            && !source_here
                            && source_ancestor.is_none()
                            && cid.0.as_str() == "Tempfile"
                            && matches!(method.as_str(), "create" | "open")
                            && let Some(ret) = block_ret
                            && !matches!(ret, Ty::Var { .. })
                        {
                            return ret.clone();
                        }
                        // `Dir.mktmpdir { |dir| ... }` and `Dir.chdir(path) { ... }` return the
                        // block's value rather than the blockless `String`/`Integer` seed.
                        if block_ret.is_some()
                            && cid.0.as_str() == "Dir"
                            && matches!(method.as_str(), "mktmpdir" | "chdir")
                        {
                            return block_ret
                                .filter(|t| !matches!(t, Ty::Var { .. }))
                                .cloned()
                                .unwrap_or(Ty::Untyped);
                        }
                        return unwrap_fn_ret(&subst(ty));
                    }
                    if !kernel_class_side && !class_dynamic_finder && let Some(ty) = cls.instance_methods.get(method) {
                        if !controller_writer || instance_receiver {
                            if cid == id
                                && instance_receiver
                                && !cls.source_instance_methods.contains(method)
                                && cid.0.as_str() == "Tempfile"
                                && method.as_str() == "read"
                                && !call_args.is_empty()
                                && !matches!(call_args[0].ty, Some(Ty::Nil))
                            {
                                return Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
                            }
                            // `Data#to_h { |k, v| [k2, v2] }` returns a Hash keyed
                            // by the block's pair, not the no-block Symbol-keyed Hash.
                            if method.as_str() == "to_h"
                                && let Some(ret) = block_ret
                                && cls.parent.as_ref().is_some_and(|p| p.0.as_str() == "Data")
                                && matches!(ty, Ty::Hash { key, .. } if **key == Ty::Sym)
                            {
                                return match to_h_pair_types(ret) {
                                    Some((k, v)) => Ty::Hash {
                                        key: std::sync::Arc::new(k),
                                        value: std::sync::Arc::new(v),
                                    },
                                    None => Ty::Hash {
                                        key: std::sync::Arc::new(Ty::Untyped),
                                        value: std::sync::Arc::new(Ty::Untyped),
                                    },
                                };
                            }
                            return unwrap_fn_ret(&subst(ty));
                        }

                    }
                    // Mixed-in modules (`include IntervalHelper`)
                    // contribute their instance methods to this class.
                    // Checked after the class's own methods, before the
                    // parent — Ruby's ancestor order puts an included
                    // module between the class and its superclass.
                    for module_id in cls.includes.iter().filter(|_| !kernel_class_side && !class_dynamic_finder) {
                        if controller_writer && !instance_receiver {
                            continue;
                        }

                        if let Some(ty) = self.lookup_in_module(module_id, method) {
                            return subst(&ty);
                        }
                    }
                    // Class-object sends only consult class-side
                    // `method_missing`. Instance / included handlers answer
                    // instance sends; applying them here would type an
                    // undefined class-side call from an RBS instance sig.
                    if method_missing_ty.is_none() {
                        let missing = Symbol::from("method_missing");
                        method_missing_ty = if instance_receiver {
                            // An instance send that no method answers goes to the instance-side `method_missing` (hashie's
                            // Mash, which OmniAuth's AuthHash answers `provider` with).
                            // The latest include first, as Ruby looks it up; `self` the receiving class.
                            // Not a module's singleton `method_missing`, which answers calls on the module, not on its includers.
                            cls.instance_methods.get(&missing).cloned().or_else(|| {
                                cls.includes.iter().rev().find_map(|m| self.instance_method_in_module(m, &missing))
                            }).map(|ty| subst(&ty))
                        } else {
                            cls.class_methods.get(&missing).cloned()
                        };
                    }
                    current_id = cls.parent.as_ref();
                }
                // Not unanswered where `self`'s class lacks the method but its subclasses define it: self is an
                // instance of one of them where the call runs (parslet's `Parser#try` calls `root`, which each parser
                // defines), and a plain instance raises there. Only for self: a value typed as the class is an
                // instance of it (`URI::Generic` has no `request_uri`).
                // Not over a `method_missing` the class has: a plain instance's call answers that.
                if instance_receiver && IMPLICIT_SELF.with(|f| f.get()) && method_missing_ty.is_none() && !kernel_class_side && !class_dynamic_finder && !unknown_named_ancestor {
                    let below = self.descendant_instance_answers(id, method);
                    if !below.is_empty() {
                        return below.into_iter().fold(Ty::Bottom, crate::analyze::body::union_of);
                    }
                }
                // Rails synthesizes the same per-column finders on the model
                // class as on its relations. Keep source definitions above
                // authoritative; an instance does not get this class-side API.
                if !instance_receiver && ClassInfo::active_record_class(self.classes(), id)
                    && call_args.len() == 1 && block_ret.is_none()
                    && !matches!(&*call_args[0].node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. })
                    && let Some(ty) = self.dynamic_finder_ty(id, method)
                    && !self.source_class_side(id, method)
                    && !self.source_class_side(id, &Symbol::from("method_missing"))
                {
                    return ty;
                }
                if method.as_str() == "new" && args.is_empty()
                    && let Some(applied) = self.generic_instance_type(id, call_args)
                {
                    return applied;
                }
                // Every class in Ruby responds to `.new`, returning an
                // instance of itself. Serve this universally — covers
                // unregistered classes (user-defined helpers) without
                // requiring the class to
                // appear in the catalog. Explicit catalog registrations
                // still win because they're checked above.
                //
                // Built-in containers map to their parameterized IR
                // type so subsequent `[]` / `[]=` / `each` etc. dispatch
                // through hash_method / array_method instead of falling
                // back to the (no-op) class-method table. Element types
                // start as Var; usage narrows them via flow-typing.
                // A module has no `new`: `Module#new` is Class's alone. Only one the source defines nothing on: an app's module
                // can answer the call itself (a `self.public_send` its literal-name dispatch reaches).
                if method.as_str() == "new"
                    && self.classes().get(id).is_some_and(|c| c.is_module && c.source_class_methods.is_empty() && c.source_instance_methods.is_empty())
                {
                    return unknown();
                }
                // `Rack::QueryParser` is registered for its error hierarchy only;
                // block universal `.new` so even aliased `k = Rack::QueryParser; k.new(...)`
                // stays refused alongside `diagnostics::query_parser_uses`.
                if method.as_str() == "new" && id.0.as_str() == "Rack::QueryParser" {
                    return unknown();
                }
                if method.as_str() == "new" {
                    match id.0.as_str() {
                        "Hash" => {
                            return Ty::Hash {
                                key: std::sync::Arc::new(unknown()),
                                value: std::sync::Arc::new(unknown()),
                            };
                        }
                        "Array" => {
                            return Ty::Array { elem: std::sync::Arc::new(unknown()) };
                        }
                        // `String.new(x)` is the third builtin
                        // constructor, and the same argument applies:
                        // the value is a Str, so `String.new(body)
                        // .force_encoding("UTF-8")` must dispatch
                        // through `str_method` rather than looking for
                        // `force_encoding` in a class table that has
                        // none. campfire's `Webhook#extract_text_from`
                        // is the shape.
                        "String" => return Ty::Str,
                        "Time" => return Ty::Time,
                        _ => {}
                    }
                    return Ty::Class { id: id.clone(), args: args.clone() };
                }
                // The built-in containers' own `[]` builds one from its
                // arguments: `Array[String]` and `Hash[pairs]`. Keys and
                // values stay Untyped — a fresh `unknown()` Var unions
                // with Nil on `Hash#[]` and folds `present?` to false
                // (campfire Opengraph::Metadata#valid_image_content_type).
                if method.as_str() == "[]" {
                    match id.0.as_str() {
                        "Hash" => {
                            return Ty::Hash {
                                key: std::sync::Arc::new(Ty::Untyped),
                                value: std::sync::Arc::new(Ty::Untyped),
                            };
                        }
                        "Array" => return Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
                        _ => {}
                    }
                }
                if method.as_str() == "try_convert" && id.0.as_str() == "Array" {
                    return Ty::Union {
                        variants: vec![
                            Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
                            Ty::Nil,
                        ]
                        .into(),
                    };
                }
                // Module/Class introspection built-ins — fall through
                // when no user-defined method shadows them. `name` on
                // a class returns the class's name as String;
                // `superclass`, `ancestors` are class-introspection
                // returning a Class / Array<Class> respectively.
                //
                // `clone` and `dup` are universally available on every
                // Ruby Object and return an instance of the same
                // class — `Article.new.clone` is still an `Article`.
                // Without this arm the lookup falls through to Var,
                // which masks downstream coercion (e.g. rust's
                // setter-arg Borrow path keys on `recv: Ty::Class`
                // to wrap String→&str at `instance.clone().set_body
                // (row.body())` sites).
                match method.as_str() {
                    // Not Module#name when the instance's class defines its own `name`: before the
                    // first harvest registers that method, the send waits for it like any other.
                    "name" if instance_receiver && self.declares_instance_method(id, method) => return unknown(),
                    "name" => return Ty::Str,
                    "clone" | "dup" => return Ty::Class { id: id.clone(), args: args.clone() },
                    "superclass" => return Ty::Class {
                        id: ClassId(Symbol::from("Class")),
                        args: vec![].into(),
                    },
                    "ancestors" => return Ty::Array {
                        elem: std::sync::Arc::new(Ty::Class {
                            id: ClassId(Symbol::from("Class")),
                            args: vec![].into(),
                        }),
                    },
                    _ => {}
                }
                // Time stdlib subset — `Time.now.utc.iso8601` is the
                // canonical timestamp chain in `fill_timestamps`. We
                // only track the methods this corpus actually calls;
                // grow as new uses surface.
                if id.0.as_str() == "Time" && method.as_str() == "use_zone" {
                    // Not the block's unresolved Var: that would report `use_zone` itself as the failure.
                    return block_ret.filter(|t| !matches!(t, Ty::Var { .. })).cloned().unwrap_or(Ty::Untyped);
                }
                if id.0.as_str() != "Time" && self.time_subclass(id) {
                    // Not Time: these answer the receiver's own class, as CRuby's do for a subclass.
                    let keeps_class = if instance_receiver {
                        matches!(method.as_str(), "utc" | "gmtime" | "localtime" | "getlocal" | "getutc" | "getgm" | "to_time")
                    } else {
                        time_subclass_constructor(method)
                    };
                    if keeps_class {
                        return Ty::Class { id: id.clone(), args: args.clone() };
                    }
                }
                if id.0.as_str() == "Time" || (instance_receiver && self.time_subclass(id)) {
                    let ty = if instance_receiver && matches!(method.as_str(), "now" | "at") {
                        Some(Ty::Time)
                    } else if instance_receiver && id.0.as_str() == "Time" && matches!(method.as_str(), "today" | "yesterday" | "tomorrow") {
                        // `Time.zone`'s, which is typed `Time` flat: a Date there, where a time's own `tomorrow` is a time.
                        Some(Ty::Date)
                    } else if instance_receiver && method.as_str() == "to_r" {
                        // `Time.zone` and RBS-declared `Time` values map to `Ty::Class { id: "Time" }` flat,
                        // and `Time.zone` has no `#to_r` in Rails/runtime; admit zero-arg `#to_r` only on true
                        // `Time` subclasses here (after the ancestor walk lets subclass overrides win).
                        (id.0.as_str() != "Time" && call_args.is_empty())
                            .then(|| time_method(method))
                            .flatten()
                    } else if instance_receiver {
                        time_method(method)
                    } else {
                        time_class_method(method)
                    };
                    if let Some(ty) = ty {
                        return ty;
                    }
                }
                // `Rails.env` returns an `ActiveSupport::StringInquirer`
                // — a String subclass whose `method_missing` answers any
                // `<word>?` (`development?`/`production?`/`staging?`) as
                // Bool. Model it exactly: a trailing-`?` method is a Bool
                // inquiry; everything else dispatches as a String
                // (`==`/interpolation/`upcase`/`to_sym` all work).
                if id.0.as_str() == "ActiveSupport::StringInquirer" {
                    // Not an inquirer instance: `lower::inquiry` reads `new(x)` as `x`, the String it compares.
                    if method.as_str() == "new" && call_args.len() == 1 {
                        return Ty::Str;
                    }
                    if method.as_str().ends_with('?') {
                        return Ty::Bool;
                    }
                    return str_method(method);
                }
                // `tag.div(…)` / `tag.section { … }` — the TagBuilder
                // builds an element from the METHOD NAME, so every
                // method is a rendered String. (`tag.attributes(h)` is
                // one too.)
                if id.0.as_str() == "ActionView::Helpers::TagHelper::TagBuilder" {
                    return Ty::Str;
                }
                if id.0.as_str() == "Turbo::Streams::TagBuilder"
                    && matches!(
                        method.as_str(),
                        "remove" | "remove_all"
                            | "replace" | "replace_all"
                            | "before" | "before_all"
                            | "after" | "after_all"
                            | "update" | "update_all"
                            | "append" | "append_all"
                            | "prepend" | "prepend_all"
                            | "action" | "action_all"
                            | "refresh"
                    )
                {
                    return Ty::Str;
                }

                // Base64 stdlib — `Base64.strict_encode64(JSON.generate(x))`
                // appears in turbo_stream_from. All Base64 module-level
                // encoders/decoders return String.
                if id.0.as_str() == "Base64" {
                    match method.as_str() {
                        "encode64" | "decode64"
                        | "strict_encode64" | "strict_decode64"
                        | "urlsafe_encode64" | "urlsafe_decode64"
                        // The `padding: false` form GlobalID#to_param uses.
                        | "urlsafe_encode64_nopad" => return Ty::Str,
                        _ => {}
                    }
                }
                // `Process.pid` — Ruby's `Logger::Formatter` and
                // Campfire's web-push pool (`forget_after_fork`). An
                // Integer on every target that has a process at all.
                if id.0.as_str() == "Process" && method.as_str() == "pid" {
                    return Ty::Int;
                }
                // `Process.kill(signal, pid)` — TimeLimitedVideoPreviewer
                // kills a stuck ffmpeg. Answers the signal as Integer.
                if id.0.as_str() == "Process" && method.as_str() == "kill" {
                    return Ty::Int;
                }
                // `Process.clock_gettime(clock, unit = :float_second)`:
                // the `:float_*` units answer Float; every other unit
                // (`:millisecond`, `:microsecond`, `:nanosecond`, …)
                // answers Integer. No unit means Float.
                if id.0.as_str() == "Process" && method.as_str() == "clock_gettime" {
                    return match call_args.get(1).map(|a| &*a.node) {
                        None => Ty::Float,
                        Some(ExprNode::Lit { value: crate::expr::Literal::Sym { value } }) => {
                            if value.as_str().starts_with("float_") { Ty::Float } else { Ty::Int }
                        }
                        Some(_) => Ty::Untyped,
                    };
                }
                // `Timeout.timeout(sec) { ... }` — block result, or raises
                // Timeout::Error. Campfire unfurl + video previewer. The
                // block's own type when it is informative, as with
                // `transaction { … }`: campfire's `unfurl` answers
                // `Opengraph::Metadata?` through it, and `render json:`
                // picks the record's writer from that type.
                if id.0.as_str() == "Timeout" && method.as_str() == "timeout" {
                    return match block_ret {
                        Some(ret) if !matches!(ret, Ty::Var { .. }) => ret.clone(),
                        _ => Ty::Untyped,
                    };
                }
                // `r, w, pid = PTY.spawn(env, *cmd)`: the pty's reader
                // and writer and the child's pid. With a block — brace,
                // `do`, or forwarded `&callback` — CRuby yields those
                // and answers nil. `block_ret.is_some()` is presence
                // (forwarded procs carry `Untyped`); not only a typed
                // lambda body.
                // Not an instance's `read`: its options were given to `new`.
                if id.0.as_str() == "CSV" && !instance_receiver && matches!(method.as_str(), "parse" | "read" | "readlines" | "foreach") {
                    if block_ret.is_some() && matches!(method.as_str(), "parse" | "foreach") {
                        return Ty::Nil;
                    }
                    return match csv_row(call_args) {
                        _ if method.as_str() == "foreach" => Ty::Untyped,
                        Some(Ty::Class { .. }) => csv_class("CSV::Table"),
                        Some(row) => Ty::Array { elem: row.into() },
                        None => Ty::Untyped,
                    };
                }
                if id.0.as_str() == "PTY" && method.as_str() == "spawn" {
                    if block_ret.is_some() {
                        return Ty::Nil;
                    }
                    let file = || Ty::Class { id: ClassId(Symbol::from("File")), args: vec![].into() };
                    return Ty::Tuple { elems: vec![file(), file(), Ty::Int].into() };
                }
                // `IO.popen` / `IO.copy_stream` — capture path; popen is
                // polymorphic (block vs handle), copy_stream answers bytes.
                if id.0.as_str() == "IO" {
                    match method.as_str() {
                        "popen" => return Ty::Untyped,
                        "copy_stream" => return Ty::Int,
                        _ => {}
                    }
                }
                // JSON stdlib — `JSON.generate` and `JSON.dump` return
                // String; `JSON.parse` / `JSON.load` return parsed
                // structure (untyped — the body is genuinely
                // polymorphic). `pretty_generate` is also String.
                if id.0.as_str() == "JSON" {
                    match method.as_str() {
                        "generate" | "dump" | "pretty_generate" | "fast_generate" => {
                            return Ty::Str
                        }
                        "parse" | "load" => return Ty::Untyped,
                        _ => {}
                    }
                }
                // Regexp instance methods — `pattern.match?(s)`,
                // `pattern.match(s)`, `pattern =~ s` are the common
                // matchers. `match?` returns Bool; `match` returns
                // MatchData (or nil). `source` returns the pattern
                // String.
                if id.0.as_str() == "Regexp" {
                    match method.as_str() {
                        "match?" | "===" => return Ty::Bool,
                        "source" | "to_s" | "inspect" => return Ty::Str,
                        "options" | "casefold?" => return Ty::Int,
                        "escape" | "quote" => return Ty::Str,
                        _ => {}
                    }
                }
                // The receiver is a modeled class that inherits from an
                // unmodeled gem/external superclass — the method is most
                // likely inherited from that gem, so treat it as a gradual
                // escape rather than an "unknown method" error. Reached only
                // after the precise builtins above have had their say.
                // A key the gem documents for its `method_missing` class answers what it holds (OmniAuth's `auth.info`),
                // ahead of the gradual answers below.
                if instance_receiver && method_missing_ty.is_some() {
                    let mut walk = Some(id.clone());
                    for _ in 0..32 {
                        let Some(c) = walk.take() else { break };
                        let Some(info) = self.classes().get(&c) else { break };
                        if let Some(ty) = info.missing_readers.get(method) {
                            return ty.clone();
                        }
                        walk = info.parent.clone();
                    }
                }
                if unknown_named_ancestor {
                    return Ty::Untyped;
                }
                // The chain never defined the method but a class on it
                // defines `method_missing`: the message is answered at
                // runtime, by code the analyzer cannot follow name by
                // name (core's `CustomerAccountUrlHelpers` turns
                // `customer_account_*_url` into a `UrlHelpers` send). The
                // answer is what `method_missing` is declared to return,
                // gradual when it says nothing more.
                if let Some(mm) = method_missing_ty {
                    let answer = match unwrap_fn_ret(&mm) {
                        Ty::Var { .. } => Ty::Untyped,
                        t => t,
                    };
                    // For self, a subclass's own method answers as well: self is an instance of one where the call runs,
                    // and only a plain instance's call reaches the `method_missing`.
                    if instance_receiver
                        && !matches!(answer, Ty::Untyped)
                        && IMPLICIT_SELF.with(|f| f.get())
                        && !kernel_class_side
                        && !class_dynamic_finder
                    {
                        // (a subclass's answer not known makes the call's not known either)
                        match self.descendant_instance_answers_known(id, method) {
                            None => return Ty::Untyped,
                            Some(below) if !below.is_empty() => {
                                return below.into_iter().fold(answer, crate::analyze::body::union_of);
                            }
                            Some(_) => {}
                        }
                    }
                    return answer;
                }
                unknown()
            }
            Some(Ty::Array { .. }) if method.as_str() == "*" && matches!(args, [sep] if sep.ty == Some(Ty::Str)) => Ty::Str,
            Some(Ty::Array { elem }) => {
                let elem: &Ty = elem;
                if is_model_relation_elem(elem)
                    && (array_find(method, args, block_ret) && !matches!(elem, Ty::Class { id, .. } if self.one_composite_key(id, args)) || creates_rows(method, args))
                {
                    return Ty::Array { elem: std::sync::Arc::new(elem.clone()) };
                }
                // A relation delegates scope/builder calls to its element
                // model, so `user.comments.active` and `Story.where(..).hottest`
                // chain: any class method that returns a relation
                // (`Array[Self]`) — named scopes plus the query builders —
                // resolves on the relation and re-returns the relation.
                if let Ty::Class { id, .. } = elem {
                    if let Some(t) = self.column_projection(id, method, args) {
                        return t;
                    }
                    // Not only the element model's own scopes: one inherited from an abstract base answers on an association of the subclass too.
                    if let Some(anc) = self.ancestor_defining_class_method(id, method) {
                        let base = Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: anc.clone(), args: vec![].into() }) };
                        return self.dispatch(Some(&base), method, block_ret, args).rebind_class(&anc, id);
                    }
                    if let Some(cls) = self.classes().get(id) {
                        match cls.class_methods.get(method) {
                            Some(scope_ret @ Ty::Array { .. }) => {
                                return scope_ret.clone();
                            }
                            // A scope/class method whose registered
                            // return carries the Relation
                            // representation still delegates on an
                            // Array-representation receiver — chain
                            // methods preserve the RECEIVER's
                            // representation (settled staging
                            // decision), so re-wrap as Array over the
                            // relation's element. Without this arm, a
                            // chain that starts on an unflipped scope
                            // (`Account.with_username(u)` — ternary
                            // body, conservative Array seed) and hops
                            // through a flipped one (`.with_domain(d)`)
                            // fell to Var and poisoned the method's
                            // harvested return to Untyped.
                            Some(Ty::Relation { of }) => {
                                return Ty::Array {
                                    elem: std::sync::Arc::new(Ty::Class {
                                        id: of.clone(),
                                        args: vec![].into(),
                                    }),
                                };
                            }
                            // A TERMINAL scope — one whose body ends in
                            // `first`/`last`/`count`/… rather than a
                            // builder. It materializes, so it does NOT
                            // preserve the receiver's representation:
                            // its own return type is the answer.
                            // campfire's `user.rooms.original` is the
                            // shape. Gated on `scopes` so this stays
                            // scope delegation and doesn't become
                            // method_missing over the whole class side.
                            Some(other) if cls.relation_derived.contains(method) => {
                                return other.clone();
                            }
                            // Any other class method the element model
                            // defines — the Array-representation twin of
                            // the Relation arm's widened delegation
                            // below, and for the same reason: an
                            // association read is a relation in Rails,
                            // the scope-chain survey re-roots the call at
                            // the constant for ANY class method
                            // (`user.searches.record(q)`,
                            // `@room.messages.create_with_attachment!`),
                            // and the analyzer declining to type it left
                            // it stricter than the pipeline. Gated on the
                            // model DEFINING the name, so it is not
                            // method_missing.
                            //
                            // NOT for a name the AR catalog owns. Those
                            // are already registered on every model's
                            // class side, and their CLASS-context answer
                            // is deliberately not their relation-context
                            // one — `find` raises on a relation and
                            // returns `Self`, while on this receiver it
                            // is `Enumerable#detect`. Delegating them
                            // here jumped over `array_method`, and
                            // `@room.messages.where(…).first` came back
                            // shaped wrongly enough that the route
                            // helper stopped coercing it to an id:
                            // `room_message_path(@room.id, message)`.
                            Some(other)
                                if crate::catalog::lookup(
                                    method.as_str(),
                                    crate::catalog::ReceiverContext::Class,
                                )
                                .is_none() =>
                            {
                                return other.subst_self(&Ty::Class { id: id.clone(), args: vec![].into() })
                            }
                            _ => {}
                        }
                    }
                    // `relation.arel` exposes the relation's underlying
                    // Arel select manager (`Tagging.where(..).select(..).arel`),
                    // so `.arel.exists` and further Arel calls type instead
                    // of collapsing to untyped at `.arel`. Gated on a
                    // model-class element so it's a relation, not a plain
                    // array.
                    if method.as_str() == "arel" {
                        return Ty::Class {
                            id: ClassId(Symbol::from("Arel::SelectManager")),
                            args: vec![].into(),
                        };
                    }
                }
                if counted_first_last(method, args) {
                    return Ty::Array { elem: std::sync::Arc::new(elem.clone()) };
                }
                if let Some(t) = sub_array_slice(method, args, elem).or_else(|| set_operation(method, args, elem)) {
                    return t;
                }
                // An initial value decides the result type (`[1, 2].sum(0.0)` is a Float).
                if method.as_str() == "sum" && !args.is_empty() {
                    return Ty::Untyped;
                }
                // `[] + [h]` is an Array of `h`: when the receiver's
                // element is empty or not yet known, `+`, `|` and
                // `concat` take the argument's. When concatenating arrays of
                // unrelated classes (`[ModelA] + [WrapperB]`), keep the union
                // so downstream calls do not assume every element is `ModelA`.
                if let ("+" | "|" | "concat", [other]) = (method.as_str(), args) {
                    if let Some(Ty::Array { elem: other_elem }) = &other.ty {
                        if matches!(elem, Ty::Var { .. } | Ty::Bottom) {
                            return Ty::Array { elem: other_elem.clone() };
                        }
                        if let (
                            Ty::Class { id: left_id, .. },
                            Ty::Class { id: right_id, .. },
                        ) = (elem, other_elem.as_ref())
                            && left_id != right_id
                        {
                            let mut cur = self.classes().get(right_id).and_then(|c| c.parent.as_ref());
                            let mut right_inherits_left = false;
                            let mut depth = 0;
                            while let Some(pid) = cur {
                                if pid == left_id {
                                    right_inherits_left = true;
                                    break;
                                }
                                depth += 1;
                                if depth > 16 {
                                    break;
                                }
                                cur = self.classes().get(pid).and_then(|c| c.parent.as_ref());
                            }
                            if !right_inherits_left {
                                return Ty::Array {
                                    elem: std::sync::Arc::new(union_of(
                                        elem.clone(),
                                        other_elem.as_ref().clone(),
                                    )),
                                };
                            }
                        }
                    }
                }
                // `Model.where(..).friendly` (friendly_id): only on a
                // model lower::friendly_id claimed, whose class side
                // registers `friendly`. Not a catalog builder: the
                // runtime answers it for those models alone, so any
                // other relation keeps the dispatch failure.
                if method.as_str() == "friendly" {
                    if let Ty::Class { id, .. } = elem {
                        if self.classes().get(id).is_some_and(|c| c.class_methods.contains_key(method)) {
                            return Ty::Array { elem: std::sync::Arc::new(elem.clone()) };
                        }
                    }
                }
                // `Array#fetch(i)` answers the element or raises
                // IndexError; a default or a block answers a miss.
                if method.as_str() == "fetch" {
                    return match (args, block_ret) {
                        ([_], None) => elem.clone(),
                        ([_, default], None) => match &default.ty {
                            Some(default) if !default.is_open() => union_of(elem.clone(), default.clone()),
                            _ => Ty::Untyped,
                        },
                        ([_], Some(missed)) if !missed.is_open() => union_of(elem.clone(), missed.clone()),
                        _ => Ty::Untyped,
                    };
                }
                if block_ret.is_none() {
                    if method.as_str() == "pluck" && !args.is_empty() && is_request_row(elem) {
                        return param_pluck(args);
                    }
                    if let Some(t) = indexed_pluck(method, elem, args) {
                        return t;
                    }
                }
                // `flatten(depth)` unwraps `depth` levels, not all of them,
                // and `flatten!` answers nil when nothing was nested.
                if matches!(method.as_str(), "flatten" | "flatten!") && block_ret.is_none() {
                    let flat = Ty::Array {
                        elem: std::sync::Arc::new(flatten_to(elem, FlattenDepth::of(args))),
                    };
                    return if method.as_str() == "flatten!" { union_of(flat, Ty::Nil) } else { flat };
                }
                // `a[start, length]` and `a[range]` answer a slice (nil past the end), not an element
                if matches!(method.as_str(), "[]" | "slice")
                    && (args.len() == 2 || args.first().is_some_and(|a| matches!(a.ty, Some(Ty::Class { ref id, .. }) if id.0.as_str() == "Range") || matches!(&*a.node, crate::expr::ExprNode::Range { .. })))
                {
                    return Ty::Union { variants: vec![Ty::Array { elem: std::sync::Arc::new(elem.clone()) }, Ty::Nil].into() };
                }
                array_method(method, elem, block_ret)
            }
            // Relation-typed receiver — a chain started from a scope
            // call, a relation-returning class method, or (later) an
            // association read. Resolution order:
            //   1. Relation-context catalog builtins: builders
            //      preserve the relation, terminals produce exactly
            //      the types the Array-representation arms produce
            //      (settled: terminal result types must not change).
            //   2. Class-side delegation: scopes + relation-returning
            //      class methods resolve against the element model
            //      (`Story.recent.for_user(u)`). ONLY the relation-
            //      returning surface delegates — forwarding arbitrary
            //      class methods would be Rails' method_missing
            //      semantics; unresolved sends should surface, not
            //      silently forward. No parent walk, mirroring the
            //      Array-representation delegation above.
            //   3. Enumerable/array fallback on the materialized
            //      element (`each`/`map`/`size`/…) — same types the
            //      Array representation gives.
            Some(Ty::Relation { of }) => {
                if matches!(method.as_str(), "where!" | "order!") {
                    return Ty::Relation { of: of.clone() };
                }
                if block_ret.is_none() && crate::lower::relation_update::attributes(method, args).is_some() {
                    return Ty::Array { elem: std::sync::Arc::new(Ty::Class { id: of.clone(), args: vec![].into() }) };
                }
                // Not `find_by`, which a relation has of its own: a class's override is not asked.
                if method.as_str().starts_with("find_by_") && ClassInfo::class_method_ownership_unknown(self.classes(), of, method) {
                    return Ty::Untyped;
                }
                if let Some(t) = self.column_projection(of, method, args) {
                    return t;
                }
                if counted_first_last(method, args)
                    || array_find(method, args, block_ret) && !self.one_composite_key(of, args)
                    || creates_rows(method, args)
                {
                    return Ty::Array {
                        elem: std::sync::Arc::new(Ty::Class { id: of.clone(), args: vec![].into() }),
                    };
                }
                // `users[2..50]` on a relation loads it and slices the
                // Array — the tutorial's seed builds follower sets this
                // way. Same rule as the Array representation above.
                if let Some(t) =
                    sub_array_slice(method, args, &Ty::Class { id: of.clone(), args: vec![].into() })
                {
                    return t;
                }
                if method.as_str() == "find" && block_ret.is_some() {
                    return union_of(
                        Ty::Class { id: of.clone(), args: vec![].into() },
                        Ty::Nil,
                    );
                }
                if let Some(entry) = crate::catalog::lookup(
                    method.as_str(),
                    crate::catalog::ReceiverContext::Relation,
                ) {
                    if let Some(kind) = entry.return_kind {
                        return crate::analyze::instantiate_return_kind(kind, of);
                    }
                }
                // Not only the element model's own scopes: one inherited from an abstract base answers on the subclass's relation.
                if let Some(anc) = self.ancestor_defining_class_method(of, method) {
                    let t = self.dispatch(Some(&Ty::Relation { of: anc.clone() }), method, block_ret, args);
                    return t.rebind_class(&anc, of);
                }
                if let Some(cls) = self.classes().get(of) {
                    match cls.class_methods.get(method) {
                        Some(ret @ Ty::Relation { .. }) => return ret.clone(),
                        // A class-side entry that answers with a
                        // COLLECTION. Chain methods preserve the
                        // receiver's representation, so a single-model
                        // element (a builder seed, or a scope seed that
                        // didn't qualify for the Relation flip)
                        // re-wraps as a relation over that model. Every
                        // other element answers with its own type: a
                        // union-of-models element isn't expressible as
                        // `Relation { of }`, and a hand-written class
                        // method that returns a plain Array is not a
                        // relation at all.
                        //
                        // The width here is deliberate and must match
                        // the Array-representation arm above, which
                        // delegates every Array-returning class method.
                        // Narrower — model elements only — is how
                        // lobsters' `merged_comments.arrange_for_user(
                        // nil)` came to resolve on an Array receiver
                        // and fail to dispatch on a Relation one.
                        //
                        // Unless the classifier READ the body as a
                        // materializing terminal: campfire's
                        // `scope :last_page, -> { ordered.last(PAGE_SIZE) }`
                        // carries the same `Array[Message]` seed as an
                        // unreadable scope would, and re-wrapping it made
                        // `@room.messages.last_page` a relation — then
                        // `Message | nil` one hop later. Its Array is the
                        // answer, same as the terminal arm below.
                        // A model element only: a class method answering
                        // `Array[HashWithIndifferentAccess[…]]` (a `pluck`
                        // mapped to hashes) is that Array, not a relation.
                        Some(Ty::Array { elem }) if !cls.materializing_scopes.contains(method) => {
                            return match &**elem {
                                Ty::Class { id, .. } if self.is_model_class(Some(elem)) => Ty::Relation { of: id.clone() },
                                _ => Ty::Array { elem: elem.clone() },
                            };
                        }
                        // Terminal scope on a relation receiver — same
                        // reasoning as the Array arm above: a scope that
                        // materializes answers with its own return type,
                        // and `scopes` keeps the delegation scoped to
                        // declared scopes.
                        Some(other) if cls.relation_derived.contains(method) => {
                            return other.clone();
                        }
                        // Any OTHER class method the model actually
                        // defines. Rails runs it inside the relation's
                        // `scoping` block and answers whatever it
                        // answers, and so does this pipeline: the
                        // scope-chain survey re-roots the call at the
                        // constant and threads the relation in as
                        // `__rel` (`User.active.find_by_transfer_id(id)`
                        // → `User.find_by_transfer_id(id, User.active)`),
                        // for any class method, not only the
                        // relation-returning ones. Declining to type it
                        // here left the analyzer STRICTER than the
                        // pipeline it describes: campfire's session
                        // transfer read out as `no known method
                        // find_by_transfer_id on Relation { User }` while
                        // the emitted call site was correct.
                        //
                        // Not method_missing: `class_methods.get` already
                        // said the model defines this name. A name no
                        // model defines still falls through to the
                        // Enumerable surface and then to the ledger.
                        // Same widening, same carve-out as the
                        // Array arm above: a name the AR catalog owns
                        // was already answered in relation context by
                        // the lookup at the top of this arm, and its
                        // class-context entry means something else.
                        Some(other)
                            if crate::catalog::lookup(
                                method.as_str(),
                                crate::catalog::ReceiverContext::Class,
                            )
                            .is_none() =>
                        {
                            // Not the stored `instance`: Rails' `scoping` runs it on the model, whose `new` builds one.
                            return other.subst_self(&Ty::Class { id: of.clone(), args: vec![].into() })
                        }
                        _ => {}
                    }
                }
                // No class-side entry claimed this name (including a
                // hand-written `self.find_by_<attr>`, caught above) — a
                // per-column dynamic finder is the last static reading
                // before falling to the Enumerable surface (#558).
                if let Some(t) = self.dynamic_finder_ty(of, method) {
                    return t;
                }
                let elem = Ty::Class { id: of.clone(), args: vec![].into() };
                array_method(method, &elem, block_ret)
            }
            Some(Ty::Hash { key, value }) => hash_method(method, key, value, block_ret, args),
            Some(Ty::Record { row }) => record_method(method, row, block_ret, args),
            // `<=>` against an operand of another kind answers nil (core RBS:
            // `(Integer | Rational) -> Integer` beside `(untyped) -> Integer?`,
            // and the same for String and Symbol); the tables answer the like
            // operand. An untyped operand reads as unlike, one not yet typed
            // as like.
            Some(recv @ (Ty::Int | Ty::Str | Ty::Sym))
                if method.as_str() == "<=>" && args.len() == 1 && unlike_operand(recv, &args[0]) =>
            {
                Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() }
            }
            // A method the app adds by reopening `String` (campfire's
            // `all_emoji?`) answers where the builtin table has nothing.
            Some(Ty::Str) if matches!(method.as_str(), "bytes" | "each_line" | "each_char") && block_ret.is_some() => Ty::Str,
            // Not typed with a zone of its own or a block: only `Time.zone.parse(self)` lowers (invariant 6).
            // Not on every String-like receiver: a subclass (`Rails.env`'s StringInquirer) keeps its nominal type, which the
            // rewrite to `Time.zone.parse` does not see, so only a plain String's zone-less, blockless call is typed.
            Some(Ty::Str) if method.as_str() == "in_time_zone" => {
                if args.is_empty() && block_ret.is_none() {
                    Ty::Union { variants: vec![Ty::Time, Ty::Nil].into() }
                } else {
                    unknown()
                }
            }
            // nil for a blank one (`lower::time_calendar`).
            Some(Ty::Str) if method.as_str() == "to_date" && args.is_empty() && block_ret.is_none() => self
                .lookup_string_instance(method)
                .unwrap_or_else(|| Ty::Union { variants: vec![Ty::Date, Ty::Nil].into() }),
            Some(Ty::Str) => match str_method(method) {
                Ty::Var { .. } => self
                    .lookup_string_instance(method)
                    .unwrap_or_else(unknown),
                ty => ty,
            },
            Some(Ty::Sym) => sym_method(method),
            // A `Ty::Time` value (datetime-column read, `Time.now`, etc.)
            // dispatches through the same table the `Time` class constant
            // uses. Unmodeled methods fall back to `unknown()` (an
            // inference gap) rather than the parent-chain walk — `Time`
            // has no user-defined ancestors in this corpus.
            // Not Rails' `formatted_offset(colon, alternate_utc_string)`: only the bare form lowers.
            Some(Ty::Time) if method.as_str() == "formatted_offset" => {
                if args.is_empty() { Ty::Str } else { unknown() }
            }
            Some(Ty::Time) if method.as_str() == "to_r" && !args.is_empty() => unknown(),
            Some(Ty::Time)
                if matches!(method.as_str(), "next_occurring" | "prev_occurring")
                    && !crate::lower::time_calendar::date_options_answered(method.as_str(), args) =>
            {
                unknown()
            }
            Some(own @ (Ty::Time | Ty::Date)) if method.as_str() == "clamp" && clamped(own, args) => own.clone(),
            Some(Ty::Time) => time_method(method).unwrap_or_else(unknown),
            Some(Ty::Date) => date_method(method, args).unwrap_or_else(unknown),
            // `Integer#in_time_zone` lowers only for ≤1 arg (invariant 6).
            Some(Ty::Int)
                if method.as_str() == "in_time_zone" && args.len() > 1 =>
            {
                unknown()
            }
            // Not the operand's own type: Integer and Float coerce a BigDecimal operand into a BigDecimal result.
            Some(Ty::Int | Ty::Float)
                if matches!(method.as_str(), "+" | "-" | "*" | "/")
                    && matches!(args.first().and_then(|a| a.ty.as_ref()), Some(t) if is_bigdecimal(t)) =>
            {
                bigdecimal()
            }
            // Not the block form's receiver: without a block `n.times` is the Enumerator over 0...n (`8.times.map { … }`).
            Some(Ty::Int) if method.as_str() == "times" && block_ret.is_none() && args.is_empty() => {
                Ty::Array { elem: std::sync::Arc::new(Ty::Int) }
            }
            Some(Ty::Int) => int_arithmetic(method, args).unwrap_or_else(|| int_method(method)),
            Some(Ty::Float) => float_method(method, args),
            Some(Ty::Bool) => bool_method(method),
            // Union dispatch: try each concrete (non-Nil, non-Var) variant
            // and union the resolved results. Covers the common
            // `T | Nil` pattern (`find_by`, `params[:k]`, `.find` on
            // relation) where the method is valid on `T` and the Nil case
            // is handled elsewhere at run time.
            Some(Ty::Union { variants }) => {
                // Gradual absorption: any `Untyped` variant in the
                // union absorbs the dispatch — the result is `Untyped`.
                // Mirrors TypeScript's `any | T → any` semantics.
                if variants.iter().any(|v| matches!(v, Ty::Untyped)) {
                    return Ty::Untyped;
                }
                // Not answered by its String arm alone: a parameter (`String | Array | Parameters | …`) read by `&.`
                // reaches the emitter untyped, where `String#in_time_zone` cannot be spelled `Time.zone.parse`.
                if method.as_str() == "in_time_zone"
                    && variants.contains(&Ty::Str)
                    && variants.iter().any(|v| !matches!(v, Ty::Str | Ty::Nil))
                {
                    return unknown();
                }
                let mut resolved: Vec<Ty> = Vec::new();
                for v in variants {
                    if matches!(v, Ty::Nil | Ty::Var { .. }) {
                        continue;
                    }
                    let r = self.dispatch_on(Some(v), method, block_ret, args,
                        instance_receiver && super::instance_shaped(v));
                    if !matches!(r, Ty::Var { .. }) {
                        resolved.push(r);
                    }
                }
                // An un-inferred `Var` arm makes the union gradual the
                // same way an `Untyped` arm (handled above) does: when it
                // is the *only* non-Nil arm, no concrete dispatch can run,
                // but the receiver could still be anything (an Array with
                // `join`, a comment with `id`, …). Absorbing to `Untyped`
                // when nothing concrete resolved is the honest answer — a
                // gradual escape (warning), not a "no known method" error.
                // A union of concrete arms that all lack the method
                // (`Str | Nil` with `join`) still errors, as it should.
                let has_var = variants.iter().any(|v| matches!(v, Ty::Var { .. }));
                // `nil.dup` / `nil.clone` answer `nil` (Ruby >= 2.4), so
                // the copy of a `T | Nil` is `T' | Nil`, not `T'`. A
                // `@status_change = status_change.dup.freeze` over
                // `[String?, String]?` was typed `Array[String?]`, the
                // reader inherited it, and `status_change.present?` ground
                // to `!status_change.empty?` -- nil at runtime. And
                // `nil <=> x` answers nil (0 only against nil).
                let nil_answers = match method.as_str() {
                    "dup" | "clone" => args.is_empty(),
                    "<=>" => args.len() == 1,
                    _ => false,
                };
                if nil_answers
                    && !resolved.is_empty()
                    && variants.iter().any(|v| matches!(v, Ty::Nil))
                {
                    resolved.push(Ty::Nil);
                }
                match resolved.len() {
                    0 if has_var => Ty::Untyped,
                    0 => unknown(),
                    1 => resolved.into_iter().next().unwrap(),
                    _ => union_many(resolved),
                }
            }
            // Receiver type is a `Var` (inference gap) or otherwise
            // unmodeled. Ruby's `to_*` conversions have a fixed return
            // type regardless of receiver, so even when we couldn't
            // type the receiver, `rows.to_h` is a Hash and `x.to_s` is
            // a String. Falling back to these (gradual element types)
            // resolves the read instead of leaving it `Var`.
            _ => conversion_fallback(method).unwrap_or_else(unknown),
        }
    }

    /// The type of the attribute a literal `:name` / `"name"` argument
    /// names on `class`, its own or an ancestor's (`self[:name]`).
    fn attribute_by_name(&self, class: &ClassId, args: &[Expr]) -> Option<Ty> {
        let [arg] = args else { return None };
        let ExprNode::Lit { value } = &*arg.node else { return None };
        let key = match value {
            crate::expr::Literal::Sym { value } => value.clone(),
            crate::expr::Literal::Str { value } => Symbol::from(value.as_str()),
            _ => return None,
        };
        let mut cursor = Some(class.clone());
        // Bounded: a parent link that cycles must not hang the typer.
        for _ in 0..16 {
            let cur = cursor?;
            let info = self.classes().get(&cur)?;
            if let Some(ty) = info.attributes.fields.get(&key) {
                return Some(ty.clone());
            }
            cursor = info.parent.clone();
        }
        None
    }

    /// Resolve `method` against a mixed-in module's registered methods,
    /// chasing the module's own `include`s transitively. Returns the
    /// call-site result type (return type unwrapped). `Module`s carry
    /// their instance methods in the same registry slot classes use, so
    /// this is the class lookup minus the parent walk. A `seen` set
    /// guards the pathological `module A; include B; end; module B;
    /// include A; end` cycle.
    /// The call site's block type, when the method called is one that
    /// returns its block's value (`ClassInfo::block_value_methods`) —
    /// found on the receiver's class, its mixins, or a parent. The
    /// runtime's `Rails::Cache#fetch` is one by construction: its body
    /// is `yield`, and a hit answers what an earlier miss's block
    /// stored. A block typed `Untyped` answers `Untyped`: the registered
    /// answer is what the call returns without a block. A `Var` block is
    /// not known yet, so the registered answer stands.
    pub(crate) fn block_value_return(
        &self,
        recv_ty: Option<&Ty>,
        method: &Symbol,
        block_ret: Option<&Ty>,
    ) -> Option<Ty> {
        let ret = block_ret.filter(|t| !matches!(t, Ty::Var { .. }))?;
        let Some(Ty::Class { id, .. }) = recv_ty else { return None };
        if id.0.as_str() == "Rails::Cache" && method.as_str() == "fetch" {
            return Some(ret.clone());
        }
        let mut current = Some(id.clone());
        for _ in 0..32 {
            let cls = self.classes().get(current.as_ref()?)?;
            let own = std::iter::once(cls).chain(cls.includes.iter().filter_map(|m| self.classes().get(m)));
            for c in own {
                if c.block_value_methods.contains(method) {
                    return Some(ret.clone());
                }
                // Defined here without being one: it shadows anything
                // further up.
                if c.instance_methods.contains_key(method) || c.class_methods.contains_key(method) {
                    return None;
                }
            }
            current = cls.parent.clone();
        }
        None
    }

    /// A method the app adds by reopening `String`, or by including a
    /// module into it. Class methods do not answer `"text".foo`.
    pub(super) fn lookup_string_instance(&self, method: &Symbol) -> Option<Ty> {
        let mut stack = vec![ClassId(Symbol::from("String"))];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(m) = self.classes().get(&id) else { continue };
            if let Some(ty) = m.instance_methods.get(method) {
                return Some(unwrap_fn_ret(ty));
            }
            stack.extend(m.includes.iter().cloned());
        }
        None
    }

    /// [`Self::lookup_in_module`] on the instance side alone.
    pub(super) fn instance_method_in_module(&self, module_id: &ClassId, method: &Symbol) -> Option<Ty> {
        let mut stack = vec![module_id.clone()];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(m) = self.classes().get(&id) else { continue };
            if let Some(ty) = m.instance_methods.get(method) {
                return Some(unwrap_fn_ret(ty));
            }
            // In declaration order: the stack pops the latest include first, as Ruby looks it up.
            stack.extend(m.includes.iter().cloned());
        }
        None
    }

    pub(super) fn lookup_in_module(&self, module_id: &ClassId, method: &Symbol) -> Option<Ty> {
        let mut stack = vec![module_id.clone()];
        let mut seen = std::collections::BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(m) = self.classes().get(&id) else { continue };
            if let Some(ty) = m.instance_methods.get(method) {
                return Some(unwrap_fn_ret(ty));
            }
            if let Some(ty) = m.class_methods.get(method) {
                return Some(unwrap_fn_ret(ty));
            }
            stack.extend(m.includes.iter().cloned());
        }
        None
    }

    /// The bound on a dynamic `recv.send(x)` (non-literal `x`): the
    /// union of every instance-method return type reachable on the
    /// receiver class — own methods plus parents plus mixed-in modules.
    /// A reflective dispatch can land on any of them, so this is the
    /// tightest sound bound from the receiver type alone. If any of
    /// those returns is `Untyped` (the gradual fallback most models
    /// carry on at least one method), the union absorbs to `Untyped` —
    /// the honest type for an opaque dynamic call. A non-class receiver
    /// (Var / primitive) carries no method table, so → `Untyped`.
    fn receiver_method_return_union(&self, lookup: &Ty, receiver: &Ty) -> Ty {
        let Ty::Class { id, .. } = lookup else {
            return Ty::Untyped;
        };
        let mut rets: Vec<Ty> = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut stack = vec![id.clone()];
        while let Some(cid) = stack.pop() {
            if !seen.insert(cid.clone()) {
                continue;
            }
            let Some(cls) = self.classes().get(&cid) else { continue };
            for ty in cls.instance_methods.values() {
                // `-> self` on an ancestor answers the receiver, not
                // the ancestor — substitute before the return is read.
                let r = unwrap_fn_ret(&ty.subst_receiver(&cid, receiver));
                // A single gradual method makes the dynamic union
                // gradual — bail early with the absorbing type.
                if matches!(r, Ty::Untyped) {
                    return Ty::Untyped;
                }
                if !r.is_open() {
                    rets.push(r);
                }
            }
            if let Some(p) = &cls.parent {
                stack.push(p.clone());
            }
            stack.extend(cls.includes.iter().cloned());
        }
        if rets.is_empty() {
            Ty::Untyped
        } else {
            union_many(rets)
        }
    }
}

/// Canonical return type of a universal Ruby conversion method, used
/// as a last resort when the receiver type is unknown. NOT placed in
/// `universal_method` (which is consulted before per-type dispatch) so
/// the precise per-type versions — `array.to_h → Hash[K, V]` keyed off
/// the block, `array.to_a → Array[elem]` — still win when the receiver
/// IS typed. Element/value types are `Untyped` (gradual) here since
/// there's no receiver shape to derive them from.
fn conversion_fallback(method: &Symbol) -> Option<Ty> {
    Some(match method.as_str() {
        "to_h" => Ty::Hash {
            key: std::sync::Arc::new(Ty::Untyped),
            value: std::sync::Arc::new(Ty::Untyped),
        },
        "to_a" | "to_ary" => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
        "to_s" | "to_str" => Ty::Str,
        "to_i" => Ty::Int,
        "to_f" => Ty::Float,
        "to_sym" => Ty::Sym,
        _ => return None,
    })
}

// Primitive method tables --------------------------------------------
//
// One function per receiver-type-kind. Each maps a method name to
// its return type. Entries grow as the type system gains coverage
// of Ruby's standard library; mining `functions_spec.rb` in the
// ruby2js codebase for additional translations is the ongoing work.

/// Methods on a `Range` value (`Ty::Class { id: "Range", args: [elem] }`).
/// `elem` is the bound type (`Int` for `(1..10)`); `None` when the range
/// is unparameterized (beginless+endless). Returns `None` for a method
/// this table doesn't model, so dispatch falls through to the generic
/// class handling. Range is enumerable, so collection-ish accessors
/// return the element type; bounds/predicates return their fixed types.
pub(super) fn range_method(method: &Symbol, elem: Option<&Ty>) -> Option<Ty> {
    let elem_ty = || elem.cloned().unwrap_or_else(unknown);
    let ty = match method.as_str() {
        // Endpoint / single-element accessors yield the bound type.
        "first" | "last" | "min" | "max" | "begin" | "end" => elem_ty(),
        // Membership / shape predicates.
        "include?" | "member?" | "cover?" | "===" | "exclude_end?" | "overlap?" | "overlaps?" => Ty::Bool,
        "size" | "count" | "sum" => Ty::Int,
        "to_a" | "to_ary" | "entries" => Ty::Array { elem: std::sync::Arc::new(elem_ty()) },
        // `step` / `each` return the receiver range for chaining.
        "step" | "each" => Ty::Class {
            id: ClassId(Symbol::from("Range")),
            args: elem.cloned().into_iter().collect(),
        },
        _ => return None,
    };
    Some(ty)
}

/// A class-side `Time` method a subclass answers with its own instance;
/// not `current`, which Rails builds from `::Time` whatever the receiver.
fn time_subclass_constructor(method: &Symbol) -> bool {
    method.as_str() != "current" && time_class_method(method).is_some()
}

fn time_class_method(method: &Symbol) -> Option<Ty> {
    match method.as_str() {
        "now" | "current" | "at" | "utc" | "gm" | "local" | "mktime"
        | "iso8601" | "xmlschema" | "httpdate" | "rfc2822" | "rfc822" | "strptime" => Some(Ty::Time),
        _ => None,
    }
}

/// Methods on a `Time` value — modeled as the first-class `Ty::Time`
/// variant. AR datetime columns type as `Ty::Time` (see
/// `ingest::model::ty_of_column`), so this is the surface a column read
/// like `story.created_at.strftime(...)` dispatches against. Class-side
/// constructors and parsers use `time_class_method` instead.
/// DateTime/time-of-day columns also use `Ty::Time`;
/// date-only columns have their own table. Returns `None` for unmodeled methods so dispatch falls
/// through to the parent-chain walk.
pub(super) fn time_method(method: &Symbol) -> Option<Ty> {
    let time = || Ty::Time;
    let rational = || Ty::Class { id: ClassId(Symbol::from("Rational")), args: vec![].into() };
    let ty = match method.as_str() {
        // Coercions and Time-returning transforms.
        "utc" | "local" | "today"
        | "to_time" | "in_time_zone" | "localtime" | "getlocal" | "getutc"
        | "beginning_of_day" | "end_of_day" | "beginning_of_hour" | "end_of_hour"
        | "beginning_of_week" | "end_of_week" | "beginning_of_month" | "end_of_month"
        | "beginning_of_year" | "end_of_year" | "midnight" | "noon"
        | "beginning_of_minute" | "end_of_minute" | "middle_of_day" | "at_midnight"
        | "at_beginning_of_day" | "at_end_of_day" | "at_noon" | "at_middle_of_day"
        | "at_beginning_of_hour" | "at_end_of_hour" | "at_beginning_of_minute" | "at_end_of_minute"
        | "at_beginning_of_week" | "at_end_of_week" | "at_beginning_of_month" | "at_end_of_month"
        | "at_beginning_of_year" | "at_end_of_year"
        | "yesterday" | "tomorrow" | "prev_day" | "next_day" | "days_ago" | "days_since"
        | "weeks_ago" | "weeks_since" | "next_week" | "prev_week" | "last_week"
        | "prev_month" | "next_month" | "last_month" | "months_ago" | "months_since"
        | "prev_year" | "next_year" | "last_year" | "years_ago" | "years_since"
        | "beginning_of_quarter" | "end_of_quarter" | "at_beginning_of_quarter" | "at_end_of_quarter"
        | "next_quarter" | "prev_quarter" | "last_quarter" | "monday" | "sunday"
        | "next_weekday" | "prev_weekday" | "last_weekday" | "next_occurring" | "prev_occurring"
        | "change" | "advance" | "ago" | "since" | "in" | "from_now"
        | "round" | "floor" | "ceil" | "to_datetime" => time(),
        "to_date" => Ty::Date,
        "+" => time(),
        // `Time - x` is `Time` for a Duration arg but a Float for a
        // Time arg — the receiver-only dispatch can't disambiguate, so
        // gradual `Untyped` (the chains read `.before?`/`/ 60`/`> 1.minute`
        // off the result, all of which absorb Untyped).
        "-" => Ty::Untyped,
        "all_day" | "all_week" | "all_month" | "all_quarter" | "all_year" => Ty::Class {
            id: ClassId(Symbol::from("Range")),
            args: vec![time()].into(),
        },
        // String renderings.
        "iso8601" | "xmlschema" | "rfc2822" | "rfc3339" | "to_s" | "to_fs" | "to_formatted_s"
        | "strftime" | "httpdate" | "rfc822" | "ctime" | "asctime" | "inspect"
        | "zone" => Ty::Str,
        // Integer components / epoch seconds / spaceship.
        "to_i" | "tv_sec" | "tv_usec" | "tv_nsec" | "year" | "month" | "mon"
        | "day" | "mday" | "hour" | "min" | "sec" | "usec" | "nsec"
        | "wday" | "yday" | "<=>" | "utc_offset" | "gmt_offset" | "gmtoff" => Ty::Int,
        "quarter" | "seconds_until_end_of_day" => Ty::Int,
        "to_f" | "seconds_since_midnight" => Ty::Float,
        // `DateTime` shares `Ty::Time` with `Time` here (just as `Time` shares `sec_fraction`).
        "sec_fraction" | "to_r" => rational(),
        // Time#subsec answers the Integer 0 on a whole second, a Rational otherwise.
        "subsec" => Ty::Union { variants: vec![Ty::Int, rational()].into() },
        // Predicates / comparisons that read as method calls.
        // `==`/`!=` are handled by `universal_method` (checked before
        // this arm); the ordered comparisons aren't, so type them here:
        // `created_at >= cutoff` → Bool.
        "<" | ">" | "<=" | ">=" | "between?" | "utc?" | "dst?"
        | "after?" | "before?" | "past?" | "future?" | "today?" | "yesterday?" | "tomorrow?"
        | "monday?" | "tuesday?" | "wednesday?" | "thursday?" | "friday?"
        | "saturday?" | "sunday?" | "on_weekend?" | "on_weekday?" => Ty::Bool,
        _ => return None,
    };
    Some(ty)
}

/// Ruby's native date-only surface. Do not inherit the Time table:
/// Date has neither epoch seconds nor a zone, and only Date supports >>.
/// Literal `only: Model` class from a Locator kwargs hash, if present.
fn locator_only_class(args: &[crate::expr::Expr]) -> Option<ClassId> {
    for arg in args.iter().rev() {
        let ExprNode::Hash { entries, .. } = &*arg.node else { continue };
        for (key, value) in entries {
            let ExprNode::Lit {
                value: crate::expr::Literal::Sym { value: k },
            } = &*key.node
            else {
                continue;
            };
            if k.as_str() != "only" {
                continue;
            }
            let ExprNode::Const { path } = &*value.node else { return None };
            return Some(ClassId(Symbol::from(
                path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"),
            )));
        }
    }
    None
}

fn date_constructor(method: &Symbol, args: &[crate::expr::Expr]) -> Option<Ty> {
    // Not held to numeric arguments as `new` is: a nil part answers false.
    if matches!(method.as_str(), "valid_date?" | "valid_civil?" | "valid_commercial?") && args.len() == 3 {
        return Some(Ty::Bool);
    }
    // Every core Date argument is optional. Reject known wrong types
    // and excess arguments rather than declaring a crashing call clean.
    let numeric = Ty::Union { variants: vec![Ty::Int, Ty::Float].into() };
    let expected: Vec<Ty> = match method.as_str() {
        "new" | "civil" | "commercial" => vec![numeric.clone(), numeric.clone(), numeric.clone(), numeric],
        "parse" => vec![Ty::Str, Ty::Bool, numeric],
        "strptime" => vec![Ty::Str, Ty::Str, numeric],
        "iso8601" => vec![Ty::Str, numeric],
        // `Date.today` is Ruby stdlib (optional start-day). Rails'
        // `Date.current` / `yesterday` / `tomorrow` take no arguments.
        "today" => vec![numeric],
        // ActiveSupport's zone-aware today / neighbors; lowered by `time_calendar`.
        "current" | "yesterday" | "tomorrow" => vec![],
        _ => return None,
    };
    let accepts = |actual: Option<&Ty>, expected: &Ty| match actual {
        None | Some(Ty::Var { .. } | Ty::Untyped) => true,
        // Not only an exact String: a request parameter's other arms (nil, an Array, nested params) raise in Rails too, as `Time.parse` accepts.
        Some(Ty::Union { variants }) if *expected == Ty::Str => variants.iter().any(|v| *v == Ty::Str || is_param_value(v)),
        Some(actual) if *expected == Ty::Str && is_param_value(actual) => true,
        // A nil part raises in Ruby too.
        Some(Ty::Union { variants }) if matches!(expected, Ty::Union { .. }) && variants.iter().any(|v| !matches!(v, Ty::Nil)) => {
            let Ty::Union { variants: parts } = expected else { unreachable!() };
            variants.iter().all(|v| matches!(v, Ty::Nil) || parts.contains(v))
        }
        Some(actual) => actual == expected || matches!(expected, Ty::Union { variants } if variants.contains(actual)),
    };
    // How many a splat gives is not known, so its elements have to fit each place it may reach.
    let splat = args.iter().position(|a| matches!(&*a.node, ExprNode::Splat { .. })).unwrap_or(args.len());
    let spread = |a: &crate::expr::Expr| match (&*a.node, a.ty.as_ref()) {
        (ExprNode::Splat { .. }, Some(Ty::Array { elem })) => Some((**elem).clone()),
        (ExprNode::Splat { .. }, _) => None,
        (_, ty) => ty.cloned(),
    };
    Some(if args.len() <= expected.len()
        && args[..splat].iter().zip(&expected).all(|(a, t)| accepts(a.ty.as_ref(), t))
        && args[splat..].iter().map(spread).all(|a| expected[splat..].iter().all(|t| accepts(a.as_ref(), t))) {
        Ty::Date
    } else {
        unknown()
    })
}

fn date_method(method: &Symbol, args: &[crate::expr::Expr]) -> Option<Ty> {
    let date = || Ty::Date;
    let time = || Ty::Time;
    // Known Integer (or not-yet-typed). Untyped is excluded for day-shift
    // results: Spinel Date has no `+`/`-`, and lowering only grounds Int/Var.
    let int_shift = |a: Option<&Ty>| {
        a.is_none_or(|t| matches!(t, Ty::Int | Ty::Var { .. }))
    };
    // `ActiveSupport.in_time_zone` takes a String?/Symbol zone (runtime
    // `to_s`); reject known non-zone types such as `TimeZoneData`.
    let zone_arg = |a: Option<&crate::expr::Expr>| {
        a.is_none_or(|e| match e.ty.as_ref() {
            None | Some(Ty::Str | Ty::Sym | Ty::Nil | Ty::Var { .. } | Ty::Untyped) => true,
            // Not only a bare name: a nullable zone column reads `String?`, which the runtime's `to_s` takes too.
            Some(Ty::Union { variants }) => variants.iter().all(|t| matches!(t, Ty::Str | Ty::Sym | Ty::Nil)),
            _ => false,
        })
    };
    // Arity must match `lower::time_calendar::rewrite_date_value` — typing
    // a send the lowerer leaves alone is invariant 6 (silent NoMethodError).
    let zero = args.is_empty();
    let at_most_one_int = args.len() <= 1 && args.first().map(|a| int_shift(a.ty.as_ref())).unwrap_or(true);
    Some(match method.as_str() {
        // Stdlib month shift stays on Date (Spinel implements >> / <<).
        // `Date >> Untyped` stays gradual — same bar as `+` (operand may
        // not be an Integer; claiming Date would green-light Date-only
        // follow-ups after a send that can TypeError).
        ">>" | "<<" if args.len() == 1 => match args[0].ty.as_ref() {
            Some(Ty::Untyped) => Ty::Untyped,
            Some(Ty::Int) | Some(Ty::Var { .. }) | None => date(),
            _ => return None,
        },
        "+" | "-" if args.len() == 1 && crate::lower::time_calendar::date_calendar_duration(&args[0]).is_some() => date(),
        // `Date + Integer` → Date. `Date + Untyped` stays gradual: the
        // operand might not be an Integer day shift, and Spinel has no `+`.
        "+" if args.len() == 1 => match args[0].ty.as_ref() {
            Some(Ty::Untyped) => Ty::Untyped,
            Some(Ty::Int) | Some(Ty::Var { .. }) | None => date(),
            _ => return None,
        },
        // `Date - Integer` → Date; `Date - Date` → a Rational day count
        // we do not model structurally (gradual, like Time − Time).
        // `Date - Untyped` stays gradual for the same reason as `+`.
        "-" if args.len() == 1 => match args[0].ty.as_ref() {
            Some(Ty::Date) | Some(Ty::Untyped) => Ty::Untyped,
            Some(Ty::Int) | Some(Ty::Var { .. }) | None => date(),
            _ => return None,
        },
        "to_date" if zero => date(),
        // ActiveSupport calendar that preserves a date-only value.
        "beginning_of_week" | "end_of_week" | "at_beginning_of_week" | "at_end_of_week"
            if zero || matches!(args, [day] if crate::lower::time_calendar::week_start_wday(day).is_some()) =>
        {
            date()
        }
        "yesterday" | "tomorrow" | "next_week" | "prev_week" | "last_week"
        | "last_month" | "last_year"
        | "beginning_of_month" | "end_of_month" | "at_beginning_of_month" | "at_end_of_month"
        | "beginning_of_year" | "end_of_year" | "at_beginning_of_year" | "at_end_of_year"
        | "beginning_of_quarter" | "end_of_quarter" | "at_beginning_of_quarter" | "at_end_of_quarter"
        | "next_quarter" | "prev_quarter" | "last_quarter" | "monday" | "sunday"
        | "next_weekday" | "prev_weekday" | "last_weekday"
            if zero =>
        {
            date()
        }
        "prev_day" | "next_day" | "days_ago" | "days_since" | "weeks_ago" | "weeks_since"
        | "next_month" | "prev_month" | "months_ago" | "months_since"
        | "next_year" | "prev_year" | "years_ago" | "years_since"
            if at_most_one_int =>
        {
            date()
        }
        // Date → time-of-day / zone conversions (Rails returns TimeWithZone).
        // `after?` / `before?` stay unmodeled until runtime + lowering
        // exist (invariant 6), and so do the `to_fs` formats
        // `lower::time_current` does not read.
        "to_time" | "beginning_of_day" | "end_of_day" | "midnight" | "at_midnight"
        | "at_beginning_of_day" | "at_end_of_day" | "noon" | "at_noon" | "middle_of_day"
        | "at_middle_of_day" if zero => time(),
        "in_time_zone" if args.len() <= 1 && zone_arg(args.first()) => time(),
        // Midnight and the seconds or Duration given (`lower::duration::ground_ago_and_since`).
        "ago" | "since" | "in" if args.len() == 1 => time(),
        // `all_day` is a Time range (day edges); month/week/year stay Date.
        "all_day" if zero => Ty::Class {
            id: ClassId(Symbol::from("Range")),
            args: vec![time()].into(),
        },
        "advance" | "change" | "next_occurring" | "prev_occurring"
            if crate::lower::time_calendar::date_options_answered(method.as_str(), args) => date(),
        "quarter" if zero => Ty::Int,
        "all_week" | "all_month" | "all_quarter" | "all_year" if zero => Ty::Class {
            id: ClassId(Symbol::from("Range")),
            args: vec![date()].into(),
        },
        "year" | "month" | "mon" | "day" | "mday" | "wday" | "yday" | "cweek" | "cwyear" | "cwday" if zero => Ty::Int,
        "<=>" if args.len() == 1 => Ty::Int,
        "iso8601" | "xmlschema" | "to_s" | "strftime" | "inspect" => Ty::Str,
        "to_fs" | "to_formatted_s" if crate::lower::time_current::date_format_answered(args) => Ty::Str,
        // `between?` / `after?` / `before?` stay
        // unmodeled until runtime + lowering exist (invariant 6).
        "<" | ">" | "<=" | ">=" if args.len() == 1 => Ty::Bool,
        "leap?"
        | "past?" | "future?" | "today?" | "yesterday?" | "tomorrow?"
        | "monday?" | "tuesday?" | "wednesday?" | "thursday?" | "friday?"
        | "saturday?" | "sunday?" | "on_weekend?" | "on_weekday?"
            if zero =>
        {
            Ty::Bool
        }
        _ => return None,
    })
}

/// `Array#intersection` / `difference` / `union`. `None` for an operand not known to be an Array.
fn set_operation(method: &Symbol, args: &[crate::expr::Expr], elem: &Ty) -> Option<Ty> {
    if !matches!(method.as_str(), "intersection" | "difference" | "union") {
        return None;
    }
    let mut kept = elem.clone();
    // The elements of a splat are the lists, or no lists at all.
    if args.iter().any(|arg| matches!(&*arg.node, ExprNode::Splat { .. })) {
        return None;
    }
    for arg in args {
        let other = match arg.ty.as_ref().unwrap_or(&Ty::Untyped) {
            Ty::Array { elem } => (**elem).clone(),
            Ty::Relation { of } => Ty::Class { id: of.clone(), args: vec![].into() },
            // A parameter no call types.
            Ty::Untyped | Ty::Var { .. } => Ty::Untyped,
            _ => return None,
        };
        if method.as_str() == "union" {
            // An empty literal's element is not known, and it gives none.
            kept = if matches!(kept, Ty::Var { .. } | Ty::Bottom) { other } else if matches!(other, Ty::Var { .. } | Ty::Bottom) { kept } else { union_of(kept, other) };
        }
    }
    Some(Ty::Array { elem: std::sync::Arc::new(kept) })
}

/// `Time#clamp` / `Date#clamp`: Comparable's, between two of the receiver's own kind or in a range of them.
fn clamped(own: &Ty, args: &[crate::expr::Expr]) -> bool {
    let like = |e: &crate::expr::Expr| {
        e.ty.as_ref().is_none_or(|t| {
            t == own
                || matches!(t, Ty::Untyped | Ty::Var { .. })
                // What `1.day.ago` is typed as.
                || *own == Ty::Time && matches!(t, Ty::Class { id, .. } if matches!(id.0.as_str(), "Time" | "ActiveSupport::TimeWithZone"))
        })
    };
    match args {
        [lo, hi] => like(lo) && like(hi),
        // Not an exclusive one: `clamp` raises for it.
        [range] => matches!(&*range.node, ExprNode::Range { begin, end, exclusive: false }
            if (begin.is_some() || end.is_some()) && begin.iter().chain(end).all(like)),
        _ => false,
    }
}

/// `Array#[]` / `slice` return a *sub-array* (`Array<elem> | Nil`) when
/// indexed by a `Range` or a `(start, length)` pair, but a single
/// *element* (`elem | Nil`) for a lone integer. `array_method` sees only
/// the method name, so the argument shape is read here — otherwise
/// `comment.split[0..10].join(' ')` mistypes the slice as `Str | Nil`
/// and `.join` fails to dispatch. `None` for every other call.
fn sub_array_slice(method: &Symbol, args: &[crate::expr::Expr], elem: &Ty) -> Option<Ty> {
    if !matches!(method.as_str(), "[]" | "slice") {
        return None;
    }
    let range_index = args.len() == 1
        && matches!(
            args[0].ty.as_ref(),
            Some(Ty::Class { id, .. }) if id.0.as_str() == "Range"
        );
    (range_index || args.len() == 2).then(|| Ty::Union {
        variants: vec![Ty::Array { elem: std::sync::Arc::new(elem.clone()) }, Ty::Nil].into(),
    })
}

/// `create` / `create!` given one Array (of attribute Hashes): Rails creates
/// one record per Hash and answers the Array of them, on the class and on a
/// relation alike (Persistence::ClassMethods#create!, Relation#create!:
/// `attributes.collect { |attr| create!(attr, &block) }`).
/// `lower::create_rows` rewrites the call to that `map`.
pub(crate) fn creates_rows(method: &Symbol, args: &[crate::expr::Expr]) -> bool {
    matches!(method.as_str(), "create" | "create!")
        && matches!(args, [rows] if matches!(rows.ty, Some(Ty::Array { .. })))
}

/// `first(n)` / `last(n)` — the counted form. Ruby's `Array#first(n)`,
/// Rails' `Relation#last(n)` and `Model.first(n)` all answer an Array of
/// up to n elements, where the bare form answers one element or nil.
/// The name and arity come from [`crate::catalog::counted_relation_terminal`],
/// which `scope_chain::counted_terminal` and
/// `relation_counted_terminal` read too. `take(n)` / `sample(n)` are
/// counted here only; the runtime does not rename them. This dispatch
/// does not see the block node, so a block is not part of the question
/// — the renamers pass it and then refuse.
pub(crate) fn counted_first_last(method: &Symbol, args: &[crate::expr::Expr]) -> bool {
    // `take(n)` / `sample(n)` answer an Array too. They are not the
    // relation rename: the runtime keeps those names. `first` / `last`
    // go through the shared predicate so the renamers cannot spell a
    // different arity.
    let [arg] = args else { return false };
    if !matches!(
        arg.ty.as_ref(),
        None | Some(Ty::Int) | Some(Ty::Untyped) | Some(Ty::Var { .. })
    ) {
        return false;
    }
    crate::catalog::counted_relation_terminal(method.as_str(), args.len(), false).is_some()
        || matches!(method.as_str(), "take" | "sample")
}

fn array_find(method: &Symbol, args: &[crate::expr::Expr], block_ret: Option<&Ty>) -> bool {
    // The name lowering gives one it knows by the type its argument had.
    if method.as_str() == "find_list" {
        return true;
    }
    method.as_str() == "find" && block_ret.is_none() && args.len() == 1
        && args[0].ty.as_ref().is_some_and(lists)
}

/// The type of a `find(ids)` known for a list's: typed again once the request's values are untyped, it stays one, until
/// its argument is known for one id.
pub(super) fn kept_list_find(expr: &mut crate::expr::Expr, ty: Ty) -> Ty {
    fn open(ty: &Ty) -> bool {
        match ty {
            Ty::Untyped | Ty::Var { .. } | Ty::Nil | Ty::Array { .. } => true,
            Ty::Union { variants } if variants.iter().all(open) => true,
            _ => is_request_row(ty),
        }
    }
    let ExprNode::Send { method, args, block: None, .. } = &*expr.node else { return ty };
    let [key] = args.as_slice() else { return ty };
    if method.as_str() != "find" {
        return ty;
    }
    let known = expr.cold().finds_a_list;
    let arg_open = key.ty.as_ref().is_none_or(open);
    match &ty {
        Ty::Array { elem } if matches!(**elem, Ty::Class { .. }) && key.ty.as_ref().is_some_and(lists) => {
            crate::expr::ExprCold::update(&mut expr.cold, |c| c.finds_a_list = true);
            ty
        }
        Ty::Class { .. } if known && arg_open => Ty::Array { elem: std::sync::Arc::new(ty) },
        Ty::Class { .. } => {
            crate::expr::ExprCold::update(&mut expr.cold, |c| c.finds_a_list = false);
            ty
        }
        _ => ty,
    }
}

/// An Array, or one that may be nil: `find(nil)` raises, so what is answered is the list's.
fn lists(ty: &Ty) -> bool {
    match ty {
        Ty::Array { .. } => true,
        Ty::Union { variants } => variants.iter().any(lists) && variants.iter().all(|v| matches!(v, Ty::Nil) || lists(v)),
        _ => false,
    }
}

/// Must match `lower::enumerable_ext::ground_indexed_pluck` — typing a
/// `pluck` the lowerer leaves alone is invariant 6 (silent NoMethodError).
pub(crate) fn indexed_pluck(method: &Symbol, elem: &Ty, args: &[crate::expr::Expr]) -> Option<Ty> {
    // Not any key expression: the lowerer copies the key into the `map`
    // block, so a computed key would run once per element.
    let [key] = args else { return None };
    if method.as_str() != "pluck"
        // Nor a row of the request: a Symbol does not read its Hash here.
        || is_request_row(elem)
        || !matches!(&*key.node, ExprNode::Lit { .. } | ExprNode::Var { .. })
    {
        return None;
    }
    let value = match elem {
        Ty::Hash { value, .. } if **value == Ty::Untyped => Ty::Untyped,
        Ty::Hash { value, .. } => super::union_of((**value).clone(), Ty::Nil),
        // A row of an Array of Arrays (`pairs.pluck(0)`): an Integer index, nil past its end.
        Ty::Array { elem } if matches!(key.ty, Some(Ty::Int)) || matches!(&*key.node, ExprNode::Lit { value: crate::expr::Literal::Int { .. } }) => {
            if **elem == Ty::Untyped { Ty::Untyped } else { super::union_of((**elem).clone(), Ty::Nil) }
        }
        // One whose columns differ (`where(…).pluck(:id, :book_id)`): the column's own type, where the index is written out.
        Ty::Tuple { elems } => match &*key.node {
            ExprNode::Lit { value: crate::expr::Literal::Int { value } } => {
                let at = if *value < 0 { *value + elems.len() as i64 } else { *value };
                usize::try_from(at).ok().and_then(|at| elems.get(at)).cloned().unwrap_or(Ty::Nil)
            }
            _ if matches!(key.ty, Some(Ty::Int)) => elems.iter().cloned().fold(Ty::Nil, super::union_of),
            _ => return None,
        },
        Ty::Untyped | Ty::Var { .. } => Ty::Untyped,
        // Not the nil of one: Rails' `pluck` raises on it, as `nil[key]` does.
        Ty::Union { variants } => variants
            .iter()
            .filter(|variant| !matches!(variant, Ty::Nil))
            .map(|variant| match indexed_pluck(method, variant, args)? {
                Ty::Array { elem } => Some((*elem).clone()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .reduce(super::union_of)?,
        _ => return None,
    };
    Some(Ty::Array { elem: std::sync::Arc::new(value) })
}

/// Is this array element type a model relation's element — a single
/// model class, or a union of model classes (a relation threaded
/// through a helper that several models share)? Used to gate the
/// ActiveRecord relation-builder surface in `array_method`.
fn is_model_relation_elem(elem: &Ty) -> bool {
    match elem {
        Ty::Class { .. } => true,
        Ty::Union { variants } => {
            !variants.is_empty()
                && variants.iter().all(|v| matches!(v, Ty::Class { .. }))
        }
        _ => false,
    }
}

/// Instantiate a Relation-context catalog [`ReturnKind`] against the
/// ARRAY representation of a relation (`Array<elem>`, the inline-chain
/// stand-in), where `elem` is the element model — or a union of models
/// for a helper-shared relation, which is why this takes the element
/// `Ty` rather than a `ClassId`. The receiver's representation is
/// preserved: builders (`RelationOfSelf`) stay `Array<elem>` here;
/// Relation-typed chains instantiate through
/// `crate::analyze::instantiate_return_kind` instead. `SelfOrNil` uses
/// `union_of`, not a literal `Union`, so a union element flattens
/// instead of nesting.
fn relation_return_on_array_repr(kind: crate::catalog::ReturnKind, elem: &Ty) -> Ty {
    use crate::catalog::ReturnKind;
    match kind {
        ReturnKind::SelfType => elem.clone(),
        ReturnKind::RelationOfSelf | ReturnKind::ArrayOfSelf => {
            Ty::Array { elem: std::sync::Arc::new(elem.clone()) }
        }
        ReturnKind::SelfOrNil => union_of(elem.clone(), Ty::Nil),
        ReturnKind::Int => Ty::Int,
        ReturnKind::IntOrNil => union_of(Ty::Int, Ty::Nil),
        ReturnKind::Bool => Ty::Bool,
        ReturnKind::BoolOrNil => union_of(Ty::Bool, Ty::Nil),
        ReturnKind::ArrayOfInt => Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        ReturnKind::ArrayOfUntyped => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
        ReturnKind::Untyped => Ty::Untyped,
        ReturnKind::ClassRef(path) => Ty::Class {
            id: crate::ident::ClassId(Symbol::from(path)),
            args: vec![].into(),
        },
        // Not declared by any Relation-context entry today; kept
        // total so a future entry can't panic this instantiation.
        ReturnKind::HashStrUntyped => Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(Ty::Untyped),
        },
        ReturnKind::ArrayOfSym => Ty::Array { elem: std::sync::Arc::new(Ty::Sym) },
        ReturnKind::Str => Ty::Str,
        ReturnKind::StrOrNil => union_of(Ty::Str, Ty::Nil),
    }
}

/// The non-nil half of an element type — what survives a `compact` /
/// `compact_blank`. Mirrors `lower::blank::non_nil`, which decides the
/// same question on the emit side; the two must not disagree.
fn non_nil_elem(elem: &Ty) -> Ty {
    match elem {
        Ty::Union { variants } => {
            let kept: Vec<Ty> =
                variants.iter().filter(|v| !matches!(v, Ty::Nil)).cloned().collect();
            match kept.len() {
                0 => Ty::Nil,
                1 => kept.into_iter().next().unwrap(),
                _ => Ty::Union { variants: kept.into() },
            }
        }
        other => other.clone(),
    }
}

pub(super) fn tuple_as_array(elems: &[Ty]) -> Ty {
    Ty::Array {
        elem: std::sync::Arc::new(elems.iter().cloned().reduce(union_of).unwrap_or(Ty::Untyped)),
    }
}

pub(super) fn array_method(method: &Symbol, elem: &Ty, block_ret: Option<&Ty>) -> Ty {
    // AR-specific dispatches go FIRST so they win over the generic
    // array methods that share a name (`find` on a relation raises, so
    // it returns Class; on a plain Array it returns `Union<elem, Nil>`).
    // A relation's element is a model class — or, for a helper that
    // takes relations of several models (`period(query)` called with
    // both `Story…` and `Comment…`), a union of model classes. Both
    // admit the relation-builder surface.
    if is_model_relation_elem(elem) {
        match method.as_str() {
            // Genuinely elem-dependent arms stay code — the catalog's
            // ReturnKind can't express their union-element cases
            // (refactor-plan 4.2 guidance).
            //
            // `relation.model` is the element model class. With a union
            // element it's ambiguous, so fall back to the gradual
            // escape (the common use is `query.model.table_name`).
            "model" => {
                return match elem {
                    Ty::Class { .. } => elem.clone(),
                    _ => Ty::Untyped,
                };
            }
            // `arel` on a single-model relation is intercepted by the
            // dispatch arm above (→ `Arel::SelectManager`) before
            // array_method runs; reaching here means a union element,
            // where the manager's model is ambiguous — gradual.
            "arel" => return Ty::Untyped,
            _ => {}
        }
        // Everything else resolves through the Relation-context
        // catalog (refactor-plan 4.2: the former string arms live in
        // AR_CATALOG; `relation_context_mirrors_send_rs_relation_branch`
        // pins the surface). The receiver here carries the ARRAY
        // representation — an inline `Model.where(...)` chain — so
        // builders (`RelationOfSelf`) preserve `Array<elem>`, and
        // terminals instantiate against the element exactly as the
        // arms did.
        if !(method.as_str() == "find" && block_ret.is_some())
            && let Some(entry) = crate::catalog::lookup(
                method.as_str(),
                crate::catalog::ReceiverContext::Relation,
            )
        {
            if let Some(kind) = entry.return_kind {
                return relation_return_on_array_repr(kind, elem);
            }
        }
    }
    // Block-returning transformations: output element type comes from
    // the block body when available (populated by the body-typer),
    // otherwise falls back to the input element type.
    let transformed_elem = || block_ret.cloned().unwrap_or_else(|| elem.clone());
    match method.as_str() {
        "length" | "size" | "count" => Ty::Int,
        // ActiveSupport's ordinal readers are `first`/`last`'s
        // neighbours in every way that matters here: an index read that
        // can miss. See `Array#third` in the CRuby overlay's
        // active_support_core_ext.rb.
        "first" | "last" | "second" | "third" | "fourth" | "fifth" | crate::emit::shared::core_calls::READ_OR_NIL => Ty::Union {
            variants: vec![elem.clone(), Ty::Nil].into(),
        },
        "[]" => Ty::Union {
            variants: vec![elem.clone(), Ty::Nil].into(),
        },
        // `map` / `collect` produce Array of the block's return type.
        "map" | "collect" | "map!" | "collect!" => {
            Ty::Array { elem: std::sync::Arc::new(transformed_elem()) }
        }
        "filter_map" => Ty::Array { elem: std::sync::Arc::new(non_nil_elem(&transformed_elem())) },
        "index_with" => Ty::Hash { key: std::sync::Arc::new(elem.clone()), value: std::sync::Arc::new(transformed_elem()) },
        // `flat_map` expects the block to return an Array, flattens by one.
        // Never fall back to the receiver's input `elem` when `block_ret` is
        // present (e.g. `Untyped` or `Union`): `keys.flat_map { |k| map[k] }`
        // yields elements of `map[k]`, not `String` keys.
        "flat_map" | "collect_concat" => match block_ret {
            Some(Ty::Array { elem: inner }) => Ty::Array { elem: inner.clone() },
            Some(Ty::Relation { of }) => Ty::Array {
                elem: std::sync::Arc::new(Ty::Class { id: of.clone(), args: vec![].into() }),
            },
            Some(Ty::Union { variants }) => {
                let mut flat: Vec<Ty> = Vec::new();
                for v in variants.iter() {
                    match v {
                        Ty::Array { elem: inner } => flat.push((**inner).clone()),
                        Ty::Relation { of } => flat.push(Ty::Class { id: of.clone(), args: vec![].into() }),
                        other => flat.push(other.clone()),
                    }
                }
                let elem_ty = flat.into_iter().reduce(union_of).unwrap_or(Ty::Untyped);
                Ty::Array { elem: std::sync::Arc::new(elem_ty) }
            }
            Some(other) => Ty::Array { elem: std::sync::Arc::new(other.clone()) },
            None => Ty::Array { elem: std::sync::Arc::new(elem.clone()) },
        },
        // `partition { … }` → `[matching, rest]`: two same-element
        // Arrays, so an Array of Array-of-elem. Rails' own
        // `users.partition(&:administrator?)` destructures it.
        "partition" => Ty::Array {
            elem: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(elem.clone()) }),
        },
        // `each_slice(n)` / `each_cons(n)` yield same-element sub-arrays
        // when chained as an enumerator (`ids.each_slice(500).flat_map
        // { |batch| … }`). With a block, MRI returns the receiver — not
        // the batch array — so keep the block form out of that branch.
        "each_slice" | "each_cons" => {
            if block_ret.is_some() {
                Ty::Array { elem: std::sync::Arc::new(elem.clone()) }
            } else {
                Ty::Array {
                    elem: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(elem.clone()) }),
                }
            }
        }
        // `each`, predicates, and shape-preserving transforms keep elem.
        // `flatten` (no depth): nested Arrays unwrap, and a Relation
        // element contributes its RECORDS — Ruby splices anything with
        // `to_ary`, which a Relation answers. lobsters' story page builds
        // `[@story, @story.merged_stories.….includes(:votes)].flatten`
        // and renders every element as a Story; left at the union, each
        // read off it (`ms.comments.build`) was gradual.
        "flatten" => Ty::Array { elem: std::sync::Arc::new(flatten_elem(elem)) },
        // Ruby's `grep`/`grep_v`: the matching elements, or what the block answers for each.
        "grep" | "grep_v" => Ty::Array { elem: std::sync::Arc::new(block_ret.cloned().unwrap_or_else(|| elem.clone())) },
        // ActiveSupport's `extract_options!` (`lower::enumerable_ext`): the trailing Hash it removes, or a new one.
        "extract_options!" => Ty::Hash { key: std::sync::Arc::new(Ty::Untyped), value: std::sync::Arc::new(Ty::Untyped) },
        // ActiveSupport's groupings (`lower::core_ext_calls`). Not the element's own type: a short group is filled with nil or the argument.
        // With a block it answers the padded list, not the groups.
        "in_groups_of" if block_ret.is_some() => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
        "in_groups" | "in_groups_of" => {
            Ty::Array { elem: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }) }
        }
        "split" => Ty::Array { elem: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(elem.clone()) }) },
        "each" | "reverse_each" | "select" | "filter" | "find_all" | "reject" | "shuffle"
        | "sort" | "sort_by" | "reverse" | "compact" | "uniq"
        // `drop`/`take` (and their block forms) return a same-element
        // sub-array — the tail of a splat destructuring (`a, *rest =`
        // desugars `rest` to `arr.drop(n)`) among other uses.
        | "drop" | "take" | "drop_while" | "take_while"
        // ActiveSupport's `without` / `excluding` — the receiver minus
        // the named elements — and `including`, the receiver plus
        // them; same-element either way.
        | "without" | "excluding" | "including" => {
            Ty::Array { elem: std::sync::Arc::new(elem.clone()) }
        }
        // ActiveSupport's `compact_blank` — `reject(&:blank?)`. Same
        // element type minus its nil half, which is precisely the
        // rewrite `lower::blank::try_rewrite_compact_blank` performs:
        // it re-stamps the receiver as `Array[non_nil(elem)]` and every
        // send READING that receiver keeps whatever the analyzer said
        // earlier. Without this arm the analyzer said nothing, so
        // campfire's `[ name, bio ].compact_blank.join(" - ")` reported
        // `no known method join on Array[Str]` — against a receiver the
        // lowering had just typed correctly.
        "compact_blank" | "compact_blank!" => {
            Ty::Array { elem: std::sync::Arc::new(non_nil_elem(elem)) }
        }
        // `delete(x)` returns the deleted element or nil.
        "delete" | "delete_at" => Ty::Union {
            variants: vec![elem.clone(), Ty::Nil].into(),
        },
        "pop" | "shift" | "sample" => Ty::Union {
            variants: vec![elem.clone(), Ty::Nil].into(),
        },
        "index" | "find_index" => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        // ActiveSupport's `deep_dup` copies the elements too; the shape
        // is the receiver's (`lower::symbolize_keys` grounds it).
        "dup" | "clone" | "deep_dup" => Ty::Array { elem: std::sync::Arc::new(elem.clone()) },
        // `clear` empties in place and returns SELF, so it keeps the
        // element type — the array is empty, not differently-typed.
        // Reached by `Resolv.clear_getaddresses_stubs` resetting the
        // mocha stub table (`lower::mocha`).
        "clear" => Ty::Array { elem: std::sync::Arc::new(elem.clone()) },
        // Array `+` (concat), `-` (set difference), `&` (set
        // intersection), and `|` (set union) preserve Array[elem].
        // `<<` mutates in place and returns self (the array). `concat` /
        // `push` / `unshift` / `prepend` / `append` likewise return the
        // modified array.
        "+" | "-" | "&" | "|" | "<<" | "concat" | "push" | "unshift" | "prepend"
        | "append" | crate::emit::shared::core_calls::APPEND_VALUE => {
            Ty::Array { elem: std::sync::Arc::new(elem.clone()) }
        }
        // Array `*` with an Int is array repetition (preserves Array[elem]);
        // with a Str it's `.join(sep)`, returning Str. The body-typer's
        // dispatch hands us the method name but not argument types, so
        // we can't distinguish here — the emitter's classifier handles
        // that branch using the operand `.ty` annotations. Returning
        // Array[elem] is the safe default (join→Str case is rare and the
        // result rarely chains into further array methods).
        "*" => Ty::Array { elem: std::sync::Arc::new(elem.clone()) },
        "any?" | "all?" | "none?" | "one?" | "empty?" | "include?" => Ty::Bool,
        // ActiveSupport `Enumerable#many?` — more than one element.
        "many?" => Ty::Bool,
        // Not the element type as-is: `[nil].sum` raises, and a non-numeric
        // `sum` needs an initial value this arm doesn't see.
        "sum" => match block_ret.unwrap_or(elem) {
            Ty::Int => Ty::Int,
            Ty::Float => Ty::Float,
            _ => Ty::Untyped,
        },
        "exclude?" | "intersect?" => Ty::Bool,
        // `Set` isn't parameterized, so the element type can't be carried.
        "to_set" => Ty::Class { id: ClassId(Symbol::from("Set")), args: vec![].into() },
        // `ids.lazy.filter_map { … }.first` stops at the first hit; the
        // lazy filters are registered on Enumerator::Lazy (stdlib.rs).
        "lazy" => Ty::Class { id: ClassId(Symbol::from("Enumerator::Lazy")), args: vec![].into() },
        // JSON serialization of a collection is a String whatever the
        // elements are.
        "to_json" => Ty::Str,
        // ActiveSupport `Array#as_json`: the JSON-primitive structure,
        // an Array of whatever each element serializes to.
        "as_json" => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
        "find" | "detect" => Ty::Union {
            variants: vec![elem.clone(), Ty::Nil].into(),
        },
        // Enumerable extrema return an element or nil (empty collection).
        "max" | "min" | "max_by" | "min_by" => Ty::Union {
            variants: vec![elem.clone(), Ty::Nil].into(),
        },
        // In-place / index-yielding transforms return the array itself.
        "each_with_index" | "keep_if" | "delete_if" | "select!" | "reject!" | "sort!"
        | "uniq!" | "compact!" | "reverse!" | "sort_by!" | "insert" => Ty::Array { elem: std::sync::Arc::new(elem.clone()) },
        // Not the receiver's elements: `map.with_index { }` builds from the block, the only enumerator its callers chain.
        "with_index" => Ty::Array { elem: std::sync::Arc::new(block_ret.cloned().unwrap_or_else(|| elem.clone())) },
        // `group_by`/`index_by` (ActiveSupport) force evaluation to a Hash.
        "group_by" => Ty::Hash {
            key: std::sync::Arc::new(Ty::Untyped),
            value: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(elem.clone()) }),
        },
        "index_by" => Ty::Hash {
            key: std::sync::Arc::new(Ty::Untyped),
            value: std::sync::Arc::new(elem.clone()),
        },
        // Not answered for an element that is no Array: Ruby raises TypeError on it.
        "transpose" => match transposed_elem(elem) {
            Some(cell) => {
                let row = Ty::Array { elem: std::sync::Arc::new(cell) };
                Ty::Array { elem: std::sync::Arc::new(row) }
            }
            None => unknown(),
        },
        "minmax" | "minmax_by" => Ty::Array { elem: std::sync::Arc::new(union_of(elem.clone(), Ty::Nil)) },
        "tally" => Ty::Hash { key: std::sync::Arc::new(elem.clone()), value: std::sync::Arc::new(Ty::Int) },
        // Fold/accumulate — result type depends on the block/seed (untracked).
        // `with_object` is the enumerator's `each_with_object` (`each_cons(2).with_object([])`).
        "inject" | "reduce" | "each_with_object" | "with_object" => Ty::Untyped,
        "to_sentence" => Ty::Str,
        // `Array#to_h { |elem| [k, v] }` — block returns a [k, v]
        // tuple; result is Hash<k, v>. We approximate as Hash<elem, elem>
        // when the block's tuple types aren't tracked at this layer;
        // refine when fixture demands richer tuple-element typing.
        // Not keyed by `elem` without a block: each element is the [key, value]
        // pair, and `h = h.sort_by { … }.to_h` nested the pair one level per round.
        "to_h" => match block_ret.or(Some(elem)) {
            Some(Ty::Tuple { elems }) if elems.len() == 2 => Ty::Hash {
                key: std::sync::Arc::new(elems[0].clone()),
                value: std::sync::Arc::new(elems[1].clone()),
            },
            Some(Ty::Array { elem: inner }) => Ty::Hash {
                key: std::sync::Arc::new((**inner).clone()),
                value: std::sync::Arc::new((**inner).clone()),
            },
            _ => Ty::Hash {
                key: std::sync::Arc::new(elem.clone()),
                value: std::sync::Arc::new(unknown()),
            },
        },
        "to_a" | "to_ary" | "entries" => Ty::Array { elem: std::sync::Arc::new(elem.clone()) },
        "join" => Ty::Str,
        // `[0, 0, 0].pack("CCC")` — binary packing (lobsters'
        // confidence_order byte strings).
        "pack" => Ty::Str,
        // `arr[i] = v` returns the assigned value in Ruby, but the value
        // type isn't available from the receiver alone and the result is
        // rarely chained. Return Nil to keep the expression's type known
        // (avoids a false "unresolved" when elem is a type variable),
        // mirroring the Hash `[]=` handling.
        "[]=" | "store" => Ty::Nil,
        _ => unknown(),
    }
}

/// The element of the rows `transpose` answers, from the element of the rows it reads.
fn transposed_elem(row: &Ty) -> Option<Ty> {
    match row {
        Ty::Array { elem } => Some((**elem).clone()),
        Ty::Tuple { elems } => elems.iter().cloned().reduce(union_of),
        Ty::Union { variants } => variants.iter().map(transposed_elem).collect::<Option<Vec<_>>>()?.into_iter().reduce(union_of),
        Ty::Untyped | Ty::Var { .. } => Some(Ty::Untyped),
        _ => None,
    }
}

/// Method dispatch for `Ty::Record` receivers — fixed-shape rows
/// (RBS record literals like `{action: Symbol, controller: Symbol,
/// path_params: Hash[String, String]}`). Bracket access with a
/// known Symbol/String literal key picks the matching field's type;
/// `length`/`size`/`empty?` work generically. Falls back through to
/// `hash_method` (treating the row as `Hash[Symbol|String, V_union]`)
/// for everything else, so dynamic-key access still types via the
/// value-union approximation.
pub(super) fn record_method(
    method: &Symbol,
    row: &crate::ty::Row,
    block_ret: Option<&Ty>,
    args: &[crate::expr::Expr],
) -> Ty {
    match method.as_str() {
        "[]" if args.len() == 1 => {
            // Literal-key bracket access → the field's exact type.
            // Non-literal keys fall through to the value-union form.
            if let crate::expr::ExprNode::Lit { value } = &*args[0].node {
                let key_str = match value {
                    crate::expr::Literal::Sym { value } => Some(value.clone()),
                    crate::expr::Literal::Str { value } => Some(Symbol::from(value.as_str())),
                    _ => None,
                };
                if let Some(k) = key_str {
                    if let Some(field_ty) = row.fields.get(&k) {
                        return field_ty.clone();
                    }
                }
            }
            // Unknown key → union of all field types + Nil. Folded
            // through union_many so duplicate field types collapse
            // (two Str columns must not yield `Str | Str | Nil`) and
            // union-typed fields flatten instead of nesting.
            let variants: Vec<Ty> = row
                .fields
                .values()
                .cloned()
                .chain(std::iter::once(Ty::Nil))
                .collect();
            union_many(variants)
        }
        "length" | "size" | "count" => Ty::Int,
        "empty?" | "any?" => Ty::Bool,
        "key?" | "has_key?" | "include?" | "member?" if args.len() == 1 => Ty::Bool,
        // Not with a block: `to_h { |k, v| [a, b] }` answers the pairs the block builds (`hash_method` below).
        "to_h" if args.is_empty() && block_ret.is_none() => Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(if row.fields.is_empty() {
                Ty::Untyped
            } else {
                union_many(row.fields.values().cloned().collect())
            }),
        },
        "keys" => Ty::Array { elem: std::sync::Arc::new(Ty::Sym) },
        _ => {
            let (key_ty, val_ty) = record_hash_kv(row);
            hash_method(method, &key_ty, &val_ty, block_ret, args)
        }
    }
}

fn record_hash_kv(row: &crate::ty::Row) -> (Ty, Ty) {
    let key_ty = Ty::Union { variants: vec![Ty::Sym, Ty::Str].into() };
    let val_ty = if row.fields.is_empty() {
        Ty::Untyped
    } else {
        union_many(row.fields.values().cloned().collect())
    };
    (key_ty, val_ty)
}

fn hash_like_kv(ty: &Ty) -> Option<(Ty, Ty)> {
    match ty {
        Ty::Hash { key, value } => Some(((**key).clone(), (**value).clone())),
        Ty::Record { row } => Some(record_hash_kv(row)),
        _ => None,
    }
}

fn to_h_pair_types(ty: &Ty) -> Option<(Ty, Ty)> {
    match ty {
        Ty::Tuple { elems } if elems.len() == 2 => Some((elems[0].clone(), elems[1].clone())),
        Ty::Array { elem } => Some(((**elem).clone(), (**elem).clone())),
        Ty::Untyped => Some((Ty::Untyped, Ty::Untyped)),
        Ty::Union { variants } if !variants.is_empty() => {
            let mut keys = Vec::with_capacity(variants.len());
            let mut vals = Vec::with_capacity(variants.len());
            for variant in variants.iter() {
                let (k, v) = to_h_pair_types(variant)?;
                keys.push(k);
                vals.push(v);
            }
            Some((union_many(keys), union_many(vals)))
        }
        _ => None,
    }
}

pub(super) fn hash_method(
    method: &Symbol,
    key: &Ty,
    value: &Ty,
    block_ret: Option<&Ty>,
    args: &[Expr],
) -> Ty {
    match method.as_str() {
        "[]" | crate::emit::shared::core_calls::READ_OR_NIL => Ty::Union { variants: vec![value.clone(), Ty::Nil].into() },
        // `h[k] = v` returns the assigned value in Ruby, but here we
        // can't tell the argument's type from just the receiver's
        // generic Value — and the result is rarely chained. Return
        // Nil to keep the expression's type known (avoids a false
        // "unresolved" diagnostic when the hash's Value itself is a
        // type variable).
        "[]=" | "store" => Ty::Nil,
        // `delete(k)` returns the removed value, or nil if not found.
        "delete" => Ty::Union { variants: vec![value.clone(), Ty::Nil].into() },
        "clear" => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        },
        "to_a" | "entries" => Ty::Array {
            elem: std::sync::Arc::new(Ty::Tuple { elems: vec![key.clone(), value.clone()].into() }),
        },
        "partition" => Ty::Array {
            elem: std::sync::Arc::new(Ty::Array {
                elem: std::sync::Arc::new(Ty::Tuple { elems: vec![key.clone(), value.clone()].into() }),
            }),
        },
        "dup" | "clone" | "deep_dup" => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        },
        // Predicate-form indexing tested by `key?` / `value?`.
        "value?" | "has_value?" | "member?" => Ty::Bool,
        // `flatten` takes the pairs apart, and with a depth over one the values as well.
        "flatten" if args.len() <= 1 => {
            let one = args.first().is_none_or(|a| matches!(&*a.node, ExprNode::Lit { value: crate::expr::Literal::Int { value: 1 } }));
            Ty::Array { elem: std::sync::Arc::new(if one { union_of(key.clone(), value.clone()) } else { Ty::Untyped }) }
        }
        "reverse_each" if block_ret.is_some() => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        },
        // `each` and similar return the receiver hash for chaining.
        "each" | "each_pair" => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        },
        "length" | "size" | "count" => Ty::Int,
        "values" => Ty::Array { elem: std::sync::Arc::new(value.clone()) },
        "empty?" | "any?" | "none?" | "all?" | "one?" | "key?" | "has_key?" | "include?" => Ty::Bool,
        "keys" => Ty::Array { elem: std::sync::Arc::new(key.clone()) },
        "key" => Ty::Union { variants: vec![key.clone(), Ty::Nil].into() },
        // `Hash#fetch(k, default)` answers `default` when the key is
        // missing, so the result is `value | typeof(default)` — a Nil
        // arm appears only when the default IS nil. Reading the
        // default is often the ONLY evidence about a key's shape:
        // campfire's `params.fetch(:user_ids, [])` is an Array, and
        // the params model types every value `Str` because
        // `Roundhouse::ParamValue` is not a type the analyzer carries
        // — the `[]` is the app's own statement of what that key
        // holds. Union dispatch then resolves
        // `…including(Current.user.id)`'s lowered `to_a` off the Array
        // arm and lets the Str arm decline, which is exactly right.
        //
        // This is the analyzer catching up to the emit, not diverging
        // from it: the rust fetch bridge already renders the two-arg
        // non-nil form as `.get(k).cloned().unwrap_or(default)` — a
        // `V`, not an `Option` (`emit/rust/expr/send/index.rs:414`).
        //
        // The one-arg form answers the value or raises `KeyError`, never
        // nil, so it is `value`, as `Array#fetch(i)` is its element (#1014:
        // a `value | Nil` made `RANKS.fetch(k) + 1` an incompatible_binop).
        // Each strict target's one-arg path raises on a missing key. A
        // block answers a miss with its value.
        "fetch" => match (args.len(), args.get(1).and_then(|a| a.ty.clone()), block_ret) {
            (1, _, None) => value.clone(),
            (1, _, Some(missed)) if !missed.is_open() => union_of(value.clone(), missed.clone()),
            (_, Some(default), _) if !default.is_open() => union_of(value.clone(), default),
            _ => Ty::Union { variants: vec![value.clone(), Ty::Nil].into() },
        },
        // The other Hash's (or Record's) entries join the receiver's:
        // `{}.merge(k => v)` has `v`s, which the empty literal alone does not say.
        "merge" => match (args, block_ret) {
            ([other], None) => match other.ty.as_ref().and_then(hash_like_kv) {
                Some((other_key, other_value)) => Ty::Hash {
                    key: std::sync::Arc::new(union_of(key.clone(), other_key)),
                    value: std::sync::Arc::new(union_of(value.clone(), other_value)),
                },
                None => Ty::Hash { key: std::sync::Arc::new(key.clone()), value: std::sync::Arc::new(value.clone()) },
            },
            _ => Ty::Hash { key: std::sync::Arc::new(key.clone()), value: std::sync::Arc::new(value.clone()) },
        },
        // The supported Rails subset is the one-argument, no-block form. The
        // mutating one answers the receiver, whose type it cannot widen: an
        // argument whose keys or values the receiver's type does not already
        // hold stays unresolved (refused in `analyze::body`).
        "deep_merge!" if args.len() == 1 && block_ret.is_none() => match args[0].ty.as_ref().and_then(hash_like_kv) {
            Some((other_key, other_value))
                if union_of(key.clone(), other_key.clone()) == *key && union_of(value.clone(), other_value.clone()) == *value =>
            {
                Ty::Hash { key: std::sync::Arc::new(key.clone()), value: std::sync::Arc::new(value.clone()) }
            }
            _ => unknown(),
        },
        "deep_merge" if args.len() == 1 && block_ret.is_none() => {
            match args[0].ty.as_ref().and_then(hash_like_kv) {
                Some((other_key, other_value)) => Ty::Hash {
                    key: std::sync::Arc::new(union_of(key.clone(), other_key)),
                    value: std::sync::Arc::new(union_of(value.clone(), other_value)),
                },
                None => unknown(),
            }
        }
        // `Hash#to_h` returns the receiver shape without a block; with a block,
        // each yielded entry maps to a `[k, v]` pair whose types determine the
        // resulting Hash's key and value types.
        "to_h" => match block_ret {
            None => Ty::Hash {
                key: std::sync::Arc::new(key.clone()),
                value: std::sync::Arc::new(value.clone()),
            },
            Some(ret) => match to_h_pair_types(ret) {
                Some((k, v)) => Ty::Hash {
                    key: std::sync::Arc::new(k),
                    value: std::sync::Arc::new(v),
                },
                None => Ty::Hash {
                    key: std::sync::Arc::new(unknown()),
                    value: std::sync::Arc::new(unknown()),
                },
            },
        },
        // `Hash#map` / `Hash#collect` returns an Array — block yields
        // (k, v) and returns some U; result is Array[U].
        "map" | "collect" => Ty::Array {
            elem: std::sync::Arc::new(block_ret.cloned().unwrap_or_else(unknown)),
        },
        // `transform_values { |v| ... }` → Hash[K, U] (the bang form
        // mutates in place but returns self — same resulting shape).
        "transform_values" | "transform_values!" => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(block_ret.cloned().unwrap_or_else(|| value.clone())),
        },
        // ActiveSupport key conversions: the same values under Symbol /
        // String keys (`params.permit(:x).to_h.symbolize_keys`).
        "symbolize_keys" | "deep_symbolize_keys" | "symbolize_keys!"
        | "deep_symbolize_keys!" => Ty::Hash {
            key: std::sync::Arc::new(Ty::Sym),
            value: std::sync::Arc::new(value.clone()),
        },
        "with_indifferent_access" if args.is_empty() => crate::analyze::indifferent::from(&Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        })
        .unwrap_or_else(unknown),
        "deep_stringify_keys" => crate::analyze::hash_keys::deep_stringify_keys(
            &Ty::Hash { key: std::sync::Arc::new(key.clone()), value: std::sync::Arc::new(value.clone()) },
            method,
            args,
        ).unwrap_or_else(unknown),
        "stringify_keys" | "stringify_keys!" | "deep_stringify_keys!" => Ty::Hash {
            key: std::sync::Arc::new(Ty::Str),
            value: std::sync::Arc::new(value.clone()),
        },
        // `transform_keys { |k| ... }` → Hash[U, V].
        "transform_keys" | "transform_keys!" => Ty::Hash {
            key: std::sync::Arc::new(block_ret.cloned().unwrap_or_else(|| key.clone())),
            value: std::sync::Arc::new(value.clone()),
        },
        // Subset selections keep the Hash shape. `except`/`slice`/
        // `without` drop or keep named keys; `select`/`filter`/`reject`/
        // `compact` filter by a block/value. ActiveSupport adds
        // `except`/`without`; Ruby 3.0+ has `except` natively.
        // ActiveSupport's default-filling merges (`with_defaults` is an
        // alias of `reverse_merge`) and ActionController::Parameters'
        // `to_unsafe_h` (the unfiltered hash) also keep the shape.
        // With keyword arguments `extract!` stays as written
        // (`lower::symbolize_keys`), so it is not answered as a Hash.
        "extract!" if args.iter().any(|a| matches!(&*a.node, ExprNode::KeywordSplat { .. } | ExprNode::Hash { kwargs: true, .. })) => unknown(),
        "except" | "except!" | "slice" | "slice!" | "without"
        | "select" | "filter" | "reject" | "compact" | "compact!"
        | "select!" | "filter!" | "reject!" | "keep_if" | "delete_if"
        | "merge!" | "update" | "with_defaults" | "with_defaults!"
        | "reverse_merge" | "reverse_merge!"
        // ActiveSupport's `compact_blank` — `reject(&:blank?)`, so the
        // same shape as the `compact` beside it.
        | "compact_blank" | "compact_blank!"
        // ActiveSupport's `extract!(*keys)`: the named pairs it removed,
        // a new Hash of the receiver's shape.
        | "extract!"
        | "to_unsafe_h" | "permit!" => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        },
        // `values_at`/`fetch_values(*keys)` → Array of the value type.
        "values_at" | "fetch_values" => Ty::Array { elem: std::sync::Arc::new(value.clone()) },
        // ActiveSupport `Hash#to_query` / `to_param` answers a String.
        // The shared runtime hosts the scalar form; nesting stays in
        // the ruby-family reopen.
        "to_query" | "to_param" => Ty::Str,
        // `sort`/`sort_by` evaluate the hash to a sorted Array of
        // `[key, value]` pairs (same element shape as `to_a`).
        "sort" | "sort_by" => Ty::Array {
            elem: std::sync::Arc::new(Ty::Tuple { elems: vec![key.clone(), value.clone()].into() }),
        },
        // `min_by`/`max_by`/`find`/`detect` yield (k, v) and return a
        // single `[key, value]` pair, or nil on an empty hash.
        "min_by" | "max_by" | "find" | "detect" => Ty::Union {
            variants: vec![
                Ty::Tuple { elems: vec![key.clone(), value.clone()].into() },
                Ty::Nil,
            ].into(),
        },
        // Not without a block, as the two below: the Enumerator it answers has no type here.
        "find_all" if block_ret.is_some() => Ty::Array {
            elem: std::sync::Arc::new(Ty::Tuple { elems: vec![key.clone(), value.clone()].into() }),
        },
        "minmax_by" if block_ret.is_some() => {
            let pair = Ty::Tuple { elems: vec![key.clone(), value.clone()].into() };
            Ty::Array { elem: std::sync::Arc::new(union_of(pair, Ty::Nil)) }
        }
        "group_by" if block_ret.is_some() => Ty::Hash {
            key: std::sync::Arc::new(Ty::Untyped),
            value: std::sync::Arc::new(Ty::Array {
                elem: std::sync::Arc::new(Ty::Tuple { elems: vec![key.clone(), value.clone()].into() }),
            }),
        },
        // `invert` swaps keys and values.
        "invert" => Ty::Hash {
            key: std::sync::Arc::new(value.clone()),
            value: std::sync::Arc::new(key.clone()),
        },
        // `flat_map` returns an Array (block return flattened by one);
        // we don't track the block's element type here.
        "flat_map" => Ty::Array { elem: std::sync::Arc::new(unknown()) },
        // Folds / aggregates whose result depends on the block or seed,
        // and nested `dig` access — gradual.
        "reduce" | "inject" | "each_with_object" | "sum" | "dig" => Ty::Untyped,
        // Shape-neutral iteration helpers that return self (the hash)
        // for chaining (`length`/`size`/`count` are Int, handled above).
        "each_value" | "each_key" | "each_with_index" => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        },
        // Rails strong-params: `params.expect(:id)` returns the
        // coerced value at that key. `params.require(:category)` and
        // `params.permit(...)` return a `Parameters`-shaped sub-Hash
        // that the caller typically chains further (`.permit(...)`,
        // `.except(...)`, `.to_h`). Return the receiver's Hash type
        // so chained calls resolve through hash_method instead of
        // bottoming out at the value's type. `expect` keeps its
        // value-type return since it's the terminal form in the
        // current Rails 8 idiom (`params.expect(article: [...])` →
        // the permitted hash).
        "expect" => value.clone(),
        "require" | "permit" => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        },
        // ActiveSupport's Hash core_ext. The key-normalizing copies
        // (`symbolize_keys`, `with_indifferent_access`, ...) and
        // `to_query`/`to_param` are typed above; `to_xml` renders a
        // document.
        "to_xml" => Ty::Str,
        // `first` without a count is the first `[key, value]` pair (nil
        // when empty); with a count, an Array of pairs.
        "first" => {
            let pair = Ty::Tuple { elems: vec![key.clone(), value.clone()].into() };
            if args.is_empty() {
                Ty::Union { variants: vec![pair, Ty::Nil].into() }
            } else {
                Ty::Array { elem: std::sync::Arc::new(pair) }
            }
        }
        // The first key that maps to a value, or nil.
        "filter_map" => Ty::Array { elem: std::sync::Arc::new(block_ret.cloned().unwrap_or_else(unknown)) },
        // Strong-parameters `permit!` marks everything permitted.
        "to_hash" => Ty::Hash {
            key: std::sync::Arc::new(key.clone()),
            value: std::sync::Arc::new(value.clone()),
        },
        // JSON/string renderings of a Hash are Strings whatever the
        // value type — campfire's `Webhook#payload(message).to_json`
        // nests hashes three deep.
        "to_json" | "to_s" | "inspect" => Ty::Str,
        // ActiveSupport `Hash#as_json`: string keys, JSON-primitive values.
        "as_json" => Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) },
        _ => unknown(),
    }
}

/// The value a Jbuilder field write answers: its argument's type, or
/// `nil` for a bare `json.key` with nothing to write. A Var argument
/// (unresolved, reported at the argument itself) makes the value
/// gradual rather than a second "no known method" about the builder.
fn jbuilder_value(arg: Option<&crate::expr::Expr>) -> Ty {
    match arg.and_then(|a| a.ty.clone()) {
        None => Ty::Nil,
        Some(Ty::Var { .. }) => Ty::Untyped,
        Some(t) => t,
    }
}

/// Does String answer `method`? The table below is the authority — it
/// carries the ActiveSupport core_ext predicates (`present?`, `blank?`,
/// `in?`) as well as the core ones, and no class-registry entry does.
/// `lower::inquiry` asks before folding an unknown `foo?` into an
/// equality against the label; consulting the class registry instead
/// answered "String has no methods at all", and the pass rewrote
/// `notice.present?` to `notice == "present"`. A String also answers
/// every `universal_method`: without that, a String-typed `value.nil?`
/// became `value == "nil"`.
pub(crate) fn string_answers(method: &Symbol) -> bool {
    universal_method(method).is_some() || !matches!(str_method(method), Ty::Var { .. })
}

pub(super) fn str_method(method: &Symbol) -> Ty {
    // The mirrored kernel lives in `catalog::string_kernel`. This
    // ladder keeps every other String method.
    if let Some(ty) = crate::catalog::string_kernel::return_ty(method.as_str()) {
        return ty;
    }
    match method.as_str() {
        "bytesize" | "sum" => Ty::Int,
        "chomp" | "chop" | "reverse" | "to_s"
        | "capitalize" | "swapcase" | "squeeze" | "dup" | "clone"
        | "tr" | "tr_s" | "delete" | "gsub" | "sub" | "lstrip" | "rstrip"
        | "delete_prefix" | "delete_suffix"
        | "succ" | "next" | "swapcase!" | "+@" | "-@"
        // Encoding re-tags: same bytes, same Str. `force_encoding`
        // reaches every response body a Rails app reads back off the
        // wire — campfire's `Webhook#extract_text_from` is
        // `String.new(response.body).force_encoding("UTF-8")`, and
        // `Opengraph::Metadata::Fetching` writes the same line for
        // fxtwitter's encoding-less HTML.
        | "force_encoding" | "b" | "scrub" | "unicode_normalize"
        // Padding to a width: `severity.rjust(5)` is how Ruby's
        // `Logger::Formatter` right-aligns a level in its `%5s` field,
        // and the runtime's port spells it the same way (a `%` format
        // on a String is a shape the transpiled targets do not all
        // lower). Both answer a String whatever the width.
        | "rjust" | "ljust" | "center" => Ty::Str,
        "to_f" => Ty::Float,
        // bigdecimal/util's loose parse, which `lower::bigdecimal` spells through the runtime.
        "to_d" => Ty::Class { id: crate::ident::ClassId(Symbol::from("BigDecimal")), args: vec![].into() },
        "to_sym" | "intern" => Ty::Sym,
        // Case-insensitive comparison: `casecmp` returns -1/0/1 (Int),
        // `casecmp?` returns Bool.
        "casecmp" => Ty::Int,
        // Bang forms answer nil when nothing changed, so the value is `String?`.
        "gsub!" | "sub!" | "strip!" | "lstrip!" | "rstrip!" | "chomp!" | "chop!" | "squeeze!"
        | "downcase!" | "upcase!" | "capitalize!" | "slice!" | "tr!" | "delete!" | "squish!" => Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
        "casecmp?" => Ty::Bool,
        // `ord` → the codepoint of the first character.
        "ord" => Ty::Int,
        // `getbyte(i)` → the byte at `i`, nil past the end. Kept Int, as
        // `[]` below keeps Str: the readers index inside `bytesize` (the
        // verifier's constant-time `secure_compare`).
        "getbyte" => Ty::Int,
        // `setbyte(i, byte)` → the byte written (the CSRF token's XOR
        // writes over a copy, a byte at a time). Only the ruby family
        // and spinel run it: the strict targets refuse the call by name
        // (`report_ruby_only_sends`).
        "setbyte" => Ty::Int,
        // `byteslice(start, length)` — the bytes in that range, or nil
        // when `start` lies past the end. campfire truncates a SHA-256
        // hex digest to its first 32 bytes for a weak ETag.
        "byteslice" => Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
        // `=~` (regex-match operator, desugars to `str.=~(re)`) → the
        // match position or nil. `match` (below) is the MatchData form.
        "=~" => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        // `index`/`rindex` → the substring position or nil.
        "index" | "rindex" => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        "bytes" => Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        "chars" | "lines" | "split" | "scan" | "each_char" | "each_line" | "grapheme_clusters" => Ty::Array { elem: std::sync::Arc::new(Ty::Str) },
        // `String#count(chars)` — how many of the given characters occur.
        "count" => Ty::Int,
        // `String#ascii_only?`, `valid_encoding?` and
        // `unicode_normalized?`, and ActiveSupport's `exclude?` (the
        // negation of `include?`). A real String predicate must be known
        // here: the inquiry fold reads an unknown one as a StringInquirer
        // label, and `value.valid_encoding?` became
        // `value == "valid_encoding"`.
        "ascii_only?" | "valid_encoding?" | "unicode_normalized?" | "exclude?" => Ty::Bool,
        // `String#insert(index, str)` mutates and answers the receiver;
        // `to_str` is the implicit-conversion spelling of itself;
        // `encode` re-encodes; ActiveSupport's `first(n)` / `last(n)`
        // are the leading / trailing slice.
        "insert" | "to_str" | "encode" | "first" | "last" => Ty::Str,
        // The in-place forms answer the receiver, or nil when nothing
        // changed.
        // `String#unpack` decodes into an Array of whatever the
        // template names; `unpack1` its first element.
        "unpack" => Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) },
        "unpack1" => Ty::Untyped,
        "blank?" | "present?" | "match?" => Ty::Bool,
        // ActiveSupport `Object#presence_in(collection)` — the receiver
        // when the collection includes it, else nil. campfire's
        // `params.require(:user)[:role].presence_in(%w[ member
        // administrator ]) || "member"` whitelists a role.
        "presence_in" => Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
        // `String#match(regex)` returns MatchData or nil; we don't
        // model MatchData structurally so propagate Untyped (the
        // value is typically chained as `m[1]` which on Untyped
        // continues to flow gradually). `match` is also the regex
        // form of `=~` — same return shape.
        "match" => Ty::Untyped,
        // String slicing — `s[0, 4]`, `s[1..]`, `s[/regex/]` all
        // return String? (nil if out-of-range). Keep as Str for
        // simplicity; the nil-or-Str distinction can refine later.
        "[]" | "slice" => Ty::Str,
        // ActiveSupport's `inquiry` answers a StringInquirer — a String
        // subclass that exists only to host `method_missing` predicates.
        // Typed as the String it is, which is also what
        // `lower::inquiry` rewrites it to; without the entry the value
        // reads Untyped and that pass can't see a String receiver to
        // fold the predicate against.
        "inquiry" => Ty::Str,
        // Operators. `+` concats; `<<` mutates in place but still returns self.
        // `*` is repetition ("a" * 3); `%` is sprintf (returns Str). Comparisons
        // return Bool; `<=>` answers -1, 0 or 1.
        "+" | "<<" | "*" | "%" | "concat" | "prepend" | crate::emit::shared::core_calls::APPEND_VALUE => Ty::Str,
        "==" | "!=" | "<" | ">" | "<=" | ">=" | "eql?" | "equal?" => Ty::Bool,
        "<=>" => Ty::Int,
        // ActiveSupport String extensions. Pluralization/inflection
        // methods all return Str; comparison-style return Bool. Match
        // the surface of `ActiveSupport::Inflector` that real Rails
        // code reaches for in views and helpers.
        "pluralize" | "singularize" | "tableize" | "camelize" | "camelcase"
        | "underscore" | "dasherize" | "titleize" | "titlecase"
        | "upcase_first" | "downcase_first"
        | "humanize" | "demodulize" | "deconstantize" | "classify"
        | "foreign_key"
        | "parameterize" | "truncate" | "truncate_words" | "truncate_bytes"
        | "squish" | "remove" | "indent" | "strip_heredoc"
        | "html_safe" | "to_query" | "to_param" | "to" => Ty::Str,
        "at" | "from" => Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
        "constantize" | "safe_constantize" => Ty::Untyped,
        // JSON encoding is provided by the Ruby runtime; the other
        // ActiveSupport conversions need their own shared implementations.
        "to_json" => Ty::Str,
        // ActiveSupport boolean predicates (Object#blank? is universal
        // and lives there; String#starts_with? / ends_with? are
        // ActiveSupport's underscore-style aliases of start_with? /
        // end_with?).
        "starts_with?" | "ends_with?" | "html_safe?"
        | "acts_like?" | "in?" => Ty::Bool,
        _ => unknown(),
    }
}

/// True when `<=>`'s operand may be of another kind than the Integer,
/// String or Symbol receiver, so Ruby can answer nil: an operand known to
/// differ, or an untyped one (core RBS's `(untyped) -> Integer?`). An
/// operand not typed yet (`Var`) reads as like.
fn unlike_operand(recv: &Ty, operand: &crate::expr::Expr) -> bool {
    let Some(t) = operand.ty.as_ref() else { return false };
    match (recv, t) {
        (_, Ty::Var { .. }) => false,
        (Ty::Int, Ty::Int) | (Ty::Str, Ty::Str) | (Ty::Sym, Ty::Sym) => false,
        // A bare `Rational` constant types as the class too; `1 <=> Rational` is nil.
        (Ty::Int, Ty::Class { id, .. }) => {
            id.0.as_str() != "Rational" || operand.decisions & crate::expr::CLASS_OBJECT_VALUE != 0
        }
        _ => true,
    }
}

pub(super) fn sym_method(method: &Symbol) -> Ty {
    // Universal methods (`==`, `!=`, `to_s`, `inspect`, `class`, …)
    // resolve in `universal_method` before this is reached. Cover only
    // Sym-specific shapes here.
    match method.as_str() {
        "to_sym" => Ty::Sym,
        // `SERIALIZE_PROC = :as_pack.to_proc` (paquito's registry): a
        // constant holding it was a value with no inferred type, so
        // every read of it was "constant not supported".
        "to_proc" => Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from("Proc")), args: vec![].into() },
        "name" => Ty::Str,
        "length" | "size" => Ty::Int,
        "upcase" | "downcase" | "capitalize" | "swapcase" => Ty::Sym,
        "empty?" => Ty::Bool,
        // Symbol delegates string-ish matching to `to_s`: `match` →
        // MatchData|nil (Untyped, mirroring `String#match` — typically
        // chained as `m[1]`, gradual from there); `match?` the predicate
        // form; `=~` the match-position operator.
        "match" => Ty::Untyped,
        "match?" => Ty::Bool,
        "=~" => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        "<" | ">" | "<=" | ">=" => Ty::Bool,
        "<=>" => Ty::Int,
        // ActiveSupport `Object#presence_in(list)`: the receiver when the list holds it, else nil.
        "presence_in" => Ty::Union { variants: vec![Ty::Sym, Ty::Nil].into() },
        _ => unknown(),
    }
}

/// An Integer's arithmetic with a number of another kind takes that kind, as Ruby coerces it.
fn int_arithmetic(method: &Symbol, args: &[crate::expr::Expr]) -> Option<Ty> {
    let [other] = args else { return None };
    if !matches!(method.as_str(), "+" | "-" | "*" | "/" | "%" | "**") {
        return None;
    }
    let decimal = |t: &Ty| matches!(t, Ty::Class { id, .. } if matches!(id.0.as_str(), "BigDecimal" | "Rational"));
    let rational = |t: &Ty| matches!(t, Ty::Class { id, .. } if id.0.as_str() == "Rational");
    match other.ty.as_ref()? {
        // A Float or a Rational, by the exponent's value.
        other if method.as_str() == "**" && (rational(other) || matches!(other, Ty::Union { variants } if variants.iter().any(rational))) => Some(Ty::Untyped),
        Ty::Float => Some(Ty::Float),
        other if decimal(other) => Some(other.clone()),
        // nil raises, so only the numbers are left.
        Ty::Union { variants } => {
            let numbers: Vec<Ty> = variants.iter().filter(|v| !matches!(v, Ty::Nil)).cloned().collect();
            let known = numbers.iter().all(|v| matches!(v, Ty::Int | Ty::Float) || decimal(v));
            match numbers.as_slice() {
                [one] if known => Some(one.clone()),
                [_, _, ..] if known => Some(Ty::Union { variants: numbers.into() }),
                _ => None,
            }
        }
        _ => None,
    }
}

pub(super) fn int_method(method: &Symbol) -> Ty {
    match method.as_str() {
        "to_s" => Ty::Str,
        // `chr` → the single-character String for the codepoint (the
        // inverse of String#ord).
        "chr" => Ty::Str,
        "to_i" | "abs" | "succ" | "pred" => Ty::Int,
        // Integer rounding is identity-typed: `n.ceil` / `n.floor` /
        // `n.round` / `n.truncate` with no digits arg return an Integer
        // (`(count / per_page).ceil` → page count). Float has these too
        // (line below) — Int needs its own entry or the chain bottoms
        // out at Var.
        "round" | "ceil" | "floor" | "truncate" => Ty::Int,
        // Unary minus/plus: Ruby desugars `-n` to `n.-@`. Int stays Int.
        "-@" | "+@" => Ty::Int,
        "to_f" => Ty::Float,
        "to_d" => Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from("BigDecimal")), args: vec![].into() },
        "zero?" | "positive?" | "negative?" | "even?" | "odd?" => Ty::Bool,
        // Arithmetic: Int op Int → Int (we approximate Int/Float mixing here;
        // refine when a fixture demands it).
        "+" | "-" | "*" | "/" | "%" | "**" | "&" | "|" | "^" | "<<" | ">>" => Ty::Int,
        "==" | "!=" | "<" | ">" | "<=" | ">=" | "eql?" | "equal?" => Ty::Bool,
        // -1, 0 or 1 against an Integer; an operand of another kind is
        // read at the dispatch (`unlike_operand`).
        "<=>" => Ty::Int,
        // Bit access (`flags[0]`) returns the bit as Int; `times` returns
        // the receiver (Int) — `n.times { }` evaluates to `n`.
        "[]" | "times" | "clamp" | "div" | "modulo" | "gcd" | "lcm" | "pow" | "bit_length" => Ty::Int,
        "fdiv" => Ty::Float,
        "divmod" => Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        // Not the block form's receiver: the corpus chains these (`1.upto(5).map`), so the enumerator's values are what flows.
        "upto" | "downto" | "step" => Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        // ActiveSupport byte-size helpers — like the duration helpers,
        // they yield a Numeric-ish value we don't model structurally.
        "bytes" | "kilobytes" | "megabytes" | "gigabytes" | "terabytes"
        | "petabytes" | "exabytes" | "byte" | "kilobyte" | "megabyte"
        | "gigabyte" | "terabyte" | "petabyte" | "exabyte" => Ty::Untyped,
        // Integer's own protocol, which `Comparable`, `Numeric` and
        // `Integer` give it and which the table above left out.
        // `clamp` answers one of its bounds or the receiver: Integer for
        // Integer bounds, the common shape (`page.clamp(1, 100)`).
        "to_int" | "size" | "remainder" | "ceildiv" | "ord" | "magnitude" => Ty::Int,
        "between?" | "integer?" | "finite?" | "infinite?" | "nan?" | "allbits?"
        | "anybits?" | "nobits?" => Ty::Bool,
        "digits" => Ty::Array { elem: std::sync::Arc::new(Ty::Int) },
        "nonzero?" => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        // `upto` / `downto` / `step` return the receiver with a block and
        // an Enumerator without one; the two are not told apart here.
        // `to_c` builds a Complex, which the registry does not model.
        "to_r" | "rationalize" => Ty::Class { id: ClassId(Symbol::from("Rational")), args: vec![].into() },
        "to_c" | "coerce" => Ty::Untyped,
        // ActiveSupport Numeric duration helpers — `1.day`, `2.hours`,
        // `30.minutes`, etc. Each returns an ActiveSupport::Duration
        // instance; we don't model that structurally so propagate
        // gradual escape via Untyped (Duration supports arithmetic
        // with Time/Date that flows through Untyped chains).
        "second" | "seconds" | "minute" | "minutes" | "hour" | "hours"
        | "day" | "days" | "week" | "weeks" | "fortnight" | "fortnights"
        | "month" | "months" | "year" | "years" => Ty::Untyped,
        // `ago` / `from_now` / `since` / `until` produce a Time-ish
        // value; same propagation rationale.
        "ago" | "from_now" | "since" | "until" => Ty::Untyped,
        // ActiveSupport `Numeric#in_time_zone` — epoch seconds → Time.
        "in_time_zone" => Ty::Time,
        // Common Int formatters from ActiveSupport.
        "ordinalize" | "ordinal" => Ty::Str,
        "multiple_of?" => Ty::Bool,
        _ => unknown(),
    }
}

pub(super) fn bigdecimal() -> Ty {
    Ty::Class { id: crate::ident::ClassId(Symbol::from("BigDecimal")), args: vec![].into() }
}

pub(crate) fn is_bigdecimal(ty: &Ty) -> bool {
    matches!(ty, Ty::Class { id, .. } if id.0.as_str() == "BigDecimal")
}

/// The BigDecimal surface both the CRuby library and spinel's
/// `packages/bigdecimal` answer.
fn bigdecimal_method(method: &Symbol, args: &[crate::expr::Expr]) -> Option<Ty> {
    fn number(t: &Ty) -> bool {
        match t {
            Ty::Int | Ty::Float | Ty::Var { .. } | Ty::Untyped => true,
            Ty::Union { variants } => variants.iter().all(|v| matches!(v, Ty::Nil) || number(v)),
            t => is_bigdecimal(t),
        }
    }
    let numeric = |a: &crate::expr::Expr| a.ty.as_ref().is_none_or(number);
    let int = |a: &crate::expr::Expr| matches!(a.ty.as_ref(), None | Some(Ty::Int | Ty::Var { .. }));
    Some(match (method.as_str(), args) {
        ("+" | "-" | "*" | "/" | "%" | "modulo" | "remainder", [a]) if numeric(a) => bigdecimal(),
        // Not a Float power of a negative number, which raises.
        ("**" | "power", [n]) if int(n) => bigdecimal(),
        ("divmod", [a]) if numeric(a) => Ty::Tuple { elems: vec![Ty::Int, bigdecimal()].into() },
        ("<" | ">" | "<=" | ">=" | "==" | "!=", [a]) if numeric(a) => Ty::Bool,
        ("<=>", [a]) if numeric(a) => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        ("-@" | "+@" | "abs" | "to_d" | "frac" | "fix", []) => bigdecimal(),
        ("zero?" | "negative?" | "positive?" | "nan?" | "finite?", []) => Ty::Bool,
        ("nonzero?", []) => union_of(bigdecimal(), Ty::Nil),
        ("infinite?", []) => union_of(Ty::Int, Ty::Nil),
        ("precision" | "scale" | "exponent" | "sign", []) => Ty::Int,
        ("to_fs" | "to_formatted_s", args) if crate::lower::number_to_fs::is_number_to_fs(method, args) => Ty::Str,
        // Comparable's: `clamp` answers the receiver or the bound it fell past, which keeps that bound's own class
        ("between?", [lo, hi]) if numeric(lo) && numeric(hi) => Ty::Bool,
        ("clamp", [lo, hi]) if numeric(lo) && numeric(hi) => clamp_ty([lo, hi]),
        ("clamp", [range]) => match &*range.node {
            crate::expr::ExprNode::Range { begin: Some(lo), end: Some(hi), .. } if numeric(lo) && numeric(hi) => clamp_ty([lo, hi]),
            _ => return None,
        },
        ("to_f", []) => Ty::Float,
        ("to_i" | "to_int", []) => Ty::Int,
        ("to_s" | "inspect", []) => Ty::Str,
        ("to_s", [format]) if matches!(format.ty.as_ref(), None | Some(Ty::Str | Ty::Int | Ty::Var { .. })) => Ty::Str,
        ("round" | "floor" | "ceil" | "truncate", []) => Ty::Int,
        ("floor" | "ceil" | "truncate", [n]) if int(n) => bigdecimal(),
        // Not a BigDecimal for every digit count: `round(n)` answers an Integer below one digit, in CRuby and spinel alike.
        ("round", [n]) => match &*n.node {
            crate::expr::ExprNode::Lit { value: crate::expr::Literal::Int { value } } if *value >= 1 => bigdecimal(),
            crate::expr::ExprNode::Lit { value: crate::expr::Literal::Int { .. } } => Ty::Int,
            _ if int(n) => union_of(Ty::Int, bigdecimal()),
            _ => return None,
        },
        _ => return None,
    })
}

fn clamp_ty(bounds: [&crate::expr::Expr; 2]) -> Ty {
    bounds.iter().fold(bigdecimal(), |acc, b| match b.ty.clone() {
        Some(t) if !t.is_open() => super::union_of(acc, t),
        _ => acc,
    })
}

pub(super) fn float_method(method: &Symbol, args: &[crate::expr::Expr]) -> Ty {
    match method.as_str() {
        "to_s" | "inspect" => Ty::Str,
        "to_d" => bigdecimal(),
        "to_r" | "rationalize" => Ty::Class { id: ClassId(Symbol::from("Rational")), args: vec![].into() },
        "round" | "ceil" | "floor" | "truncate" => digits_rounding(args, Ty::Float),
        "to_i" | "to_int" => Ty::Int,
        "to_f" | "abs" | "fdiv" | "clamp" | "modulo" => Ty::Float,
        "div" => Ty::Int,
        "divmod" => Ty::Array { elem: std::sync::Arc::new(Ty::Float) },
        // Unary minus/plus: `-x` desugars to `x.-@`. Float stays Float.
        "-@" | "+@" => Ty::Float,
        "zero?" | "positive?" | "negative?" | "nan?" | "finite?" | "infinite?" => Ty::Bool,
        "nonzero?" => union_of(Ty::Float, Ty::Nil),
        // Float arithmetic stays Float (Float op Int is also Float).
        "+" | "-" | "*" | "/" | "%" | "**" => Ty::Float,
        "==" | "!=" | "<" | ">" | "<=" | ">=" | "eql?" | "equal?" => Ty::Bool,
        // nil when either side is NaN.
        "<=>" => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        _ => unknown(),
    }
}

/// CRuby picks `Float`'s and `Rational`'s `round`/`floor`/`ceil`/`truncate` class from the digits value: Integer for none or <= 0, the receiver's above.
fn digits_rounding(args: &[crate::expr::Expr], fraction: Ty) -> Ty {
    use crate::expr::{ExprNode, Literal};
    // A trailing `half:` keyword hash is the tie-break mode, not a digit count.
    let digits = match args {
        [rest @ .., last]
            if matches!(
                &*last.node,
                ExprNode::Hash { kwargs: true, .. }
                    | ExprNode::KeywordSplat { .. }
                    | ExprNode::ForwardKeywords
                    | ExprNode::ForwardKeywordsWithPairs { .. }
            ) =>
        {
            rest
        }
        all => all,
    };
    match digits {
        [] => Ty::Int,
        [n] => match &*n.node {
            ExprNode::Lit { value: Literal::Int { value } } if *value > 0 => fraction,
            ExprNode::Lit { value: Literal::Int { .. } } => Ty::Int,
            _ => Ty::Union { variants: vec![Ty::Int, fraction].into() },
        },
        _ => unknown(),
    }
}

#[cfg(test)]
mod float_rounding_tests {
    use super::*;

    // Types `src` with `x` bound to a Float and `n` to an Integer.
    fn ty_of(src: &str) -> Ty {
        let parsed = ruby_prism::parse(src.as_bytes());
        let program = parsed.node();
        let stmt = program.as_program_node().unwrap().statements().body().iter().next().unwrap();
        let mut expr = crate::ingest::expr::ingest_expr(&stmt, "probe.rb").unwrap();
        let classes = crate::det::HashMap::default();
        let mut ctx = super::super::Ctx::default();
        ctx.local_bindings.insert(Symbol::from("x"), Ty::Float);
        ctx.local_bindings.insert(Symbol::from("n"), Ty::Int);
        super::super::BodyTyper::new(&classes).analyze_expr(&mut expr, &ctx)
    }

    #[test]
    fn digits_literal_picks_float_or_integer_like_cruby() {
        for m in ["round", "floor", "ceil", "truncate"] {
            assert_eq!(ty_of(&format!("x.{m}")), Ty::Int, "{m}");
            assert_eq!(ty_of(&format!("x.{m}(0)")), Ty::Int, "{m}(0)");
            assert_eq!(ty_of(&format!("x.{m}(-1)")), Ty::Int, "{m}(-1)");
            assert_eq!(ty_of(&format!("x.{m}(2)")), Ty::Float, "{m}(2)");
        }
    }

    #[test]
    fn half_keyword_is_not_a_digit_count() {
        assert_eq!(ty_of("x.round(half: :even)"), Ty::Int);
        assert_eq!(ty_of("x.round(1, half: :even)"), Ty::Float);
        assert_eq!(ty_of("x.round(0, half: :up)"), Ty::Int);
    }

    #[test]
    fn non_literal_digits_is_either_class() {
        let either = Ty::Union { variants: vec![Ty::Int, Ty::Float].into() };
        assert_eq!(ty_of("x.round(n)"), either);
        assert_eq!(ty_of("x.round(n, half: :even)"), either);
        // Integer#round never answers a Float, whatever the digits.
        assert_eq!(ty_of("n.round(2)"), Ty::Int);
        assert_eq!(ty_of("n.round(-1)"), Ty::Int);
    }
}

/// Unwrap a method's stored type to the call-site result type. Two
/// registration styles coexist: the catalog stores return types
/// directly (`Article.find: Ty::Class("Article")`), while
/// `parse_app_signatures` stores full function types
/// (`Ty::Fn { ret: ..., .. }`). Dispatch wants the return-type form
/// in both cases.
/// `[]` harvests as `Array[Var]`, the same gradual answer as the
/// catalog `Array[Untyped]` seed. A caller learns nothing from the swap.
/// A real return (`7`, an `Array[Str]`) is not this.
fn gradual_array(ty: &Ty) -> bool {
    match ty {
        Ty::Untyped | Ty::Var { .. } => true,
        Ty::Array { elem } => matches!(elem.as_ref(), Ty::Untyped | Ty::Var { .. }),
        Ty::Fn(fn_ty) => gradual_array(&fn_ty.ret),
        _ => false,
    }
}

fn is_csv(ty: Option<&Ty>) -> bool {
    matches!(ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "CSV")
}

fn csv_class(name: &str) -> Ty {
    Ty::Class { id: ClassId(Symbol::from(name)), args: vec![].into() }
}

fn csv_field() -> Ty {
    Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }
}

/// What `CSV.parse(text, headers: true)` reads each line as: a Row under headers, and the list of its fields without. `None`
/// where the call does not say which, its options being handed on or `headers:` a value of its own.
fn csv_row(args: &[crate::expr::Expr]) -> Option<Ty> {
    use crate::expr::{ExprNode, Literal};
    let mut headers = false;
    let mut converted = false;
    for arg in args.iter().skip(1) {
        let ExprNode::Hash { entries, .. } = &*arg.node else {
            // `foreach`'s mode.
            if matches!(&*arg.node, ExprNode::Lit { .. }) {
                continue;
            }
            return None;
        };
        for (key, value) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else { return None };
            match (key.as_str(), &*value.node) {
                ("headers", ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } }) => headers = false,
                ("headers", ExprNode::Lit { .. } | ExprNode::Array { .. }) => headers = true,
                ("headers", _) => return None,
                ("converters" | "strip" | "nil_value" | "empty_value", _) => converted = true,
                _ => {}
            }
        }
    }
    Some(match (headers, converted) {
        (true, _) => csv_class("CSV::Row"),
        (false, true) => Ty::Array { elem: Ty::Untyped.into() },
        (false, false) => Ty::Array { elem: csv_field().into() },
    })
}

/// `Enumerable` itself, or a module that includes it, at any depth.
fn module_has_enumerable(classes: &crate::det::HashMap<ClassId, ClassInfo>, module: &ClassId, depth: usize) -> bool {
    module.0.as_str() == "Enumerable"
        || (depth < 16
            && classes.get(module).is_some_and(|m| m.includes.iter().any(|inner| module_has_enumerable(classes, inner, depth + 1))))
}

/// `Comparable` itself, or a module that includes it, up to 16 includes
/// deep. Each module is read once, so includes shared by several modules
/// cost no more than one visit.
fn module_has_comparable(classes: &crate::det::HashMap<ClassId, ClassInfo>, module: &ClassId) -> bool {
    let mut stack = vec![(module.clone(), 0usize)];
    let mut seen = crate::det::HashSet::default();
    while let Some((id, depth)) = stack.pop() {
        if id.0.as_str() == "Comparable" {
            return true;
        }
        if depth >= 16 || !seen.insert(id.clone()) {
            continue;
        }
        if let Some(m) = classes.get(&id) {
            stack.extend(m.includes.iter().map(|inner| (inner.clone(), depth + 1)));
        }
    }
    false
}

/// Comparable's methods that Spinel answers on an app class including it exactly as CRuby does
/// (`tests/stdlib_constant_execution.rs`).
pub(crate) const COMPARABLE_VIEW_METHODS: &[&str] = &["<", "<=", ">", ">="];

/// Enumerable's methods that Spinel answers on an app class including it exactly as CRuby does.
pub(crate) const ENUMERABLE_METHODS: &[&str] = &[
    "all?", "any?", "collect", "collect_concat", "compact", "count", "detect", "drop", "drop_while", "each_cons",
    "each_slice", "each_with_index", "each_with_object", "entries", "filter", "filter_map", "find", "find_all",
    "find_index", "first", "flat_map", "group_by", "include?", "inject", "map", "max", "max_by", "member?", "min",
    "min_by", "minmax", "none?", "one?", "partition", "reduce", "reject", "reverse_each", "select", "sort", "sort_by",
    "sum", "take", "take_while", "tally", "to_a", "uniq", "zip",
];

thread_local! {
    /// Set while a receiverless or `self.` call dispatches (`implicit_self_dispatch`).
    static IMPLICIT_SELF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f` with the dispatch it runs marked as a call on self.
pub(super) fn implicit_self_dispatch<T>(on_self: bool, f: impl FnOnce() -> T) -> T {
    let before = IMPLICIT_SELF.with(|c| c.replace(on_self));
    let out = f();
    IMPLICIT_SELF.with(|c| c.set(before));
    out
}

pub(super) fn unwrap_fn_ret(ty: &Ty) -> Ty {
    match ty {
        Ty::Fn(fn_ty) => (*fn_ty.ret).clone(),
        other => other.clone(),
    }
}

/// Methods available on every Ruby object. Resolved before per-type
/// dispatch so receiver type doesn't matter — `nil?` on a String, an
/// Int, a user class, even Nil itself all return Bool.
pub(super) fn universal_method(method: &Symbol) -> Option<Ty> {
    match method.as_str() {
        // Type predicates.
        "nil?" | "is_a?" | "kind_of?" | "instance_of?" | "respond_to?"
        | "frozen?" | "tainted?" | "untrusted?" => Some(Ty::Bool),
        // Value equality / comparison operators.
        "==" | "!=" | "eql?" | "equal?" => Some(Ty::Bool),
        // Boolean negation — Ruby's `!x` desugars to `x.!()` and is
        // also written as bare `!cond` (Send recv=None, method="!").
        // Universally returns Bool regardless of receiver.
        "!" => Some(Ty::Bool),
        // Kernel#block_given? — bare call inside any method body
        // (`yield x if block_given?` in the runtime's create/create!).
        "block_given?" => Some(Ty::Bool),
        // Kernel#caller_locations — the frames above the caller
        // (`Thread::Backtrace::Location`s, untyped here like
        // Exception#backtrace_locations).
        "caller_locations" => Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }),
        // `class` is receiver-aware and handled in `dispatch` itself
        // (preserves `Ty::Class { id }` so chained `obj.class.foo`
        // resolves against `id`'s registry entry).
        "hash" | "object_id" => Some(Ty::Int),
        "inspect" | "to_s" => Some(Ty::Str),
        // `raise` and `throw` are divergent — control transfers, the
        // call doesn't return a value. Surface them universally so a
        // bare `raise X, msg` Send (recv=None, method="raise") in any
        // method body resolves to a known type instead of falling
        // through dispatch to `Ty::Var`. Returning `Ty::Nil` here
        // matches `ExprNode::Raise`'s analyzer arm and is harmless
        // for callers (raise's "result" is never observed at run
        // time). Without this, methods that end with `raise ...`
        // harvest as `Ty::Var` and the dispatch registry never
        // learns their declared return type from the RBS contract.
        "raise" | "throw" => Some(Ty::Bottom),
        // `defined?(x)` — Ruby keyword ingested as a marker Send (recv:None,
        // method "defined?"). Returns a description String when the operand
        // is defined, else nil. Universal because the operand is arbitrary;
        // resolving it here keeps the common `defined?(local) && local`
        // partial-local guard off the unresolved-type ledger. (The view
        // lowerer later rewrites the marker to `!name.nil?` — emit unaffected.)
        "defined?" => Some(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }),
        // ActiveSupport's universal `try` / `try!` — call a method if
        // the receiver responds, else nil. Return type is opaque
        // (depends on the dispatched method); `Ty::Untyped` propagates
        // the gradual choice rather than bottoming out at Var.
        // Recognized universally because it's a Kernel-style addition
        // that applies to every object regardless of receiver type.
        "try" | "try!" => Some(Ty::Untyped),
        // Object#tap returns the receiver itself; the block's return
        // is ignored. Receiver-aware in spirit but `dispatch` already
        // handles the receiver outside of this universal table — we
        // return Untyped here as a no-worse-than-Var fallback that
        // doesn't pretend to know more than it does.
        "tap" | "itself" => Some(Ty::Untyped),
        // `Hash#dig` / `Array#dig` / `Object#dig` walks a nested
        // structure by keys/indices. Receiver-aware dispatch would
        // need the full structural shape; in practice it's used at
        // the boundary with deeply-nested untyped data (params,
        // JSON), where Untyped is the honest answer.
        "dig" => Some(Ty::Untyped),
        // `presence` and `present?` are ActiveSupport's
        // blank-aware predicates. `presence` returns the receiver or
        // nil; a typed receiver is answered `T?` before this table, so
        // Untyped is the answer only for an unknown one. `present?` /
        // `blank?` are universally Bool.
        "present?" | "blank?" => Some(Ty::Bool),
        "presence" => Some(Ty::Untyped),
        _ => None,
    }
}

pub(super) fn bool_method(method: &Symbol) -> Ty {
    match method.as_str() {
        // Unary `!` and bitwise/logical operators all produce Bool.
        "!" | "&" | "|" | "^" => Ty::Bool,
        "==" | "!=" | "eql?" | "equal?" => Ty::Bool,
        // `Object#<=>`: 0 for the same value, nil otherwise.
        "<=>" => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        "to_s" => Ty::Str,
        "inspect" => Ty::Str,
        _ => unknown(),
    }
}

/// The element type after a full `flatten`.
fn flatten_elem(t: &Ty) -> Ty {
    match t {
        Ty::Array { elem } => flatten_elem(elem),
        Ty::Relation { of } => Ty::Class { id: of.clone(), args: vec![].into() },
        Ty::Union { variants } => variants
            .iter()
            .map(flatten_elem)
            .fold(Ty::Bottom, union_of),
        other => other.clone(),
    }
}

/// How many levels a `flatten` / `flatten!` call unwraps, read off its
/// argument.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FlattenDepth {
    /// No argument, `nil`, or a negative literal: every level.
    All,
    /// A non-negative literal. `0` leaves the array as it is.
    Levels(usize),
    /// A depth only known at run time: any of the above.
    Unknown,
}

impl FlattenDepth {
    pub(super) fn of(args: &[Expr]) -> FlattenDepth {
        match args {
            [] => FlattenDepth::All,
            [depth] => match &*depth.node {
                ExprNode::Lit { value: crate::expr::Literal::Nil } => FlattenDepth::All,
                ExprNode::Lit { value: crate::expr::Literal::Int { value } } => {
                    usize::try_from(*value).map_or(FlattenDepth::All, FlattenDepth::Levels)
                }
                _ => FlattenDepth::Unknown,
            },
            _ => FlattenDepth::Unknown,
        }
    }

    /// The depth after the same call runs any number of times, as it can
    /// in a loop or a block: unwrapping every level or none is the same
    /// however often it repeats, any other fixed number of levels is not.
    pub(super) fn repeated(self) -> FlattenDepth {
        match self {
            FlattenDepth::All => FlattenDepth::All,
            FlattenDepth::Levels(0) => FlattenDepth::Levels(0),
            FlattenDepth::Levels(_) | FlattenDepth::Unknown => FlattenDepth::Unknown,
        }
    }
}

/// The element type of an Array of `elem` flattened to `depth`.
pub(super) fn flatten_to(elem: &Ty, depth: FlattenDepth) -> Ty {
    match depth {
        FlattenDepth::All => flatten_elem(elem),
        FlattenDepth::Levels(n) => flatten_levels(elem, n),
        // Every level Ruby could stop at, from none to all.
        FlattenDepth::Unknown => {
            let mut all = elem.clone();
            let mut level = elem.clone();
            while splices(&level) {
                level = flatten_levels(&level, 1);
                all = union_of(all, level.clone());
            }
            all
        }
    }
}

fn flatten_levels(t: &Ty, n: usize) -> Ty {
    if n == 0 {
        return t.clone();
    }
    match t {
        Ty::Array { elem } => flatten_levels(elem, n - 1),
        Ty::Relation { of } => Ty::Class { id: of.clone(), args: vec![].into() },
        Ty::Union { variants } => variants
            .iter()
            .map(|v| flatten_levels(v, n))
            .fold(Ty::Bottom, union_of),
        other => other.clone(),
    }
}

/// Whether flattening an element of type `t` one level changes it.
fn splices(t: &Ty) -> bool {
    match t {
        Ty::Array { .. } | Ty::Relation { .. } => true,
        Ty::Union { variants } => variants.iter().any(splices),
        _ => false,
    }
}

/// Ruby's own object protocol, answered for any receiver whose type
/// table has no entry for `method`.
///
/// Every object is a `Kernel`/`Object` and every class is a `Module`,
/// so the reflective surface (`instance_variable_get`,
/// `define_singleton_method`, `singleton_class`, `extend`) and
/// ActiveSupport's `Object` extensions (`in?`, `as_json`, `to_param`,
/// `instance_values`) exist on an `Integer`, a `Symbol`, a rescued
/// `StandardError` and an app model alike. The per-type tables model
/// what a type adds; none of them repeats what all of them inherit, so
/// a send that reaches the end of a table without a hit tries this one
/// before it is called unknown. Consulted AFTER the receiver's own
/// dispatch, so an app class that defines `send` or `in?` itself, or a
/// table that types `Symbol#in?` more precisely, wins.
pub(super) fn is_module_protocol(method: &Symbol) -> bool {
    matches!(method.as_str(),
        "define_method" | "alias_method" | "class_eval" | "class_exec" | "module_eval" | "module_exec"
        | "instance_method" | "public_instance_method" | "const_get" | "constants"
        | "class_variable_get" | "class_variable_set" | "class_variable_defined?"
        | "method_defined?" | "public_method_defined?" | "private_method_defined?"
        | "const_defined?" | "include?" | "instance_methods" | "public_instance_methods"
        | "private_instance_methods" | "remove_method" | "undef_method")
}

/// The Module protocol names that only read a class, which a strict emit has no class object to answer.
pub(crate) fn is_module_query(method: &Symbol) -> bool {
    matches!(method.as_str(),
        "const_defined?" | "const_get" | "constants" | "method_defined?" | "public_method_defined?"
        | "private_method_defined?" | "instance_method" | "public_instance_method" | "instance_methods"
        | "public_instance_methods" | "private_instance_methods" | "include?" | "class_variable_get"
        | "class_variable_defined?")
}

pub(super) fn object_protocol_method(
    recv_ty: Option<&Ty>,
    method: &Symbol,
    block_ret: Option<&Ty>,
    class_object: bool,
) -> Option<Ty> {
    // `include?` doubles as Enumerable/String membership — answer Bool even
    // without a proven Module receiver. Other Module-protocol names still
    // require a class/module object.
    if is_module_protocol(method) && !class_object && method.as_str() != "include?" {
        return None;
    }
    let sym_list = || Ty::Array { elem: std::sync::Arc::new(Ty::Sym) };
    let recv = || recv_ty.cloned().unwrap_or(Ty::Untyped);
    let block = || block_ret.filter(|t| !matches!(t, Ty::Var { .. })).cloned().unwrap_or(Ty::Untyped);
    Some(match method.as_str() {
        // Kernel / Object reflection.
        "instance_variable_get" | "instance_variable_set" | "method" | "instance_method"
        | "public_instance_method" | "const_get" | "class_variable_get" | "class_variable_set"
        | "enum_for" | "to_enum" => Ty::Untyped,
        "instance_variable_defined?" | "in?" | "method_defined?"
        | "public_method_defined?" | "private_method_defined?" | "const_defined?"
        | "class_variable_defined?" | "include?" => Ty::Bool,
        "instance_variables" | "methods" | "public_methods" | "private_methods"
        | "protected_methods" | "singleton_methods" | "instance_methods"
        | "public_instance_methods" | "private_instance_methods" | "constants" => sym_list(),
        "define_singleton_method" | "define_method" | "alias_method" => Ty::Sym,
        "singleton_class" => Ty::Class { id: ClassId(Symbol::from("Class")), args: vec![].into() },
        "extend" | "remove_method" | "undef_method" | "dup" | "clone" => recv(),
        "instance_eval" | "instance_exec" | "class_eval" | "class_exec" | "module_eval"
        | "module_exec" => block(),
        "display" => Ty::Nil,
        // ActiveSupport's Object extensions. `to_param` on Untyped (and
        // other non-nominal receivers) lowers to `ActiveSupport.to_param`
        // (runtime exists). A nominal class without a synthesized/
        // registered reader must hit the Object-extension refusal instead
        // of being answered here (see critic_admission Value.new.to_param).
        "to_json" | "to_yaml" => Ty::Str,
        "to_param" if !matches!(recv_ty, Some(Ty::Class { .. })) => Ty::Str,
        "===" | "!~" => Ty::Bool,
        "<=>" => Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
        // `nil` for two classes neither of which descends from the other.
        "<" | "<=" | ">" | ">=" if class_object => Ty::Union { variants: vec![Ty::Bool, Ty::Nil].into() },
        _ => return None,
    })
}

/// `ActionController::Parameters` read as the Hash it stands in for:
/// Symbol keys over param values (`String | Array | Parameters`), so
/// `params.fetch(:ids, [])`, `params.each { |k, v| }` and
/// `params.values` hand out the same element union `params[:k]` does.
pub(super) fn params_as_hash() -> Ty {
    Ty::Hash {
        key: std::sync::Arc::new(Ty::Sym),
        value: std::sync::Arc::new(crate::analyze::registry::controllers::param_value_ty(false)),
    }
}

/// The request-params value a nested read answers: a scalar, a hash or an array, whichever the request carried.
pub(crate) const PARAM_VALUE: &str = "Roundhouse::ParamValue";

pub(crate) fn is_param_value(ty: &Ty) -> bool {
    match ty {
        Ty::Class { id, .. } => id.0.as_str() == PARAM_VALUE,
        Ty::Union { variants } => {
            variants.iter().any(is_param_value) && variants.iter().all(|v| matches!(v, Ty::Nil) || is_param_value(v))
        }
        _ => false,
    }
}

/// A value of the request as one of a list: `is_param_value`, or `registry::controllers::param_value_ty` spelled out.
pub(crate) fn is_request_row(ty: &Ty) -> bool {
    let named = |ty: &Ty, name: &str| matches!(ty, Ty::Class { id, .. } if id.0.as_str() == name);
    let parameters = |ty: &Ty| is_param_value(ty) || named(ty, "ActionController::Parameters");
    match ty {
        Ty::Union { variants } => {
            variants.iter().any(parameters)
                && variants.iter().all(|v| parameters(v) || matches!(v, Ty::Str | Ty::Array { .. } | Ty::Nil | Ty::Untyped | Ty::Var { .. } | Ty::Bottom) || named(v, "ActionDispatch::Http::UploadedFile"))
        }
        ty => parameters(ty),
    }
}

/// `pluck` on a request's list, or on a list of its values: `lower::enumerable_ext` writes both as `pluck_param`.
fn param_pluck(args: &[crate::expr::Expr]) -> Ty {
    let value = Ty::Union { variants: vec![param_value_ty(), Ty::Nil].into() };
    let splat = args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. }));
    let elem = match args.len() {
        // How many keys a splat holds is known when it runs.
        _ if splat => Ty::Untyped,
        1 => value,
        _ => Ty::Array { elem: std::sync::Arc::new(value) },
    };
    Ty::Array { elem: std::sync::Arc::new(elem) }
}

pub(crate) fn param_value_ty() -> Ty {
    Ty::Class { id: crate::ident::ClassId(Symbol::from(PARAM_VALUE)), args: vec![].into() }
}

// Not `permit`/`to_unsafe_h`/`require`: ActionController::Parameters methods no ruby-family runtime Hash answers.
fn param_value_method(method: &Symbol, block_ret: Option<&Ty>) -> Option<Ty> {
    let pv = param_value_ty;
    let maybe_pv = || Ty::Union { variants: vec![pv(), Ty::Nil].into() };
    Some(match method.as_str() {
        "[]" | "dig" | "first" | "last" | "presence" => maybe_pv(),
        "fetch" | "[]=" => pv(),
        "key?" | "has_key?" | "include?" | "member?" | "present?" | "blank?" | "empty?" | "any?"
        | "all?" | "none?" | "nil?" | "is_a?" | "kind_of?" | "instance_of?" | "respond_to?" | "=="
        | "!=" | "===" | "equal?" | "eql?" => Ty::Bool,
        // Rails' `to_h` answers a Hash with indifferent access whatever the Parameters held.
        "to_h" | "to_unsafe_h" | "to_unsafe_hash" if block_ret.is_none() => crate::analyze::indifferent::of(pv()),
        "each" | "each_pair" | "each_value" | "each_key" | "each_with_index" | "reverse_each"
        | "select" | "filter" | "reject" | "compact" | "uniq" | "sort" | "sort_by" | "reverse"
        | "merge" | "except" | "slice" | "permit" | "permit!" | "require"
        | "with_defaults" | "with_defaults!" | "reverse_merge" | "reverse_merge!" | "to_h" | "to_unsafe_h" => pv(),
        "map" | "collect" | "flat_map" | "filter_map" => {
            Ty::Array { elem: std::sync::Arc::new(block_ret.cloned().unwrap_or(Ty::Untyped)) }
        }
        "map!" | "collect!" if block_ret.is_some() => Ty::Array { elem: std::sync::Arc::new(block_ret.cloned().unwrap_or(Ty::Untyped)) },
        "keys" => Ty::Array { elem: std::sync::Arc::new(Ty::Str) },
        "values" | "to_a" => Ty::Array { elem: std::sync::Arc::new(pv()) },
        "size" | "length" | "count" | "to_i" => Ty::Int,
        "to_f" => Ty::Float,
        // A String's or nil's, raising for another shape as Ruby does (`lower::bigdecimal`).
        "to_d" => Ty::Class { id: crate::ident::ClassId(Symbol::from("BigDecimal")), args: vec![].into() },
        "to_s" | "join" => Ty::Str,
        "to_sym" => Ty::Sym,
        "tap" | "dup" | "freeze" | "compact_blank" => pv(),
        // Not `select!`/`reject!`: Rails' Parameters answer themselves where the Hash emitted for them answers nil.
        "keep_if" | "delete_if" if block_ret.is_some() => pv(),
        "&" | "|" => Ty::Untyped,
        // Not an Array: a JSON body's number answers these too.
        "-" => Ty::Untyped,
        "between?" => Ty::Bool,
        // Not an uploaded file's `content_type` or `tempfile`: the part parsed here has a type Rails leaves nil, and no whole Tempfile.
        "original_filename" => Ty::Str,
        "!" => Ty::Bool,
        "inspect" | "to_json" => Ty::Str,
        _ => return None,
    })
}

