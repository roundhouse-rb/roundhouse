//! `validate do … end` and `validates_each :attr do |record, attr, value| … end` (lobsters' `Story`, `Comment`,
//! `Invitation` and `UsernameAttribute`). Rails 8.1.4 registers the first block as a `:validate` callback, which
//! ActiveSupport runs with `instance_exec` on the record (passing the record as the one argument a block takes), and
//! the second as a `BlockValidator`, whose `validate_each` calls the block with the record, the attribute and
//! `read_attribute_for_validation(attribute)` for each attribute, skipping a nil or blank value under `allow_nil:` /
//! `allow_blank:`. Both are gated by `if:` / `unless:` / `on:`.
//!
//! On the ruby family each declaration becomes model source, as `validates_with` does:
//!
//! ```ruby
//! def __validate_block_story_1
//!   …the block's body…
//! end
//! validate :__validate_block_story_1, on: :create
//!
//! def __validates_each_block_story_2
//!   __validates_each_value_2 = self.merged_story_id
//!   record = self
//!   attr = :merged_story_id
//!   value = __validates_each_value_2
//!   …the block's body…
//! end
//! validate :__validates_each_block_story_2
//! ```
//!
//! Each `validates_each` attribute gets its own method, so the body runs once per attribute. Its block is `call`ed,
//! not `instance_exec`ed, so its `self` is the class the declaration sits in: a body with a receiverless call (which
//! that `self` would answer, not the record) or one that reads `self`, an ivar or `super` is left the reported gap, as is any block the generated method cannot hold
//! (`next`, `break`, `redo`, `yield`, a numbered or `it` parameter), and every declaration on strict targets.

use crate::app::App;
use crate::dialect::ModelBodyItem;
use crate::expr::ExprNode;
use crate::ingest::prism_api::PrismLocation;

pub(crate) fn expand(app: &mut App) -> Vec<crate::diagnostic::Diagnostic> {
    let sources = app.sources.clone();
    let mut diagnostics = Vec::new();
    // One count for the app, as `validates_with` keeps: a parent's method must not share a subclass's name.
    let mut counter = 0usize;
    for model in &mut app.models {
        let owner = crate::naming::underscore_words(model.name.0.as_str());
        let mut body = Vec::with_capacity(model.body.len());
        for item in std::mem::take(&mut model.body) {
            let expanded = match &item {
                ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                    ExprNode::Send { recv: None, method, block: Some(_), .. }
                        if matches!(method.as_str(), "validate" | "validates_each") =>
                    {
                        source_text(&sources, expr.span).and_then(|text| generated_source(text, &owner, &mut counter)).and_then(|src| {
                            super::validates_with::ingest_source_with_constants(
                                &src,
                                &model.name,
                                &super::validates_with::constants_at(&sources, expr.span),
                            )
                        })
                    }
                    _ => None,
                },
                _ => None,
            };
            match expanded {
                Some((items, warnings)) => {
                    diagnostics.extend(warnings.into_iter().map(|mut diagnostic| {
                        diagnostic.span = item.span();
                        diagnostic
                    }));
                    body.extend(items);
                }
                None => body.push(item),
            }
        }
        model.body = body;
    }
    diagnostics
}

fn source_text(sources: &[crate::span::SourceFile], span: crate::span::Span) -> Option<&str> {
    let file = sources.get((span.file.0 as usize).checked_sub(1)?)?;
    file.text.get(span.start as usize..span.end as usize)
}

