//! Invalidate symbolic enum inputs only after all source facts are collected.
//! This policy has no Prism dependencies and never evaluates application Ruby.

use super::{EnumConstant, EnumConstants, SourceFact, SurfaceUse, ValueContext};

impl EnumConstants {
    pub(in crate::ingest) fn finish(&mut self) {
        super::super::ConstTaint::close_aliases(
            &mut self.foreign_taint,
            &self.taint_aliases,
            &self.taint_derived,
        );
        super::super::ConstTaint::close_aliases(
            &mut self.boot_taint,
            &self.taint_aliases,
            &self.taint_derived,
        );
        super::super::ConstTaint::close_aliases(
            &mut self.foreign_key_taint,
            &self.taint_aliases,
            &self.taint_derived,
        );
        // Propagate alias dependencies into `live_rebinding_taint` (actual
        // rebindings/removals only, not value escapes via `foreign_derived`).
        loop {
            let before = self.live_rebinding_taint.len();
            for (lhs, rhs) in &self.foreign_aliases {
                if self.live_rebinding_taint.contains(rhs) {
                    self.live_rebinding_taint.insert(lhs.clone());
                }
            }
            if self.live_rebinding_taint.len() == before {
                break;
            }
        }
        // Propagate reflective `reopened` through alias/container edges so
        // `ITEMS = { "C" => C }; ITEMS["C"].class_eval(...)` still marks `C`.
        loop {
            let before = self.reopened.len();
            for (lhs, rhs) in &self.foreign_aliases {
                if self.reopened.contains(lhs) {
                    self.reopened.insert(rhs.clone());
                }
            }
            if self.reopened.len() == before {
                break;
            }
        }
        // Propagate directed dependencies into `foreign_rebinding_taint`:
        // a constant derived from a mutated/tainted source (e.g. an
        // interpolated regex `/\A#{PREFIX}\z/`) or aliased to a rebound
        // constant cannot be assumed unchanged.
        loop {
            let before = self.foreign_rebinding_taint.len();
            for (source, target) in &self.foreign_derived {
                if self.foreign_taint.contains(source) || self.foreign_rebinding_taint.contains(source) {
                    self.foreign_rebinding_taint.insert(target.clone());
                }
            }
            for (lhs, rhs) in &self.foreign_aliases {
                if self.foreign_rebinding_taint.contains(rhs) {
                    self.foreign_rebinding_taint.insert(lhs.clone());
                }
            }
            if self.foreign_rebinding_taint.len() == before {
                break;
            }
        }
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
        self.resolve_pending_owner_consts();
    }

