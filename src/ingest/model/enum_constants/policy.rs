//! Invalidate symbolic enum inputs only after all source facts are collected.
//! This policy has no Prism dependencies and never evaluates application Ruby.

use super::{EnumConstant, EnumConstants, SourceFact, SurfaceUse, ValueContext};

impl EnumConstants {
    pub(in crate::ingest) fn finish(&mut self) {
        super::super::ConstTaint::close_aliases(&mut self.foreign_taint, &self.boot_aliases);
        let facts = std::mem::take(&mut self.facts);
        for fact in &facts {
            let SourceFact::Write(subject) = fact else {
                continue;
            };
            if let Some(name) = self.resolve_name(&subject.path, &subject.owners) {
                // A later qualified member write invalidates its canonical
                // owner; there is no separate assignment-count ledger.
                if let Some((owner, member)) = name.rsplit_once("::") {
                    if matches!(self.values.get(owner), Some(EnumConstant::Sorbet { members, .. })
                        if members.iter().any(|(name, _)| name.as_str() == member))
                    {
                        self.values
                            .insert(owner.to_string(), EnumConstant::Unsupported);
                    }
                }
                self.values.insert(name, EnumConstant::Unsupported);
            }
        }
        // Relative qualified reopens search lexically: `module Wrapper;
        // class Catalog::Rating` may reopen ::Catalog::Rating, not a class
        // beneath Wrapper. Refuse any enum touched through that mismatch.
        // Only enums can be refused, and reopens create none: scan them alone.
        let enums: Vec<String> = self
            .values
            .iter()
            .filter(|(_, v)| matches!(v, EnumConstant::Sorbet { .. }))
            .map(|(name, _)| name.clone())
            .collect();
        for fact in &facts {
            let SourceFact::Reopen { subject, collected } = fact else {
                continue;
            };
            if let Some(resolved) = self.resolve_name(&subject.path, &subject.owners) {
                if resolved == "T::Enum" {
                    self.values.insert(resolved, EnumConstant::Unsupported);
                    continue;
                }
                if resolved != *collected {
                    let prefixes = [format!("{resolved}::"), format!("{collected}::")];
                    for name in enums.iter().filter(|name| {
                        *name == &resolved
                            || *name == collected
                            || prefixes.iter().any(|prefix| name.starts_with(prefix))
                    }) {
                        self.values.insert(name.clone(), EnumConstant::Unsupported);
                    }
                }
            }
        }
        // An argument's consumer may itself be invalidated by a later fact.
        // Revisit all facts until no canonical enum is lost, including base
        // invalidation, rather than granting traversal-order exemptions.
        loop {
            let invalid_before = self
                .values
                .values()
                .filter(|v| matches!(v, EnumConstant::Unsupported))
                .count();
            // A namespace alias invalidates the Sorbet enums beneath it. Scan
            // only the enums (few), once per namespace per round: values gain
            // no new enum during a round, so a repeat use changes nothing.
            let enums: Vec<String> = self
                .values
                .iter()
                .filter(|(_, v)| matches!(v, EnumConstant::Sorbet { .. }))
                .map(|(name, _)| name.clone())
                .collect();
            let mut aliased = crate::det::HashSet::default();
            for fact in &facts {
                let SourceFact::Use { subject, context } = fact else {
                    continue;
                };
                if let Some(name) = self.resolve_name(&subject.path, &subject.owners) {
                    if self.harmless_use(&name, &subject.owners, context) {
                        continue;
                    }
                    if name == "T" || name == "T::Enum" {
                        self.values.insert(name, EnumConstant::Unsupported);
                        continue;
                    }
                    // A namespace alias exposes every enum beneath it, but must
                    // not change the existing literal-array mapping vocabulary.
                    if matches!(self.values.get(&name), Some(EnumConstant::Namespace)) {
                        if aliased.insert(name.clone()) {
                            let prefix = format!("{name}::");
                            for enum_name in enums.iter().filter(|e| e.starts_with(&prefix)) {
                                self.values
                                    .insert(enum_name.clone(), EnumConstant::Unsupported);
                            }
                        }
                        continue;
                    }
                    let owner =
                        if matches!(self.values.get(&name), Some(EnumConstant::Sorbet { .. })) {
                            name.as_str()
                        } else {
                            name.rsplit_once("::").map(|(owner, _)| owner).unwrap_or("")
                        };
                    if matches!(self.values.get(owner), Some(EnumConstant::Sorbet { .. })) {
                        self.values
                            .insert(owner.to_string(), EnumConstant::Unsupported);
                    }
                }
            }
            // A shadowed/replaced T OR T::Enum is not the assumed gem base.
            // Root qualification bypasses lexical shadows, but not replacement
            // of that root base. All declarations/writes are now complete.
            let invalid: Vec<_> = self
                .values
                .iter()
                .filter_map(|(name, value)| {
                    let EnumConstant::Sorbet { base, owners, .. } = value else {
                        return None;
                    };
                    let namespace = base.strip_suffix("::Enum").unwrap();
                    [namespace, base.as_str()]
                        .iter()
                        .any(|path| {
                            self.resolve_name(path, owners)
                                .is_none_or(|name| self.values.contains_key(&name))
                        })
                        .then(|| name.clone())
                })
                .collect();
            for name in invalid {
                self.values.insert(name, EnumConstant::Unsupported);
            }
            if self
                .values
                .values()
                .filter(|v| matches!(v, EnumConstant::Unsupported))
                .count()
                == invalid_before
            {
                break;
            }
        }
        // A later original-source snapshot adds mutation facts. Retain these
        // argument/consumer relationships so invalidation can propagate again.
        self.facts = facts;

        // Retain `guarded_sends` across `finish` calls so a later consumed
        // source that mutates, reflects on, or aliases a guard target
        // invalidates the owner during `validate_consumed_sources`. Settle
        // after `facts` so `namespace_chain_valid` sees every invalidation.
        let mut snapshot_tainted = self.snapshot_taint.clone();
        super::super::ConstTaint::close_aliases(&mut snapshot_tainted, &self.snapshot_aliases);
        let mut uncertain_owners = self.open_singletons.clone();
        uncertain_owners.extend(self.guarded_send_uncertain_owners.iter().cloned());
        super::super::ConstTaint::close_aliases(&mut uncertain_owners, &self.snapshot_aliases);
        let mut non_public_owners = self.non_public_owners.clone();
        super::super::ConstTaint::close_aliases(&mut non_public_owners, &self.snapshot_aliases);
        loop {
            let mut reflected_closed = self.reflected.clone();
            reflected_closed.extend(self.snapshot_reflected.iter().cloned());
            super::super::ConstTaint::close_aliases(&mut reflected_closed, &self.snapshot_aliases);
            let mut changed = false;
            for (owner, list, dispatch_method) in &self.guarded_sends {
                if !self.guard_list_is_safe(
                    owner,
                    list,
                    dispatch_method,
                    &snapshot_tainted,
                    &uncertain_owners,
                    &non_public_owners,
                    &reflected_closed,
                ) {
                    let last = owner.rsplit("::").next().unwrap_or(owner).to_string();
                    changed |= self.reflected.insert(last.clone());
                    changed |= self.snapshot_reflected.insert(last);
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn harmless_use(&self, name: &str, owners: &[String], usage: &SurfaceUse) -> bool {
        match usage {
            // Inheritance exposes constant objects through the subclass.
            // Only a canonical literal declaration needs the external base.
            SurfaceUse::EnumBase => name == "T::Enum",
            SurfaceUse::Inheritance => false,
            SurfaceUse::Reference(
                ValueContext::Discarded | ValueContext::Receiver | ValueContext::SerializedPair,
            ) => true,
            SurfaceUse::Reference(ValueContext::Argument {
                receiver: Some(receiver),
                method,
            }) => self
                .resolve_name(receiver, owners)
                .is_some_and(|receiver| self.is_sorbet_read(&receiver, method)),
            SurfaceUse::Reference(_) | SurfaceUse::Override => false,
            SurfaceUse::Call { method, result } => {
                let member_owner = name.rsplit_once("::").map(|(owner, _)| owner).unwrap_or("");
                let class_read = name == "T::Enum"
                    || matches!(self.values.get(name), Some(EnumConstant::Sorbet { .. }));
                if class_read
                    || matches!(
                        self.values.get(member_owner),
                        Some(EnumConstant::Sorbet { .. })
                    )
                {
                    self.is_sorbet_read(name, method)
                        && (!class_read
                            || matches!(
                                result,
                                ValueContext::Discarded
                                    | ValueContext::Receiver
                                    | ValueContext::SerializedPair
                            ))
                } else {
                    // No growing reflection/alias denylist: unknown namespace
                    // calls can expose their still-mutable constant children.
                    // Reject them, but leave existing literal-array inputs alone.
                    match method.as_str() {
                        "itself" | "freeze" => {
                            matches!(result, ValueContext::Discarded | ValueContext::Receiver)
                        }
                        "name" | "to_s" | "inspect" | "hash" | "frozen?" | "==" | "eql?"
                        | "equal?" => true,
                        _ => false,
                    }
                }
            }
        }
    }

    fn is_sorbet_read(&self, name: &str, method: &str) -> bool {
        if (name == "T::Enum" && !self.values.contains_key(name) && !self.values.contains_key("T"))
            || (matches!(self.values.get(name), Some(EnumConstant::Sorbet { .. }))
                && self.namespace_chain_valid(name))
        {
            return matches!(method, "values" | "deserialize" | "try_deserialize");
        }
        let Some((owner, member)) = name.rsplit_once("::") else {
            return false;
        };
        self.namespace_chain_valid(owner)
            && matches!(self.values.get(owner), Some(EnumConstant::Sorbet { members, .. })
            if members.iter().any(|(name, _)| name.as_str() == member))
            && matches!(
                method,
                "serialize" | "to_s" | "inspect" | "hash" | "==" | "eql?" | "equal?"
            )
    }
}

impl EnumConstants {
    /// Whether `owner::list`, the constant a `send(kind, …)` guard checks
    /// `kind` against, is the one list its single plain write folds to,
    /// unchanged anywhere, of immutable Symbols naming safe singleton methods
    /// defined directly on `owner` without aliases or open singleton mutations.
    /// String lists are rejected because `String#==` delegates to non-String
    /// objects (`==` / `to_str`) and mutable Strings can be mutated through
    /// aliases.
    fn guard_list_is_safe(
        &self,
        owner: &str,
        list: &str,
        dispatch_method: &str,
        snapshot_tainted: &crate::det::HashSet<String>,
        uncertain_owners: &crate::det::HashSet<String>,
        non_public_owners: &crate::det::HashSet<String>,
        reflected_closed: &crate::det::HashSet<String>,
    ) -> bool {
        use crate::expr::Literal;
        let name = format!("{owner}::{list}");
        const CORE_ANCESTORS: &[&str] = &["Object", "Module", "Class", "Kernel", "BasicObject"];
        const GUARD_PREDICATE_OWNERS: &[&str] = &["Array", "Enumerable", "Symbol"];
        if self.singletons_unknown
            || self.unknown_guarded_send_methods
            || self.guard_predicate_overridden
            || !self.namespace_chain_valid(&name)
            || self.write_counts.get(&name) != Some(&1)
            || self.foreign_taint.contains(list)
            || self.foreign_taint.contains(&name)
            || snapshot_tainted.contains(list)
            || snapshot_tainted.contains(&name)
            || CORE_ANCESTORS.iter().any(|c| reflected_closed.contains(*c) || uncertain_owners.contains(*c))
            || GUARD_PREDICATE_OWNERS.iter().any(|p| reflected_closed.contains(*p) || uncertain_owners.contains(*p))
            || owner.split("::").any(|segment| reflected_closed.contains(segment))
            || owner.split("::").any(|segment| uncertain_owners.contains(segment))
        {
            return false;
        }
        // If `owner` inherits from a superclass whose singleton methods are
        // reflected or uncertain, a target method invoking `super` could reach
        // reflection on `self`.
        let mut seen = crate::det::HashSet::default();
        let mut stack = vec![owner.to_string()];
        while let Some(current) = stack.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            let Some(supers) = self.parents.get(&current) else { continue };
            for base in supers {
                let resolved = self
                    .resolve_name(&base.path, &base.owners)
                    .unwrap_or_else(|| base.path.trim_start_matches("::").to_string());
                if resolved.split("::").any(|s| reflected_closed.contains(s) || uncertain_owners.contains(s)) {
                    return false;
                }
                stack.push(resolved);
            }
        }
        let Some(Some(table)) = self.owner_consts.get(owner) else { return false };
        if !table.frozen_lists.contains(list) {
            return false;
        }
        let Some(values) = table.lists.get(list) else { return false };
        // Close `owner`'s last segment across `snapshot_aliases` (plus
        // superclasses already verified above) when checking owner-scoped
        // singleton aliases.
        let mut owner_names = crate::det::HashSet::default();
        for seg in owner.split("::") {
            owner_names.insert(seg.to_string());
        }
        super::super::ConstTaint::close_aliases(&mut owner_names, &self.snapshot_aliases);
        // The selected dispatch method (`send`, `__send__`, or `public_send`)
        // must resolve to Ruby's built-in implementation rather than an override
        // or alias on `owner` (or any alias of `owner`).
        if self.uncertain_singleton_methods.contains(dispatch_method)
            || self.global_aliased_methods.contains(dispatch_method)
            || owner_names.iter().any(|o| {
                self.singleton_methods.contains(&(o.clone(), dispatch_method.to_string()))
                    || self.singleton_aliased_methods.contains(&(o.clone(), dispatch_method.to_string()))
            })
        {
            return false;
        }
        let is_public_send = dispatch_method == "public_send";
        if is_public_send
            && (self.unknown_non_public_methods
                || owner_names.iter().any(|o| non_public_owners.contains(o))
                || self.global_non_public_methods.contains(dispatch_method)
                || owner_names
                    .iter()
                    .any(|o| self.non_public_singleton_methods.contains(&(o.clone(), dispatch_method.to_string()))))
        {
            return false;
        }
        values.iter().all(|value| match value {
            // Only immutable Symbols guarantee dispatch identity: `Symbol#==`
            // matches only the identical Symbol (immune to `DispatchName#==`/
            // `#to_str` spoofing and aliased String mutation). Each target must
            // also be an unaliased plain singleton method of `owner`, and
            // proven public when invoked via `public_send`.
            Literal::Sym { value } => {
                let name = value.as_str();
                let key = (owner.to_string(), value.to_string());
                let public_ok = !is_public_send
                    || (!self.global_non_public_methods.contains(name)
                        && !owner_names
                            .iter()
                            .any(|o| self.non_public_singleton_methods.contains(&(o.clone(), value.to_string()))));
                super::super::guarded_send_name_is_safe(name)
                    && public_ok
                    && self.full_singleton_methods.contains(&key)
                    && !self.unsafe_singleton_methods.contains(&key)
                    && !self.uncertain_singleton_methods.contains(name)
                    && !self.global_aliased_methods.contains(name)
                    && !owner_names
                        .iter()
                        .any(|o| self.singleton_aliased_methods.contains(&(o.clone(), value.to_string())))
            }
            _ => false,
        })
    }
}