/// The model source for one declaration's text, or None for a shape it does not take.
fn generated_source(text: &str, owner: &str, counter: &mut usize) -> Option<String> {
    let result = ruby_prism::parse(text.as_bytes());
    if result.errors().count() > 0 {
        return None;
    }
    let root = result.node();
    let call = root.as_program_node()?.statements().body().iter().next()?.as_call_node()?;
    if call.receiver().is_some() {
        return None;
    }
    let name = String::from_utf8_lossy(call.name().as_slice()).into_owned();
    let block = call.block()?.as_block_node()?;
    let slice = |loc: ruby_prism::Location<'_>| -> Option<String> { text.get(loc.start_offset()..loc.end_offset()).map(str::to_string) };
    let params: Vec<String> = match block.parameters() {
        None => Vec::new(),
        Some(p) => {
            let p = p.as_block_parameters_node()?;
            let list = p.parameters()?;
            if list.optionals().iter().count() > 0
                || list.rest().is_some()
                || list.posts().iter().count() > 0
                || list.keywords().iter().count() > 0
                || list.keyword_rest().is_some()
                || list.block().is_some()
            {
                return None;
            }
            list.requireds()
                .iter()
                .map(|r| r.as_required_parameter_node().map(|r| String::from_utf8_lossy(r.name().as_slice()).into_owned()))
                .collect::<Option<Vec<_>>>()?
        }
    };
    let body = match block.body() {
        Some(b) => slice(b.location())?,
        None => String::new(),
    };
    if !holdable(&body) {
        return None;
    }
    // The declaration's own options (`on:`, `if:`, `unless:`, `allow_nil:`, …) and, for `validates_each`, the
    // attributes it names.
    let mut attrs: Vec<String> = Vec::new();
    let mut conditions: Vec<String> = Vec::new();
    let (mut allow_nil, mut allow_blank) = (false, false);
    if let Some(args) = call.arguments() {
        for arg in args.arguments().iter() {
            if let Some(sym) = arg.as_symbol_node() {
                attrs.push(String::from_utf8_lossy(sym.unescaped()).into_owned());
                continue;
            }
            let hash = arg.as_keyword_hash_node()?;
            for el in hash.elements().iter() {
                let assoc = el.as_assoc_node()?;
                let key = String::from_utf8_lossy(assoc.key().as_symbol_node()?.unescaped()).into_owned();
                match key.as_str() {
                    "if" | "unless" | "on" => conditions.push(slice(assoc.location())?),
                    "allow_nil" | "allow_blank" if name == "validates_each" => {
                        let on = if assoc.value().as_true_node().is_some() {
                            true
                        } else if assoc.value().as_false_node().is_some() {
                            false
                        } else {
                            return None;
                        };
                        if key == "allow_nil" { allow_nil = on } else { allow_blank = on }
                    }
                    _ => return None,
                }
            }
        }
    }
    let mut out = String::from("class GeneratedValidateBlock\n");
    let mut declare = |out: &mut String, method: &str, lines: &str| {
        out.push_str(&format!("  def {method}\n{lines}  end\n\n"));
        let validate = std::iter::once(format!(":{method}")).chain(conditions.iter().cloned()).collect::<Vec<_>>().join(", ");
        out.push_str(&format!("  validate {validate}\n\n"));
    };
    match name.as_str() {
        "validate" => {
            if !attrs.is_empty() || params.len() > 1 {
                return None;
            }
            *counter += 1;
            let method = format!("__validate_block_{owner}_{counter}");
            // (a block that takes the record is given it, as instance_exec passes it)
            let bind = params.first().map(|p| format!("    {p} = self\n")).unwrap_or_default();
            declare(&mut out, &method, &format!("{bind}{body}\n"));
        }
        "validates_each" => {
            if attrs.is_empty() || params.len() > 3 || receiverless_calls(&body, &params) || reads_self(&body) {
                return None;
            }
            for attr in &attrs {
                *counter += 1;
                let method = format!("__validates_each_block_{owner}_{counter}");
                // (Rails' read_attribute_for_validation is `send`: the reader, as each_validator reads it)
                if !super::each_validator::plain_reader(attr) {
                    return None;
                }
                // (read once, as Rails reads it, for the skip and the block alike)
                let value = format!("__validates_each_value_{counter}");
                let mut lines = format!("    {value} = self.{attr}\n");
                let names = ["record", "attr", "value"];
                let given: Vec<&str> = params.iter().map(String::as_str).collect();
                let skip = if allow_blank {
                    format!("    return if ActiveSupport.blank?({value})\n")
                } else if allow_nil {
                    format!("    return if {value}.nil?\n")
                } else {
                    String::new()
                };
                let read = lines;
                let mut lines = String::new();
                for (i, param) in given.iter().enumerate() {
                    let bound = match names[i] {
                        "record" => "self".to_string(),
                        "attr" => format!(":{attr}"),
                        _ => value.clone(),
                    };
                    lines.push_str(&format!("    {param} = {bound}\n"));
                }
                declare(&mut out, &method, &format!("{read}{skip}{lines}{body}\n"));
            }
        }
        _ => return None,
    }
    out.push_str("end\n");
    Some(out)
}