    fn resolve_pending_owner_consts(&mut self) {
        use super::{ListRecipePart, OwnerConstRecipe, RegexRecipePart};
        use crate::expr::Literal;

        if self.pending_owner_consts.is_empty() {
            return;
        }
        let mut pending = std::mem::take(&mut self.pending_owner_consts);
        loop {
            let mut progress = false;
            let mut remaining = Vec::new();
            for item in pending {
                let full_name = format!("{}::{}", item.owner, item.member);
                let eligible = self.owner_consts.get(&item.owner).is_some_and(Option::is_some)
                    && self.write_counts.get(&full_name) == Some(&1)
                    && !self.foreign_taint.contains(&item.member)
                    && !self.reflected.contains("Object")
                    && !item.owner.split("::").any(|segment| self.reflected.contains(segment));
                if !eligible {
                    remaining.push(item);
                    continue;
                }
                match &item.recipe {
                    OwnerConstRecipe::Alias(path) => {
                        let resolved = self
                            .owner_constant(path, &item.owners)
                            .and_then(|(_, src_member, src_table)| {
                                let scalar = src_table.scalars.get(&src_member).cloned();
                                let atom = src_table.atoms.get(&src_member).cloned();
                                let truth = src_table.truth_values.get(&src_member).copied();
                                let list = src_table.lists.get(&src_member).cloned();
                                let range = src_table.ranges.get(&src_member).cloned();
                                let hash_keys = src_table.hash_keys.get(&src_member).cloned();
                                let integer = src_table.integers.get(&src_member).copied();
                                let regex = src_table.regexes.get(&src_member).cloned();
                                let from_union = src_table.from_union.contains(&src_member);
                                (scalar.is_some()
                                    || atom.is_some()
                                    || list.is_some()
                                    || range.is_some()
                                    || hash_keys.is_some()
                                    || integer.is_some()
                                    || regex.is_some())
                                .then_some((
                                    scalar, atom, truth, list, range, hash_keys, integer, regex,
                                    from_union,
                                ))
                            })
                            .or_else(|| {
                                self.owner_regex_constant(path, &item.owners).and_then(
                                    |(_, src_member, src_table)| {
                                        let regex = src_table.regexes.get(&src_member).cloned()?;
                                        let from_union = src_table.from_union.contains(&src_member);
                                        Some((None, None, None, None, None, None, None, Some(regex), from_union))
                                    },
                                )
                            });
                        if let Some((
                            scalar,
                            atom,
                            truth,
                            list,
                            range,
                            hash_keys,
                            integer,
                            regex,
                            from_union,
                        )) = resolved
                        {
                            let dst = self.owner_consts.get_mut(&item.owner).unwrap().as_mut().unwrap();
                            if let Some(v) = scalar { dst.scalars.insert(item.member.clone(), v); }
                            if let Some(v) = atom { dst.atoms.insert(item.member.clone(), v); }
                            if let Some(v) = truth { dst.truth_values.insert(item.member.clone(), v); }
                            if let Some(v) = list { dst.lists.insert(item.member.clone(), v); }
                            if let Some(v) = range { dst.ranges.insert(item.member.clone(), v); }
                            if let Some(v) = hash_keys { dst.hash_keys.insert(item.member.clone(), v); }
                            if let Some(v) = integer { dst.integers.insert(item.member.clone(), v); }
                            if let Some(v) = regex {
                                if from_union {
                                    dst.from_union.insert(item.member.clone());
                                }
                                dst.regexes.insert(item.member.clone(), v);
                            }
                            progress = true;
                        } else {
                            remaining.push(item);
                        }
                    }
                    OwnerConstRecipe::List(parts) => {
                        let mut out = Vec::new();
                        let mut all_ok = true;
                        for part in parts {
                            match part {
                                ListRecipePart::Literals(lits) => {
                                    if super::super::join_list(&mut out, lits.clone()).is_none() {
                                        all_ok = false;
                                        break;
                                    }
                                }
                                ListRecipePart::ListPath(path) => {
                                    let joined = self
                                        .owner_constant(path, &item.owners)
                                        .and_then(|(_, m, t)| t.lists.get(&m))
                                        .and_then(|lits| super::super::join_list(&mut out, lits.clone()));
                                    if joined.is_none() {
                                        all_ok = false;
                                        break;
                                    }
                                }
                                ListRecipePart::HashKeysPath(path) => {
                                    let joined = self
                                        .owner_constant(path, &item.owners)
                                        .and_then(|(_, m, t)| t.hash_keys.get(&m))
                                        .and_then(|keys| super::super::join_list(&mut out, keys.clone()));
                                    if joined.is_none() {
                                        all_ok = false;
                                        break;
                                    }
                                }
                                ListRecipePart::AtomPath(path) => {
                                    if let Some((_, m, t)) = self.owner_constant(path, &item.owners)
                                        && let Some(atom) = t.atoms.get(&m)
                                    {
                                        out.push(atom.clone());
                                    } else {
                                        all_ok = false;
                                        break;
                                    }
                                }
                            }
                        }
                        if all_ok {
                            let dst = self.owner_consts.get_mut(&item.owner).unwrap().as_mut().unwrap();
                            dst.lists.insert(item.member.clone(), out);
                            dst.truth_values.insert(item.member.clone(), true);
                            progress = true;
                        } else {
                            remaining.push(item);
                        }
                    }
                    OwnerConstRecipe::InterpRegex { parts, flags } => {
                        let mut pattern = String::new();
                        let mut from_union = false;
                        let mut all_ok = true;
                        for part in parts {
                            match part {
                                RegexRecipePart::Literal(s) => pattern.push_str(s),
                                RegexRecipePart::Const(path) => {
                                    if let Some((_, m, t)) = self.owner_constant(path, &item.owners) {
                                        if let Some(Literal::Str { value }) = t.scalars.get(&m) {
                                            pattern.push_str(value);
                                        } else if let Some(Literal::Int { value }) = t.scalars.get(&m) {
                                            pattern.push_str(&value.to_string());
                                        } else if let Some((inner_pat, inner_flags)) = t.regexes.get(&m)
                                            && inner_flags == flags
                                        {
                                            if t.from_union.contains(&m) {
                                                from_union = true;
                                            }
                                            pattern.push_str("(?:");
                                            pattern.push_str(inner_pat);
                                            pattern.push(')');
                                        } else {
                                            all_ok = false;
                                            break;
                                        }
                                    } else {
                                        all_ok = false;
                                        break;
                                    }
                                }
                            }
                        }
                        if all_ok {
                            let dst = self.owner_consts.get_mut(&item.owner).unwrap().as_mut().unwrap();
                            if from_union {
                                dst.from_union.insert(item.member.clone());
                            }
                            dst.regexes.insert(item.member.clone(), (pattern, flags.clone()));
                            dst.truth_values.insert(item.member.clone(), true);
                            progress = true;
                        } else {
                            remaining.push(item);
                        }
                    }
                }
            }
            pending = remaining;
            if !progress {
                break;
            }
        }
        // Second pass: list/alias recipes whose inputs are live lists (escaped
        // elsewhere, so not statically foldable, but still bound once to a
        // runtime list/Hash constant). Recording them in `runtime_array_names`
        // lets both the owning class and other models validate against the
        // live constant object at runtime.
        loop {
            let mut progress = false;
            let mut remaining = Vec::new();
            for item in pending {
                let full_name = format!("{}::{}", item.owner, item.member);
                let live_eligible = self.owner_consts.get(&item.owner).is_some_and(Option::is_some)
                    && self.write_counts.get(&full_name) == Some(&1)
                    && !self.live_rebinding_taint.contains(&item.member)
                    && !self.boot_taint.contains(&item.member)
                    && !self.reopened.contains("Object")
                    && !item.owner.split("::").any(|segment| self.reopened.contains(segment));
                if !live_eligible {
                    remaining.push(item);
                    continue;
                }
                let is_live_array = match &item.recipe {
                    OwnerConstRecipe::Alias(path) => {
                        self.owner_live_list(path, &item.owners).is_some()
                    }
                    OwnerConstRecipe::List(parts) => parts.iter().all(|part| match part {
                        ListRecipePart::Literals(_) => true,
                        ListRecipePart::ListPath(path) => {
                            self.owner_constant(path, &item.owners)
                                .is_some_and(|(_, m, t)| t.lists.contains_key(&m))
                                || self.owner_live_list(path, &item.owners).is_some()
                        }
                        ListRecipePart::HashKeysPath(path) => {
                            self.owner_constant_keys(path, &item.owners)
                                .is_some_and(|(_, m, t)| t.hash_keys.contains_key(&m))
                                || self.owner_live_list(path, &item.owners).is_some()
                        }
                        ListRecipePart::AtomPath(path) => {
                            self.owner_constant(path, &item.owners)
                                .is_some_and(|(_, m, t)| t.atoms.contains_key(&m))
                                || self.owner_immutable_constant(path, &item.owners).is_some()
                        }
                    }),
                    OwnerConstRecipe::InterpRegex { .. } => false,
                };
                if is_live_array {
                    let dst = self.owner_consts.get_mut(&item.owner).unwrap().as_mut().unwrap();
                    dst.runtime_array_names.insert(item.member.clone());
                    dst.truth_values.insert(item.member.clone(), true);
                    progress = true;
                } else {
                    remaining.push(item);
                }
            }
            pending = remaining;
            if !progress {
                break;
            }
        }
        self.pending_owner_consts = pending;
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
