//! A scope or query method on an association read is typed as the target's relation: the lowering seeds it as
//! `Relation.new(Target).where(fk: owner.id)` (`scope_chain`'s association seed), as Rails' CollectionProxy is one.

use super::*;

impl<'a> BodyTyper<'a> {
    /// `owner.accounts.visible` → `Relation[Account]`, where dispatch answered the association's Array. A bare
    /// association read stays the loaded Array, and so does an owner the seed does not take.
    pub(super) fn association_scope_relation(&self, recv: &Expr, method: &Symbol, dispatched: &Ty) -> Option<Ty> {
        let Ty::Array { elem } = dispatched else { return None };
        let Ty::Class { id: target, .. } = &**elem else { return None };
        let Some(Ty::Array { elem: recv_elem }) = recv.ty.as_ref() else { return None };
        if **recv_elem != **elem || !self.is_relation_step(target, method) {
            return None;
        }
        self.seeded_has_many_read(recv, None).then(|| Ty::Relation { of: target.clone() })
    }

    /// A has_many read the seed takes (`owner.items`, or a bare `items` in the owner's own body): an owner it reads
    /// once, whose reader answers the loaded Array.
    pub(super) fn seeded_has_many_read(&self, read: &Expr, self_ty: Option<&Ty>) -> bool {
        let Some(Ty::Array { elem }) = read.ty.as_ref() else { return false };
        let ExprNode::Send { recv, args, block: None, method: assoc, .. } = &*read.node else { return false };
        if !args.is_empty() {
            return false;
        }
        let owner_ty = match recv {
            Some(owner) if matches!(&*owner.node, ExprNode::Ivar { .. } | ExprNode::Var { .. } | ExprNode::SelfRef)
                || crate::lower::scope_chain::owner_reads_once(owner) => owner.ty.as_ref(),
            Some(_) => return false,
            None => self_ty,
        };
        // A nilable owner (`Article.first`) reads its id as Rails' would, raising on nil.
        let owner_id = match owner_ty {
            Some(Ty::Class { id, .. }) => id,
            Some(Ty::Union { variants }) => match variants.iter().filter(|v| !matches!(v, Ty::Nil)).collect::<Vec<_>>().as_slice() {
                [Ty::Class { id, .. }] => id,
                _ => return false,
            },
            _ => return false,
        };
        self.reads_has_many(owner_id, assoc, elem)
    }