/// Does the block body, moved into a method, mean what it meant in the block? Not with a jump that leaves a block
/// (`next`, `break`, `redo`), a `yield` (the method's block is not the declaration's), or an implicit parameter.
fn holdable(body: &str) -> bool {
    let result = ruby_prism::parse(body.as_bytes());
    if result.errors().count() > 0 {
        return false;
    }
    struct Jumps(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Jumps {
        fn visit_next_node(&mut self, _: &ruby_prism::NextNode<'pr>) { self.0 = true; }
        fn visit_break_node(&mut self, _: &ruby_prism::BreakNode<'pr>) { self.0 = true; }
        fn visit_redo_node(&mut self, _: &ruby_prism::RedoNode<'pr>) { self.0 = true; }
        fn visit_yield_node(&mut self, _: &ruby_prism::YieldNode<'pr>) { self.0 = true; }
        fn visit_it_local_variable_read_node(&mut self, _: &ruby_prism::ItLocalVariableReadNode<'pr>) { self.0 = true; }
        fn visit_numbered_reference_read_node(&mut self, _: &ruby_prism::NumberedReferenceReadNode<'pr>) {}
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            let name = String::from_utf8_lossy(node.name().as_slice()).into_owned();
            if name.len() == 2 && name.starts_with('_') && name[1..].chars().all(|c| c.is_ascii_digit()) {
                self.0 = true;
            }
        }
    }
    let mut jumps = Jumps(false);
    ruby_prism::Visit::visit(&mut jumps, &result.node());
    !jumps.0
}

/// Does the body call a method without a receiver, other than a name it binds (a block parameter or a local)? Such a
/// call answers the class the `validates_each` sits in, not the record the method would run on.
fn receiverless_calls(body: &str, params: &[String]) -> bool {
    let result = ruby_prism::parse(body.as_bytes());
    struct Calls<'a>(bool, &'a [String]);
    impl<'pr> ruby_prism::Visit<'pr> for Calls<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let name = String::from_utf8_lossy(node.name().as_slice()).into_owned();
            // (parsed alone, a block parameter reads as a call of its name; `raise` and the other Kernel calls answer
            // alike on either self)
            let param = node.arguments().is_none() && node.block().is_none() && self.1.iter().any(|p| *p == name);
            if node.receiver().is_none()
                && !param
                && !matches!(name.as_str(), "raise" | "fail" | "format" | "sprintf" | "puts" | "p" | "lambda" | "proc")
            {
                self.0 = true;
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut calls = Calls(false, params);
    ruby_prism::Visit::visit(&mut calls, &result.node());
    calls.0
}

/// Does the body read what its `self` is: `self`, an ivar or a class variable, `super`? In the method each is the
/// record's, where the block Rails calls has the class's.
fn reads_self(body: &str) -> bool {
    let result = ruby_prism::parse(body.as_bytes());
    struct Reads(bool);
    impl<'pr> ruby_prism::Visit<'pr> for Reads {
        fn visit_self_node(&mut self, _: &ruby_prism::SelfNode<'pr>) { self.0 = true; }
        fn visit_instance_variable_read_node(&mut self, _: &ruby_prism::InstanceVariableReadNode<'pr>) { self.0 = true; }
        fn visit_instance_variable_write_node(&mut self, _: &ruby_prism::InstanceVariableWriteNode<'pr>) { self.0 = true; }
        fn visit_instance_variable_or_write_node(&mut self, _: &ruby_prism::InstanceVariableOrWriteNode<'pr>) { self.0 = true; }
        fn visit_instance_variable_and_write_node(&mut self, _: &ruby_prism::InstanceVariableAndWriteNode<'pr>) { self.0 = true; }
        fn visit_instance_variable_operator_write_node(&mut self, _: &ruby_prism::InstanceVariableOperatorWriteNode<'pr>) { self.0 = true; }
        fn visit_super_node(&mut self, _: &ruby_prism::SuperNode<'pr>) { self.0 = true; }
        fn visit_forwarding_super_node(&mut self, _: &ruby_prism::ForwardingSuperNode<'pr>) { self.0 = true; }
    }
    let mut reads = Reads(false);
    ruby_prism::Visit::visit(&mut reads, &result.node());
    reads.0
}