    /// [`Self::relation_argument`] on what the call is handed: either branch of a condition, each marked on its own.
    pub(super) fn mark_relation_argument(&self, arg: &mut Expr, ctx: &Ctx) -> Option<Result<Ty, ()>> {
        arg.decisions &= !crate::expr::RELATION_ARGUMENT;
        if let ExprNode::If { then_branch, else_branch, .. } = &mut *arg.node {
            let is_nil = |b: &Expr| {
                matches!(b.ty, Some(Ty::Nil))
                    || matches!(&*b.node, ExprNode::Lit { value: crate::expr::Literal::Nil })
            };
            let nil_branch = [is_nil(then_branch), is_nil(else_branch)];
            let branches = [then_branch, else_branch].map(|branch| {
                let answer = self.mark_relation_argument(branch, ctx);
                if let Some(Ok(rel)) = &answer {
                    branch.ty = Some(rel.clone());
                }
                answer.or_else(|| match &branch.ty {
                    Some(Ty::Relation { .. }) => Some(Ok(branch.ty.clone().unwrap())),
                    Some(Ty::Union { variants })
                        if variants.iter().all(|v| matches!(v, Ty::Relation { .. } | Ty::Nil))
                            && variants.iter().any(|v| matches!(v, Ty::Relation { .. })) =>
                    {
                        Some(Ok(branch.ty.clone().unwrap()))
                    }
                    _ => None,
                })
            });
            let nullable = |ty: Ty| match ty {
                Ty::Union { variants } if variants.contains(&Ty::Nil) => Ty::Union { variants },
                Ty::Union { variants } => {
                    let mut out = (*variants).clone();
                    out.push(Ty::Nil);
                    Ty::Union { variants: out.into() }
                }
                other => Ty::Union { variants: vec![other, Ty::Nil].into() },
            };
            fn sole_relation(t: &Ty) -> Option<&Ty> {
                match t {
                    Ty::Relation { .. } => Some(t),
                    Ty::Union { variants } => {
                        let rels: Vec<&Ty> =
                            variants.iter().filter(|v| !matches!(v, Ty::Nil)).collect();
                        match rels.as_slice() {
                            [r @ Ty::Relation { .. }] => Some(*r),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
            return match branches {
                [None, None] => None,
                [Some(Ok(one)), Some(Ok(other))] if one == other => Some(Ok(one)),
                [Some(Ok(rel)), None] if nil_branch[1] => Some(Ok(nullable(rel))),
                [None, Some(Ok(rel))] if nil_branch[0] => Some(Ok(nullable(rel))),
                [Some(Ok(one)), Some(Ok(other))] => match (sole_relation(&one), sole_relation(&other)) {
                    (Some(r1), Some(r2)) if r1 == r2 => Some(Ok(nullable(r1.clone()))),
                    _ => Some(Err(())),
                },
                _ => Some(Err(())),
            };
        }
        let answer = self.relation_argument(arg, ctx);
        if matches!(answer, Some(Ok(_))) {
            arg.decisions |= crate::expr::RELATION_ARGUMENT;
        }
        answer
    }

    /// An argument a relation parameter takes (`relation_params`): a has_many read, or a local this body last bound to
    /// one, is lowered to its relation. Other records of a model there are ones Rails' `where` would not answer either.
    pub(super) fn relation_argument(&self, arg: &Expr, ctx: &Ctx) -> Option<Result<Ty, ()>> {
        let is_model = |id: &ClassId| self.classes().get(id).is_some_and(|c| c.table.is_some() || c.active_record_model);
        let self_ty = if ctx.class_side { None } else { ctx.self_ty.as_ref() };
        let mut cur = arg;
        let mut steps: Vec<(&Symbol, bool)> = Vec::new();
        // Not a has_many read the seed takes (`Article.first.comments`): that one is handed over as its relation.
        while let ExprNode::Send { recv: Some(r), method, block, .. } = &*cur.node {
            if self.seeded_has_many_read(cur, self_ty) {
                break;
            }
            steps.push((method, block.is_some()));
            // Records an association read was loaded into (`comments.where(…).select { … }`) answer no `where` either.
            if self.seeded_has_many_read(r, self_ty) {
                let Some(Ty::Array { elem }) = r.ty.as_ref() else { break };
                let Ty::Class { id: target, .. } = &**elem else { break };
                if steps.iter().any(|(step, with_block)| *with_block || !self.is_relation_step(target, step)) {
                    return Some(Err(()));
                }
                break;
            }
            if let ExprNode::Const { path } = &*r.node {
                let model = ClassId(Symbol::from(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")));
                if is_model(&model) {
                    // `arel::RelationArgCalleeSlots` keeps it unloaded in this position.
                    let relation = !steps.iter().any(|(step, with_block)| *with_block || !self.is_relation_step(&model, step));
                    return Some(if relation { Ok(Ty::Relation { of: model }) } else { Err(()) });
                }
            }
            cur = r;
        }
        // The lowering follows an instance variable's writes, and refuses one it did not see bound to a relation.
        if let ExprNode::Ivar { .. } = &*arg.node
            && let Some(of) = records_or_relation(arg.ty.as_ref())
            && is_model(&of)
        {
            return Some(Ok(Ty::Relation { of }));
        }
        // What a helper that only hands its parameter on was handed is judged there: `narrowed(limited(library.loans))`.
        if let ExprNode::Send { recv, method, args, block: None, .. } = &*arg.node
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
            && self.relation_params.is_some_and(|params| (0..args.len()).any(|i| params.returns(method, i)))
        {
            return None;
        }
        let Some(Ty::Array { elem }) = arg.ty.as_ref() else {
            // A union holding records may be them at run time, and they answer no `where`.
            let records = matches!(arg.ty.as_ref(), Some(Ty::Union { variants }) if variants.iter().any(|v| matches!(v,
                Ty::Array { elem } if matches!(&**elem, Ty::Class { id, .. } if is_model(id)))));
            return records.then_some(Err(()));
        };
        let Ty::Class { id: target, .. } = &**elem else { return None };
        let seeded = match &*arg.node {
            ExprNode::Var { name, .. } => ctx.has_many_locals.contains_key(name),
            _ => self.seeded_has_many_read(arg, self_ty),
        };
        if seeded {
            return Some(Ok(Ty::Relation { of: target.clone() }));
        }
        // A read this rule cannot seed may be one `scope_chain::query_arguments` does (a concern's bare `tokens`).
        let loaded = match &*arg.node {
            ExprNode::Var { .. } | ExprNode::Array { .. } => true,
            ExprNode::Send { method, .. } => matches!(method.as_str(), "to_a" | "to_ary" | "entries" | "records" | "load"),
            _ => false,
        };
        (loaded && is_model(target)).then_some(Err(()))
    }

    /// The call whose every return is its relation argument or a chain on it answers that argument's relation.
    pub(super) fn returned_relation_argument(&self, method: &Symbol, args: &[Expr]) -> Option<Ty> {
        let params = self.relation_params?;
        args.iter().enumerate().find_map(|(i, a)| match a.ty.as_ref() {
            Some(rel @ Ty::Relation { .. }) if params.returns(method, i) => Some(rel.clone()),
            _ => None,
        })
    }

    /// The owner's has_many reader: one whose `<name>_loaded?` predicate is synthesized beside it, answering the
    /// target's Array, as `lower::assoc_loaded` recognizes it.
    fn reads_has_many(&self, owner: &ClassId, assoc: &Symbol, elem: &Ty) -> bool {
        let flat = Symbol::from(format!("{}_loaded?", assoc.as_str()));
        let mut current = Some(owner);
        for _ in 0..32 {
            let Some(cid) = current else { return false };
            let Some(cls) = self.classes().get(cid) else { return false };
            if cls.instance_methods.contains_key(&flat) {
                return matches!(cls.instance_methods.get(assoc), Some(Ty::Array { elem: e }) if **e == *elem);
            }
            current = cls.parent.as_ref();
        }
        false
    }

    /// A chain step that keeps a relation: a query method, or a class method of the element model answering one.
    fn is_relation_step(&self, target: &ClassId, method: &Symbol) -> bool {
        crate::lower::scope_chain::is_relation_chain_method(method.as_str())
            || method.as_str() == "all"
            // Not a scope that loads its records (`last(2)`): Rails answers that one's Array.
            || self.classes().get(target).is_some_and(|c| {
                !c.materializing_scopes.contains(method) && matches!(c.class_methods.get(method), Some(Ty::Array { .. } | Ty::Relation { .. }))
            })
    }
}

/// The model of a value that may be its loaded records, `Array[M]` alone or beside a relation of the same model.
fn records_or_relation(ty: Option<&Ty>) -> Option<ClassId> {
    let arms = match ty? {
        Ty::Union { variants } => &variants[..],
        one => std::slice::from_ref(one),
    };
    let mut model: Option<&ClassId> = None;
    let mut loaded = false;
    for arm in arms {
        let of = match arm {
            Ty::Relation { of } => of,
            Ty::Array { elem } => match &**elem {
                Ty::Class { id, .. } => {
                    loaded = true;
                    id
                }
                _ => return None,
            },
            _ => return None,
        };
        if model.is_some_and(|m| m != of) {
            return None;
        }
        model = Some(of);
    }
    model.filter(|_| loaded).cloned()
}
