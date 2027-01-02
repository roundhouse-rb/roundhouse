//! ActiveRecord model ingestion — parses one `app/models/*.rb` into
//! a `Model`, including validations, associations, callbacks, scopes,
//! and methods.

use indexmap::IndexMap;
use ruby_prism::Node;

use crate::dialect::{Comment, Model, ModelBodyItem};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, Literal};
use crate::naming::{camelize, singularize_camelize, snake_case};
use crate::schema::{ColumnType, Schema, Table};
use crate::span::Span;
use crate::ty::{Row, Ty};
use crate::{ClassId, Symbol, TableRef};

use super::expr::{ingest_expr, ingest_expr_strict};
use super::visibility::{self, Visibility};
use super::util::{
    class_name_path, collect_comments, constant_id_str, constant_path_of, drain_comments_before,
    find_first_class, flatten_statements, make_shareable_value, source_has_blank_line, string_value,
    symbol_or_string_value, symbol_value,
};
use super::{IngestError, IngestResult};

use crate::ingest::prism_api::PrismLocation;
mod enum_constants;
pub(in crate::ingest) use enum_constants::EnumConstants;

mod table_prefix;
pub use table_prefix::{
    ingest_class_table_prefixes, ingest_isolated_namespace_prefixes, ingest_table_name_prefixes,
    inherited_table_prefixes, TablePrefixes,
};

mod validations;
pub(crate) use validations::{NUMERIC_BOUNDS, URI_MAILTO_EMAIL_REGEXP_SOURCE};
pub(in crate::ingest) mod with_options;
use validations::{and_guard, context_guard, parse_validates_call, validation_items, ParsedValidates, ValidatesKind};
pub(super) use validations::dropped_rule_note;

/// Parse a single model file. The first class definition is treated as the
/// model; any schema-derived attributes are filled in from `schema`.
pub fn ingest_model(
    source: &[u8],
    file: &str,
    schema: &Schema,
    prefixes: &TablePrefixes,
) -> IngestResult<Option<Model>> {
    let mut constants = EnumConstants::default();
    constants.record(source, file);
    constants.finish();
    let bases = super::library_class::ModelBases::new();
    ingest_model_with_enum_constants(source, file, schema, prefixes, &TablePrefixes::default(), &constants, &bases)
}

/// `base_prefixes`: each abstract base's inherited `table_name_prefix`
/// ([`inherited_table_prefixes`]).
pub(super) fn ingest_model_with_enum_constants(
    source: &[u8],
    file: &str,
    schema: &Schema,
    prefixes: &TablePrefixes,
    base_prefixes: &TablePrefixes,
    enum_constants: &EnumConstants,
    model_bases: &super::library_class::ModelBases,
) -> IngestResult<Option<Model>> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    ingest_registered_model(source, file, schema, prefixes, base_prefixes, enum_constants, model_bases, false)
}

pub(super) fn ingest_model_with_enum_constants_and_siblings(
    source: &[u8],
    file: &str,
    schema: &Schema,
    prefixes: &TablePrefixes,
    base_prefixes: &TablePrefixes,
    enum_constants: &EnumConstants,
    model_bases: &super::library_class::ModelBases,
) -> IngestResult<Option<Model>> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    ingest_registered_model(source, file, schema, prefixes, base_prefixes, enum_constants, model_bases, true)
}

fn ingest_registered_model(
    source: &[u8],
    file: &str,
    schema: &Schema,
    prefixes: &TablePrefixes,
    base_prefixes: &TablePrefixes,
    enum_constants: &EnumConstants,
    model_bases: &super::library_class::ModelBases,
    allow_sibling_model: bool,
) -> IngestResult<Option<Model>> {
    let result = super::prism::parse(source, file);
    let root = result.node();
    // Scope-aware: a model declared as `module Admin; class Report`
    // must ingest as `Admin::Report` (the compound `class Admin::Report`
    // spelling already carries its path). Falls back to the scopeless
    // finder for shapes the scoped walk doesn't cover.
    let picked = if allow_sibling_model {
        super::library_class::primary_model_class_with_lexical_nesting(&root, model_bases)
            .or_else(|| super::util::primary_class_with_lexical_nesting(&root))
    } else {
        super::util::primary_class_with_lexical_nesting(&root)
    };
    let (scope, nesting, from_singleton, class) = match picked {
        Some((s, n, fs, c)) => (s, n, fs, Some(c)),
        None => (Vec::new(), Vec::new(), true, find_first_class(&root)),
    };
    let Some(class) = class else {
        return Ok(None);
    };

    // Syntactic nesting, not every prefix of the class name: `module
    // Admin::Nested` does not put `Admin` in Ruby's lexical search path.
    let enum_owners = enum_constants.nesting
        .get(&(file.to_string(), class.location().start_offset()))
        .cloned().unwrap_or_default();
    let mut name_path = scope.clone();
    name_path.extend(class_name_path(&class).ok_or_else(|| IngestError::Unsupported {
        file: file.into(),
        message: "model class name must be a simple constant or path".into(),
    })?);
    if let Some(merged) = super::model_reopen::merged(source, &root, &class, &name_path, &nesting) {
        return ingest_registered_model(&merged, file, schema, prefixes, base_prefixes, enum_constants, model_bases, allow_sibling_model);
    }
    let class_name = Symbol::from(name_path.join("::"));
    let owner = ClassId(class_name.clone());
    // Rails: `full_table_name_prefix + undecorated_table_name`. The
    // prefix comes from the nearest module parent that declares one,
    // searched innermost-out the way `module_parents` walks.
    let table_decl = class.body().map(|body| parse_table_name_decl(body, file)).transpose()?.flatten();
    let table_name = if let Some((name, _)) = &table_decl
        && !name.starts_with(TABLE_PREFIX_MARK)
    {
        name.clone()
    } else if let Some((name, _)) = &table_decl {
        if class.body().is_some_and(|b| table_prefix::table_prefix_definitions(b) > 1) {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: "`table_name_prefix + …` in a class that sets its prefix more than once reads the one before it, which is not modeled".into(),
            });
        }
        // The class attribute as Rails reads it: the class body's own `table_name_prefix =`, else the base's.
        let prefix = class.body().and_then(table_prefix::explicit_table_prefix)
            .or_else(|| model_bases.resolve_class_superclass(&scope, &nesting, &class).and_then(|parent| base_prefixes.get(&parent).cloned()))
            .unwrap_or_default();
        // Not checked before the prefix is known: `"archive_" + "2026"` is a table name, `"2026"` alone is not.
        let table = format!("{prefix}{}", name.trim_start_matches(TABLE_PREFIX_MARK));
        if !bare_table_identifier(&table) {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: "table_name binding requires one direct self.table_name assignment to a literal string or symbol naming a safe bare SQL identifier".into(),
            });
        }
        table
    } else {
        let mut return_table: Option<String> = None;
        let mut segments: Vec<&str> = class_name.as_str().split("::").collect();
        segments.pop();
        let mut prefix = class.body().and_then(table_prefix::explicit_table_prefix).unwrap_or_default();
        let mut from_module = false;
        while prefix.is_empty() && !segments.is_empty() {
            if let Some(p) = prefixes.get(&segments.join("::")) {
                prefix = p.clone();
                from_module = true;
                break;
            }
            segments.pop();
        }
        // No module parent declares one (an empty one still counts): the
        // class attribute its abstract base set.
        if prefix.is_empty()
            && !from_module
            && let Some(parent) = model_bases.resolve_class_superclass(&scope, &nesting, &class)
            && let Some(inherited) = base_prefixes.get(&parent)
        {
            prefix = inherited.clone();
        }
        // A subclass of a gem's concrete model (maybe's `Setting < RailsSettings::Base`) is on its parent's table, as
        // Rails' single-table inheritance keeps it.
        if let Some(parent) = model_bases.resolve_class_superclass(&scope, &nesting, &class)
            && model_bases.is_gem_concrete_model(&parent)
            && let Some(Some(table)) = model_bases.concrete_model_table(&parent)
        {
            return_table = Some(table.to_string());
        }
        // Rails' `compute_table_name`: a class nested in a concrete model takes that model's singular table first
        // (`Rule::Condition` is `rule_conditions`; under `self.table_name = "entries"`, `entry_notes`). Not where the
        // schema lacks the nested table: the bare name is what the tree held before.
        return_table.unwrap_or_else(|| nested_table(class_name.as_str(), &prefix, schema, model_bases).unwrap_or_else(|| format!("{prefix}{}", crate::naming::rails_table_name(class_name.as_str()))))
    };

    let tableless = match class.superclass() {
        None => super::library_class::includes_active_model(&class),
        // Not the nearest tableless class of the name: an Active Record base nearer than it is the one Ruby finds.
        Some(_) => model_bases
            .resolve_class_superclass(&scope, &nesting, &class)
            .is_some_and(|parent| model_bases.is_tableless(&parent) && !model_bases.contains(&parent)),
    };
    // An abstract class's table is only the one it declares: Rails answers nil for `table_name` otherwise.
    let tableless = tableless || (table_decl.is_none() && model_bases.is_abstract(class_name.as_str(), &class));
    // Not the name the class would map to: every pass looks a model's table up by it.
    let table_name = if tableless && schema.tables.contains_key(&Symbol::from(table_name.as_str())) { String::new() } else { table_name };
    let attributes = if let Some(table) = schema.tables.get(&Symbol::from(table_name.as_str())) {
        if let Some(settled) = class.body().and_then(|body| super::schema_conditions::settled(source, body, table, table_decl.as_ref().map(|(_, at)| *at), class_name.as_str(), enum_constants)) {
            return ingest_registered_model(&settled, file, schema, prefixes, base_prefixes, enum_constants, model_bases, allow_sibling_model);
        }
        row_from_table(table)
    } else {
        Row::closed()
    };

    super::model_reopen::report_left_out(&root, file, &class, &name_path, &nesting);
    let mut comments = collect_comments(&result);
    // Discard comments that precede the `class` keyword — file-level
    // magic pragmas, doc blocks. We'll attach those to `Model` itself
    // when a fixture forces it. Comments inside the class body (after
    // `class Foo` but before its first statement) are preserved and
    // naturally attach to the first body item below.
    drain_comments_before(&mut comments, class.location().start_offset());
    let mut body: Vec<ModelBodyItem> = Vec::new();
    // A nested `JSON` (or `YAML`, `Array`, …) class or value class shadows the bare name for `serialize`.
    let mut body_shadows: Vec<Symbol> = Vec::new();
    let mut enums: IndexMap<Symbol, Vec<(String, Literal)>> = IndexMap::new();
    let mut enum_defaults: IndexMap<Symbol, Literal> = IndexMap::new();
    let mut enum_validated: Vec<Symbol> = Vec::new();
    let mut class_attr_defaults: IndexMap<Symbol, Expr> = IndexMap::new();
    let mut primary_key: Option<Symbol> = None;
    // A model body's load-time conditional definitions are not carried
    // (the model lowering writes no conditional), so the model stays
    // refused for one, as before the library walk admitted them. One whose
    // branches only load (`include` / `require`) defines nothing: it is
    // settled here, or refused by name (`settle_load_only_conditional`).
    let mut settled_loads: crate::det::HashMap<usize, Option<Node<'_>>> = crate::det::HashMap::default();
    if let Some(body) = class.body() {
        let lexical: Vec<String> = std::iter::once(class_name.to_string()).chain(enum_owners.iter().cloned()).collect();
        for stmt in flatten_statements(body) {
            if super::visibility::conditional_definition(&stmt).is_none() {
                continue;
            }
            let at = stmt.location().start_offset();
            match settle_load_only_conditional(stmt, &lexical, enum_constants, &root, file) {
                Some(settled) => {
                    settled_loads.insert(at, settled?);
                }
                None => {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: "conditional or dynamic visibility declarations are not modeled".into(),
                    });
                }
            }
        }
    }
    let visibility = Visibility::resolve_carrying_inherited(class.body().as_ref(), file, None)?;
    let mut carried_markers: crate::det::HashSet<usize> = crate::det::HashSet::default();
    if let Some(class_body) = class.body() {
        let mut prev_end: Option<usize> = None;
        // Constants the class body assigns, for `enum :x, CONST` and for
        // labels spelled with a constant (`NAME => NAME`).
        let stmts = flatten_statements(class_body);
        let mut class_consts = ClassConsts::default();
        class_consts.set_lexical_scope(
            name_path.len() == 1,
            enum_constants.ancestor_names(class_name.as_str()),
            enum_constants.top_level_names(),
        );
        class_consts.set_distinct_class_scope(enum_owners.clone(), enum_constants.distinct_class_names());
        class_consts.import_foreign(&stmts, enum_constants, &enum_owners);
        class_consts.collect_into(&stmts, file);
        class_consts.import_owner_runtime_arrays(enum_constants, &enum_owners);
        class_consts.promote_element_hash_keys(enum_constants, &enum_owners);
        class_consts.import_enum_key_lists(&stmts, enum_constants, &enum_owners);
        let resolve_constant = |node: &Node<'_>| enum_constants.resolve(node, &enum_owners);
        // A spliced hook statement looks constants up from its initializer's
        // top level, as a block's lexical scope does under `class_eval`: none
        // of the class body's own (folded, or keyed by offsets in its file).
        let hook_consts = ClassConsts::default();
        let resolve_hook_constant = |node: &Node<'_>| enum_constants.resolve(node, &[]);
        // As the library walk does: a `define_method` loop over a literal list unrolls into the `def`s it makes.
        let loop_table = if from_singleton {
            super::define_method_loop::ConstTable::of(&owner, &stmts)
        } else {
            super::define_method_loop::ConstTable::with_nesting(&owner, &nesting, &stmts)
        };
        let _loop_constants = super::define_method_loop::Scope::enter(loop_table);
        let loop_visibility = super::define_method_loop::named_visibility(&stmts);
        let declared_attributes: Vec<Symbol> = stmts
            .iter()
            .filter_map(|st| st.as_call_node())
            .filter(|c| c.receiver().is_none() && c.name().as_slice() == b"attribute")
            .filter_map(|c| c.arguments()?.arguments().iter().next().and_then(|a| super::util::symbol_value(&a)))
            .map(|n| Symbol::from(n.as_str()))
            .collect();
        // The walk's statements: the body's own, and, at each
        // `ActiveSupport.run_load_hooks(:name, self)` that fires one, the whole
        // block of every `ActiveSupport.on_load(:name)` an initializer
        // registered — Rails runs it as `base.class_eval(&block)` right there,
        // so its statements are the class body's at that point. The blocks are
        // parsed from their own initializer files, so the items they become
        // carry spans into the file they were written in.
        let splices = super::load_hooks::splices(&stmts);
        let mut hook_files: Vec<&super::load_hooks::Splice> = Vec::new();
        for (_, splice) in &splices {
            if !hook_files.iter().any(|kept| kept.file == splice.file) {
                hook_files.push(splice);
            }
        }
        let mut hook_parses: Vec<ruby_prism::ParseResult<'_>> = Vec::with_capacity(hook_files.len());
        for splice in &hook_files {
            hook_parses.push(super::load_hooks::parse_hook_file(&splice.file, &splice.text));
        }
        // The body's own statements, which a `Struct.new(*KEYS)` among them reads.
        let enclosing = class.body().map(flatten_statements).unwrap_or_default();
        // Both `model.rs` and the nested library-class walk run outside
        // `inherited_alias::capturing`, so computing admitted `Class.new`
        // constant names once from the raw `class.body()` matches what
        // `library_class::model_value_classes` registers.
        let admitted_class_new: crate::det::HashSet<Symbol> =
            super::class_new_factory::constant_classes(Some(&owner), class.body(), file)
                .into_iter()
                .map(|(name, _)| name)
                .collect();
        let multi_constants = super::multi_constants::ClassSide::of(&owner, &enclosing);
        let mut walk: Vec<WalkStmt<'_>> = Vec::with_capacity(stmts.len());
        let mut scopes = 1;
        for (at, statement) in stmts.into_iter().enumerate() {
            // A settled load-only conditional: the include its branch is, or nothing.
            if let Some(settled) = settled_loads.remove(&statement.location().start_offset()) {
                if let Some(include) = settled {
                    walk.push(WalkStmt { node: include, scope: 0, file, source, hook: None });
                }
                continue;
            }
            let fired = super::load_hooks::fired_by(&statement).is_some();
            walk.push(WalkStmt { node: statement, scope: 0, file, source, hook: None });
            if !fired {
                continue;
            }
            for (_, splice) in splices.iter().filter(|(from, _)| *from == at) {
                if let Some(reason) = &splice.refusal {
                    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                        splice.span,
                        None,
                        super::load_hooks::ON_LOAD,
                        super::load_hooks::refusal_message(&splice.hook, class_name.as_str(), reason),
                    ));
                    continue;
                }
                let Some(index) = hook_files.iter().position(|kept| kept.file == splice.file) else { continue };
                super::load_hooks::mark_spliced(splice, class_name.as_str());
                for node in super::load_hooks::block_statements(hook_parses[index].node(), splice.span.start as usize) {
                    walk.push(WalkStmt { node, scope: scopes, file: &splice.file, source: &splice.text, hook: Some(&splice.hook) });
                }
                scopes += 1;
            }
        }
        // A model does not run `@@` statements, so they are among those not kept.
        let unkept: Vec<_> = (0..scopes)
            .map(|scope| super::library_class::unkept_locals(walk.iter().filter(|item| item.scope == scope).map(|item| &item.node), false))
            .collect();
        for item in walk {
            // The statement's own file: the model's, or the initializer a
            // spliced hook block was written in.
            let WalkStmt { node: statement, scope, file, source, hook } = item;
            let spliced = hook.is_some();
            // A spliced statement's loops see its initializer's constants, not
            // the class body's, and a declaration the ingest would drop with a
            // warning is refused, so it is reported as the hook's.
            let _hook_scope = spliced.then(|| {
                (super::define_method_loop::Scope::enter(super::define_method_loop::ConstTable::barrier()), super::load_hooks::InHook::enter())
            });
            // `ActiveSupport.run_load_hooks(:name, self)` itself lowers to
            // nothing: what it runs is in the walk, here.
            if hook.is_none() && super::load_hooks::fired_by(&statement).is_some() {
                note_end(&mut prev_end, spliced, &statement);
                continue;
            }
            let definition = visibility::definition(&statement).map(|d| d.as_node());
            let inline_acc = visibility::inline_accessor(&statement).map(|(_, c)| c);
            // `Visibility` and the table-name declaration know the model's
            // statements by their offsets in the model's file, which a spliced
            // statement's offsets (into its initializer) can equal. A spliced
            // statement never asks them, and a visibility marker or `private
            // def` in a hook block, which it would need, is reported.
            if spliced && statement.as_call_node().is_some_and(|c| visibility::marker(&c)) {
                let err = IngestError::Unsupported { file: file.into(), message: "visibility in a load hook block is not carried".into() };
                report_hook_statement(hook, file, &statement, class_name.as_str(), &err);
                continue;
            }
            if let Some(inner) = &inline_acc && inner.arguments().is_none() {
                note_end(&mut prev_end, spliced, &statement);
                continue;
            }
            let inline_acc_node = inline_acc.map(|c| c.as_node());
            let is_inline = definition.is_some() || inline_acc_node.is_some();
            let stmt = definition.as_ref().or(inline_acc_node.as_ref()).unwrap_or(&statement);
            if !is_inline && statement.as_call_node().is_some_and(|c| visibility::marker(&c)) {
                note_end(&mut prev_end, spliced, &statement);
                let is_inherited = visibility.names_inherited(&statement);
                if is_inherited
                    || (!spliced && visibility::is_direct_named_visibility_marker(&statement))
                {
                    if is_inherited {
                        carried_markers.insert(statement.location().start_offset());
                    }
                    let mut expr = ingest_expr(&statement, file)?;
                    expr.decisions |= crate::expr::INHERITED_VISIBILITY;
                    body.push(ModelBodyItem::Unknown { expr, leading_comments: Vec::new(), leading_blank_line: false });
                }
                continue;
            }
            // Explicit names override convention before schema binding.
            // Like primary_key, the setter is consumed: lowering already
            // synthesizes table_name from Model::table for every target.
            if !spliced && table_decl.as_ref().is_some_and(|(_, offset)| *offset == stmt.location().start_offset()) {
                note_end(&mut prev_end, spliced, stmt);
                continue;
            }
            // `self.primary_key = "key"` is recognized into
            // `Model::primary_key` instead of being kept as a body item:
            // the lowering synthesizes a reader from it, and re-emitting
            // the assignment verbatim would call a writer no target's
            // runtime defines. Comments above it fall through to the
            // next statement.
            if let Some(pk) = parse_primary_key_decl(stmt, enum_constants, if spliced { &[] } else { &enum_owners }) {
                primary_key = Some(pk);
                note_end(&mut prev_end, spliced, stmt);
                continue;
            }
            let stmt_start = stmt.location().start_offset();
            // A spliced hook statement's comments are the initializer's, not
            // this body's, and its offsets index that file: it carries none of
            // the body's leading comments and no blank line of its own.
            let (leading, leading_blank) = if spliced {
                (Vec::new(), false)
            } else {
                let leading_area_start =
                    comments.first().map(|(off, _)| *off).filter(|off| *off < stmt_start)
                        .unwrap_or(stmt_start);
                let leading = drain_comments_before(&mut comments, stmt_start);
                let leading_blank = prev_end
                    .map(|pe| source_has_blank_line(source, pe, leading_area_start))
                    .unwrap_or(false);
                (leading, leading_blank)
            };
            // `enum :status, %i[…]` — one statement standing for a
            // scope + predicate + bang writer per label, so it expands
            // in the walk loop for the same reason `class << self` does.
            if let Some(call) = stmt.as_call_node() {
                let expanded = if spliced {
                    expand_class_body_dsl(&call, file, &leading, &hook_consts, &resolve_hook_constant)
                } else {
                    expand_class_body_dsl(&call, file, &leading, &class_consts, &resolve_constant)
                };
                match expanded {
                    Ok(Some(ClassBodyExpansion::DelegatedType(expanded))) => {
                        let mut blank = leading_blank;
                        for mut item in expanded {
                            item.set_leading_blank_line(std::mem::take(&mut blank));
                            body.push(item);
                        }
                        note_end(&mut prev_end, spliced, stmt);
                        continue;
                    }
                    Ok(Some(ClassBodyExpansion::Enum(expanded))) => {
                        if let Some(d) = expanded.default {
                            enum_defaults.insert(expanded.column.clone(), d);
                        }
                        if expanded.validated {
                            enum_validated.push(expanded.column.clone());
                        }
                        if let Some(mapping) = expanded.mapping {
                            class_consts.note_enum(expanded.column.as_str(), &mapping);
                            enums.insert(expanded.column, mapping);
                        }
                        let mut blank = leading_blank;
                        for mut item in expanded.items {
                            item.set_leading_blank_line(std::mem::take(&mut blank));
                            body.push(item);
                        }
                        note_end(&mut prev_end, spliced, stmt);
                        continue;
                    }
                    Ok(None) => {}
                    Err(err) if spliced => {
                        // A spliced hook statement the model ingest refuses: Rails
                        // runs the block, so this one is reported, not dropped.
                        report_hook_statement(hook, file, stmt, class_name.as_str(), &err);
                        note_end(&mut prev_end, spliced, stmt);
                        continue;
                    }
                    Err(err) if super::survey::is_active() => {
                        super::survey::record(&err);
                        note_end(&mut prev_end, spliced, stmt);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            // `class << self … end` — the singleton block's defs are
            // class methods of the model (`Room.create_for`). A model's
            // IR body is one item per statement, so expand the block in
            // place; `ingest_model_body_item` returns a single item and
            // can't. Library classes get the same treatment one level
            // down, in `walk_decl_body`.
            //
            // `alias_method :to, :from` of an instance method this body
            // already defined copies that def, as the library walk does
            // (`library_class::alias_source`), and the copy takes the
            // visibility Ruby gives the alias: the original's
            // (`Visibility`'s walk). Not one whose body calls `super`:
            // Ruby's alias reaches the original name's super method and a
            // renamed copy would reach its own. Anything else stays an
            // unknown item.
            if let Some(sc) = stmt.as_singleton_class_node() {
                // A hook's `class << self` is outside what the model's `Visibility` read.
                if spliced && sc.body().is_some_and(|b| flatten_statements(b).iter().any(|s| s.as_call_node().is_some_and(|c| visibility::marker(&c)))) {
                    let err = IngestError::Unsupported { file: file.into(), message: "visibility in a load hook block is not carried".into() };
                    report_hook_statement(hook, file, stmt, class_name.as_str(), &err);
                    note_end(&mut prev_end, spliced, stmt);
                    continue;
                }
            }
            if let Some(read) = read_body_form(&statement, stmt, &owner, file, &body, (!spliced).then_some(&visibility), &loop_visibility) {
                match read {
                    Ok(items) => {
                        let mut leading = leading;
                        let mut blank = leading_blank;
                        for mut item in items {
                            *item.leading_comments_mut() = std::mem::take(&mut leading);
                            item.set_leading_blank_line(std::mem::take(&mut blank));
                            body.push(item);
                        }
                        note_end(&mut prev_end, spliced, stmt);
                        continue;
                    }
                    Err(err) if spliced => {
                        report_hook_statement(hook, file, stmt, class_name.as_str(), &err);
                        note_end(&mut prev_end, spliced, stmt);
                        continue;
                    }
                    Err(err) if super::survey::is_active() => {
                        super::survey::record(&err);
                        note_end(&mut prev_end, spliced, stmt);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            // Survey mode: an unsupported *item* (an exotic scope form, a
            // DSL shape the classifier rejects) costs itself, not the
            // whole class — record the gap and keep walking, mirroring
            // the expr-level recovery inside `ingest_expr`. Before this
            // gate, one such item silently dropped the entire model
            // (Mastodon lost `Status` to a single spelled-out scope
            // lambda). Strict mode still aborts.
            // A nested class or module is a class of its own, not a body
            // item: `class Row < T::Struct` inside a model or controller
            // is the same declaration it would be in `app/services`, and
            // the library-class pass over this very file registers it
            // under its qualified name. Reaching the expression ingester
            // with it aborted the whole file.
            //
            // Exception: a nested `class JSON` / `module JSON` (or `YAML`,
            // `Array`, …) shadows the bare name for `serialize` — recorded in
            // `lexical_shadows` so lower::serialize can see the
            // shadow without treating the namespace as a body item.
            // In a hook block, the declaration is a constant the library pass
            // over the model's file never sees: reported, not skipped.
            if spliced && (stmt.as_class_node().is_some() || stmt.as_module_node().is_some()) {
                let err = IngestError::Unsupported { file: file.into(), message: "a class or module declared in a load hook block is not carried".into() };
                report_hook_statement(hook, file, stmt, class_name.as_str(), &err);
                note_end(&mut prev_end, spliced, stmt);
                continue;
            }
            if let Some(path) = stmt
                .as_class_node()
                .and_then(|c| constant_path_of(&c.constant_path()))
                .or_else(|| {
                    stmt.as_module_node()
                        .and_then(|m| constant_path_of(&m.constant_path()))
                })
            {
                let path_syms: Vec<Symbol> = path.iter().map(|s| Symbol::from(s.as_str())).collect();
                // Recorded on the model, not as a body item: a constant
                // write in the body would be emitted (`JSON = nil`) and
                // collide with the nested class when it loads.
                body_shadows.extend(crate::lower::serialize::bare_names_shadowed(&path_syms, owner.0.as_str()));
                note_end(&mut prev_end, spliced, stmt);
                continue;
            }
            // `X = Data.define(:a) do … end` and its `Struct.new` twin
            // declare a class, which the same library pass registers. A
            // `JSON` one shadows bare `JSON`, as a nested `class JSON` does.
            if !spliced && super::library_class::model_value_class(stmt, &enclosing, &owner, file) {
                let name = stmt.as_constant_write_node().map(|w| Symbol::from(constant_id_str(&w.name())));
                if let Some(name) = name {
                    body_shadows.extend(crate::lower::serialize::bare_names_shadowed(&[name], owner.0.as_str()));
                }
                note_end(&mut prev_end, spliced, stmt);
                continue;
            }
            // `X = Class.new(Parent)` (blockless or with a parameterless
            // class-body block) declares a class registered by the nested
            // library pass (`model_value_classes`), so omit it from the model
            // body and record any `serialize` lexical shadow (e.g. `JSON`).
            if !spliced && let Some(cw) = stmt.as_constant_write_node() {
                let name = Symbol::from(constant_id_str(&cw.name()));
                if admitted_class_new.contains(&name) {
                    body_shadows.extend(crate::lower::serialize::bare_names_shadowed(&[name], owner.0.as_str()));
                    note_end(&mut prev_end, spliced, stmt);
                    continue;
                }
            }
            let classified = {
                let was = CLASSIFYING_MODEL_BODY.with(|c| c.replace(true));
                let consts = if spliced { &hook_consts } else { &class_consts };
                // `LEAD_IN, OLD_AFTER = 4 * 30, 2.weeks`: one constant write per target.
                let writes = if spliced { Ok(None) } else { multi_constants.constant_writes(stmt, file) };
                let items = if let Some(cw) = stmt.as_constant_write_node()
                    && let Some((left, exclusive, _)) = super::visibility::endless_range_bare_marker(&stmt)
                {
                    let begin = left.as_ref().map(|n| ingest_expr(n, file)).transpose();
                    begin.map(|begin| {
                        let range = Expr::new(
                            super::util::node_span(&cw.value(), file),
                            ExprNode::Range { begin, end: None, exclusive },
                        );
                        let assign = Expr::new(
                            super::util::node_span(&stmt, file),
                            ExprNode::Assign {
                                target: crate::expr::LValue::Const {
                                    path: vec![Symbol::from(constant_id_str(&cw.name()))],
                                },
                                value: range,
                            },
                        );
                        vec![ModelBodyItem::Unknown {
                            expr: assign,
                            leading_comments: leading,
                            leading_blank_line: false,
                        }]
                    })
                } else {
                    match writes {
                        Ok(Some(writes)) => {
                            let mut leading = leading;
                            Ok(writes
                                .into_iter()
                                .map(|expr| ModelBodyItem::Unknown { expr, leading_comments: std::mem::take(&mut leading), leading_blank_line: false })
                                .collect())
                        }
                        Ok(None) => ingest_model_body_items(&stmt, &owner, file, leading, Some(&mut class_attr_defaults), consts),
                        Err(err) => Err(err),
                    }
                };
                CLASSIFYING_MODEL_BODY.with(|c| c.set(was));
                items
            };
            if super::library_class::runs_for_state(stmt, false) && super::library_class::shares_an_unkept_local(stmt, &unkept[scope]) {
                super::library_class::refuse_state_statement(stmt, file, super::library_class::SHARES_A_LOCAL);
            }
            let items = match classified {
                Ok(items) => items,
                Err(err) if spliced => {
                    report_hook_statement(hook, file, stmt, class_name.as_str(), &err);
                    note_end(&mut prev_end, spliced, stmt);
                    continue;
                }
                Err(err) if super::survey::is_active() => {
                    super::survey::record(&err);
                    note_end(&mut prev_end, spliced, stmt);
                    continue;
                }
                Err(err) => return Err(err),
            };
            // A multi-attribute `validates` expands to one item per
            // attribute; only the first carries the blank line that
            // separated the declaration from what came before it.
            for (i, mut item) in items.into_iter().enumerate() {
                if spliced {
                    // Public, as a hook block without visibility markers defines it.
                } else if let ModelBodyItem::Method { method, .. } = &mut item {
                    visibility.apply(&statement, method);
                } else if let ModelBodyItem::Unknown { expr, .. } = &item {
                    if let Some(mut methods) = visibility.restricted_at(&statement).then(|| restricted_attr_methods(expr, &owner, &attributes, &declared_attributes)).flatten() {
                        for method in &mut methods {
                            visibility.apply(&statement, method);
                        }
                        for (j, method) in methods.into_iter().enumerate() {
                            body.push(ModelBodyItem::Method {
                                method,
                                leading_comments: Vec::new(),
                                leading_blank_line: leading_blank && i == 0 && j == 0,
                            });
                        }
                        continue;
                    }
                    if let Err(err) = visibility.check_model_item(&statement, file) {
                        super::survey::continue_or_fail(err)?;
                        continue;
                    }
                }
                item.set_leading_blank_line(leading_blank && i == 0);
                body.push(item);
            }
            note_end(&mut prev_end, spliced, stmt);
        }
    }
    visibility.uncarried_inherited(&carried_markers, file)?;

    let parent_span = class
        .superclass()
        .map(|n| super::util::node_span(&n, file))
        .unwrap_or_default();
    if table_decl.is_some() && !parent_span.is_synthetic() {
        super::sources::note_table_name(parent_span);
    }
    let parent = model_bases
        .resolve_class_superclass(&scope, &nesting, &class)
        .map(|resolved| ClassId(Symbol::from(model_bases.emit_superclass(&resolved))));

    let class_loc = class.location();
    Ok(Some(Model {
        dependent_guards: Default::default(),
        name: owner,
        parent,
        parent_span,
        sti_subclass_names: Vec::new(),
        mixin_sends: Vec::new(),
        select_aliases: Vec::new(),
        refused_class_macros: Vec::new(),
        declined_encrypts: Vec::new(),
        i18n: Default::default(),
        table: TableRef(Symbol::from(table_name)),
        primary_key,
        attributes,
        body,
        enums,
        enum_defaults,
        enum_validated,
        mounted_uploaders: Default::default(),
        attribute_defaults: IndexMap::new(),
        subclass_late_defaults: Default::default(),
        class_attr_defaults,
        lexical_shadows: {
            let mut shadows = enum_constants.shadowed_bare_names(&enum_owners, crate::lower::serialize::SHADOWABLE);
            // (and a constant a possible ancestor defines: `ApplicationRecord::Array = Hash` is `Array` in its subclasses)
            let inherited = enum_constants.ancestor_names(class_name.as_str());
            for name in crate::lower::serialize::SHADOWABLE {
                if inherited.contains(*name) && !shadows.iter().any(|s| s.as_str() == *name) {
                    shadows.push(Symbol::from(*name));
                }
            }
            for name in body_shadows {
                if !shadows.contains(&name) {
                    shadows.push(name);
                }
            }
            shadows
        },
        shares_attributes_with_clones: false,
        imported_by_gem: false,
        commit_callbacks_reversed: false,
        runs_after_initialize: false,
        suppressed_broadcasts: Vec::new(),
        singleton_coders: Vec::new(),
        span: Span {
            file: super::sources::file_id(file),
            start: class_loc.start_offset() as u32,
            end: class_loc.end_offset() as u32,
        },
    }))
}

/// One statement the class-body walk reads: the body's own, or one of an
/// `ActiveSupport.on_load` block spliced in where the body fires it.
struct WalkStmt<'a> {
    node: Node<'a>,
    /// Which run of statements shares its locals: 0 for the body, one per spliced hook block.
    scope: usize,
    /// The file its spans name: the model's, or the initializer the hook block
    /// was written in.
    file: &'a str,
    /// That file's text.
    source: &'a [u8],
    /// The hook the statement came from, when it was spliced.
    hook: Option<&'a str>,
}

/// A model body's load-time conditional whose branches only load
/// (`visibility::load_only_conditional`), as Ruby runs it, or `None` for any
/// other conditional (#2282). `if defined?(Const)`, with at most an empty
/// `else`, settles when the recorded sources answer the guard: when nothing
/// could define `Const` the branch never runs (`Ok(None)`); when one of
/// `owners`' (the model class first) spellings of it is defined and the branch is `include Const`
/// alone, the branch is that include. Every other one is refused by what
/// it is: a constant Ruby, the framework or an ancestor may define, one the
/// model's own file declares (`file_root`: whether that runs before the
/// guard is not what the recorded constants say), a branch doing more than
/// include the guarded module, or another guard.
// Not the modifier form (`include M if defined?(M)`): no `end`, so not a
// conditional definition, and left as it was.
fn settle_load_only_conditional<'pr>(
    node: Node<'pr>,
    owners: &[String],
    enum_constants: &EnumConstants,
    file_root: &Node<'_>,
    file: &str,
) -> Option<IngestResult<Option<Node<'pr>>>> {
    let (negated, arms) = visibility::load_only_conditional(&node)?;
    let refuse = |why: String| {
        Some(Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("a load-time conditional `include` or `require` in a model body is not modeled: {why}"),
        }))
    };
    let mut arms = arms.into_iter();
    let Some((Some(predicate), stmts)) = arms.next() else { return refuse("its condition is not `defined?` of a constant".into()) };
    if negated || !arms.all(|(condition, rest)| condition.is_none() && rest.is_empty()) {
        return refuse("its condition is not `defined?` of a constant".into());
    }
    let Some(written) = predicate.as_defined_node().and_then(|d| EnumConstants::path(&d.value())) else {
        return refuse("its condition is not `defined?` of a constant".into());
    };
    let segments: Vec<&str> = written.trim_start_matches("::").split("::").collect();
    let root = segments[0];
    // Defined by Ruby or the framework, which no recorded source declares.
    let runtime = super::app::FRAMEWORK_ROOTS.contains(&root)
        || crate::gems::is_stdlib_namespace(root)
        || crate::gems::is_core_constant(&segments)
        || crate::gems::preloaded_constant(root);
    let declared_here = declares_constant_named(file_root, segments[segments.len() - 1]);
    match (!runtime && !declared_here).then(|| enum_constants.guarded_constant(&written, owners, &owners[0])).flatten() {
        Some(false) => Some(Ok(None)),
        Some(true) => {
            let includes_guarded = |stmt: &Node<'_>| {
                stmt.as_call_node().is_some_and(|call| {
                    constant_id_str(&call.name()) == "include"
                        && call.arguments().and_then(|a| a.arguments().iter().next()).and_then(|a| EnumConstants::path(&a)).as_deref() == Some(written.as_str())
                })
            };
            match <[Node<'pr>; 1]>::try_from(stmts) {
                Ok([only]) if includes_guarded(&only) => Some(Ok(Some(only))),
                _ => refuse(format!("`{written}` is defined, and the branch does more than include it")),
            }
        }
        None => refuse(format!("whether `{written}` is defined where the model loads is not known here")),
    }
}

/// Whether the file declares a class, module or constant whose own name is
/// `name`, at any depth (`module Auditable`, `Tracking::Auditable = …`).
fn declares_constant_named(root: &Node<'_>, name: &str) -> bool {
    struct Declares<'a> {
        name: &'a str,
        found: bool,
    }
    impl Declares<'_> {
        fn path(&mut self, path: &Node<'_>) {
            let own = if let Some(read) = path.as_constant_read_node() {
                Some(read.name())
            } else {
                path.as_constant_path_node().and_then(|p| p.name())
            };
            self.found |= own.is_some_and(|n| constant_id_str(&n) == self.name);
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Declares<'_> {
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            self.path(&node.constant_path());
            ruby_prism::visit_class_node(self, node);
        }
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            self.path(&node.constant_path());
            ruby_prism::visit_module_node(self, node);
        }
        fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
            self.found |= constant_id_str(&node.name()) == self.name;
            ruby_prism::visit_constant_write_node(self, node);
        }
        fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
            self.found |= node.target().name().is_some_and(|n| constant_id_str(&n) == self.name);
            ruby_prism::visit_constant_path_write_node(self, node);
        }
    }
    let mut declares = Declares { name, found: false };
    ruby_prism::Visit::visit(&mut declares, root);
    declares.found
}

/// Where the previous statement ended, for the blank line before the next one.
/// A spliced hook statement lives in another file, so it leaves the body's own
/// end where it was.
fn note_end(prev_end: &mut Option<usize>, spliced: bool, node: &Node<'_>) {
    if !spliced {
        *prev_end = Some(node.location().end_offset());
    }
}

/// A statement of a spliced `ActiveSupport.on_load` block the model ingest
/// refuses: Rails runs it as part of the class body, so the compiled app would
/// lose it — an error naming the hook and the model, never a silent drop.
/// The statements of a model-like class body that are more than one call:
/// read the same way in a model's own body and in a Concern's `included do`
/// (`library_class::ingest_concern_model_items_with_constants`), whose
/// statements Rails runs as the includer's class body. `None` for any other
/// statement, which `ingest_model_body_items` reads. `statement` is as
/// written (`private def x`), `stmt` the definition it wraps; `body` is what
/// the same body read before it, and `visibility` the body's markers, when
/// they apply.
///
/// - a `define_method` loop over a literal list unrolls into the `def`s it
///   makes, as the library walk does;
/// - `alias_method :to, :from` of an instance method `body` already defined
///   copies that def, as the library walk does (`library_class::alias_source`),
///   and the copy takes the visibility Ruby gives the alias: the original's.
///   Not one whose body calls `super`: Ruby's alias reaches the original
///   name's super method and a renamed copy would reach its own;
/// - `alias new old` (keyword form) is a typed item, resolved by
///   `lower_model_to_library_class` once columns, associations and accessors
///   are synthesized, with snapshot semantics (#481: an enum alias failed
///   when this resolved it against the hand-written `def`s alone);
/// - `class << self … end`: the singleton block's defs are class methods
///   (`Room.create_for`), one item each.
pub(super) fn read_body_form(
    statement: &Node<'_>,
    stmt: &Node<'_>,
    owner: &ClassId,
    file: &str,
    body: &[ModelBodyItem],
    visibility: Option<&Visibility>,
    loop_visibility: &crate::det::HashSet<String>,
) -> Option<IngestResult<Vec<ModelBodyItem>>> {
    let method = |method| ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: false };
    if let Some(methods) =
        super::define_method_loop::unroll(stmt, owner, file, crate::dialect::MethodReceiver::Instance, loop_visibility, true)
    {
        return Some(Ok(methods
            .into_iter()
            .map(|mut m| {
                if let Some(visibility) = visibility {
                    visibility.apply(statement, &mut m);
                }
                method(m)
            })
            .collect()));
    }
    if let Some(mut copy) = stmt.as_call_node().and_then(|call| model_alias_method_copy(&call, body)) {
        if let Some(visibility) = visibility {
            visibility.apply(statement, &mut copy);
        }
        return Some(Ok(vec![method(copy)]));
    }
    if let Some(alias) = stmt.as_alias_method_node() {
        let to = super::library_class::alias_keyword_name(&alias.new_name());
        let from = super::library_class::alias_keyword_name(&alias.old_name());
        // Neither side a plain name (`alias $a $b`): not a method alias at all.
        let Some((to, from)) = to.zip(from) else {
            return Some(Err(IngestError::Unsupported {
                file: file.into(),
                message: "alias names a method this body has not defined".into(),
            }));
        };
        return Some(Ok(vec![ModelBodyItem::Alias {
            new: Symbol::from(to.as_str()),
            old: Symbol::from(from.as_str()),
            leading_comments: Vec::new(),
            leading_blank_line: false,
            span: super::util::node_span(stmt, file),
        }]));
    }
    let sc = stmt.as_singleton_class_node()?;
    Some(ingest_singleton_class_body(&sc, owner, file, visibility).map(|singleton| {
        singleton
            .methods
            .into_iter()
            .map(method)
            .chain(singleton.class_body.into_iter().map(|expr| {
                ModelBodyItem::Unknown { expr, leading_comments: Vec::new(), leading_blank_line: false }
            }))
            .collect()
    }))
}

fn report_hook_statement(hook: Option<&str>, file: &str, node: &Node<'_>, model: &str, err: &IngestError) {
    let Some(hook) = hook else { return };
    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
        super::util::node_span(node, file),
        None,
        super::load_hooks::ON_LOAD_STATEMENT,
        super::load_hooks::statement_message(hook, model, super::load_hooks::error_detail(err)),
    ));
}

/// `include ::ActiveModel::Model` as `include ActiveModel::Model`: what reads a body asks for the module by that name, and
/// the root says nothing more of a framework's.
pub(super) fn unroot_framework_mixins(model: &mut Model) {
    for item in &mut model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &mut *expr.node else { continue };
        if !matches!(method.as_str(), "include" | "extend") {
            continue;
        }
        for arg in args {
            if let ExprNode::Const { path } = &mut *arg.node
                && let [root, framework, ..] = path.as_slice()
                && root.as_str().is_empty()
                && matches!(framework.as_str(), "ActiveModel" | "ActiveRecord" | "ActiveSupport" | "GlobalID")
            {
                path.remove(0);
            }
        }
    }
}

/// Not where the statement is read: a concern's splice and the class-body macros still look for the call itself.
pub(super) fn type_alias_methods(app: &mut crate::App) {
    fn name(e: &Expr) -> Option<Symbol> {
        match &*e.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
            ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
            _ => None,
        }
    }
    for model in &mut app.models {
        for i in 0..model.body.len() {
            let ModelBodyItem::Unknown { expr, .. } = &model.body[i] else { continue };
            if expr.decisions & crate::expr::REPLAYED_CLASS_BODY != 0 {
                continue;
            }
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
            let [to, from] = args.as_slice() else { continue };
            let (Some(new), Some(old), "alias_method") = (name(to), name(from), method.as_str()) else { continue };
            // Not an alias to itself, which Ruby leaves alone: its forwarder would call itself.
            if new == old {
                continue;
            }
            // Not a def of this body, which was copied already unless it calls `super`: a renamed copy would reach its own.
            if model.body[..i].iter().any(|item| matches!(item, ModelBodyItem::Method { method, .. }
                if method.name == old && method.receiver == crate::dialect::MethodReceiver::Instance))
            {
                continue;
            }
            let span = expr.span;
            let ModelBodyItem::Unknown { leading_comments, leading_blank_line, .. } = &mut model.body[i] else { continue };
            let (leading_comments, leading_blank_line) = (std::mem::take(leading_comments), *leading_blank_line);
            model.body[i] = ModelBodyItem::Alias { new, old, leading_comments, leading_blank_line, span };
        }
    }
}

/// `alias_method :to, :from` (literal names) of the last instance def of
/// `from` already in `body`, renamed `to`. None when the def calls
/// `super`.
fn model_alias_method_copy(call: &ruby_prism::CallNode<'_>, body: &[ModelBodyItem]) -> Option<crate::dialect::MethodDef> {
    fn calls_super(expr: &Expr) -> bool {
        let mut found = matches!(&*expr.node, ExprNode::Super { .. });
        expr.node.for_each_child(&mut |child| found = found || calls_super(child));
        found
    }
    if call.receiver().is_some() || call.block().is_some() || constant_id_str(&call.name()) != "alias_method" {
        return None;
    }
    let args: Vec<_> = call.arguments()?.arguments().iter().collect();
    let [to, from] = args.as_slice() else { return None };
    let (to, from) = (symbol_or_string_value(to)?, symbol_or_string_value(from)?);
    let source = body.iter().rev().find_map(|item| match item {
        ModelBodyItem::Method { method, .. }
            if method.name.as_str() == from && method.receiver == crate::dialect::MethodReceiver::Instance =>
        {
            Some(method)
        }
        _ => None,
    })?;
    if calls_super(&source.body) {
        return None;
    }
    Some(super::library_class::copy_aliased_method(source, to.as_str()))
}

/// Classify one class-body statement into its `ModelBodyItem` variant.
/// One statement of a model body, as one or MORE items.
///
/// `validates :title, :url, presence: true` declares one Validation per
/// ATTRIBUTE, and `ingest_model_body_item` can only answer with one —
/// its own comment said the tail was dropped and that "no real fixture
/// triggers this yet". campfire's `Opengraph::Metadata` triggers it:
/// `validates_presence_of :title, :url, :description` must fault all
/// three, and the test reads `errors.full_messages` for two of them.
///
/// The `validates_*_of` family is the same declaration in Rails' older
/// spelling — `validates_presence_of :a` IS `validates :a, presence:
/// true` — so it lands here rather than growing a second rule table.
/// Presence and absence stay BARE SYMBOLS ONLY: an options hash
/// (`allow_nil:`, `if:`, `on:`) narrows the check, and that call falls
/// through to the unsupported-DSL ledger rather than being flattened
/// into an unconditional one. Numericality, inclusion, and format use
/// the same option parse as `validates`.
thread_local! {
    /// Set while a model's own class body is classified, not a concern's `included do` or a macro expansion.
    static CLASSIFYING_MODEL_BODY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A model's own state-machine block, by its call's offset: its recorded gap is withdrawn if the class body replays it.
    static DEFERRED_STATE_MACHINES: std::cell::RefCell<Vec<(crate::span::FileId, u32, String, IngestError)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Forget what an earlier ingest attempt on this thread left queued.
pub(super) fn reset_deferred_state_machines() {
    DEFERRED_STATE_MACHINES.with(|d| d.borrow_mut().clear());
}

/// Withdraw the gap of each model state-machine block the class body replays (`app_extension_calls`): the gem's
/// class method runs it as Ruby does.
pub(super) fn report_unreplayed_state_machines(app: &crate::App) {
    let deferred = DEFERRED_STATE_MACHINES.with(|d| std::mem::take(&mut *d.borrow_mut()));
    for (file, start, method, gap) in deferred {
        let replayed = app.models.iter().flat_map(|m| m.body.iter()).any(|item| matches!(item,
            ModelBodyItem::Unknown { expr, .. } if expr.span.file == file && expr.span.start == start
                && expr.decisions & crate::expr::REPLAYED_CLASS_BODY != 0
                && matches!(&*expr.node, crate::expr::ExprNode::Send { method: m, .. } if m.as_str() == method)));
        if replayed {
            super::survey::forget(&gap);
        }
    }
}

pub(super) fn ingest_model_body_items(
    stmt: &Node<'_>,
    owner: &ClassId,
    file: &str,
    leading_comments: Vec<Comment>,
    class_attr_defaults: Option<&mut IndexMap<Symbol, Expr>>,
    class_consts: &ClassConsts,
) -> IngestResult<Vec<ModelBodyItem>> {
    use crate::dialect::{Validation, ValidationRule};
    let span = Span {
        file: super::sources::file_id(file),
        start: stmt.location().start_offset() as u32,
        end: stmt.location().end_offset() as u32,
    };
    // `alias new old` in an `included do` block, as the model body walk records it.
    if let Some(alias) = stmt.as_alias_method_node()
        && let Some((to, from)) = super::library_class::alias_keyword_name(&alias.new_name()).zip(super::library_class::alias_keyword_name(&alias.old_name()))
    {
        return Ok(vec![ModelBodyItem::Alias {
            new: crate::ident::Symbol::from(to.as_str()),
            old: crate::ident::Symbol::from(from.as_str()),
            leading_comments,
            leading_blank_line: false,
            span,
        }]);
    }
    // `serialize`, `scope`, association macros (`belongs_to`, `has_one`, `has_many`),
    // and `validates` beside or instead of `define_method`s.
    enum Unrolled {
        Serialize(Expr),
        Scope(crate::dialect::Scope),
        Association(crate::dialect::Association, Span),
        Validations(Vec<crate::dialect::Validation>, Span),
    }
    let mut macros = Vec::new();
    if let Some(methods) = super::define_method_loop::unroll_with_macros(stmt, owner, file, &mut macros)
        && let Some(unrolled) = macros
            .into_iter()
            .map(|expr| match &*expr.node {
                ExprNode::Send { recv: None, method, .. } if method.as_str() == "serialize" => Some(Unrolled::Serialize(expr)),
                ExprNode::Send { recv: None, method, .. } if method.as_str() == "scope" => unrolled_scope(&expr).map(Unrolled::Scope),
                ExprNode::Send { recv: None, method, .. }
                    if matches!(method.as_str(), "belongs_to" | "has_one" | "has_many") =>
                {
                    unrolled_association(&expr, owner).map(|assoc| Unrolled::Association(assoc, expr.span))
                }
                ExprNode::Send { recv: None, method, .. } if method.as_str() == "validates" => {
                    unrolled_validations(&expr).map(|vs| Unrolled::Validations(vs, expr.span))
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
    {
        let mut leading = Some(leading_comments);
        let mut items: Vec<ModelBodyItem> = Vec::new();
        for item in unrolled {
            let leading_comments = leading.take().unwrap_or_default();
            match item {
                Unrolled::Serialize(expr) => {
                    items.push(ModelBodyItem::Unknown { expr, leading_comments, leading_blank_line: false });
                }
                Unrolled::Scope(scope) => {
                    items.push(ModelBodyItem::Scope { scope, leading_comments, leading_blank_line: false });
                }
                Unrolled::Association(assoc, assoc_span) => {
                    items.push(ModelBodyItem::Association { assoc, leading_comments, leading_blank_line: false, span: assoc_span });
                }
                Unrolled::Validations(vs, val_span) => {
                    items.extend(validation_items(vs, leading_comments, val_span));
                }
            }
        }
        for method in methods {
            items.push(ModelBodyItem::Method { method, leading_comments: leading.take().unwrap_or_default(), leading_blank_line: false });
        }
        return Ok(items);
    }
    if let Some(call) = stmt.as_call_node() {
        if with_options::is_with_options(&call) {
            return match with_options::expand(&call, &[], owner, file, class_consts) {
                Ok(items) => Ok(items),
                // In a spliced load hook, the hook reports it as an error.
                Err(err @ IngestError::Unsupported { .. }) if super::load_hooks::in_hook() => Err(err),
                // Declined: reported with what blocked it, and dropped like
                // any unlowered model DSL (none of its calls is kept).
                Err(IngestError::Unsupported { message, .. }) => {
                    let mut diagnostic =
                        crate::diagnostic::Diagnostic::unsupported(span, None, "with_options", message.clone());
                    diagnostic.severity = crate::diagnostic::Severity::Warning;
                    super::prism::push(diagnostic);
                    super::survey::record(&IngestError::Unsupported { file: file.into(), message });
                    Ok(Vec::new())
                }
                Err(err) => Err(err),
            };
        }
        if call.receiver().is_none()
            && let Some(source) = validations::validates_of_as_validates(&call, file)
        {
            let parsed = super::prism::parse_silent(source.as_bytes());
            let program = parsed.node();
            if parsed.errors().next().is_none()
                && let Some(stmt) = program.as_program_node().and_then(|p| p.statements().body().iter().next())
            {
                let mut items = ingest_model_body_items(&stmt, owner, file, leading_comments, class_attr_defaults, class_consts)?;
                for item in &mut items {
                    if let ModelBodyItem::Validation { span: at, .. } = item {
                        *at = span;
                    }
                }
                return Ok(items);
            }
        }
        if call.receiver().is_none() {
            let name = constant_id_str(&call.name()).to_string();
            let of_kind = match name.as_str() {
                "validates_numericality_of" => Some(ValidatesKind::Numericality),
                "validates_inclusion_of" => Some(ValidatesKind::Inclusion),
                "validates_exclusion_of" => Some(ValidatesKind::Exclusion),
                "validates_format_of" => Some(ValidatesKind::Format),
                _ => None,
            };
            if name == "validates" || of_kind.is_some() {
                let kind = of_kind.unwrap_or(ValidatesKind::Map);
                match parse_validates_call(&call, file, kind, class_consts) {
                    ParsedValidates::Gap => return Ok(Vec::new()),
                    ParsedValidates::Modeled(parsed) if !parsed.is_empty() => {
                        return Ok(validation_items(parsed, leading_comments, span));
                    }
                    // The lowered rules, and the call itself for its custom
                    // keys (`ingest::each_validator` lowers or reports them).
                    ParsedValidates::Custom(parsed, keys, kept) => {
                        if !kept.is_empty() {
                            return validations::split_custom_call(&call, owner, file, leading_comments, class_consts, &keys, &kept);
                        }
                        let mut items = validation_items(parsed, leading_comments, span);
                        let expr = ingest_expr(stmt, file)?;
                        let text = String::from_utf8_lossy(call.location().as_slice()).into_owned();
                        super::each_validator::note(expr.span, text, keys, kept);
                        items.push(ModelBodyItem::Unknown { expr, leading_comments: Vec::new(), leading_blank_line: false });
                        return Ok(items);
                    }
                    ParsedValidates::Decline | ParsedValidates::Modeled(_) => {}
                }
            }
            let rule = match name.as_str() {
                "validates_presence_of" => Some(ValidationRule::Presence),
                "validates_absence_of" => Some(ValidationRule::Absence),
                _ => None,
            };
            let parsed: Vec<Validation> = if let Some(rule) = rule.clone() {
                let args: Vec<Node<'_>> = call
                    .arguments()
                    .map(|a| a.arguments().iter().collect())
                    .unwrap_or_default();
                let attrs: Vec<Symbol> = args
                    .iter()
                    .filter_map(|a| symbol_value(a).map(|s| Symbol::from(s.as_str())))
                    .collect();
                if attrs.len() == args.len() && !attrs.is_empty() {
                    attrs
                        .into_iter()
                        .map(|attribute| Validation {
                            prepend: false,
                            attribute,
                            rules: vec![rule.clone()],
                            if_cond: None,
                            unless_cond: None,
                            message: None,
                            message_key: None,
                            message_translation: None,
                            message_proc: None,
                            strict: None,
                        })
                        .collect()
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            if parsed.len() > 1 || (rule.is_some() && !parsed.is_empty()) {
                return Ok(validation_items(parsed, leading_comments, span));
            }
            // `cattr_*` / `mattr_*` — same class-attr expansion library
            // ingest applies. Plain `attr_*` stays Unknown: concern
            // `included` blocks share this walker, and expanding those
            // into Method items breaks `included_has_accessor` /
            // visibility gating for `private;` inside `included`.
            if matches!(
                name.as_str(),
                "cattr_reader"
                    | "cattr_writer"
                    | "cattr_accessor"
                    | "mattr_reader"
                    | "mattr_writer"
                    | "mattr_accessor"
            ) {
                match expand_mattr_cattr(
                    &call,
                    owner,
                    file,
                    leading_comments.clone(),
                    class_attr_defaults,
                )? {
                    Some(out) => return Ok(out),
                    None => {} // unsupported options — fall through Unknown
                }
            }
            if matches!(name.as_str(), "broadcasts_refreshes" | "broadcasts_refreshes_to")
                && call.block().is_none()
            {
                if let Some(out) = expand_broadcasts_refreshes(
                    &call,
                    name.as_str(),
                    owner,
                    file,
                    leading_comments.clone(),
                    span,
                )? {
                    return Ok(out);
                }
            }
        }
    }
    let mut items = vec![ingest_model_body_item(stmt, owner, file, leading_comments, class_consts)?];
    crate::dialect::replace_validation_callbacks(&mut items);
    Ok(items)
}

/// Expand turbo-rails' `broadcasts_refreshes` / `broadcasts_refreshes_to`
/// declarations into their equivalent `after_*_commit` callbacks calling
/// `::Turbo::StreamsChannel.broadcast_refresh_later_to` / `broadcast_refresh_to`.
fn expand_broadcasts_refreshes(
    call: &ruby_prism::CallNode<'_>,
    name: &str,
    owner: &ClassId,
    file: &str,
    leading_comments: Vec<Comment>,
    span: Span,
) -> IngestResult<Option<Vec<ModelBodyItem>>> {
    let args: Vec<Node<'_>> = call
        .arguments()
        .map(|a| a.arguments().iter().collect())
        .unwrap_or_default();
    let mk = |node: ExprNode| Expr::new(span, node);
    let streams_channel = || {
        mk(ExprNode::Const {
            path: vec![Symbol::from("::Turbo"), Symbol::from("StreamsChannel")],
        })
    };
    let make_commit = |hook: &str, method: &str, target_expr: Expr, comments: Vec<Comment>| {
        let suppressed = mk(ExprNode::Send {
            recv: Some(mk(ExprNode::Const {
                path: vec![Symbol::from("ActiveRecord"), Symbol::from("Base")],
            })),
            method: Symbol::from("suppressing_turbo_broadcasts?"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        });
        let broadcast_call = mk(ExprNode::Send {
            recv: Some(streams_channel()),
            method: Symbol::from(method),
            args: vec![target_expr],
            block: None,
            parenthesized: true,
        });
        let guarded_call = mk(ExprNode::If {
            cond: suppressed,
            then_branch: mk(ExprNode::Lit { value: Literal::Nil }),
            else_branch: broadcast_call,
        });
        let block = mk(ExprNode::Lambda {
            params: Vec::new(),
            rest_param: None,
            extra_params: Vec::new(),
            block_param: None,
            block_locals: Vec::new(),
            body: guarded_call,
            block_style: crate::expr::BlockStyle::Brace,
        });
        ModelBodyItem::Unknown {
            expr: mk(ExprNode::Send {
                recv: None,
                method: Symbol::from(hook),
                args: Vec::new(),
                block: Some(block),
                parenthesized: false,
            }),
            leading_comments: comments,
            leading_blank_line: false,
        }
    };

    if name == "broadcasts_refreshes" {
        if args.len() > 1 {
            return Ok(None);
        }
        let create_stream = if let Some(arg) = args.first() {
            ingest_expr(arg, file)?
        } else {
            let plural_name = crate::naming::pluralize_snake(
                &owner
                    .0
                    .as_str()
                    .trim_start_matches("::")
                    .replace("::", "_"),
            );
            mk(ExprNode::Lit {
                value: Literal::Str { value: plural_name },
            })
        };
        return Ok(Some(vec![
            make_commit("after_create_commit", "broadcast_refresh_later_to", create_stream, leading_comments),
            make_commit("after_update_commit", "broadcast_refresh_later_to", mk(ExprNode::SelfRef), Vec::new()),
            make_commit("after_destroy_commit", "broadcast_refresh_to", mk(ExprNode::SelfRef), Vec::new()),
        ]));
    }

    // `broadcasts_refreshes_to(stream)` — symbol association/method name,
    // literal stream string, or 0/1-param lambda.
    if args.len() != 1 {
        return Ok(None);
    }
    let stream_arg = &args[0];
    let target_expr = if let Some(sym) = symbol_value(stream_arg) {
        mk(ExprNode::Send {
            recv: Some(mk(ExprNode::SelfRef)),
            method: Symbol::from(sym.as_str()),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        })
    } else {
        let ingested = ingest_expr(stream_arg, file)?;
        match &*ingested.node {
            ExprNode::Lambda { params, rest_param, extra_params, .. }
                if rest_param.is_none() && extra_params.is_empty() && params.len() <= 1 =>
            {
                let call_args = if params.is_empty() { vec![] } else { vec![mk(ExprNode::SelfRef)] };
                mk(ExprNode::Send {
                    recv: Some(ingested),
                    method: Symbol::from("call"),
                    args: call_args,
                    block: None,
                    parenthesized: true,
                })
            }
            _ => ingested,
        }
    };
    Ok(Some(vec![make_commit(
        "after_commit",
        "broadcast_refresh_later_to",
        target_expr,
        leading_comments,
    )]))
}

/// What a `cattr_*` / `mattr_*` declaration's default does to a class
/// variable a seed may already hold. Rails' answer is `class_variable_set(sym,
/// default) unless default.nil? && class_variable_defined?(sym)`: the
/// VALUE decides, not whether an argument was written.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Seed {
    /// No default (`cattr_writer :cap`; the synthetic nil placeholder the
    /// collectors store): sets the variable only where nothing has.
    Absent,
    /// A literal `nil`: never replaces a variable something defined.
    Nil,
    /// A value that cannot be nil (a non-nil literal, a collection
    /// literal, a lambda): always replaces.
    Fixed,
    /// A constant, a call…: it may evaluate to nil, so whether
    /// it replaces an earlier seed is only known when nothing is seeded.
    Computed,
}

impl Seed {
    pub(super) fn of(value: &Expr) -> Self {
        if value.span.is_synthetic() {
            return Seed::Absent;
        }
        match &*value.node {
            ExprNode::Lit { value: Literal::Nil } => Seed::Nil,
            // A literal of any other kind, and a literal collection, are
            // values that cannot be nil.
            ExprNode::Lit { .. } | ExprNode::Array { .. } | ExprNode::Hash { .. } | ExprNode::Lambda { .. } => Seed::Fixed,
            _ => Seed::Computed,
        }
    }
}

/// `mattr_*` / `cattr_*` with documented Rails defaults: `default:` and a
/// parameterless block. Other kwargs (`instance_reader:`, splats, …) stay
/// unexpanded so a partial reader cannot drop the initializer.
///
/// Shared with the concern collector: `included do cattr_accessor :cap,
/// default: 3 end` runs on each includer exactly as a model's own
/// declaration does, and needs the seed carried beside the accessors.
pub(super) fn expand_mattr_cattr(
    call: &ruby_prism::CallNode<'_>,
    owner: &ClassId,
    file: &str,
    leading_comments: Vec<Comment>,
    class_attr_defaults: Option<&mut IndexMap<Symbol, Expr>>,
) -> IngestResult<Option<Vec<ModelBodyItem>>> {
    let name = constant_id_str(&call.name());
    let mut names: Vec<Symbol> = Vec::new();
    let mut default: Option<Expr> = None;
    let mut unsupported = false;
    if let Some(args) = call.arguments() {
        for arg in args.arguments().iter() {
            if let Some(s) = symbol_value(&arg) {
                names.push(Symbol::from(s));
                continue;
            }
            if let Some(hash) = arg.as_keyword_hash_node() {
                for element in hash.elements().iter() {
                    let Some(assoc) = element.as_assoc_node() else {
                        unsupported = true;
                        break;
                    };
                    match symbol_value(&assoc.key()).as_deref() {
                        Some("default") if default.is_none() => {
                            // Strict top-level + nested survey recovery:
                            // `ingest_expr_strict` still recurses through
                            // `ingest_expr`, which can substitute nil under
                            // survey — reject if the collector grew.
                            let before = super::survey::recorded().len();
                            match ingest_expr_strict(&assoc.value(), file) {
                                Ok(expr)
                                    if !super::survey::is_active()
                                        || super::survey::recorded().len() == before =>
                                {
                                    default = Some(expr);
                                }
                                Ok(_) => unsupported = true,
                                Err(err) => {
                                    if super::survey::is_active() {
                                        super::survey::record(&err);
                                    }
                                    unsupported = true;
                                }
                            }
                        }
                        _ => unsupported = true,
                    }
                }
                continue;
            }
            unsupported = true;
        }
    }
    if let Some(block) = call.block() {
        let Some(block_node) = block.as_block_node() else {
            return Ok(None);
        };
        if block_node.parameters().is_some() || default.is_some() {
            return Ok(None);
        }
        let Some(body) = block_node.body() else {
            return Ok(None);
        };
        let before = super::survey::recorded().len();
        match ingest_expr_strict(&body, file) {
            Ok(expr)
                if !super::survey::is_active()
                    || super::survey::recorded().len() == before =>
            {
                default = Some(expr);
            }
            Ok(_) => return Ok(None),
            Err(err) => {
                if super::survey::is_active() {
                    super::survey::record(&err);
                }
                return Ok(None);
            }
        }
    }
    if unsupported || names.is_empty() {
        return Ok(None);
    }
    // A non-nil / block default needs a home on the model; concern
    // collectors that cannot carry class-variable seeds leave the
    // declaration unexpanded. Plain mattr/cattr still expand accessors.
    if default.is_some() && class_attr_defaults.is_none() {
        return Ok(None);
    }
    if let Some(defaults) = class_attr_defaults {
        // Rails `cattr_*` (`mattr_reader`'s twin) decides a declaration by
        // the VALUE of its default (`class_variable_set(...) unless
        // sym_default_value.nil? && class_variable_defined?`): a non-nil
        // default always sets, while no default — and an explicit
        // `default: nil` — sets only a variable nothing has defined yet
        // (`cattr_reader :cap, default: 3; cattr_writer :cap` stays 3).
        // Two declarations that both set it are decided by which runs
        // last; a default this cannot evaluate (a constant, a call)
        // might be nil, so it must not be guessed. `@@` storage
        // still needs a seed for its first read (unlike `@ivar`), so an
        // absent default seeds nil where nothing has.
        match default {
            Some(default) => {
                let seed = Seed::of(&default);
                for attr in &names {
                    let Some(existing) = defaults.get(attr) else {
                        defaults.insert(attr.clone(), default.clone());
                        continue;
                    };
                    if seed == Seed::Nil {
                        // `nil` never replaces a defined class variable.
                        continue;
                    }
                    if matches!(Seed::of(existing), Seed::Absent | Seed::Nil) {
                        // Nothing has set the variable yet, so this does.
                        defaults.insert(attr.clone(), default.clone());
                        continue;
                    }
                    if seed == Seed::Computed {
                        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                            super::util::node_span(&call.as_node(), file),
                            None,
                            "cattr_accessor",
                            format!(
                                "`{}` is declared again with a default this cannot evaluate, so whether it replaces the earlier seed cannot be established here",
                                attr.as_str(),
                            ),
                        ));
                        continue;
                    }
                    // Both set the variable: the later declaration, which
                    // is this one, wins.
                    defaults.insert(attr.clone(), default.clone());
                }
            }
            None => {
                for attr in &names {
                    defaults.entry(attr.clone()).or_insert_with(|| {
                        Expr::new(
                            Span::synthetic(),
                            ExprNode::Lit {
                                value: Literal::Nil,
                            },
                        )
                    });
                }
            }
        }
    }
    let want_reader = name.ends_with("_reader") || name.ends_with("_accessor");
    let want_writer = name.ends_with("_writer") || name.ends_with("_accessor");
    let mut out = Vec::new();
    for (i, attr) in names.iter().enumerate() {
        let lead = if i == 0 {
            leading_comments.clone()
        } else {
            Vec::new()
        };
        // Class side owns `@@attr` (shared across the hierarchy). Instance
        // side delegates to `self.class`, matching Rails' mattr/cattr
        // copies without placing a per-instance ivar.
        let mut first_method = true;
        let mut push = |method: crate::dialect::MethodDef| {
            out.push(ModelBodyItem::Method {
                method,
                leading_comments: if first_method {
                    lead.clone()
                } else {
                    Vec::new()
                },
                leading_blank_line: false,
            });
            first_method = false;
        };
        if want_reader {
            push(super::library_class::synth_mattr_reader(
                owner,
                attr,
                crate::dialect::MethodReceiver::Class,
            ));
            push(synth_mattr_instance_reader(owner, attr));
        }
        if want_writer {
            push(super::library_class::synth_mattr_writer(
                owner,
                attr,
                crate::dialect::MethodReceiver::Class,
            ));
            push(synth_mattr_instance_writer(owner, attr));
        }
    }
    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(out))
    }
}

/// `private` then `attr_reader :queue_adapter` (MissionControl::Jobs::RecurringTask): the
/// readers as methods, each to carry its own visibility, which a class-body `attr_*`
/// statement has nowhere to hold.
fn restricted_attr_methods(expr: &Expr, owner: &ClassId, columns: &Row, attributes: &[Symbol]) -> Option<Vec<crate::dialect::MethodDef>> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    // Not a writer: mass assignment refuses a private writer's key in Rails, which the model lowering does not model, so `check_model_item` still refuses one.
    if method.as_str() != "attr_reader" {
        return None;
    }
    args.iter()
        .map(|arg| match &*arg.node {
            // Not over a column or an `attribute`: Rails' reader then reads an ivar the record never sets, which the attribute reader the lowering keeps would not.
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if !columns.fields.contains_key(value) && !attributes.contains(value) => {
                Some(super::library_class::synth_attr_reader(owner, value, crate::dialect::MethodReceiver::Instance))
            }
            _ => None,
        })
        .collect()
}

fn synth_mattr_instance_reader(owner: &ClassId, name: &Symbol) -> crate::dialect::MethodDef {
    use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, MethodVisibility};
    MethodDef {
        name_span: Span::synthetic(),
        name: name.clone(),
        receiver: MethodReceiver::Instance,
        visibility: MethodVisibility::Public,
        params: vec![],
        unsupported_formals: None,
        has_anonymous_block: false,
        body: Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                        method: Symbol::from("class"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                )),
                method: name.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::AttributeReader,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

fn synth_mattr_instance_writer(owner: &ClassId, name: &Symbol) -> crate::dialect::MethodDef {
    use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, MethodVisibility, Param};
    use crate::ident::VarId;
    let value = Symbol::from("value");
    MethodDef {
        name_span: Span::synthetic(),
        name: Symbol::from(format!("{}=", name.as_str())),
        receiver: MethodReceiver::Instance,
        visibility: MethodVisibility::Public,
        params: vec![Param::positional(value.clone())],
        unsupported_formals: None,
        has_anonymous_block: false,
        body: Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)),
                        method: Symbol::from("class"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                )),
                method: Symbol::from(format!("{}=", name.as_str())),
                args: vec![Expr::new(
                    Span::synthetic(),
                    ExprNode::Var {
                        id: VarId(0),
                        name: value,
                    },
                )],
                block: None,
                parenthesized: false,
            },
        ),
        signature: None,
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::AttributeWriter,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `leading_comments` is attached regardless of variant so every item
/// keeps its inline docs.
pub(super) fn ingest_model_body_item(
    stmt: &Node<'_>,
    owner: &ClassId,
    file: &str,
    leading_comments: Vec<Comment>,
    class_consts: &ClassConsts,
) -> IngestResult<ModelBodyItem> {
    // Span of the whole statement — the typed variants (Association /
    // Validation / Callback) drop the source Expr during recognition,
    // so the declaration's location rides the ModelBodyItem wrapper.
    let span = Span {
        file: super::sources::file_id(file),
        start: stmt.location().start_offset() as u32,
        end: stmt.location().end_offset() as u32,
    };
    if let Some(call) = stmt.as_call_node() {
        if call.receiver().is_some() {
            return Ok(ModelBodyItem::Unknown {
                expr: ingest_expr(stmt, file)?,
                leading_comments,
                leading_blank_line: false,
            });
        }
        let method = constant_id_str(&call.name()).to_string();
        if let Some(assoc) = parse_association(&call, owner, &method, file, class_consts) {
            return Ok(ModelBodyItem::Association { assoc, leading_blank_line: false, leading_comments, span });
        }
        // `validate :method_name, :other` — the CUSTOM-validator form,
        // where each symbol names an instance method that adds to
        // `errors` itself. Distinct from `validates` (attribute + rules)
        // and carried as `ValidationRule::Custom`, a variant the dialect
        // and `lower::validations` have always had and nothing ever
        // produced.
        //
        // Bare symbols, plus `if:`/`unless:` naming a predicate (`validate
        // :no_overlap, if: :validate_overlap?` was dropped, so the check
        // never ran). `validate :x, on: :update` runs on one persistence
        // context, and running it unconditionally would reject records
        // Rails accepts: that keeps today's behaviour (the call falls
        // through to the unsupported-DSL ledger) rather than being
        // silently promoted to an always-on check.
        if method == "validate" {
            let symbols: Vec<Symbol> = call
                .arguments()
                .map(|args| {
                    args.arguments()
                        .iter()
                        .filter_map(|a| symbol_value(&a).map(|s| Symbol::from(s.as_str())))
                        .collect()
                })
                .unwrap_or_default();
            let arg_count = call
                .arguments()
                .map(|args| args.arguments().iter().count())
                .unwrap_or(0);
            // `if: :pred` / `unless: :pred` ride along on the rule; a
            // zero-arity lambda/proc condition is the guard expression
            // `callback_condition` builds, carried on the Validation the
            // way `validates` carries one, and `on: :create`/`:update`
            // joins `if:` as the `persisted?` test `validates` uses. Any
            // other option — `on: :custom`, a lambda that takes the
            // record — keeps the call out.
            let mut if_method: Option<Symbol> = None;
            let mut unless_method: Option<Symbol> = None;
            let mut if_cond: Option<Expr> = None;
            let mut unless_cond: Option<Expr> = None;
            let mut on_guard: Option<Expr> = None;
            let mut prepend = false;
            let mut options_ok = true;
            let mut option_args = 0usize;
            if let Some(args) = call.arguments() {
                for a in args.arguments().iter() {
                    let Some(kw) = a.as_keyword_hash_node() else { continue };
                    option_args += 1;
                    for el in kw.elements().iter() {
                        let Some(assoc) = el.as_assoc_node() else {
                            options_ok = false;
                            continue;
                        };
                        let key = symbol_value(&assoc.key());
                        let value = symbol_value(&assoc.value()).map(|v| Symbol::from(v.as_str()));
                        match (key.as_deref(), value) {
                            (Some("prepend"), _) => match class_consts.truthiness(&assoc.value()) {
                                Some(flag) => prepend = flag,
                                None => super::prism::push(crate::diagnostic::Diagnostic {
                                    span,
                                    kind: crate::diagnostic::DiagnosticKind::IgnoredValidatorOption {
                                        validator: Symbol::from("validate"),
                                        option: Symbol::from("prepend"),
                                        hint: None,
                                    },
                                    severity: crate::diagnostic::Severity::Warning,
                                    message: "prepend value cannot be resolved; validation is kept in ordinary registration order".into(),
                                }),
                            },
                            (Some("if"), Some(v)) => if_method = Some(v),
                            (Some("unless"), Some(v)) => unless_method = Some(v),
                            (Some("if"), None) => match condition_option("if", &assoc.value(), file) {
                                Some(c) => if_cond = Some(c),
                                None => options_ok = false,
                            },
                            (Some("unless"), None) => match condition_option("unless", &assoc.value(), file) {
                                Some(c) => unless_cond = Some(c),
                                None => options_ok = false,
                            },
                            (Some("on"), _) => match context_guard(&assoc.value()) {
                                Some(g) => on_guard = g,
                                None => options_ok = false,
                            },
                            _ => options_ok = false,
                        }
                    }
                }
            }
            if options_ok && !symbols.is_empty() && symbols.len() + option_args == arg_count {
                // ONE Validation carrying one Custom rule per symbol:
                // this function returns a single body item, and
                // `push_validate_method` walks `rules`, so the list
                // rides where it is already read. The attribute names
                // the first method — a custom validator faults whatever
                // field it likes, so there is no attribute to record,
                // and leaving it self-describing beats a placeholder.
                let attribute = symbols[0].clone();
                return Ok(ModelBodyItem::Validation {
                    validation: crate::dialect::Validation {
                        prepend,
                        attribute,
                        rules: symbols
                            .into_iter()
                            .map(|m| crate::dialect::ValidationRule::Custom {
                                method: m,
                                if_method: if_method.clone(),
                                unless_method: unless_method.clone(),
                            })
                            .collect(),
                        if_cond: and_guard(on_guard, if_cond),
                        unless_cond,
                        message: None,
                        message_key: None,
                        message_translation: None,
                        message_proc: None,
                        strict: None,
                    },
                    leading_comments,
                    leading_blank_line: false,
                    span,
                });
            }
        }
        if method == "scope" {
            if let Some(scope) = parse_scope(&call, file)? {
                return Ok(ModelBodyItem::Scope { scope, leading_blank_line: false, leading_comments });
            }
        }
        if let Some(callback) = parse_callback(&call, &method, file) {
            return Ok(ModelBodyItem::Callback { callback, leading_blank_line: false, leading_comments, span });
        }
        // The same classifier sees model declarations and a concern's
        // `included do`. Record before the latter drops the Unknown,
        // and before ingesting a block that may contain further gaps.
        // Name the DSL shape, not unverified gem ownership. A model's own
        // call is judged once the class-body replay is decided
        // (`app::report_unreplayed_state_machines`).
        if matches!(method.as_str(), "aasm" | "state_machine")
            && call.block().and_then(|b| b.as_block_node()).is_some()
        {
            let gap = IngestError::Unsupported {
                file: file.into(),
                message: format!("state-machine DSL block `{method}` is not modeled"),
            };
            super::survey::record(&gap);
            if CLASSIFYING_MODEL_BODY.with(|c| c.get()) {
                DEFERRED_STATE_MACHINES.with(|d| d.borrow_mut().push((super::sources::file_id(file), call.location().start_offset() as u32, method.to_string(), gap)));
            }
        }
        return Ok(ModelBodyItem::Unknown {
            expr: ingest_expr(stmt, file)?,
            leading_comments,
            leading_blank_line: false,
        });
    }
    if let Some(def) = stmt.as_def_node() {
        return Ok(ModelBodyItem::Method {
            method: ingest_method(&def, file)?,
            leading_comments,
            leading_blank_line: false,
        });
    }
    Ok(ModelBodyItem::Unknown {
        expr: ingest_expr(stmt, file)?,
        leading_comments,
        leading_blank_line: false,
    })
}

/// Expand `enum :status, %i[active deactivated banned]` into the DSL it
/// stands for: one scope, one predicate and one bang writer per label.
///
/// Returns `None` when the statement isn't an `enum` call, so callers
/// can fall through to the normal classifier.
///
/// Desugaring into `Scope` + `Method` items — rather than adding a
/// `ModelBodyItem::Enum` and teaching thirteen emitters to expand it —
/// buys the whole existing pipeline for free: scopes already lower to
/// relation-returning class methods (with `__scope_` delegates), and
/// predicate bodies are ordinary column comparisons.
///
/// **Stored values, not labels.** The generated bodies compare and
/// query against what the column holds (`status == 0`), which is what
/// makes them correct without an enum type at runtime. The divergence
/// from Rails is the attribute reader: `user.status` yields `0` here
/// and `"active"` there. Rails' own `enum` maps at every boundary; that
/// mapping (for hand-written `where(role: :bot)` and `update!(status:
/// :deactivated)` sites) is a separate, type-aware pass.
pub(super) struct EnumExpansion {
    pub column: Symbol,
    /// Label → stored value, in declaration order. `None` when some
    /// stored value is only known at runtime (`Status::ARCHIVED` from
    /// another file): the scopes and predicates still carry it as an
    /// expression, but the label → literal table other passes rewrite
    /// hand-written sites with (`where(status: :archived)`) must be
    /// complete or absent, so a partial one is never recorded.
    pub mapping: Option<Vec<(String, Literal)>>,
    pub default: Option<Literal>,
    pub items: Vec<ModelBodyItem>,
    /// `validate: true`: see `Model::enum_validated`.
    pub validated: bool,
}

/// Table payload of [`EnumExpansion`] without the generated items.
/// Captured from a concern `included do` so the splice can fold the
/// mapping into each includer's `enums` / `enum_defaults`.
#[derive(Clone, Debug)]
pub struct ConcernEnumDecl {
    pub column: Symbol,
    pub mapping: Vec<(String, Literal)>,
    pub default: Option<Literal>,
    pub validated: bool,
}

/// One class-body DSL expansion — `delegated_type` then `enum`. Both
/// ingest walks call [`expand_class_body_dsl`] instead of growing a
/// third parallel `match`.
pub(super) enum ClassBodyExpansion {
    DelegatedType(Vec<ModelBodyItem>),
    Enum(EnumExpansion),
}

pub(super) fn expand_class_body_dsl(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    leading_comments: &[Comment],
    class_consts: &ClassConsts,
    resolve_constant: &impl Fn(&Node<'_>) -> Option<Vec<(String, Literal)>>,
) -> IngestResult<Option<ClassBodyExpansion>> {
    match super::delegated_type::expand_delegated_type_decl(
        call,
        file,
        leading_comments,
        class_consts,
        resolve_constant,
    )? {
        Some(items) => return Ok(Some(ClassBodyExpansion::DelegatedType(items))),
        None => {}
    }
    match expand_enum_decl(call, file, leading_comments, class_consts, resolve_constant)? {
        Some(exp) => Ok(Some(ClassBodyExpansion::Enum(exp))),
        None => Ok(None),
    }
}

/// The same syntax contract serves expansion and post-ingest validation.
/// Validation reads declarations only, never reconstructs model IR.
struct EnumDeclaration<'pr> {
    column: String,
    mapping: Node<'pr>,
    prefix: String,
    suffix: String,
    /// The label `default:` names, which seeds a new record over the
    /// column default. Computed here because only this parse sees the
    /// options hash.
    default_label: Option<String>,
    /// Rails `scopes:` / `instance_methods:` (default true). Named
    /// fields so a new option cannot vanish the way `default:` did.
    scopes: bool,
    instance_methods: bool,
    validate: EnumValidate,
}

fn enum_declaration<'pr>(call: &ruby_prism::CallNode<'pr>) -> Option<EnumDeclaration<'pr>> {
    if call.receiver().is_some() || constant_id_str(&call.name()) != "enum" {
        return None;
    }
    let args = call.arguments()?;
    let all_args = args.arguments();
    let mut iter = all_args.iter();
    let first = iter.next()?;

    // Two spellings: `enum :status, <mapping>, **opts` (Rails 7) and the
    // older `enum status: <mapping>, **opts`, where the column and its
    // mapping are the first pair of one keyword hash.
    let (column, mapping_node, prefix, suffix, default_label, scopes, instance_methods, validate) =
        match symbol_value(&first) {
            Some(col) => {
                let column: String = col;
                let mapping = iter.next();
                let opts = iter.next();
                match opts.as_ref().and_then(|o| o.as_keyword_hash_node()) {
                    Some(kh) => {
                        let (p, s) = enum_affixes(&kh.elements(), &column);
                        (
                            column,
                            mapping,
                            p,
                            s,
                            enum_default_label(&kh.elements()),
                            enum_bool_option(&kh.elements(), "scopes", true),
                            enum_bool_option(&kh.elements(), "instance_methods", true),
                            enum_validate_option(&kh.elements()),
                        )
                    }
                    None => (column, mapping, String::new(), String::new(), None, true, true, EnumValidate::No),
                }
            }
            None => {
                let kh = first.as_keyword_hash_node()?;
                let elements = kh.elements();
                let pair = elements.iter().next()?.as_assoc_node()?;
                let column = symbol_value(&pair.key())?;
                let (prefix, suffix) = enum_affixes(&elements, &column);
                (
                    column,
                    Some(pair.value()),
                    prefix,
                    suffix,
                    enum_default_label(&elements),
                    enum_bool_option(&elements, "scopes", true),
                    enum_bool_option(&elements, "instance_methods", true),
                    enum_validate_option(&elements),
                )
            }
        };
    Some(EnumDeclaration {
        column,
        mapping: mapping_node?,
        prefix,
        suffix,
        default_label,
        scopes,
        instance_methods,
        validate,
    })
}

fn enum_mapping_error(file: &str, column: &str) -> IngestError {
    IngestError::Unsupported {
        file: file.into(),
        message: format!(
            "enum :{} mapping must be an array or hash literal (or `%w[…].index_by(&:itself)`)",
            column
        ),
    }
}

/// Re-ingesting models would duplicate diagnostics, so read their retained
/// source when consumed method overrides may invalidate a folded set.
fn folded_enum_validation_lists(
    model: &Model,
    source: &crate::span::SourceFile,
    constants: &EnumConstants,
) -> crate::det::HashMap<Span, Vec<Literal>> {
    let validations: Vec<_> = model.body.iter().filter_map(|item| match item {
        ModelBodyItem::Validation { span, .. } if !span.is_synthetic() => Some((span.start as usize, span.end as usize)),
        _ => None,
    }).collect();
    let mut uses = crate::det::HashMap::default();
    if validations.is_empty() { return uses; }
    let result = super::prism::parse_silent(source.text.as_bytes());
    let root = result.node();
    let Some((_, class)) = super::util::find_all_classes_with_scope(&root).into_iter()
        .find(|(_, class)| class.location().start_offset() == model.span.start as usize)
        else { return uses };
    let Some(body) = class.body() else { return uses };
    let stmts = flatten_statements(body);
    let owners = constants.nesting.get(&(source.path.clone(), model.span.start as usize)).cloned().unwrap_or_default();
    let mut table = ClassConsts::default();
    table.import_foreign(&stmts, constants, &owners);
    table.collect_into(&stmts, &source.path);
    table.import_owner_runtime_arrays(constants, &owners);
    table.promote_element_hash_keys(constants, &owners);
    table.import_enum_key_lists(&stmts, constants, &owners);
    struct Reads<'a> {
        table: &'a ClassConsts,
        validations: &'a [(usize, usize)],
        file: crate::span::FileId,
        inside: bool,
        uses: &'a mut crate::det::HashMap<Span, Vec<Literal>>,
    }
    impl Reads<'_> {
        fn record(&mut self, node: &Node<'_>) {
            if self.inside
                && let Some(values) = self
                    .table
                    .derived_enum_list(node)
                    .or_else(|| self.table.hash_keys_of(node))
            {
                self.uses.insert(Span { file: self.file, start: node.location().start_offset() as u32, end: node.location().end_offset() as u32 }, values);
            }
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Reads<'_> {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let before = self.inside;
            self.inside |= self.validations.iter().any(|(start, end)| node.location().start_offset() <= *start && node.location().end_offset() >= *end);
            self.record(&node.as_node());
            ruby_prism::visit_call_node(self, node);
            self.inside = before;
        }
        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            self.record(&node.as_node());
        }
        fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
            self.record(&node.as_node());
        }
    }
    let mut reads = Reads { table: &table, validations: &validations, file: model.span.file, inside: false, uses: &mut uses };
    for stmt in &stmts { ruby_prism::Visit::visit(&mut reads, stmt); }
    uses
}

fn validate_sorbet_enum_mappings(
    model: &Model,
    source: &crate::span::SourceFile,
    constants: &EnumConstants,
) -> IngestResult<()> {
    // This source was already parsed by ingest. Do not duplicate parse or
    // unrelated model diagnostics, or rebuild the model to check one mapping.
    let result = super::prism::parse_silent(source.text.as_bytes());
    let root = result.node();
    let Some((_, class)) = super::util::find_all_classes_with_scope(&root).into_iter()
        .find(|(_, class)| class.location().start_offset() == model.span.start as usize)
        else { return Ok(()) };
    let Some(body) = class.body() else { return Ok(()) };
    let owners = constants.nesting.get(&(source.path.clone(), model.span.start as usize))
        .cloned().unwrap_or_default();
    for statement in flatten_statements(body) {
        let Some(declaration) = statement.as_call_node().and_then(|call| enum_declaration(&call))
            else { continue };
        if let Some(receiver) = serialized_enum_receiver(&declaration.mapping) {
            if constants.resolve(&receiver, &owners).is_none() {
                super::survey::unwrap_or_record::<()>(Err(enum_mapping_error(
                    &source.path, &declaration.column,
                )))?;
            }
        } else if model.enums.contains_key(&Symbol::from(declaration.column.as_str()))
            && constants.enum_method_read_refused(&declaration.mapping, &owners)
        {
            super::survey::unwrap_or_record::<()>(Err(enum_mapping_error(&source.path, &declaration.column)))?;
        }
    }
    Ok(())
}

pub(super) fn expand_enum_decl(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    leading_comments: &[crate::dialect::Comment],
    class_consts: &ClassConsts,
    resolve_constant: &impl Fn(&Node<'_>) -> Option<Vec<(String, Literal)>>,
) -> IngestResult<Option<EnumExpansion>> {
    use crate::dialect::{MethodDef, MethodReceiver, Scope};
    use crate::effect::EffectSet;

    let Some(EnumDeclaration {
        column,
        mapping: mapping_node,
        prefix,
        suffix,
        default_label,
        scopes,
        instance_methods,
        validate,
    }) = enum_declaration(call)
    else {
        return Ok(None)
    };
    // `enum :status, STATUSES` — the mapping named by a constant the class
    // body assigned above (`STATUSES = %i[…].freeze`).
    let labels = if let Some(receiver) = serialized_enum_receiver(&mapping_node) {
        resolve_constant(&receiver).map(|mapping| mapping.into_iter().map(|(label, value)| (label, EnumStored::Lit(value))).collect())
    } else { match mapping_node.as_constant_read_node() {
        Some(cr) => class_consts.mappings.get(constant_id_str(&cr.name())).cloned(),
        None => enum_label_values(&mapping_node, file, class_consts, resolve_constant)?,
    }}
    .ok_or_else(|| IngestError::Unsupported {
        file: file.into(),
        message: format!(
            "enum :{} mapping must be an array or hash literal (or `%w[…].index_by(&:itself)`)",
            column
        ),
    })?;
    let labels = dedup_mapping_labels(labels);
    let all_labels = labels.clone();
    let default = default_label.and_then(|d| labels.iter().find(|(l, _)| *l == d).and_then(|(_, v)| {
        match v { EnumStored::Lit(value) => Some(value.clone()), EnumStored::Expr(_) => None }
    }));
    let literal_mapping = all_labels.iter().map(|(label, stored)| match stored {
        EnumStored::Lit(value) => Some((label.clone(), value.clone())),
        EnumStored::Expr(_) => None,
    }).collect::<Option<Vec<_>>>();
    let reads_label = literal_mapping.as_ref().is_some_and(|m| crate::dialect::enum_mapping_reads_label(m));
    // A label that is not a Ruby identifier (`32bits`, `64bits`) has no
    // predicate, scope or bang writer Ruby could name: Rails reaches them
    // through `send`, which the emit has no equivalent of. Skipped.
    let labels: Vec<(String, EnumStored)> = labels
        .into_iter()
        .filter(|(l, _)| {
            l.chars().next().map_or(false, |c| c.is_ascii_alphabetic() || c == '_')
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
        .collect();

    let span = Span::synthetic();
    let sym = |s: &str| Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(s) } });
    let column_read = || {
        Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from(column.as_str()),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    };
    let mut items = Vec::new();
    for (label, stored) in labels.iter().cloned() {
        let base = format!("{prefix}{label}{suffix}");
        let stored_expr = || match &stored {
            EnumStored::Lit(value) => Expr::new(span, ExprNode::Lit { value: value.clone() }),
            EnumStored::Expr(e) => e.clone(),
        };
        let pair = Expr::new(
            span,
            ExprNode::Hash {
                entries: vec![(sym(&column), stored_expr())],
                kwargs: true,
            },
        );
        let call_with_pair = |method: &str| {
            Expr::new(
                span,
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from(method),
                    args: vec![pair.clone()],
                    block: None,
                    parenthesized: true,
                },
            )
        };
        let method_def = |name: String, body: Expr, comments: Vec<crate::dialect::Comment>| {
            ModelBodyItem::Method {
                method: MethodDef {
                    name_span: crate::span::Span::synthetic(),
                    name: Symbol::from(name),
                    receiver: MethodReceiver::Instance,
                    visibility: crate::dialect::MethodVisibility::Public,
                    params: Vec::new(),
                    unsupported_formals: None,
                    has_anonymous_block: false,
                    block_param: None,
                    body,
                    signature: None,
                    effects: EffectSet::pure(),
                    enclosing_class: None,
                    kind: crate::dialect::AccessorKind::Method,
                    is_async: false,
                    mutates_self: false,
                },
                leading_comments: comments,
                leading_blank_line: false,
            }
        };

        if scopes {
            items.push(ModelBodyItem::Scope {
                scope: Scope {
                    name: Symbol::from(base.as_str()),
                    params: Vec::new(),
                    body: call_with_pair("where"),
                },
                // The declaration's own comments ride the first item it
                // expands to, so a documented `enum` keeps its docs.
                leading_comments: if items.is_empty() {
                    leading_comments.to_vec()
                } else {
                    Vec::new()
                },
                leading_blank_line: false,
            });
            // `not_published`: Rails generates the negative scope beside each positive one.
            let where_not = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        span,
                        ExprNode::Send { recv: None, method: Symbol::from("where"), args: vec![], block: None, parenthesized: false },
                    )),
                    method: Symbol::from("not"),
                    args: vec![pair.clone()],
                    block: None,
                    parenthesized: true,
                },
            );
            items.push(ModelBodyItem::Scope {
                scope: Scope { name: Symbol::from(format!("not_{base}")), params: Vec::new(), body: where_not },
                leading_comments: Vec::new(),
                leading_blank_line: false,
            });
        }
        if instance_methods {
            // Aliases share their stored value and therefore their
            // canonical reader label. Every alias predicate is true
            // for that value, even though the reader names only the first.
            let predicate_label = literal_mapping.as_ref().and_then(|mapping| {
                let EnumStored::Lit(value) = &stored else { return None };
                mapping.iter().find(|(_, v)| v == value).map(|(label, _)| label.clone())
            }).unwrap_or_else(|| label.clone());
            items.push(method_def(
                format!("{base}?"),
                Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(column_read()),
                        method: Symbol::from("=="),
                        args: vec![if reads_label {
                            Expr::new(span, ExprNode::Lit { value: Literal::Str { value: predicate_label } })
                        } else { stored_expr() }],
                        block: None,
                        parenthesized: false,
                    },
                ),
                if items.is_empty() {
                    leading_comments.to_vec()
                } else {
                    Vec::new()
                },
            ));
            items.push(method_def(
                format!("{base}!"),
                call_with_pair("update!"),
                Vec::new(),
            ));
        }
    }
    // `Model.statuses`: every label, identifier or not, keyed by String as Rails' mapping is.
    let mapping_hash = Expr::new(
        span,
        ExprNode::Hash {
            entries: all_labels
                .iter()
                .map(|(label, value)| {
                    (
                        Expr::new(span, ExprNode::Lit { value: Literal::Str { value: label.clone() } }),
                        match value { EnumStored::Lit(value) => Expr::new(span, ExprNode::Lit { value: value.clone() }), EnumStored::Expr(expr) => expr.clone() },
                    )
                })
                .collect(),
            kwargs: false,
        },
    );
    let mapping_comments = if items.is_empty() {
        leading_comments.to_vec()
    } else {
        Vec::new()
    };
    items.push(ModelBodyItem::Method {
        method: MethodDef {
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from(crate::naming::pluralize_snake(&column)),
            receiver: MethodReceiver::Class,
            visibility: crate::dialect::MethodVisibility::Public,
            params: Vec::new(),
            unsupported_formals: None,
            has_anonymous_block: false,
            block_param: None,
            body: mapping_hash,
            signature: None,
            effects: EffectSet::pure(),
            enclosing_class: None,
            kind: crate::dialect::AccessorKind::Method,
            is_async: false,
            mutates_self: false,
        },
        leading_comments: mapping_comments,
        leading_blank_line: false,
    });
    let mapping = all_labels
        .iter()
        .map(|(l, v)| match v {
            EnumStored::Lit(lit) => Some((l.clone(), lit.clone())),
            EnumStored::Expr(_) => None,
        })
        .collect::<Option<Vec<_>>>();
    let writes = mapping_constant_writes(&mapping_node, file)?;
    // The declaration's comments ride the first item, so with constant
    // writes ahead of the generated items they move to the first write.
    let mut doc_comments = if writes.is_empty() {
        Vec::new()
    } else {
        std::mem::take(items[0].leading_comments_mut())
    };
    items.splice(
        0..0,
        writes.into_iter().map(|expr| ModelBodyItem::Unknown {
            expr,
            leading_comments: std::mem::take(&mut doc_comments),
            leading_blank_line: false,
        }),
    );
    // `validate: true` (Rails 7.1): `validates_inclusion_of column, in:
    // labels`, and the writer keeps an unknown value for it to reject
    // (`Model::enum_validated`). An Integer mapping can't hold the unknown
    // String, so its writer keeps nil, which no stored value includes.
    // `validate:` with options (`allow_nil:`) stays unmodeled. Unmodeled, the enum is
    // still emitted (its readers, predicates, scopes and the plural class
    // method don't depend on the option) and `validate:` is reported as a
    // warning, as it was ignored before it was modeled.
    let unmodeled = |reason: String| {
        let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(
            super::util::node_span(&call.as_node(), file),
            None,
            "enum `validate:`",
            reason.clone(),
        );
        diagnostic.severity = crate::diagnostic::Severity::Warning;
        super::prism::push(diagnostic);
        super::survey::record(&IngestError::Unsupported { file: file.into(), message: reason });
    };
    let validated = match validate {
        EnumValidate::No => false,
        EnumValidate::Unsupported => {
            unmodeled(format!(
                "enum :{column}'s `validate:` with options is not modeled; only `validate: true` and `allow_nil:`/`allow_blank:` are"
            ));
            false
        }
        EnumValidate::Yes { allow_nil, allow_blank } => {
            let all_str = mapping.as_ref().is_some_and(|m| m.iter().all(|(_, v)| matches!(v, Literal::Str { .. })));
            let all_int = mapping.as_ref().is_some_and(|m| m.iter().all(|(_, v)| matches!(v, Literal::Int { .. })));
            if (allow_nil || allow_blank) && !all_str {
                unmodeled(format!(
                    "enum :{column}'s `validate:` with `allow_nil:`/`allow_blank:` is modeled only for String-valued mappings"
                ));
                false
            } else if !all_str && !all_int {
                unmodeled(format!("enum :{column}'s `validate: true` is modeled only for String- or Integer-valued mappings"));
                false
            } else {
                let col_sym = Symbol::from(column.as_str());
                // Check the stored slot (`@col`) directly so a non-identity mapping
                // (`{ open: "O" }`) or custom reader still rejects an unknown value
                // stored as `"bogus"` (which the label reader would map to `nil`)
                // while skipping genuinely nil / blank stored values.
                let skip_method = if allow_blank {
                    Some("blank?")
                } else if allow_nil {
                    Some("nil?")
                } else {
                    None
                };
                let unless_cond = skip_method.map(|pred| {
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: Some(Expr::new(Span::synthetic(), ExprNode::Ivar { name: col_sym.clone() })),
                            method: Symbol::from(pred),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    )
                });
                items.push(ModelBodyItem::Validation {
                    validation: crate::dialect::Validation {
                        prepend: false,
                        attribute: col_sym,
                        // The STORED values: the record holds `"O"` for `open:` in
                        // `{ open: "O" }`, and a kept unknown is its raw text.
                        rules: vec![crate::dialect::ValidationRule::Inclusion {
                            values: mapping.iter().flatten().map(|(_, v)| v.clone()).collect(),
                            range: None,
                        }],
                        if_cond: None,
                        unless_cond,
                        message: None,
                        message_key: None,
                        message_translation: None,
                        message_proc: None,
                        strict: None,
                    },
                    leading_comments: Vec::new(),
                    leading_blank_line: false,
                    span: Span::synthetic(),
                });
                true
            }
        }
    };
    Ok(Some(EnumExpansion { column: Symbol::from(column.as_str()), mapping, default, items, validated }))
}

/// The stored value of one enum label. A literal is what Rails' own
/// table holds and what other passes rewrite hand-written sites with; an
/// expression (`Status::ARCHIVED`, `Eligibility::Paused.serialize`)
/// is a value only the running program knows. The generated scope and
/// predicate use it either way — they compare against the column, not
/// against a constant folded at ingest.
#[derive(Clone)]
enum EnumStored {
    Lit(Literal),
    Expr(Expr),
}

/// Methods a class body may call on a folded constant without changing
/// it. Any other call (`<<`, `push`, `concat`, `replace`, `[]=`, a
/// bang method, or one this list doesn't know) counts as a mutation.
const READ_ONLY_CONST_METHODS: &[&str] = &[
    "freeze", "frozen?", "include?", "member?", "key?", "has_key?", "value?", "cover?", "each", "each_with_index",
    "each_with_object", "map", "collect", "flat_map", "select", "filter", "reject", "find", "detect", "find_index",
    "index", "any?", "all?", "none?", "one?", "empty?", "size", "length", "count", "first", "last", "min", "max",
    "sum", "sort", "sort_by", "to_a", "to_h", "to_s", "to_sym", "to_set", "inspect", "dup", "keys", "values",
    "fetch", "dig", "[]", "join", "entries", "zip", "index_by", "index_with", "group_by", "partition", "tally",
    "filter_map", "each_slice", "each_key", "each_value", "each_pair", "values_at", "slice", "except", "take",
    "drop", "uniq", "compact", "reverse", "flatten", "invert", "transform_values", "transform_keys", "minmax",
    "intersection", "union", "difference", "excluding", "including", "&", "|", "+", "-", "*", "**", "-@", "source", "options",
    "match", "match?", "=~", "===", "==", "!=", "eql?", "hash", "is_a?", "nil?", "present?", "blank?", "exclude?",
    "to_i", "in_seconds", "in_milliseconds",
    // `Widget.new(…)` builds an instance: it never changes the class the
    // constant holds, and no literal a constant folds responds to it. A
    // mutation through the instance (`Widget.new.kinds << "x"`) is still
    // the call it is, rooted at `Widget`.
    "new",
];

/// Whether `recv.method` leaves the constant `recv` is rooted at as it was:
/// a Duration unit (`DAYS.days`), a [`READ_ONLY_CONST_METHODS`] call, one whose result is a new object
/// ([`FRESH_RESULT_METHODS`]: `LIMIT / 1.megabyte`, `MODES <=> other`), or
/// `Data.define(…)`, which builds a new class from Ruby's own `Data`.
fn reads_without_mutating(recv: &Node<'_>, method: &str) -> bool {
    READ_ONLY_CONST_METHODS.contains(&method)
        || FRESH_RESULT_METHODS.contains(&method)
        || super::util::duration_unit(method).is_some()
        || (method == "define"
            && (recv.as_constant_read_node().is_some_and(|c| constant_id_str(&c.name()) == "Data")
                || recv.as_constant_path_node().is_some_and(|c| {
                    c.parent().is_none() && c.name().is_some_and(|n| constant_id_str(&n) == "Data")
                })))
}

/// The names a class body writes, or may mutate, anywhere other than
/// one plain top-level `NAME = …` (see [`ClassConsts::collect`]).
struct ConstTaint<'a> {
    proven_reads: crate::det::HashSet<(usize, usize)>,
    top_level: crate::det::HashSet<usize>,
    top_writes: crate::det::HashMap<String, usize>,
    tainted: crate::det::HashSet<String>,
    /// Constant names rebound anywhere outside plain top-level `NAME = …`
    /// (operator/or/and/multi/path writes, non-top-level `NAME = …`, or
    /// `const_set`/`remove_const`). Unlike `tainted`, value escapes and
    /// calls on an object held by a constant do not taint immutable values
    /// such as `Regexp` constants.
    rebinding_tainted: crate::det::HashSet<String>,
    /// `ALIAS = MODES` / `ALIAS = MODES.freeze` (any constant whose object
    /// the right-hand side may share): the two may be one object, so a
    /// mutation through either taints both.
    aliases: Vec<(String, String)>,
    /// Subset of `aliases` from constant writes whose right-hand side may
    /// evaluate to an existing Class/Module object (excluding guaranteed
    /// non-namespace literals such as Strings, Regexps, Arrays, Hashes,
    /// Ranges, Numbers, Symbols, Booleans, and `nil`). The optional third
    /// element names a fresh-class factory (`"Data"` or `"Struct"`) whose
    /// call only aliases an existing namespace if the app redefines it.
    namespace_aliases: Vec<(String, String, Option<&'static str>)>,
    /// `(source, target)` for constants read only to derive a fresh value
    /// (`DESCRIPTION = "up to #{MAX}"`, `COUNT = MODES.size`): tainting
    /// `source` taints `target`, while mutating `target` cannot reach `source`.
    derived: Vec<(String, String)>,
    snapshot_aliases: Vec<(String, String)>,
    snapshot_derived: Vec<(String, String)>,
    /// The constants a [`REFLECTION_METHODS`] call's receiver chain is
    /// rooted at (`Rule.const_set`): owners whose constants it may replace.
    reflected: crate::det::HashSet<String>,
    /// [`Self::reflected`] without the receivers only a dynamic `send` reaches.
    reopened: crate::det::HashSet<String>,
    /// The constant a `const_set(:NAME, …)` / `remove_const(:NAME)` call
    /// names, whatever its receiver.
    named_writes: crate::det::HashSet<String>,
    /// For a boot source: the qualified classes and modules the inputs
    /// define. A call on one, or a variable holding one, is not a change
    /// to a constant (`Gadget.count`); see [`ConstTaint::names_boot_namespace`].
    boot_namespaces: Option<&'a crate::det::HashSet<String>>,
    /// Subset of `boot_namespaces` declared before boot (non-boot inputs).
    /// Only pre-boot namespaces can shadow an outer value constant during
    /// lexical lookup; a namespace declared in a later boot file must not
    /// suppress an earlier boot mutation of an outer value constant.
    boot_input_namespaces: Option<&'a crate::det::HashSet<String>>,
    /// For a boot source: qualified names of non-namespace value constants
    /// defined by inputs (e.g. `Outer::JSON`, `TOP_LEVEL`), so bare calls on
    /// external framework/stdlib names (`Rails`, `ENV`, `JSON`, `Pathname`)
    /// do not taint `boot_taint` just because an unrelated namespace defines a
    /// nested value constant with the same leaf name.
    boot_value_consts: Option<&'a crate::det::HashSet<String>>,
    /// Leaf names of `boot_value_consts`, used as a conservative fallback when
    /// lexical scope is uncertain or ancestor information is unavailable.
    boot_value_const_leaves: crate::det::HashSet<String>,
    /// Namespace alias names (`Alias = Actual`) so reopening `module Alias`
    /// falls back to the unknown-scope check instead of missing mutations on
    /// `Actual::*`.
    boot_alias_names: Option<&'a crate::det::HashSet<String>>,
    /// Ancestor owner lookup (`EnumConstants::ancestry_of`) for a boot source's
    /// lexical owners; `None` means an ancestor includes an unknown module.
    boot_ancestors: Option<&'a dyn Fn(&str) -> Option<crate::det::HashSet<String>>>,
    /// Lexical `class`/`module` owners enclosing the current node in a boot
    /// source, outermost first.
    boot_nesting: Vec<String>,
    /// Nesting depth inside dynamic/ambiguous/singleton scopes in a boot
    /// source where bare constants cannot be lexically resolved.
    boot_unknown_scope_depth: usize,
    /// True during single-owner [`ConstTaint::scan_with_proven_reads`]: bare
    /// `NAME = …` inside a nested `class`/`module` defines on that nested owner,
    /// not the outer owner being collected.
    ignore_nested_writes: bool,
    nested_scope_depth: usize,
    /// True during [`ConstTaint::scan_list_changes`]: ignore constant writes,
    /// compound/path constant writes, and `const_set`/`remove_const` (handled
    /// separately with recorded-path checks by `record_foreign_rebindings`),
    /// collecting only mutations and value escapes (plus alias edges).
    ignore_const_writes: bool,
    /// Constants only an element read lets out (`label = CHANNELS.fetch(c)`,
    /// `CHANNELS[c] << x`): the element may change, the Hash's keys may not
    /// (Ruby freezes a String key and a Symbol never changes), so a key
    /// list still folds; see [`ConstTaint::scan_keys`].
    element_escapes: crate::det::HashSet<String>,
}

/// The calls that read one element of a constant (`CHANNELS.fetch(:a)`,
/// `CHANNELS[:a]`, `CHANNELS.dig(:a, :b)`): what a chain built on one
/// changes is that element, never which keys the constant has.
const ELEMENT_READ_METHODS: &[&str] = &["fetch", "[]", "dig"];

/// Whether `call` reads one element of its receiver without any fallback that
/// could hand back the receiver itself:
/// - `[]` and `dig` without a block return only an element (or `nil`).
/// - `fetch(key)` (one non-splat positional arg, no block) returns only an
///   element or raises `KeyError`.
/// - `fetch(key, default)` (two non-splat positional args, no block) is safe
///   only when `default` is a fresh scalar literal (`list_atom`), never a
///   fallback like `H.fetch(:missing, H)` or `H.fetch(:missing) { H }`.
fn is_safe_element_read(call: &ruby_prism::CallNode<'_>) -> bool {
    if call.block().is_some() {
        return false;
    }
    let name = constant_id_str(&call.name());
    if !ELEMENT_READ_METHODS.contains(&name.as_ref()) {
        return false;
    }
    if name != "fetch" {
        return true;
    }
    let Some(args) = call.arguments() else { return false };
    let args: Vec<Node<'_>> = args.arguments().iter().collect();
    if args.iter().any(|arg| {
        arg.as_splat_node().is_some()
            || arg.as_block_argument_node().is_some()
            || arg.as_forwarding_arguments_node().is_some()
    }) {
        return false;
    }
    match args.as_slice() {
        [_key] => true,
        [_key, default] => match single_parenthesized(default) {
            Some(inner) => list_atom(&inner).is_some(),
            None => list_atom(default).is_some(),
        },
        _ => false,
    }
}

/// Whether `node`'s receiver chain reaches its constant through a safe
/// [`ELEMENT_READ_METHODS`] call made on the constant itself, without an outer
/// block or `fetch` fallback that could hand back the constant.
fn reads_an_element(node: &Node<'_>) -> bool {
    if let Some(paren) = node.as_parentheses_node() {
        return paren.body().is_some_and(|body| reads_an_element(&body));
    }
    if let Some(stmts) = node.as_statements_node() {
        let body: Vec<Node<'_>> = stmts.body().iter().collect();
        let [only] = body.as_slice() else { return false };
        return reads_an_element(only);
    }
    let Some(call) = node.as_call_node() else { return false };
    let Some(recv) = call.receiver() else { return false };
    if recv.as_constant_read_node().is_some() || recv.as_constant_path_node().is_some() {
        return is_safe_element_read(&call);
    }
    if call.block().is_some() {
        return false;
    }
    if constant_id_str(&call.name()) == "fetch" && !is_safe_element_read(&call) {
        return false;
    }
    reads_an_element(&recv)
}

/// Calls on an owner that can write or remove its constants, run code in
/// its scope that does, or hand out a constant to mutate where this pass
/// cannot follow it (`Kinds.const_get(:ALL) << "c"`). On `Object` (or
/// receiverless outside any body) they can reach every owner.
const REFLECTION_METHODS: &[&str] = &[
    "const_set", "remove_const", "const_get", "send", "__send__", "public_send", "class_eval", "module_eval",
    "class_exec", "module_exec", "instance_eval", "instance_exec",
];

/// Methods whose result is a new object, never the receiver or one of its
/// elements: a mutation of the result cannot reach the constant, so a
/// receiver chain through one of them is no longer rooted at it
/// (`(LIMIT - used).times`, `MODES.map(&:upcase) << "x"`). A method not
/// listed may return the receiver itself (`to_a`, `tap`) or an element
/// (`first`, `fetch`), and keeps the chain.
const FRESH_RESULT_METHODS: &[&str] = &[
    "+", "-", "*", "/", "%", "**", "<=>", "==", "!=", "<", "<=", ">", ">=", "&", "|", "^", "<<<", "~", "-@", "+@",
    "map", "collect", "flat_map", "select", "filter", "reject", "filter_map", "sort", "sort_by", "uniq", "compact",
    "reverse", "flatten", "dup", "clone", "size", "length", "count", "sum", "keys", "values", "join", "to_s",
    "to_sym", "to_i", "to_f", "inspect", "index_by", "index_with", "group_by", "partition", "tally", "zip",
    "include?", "member?", "key?", "any?", "all?", "none?", "empty?", "nil?", "frozen?", "is_a?", "exclude?",
];

/// The constant a `const_set(:Name, …)` / `remove_const(:Name)` names with a
/// literal, which is all it can write.
fn named_constant_write(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    if !matches!(constant_id_str(&call.name()).as_ref(), "const_set" | "remove_const") {
        return None;
    }
    let first = call.arguments()?.arguments().iter().next()?;
    symbol_value(&first).or_else(|| string_value(&first))
}

/// Methods in [`FRESH_RESULT_METHODS`] that return a fresh container whose
/// elements are still shared with the receiver (`H.values`, `ARR.dup`, etc.):
/// mutating the container itself cannot affect the constant, but extracting and
/// mutating an element (`H.values.first.replace("live")`) or iterating it with
/// a mutating block (`H.values.each { |v| v.replace("live") }`) does mutate
/// the constant's shared elements.
const SHALLOW_CONTAINER_METHODS: &[&str] = &[
    "values", "keys", "flatten", "select", "filter", "reject", "compact", "reverse",
    "sort", "sort_by", "uniq", "dup", "clone",
];

/// When `node` is a receiver chain that passes through at least one
/// [`SHALLOW_CONTAINER_METHODS`] call rooted at a constant AND then accesses an
/// element (e.g. `H.values.first`, `H.values[0]`, `H.values.fetch(0)`), returns
/// that root constant name so element taint is preserved. Direct mutations on
/// the fresh container itself (`H.values << "x"`, `ARR.dup.clear`) return `None`.
fn shallow_element_root(node: &Node<'_>) -> Option<String> {
    fn walk(node: &Node<'_>, crossed_element_step: bool, crossed_shallow: bool) -> Option<String> {
        if let Some(paren) = node.as_parentheses_node() {
            return walk(&paren.body()?, crossed_element_step, crossed_shallow);
        }
        if let Some(stmts) = node.as_statements_node() {
            let body: Vec<Node<'_>> = stmts.body().iter().collect();
            let [only] = body.as_slice() else { return None };
            return walk(only, crossed_element_step, crossed_shallow);
        }
        if let Some(call) = node.as_call_node() {
            let name = constant_id_str(&call.name());
            let recv = call.receiver()?;
            if SHALLOW_CONTAINER_METHODS.contains(&name.as_ref()) {
                return walk(&recv, crossed_element_step, true);
            }
            if FRESH_RESULT_METHODS.contains(&name.as_ref()) {
                return None;
            }
            // Any non-fresh method above a shallow container (e.g. `.first`, `[]`, `.fetch`, `.last`)
            // may return one of the shared elements.
            return walk(&recv, true, crossed_shallow);
        }
        if !crossed_element_step || !crossed_shallow {
            return None;
        }
        if let Some(cr) = node.as_constant_read_node() {
            return Some(constant_id_str(&cr.name()).to_string());
        }
        node.as_constant_path_node()?.name().map(|n| constant_id_str(&n).to_string())
    }
    walk(node, false, false)
}

/// Root constant of a shallow-container receiver chain (`H.values`, `H.values.flatten`),
/// used when a block-taking call iterates shared elements of that container.
fn shallow_container_root(node: &Node<'_>) -> Option<String> {
    fn walk(node: &Node<'_>, crossed_shallow: bool) -> Option<String> {
        if let Some(paren) = node.as_parentheses_node() {
            return walk(&paren.body()?, crossed_shallow);
        }
        if let Some(stmts) = node.as_statements_node() {
            let body: Vec<Node<'_>> = stmts.body().iter().collect();
            let [only] = body.as_slice() else { return None };
            return walk(only, crossed_shallow);
        }
        if let Some(call) = node.as_call_node() {
            let name = constant_id_str(&call.name());
            let recv = call.receiver()?;
            if SHALLOW_CONTAINER_METHODS.contains(&name.as_ref()) {
                return walk(&recv, true);
            }
            if FRESH_RESULT_METHODS.contains(&name.as_ref()) {
                return None;
            }
            return walk(&recv, crossed_shallow);
        }
        if !crossed_shallow {
            return None;
        }
        if let Some(cr) = node.as_constant_read_node() {
            return Some(constant_id_str(&cr.name()).to_string());
        }
        node.as_constant_path_node()?.name().map(|n| constant_id_str(&n).to_string())
    }
    walk(node, false)
}

fn is_pure_symbol_block(block: &Node<'_>) -> bool {
    let Some(arg) = block.as_block_argument_node() else { return false };
    let Some(expr) = arg.expression() else { return false };
    matches!(
        symbol_value(&expr).as_deref(),
        Some("itself" | "to_s" | "to_sym" | "to_i" | "to_f" | "freeze" | "frozen?" | "nil?" | "empty?" | "length" | "size")
    )
}

/// The constant a receiver chain is rooted at: `MODES`, `MODES.to_a`,
/// `Widget::MODES.first` (the last segment of a path), unless the chain
/// passes through a [`FRESH_RESULT_METHODS`] call.
fn chain_root(node: &Node<'_>) -> Option<String> {
    if let Some(paren) = node.as_parentheses_node() {
        return chain_root(&paren.body()?);
    }
    if let Some(stmts) = node.as_statements_node() {
        let body: Vec<Node<'_>> = stmts.body().iter().collect();
        let [only] = body.as_slice() else { return None };
        return chain_root(only);
    }
    if let Some(call) = node.as_call_node() {
        if FRESH_RESULT_METHODS.contains(&constant_id_str(&call.name()).as_ref()) {
            return None;
        }
        return chain_root(&call.receiver()?);
    }
    if let Some(cr) = node.as_constant_read_node() {
        return Some(constant_id_str(&cr.name()).to_string());
    }
    node.as_constant_path_node()?.name().map(|n| constant_id_str(&n).to_string())
}

/// [`chain_root`]'s constant as written: `Gadget`, `Vendor::Gadget`,
/// `::Catalog::KINDS`.
fn chain_root_path(node: &Node<'_>) -> Option<String> {
    fn path(node: &Node<'_>) -> Option<String> {
        if let Some(cr) = node.as_constant_read_node() {
            return Some(constant_id_str(&cr.name()).to_string());
        }
        let cp = node.as_constant_path_node()?;
        let name = constant_id_str(&cp.name()?).to_string();
        match cp.parent() {
            Some(parent) => Some(format!("{}::{name}", path(&parent)?)),
            None => Some(format!("::{name}")),
        }
    }
    if let Some(paren) = node.as_parentheses_node() {
        return chain_root_path(&paren.body()?);
    }
    if let Some(stmts) = node.as_statements_node() {
        let body: Vec<Node<'_>> = stmts.body().iter().collect();
        let [only] = body.as_slice() else { return None };
        return chain_root_path(only);
    }
    if let Some(call) = node.as_call_node() {
        if FRESH_RESULT_METHODS.contains(&constant_id_str(&call.name()).as_ref()) {
            return None;
        }
        return chain_root_path(&call.receiver()?);
    }
    path(node)
}

/// `send(:const_set, :NAME, …)` / `public_send(:remove_const, :NAME)`:
/// the constant a literal dispatch to a named write names.
fn dispatched_named_constant_write(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    if !matches!(constant_id_str(&call.name()).as_ref(), "send" | "__send__" | "public_send") {
        return None;
    }
    let arguments: Vec<Node<'_>> = call.arguments()?.arguments().iter().collect();
    let [method, name, ..] = arguments.as_slice() else { return None };
    if !matches!(symbol_value(method).as_deref(), Some("const_set" | "remove_const")) {
        return None;
    }
    symbol_value(name).or_else(|| string_value(name))
}

/// Methods whose return value is a fresh scalar or copied String that
/// never shares a mutable object or element with its receiver or arguments.
/// A constant read inside a call to one of these (or inside a string/regex
/// interpolation) feeds a one-way dependency (`source -> target`), not a
/// bidirectional mutable alias.
pub(super) const VALUE_COPY_METHODS: &[&str] = &[
    "join", "to_sym", "to_i", "to_f", "size", "length", "count", "sum", "inspect",
    "include?", "member?", "key?", "any?", "all?", "none?", "empty?", "nil?", "frozen?", "is_a?",
    "==", "!=", "<", "<=", ">", ">=", "<=>",
];

/// Methods that a dynamic `send`/`public_send`/`__send__` call could invoke to
/// define, remove, read reflectively, acquire reflective callables, or eval
/// constants on an owner.
const REFLECTION_TARGETS: &[&str] = &[
    "const_set", "remove_const", "const_get", "send", "__send__", "public_send",
    "class_eval", "module_eval", "class_exec", "module_exec", "instance_eval", "instance_exec",
    "eval", "binding", "autoload",
    "method", "public_method", "singleton_method", "instance_method", "public_instance_method",
];

/// `send(kind, …)`, whose name only the run decides: not one that spells out `:const_set`.
pub(super) fn dynamic_dispatch(call: &ruby_prism::CallNode<'_>) -> bool {
    matches!(constant_id_str(&call.name()).as_ref(), "send" | "__send__" | "public_send")
        && call
            .arguments()
            .and_then(|a| a.arguments().iter().next())
            .is_some_and(|first| symbol_value(&first).is_none() && string_value(&first).is_none())
}

/// True when a `send` / `__send__` / `public_send` call is proven unable to
/// invoke any constant-reflecting or eval method on its receiver:
/// - Its first argument is a literal Symbol/String not in [`REFLECTION_TARGETS`].
/// - Its first argument is an interpolated Symbol/String whose static literal
///   segments cannot match any name in [`REFLECTION_TARGETS`] (e.g. `:"#{k}="`).
/// - It is a 1-argument, blockless, receiverless `public_send(name)` inside an
///   instance method of a `class`: `self` is an instance (not a `Module`/`Class`)
///   and a 0-arg public call on an instance cannot invoke `const_set`,
///   `remove_const`, `class_eval`, `eval`, `binding`, or `instance_eval(code)`.
pub(super) fn send_cannot_reflect(
    call: &ruby_prism::CallNode<'_>,
    in_class_instance_method: bool,
) -> bool {
    let method = constant_id_str(&call.name());
    if !matches!(method.as_ref(), "send" | "__send__" | "public_send") {
        return false;
    }
    let args: Vec<Node<'_>> = call
        .arguments()
        .map(|a| a.arguments().iter().collect())
        .unwrap_or_default();
    if let Some(first) = args.first() {
        if let Some(target) = symbol_value(first).or_else(|| string_value(first)) {
            return !REFLECTION_TARGETS.contains(&target.as_str());
        }
        let interp_parts: Option<Vec<Node<'_>>> = first
            .as_interpolated_symbol_node()
            .map(|n| n.parts().iter().collect())
            .or_else(|| first.as_interpolated_string_node().map(|n| n.parts().iter().collect()));
        if let Some(parts) = interp_parts {
            if parts_cannot_match_reflection_target(&parts) {
                return true;
            }
        }
    }
    if in_class_instance_method
        && method == "public_send"
        && call.block().is_none()
        && args.len() == 1
        && args[0].as_splat_node().is_none()
        && args[0].as_block_argument_node().is_none()
    {
        return true;
    }
    false
}

fn parts_cannot_match_reflection_target(parts: &[Node<'_>]) -> bool {
    let mut chunks: Vec<(usize, String)> = Vec::new();
    for (idx, part) in parts.iter().enumerate() {
        if let Some(s) = part.as_string_node() {
            chunks.push((idx, String::from_utf8_lossy(s.unescaped()).into_owned()));
        }
    }
    if chunks.is_empty() {
        return false;
    }
    let last_idx = parts.len() - 1;
    let matches_target = |target: &str| -> bool {
        if parts.len() == 1 {
            return target == chunks[0].1;
        }
        let mut cursor = 0usize;
        for (idx, chunk) in &chunks {
            if *idx == 0 {
                if !target.starts_with(chunk.as_str()) {
                    return false;
                }
                cursor = chunk.len();
            } else if *idx == last_idx {
                if !target[cursor..].ends_with(chunk.as_str()) {
                    return false;
                }
            } else {
                let Some(pos) = target[cursor..].find(chunk.as_str()) else {
                    return false;
                };
                cursor += pos + chunk.len();
            }
        }
        true
    };
    !REFLECTION_TARGETS.iter().any(|t| matches_target(t))
}

/// Constants a constant-write RHS reads, split into:
/// - `aliased`: constants whose mutable object or elements may be shared with
///   the LHS (`ALIAS = MODES`, `WRAP = [MODES]`) — bidirectional taint.
/// - `derived`: constants read only inside string/regex interpolation or a
///   [`VALUE_COPY_METHODS`] call (`DESC = "max #{LIMIT}"`, `N = MODES.size`) —
///   one-way `source -> target` taint only.
///
/// For a plain constant path (`Catalog::KINDS`), only the leaf constant
/// (`KINDS`) is recorded: the namespace prefix (`Catalog`) is a scope, not
/// the value being aliased.
fn constant_reads_classified(node: &Node<'_>) -> (Vec<String>, Vec<String>) {
    struct Reads {
        aliased: Vec<String>,
        derived: Vec<String>,
        derived_only: bool,
    }
    impl Reads {
        fn push(&mut self, name: String) {
            if self.derived_only {
                self.derived.push(name);
            } else {
                self.aliased.push(name);
            }
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Reads {
        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            self.push(constant_id_str(&node.name()).to_string());
        }
        fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
            if let Some(name) = node.name() {
                self.push(constant_id_str(&name).to_string());
            }
            // Only descend into non-static parent expressions (`foo(BAR)::BAZ`);
            // a plain namespace chain (`Catalog::KINDS`) is a lookup scope.
            if enum_constants::EnumConstants::path(&node.as_node()).is_none() {
                if let Some(parent) = node.parent() {
                    ruby_prism::Visit::visit(self, &parent);
                }
            }
        }
        fn visit_interpolated_string_node(&mut self, node: &ruby_prism::InterpolatedStringNode<'pr>) {
            let prev = self.derived_only;
            self.derived_only = true;
            ruby_prism::visit_interpolated_string_node(self, node);
            self.derived_only = prev;
        }
        fn visit_interpolated_regular_expression_node(
            &mut self,
            node: &ruby_prism::InterpolatedRegularExpressionNode<'pr>,
        ) {
            let prev = self.derived_only;
            self.derived_only = true;
            ruby_prism::visit_interpolated_regular_expression_node(self, node);
            self.derived_only = prev;
        }
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let method = constant_id_str(&node.name());
            let is_regexp_factory = matches!(method.as_ref(), "union" | "new" | "compile" | "escape" | "quote")
                && node
                    .receiver()
                    .and_then(|r| enum_constants::EnumConstants::path(&r))
                    .is_some_and(|p| p == "Regexp" || p == "::Regexp");
            if VALUE_COPY_METHODS.contains(&method.as_ref()) || is_regexp_factory {
                let prev = self.derived_only;
                self.derived_only = true;
                if is_regexp_factory {
                    // Visit arguments only (skip the `Regexp` receiver constant).
                    if let Some(args) = node.arguments() {
                        ruby_prism::visit_arguments_node(self, &args);
                    }
                    if let Some(block) = node.block() {
                        ruby_prism::Visit::visit(self, &block);
                    }
                } else {
                    ruby_prism::visit_call_node(self, node);
                }
                self.derived_only = prev;
            } else {
                // A non-copy call inside interpolation (e.g. `"#{BOX << PAT}"`)
                // can store or mutate its operands, so preserve alias edges.
                let prev = self.derived_only;
                self.derived_only = false;
                ruby_prism::visit_call_node(self, node);
                self.derived_only = prev;
            }
        }
    }
    let mut reads = Reads { aliased: Vec::new(), derived: Vec::new(), derived_only: false };
    ruby_prism::Visit::visit(&mut reads, node);
    (reads.aliased, reads.derived)
}

/// What [`ConstTaint::scan_tree`] finds in one file.
pub(super) struct TreeTaint {
    /// The names it may leave with another value, over its alias edges.
    pub(super) tainted: crate::det::HashSet<String>,
    /// The names rebound or removed (used for immutable `Regexp` constants).
    pub(super) rebinding_tainted: crate::det::HashSet<String>,
    /// The names whose keys it may change: `tainted` but for the
    /// constants only an element read lets out.
    pub(super) keys: crate::det::HashSet<String>,
    /// The [`REFLECTION_METHODS`] receivers.
    pub(super) reflected: crate::det::HashSet<String>,
    /// [`Self::reflected`] without the receivers only a dynamic `send` reaches.
    pub(super) reopened: crate::det::HashSet<String>,
    /// `ALIAS = H` edges recorded in this file, for cross-file alias closure.
    pub(super) aliases: Vec<(String, String)>,
    /// Subset of `aliases` whose RHS may evaluate to a Class/Module namespace.
    pub(super) namespace_aliases: Vec<(String, String, Option<&'static str>)>,
    /// One-way `source -> target` derived edges recorded in this file.
    pub(super) derived: Vec<(String, String)>,
    pub(super) snapshot_taint: crate::det::HashSet<String>,
    pub(super) snapshot_aliases: Vec<(String, String)>,
    pub(super) snapshot_derived: Vec<(String, String)>,
}

impl<'a> ConstTaint<'a> {
    fn scan(stmts: &[Node<'_>]) -> crate::det::HashSet<String> {
        Self::scan_with_proven_reads(stmts, Default::default())
    }

    fn scan_with_proven_reads(stmts: &[Node<'_>], proven_reads: crate::det::HashSet<(usize, usize)>) -> crate::det::HashSet<String> {
        Self::scan_keys(stmts, proven_reads).0
    }

    /// [`ConstTaint::scan`], and apart from it the names whose keys may
    /// change: the taint without the constants only an element read lets
    /// out ([`ConstTaint::element_escapes`]).
    pub(super) fn scan_keys(
        stmts: &[Node<'_>],
        proven_reads: crate::det::HashSet<(usize, usize)>,
    ) -> (crate::det::HashSet<String>, crate::det::HashSet<String>) {
        let mut scan = ConstTaint {
            proven_reads,
            top_level: stmts
                .iter()
                .filter(|s| s.as_constant_write_node().is_some() || super::multi_constants::pairs_to_fold(s).is_some())
                .map(|s| s.location().start_offset())
                .collect(),
            top_writes: Default::default(),
            tainted: Default::default(),
            rebinding_tainted: Default::default(),
            aliases: Vec::new(),
            namespace_aliases: Vec::new(),
            derived: Vec::new(),
            snapshot_aliases: Vec::new(),
            snapshot_derived: Vec::new(),
            reflected: Default::default(),
            reopened: Default::default(),
            named_writes: Default::default(),
            boot_namespaces: None,
            boot_input_namespaces: None,
            boot_value_consts: None,
            boot_value_const_leaves: Default::default(),
            boot_alias_names: None,
            boot_ancestors: None,
            boot_nesting: Vec::new(),
            boot_unknown_scope_depth: 0,
            ignore_nested_writes: true,
            nested_scope_depth: 0,
            ignore_const_writes: false,
            element_escapes: Default::default(),
        };
        for stmt in stmts {
            ruby_prism::Visit::visit(&mut scan, stmt);
        }
        let ConstTaint { top_writes, mut tainted, aliases, derived, element_escapes, .. } = scan;
        tainted.extend(top_writes.into_iter().filter(|(_, n)| *n > 1).map(|(name, _)| name));
        let mut keys = tainted.clone();
        Self::alias_closure(&mut keys, &aliases, &derived);
        tainted.extend(element_escapes);
        Self::alias_closure(&mut tainted, &aliases, &derived);
        (tainted, keys)
    }

    /// Like `scan_keys`, but visits only top-level class-body statements
    /// outside `def` and `class << self` definitions, returning names whose
    /// contents or elements could be mutated or escaped during class loading.
    pub(super) fn scan_top_level(stmts: &[Node<'_>]) -> crate::det::HashSet<String> {
        let mut scan = ConstTaint {
            proven_reads: Default::default(),
            top_level: stmts
                .iter()
                .filter(|s| s.as_constant_write_node().is_some() || super::multi_constants::pairs_to_fold(s).is_some())
                .map(|s| s.location().start_offset())
                .collect(),
            top_writes: Default::default(),
            tainted: Default::default(),
            rebinding_tainted: Default::default(),
            aliases: Vec::new(),
            namespace_aliases: Vec::new(),
            derived: Vec::new(),
            snapshot_aliases: Vec::new(),
            snapshot_derived: Vec::new(),
            reflected: Default::default(),
            reopened: Default::default(),
            named_writes: Default::default(),
            boot_namespaces: None,
            boot_input_namespaces: None,
            boot_value_consts: None,
            boot_value_const_leaves: Default::default(),
            boot_alias_names: None,
            boot_ancestors: None,
            boot_nesting: Vec::new(),
            boot_unknown_scope_depth: 0,
            ignore_nested_writes: true,
            nested_scope_depth: 0,
            ignore_const_writes: false,
            element_escapes: Default::default(),
        };
        fn visit_load_time(scan: &mut ConstTaint, stmts: &[Node<'_>]) {
            for stmt in stmts {
                if stmt.as_def_node().is_some() {
                    continue;
                }
                if let Some(sc) = stmt.as_singleton_class_node() {
                    if let Some(body) = sc.body().and_then(|b| b.as_statements_node()) {
                        let inner: Vec<Node<'_>> = body.body().iter().collect();
                        visit_load_time(scan, &inner);
                    }
                    continue;
                }
                ruby_prism::Visit::visit(scan, stmt);
            }
        }
        visit_load_time(&mut scan, stmts);
        let ConstTaint { top_writes, mut tainted, aliases, derived, element_escapes, .. } = scan;
        tainted.extend(top_writes.into_iter().filter(|(_, n)| *n > 1).map(|(name, _)| name));
        tainted.extend(element_escapes);
        Self::alias_closure(&mut tainted, &aliases, &derived);
        tainted
    }

    /// A whole file, for constants other bodies read: every write but the
    /// plain top-level ones at `direct_writes` taints its name, as do the
    /// mutations and escapes [`ConstTaint::scan`] finds. A name written
    /// once in each of two owners is two constants, so no write count
    /// here: an owner declared twice is refused by its table instead.
    /// Returns the tainted names and the [`REFLECTION_METHODS`] receivers.
    fn scan_tree(
        root: &Node<'_>,
        direct_writes: crate::det::HashSet<usize>,
    ) -> TreeTaint {
        let mut scan = ConstTaint {
            proven_reads: Default::default(),
            top_level: direct_writes,
            top_writes: Default::default(),
            tainted: Default::default(),
            rebinding_tainted: Default::default(),
            aliases: Vec::new(),
            namespace_aliases: Vec::new(),
            derived: Vec::new(),
            snapshot_aliases: Vec::new(),
            snapshot_derived: Vec::new(),
            reflected: Default::default(),
            reopened: Default::default(),
            named_writes: Default::default(),
            boot_namespaces: None,
            boot_input_namespaces: None,
            boot_value_consts: None,
            boot_value_const_leaves: Default::default(),
            boot_alias_names: None,
            boot_ancestors: None,
            boot_nesting: Vec::new(),
            boot_unknown_scope_depth: 0,
            ignore_nested_writes: false,
            nested_scope_depth: 0,
            ignore_const_writes: false,
            element_escapes: Default::default(),
        };
        ruby_prism::Visit::visit(&mut scan, root);
        let ConstTaint {
            mut tainted,
            mut rebinding_tainted,
            aliases,
            namespace_aliases,
            derived,
            snapshot_aliases,
            snapshot_derived,
            reflected,
            reopened,
            named_writes,
            element_escapes,
            ..
        } = scan;
        let mut keys = tainted.clone();
        Self::alias_closure(&mut keys, &aliases, &derived);
        tainted.extend(element_escapes);
        let mut snapshot_taint = tainted.clone();
        snapshot_taint.extend(named_writes.iter().cloned());
        rebinding_tainted.extend(named_writes);
        Self::alias_closure(&mut tainted, &aliases, &derived);
        TreeTaint { tainted, rebinding_tainted, keys, reflected, reopened, aliases, namespace_aliases, derived, snapshot_taint, snapshot_aliases, snapshot_derived }
    }

    /// The names a source that runs at boot may leave with another value:
    /// the constants it writes outside `direct_writes`, mutates or lets a
    /// variable hold, and each constant a `const_set` / `remove_const`
    /// names; with its alias edges (`ALIAS = KINDS`) and derived edges,
    /// left unclosed. A call on an owner (`Gadget.count`, `Vendor::Gadget.class_eval`)
    /// is not a write to one of its constants: a mutation inside the
    /// block is scanned on its own.
    pub(super) fn scan_boot(
        root: &Node<'_>,
        direct_writes: crate::det::HashSet<usize>,
        namespaces: &'a crate::det::HashSet<String>,
        input_namespaces: &'a crate::det::HashSet<String>,
        value_consts: &'a crate::det::HashSet<String>,
        alias_names: Option<&'a crate::det::HashSet<String>>,
        ancestors: Option<&'a dyn Fn(&str) -> Option<crate::det::HashSet<String>>>,
    ) -> (
        crate::det::HashSet<String>,
        crate::det::HashSet<String>,
        Vec<(String, String)>,
        Vec<(String, String)>,
    ) {
        let value_const_leaves: crate::det::HashSet<String> = value_consts
            .iter()
            .map(|name| name.rsplit("::").next().unwrap_or(name).to_string())
            .collect();
        let mut scan = ConstTaint {
            proven_reads: Default::default(),
            top_level: direct_writes,
            top_writes: Default::default(),
            tainted: Default::default(),
            rebinding_tainted: Default::default(),
            aliases: Vec::new(),
            namespace_aliases: Vec::new(),
            derived: Vec::new(),
            snapshot_aliases: Vec::new(),
            snapshot_derived: Vec::new(),
            reflected: Default::default(),
            reopened: Default::default(),
            named_writes: Default::default(),
            boot_namespaces: Some(namespaces),
            boot_input_namespaces: Some(input_namespaces),
            boot_value_consts: Some(value_consts),
            boot_value_const_leaves: value_const_leaves,
            boot_alias_names: alias_names,
            boot_ancestors: ancestors,
            boot_nesting: Vec::new(),
            boot_unknown_scope_depth: 0,
            ignore_nested_writes: false,
            nested_scope_depth: 0,
            ignore_const_writes: false,
            element_escapes: Default::default(),
        };
        ruby_prism::Visit::visit(&mut scan, root);
        let ConstTaint { mut tainted, mut rebinding_tainted, aliases, derived, named_writes, element_escapes, .. } = scan;
        tainted.extend(element_escapes);
        tainted.extend(named_writes.iter().cloned());
        rebinding_tainted.extend(named_writes);
        // Unclosed: an alias one boot source writes and another mutates
        // through is one object, so the caller closes over every boot
        // source's edges together (`EnumConstants::finish`).
        (tainted, rebinding_tainted, aliases, derived)
    }

    /// Mutations and value escapes in a non-input ignored `lib/` file, without
    /// treating the file's own constant definitions or `const_set`/`remove_const`
    /// calls as list mutations (real constant rebindings are checked separately
    /// against recorded paths by `record_foreign_rebindings`).
    pub(super) fn scan_list_changes(
        root: &Node<'_>,
        namespaces: &'a crate::det::HashSet<String>,
        value_consts: &'a crate::det::HashSet<String>,
    ) -> crate::det::HashSet<String> {
        let value_const_leaves: crate::det::HashSet<String> = value_consts
            .iter()
            .map(|name| name.rsplit("::").next().unwrap_or(name).to_string())
            .collect();
        let mut scan = ConstTaint {
            proven_reads: Default::default(),
            top_level: Default::default(),
            top_writes: Default::default(),
            tainted: Default::default(),
            rebinding_tainted: Default::default(),
            aliases: Vec::new(),
            namespace_aliases: Vec::new(),
            derived: Vec::new(),
            snapshot_aliases: Vec::new(),
            snapshot_derived: Vec::new(),
            reflected: Default::default(),
            reopened: Default::default(),
            named_writes: Default::default(),
            boot_namespaces: Some(namespaces),
            boot_input_namespaces: Some(namespaces),
            boot_value_consts: Some(value_consts),
            boot_value_const_leaves: value_const_leaves,
            boot_alias_names: None,
            boot_ancestors: None,
            boot_nesting: Vec::new(),
            boot_unknown_scope_depth: 0,
            ignore_nested_writes: false,
            nested_scope_depth: 0,
            ignore_const_writes: true,
            element_escapes: Default::default(),
        };
        ruby_prism::Visit::visit(&mut scan, root);
        let ConstTaint { mut tainted, aliases, derived, element_escapes, .. } = scan;
        tainted.extend(element_escapes);
        Self::alias_closure(&mut tainted, &aliases, &derived);
        tainted
    }

    /// [`Self::alias_closure`] for a caller that collects taints, alias edges,
    /// and derived edges from several sources before closing them.
    pub(super) fn close_aliases(
        tainted: &mut crate::det::HashSet<String>,
        aliases: &[(String, String)],
        derived: &[(String, String)],
    ) {
        Self::alias_closure(tainted, aliases, derived);
    }

    fn push_boot_scope(&mut self, path_node: &Node<'_>) -> Option<bool> {
        if self.boot_ancestors.is_none() {
            return None;
        }
        let Some(path) = enum_constants::EnumConstants::path(path_node) else {
            self.boot_unknown_scope_depth += 1;
            return Some(false);
        };
        if path.contains("::") && !path.starts_with("::") && !self.boot_nesting.is_empty() {
            self.boot_unknown_scope_depth += 1;
            return Some(false);
        }
        let qualified = if let Some(rooted) = path.strip_prefix("::") {
            rooted.to_string()
        } else if let Some(owner) = self.boot_nesting.last() {
            format!("{owner}::{path}")
        } else {
            path.clone()
        };
        // Reopening a namespace alias (`Alias = Actual; module Alias`) targets
        // `Actual`'s constants rather than `Alias::*`; treat it as an uncertain
        // scope so mutations inside it fall back conservatively.
        let leaf = path.rsplit("::").next().unwrap_or(path.as_str());
        let is_alias = self.boot_alias_names.is_some_and(|aliases| {
            aliases.contains(&qualified) || aliases.contains(leaf)
        }) || self.boot_value_consts.is_some_and(|vc| vc.contains(&qualified));
        if is_alias {
            self.boot_unknown_scope_depth += 1;
            return Some(false);
        }
        self.boot_nesting.push(qualified);
        Some(true)
    }

    fn pop_boot_scope(&mut self, pushed: Option<bool>) {
        match pushed {
            Some(true) => {
                self.boot_nesting.pop();
            }
            Some(false) => {
                self.boot_unknown_scope_depth -= 1;
            }
            None => {}
        }
    }

    /// Whether a boot source's receiver chain (`Gadget.count`,
    /// `Vendor::Gadget.class_eval`) is rooted at a class or module rather
    /// than at a constant it could change: a bare name an input namespace
    /// has, a path an input defines as a namespace, or a path rooted
    /// outside the inputs (a library class). `Catalog::KINDS` is rooted in
    /// an input namespace and is not one, so it is a constant, whatever
    /// else is named `KINDS`.
    fn names_boot_namespace(&self, node: &Node<'_>) -> bool {
        let Some(namespaces) = self.boot_namespaces else { return false };
        let Some(raw_path) = chain_root_path(node) else { return false };
        let rooted = raw_path.starts_with("::");
        let path = raw_path.trim_start_matches("::");
        match path.split_once("::") {
            None => {
                let Some(value_consts) = self.boot_value_consts else {
                    return namespaces.iter().any(|ns| ns.rsplit("::").next() == Some(path));
                };
                // Uncertain lexical scope or no ancestor table (`record_list_changes`):
                // value-first conservative fallback so a colliding namespace leaf
                // cannot mask a mutation of a lexically reachable value constant.
                let Some(ancestors) = self.boot_ancestors else {
                    return !self.boot_value_const_leaves.contains(path);
                };
                if !rooted && self.boot_unknown_scope_depth > 0 {
                    return !self.boot_value_const_leaves.contains(path);
                }
                let input_namespaces = self.boot_input_namespaces.unwrap_or(namespaces);
                let ancestor_has_value = |owner: &str| -> bool {
                    match ancestors(owner) {
                        None => self.boot_value_const_leaves.contains(path),
                        Some(ancs) => {
                            for anc in ancs.iter().map(String::as_str).chain(["Object", "Kernel", "BasicObject"]) {
                                if anc == "Object" && value_consts.contains(path) {
                                    return true;
                                }
                                if value_consts.contains(&format!("{anc}::{path}")) {
                                    return true;
                                }
                            }
                            false
                        }
                    }
                };
                if rooted {
                    if value_consts.contains(path) {
                        return false;
                    }
                    if input_namespaces.contains(path) {
                        return true;
                    }
                    return !ancestor_has_value("Object");
                }
                // Ruby lexical lookup: enclosing owners innermost-first, then the
                // innermost owner's ancestors (which includes Object/Kernel/BasicObject),
                // then top-level Object. Only pre-boot input namespaces can shadow
                // an outer value constant (a namespace declared in a later boot file
                // must not suppress an earlier boot mutation).
                for owner in self.boot_nesting.iter().rev() {
                    let cand = format!("{owner}::{path}");
                    if value_consts.contains(&cand) {
                        return false;
                    }
                    if input_namespaces.contains(&cand) {
                        return true;
                    }
                }
                let innermost = self.boot_nesting.last().map(String::as_str).unwrap_or("Object");
                if ancestor_has_value(innermost) {
                    return false;
                }
                if value_consts.contains(path) {
                    return false;
                }
                true
            }
            Some((first, _)) => {
                if let Some(value_consts) = self.boot_value_consts {
                    if value_consts.contains(path)
                        || (!rooted
                            && self
                                .boot_nesting
                                .iter()
                                .rev()
                                .any(|owner| value_consts.contains(&format!("{owner}::{path}"))))
                    {
                        return false;
                    }
                }
                namespaces.contains(path) || !namespaces.iter().any(|ns| ns.split("::").next() == Some(first))
            }
        }
    }

    fn alias_closure(
        tainted: &mut crate::det::HashSet<String>,
        aliases: &[(String, String)],
        derived: &[(String, String)],
    ) {
        // Across alias edges both ways, and derived edges source -> target,
        // until nothing changes.
        loop {
            let before = tainted.len();
            for (a, b) in aliases {
                if tainted.contains(a) || tainted.contains(b) {
                    tainted.insert(a.clone());
                    tainted.insert(b.clone());
                }
            }
            for (source, target) in derived {
                if tainted.contains(source) {
                    tainted.insert(target.clone());
                }
            }
            if tainted.len() == before {
                break;
            }
        }
    }

    /// `x = MODES` (or `@x`, `@@x`, `$x`, or `MODES.to_a`): the variable
    /// may mutate the constant later, out of this pass's sight.
    fn escape(&mut self, value: &Node<'_>) {
        if self.names_boot_namespace(value) {
            return;
        }
        self.taint_root(value);
        if let Some(root) = shallow_container_root(value) {
            self.element_escapes.insert(root);
        }
    }

    /// Taint the constant `chain` is rooted at: as a whole, or, when the
    /// chain reaches it through an element read (directly or via a shallow
    /// container such as `H.values.first`), only its elements.
    fn taint_root(&mut self, chain: &Node<'_>) {
        if let Some(root) = chain_root(chain) {
            if reads_an_element(chain) {
                self.element_escapes.insert(root);
            } else {
                self.tainted.insert(root);
            }
        } else if let Some(root) = shallow_element_root(chain) {
            self.element_escapes.insert(root);
        }
    }

    /// `NAME = written` at the top of the body.
    fn top_write(&mut self, name: String, written: &Node<'_>) {
        enum NamespaceAliasKind {
            Never,
            OnlyIfRedefined(&'static str),
            Possible,
        }
        fn classify_namespace_rhs(node: &Node<'_>) -> NamespaceAliasKind {
            if let Some(inner) = single_parenthesized(node) {
                return classify_namespace_rhs(&inner);
            }
            if let Some(inner) = make_shareable_value(node) {
                return classify_namespace_rhs(&inner);
            }
            if let Some(call) = node.as_call_node() {
                let method = constant_id_str(&call.name());
                if method == "freeze"
                    && call.arguments().is_none()
                    && call.block().is_none()
                    && let Some(recv) = call.receiver()
                {
                    return classify_namespace_rhs(&recv);
                }
                if let Some(recv) = call.receiver()
                    && let Some(path) = enum_constants::EnumConstants::path(&recv)
                {
                    let bare = path.trim_start_matches("::");
                    if bare == "Data" && method == "define" {
                        return NamespaceAliasKind::OnlyIfRedefined("Data");
                    }
                    if bare == "Struct" && method == "new" {
                        return NamespaceAliasKind::OnlyIfRedefined("Struct");
                    }
                }
            }
            if matches!(
                node,
                Node::StringNode { .. }
                    | Node::InterpolatedStringNode { .. }
                    | Node::RegularExpressionNode { .. }
                    | Node::InterpolatedRegularExpressionNode { .. }
                    | Node::ArrayNode { .. }
                    | Node::HashNode { .. }
                    | Node::KeywordHashNode { .. }
                    | Node::RangeNode { .. }
                    | Node::IntegerNode { .. }
                    | Node::FloatNode { .. }
                    | Node::RationalNode { .. }
                    | Node::ImaginaryNode { .. }
                    | Node::SymbolNode { .. }
                    | Node::InterpolatedSymbolNode { .. }
                    | Node::TrueNode { .. }
                    | Node::FalseNode { .. }
                    | Node::NilNode { .. }
            ) {
                NamespaceAliasKind::Never
            } else {
                NamespaceAliasKind::Possible
            }
        }
        // `NAME = Ractor.make_shareable(value)` is `value`, frozen: it aliases what `value` reads, not `Ractor`.
        let value = make_shareable_value(written);
        let value = value.as_ref().unwrap_or(written);
        let (aliased, derived) = constant_reads_classified(value);
        let ns_kind = classify_namespace_rhs(value);
        for read in &aliased {
            self.aliases.push((name.clone(), read.clone()));
            match ns_kind {
                NamespaceAliasKind::Never => {}
                NamespaceAliasKind::OnlyIfRedefined(factory) => {
                    self.namespace_aliases.push((name.clone(), read.clone(), Some(factory)));
                }
                NamespaceAliasKind::Possible => {
                    self.namespace_aliases.push((name.clone(), read.clone(), None));
                }
            }
        }
        for read in &derived {
            self.derived.push((read.clone(), name.clone()));
        }
        // The keys array does not alias the enum's namespace, so namespace
        // mutation must not taint a snapshot through that alias.
        fn fresh_keys(node: &Node<'_>) -> bool {
            if let Some(inner) = single_parenthesized(node) { return fresh_keys(&inner); }
            let Some(call) = node.as_call_node() else { return false };
            if call.arguments().is_some() || call.block().is_some() { return false; }
            match constant_id_str(&call.name()).as_ref() {
                "keys" => true,
                "freeze" | "dup" => call.receiver().is_some_and(|receiver| fresh_keys(&receiver)),
                _ => false,
            }
        }
        if !fresh_keys(value) {
            self.snapshot_aliases
                .extend(aliased.into_iter().map(|read| (name.clone(), read)));
            self.snapshot_derived
                .extend(derived.into_iter().map(|read| (read, name.clone())));
        }
        *self.top_writes.entry(name).or_default() += 1;
    }

    fn taint(&mut self, name: Option<ruby_prism::ConstantId<'_>>) {
        if let Some(name) = name {
            let s = constant_id_str(&name).to_string();
            self.rebinding_tainted.insert(s.clone());
            self.tainted.insert(s);
        }
    }

    fn taint_bare_constant_arg(&mut self, arg: &Node<'_>) {
        if let Some(inner) = single_parenthesized(arg) {
            self.taint_bare_constant_arg(&inner);
            return;
        }
        if self.names_boot_namespace(arg) {
            return;
        }
        if let Some(read) = arg.as_constant_read_node() {
            self.taint(Some(read.name()));
        } else if let Some(path) = arg.as_constant_path_node() {
            self.taint(path.name());
        }
    }
}

impl<'pr> ruby_prism::Visit<'pr> for ConstTaint<'_> {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        if self.boot_ancestors.is_some() {
            let cp = node.constant_path();
            ruby_prism::Visit::visit(self, &cp);
            if let Some(superclass) = node.superclass() {
                ruby_prism::Visit::visit(self, &superclass);
            }
            let pushed = self.push_boot_scope(&cp);
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            self.pop_boot_scope(pushed);
            return;
        }
        if self.ignore_nested_writes {
            let prev = self.nested_scope_depth;
            // Only an unqualified `class Inner` (`ConstantReadNode`) is guaranteed
            // to open a nested distinct owner (`Owner::Inner`). A rooted or
            // qualified declaration (`class ::Gadget`, `class Outer::Gadget`) can
            // reopen the enclosing owner and must keep tainting its constants.
            self.nested_scope_depth = if node.constant_path().as_constant_read_node().is_some() {
                prev + 1
            } else {
                0
            };
            ruby_prism::visit_class_node(self, node);
            self.nested_scope_depth = prev;
        } else {
            ruby_prism::visit_class_node(self, node);
        }
    }
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        if self.boot_ancestors.is_some() {
            let cp = node.constant_path();
            ruby_prism::Visit::visit(self, &cp);
            let pushed = self.push_boot_scope(&cp);
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            self.pop_boot_scope(pushed);
            return;
        }
        if self.ignore_nested_writes {
            let prev = self.nested_scope_depth;
            self.nested_scope_depth = if node.constant_path().as_constant_read_node().is_some() {
                prev + 1
            } else {
                0
            };
            ruby_prism::visit_module_node(self, node);
            self.nested_scope_depth = prev;
        } else {
            ruby_prism::visit_module_node(self, node);
        }
    }
    fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
        if self.boot_ancestors.is_some() {
            ruby_prism::Visit::visit(self, &node.expression());
            self.boot_unknown_scope_depth += 1;
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            self.boot_unknown_scope_depth -= 1;
            return;
        }
        ruby_prism::visit_singleton_class_node(self, node);
    }
    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        if self.ignore_const_writes {
            let name = constant_id_str(&node.name()).to_string();
            self.top_write(name, &node.value());
            ruby_prism::visit_constant_write_node(self, node);
            return;
        }
        if self.ignore_nested_writes && self.nested_scope_depth > 0 {
            let value = make_shareable_value(&node.value()).unwrap_or_else(|| node.value());
            self.escape(&value);
            ruby_prism::visit_constant_write_node(self, node);
            return;
        }
        let name = constant_id_str(&node.name()).to_string();
        if self.top_level.contains(&node.location().start_offset()) {
            self.top_write(name, &node.value());
        } else {
            self.rebinding_tainted.insert(name.clone());
            self.tainted.insert(name);
        }
        ruby_prism::visit_constant_write_node(self, node);
    }
    fn visit_constant_operator_write_node(&mut self, node: &ruby_prism::ConstantOperatorWriteNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(Some(node.name()));
        }
        ruby_prism::visit_constant_operator_write_node(self, node);
    }
    fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(Some(node.name()));
        }
        ruby_prism::visit_constant_or_write_node(self, node);
    }
    fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(Some(node.name()));
        }
        ruby_prism::visit_constant_and_write_node(self, node);
    }
    // `A, B = …` and `rescue => A` write through a target node.
    fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(Some(node.name()));
        }
    }
    // `self::NAME = …`, `Widget::NAME << …` and the like: tainted by
    // their last segment, whatever the scope names.
    fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(node.target().name());
        }
        ruby_prism::visit_constant_path_write_node(self, node);
    }
    fn visit_constant_path_operator_write_node(&mut self, node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(node.target().name());
        }
        ruby_prism::visit_constant_path_operator_write_node(self, node);
    }
    fn visit_constant_path_or_write_node(&mut self, node: &ruby_prism::ConstantPathOrWriteNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(node.target().name());
        }
        ruby_prism::visit_constant_path_or_write_node(self, node);
    }
    fn visit_constant_path_and_write_node(&mut self, node: &ruby_prism::ConstantPathAndWriteNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(node.target().name());
        }
        ruby_prism::visit_constant_path_and_write_node(self, node);
    }
    fn visit_constant_path_target_node(&mut self, node: &ruby_prism::ConstantPathTargetNode<'pr>) {
        if !self.ignore_const_writes {
            self.taint(node.name());
        }
        ruby_prism::visit_constant_path_target_node(self, node);
    }
    // A call outside the read-only set taints the constant its receiver
    // chain is rooted at: `MODES << "c"`, and `MODES.to_a << "c"` or
    // `MODES.first << "x"`, whose receivers may be the constant itself
    // or one of its elements.
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        // Proven enum reads cannot mutate the source namespace; treating them
        // as arbitrary calls would taint an independent keys snapshot.
        if self.proven_reads.contains(&(node.location().start_offset(), node.location().end_offset())) {
            return;
        }
        // `Catalog.const_set(:KINDS, …)`, or a receiverless one in the
        // owner's body: either replaces that name.
        if !self.ignore_const_writes
            && let Some(name) = named_constant_write(node).or_else(|| dispatched_named_constant_write(node))
        {
            self.named_writes.insert(name);
        }
        if let Some(recv) = node.receiver() {
            let method = constant_id_str(&node.name());
            if !reads_without_mutating(&recv, &method) && !self.names_boot_namespace(&recv) {
                self.taint_root(&recv);
                // When a mutating call on an element of a constant receives a
                // constant as an argument (`H.fetch("a").push(H)`), that
                // constant can be retained inside the element and mutated later
                // through another element read (`H.fetch("a").first.clear`).
                if (reads_an_element(&recv) || shallow_element_root(&recv).is_some())
                    && let Some(args) = node.arguments()
                {
                    for arg in args.arguments().iter() {
                        self.taint_bare_constant_arg(&arg);
                    }
                }
            } else if let Some(block) = node.block()
                && !is_pure_symbol_block(&block)
                && !self.names_boot_namespace(&recv)
                && let Some(root) = shallow_container_root(&recv)
            {
                // A block-taking call on a shallow container (`H.values.each { |v| v.replace("live") }`,
                // `H.values.map { |v| v << "!" }`) receives the constant's shared elements.
                self.element_escapes.insert(root);
            }
            if REFLECTION_METHODS.contains(&method.as_ref()) && !send_cannot_reflect(node, false) && !eval_block_is_def_only(node) {
                if let Some(root) = chain_root(&recv) {
                    if !dynamic_dispatch(node) {
                        self.reopened.insert(root.clone());
                    }
                    // `Object.const_set(:Name, …)` defines or replaces the
                    // one top-level `Name`, not every owner.
                    match named_constant_write(node) {
                        Some(name) if root == "Object" => self.reflected.insert(name),
                        _ => self.reflected.insert(root),
                    };
                }
            }
            // `"Kinds".constantize` is the owner itself. A computed name
            // (`model_name.constantize`) is not followed.
            if matches!(method.as_ref(), "constantize" | "safe_constantize")
                && let Some(name) = string_value(&recv)
            {
                self.reflected.extend(name.trim_start_matches("::").split("::").map(str::to_string));
                self.reopened.extend(name.trim_start_matches("::").split("::").map(str::to_string));
            }
        }
        ruby_prism::visit_call_node(self, node);
    }
    fn visit_index_operator_write_node(&mut self, node: &ruby_prism::IndexOperatorWriteNode<'pr>) {
        if let Some(recv) = node.receiver()
            && !self.names_boot_namespace(&recv)
        {
            self.taint_root(&recv);
        }
        ruby_prism::visit_index_operator_write_node(self, node);
    }
    fn visit_index_or_write_node(&mut self, node: &ruby_prism::IndexOrWriteNode<'pr>) {
        if let Some(recv) = node.receiver()
            && !self.names_boot_namespace(&recv)
        {
            self.taint_root(&recv);
        }
        ruby_prism::visit_index_or_write_node(self, node);
    }
    fn visit_index_and_write_node(&mut self, node: &ruby_prism::IndexAndWriteNode<'pr>) {
        if let Some(recv) = node.receiver()
            && !self.names_boot_namespace(&recv)
        {
            self.taint_root(&recv);
        }
        ruby_prism::visit_index_and_write_node(self, node);
    }
    fn visit_index_target_node(&mut self, node: &ruby_prism::IndexTargetNode<'pr>) {
        let recv = node.receiver();
        if !self.names_boot_namespace(&recv) {
            self.taint_root(&recv);
        }
        ruby_prism::visit_index_target_node(self, node);
    }
    fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
        self.escape(&node.value());
        ruby_prism::visit_local_variable_write_node(self, node);
    }
    fn visit_local_variable_or_write_node(&mut self, node: &ruby_prism::LocalVariableOrWriteNode<'pr>) {
        self.escape(&node.value());
        ruby_prism::visit_local_variable_or_write_node(self, node);
    }
    fn visit_instance_variable_write_node(&mut self, node: &ruby_prism::InstanceVariableWriteNode<'pr>) {
        self.escape(&node.value());
        ruby_prism::visit_instance_variable_write_node(self, node);
    }
    fn visit_instance_variable_or_write_node(&mut self, node: &ruby_prism::InstanceVariableOrWriteNode<'pr>) {
        self.escape(&node.value());
        ruby_prism::visit_instance_variable_or_write_node(self, node);
    }
    fn visit_class_variable_write_node(&mut self, node: &ruby_prism::ClassVariableWriteNode<'pr>) {
        self.escape(&node.value());
        ruby_prism::visit_class_variable_write_node(self, node);
    }
    fn visit_global_variable_write_node(&mut self, node: &ruby_prism::GlobalVariableWriteNode<'pr>) {
        self.escape(&node.value());
        ruby_prism::visit_global_variable_write_node(self, node);
    }
    // `a, b = MODES, OTHER`: each right-hand element escapes, but for
    // `MIN, STATES = 2, MODES` at the top of the body, a write of each.
    fn visit_multi_write_node(&mut self, node: &ruby_prism::MultiWriteNode<'pr>) {
        let value = node.value();
        if self.top_level.contains(&node.location().start_offset())
            && let Some(pairs) = super::multi_constants::pairs_to_fold(&node.as_node())
        {
            for (name, written) in pairs {
                self.top_write(name, &written);
            }
            ruby_prism::Visit::visit(self, &value);
            return;
        }
        match value.as_array_node() {
            Some(array) => array.elements().iter().for_each(|el| self.escape(&el)),
            None => self.escape(&value),
        }
        ruby_prism::visit_multi_write_node(self, node);
    }
}

/// True when `class_eval` / `module_eval` / `instance_eval` (or `*_exec`) has
/// no arguments and a literal block whose top-level statements are solely
/// `def` method definitions whose bodies perform no constant reflection or
/// constant writes. Such a block only defines methods and cannot redefine or
/// reflectively mutate the receiver's constants.
pub(super) fn eval_block_is_def_only(call: &ruby_prism::CallNode<'_>) -> bool {
    let method = constant_id_str(&call.name());
    if !matches!(
        method.as_ref(),
        "class_eval" | "module_eval" | "instance_eval" | "class_exec" | "module_exec" | "instance_exec"
    ) {
        return false;
    }
    if call.arguments().is_some() {
        return false;
    }
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
        return false;
    };
    // An empty block defines nothing: it stays the reflection the call
    // names (`Gadget.class_eval { }` is no evidence the receiver is left
    // alone), so only a block with at least one `def` is exempt.
    let stmts = block.body().map(flatten_statements).unwrap_or_default();
    if stmts.is_empty() || !stmts.iter().all(|s| s.as_def_node().is_some()) {
        return false;
    }
    struct HasReflection {
        found: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for HasReflection {
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let name = constant_id_str(&node.name());
            if REFLECTION_METHODS.contains(&name.as_ref())
                || matches!(
                    name.as_ref(),
                    "eval"
                        | "constantize"
                        | "safe_constantize"
                        | "method"
                        | "public_method"
                        | "singleton_method"
                        | "instance_method"
                        | "public_instance_method"
                )
            {
                self.found = true;
                return;
            }
            ruby_prism::visit_call_node(self, node);
        }
        fn visit_constant_write_node(&mut self, _: &ruby_prism::ConstantWriteNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_path_write_node(&mut self, _: &ruby_prism::ConstantPathWriteNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_operator_write_node(&mut self, _: &ruby_prism::ConstantOperatorWriteNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_or_write_node(&mut self, _: &ruby_prism::ConstantOrWriteNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_and_write_node(&mut self, _: &ruby_prism::ConstantAndWriteNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_path_operator_write_node(&mut self, _: &ruby_prism::ConstantPathOperatorWriteNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_path_or_write_node(&mut self, _: &ruby_prism::ConstantPathOrWriteNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_path_and_write_node(&mut self, _: &ruby_prism::ConstantPathAndWriteNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_target_node(&mut self, _: &ruby_prism::ConstantTargetNode<'pr>) {
            self.found = true;
        }
        fn visit_constant_path_target_node(&mut self, _: &ruby_prism::ConstantPathTargetNode<'pr>) {
            self.found = true;
        }
    }
    let mut scan = HasReflection { found: false };
    if let Some(params) = block.parameters() {
        ruby_prism::Visit::visit(&mut scan, &params);
        if scan.found {
            return false;
        }
    }
    for stmt in &stmts {
        ruby_prism::Visit::visit(&mut scan, stmt);
        if scan.found {
            return false;
        }
    }
    true
}

/// The one expression inside `( … )`: `inclusion: (Kinds::ALL)` reads
/// what `inclusion: Kinds::ALL` does. `None` for anything else, including
/// `(a; b)`.
pub(crate) fn single_parenthesized<'pr>(node: &Node<'pr>) -> Option<Node<'pr>> {
    let body = node.as_parentheses_node()?.body()?;
    let mut stmts = flatten_statements(body);
    (stmts.len() == 1).then(|| stmts.pop().unwrap())
}

/// The key a constant read is folded under: its name, or for a path
/// (`Rule::LIMIT`, `::Rule::LIMIT`) the path as written, which
/// [`ClassConsts::import`] fills from the owner's table.
fn const_key(node: &Node<'_>) -> Option<String> {
    if let Some(cr) = node.as_constant_read_node() {
        return Some(constant_id_str(&cr.name()).to_string());
    }
    node.as_constant_path_node()?;
    enum_constants::EnumConstants::path(node)
}

/// `Regexp.escape` for the pattern `Regexp.union` builds: a backslash
/// before each character a pattern reads as an operator, and the escape
/// sequence for a control character. Ruby also escapes a space, `#` and
/// `-`, which mean themselves outside a character class and without the
/// `x` flag, so they are left as they are.
fn regexp_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' | '.' | '^' | '$' | '|' | '?' | '*' | '+' | '(' | ')' | '[' | ']' | '{' | '}' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{c}' => out.push_str("\\f"),
            '\u{b}' => out.push_str("\\v"),
            _ => out.push(c),
        }
    }
    out
}

/// Constants a class body assigns that an `enum` declaration below them
/// may name: the mapping itself (`enum :status, STATUSES`), a label
/// (`NAME => NAME`, `"#{PENDING}": 1`) or a stored value
/// (`active: ACTIVE`). Collected in source order so an alias
/// (`ROLE_B = ROLE_A`) resolves through the constant it names.
#[derive(Default)]
pub(super) struct ClassConsts {
    /// Literal Ruby truth values used by callback scheduling, including aliases.
    pub(super) truth_values: crate::det::HashMap<String, bool>,
    /// `NAME = "x"`, `NAME = :x`, `NAME = 3`, `NAME = OTHER`.
    pub(super) scalars: crate::det::HashMap<String, Literal>,
    /// Exact literal atoms preserving Ruby kind (`Symbol` stays `Literal::Sym`,
    /// `String` stays `Literal::Str`) for `[ *LIST, ATOM ]` and `message: CONST`.
    pub(super) atoms: crate::det::HashMap<String, Literal>,
    /// `NAME = %i[…]` / `{ … }`, as the mapping an enum would build.
    mappings: crate::det::HashMap<String, Vec<(String, EnumStored)>>,
    /// `NAME = %i[…]` / `%w[…]` — the bare labels, for the idioms that
    /// derive a mapping from them (`NAME.index_by(&:to_s)`).
    labels: crate::det::HashMap<String, Vec<String>>,
    /// `NAME = /pattern/flags`, `.freeze`d, aliased, or an interpolation
    /// of one other folded regex constant — `(pattern, flags)`. Used to
    /// resolve `validates …, format: { with: NAME }` (#985 follow-up).
    pub(super) regexes: crate::det::HashMap<String, (String, String)>,
    /// `NAME = %w[…]` / `%i[…]` / `[…]` of literals, `.freeze`d or an
    /// alias of another folded list: the literals with their kind kept
    /// (a Symbol is not a String), for `inclusion: { in: NAME }`.
    pub(super) lists: crate::det::HashMap<String, Vec<Literal>>,
    /// Subset of `lists` whose array object is proven frozen (written with
    /// `.freeze` or aliased from another frozen list constant).
    pub(super) frozen_lists: crate::det::HashSet<String>,
    /// Subset of `hash_keys` whose hash object is proven frozen.
    pub(super) frozen_hash_keys: crate::det::HashSet<String>,
    /// `NAME = 0..100` / `(1...5)`: folded integer ranges for
    /// `numericality: { in: NAME }`, `length: { in: NAME }`, and `inclusion: { in: NAME }`.
    pub(super) ranges: crate::det::HashMap<String, crate::dialect::InclusionRange>,
    /// Every constant, module, or class name the body itself defines,
    /// folded or not — anything an unqualified constant path's first
    /// segment could resolve to before Ruby reaches the top level.
    defined_names: crate::det::HashSet<String>,
    /// Constants written more than once, written conditionally, mutated, or
    /// aliased into a mutable binding (`ConstTaint::scan`), so runtime lookup
    /// at validation time would disagree with the value at class load time.
    pub(super) tainted_names: crate::det::HashSet<String>,
    /// Untainted single-assigned constants in this class whose RHS is an array
    /// literal (optionally `.freeze`d) that could not be statically folded into
    /// `lists` (for example `RESERVED = [*OTHER, "x"].freeze`).
    pub(super) runtime_array_names: crate::det::HashSet<String>,
    /// List and Hash constants this body changes, so that no copy of them is right (`MODES << mode`).
    pub(super) changed_lists: crate::det::HashSet<String>,
    /// Lists and Hashes of another owner that do not fold here because the app may change them, or may reach the owner
    /// by reflection (`EnumConstants::owner_live_list`): read when the validation runs, as Rails reads the same object.
    pub(super) live_foreign_lists: crate::det::HashSet<String>,
    /// The class sits directly at the top level (`class User`, not
    /// `module Admin; class User` nor `class Admin::User`), so its
    /// lexical scope is only its own body. Set by `ingest_model`;
    /// `false` everywhere else, which is the conservative answer.
    top_level: bool,
    /// Names any app source defines below the top level
    /// (`EnumConstants::nested_names`): what an ancestor of the class
    /// (its superclass chain, an included module) could define.
    app_nested_names: std::rc::Rc<crate::det::HashSet<String>>,
    /// First segments of every name the app defines or reopens
    /// (`EnumConstants::top_level_names`): a top-level namespace the app
    /// touches, whose standard-library contents it may have replaced.
    app_top_level_names: std::rc::Rc<crate::det::HashSet<String>>,
    /// Lexical owners enclosing this body (innermost first), used to resolve
    /// canonical class/module identities in Hash keys.
    lexical_owners: Vec<String>,
    /// App-wide qualified names of genuine `class`/`module` declarations
    /// (`EnumConstants::distinct_class_names`), never assigned via `NAME = ...`.
    app_class_names: std::rc::Rc<crate::det::HashSet<String>>,
    /// Top-level `class Name` / `module Name` declarations inside this body.
    local_defined_classes: crate::det::HashSet<String>,
    /// Top-level `NAME = ...` constant writes inside this body.
    written_const_names: crate::det::HashSet<String>,
    /// `NAME = 3`, `NAME = (2**31) - 1`, `NAME = 4 * (OTHER + 1)`: every
    /// Integer the class body folds, at the width Ruby computes it (an
    /// `i128`, so `2**63` is kept exactly; `scalars` holds the ones that
    /// fit an `i64`).
    pub(super) integers: crate::det::HashMap<String, i128>,
    /// The `regexes` built with `Regexp.union` (directly, or reading one
    /// that was), which only hold while `Regexp` is Ruby's own.
    pub(super) from_union: crate::det::HashSet<String>,
    /// The app defines a constant named `Regexp` somewhere, which a
    /// body's `Regexp.union` may resolve to: no union folds. Set by
    /// [`ClassConsts::import`].
    regexp_shadowed: bool,
    /// `NAME = { "a" => …, b: … }`, `.freeze`d or an alias of another:
    /// the keys, each a literal kept with its kind, in order. The values
    /// are never read. For `inclusion: { in: NAME.keys }` and
    /// `inclusion: { in: NAME }` (`Hash#include?` is `key?`).
    pub(super) hash_keys: crate::det::HashMap<String, Vec<Literal>>,
    /// `NAME = { title: 120, body: 500 }.freeze` (or an alias of one):
    /// strict ASCII-safe literal keys mapped to `Some(i64)` for exact integer
    /// values and `None` for non-integer values, for `NAME[:key]` and
    /// `NAME.fetch(:key)` integer subscript folding.
    pub(super) hash_int_entries: crate::det::HashMap<String, Vec<(Literal, Option<i64>)>>,
    /// `NAME = { K => "a", … }`: folded literal values of an untainted Hash
    /// constant, for `NAME.values` in `enum` and `inclusion:`.
    hash_values: crate::det::HashMap<String, Vec<Literal>>,
    /// `NAME = { "a" => %w[x y], "b" => %w[z] }`: folded flattened literal
    /// values of an untainted Hash constant, for `NAME.values.flatten`.
    hash_flat_values: crate::det::HashMap<String, Vec<Literal>>,
    /// Class-load-time snapshots of Hash keys/values/flattened values and
    /// lists derived from them (e.g. `KINDS = DEFAULTS.keys.freeze`) for
    /// `enum` declarations that run synchronously while the class body loads.
    /// Kept separate from `lists`/`hash_keys` so runtime validation taint
    /// rules remain unchanged when methods call `.fetch`/`[]` on the Hash.
    load_hash_keys: crate::det::HashMap<String, Vec<Literal>>,
    load_hash_values: crate::det::HashMap<String, Vec<Literal>>,
    load_hash_flat_values: crate::det::HashMap<String, Vec<Literal>>,
    load_lists: crate::det::HashMap<String, Vec<Literal>>,
    /// Keys of Hash constants whose only local taint is an element read
    /// (`label = H.fetch(k)`). Kept out of `hash_keys` until `import`
    /// confirms app-wide key taint (and reflection / write counts) agrees.
    element_hash_keys: crate::det::HashMap<String, Vec<Literal>>,
    /// Frozen Hash integer entries for constants whose only local taint is an
    /// element read (`limit = MAX_LENGTHS[:title]`). Kept out of
    /// `hash_int_entries` until `promote_element_hash_keys` / `import_foreign`
    /// confirms app-wide immutability via `owner_immutable_constant`.
    pub(super) element_hash_int_entries: crate::det::HashMap<String, Vec<(Literal, Option<i64>)>>,
    /// Lists derived directly from an `element_hash_keys` constant's `.keys`
    /// (`KINDS = DEFAULTS.keys.freeze`), promoted alongside `DEFAULTS` once
    /// `promote_element_hash_keys` verifies app-wide key safety.
    element_key_lists: crate::det::HashMap<String, (String, Vec<Literal>)>,
    /// An enum the class body declared so far, by the class method Rails
    /// names after it (`enum :status` → `statuses`): its labels, which
    /// `statuses.keys` answers. The labels, whatever the enum stores: the
    /// lowered check turns them into stored values where it reads those
    /// (`model_to_library::validations`).
    enum_labels: crate::det::HashMap<String, Vec<String>>,
    /// The same enums' labels with what each is stored as.
    enum_mappings: crate::det::HashMap<String, Vec<(String, Literal)>>,
    /// Where the body reads one of its own enums through its own name
    /// (`Product.statuses` in `class Product`), by the call's offsets.
    own_enum_reads: crate::det::HashSet<(usize, usize)>,
    /// Where it reads `statuses` or `self.statuses` and a class method of
    /// that name is defined over the enum's.
    redefined_reads: crate::det::HashSet<(usize, usize)>,
    enum_key_lists: crate::det::HashMap<(usize, usize), Vec<Literal>>,
    enum_key_constants: crate::det::HashSet<String>,
    /// True when folding constants for a deferred concern hook (`included do` /
    /// `prepended do`), which executes after the module body finishes defining
    /// its constants. Immediate model class bodies keep `false` so a constant
    /// written after a declaration does not bind it.
    deferred: bool,
    /// Source end offset of each top-level `NAME = …` written in this class
    /// body, so macros that resolve a constant name check declaration order
    /// rather than reading an assignment that runs later in the body.
    local_written_at: crate::det::HashMap<String, usize>,
    /// Scalar values inherited from enclosing scopes for bare constant names
    /// that this class body also writes locally — used by [`Self::scalar_at`]
    /// when a declaration runs above the class's own later write.
    enclosing_scalars: crate::det::HashMap<String, Literal>,
    /// Start offset of the first non-declarative top-level statement in this
    /// class body (e.g. a non-pure constant initializer or executable macro).
    /// Synchronous load-time constants written and consumed strictly before
    /// this offset cannot observe mutations from method bodies invoked later.
    first_non_declarative_offset: Option<usize>,
}

/// The operators [`ClassConsts::int_expr`] folds.
const INTEGER_OPERATORS: &[&str] = &["+", "-", "*", "**", "-@"];

#[derive(Clone, PartialEq)]
enum HashKeyTag {
    Atom(Literal),
    Class(String),
}

fn is_rooted_constant_path(node: &Node<'_>) -> bool {
    if let Some(inner) = single_parenthesized(node) {
        return is_rooted_constant_path(&inner);
    }
    let Some(cp) = node.as_constant_path_node() else { return false };
    match cp.parent() {
        None => true,
        Some(parent) => is_rooted_constant_path(&parent),
    }
}

/// Whether a constant initializer expression is statically pure (cannot invoke
/// user methods that might mutate another constant's inner elements at load time).
fn is_pure_constant_init(node: &Node<'_>) -> bool {
    if let Some(paren) = node.as_parentheses_node() {
        let Some(body) = paren.body() else { return true };
        let Some(stmts) = body.as_statements_node() else { return is_pure_constant_init(&body) };
        return stmts.body().iter().all(|s| is_pure_constant_init(&s));
    }
    if node.as_string_node().is_some()
        || node.as_symbol_node().is_some()
        || node.as_integer_node().is_some()
        || node.as_float_node().is_some()
        || node.as_rational_node().is_some()
        || node.as_imaginary_node().is_some()
        || node.as_true_node().is_some()
        || node.as_false_node().is_some()
        || node.as_nil_node().is_some()
        || node.as_regular_expression_node().is_some()
        || node.as_constant_read_node().is_some()
    {
        return true;
    }
    if let Some(cp) = node.as_constant_path_node() {
        return cp.parent().is_none_or(|p| is_pure_constant_init(&p));
    }
    if let Some(interp) = node.as_interpolated_string_node() {
        return interp.parts().iter().all(|p| {
            p.as_string_node().is_some()
                || p.as_embedded_statements_node()
                    .and_then(|e| e.statements())
                    .is_some_and(|s| s.body().iter().all(|st| is_pure_constant_init(&st)))
        });
    }
    if let Some(interp) = node.as_interpolated_regular_expression_node() {
        return interp.parts().iter().all(|p| {
            p.as_string_node().is_some()
                || p.as_embedded_statements_node()
                    .and_then(|e| e.statements())
                    .is_some_and(|s| s.body().iter().all(|st| is_pure_constant_init(&st)))
        });
    }
    if let Some(arr) = node.as_array_node() {
        return arr.elements().iter().all(|el| {
            if let Some(splat) = el.as_splat_node() {
                splat.expression().is_none_or(|e| is_pure_constant_init(&e))
            } else {
                is_pure_constant_init(&el)
            }
        });
    }
    if let Some(hash) = node.as_hash_node() {
        return hash.elements().iter().all(|el| {
            if let Some(assoc) = el.as_assoc_node() {
                is_pure_constant_init(&assoc.key()) && is_pure_constant_init(&assoc.value())
            } else if let Some(splat) = el.as_assoc_splat_node() {
                splat.value().is_none_or(|v| is_pure_constant_init(&v))
            } else {
                false
            }
        });
    }
    if let Some(hash) = node.as_keyword_hash_node() {
        return hash.elements().iter().all(|el| {
            if let Some(assoc) = el.as_assoc_node() {
                is_pure_constant_init(&assoc.key()) && is_pure_constant_init(&assoc.value())
            } else if let Some(splat) = el.as_assoc_splat_node() {
                splat.value().is_none_or(|v| is_pure_constant_init(&v))
            } else {
                false
            }
        });
    }
    if let Some(range) = node.as_range_node() {
        return range.left().is_none_or(|l| is_pure_constant_init(&l))
            && range.right().is_none_or(|r| is_pure_constant_init(&r));
    }
    if let Some(call) = node.as_call_node() {
        let method = constant_id_str(&call.name());
        let block_ok = match call.block() {
            None => true,
            Some(block) => is_pure_symbol_block(&block),
        };
        if !block_ok {
            return false;
        }
        let args_ok = call
            .arguments()
            .is_none_or(|a| a.arguments().iter().all(|arg| {
                if let Some(splat) = arg.as_splat_node() {
                    splat.expression().is_none_or(|e| is_pure_constant_init(&e))
                } else {
                    is_pure_constant_init(&arg)
                }
            }));
        if !args_ok {
            return false;
        }
        let Some(recv) = call.receiver() else { return false };
        if !is_pure_constant_init(&recv) {
            return false;
        }
        const PURE_VALUE_METHODS: &[&str] = &[
            "freeze", "keys", "values", "flatten", "dup", "clone",
            "to_a", "to_s", "to_sym", "to_i", "to_f", "to_h",
            "index_with", "index_by", "merge", "compact", "uniq", "reverse", "sort",
            "join", "slice", "except",
            "+", "-", "*", "/", "**", "-@", "+@", "|", "&",
        ];
        if PURE_VALUE_METHODS.contains(&method.as_ref()) {
            return true;
        }
        const DURATION_METHODS: &[&str] = &[
            "second", "seconds", "minute", "minutes", "hour", "hours",
            "day", "days", "week", "weeks", "month", "months", "year", "years",
        ];
        if DURATION_METHODS.contains(&method.as_ref())
            && (recv.as_integer_node().is_some() || recv.as_float_node().is_some())
            && call.arguments().is_none()
        {
            return true;
        }
        if let Some(path) = constant_path_of(&recv) {
            let last = path.last().map(String::as_str);
            if matches!(
                (last, method.as_ref()),
                (Some("Ractor"), "make_shareable")
                    | (Some("Regexp"), "union" | "new")
                    | (Some("Set"), "new")
                    | (Some("Struct"), "new")
                    | (Some("Data"), "define")
            ) {
                return true;
            }
        }
        return false;
    }
    false
}

fn is_deferred_callable(node: &Node<'_>) -> bool {
    if let Some(inner) = single_parenthesized(node) {
        return is_deferred_callable(&inner);
    }
    if node.as_lambda_node().is_some() {
        return true;
    }
    if let Some(call) = node.as_call_node()
        && call.receiver().is_none()
        && call.arguments().is_none()
        && call.block().is_some()
        && matches!(constant_id_str(&call.name()), "lambda" | "proc")
    {
        return true;
    }
    false
}

fn is_pure_macro_arg(node: &Node<'_>) -> bool {
    if is_pure_constant_init(node) || is_deferred_callable(node) {
        return true;
    }
    if let Some(kh) = node.as_keyword_hash_node() {
        return kh.elements().iter().all(|el| {
            if let Some(assoc) = el.as_assoc_node() {
                is_pure_macro_arg(&assoc.key()) && is_pure_macro_arg(&assoc.value())
            } else {
                false
            }
        });
    }
    if let Some(h) = node.as_hash_node() {
        return h.elements().iter().all(|el| {
            if let Some(assoc) = el.as_assoc_node() {
                is_pure_macro_arg(&assoc.key()) && is_pure_macro_arg(&assoc.value())
            } else {
                false
            }
        });
    }
    if let Some(arr) = node.as_array_node() {
        return arr.elements().iter().all(|el| is_pure_macro_arg(&el));
    }
    false
}

/// Start offset of the first top-level statement in `stmts` (including
/// executable statements inside `class << self`, nested class/module bodies,
/// or non-pure constant initializers) that is not a standard declarative
/// Rails/Ruby class-body macro, and could therefore invoke a method that
/// mutates a class constant's inner elements while the class body loads.
fn first_non_declarative_offset(stmts: &[Node<'_>]) -> Option<usize> {
    const DECLARATIVE_MACROS: &[&str] = &[
        "include", "extend", "prepend",
        "attr_reader", "attr_writer", "attr_accessor",
        "cattr_reader", "cattr_writer", "cattr_accessor",
        "mattr_reader", "mattr_writer", "mattr_accessor",
        "class_attribute",
        "belongs_to", "has_many", "has_one", "has_and_belongs_to_many",
        "has_one_attached", "has_many_attached", "has_rich_text",
        "has_secure_password", "has_secure_token",
        "enum", "attribute", "normalizes", "serialize", "store", "store_accessor", "encrypts",
        "validates", "validate", "validates_presence_of", "validates_uniqueness_of",
        "validates_length_of", "validates_format_of", "validates_inclusion_of",
        "validates_exclusion_of", "validates_numericality_of", "validates_acceptance_of",
        "validates_associated", "validates_with", "with_options",
        "scope", "default_scope", "delegate", "delegate_missing_to", "alias_attribute", "alias_method",
        "before_validation", "after_validation", "before_save", "around_save", "after_save",
        "before_create", "around_create", "after_create", "before_update", "around_update", "after_update",
        "before_destroy", "around_destroy", "after_destroy", "after_commit", "after_create_commit",
        "after_update_commit", "after_destroy_commit", "after_save_commit", "after_rollback",
        "after_initialize", "after_find", "after_touch", "accepts_nested_attributes_for",
        "broadcasts", "broadcasts_to", "broadcasts_refreshes", "broadcasts_refreshes_to",
        "public", "protected", "private", "private_constant", "public_constant",
        "private_class_method", "public_class_method",
    ];
    const PURE_ARG_DECLARATIVE_MACROS: &[&str] = &[
        "delegated_type", "audited", "aasm", "devise", "friendly_id", "acts_as_tenant",
    ];
    for stmt in stmts {
        if let Some(cw) = stmt.as_constant_write_node() {
            if !is_pure_constant_init(&cw.value()) {
                return Some(stmt.location().start_offset());
            }
            continue;
        }
        if let Some(sc) = stmt.as_singleton_class_node() {
            if let Some(body) = sc.body().and_then(|b| b.as_statements_node()) {
                let inner: Vec<Node<'_>> = body.body().iter().collect();
                if first_non_declarative_offset(&inner).is_some() {
                    return Some(stmt.location().start_offset());
                }
            }
            continue;
        }
        if let Some(cls) = stmt.as_class_node() {
            if let Some(body) = cls.body().and_then(|b| b.as_statements_node()) {
                let inner: Vec<Node<'_>> = body.body().iter().collect();
                if first_non_declarative_offset(&inner).is_some() {
                    return Some(stmt.location().start_offset());
                }
            }
            continue;
        }
        if let Some(mod_node) = stmt.as_module_node() {
            if let Some(body) = mod_node.body().and_then(|b| b.as_statements_node()) {
                let inner: Vec<Node<'_>> = body.body().iter().collect();
                if first_non_declarative_offset(&inner).is_some() {
                    return Some(stmt.location().start_offset());
                }
            }
            continue;
        }
        if stmt.as_def_node().is_some() || stmt.as_alias_method_node().is_some() {
            continue;
        }
        if let Some(call) = stmt.as_call_node() {
            let name = constant_id_str(&call.name());
            if call.receiver().is_none()
                && DECLARATIVE_MACROS.contains(&name)
                && call
                    .arguments()
                    .is_none_or(|a| a.arguments().iter().all(|arg| is_pure_macro_arg(&arg)))
            {
                if name == "with_options"
                    && let Some(blk) = call.block().and_then(|b| b.as_block_node())
                    && let Some(body) = blk.body().and_then(|b| b.as_statements_node())
                {
                    let inner: Vec<Node<'_>> = body.body().iter().collect();
                    if first_non_declarative_offset(&inner).is_some() {
                        return Some(stmt.location().start_offset());
                    }
                }
                continue;
            }
            if call.receiver().is_none()
                && PURE_ARG_DECLARATIVE_MACROS.contains(&name)
                && call.block().is_none()
                && call
                    .arguments()
                    .is_none_or(|a| a.arguments().iter().all(|arg| is_pure_macro_arg(&arg)))
            {
                continue;
            }
            if call.receiver().is_some_and(|r| r.as_self_node().is_some())
                && matches!(
                    name,
                    "table_name=" | "primary_key=" | "inheritance_column=" | "ignored_columns=" | "ignored_columns" | "abstract_class=" | "strict_loading_by_default="
                )
            {
                continue;
            }
        }
        if let Some(op) = stmt.as_call_operator_write_node()
            && op.receiver().is_some_and(|r| r.as_self_node().is_some())
            && constant_id_str(&op.read_name()) == "ignored_columns"
        {
            continue;
        }
        return Some(stmt.location().start_offset());
    }
    None
}

impl ClassConsts {
    pub(super) fn collect(stmts: &[Node<'_>], file: &str) -> Self {
        let mut out = ClassConsts::default();
        out.collect_into(stmts, file);
        out
    }

    pub(super) fn collect_into(&mut self, stmts: &[Node<'_>], file: &str) {
        // A constant folds only when its one write is a plain top-level
        // `NAME = …` and nothing else in the body, at any depth (method
        // bodies included), writes it or calls a method on it that may
        // mutate it. Rails reads the constant as it stands when the macro
        // naming it runs, and this pass folds the whole body before any
        // macro is read, so a second write, a write under `if`, or an
        // `NAME << x` leaves no value it could trust. Refusing beats a
        // wrong one: the validation stays the reported gap.
        let (tainted, keys_tainted) = ConstTaint::scan_keys(stmts, Default::default());
        // For synchronous load-time `enum` / `delegated_type` folding, scan
        // only class-body statements outside `def` / `class << self` bodies:
        // a `.fetch` or `[]` inside a method cannot run before a declaration
        // executes unless an unmodeled top-level call runs before it.
        let mut load_tainted = ConstTaint::scan_top_level(stmts);
        load_tainted.extend(keys_tainted.iter().cloned());
        let first_non_decl = first_non_declarative_offset(stmts);
        self.first_non_declarative_offset = match (self.first_non_declarative_offset, first_non_decl) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let mut post_exec_load_tainted = load_tainted.clone();
        post_exec_load_tainted.extend(tainted.iter().cloned());
        self.tainted_names.extend(tainted.iter().cloned());
        for stmt in stmts {
            let stmt_load_tainted = if self
                .first_non_declarative_offset
                .is_some_and(|off| stmt.location().start_offset() >= off)
            {
                &post_exec_load_tainted
            } else {
                &load_tainted
            };
            self.collect_stmt_with_load_tainted(stmt, &tainted, &keys_tainted, stmt_load_tainted, file);
            let multi_end = stmt.location().end_offset();
            for (name, value) in super::multi_constants::pairs_to_fold(stmt).unwrap_or_default() {
                self.local_written_at.entry(name.clone()).or_insert(multi_end);
                self.collect_write(name, value, &tainted, &keys_tainted, stmt_load_tainted, file);
            }
        }
    }

    fn is_array_literal_node(node: &Node<'_>) -> bool {
        if let Some(arr) = node.as_array_node() {
            return arr.elements().iter().any(|el| el.as_splat_node().is_some());
        }
        if let Some(call) = node.as_call_node()
            && call.name().as_slice() == b"freeze"
            && call.arguments().is_none()
            && call.block().is_none()
            && let Some(recv) = call.receiver()
        {
            return Self::is_array_literal_node(&recv);
        }
        false
    }

    pub(super) fn collect_stmt(
        &mut self,
        stmt: &Node<'_>,
        tainted: &crate::det::HashSet<String>,
        keys_tainted: &crate::det::HashSet<String>,
        file: &str,
    ) {
        self.collect_stmt_with_load_tainted(stmt, tainted, keys_tainted, tainted, file);
    }

    fn collect_stmt_with_load_tainted(
        &mut self,
        stmt: &Node<'_>,
        tainted: &crate::det::HashSet<String>,
        keys_tainted: &crate::det::HashSet<String>,
        load_tainted: &crate::det::HashSet<String>,
        file: &str,
    ) {
        let defined = if let Some(m) = stmt.as_module_node() {
            Some(m.constant_path())
        } else {
            stmt.as_class_node().map(|c| c.constant_path())
        };
        if let Some(path) = defined
            && let Some(segs) = constant_path_of(&path)
        {
            if let Some(first) = segs.first() {
                self.defined_names.insert(first.clone());
            }
        }
        fn record_local_classes(node: &Node<'_>, prefix: &str, out: &mut crate::det::HashSet<String>) {
            let (path, body) = if let Some(m) = node.as_module_node() {
                (m.constant_path(), m.body())
            } else if let Some(c) = node.as_class_node() {
                (c.constant_path(), c.body())
            } else {
                return;
            };
            if is_rooted_constant_path(&path) {
                return;
            }
            let Some(segs) = constant_path_of(&path) else { return };
            let joined = segs.join("::");
            let full = if prefix.is_empty() { joined } else { format!("{prefix}::{joined}") };
            out.insert(full.clone());
            if let Some(stmts) = body.and_then(|b| b.as_statements_node()) {
                for stmt in stmts.body().iter() {
                    record_local_classes(&stmt, &full, out);
                }
            }
        }
        record_local_classes(stmt, "", &mut self.local_defined_classes);
        let Some(cw) = stmt.as_constant_write_node() else { return };
        let name = constant_id_str(&cw.name()).to_string();
        self.local_written_at.entry(name.clone()).or_insert(cw.location().end_offset());
        self.collect_write(
            name,
            cw.value(),
            tainted,
            keys_tainted,
            load_tainted,
            file,
        );
    }

    fn collect_write(
        &mut self,
        name: String,
        written: Node<'_>,
        tainted: &crate::det::HashSet<String>,
        keys_tainted: &crate::det::HashSet<String>,
        load_tainted: &crate::det::HashSet<String>,
        file: &str,
    ) {
        self.defined_names.insert(name.clone());
        self.written_const_names.insert(name.clone());
        // `Ractor.make_shareable(value)` is `value`, frozen, as `value.freeze` is.
        let value = make_shareable_value(&written).unwrap_or(written);
        if !load_tainted.contains(&name) {
            if let Some(keys) = self.load_hash_keys_of(&value) {
                self.load_hash_keys.insert(name.clone(), keys);
            }
            if let Some(vals) = self.load_hash_values_of(&value) {
                self.load_hash_values.insert(name.clone(), vals);
            }
            if let Some(flat) = self.load_hash_flat_values_of(&value) {
                self.load_hash_flat_values.insert(name.clone(), flat);
            }
            if let Some(list) = self.load_list(&value) {
                self.load_lists.insert(name.clone(), list);
            }
        }
        if tainted.contains(&name) {
            if Self::is_array_literal_node(&value) || self.list(&value).is_some() || self.hash_keys_of(&value).is_some() {
                self.changed_lists.insert(name.clone());
            }
            // Only an element left: keep the Hash's keys aside until
            // `import` / `owner_constant_keys` checks app-wide key taint.
            if !keys_tainted.contains(&name) {
                if let Some(keys) = self.hash_keys_of(&value) {
                    self.element_hash_keys.insert(name.clone(), keys);
                } else if let Some((source, keys)) = self.element_keys_list_of(&value) {
                    self.element_key_lists.insert(name.clone(), (source, keys));
                }
                if let Some(entries) = self.frozen_hash_int_entries_of(&value) {
                    self.element_hash_int_entries.insert(name, entries);
                }
            }
            return;
        }
        if let Some(truth) = self.truthiness(&value) {
            self.truth_values.insert(name.clone(), truth);
        }
        // The right-hand side reads the constants as they stand
        // before this write (Ruby evaluates it first). A tainted one
        // is in no map, so nothing derived from it folds either.
        let regex = self.regex(&value);
        let list = self.list(&value);
        let range = self.range(&value);
        let keys = self.hash_keys_of(&value);
        let hash_int_entries = self.frozen_hash_int_entries_of(&value);
        let hvals = self.hash_values_of(&value);
        let hflat = self.hash_flat_values_of(&value);
        let atom = self.atom(&value);
        let scalar = self.scalar(&value);
        let integer = self.int_expr(&value);
        let labels = if scalar.is_none() { label_list(&value) } else { None };
        // A failure to ingest a value is not this pass's to report:
        // the constant is simply not usable as a mapping, and the
        // enum that names it says so.
        let mapping = if scalar.is_none() {
            enum_label_values(&value, file, self, &|_| None).ok().flatten()
        } else {
            None
        };
        if let Some(n) = integer {
            self.integers.insert(name.clone(), n);
        }
        if let Some(re) = regex {
            if self.reads_union(&value) {
                self.from_union.insert(name.clone());
            }
            self.regexes.insert(name.clone(), re);
        }
        if let Some(list) = list {
            if self.is_frozen_list(&value) {
                self.frozen_lists.insert(name.clone());
            }
            self.lists.insert(name.clone(), list);
        } else if let Some((source, keys)) = self.element_keys_list_of(&value) {
            self.element_key_lists.insert(name.clone(), (source, keys));
        } else if Self::is_array_literal_node(&value) || self.maps_a_list(&value) {
            self.runtime_array_names.insert(name.clone());
        }
        if let Some(range) = range {
            self.ranges.insert(name.clone(), range);
        }
        if let Some(keys) = keys {
            if self.is_frozen_hash(&value) {
                self.frozen_hash_keys.insert(name.clone());
            }
            self.hash_keys.insert(name.clone(), keys);
        }
        if let Some(entries) = hash_int_entries {
            self.hash_int_entries.insert(name.clone(), entries);
        }
        if let Some(vals) = hvals {
            self.hash_values.insert(name.clone(), vals);
        }
        if let Some(flat) = hflat {
            self.hash_flat_values.insert(name.clone(), flat);
        }
        if let Some(atom) = atom {
            self.atoms.insert(name.clone(), atom);
        }
        if let Some(lit) = scalar {
            self.scalars.insert(name.clone(), lit);
        }
        if let Some(labels) = labels {
            self.labels.insert(name.clone(), labels);
        }
        if let Some(mapping) = mapping {
            self.mappings.insert(name, mapping);
        }
    }

    /// Exact Ruby literal atom preserving Symbol vs String vs Integer vs Float
    /// vs Bool vs Nil, `.freeze`d or parenthesized, an interpolated string
    /// folding to `Literal::Str`, or a folded atom constant.
    pub(super) fn atom(&self, node: &Node<'_>) -> Option<Literal> {
        if let Some(inner) = single_parenthesized(node) {
            return self.atom(&inner);
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze"
                && call.arguments().is_none()
                && call.block().is_none()
            {
                return self.atom(&call.receiver()?);
            }
            return i64::try_from(self.int_expr(node)?).ok().map(|value| Literal::Int { value });
        }
        if let Some(key) = const_key(node) {
            return self.atoms.get(&key).cloned();
        }
        if let Some(lit) = list_atom(node) {
            return Some(lit);
        }
        if node.as_interpolated_string_node().is_some() {
            return self.string_expr(node).map(|value| Literal::Str { value });
        }
        None
    }

    /// A folded integer range (`0..100`, `(1...5)`, `.freeze`d, or a range
    /// constant), where both endpoints fold as exact integers fitting in `f64`.
    pub(super) fn range(&self, node: &Node<'_>) -> Option<crate::dialect::InclusionRange> {
        if let Some(inner) = single_parenthesized(node) {
            return self.range(&inner);
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze"
                && call.arguments().is_none()
                && call.block().is_none()
            {
                return self.range(&call.receiver()?);
            }
            return None;
        }
        if let Some(key) = const_key(node) {
            return self.ranges.get(&key).cloned();
        }
        let range = node.as_range_node()?;
        let end_f64 = |n: Node<'_>| -> Option<f64> {
            let v = self.int_expr(&n)?;
            let f = v as f64;
            (f as i128 == v).then_some(f)
        };
        Some(crate::dialect::InclusionRange {
            begin: end_f64(range.left()?)?,
            end: end_f64(range.right()?)?,
            exclusive: range.is_exclude_end(),
        })
    }

    /// `LIST.map { … }`, `.freeze`d or not, of a list that folds, by a block that does not: an Array whatever the block answers.
    fn maps_a_list(&self, node: &Node<'_>) -> bool {
        let Some(call) = node.as_call_node() else { return false };
        if call.arguments().is_some() {
            return false;
        }
        match constant_id_str(&call.name()).as_ref() {
            "freeze" if call.block().is_none() => call.receiver().is_some_and(|r| self.maps_a_list(&r)),
            "map" | "collect" => call.block().is_some() && call.receiver().is_some_and(|r| self.list(&r).is_some()),
            _ => false,
        }
    }

    /// Whether `node` evaluates to an explicitly frozen array: a `.freeze`
    /// call (no arguments/block) on a foldable list, or an alias to another
    /// list constant already proven frozen (through parentheses).
    fn is_frozen_list(&self, node: &Node<'_>) -> bool {
        if let Some(inner) = single_parenthesized(node) {
            return self.is_frozen_list(&inner);
        }
        if let Some(call) = node.as_call_node() {
            return constant_id_str(&call.name()) == "freeze"
                && call.arguments().is_none()
                && call.block().is_none()
                && call.receiver().is_some_and(|r| self.list(&r).is_some());
        }
        const_key(node).is_some_and(|key| self.frozen_lists.contains(&key))
    }

    fn is_frozen_hash(&self, node: &Node<'_>) -> bool {
        if let Some(inner) = single_parenthesized(node) {
            return self.is_frozen_hash(&inner);
        }
        if let Some(call) = node.as_call_node() {
            return constant_id_str(&call.name()) == "freeze"
                && call.arguments().is_none()
                && call.block().is_none()
                && call.receiver().is_some_and(|r| self.hash_keys_of(&r).is_some());
        }
        const_key(node).is_some_and(|key| self.frozen_hash_keys.contains(&key))
    }

    /// Extract `(key, Option<i64>)` entries from a proven-frozen Hash constant
    /// initializer: either an alias to a constant already in `self.hash_int_entries`
    /// or a `<HashNode>.freeze` literal (unwrapping parentheses and redundant
    /// `.freeze` calls).
    ///
    /// Like Roundhouse's existing `Hash#keys`, `Hash#values`, and `Array#include?`
    /// folds, this assumes core `Hash#[]` and `Hash#fetch` are not globally
    /// monkey-patched (`class Hash`, `Hash.prepend`/`include`/`class_eval`) or
    /// altered via Ruby `using` refinements.
    fn frozen_hash_int_entries_of(&self, node: &Node<'_>) -> Option<Vec<(Literal, Option<i64>)>> {
        if let Some(inner) = single_parenthesized(node) {
            return self.frozen_hash_int_entries_of(&inner);
        }
        if let Some(key) = const_key(node) {
            return self.hash_int_entries.get(&key).cloned();
        }
        let call = node.as_call_node()?;
        if constant_id_str(&call.name()) != "freeze"
            || call.arguments().is_some()
            || call.block().is_some()
            || call.is_safe_navigation()
        {
            return None;
        }
        let mut recv = call.receiver()?;
        loop {
            if let Some(inner) = single_parenthesized(&recv) {
                recv = inner;
                continue;
            }
            if let Some(inner_call) = recv.as_call_node()
                && constant_id_str(&inner_call.name()) == "freeze"
                && inner_call.arguments().is_none()
                && inner_call.block().is_none()
                && !inner_call.is_safe_navigation()
            {
                recv = inner_call.receiver()?;
                continue;
            }
            break;
        }
        if let Some(key) = const_key(&recv) {
            return self.hash_int_entries.get(&key).cloned();
        }
        let hash = recv.as_hash_node()?;
        let mut entries: Vec<(Literal, Option<i64>)> = Vec::new();
        for element in hash.elements().iter() {
            let assoc = element.as_assoc_node()?;
            let key = strict_hash_int_key(&assoc.key())?;
            let val = self.int_expr(&assoc.value()).and_then(|v| i64::try_from(v).ok());
            if let Some(existing) = entries.iter_mut().find(|(k, _)| *k == key) {
                existing.1 = val;
            } else {
                entries.push((key, val));
            }
        }
        entries.iter().any(|(_, v)| v.is_some()).then_some(entries)
    }

    /// Fold `CONST[:key]` and 1-arg blockless `CONST.fetch(:key)` on a
    /// proven-frozen Hash constant with integer values.
    ///
    /// Like Roundhouse's existing `Hash#keys`, `Hash#values`, and `Array#include?`
    /// folds, this assumes core `Hash#[]` and `Hash#fetch` are not globally
    /// monkey-patched (`class Hash`, `Hash.prepend`/`include`/`class_eval`) or
    /// altered via Ruby `using` refinements.
    fn hash_int_lookup(&self, node: &Node<'_>) -> Option<i64> {
        let call = node.as_call_node()?;
        if call.block().is_some() || call.is_safe_navigation() {
            return None;
        }
        if !matches!(constant_id_str(&call.name()), "[]" | "fetch") {
            return None;
        }
        let args: Vec<Node<'_>> = call.arguments()?.arguments().iter().collect();
        let [arg] = args.as_slice() else { return None };
        if arg.as_splat_node().is_some() || arg.as_keyword_hash_node().is_some() {
            return None;
        }
        let mut recv = call.receiver()?;
        loop {
            if let Some(inner) = single_parenthesized(&recv) {
                recv = inner;
                continue;
            }
            if let Some(inner_call) = recv.as_call_node()
                && constant_id_str(&inner_call.name()) == "freeze"
                && inner_call.arguments().is_none()
                && inner_call.block().is_none()
                && !inner_call.is_safe_navigation()
            {
                recv = inner_call.receiver()?;
                continue;
            }
            break;
        }
        let const_name = const_key(&recv)?;
        let entries = self.hash_int_entries.get(&const_name)?;
        let key = strict_hash_int_key(arg)?;
        entries.iter().find_map(|(k, v)| (*k == key).then_some(*v)).flatten()
    }
    /// A list of literals the class body can fold: an array literal
    /// (`%w[…]`, `%i[…]`, `[…]`) whose every element is a literal, folded atom
    /// constant, Duration literal, or `*LIST` splat of a folded list; list
    /// concatenation (`LIST_A + LIST_B`); `HASH.keys`; `.freeze`d or not; or
    /// another folded list constant.
    pub(super) fn list(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        if let Some(list) = self.enum_key_lists.get(&(node.location().start_offset(), node.location().end_offset())) {
            return Some(list.clone());
        }
        if let Some(inner) = single_parenthesized(node) {
            return self.list(&inner);
        }
        if let Some(call) = node.as_call_node() {
            let method = constant_id_str(&call.name());
            if method == "freeze" && call.arguments().is_none() && call.block().is_none() {
                return self.list(&call.receiver()?);
            }
            // `NAME.keys` of a folded Hash constant.
            if method == "keys" && call.arguments().is_none() && call.block().is_none() {
                return self.hash_keys_of(&call.receiver()?);
            }
            // `NAME.values` of a folded Hash constant.
            if method == "values" && call.arguments().is_none() && call.block().is_none() {
                return self.hash_values_of(&call.receiver()?);
            }
            // `NAME.values.flatten` of a folded Hash constant whose values are lists/atoms.
            if method == "flatten" && call.arguments().is_none() && call.block().is_none() {
                let recv = call.receiver()?;
                if let Some(inner) = recv.as_call_node()
                    && constant_id_str(&inner.name()) == "values"
                    && inner.arguments().is_none()
                    && inner.block().is_none()
                {
                    return self.hash_flat_values_of(&inner.receiver()?);
                }
            }
            if matches!(method.as_ref(), "map" | "collect") && call.arguments().is_none() {
                return mapped_literals(&call, self.list(&call.receiver()?)?);
            }
            // `LIST_A + LIST_B` and `LIST_A.concat(LIST_B)` array concatenation.
            if matches!(method.as_ref(), "+" | "concat") && call.block().is_none() {
                let args: Vec<Node<'_>> = call.arguments()?.arguments().iter().collect();
                if args.is_empty() {
                    return None;
                }
                let mut left = self.list(&call.receiver()?)?;
                for rhs in &args {
                    join_list(&mut left, self.list(rhs)?)?;
                }
                return Some(left);
            }
            return None;
        }
        if let Some(key) = const_key(node) {
            return self.lists.get(&key).cloned();
        }
        let mut out = Vec::new();
        for el in node.as_array_node()?.elements().iter() {
            if let Some(splat) = el.as_splat_node() {
                join_list(&mut out, self.list(&splat.expression()?)?)?;
            } else {
                out.push(self.atom(&el)?);
            }
        }
        Some(out)
    }

    /// The keys of a Hash the class body can fold: a Hash literal whose
    /// every key is a literal [`list_atom`] (no `**splat`), `.freeze`d or
    /// not, or another folded Hash constant. Each key keeps its kind, in
    /// the order `Hash#keys` gives (a repeated key keeps its first
    /// place).
    /// Record an enum the class body declares, for `<plural>.keys` below.
    pub(super) fn note_enum(&mut self, column: &str, mapping: &[(String, Literal)]) {
        let reader = crate::naming::pluralize_snake(column);
        self.enum_labels.insert(reader.clone(), mapping.iter().map(|(label, _)| label.clone()).collect());
        self.enum_mappings.insert(reader, mapping.to_vec());
    }

    /// `statuses`, the mapping of an enum this body declared above.
    fn own_enum_mapping(&self, node: &Node<'_>) -> Option<Vec<(String, EnumStored)>> {
        let call = node.as_call_node()?;
        let at = (node.location().start_offset(), node.location().end_offset());
        let own = call.receiver().is_none_or(|r| r.as_self_node().is_some()) && !self.redefined_reads.contains(&at);
        if !own || call.arguments().is_some() || call.block().is_some() {
            return None;
        }
        let mapping = self.enum_mappings.get(constant_id_str(&call.name()))?;
        Some(mapping.iter().map(|(label, value)| (label.clone(), EnumStored::Lit(value.clone()))).collect())
    }

    pub(super) fn hash_keys_of(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        if let Some(inner) = single_parenthesized(node) {
            return self.hash_keys_of(&inner);
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() && call.block().is_none() {
                return self.hash_keys_of(&call.receiver()?);
            }
            // `statuses` (or `self.statuses`, `Product.statuses`): an enum
            // this body declared above, whose mapping's keys are its labels
            // as Strings.
            if call.arguments().is_none()
                && call.block().is_none()
                && (self.own_enum_reads.contains(&(node.location().start_offset(), node.location().end_offset()))
                    || call.receiver().is_none_or(|r| r.as_self_node().is_some())
                        && !self.redefined_reads.contains(&(node.location().start_offset(), node.location().end_offset())))
            {
                let labels = self.enum_labels.get(constant_id_str(&call.name()))?;
                return Some(labels.iter().map(|l| Literal::Str { value: l.clone() }).collect());
            }
            return None;
        }
        if let Some(key) = const_key(node) {
            return self.hash_keys.get(&key).cloned();
        }
        let mut keys: Vec<Literal> = Vec::new();
        for element in node.as_hash_node()?.elements().iter() {
            let key = list_atom(&element.as_assoc_node()?.key())?;
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        Some(keys)
    }

    /// Resolve a Hash key to its Ruby-equality identity tag: either a resolved
    /// scalar atom (folding local constant aliases like `A = :same; B = :same`
    /// to the same `Atom`), or a canonical qualified `Class`/`Module` name
    /// proven by a `class`/`module` declaration without any constant assignment.
    /// Keys whose equality cannot be proven return `None` so folding refuses
    /// rather than risking retaining overwritten entries.
    fn hash_key_tag(&self, node: &Node<'_>) -> Option<HashKeyTag> {
        if let Some(lit) = self.atom(node) {
            return Some(HashKeyTag::Atom(lit));
        }
        let path = constant_path_of(node)?;
        let rooted = is_rooted_constant_path(node);
        let joined = path.join("::");
        if rooted {
            if self.app_class_names.contains(&joined) {
                return Some(HashKeyTag::Class(joined));
            }
            return None;
        }
        if path.len() == 1 {
            let name = &path[0];
            if self.local_defined_classes.contains(name)
                && !self.written_const_names.contains(name)
                && !self.tainted_names.contains(name)
            {
                let canonical = match self.lexical_owners.first() {
                    Some(owner) => format!("{owner}::{name}"),
                    None => name.clone(),
                };
                return Some(HashKeyTag::Class(canonical));
            }
        }
        let first = &path[0];
        if !self.written_const_names.contains(first) {
            for (idx, owner) in self.lexical_owners.iter().enumerate() {
                let candidate = format!("{owner}::{joined}");
                if idx == 0 {
                    // For the current class body itself, require the nested
                    // class/module to have been declared before this statement;
                    // a later `class RootErr` in the same body must not capture
                    // an earlier `RootErr` reference.
                    if self.local_defined_classes.contains(&joined)
                        && self.app_class_names.contains(&candidate)
                    {
                        return Some(HashKeyTag::Class(candidate));
                    }
                    continue;
                }
                if self.app_class_names.contains(&candidate) {
                    return Some(HashKeyTag::Class(candidate));
                }
            }
        }
        let nested_class_shadows = self
            .app_class_names
            .iter()
            .any(|c| c.split("::").skip(1).any(|seg| seg == first));
        if self.app_class_names.contains(&joined)
            && !self.defined_names.contains(first)
            && !self.app_nested_names.contains(first)
            && !nested_class_shadows
        {
            return Some(HashKeyTag::Class(joined));
        }
        None
    }

    fn hash_values_in(
        &self,
        node: &Node<'_>,
        table: &crate::det::HashMap<String, Vec<Literal>>,
    ) -> Option<Vec<Literal>> {
        if let Some(inner) = single_parenthesized(node) {
            return self.hash_values_in(&inner, table);
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() && call.block().is_none() {
                return self.hash_values_in(&call.receiver()?, table);
            }
            return None;
        }
        if let Some(key) = const_key(node) {
            return table.get(&key).cloned();
        }
        let mut seen_keys: Vec<HashKeyTag> = Vec::new();
        let mut values: Vec<Literal> = Vec::new();
        for element in node.as_hash_node()?.elements().iter() {
            let assoc = element.as_assoc_node()?;
            let key_tag = self.hash_key_tag(&assoc.key())?;
            let val = self.atom(&assoc.value())?;
            if let Some(idx) = seen_keys.iter().position(|k| *k == key_tag) {
                values[idx] = val;
            } else {
                seen_keys.push(key_tag);
                values.push(val);
            }
        }
        Some(values)
    }

    fn hash_flat_values_in(
        &self,
        node: &Node<'_>,
        table: &crate::det::HashMap<String, Vec<Literal>>,
        load_time: bool,
    ) -> Option<Vec<Literal>> {
        if let Some(inner) = single_parenthesized(node) {
            return self.hash_flat_values_in(&inner, table, load_time);
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() && call.block().is_none() {
                return self.hash_flat_values_in(&call.receiver()?, table, load_time);
            }
            return None;
        }
        if let Some(key) = const_key(node) {
            return table.get(&key).cloned();
        }
        let mut seen_keys: Vec<HashKeyTag> = Vec::new();
        let mut groups: Vec<Vec<Literal>> = Vec::new();
        for element in node.as_hash_node()?.elements().iter() {
            let assoc = element.as_assoc_node()?;
            let key_tag = self.hash_key_tag(&assoc.key())?;
            let val_node = assoc.value();
            let group = if load_time {
                self.load_list(&val_node)
            } else {
                self.list(&val_node)
            }
            .or_else(|| self.atom(&val_node).map(|lit| vec![lit]))?;
            if let Some(idx) = seen_keys.iter().position(|k| *k == key_tag) {
                groups[idx] = group;
            } else {
                seen_keys.push(key_tag);
                groups.push(group);
            }
        }
        let mut flat = Vec::new();
        for group in groups {
            join_list(&mut flat, group)?;
        }
        Some(flat)
    }

    fn hash_values_of(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        self.hash_values_in(node, &self.hash_values)
    }

    fn hash_flat_values_of(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        self.hash_flat_values_in(node, &self.hash_flat_values, false)
    }

    fn load_hash_keys_of(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        if let Some(inner) = single_parenthesized(node) {
            return self.load_hash_keys_of(&inner);
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() && call.block().is_none() {
                return self.load_hash_keys_of(&call.receiver()?);
            }
            return self.hash_keys_of(node);
        }
        if let Some(key) = const_key(node) {
            return self.load_hash_keys.get(&key).cloned();
        }
        self.hash_keys_of(node)
    }

    fn load_hash_values_of(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        self.hash_values_in(node, &self.load_hash_values)
    }

    fn load_hash_flat_values_of(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        self.hash_flat_values_in(node, &self.load_hash_flat_values, true)
    }

    fn load_list(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        if let Some(inner) = single_parenthesized(node) {
            return self.load_list(&inner);
        }
        if let Some(call) = node.as_call_node() {
            let method = constant_id_str(&call.name());
            if method == "freeze" && call.arguments().is_none() && call.block().is_none() {
                return self.load_list(&call.receiver()?);
            }
            if method == "keys" && call.arguments().is_none() && call.block().is_none() {
                return self.load_hash_keys_of(&call.receiver()?);
            }
            if method == "values" && call.arguments().is_none() && call.block().is_none() {
                return self.load_hash_values_of(&call.receiver()?);
            }
            if method == "flatten" && call.arguments().is_none() && call.block().is_none() {
                let recv = call.receiver()?;
                if let Some(inner) = recv.as_call_node()
                    && constant_id_str(&inner.name()) == "values"
                    && inner.arguments().is_none()
                    && inner.block().is_none()
                {
                    return self.load_hash_flat_values_of(&inner.receiver()?);
                }
            }
            if matches!(method.as_ref(), "map" | "collect") && call.arguments().is_none() {
                return mapped_literals(&call, self.load_list(&call.receiver()?)?);
            }
            if matches!(method.as_ref(), "+" | "concat") && call.block().is_none() {
                let args: Vec<Node<'_>> = call.arguments()?.arguments().iter().collect();
                if args.is_empty() {
                    return None;
                }
                let mut left = self.load_list(&call.receiver()?)?;
                for rhs in &args {
                    join_list(&mut left, self.load_list(rhs)?)?;
                }
                return Some(left);
            }
            return None;
        }
        if let Some(key) = const_key(node) {
            return self.load_lists.get(&key).cloned();
        }
        let mut out = Vec::new();
        for el in node.as_array_node()?.elements().iter() {
            if let Some(splat) = el.as_splat_node() {
                join_list(&mut out, self.load_list(&splat.expression()?)?)?;
            } else {
                out.push(self.atom(&el)?);
            }
        }
        Some(out)
    }

    fn element_keys_list_of(&self, node: &Node<'_>) -> Option<(String, Vec<Literal>)> {
        if let Some(inner) = single_parenthesized(node) {
            return self.element_keys_list_of(&inner);
        }
        let call = node.as_call_node()?;
        let method = constant_id_str(&call.name());
        if method == "freeze" && call.arguments().is_none() && call.block().is_none() {
            return self.element_keys_list_of(&call.receiver()?);
        }
        if method == "keys" && call.arguments().is_none() && call.block().is_none() {
            let key = const_key(&call.receiver()?)?;
            let keys = self.element_hash_keys.get(&key)?;
            return Some((key, keys.clone()));
        }
        None
    }

    pub(super) fn enum_load_labels(&self, node: &Node<'_>) -> Option<Vec<String>> {
        let consumer_offset = node.location().start_offset();
        let can_use_load = match self.first_non_declarative_offset {
            None => true,
            Some(off) => !self.deferred && consumer_offset < off,
        };
        let list = if can_use_load {
            self.load_list(node)?
        } else {
            self.list(node)?
        };
        list.into_iter()
            .map(|lit| match lit {
                Literal::Str { value } => Some(value),
                Literal::Sym { value } => Some(value.as_str().to_string()),
                _ => None,
            })
            .collect()
    }

    /// Record whether the class sits directly at the top level, the
    /// names the app defines below the top level anywhere, and the
    /// top-level namespaces the app defines or reopens.
    pub(super) fn set_lexical_scope(
        &mut self,
        top_level: bool,
        app_nested_names: std::rc::Rc<crate::det::HashSet<String>>,
        app_top_level_names: std::rc::Rc<crate::det::HashSet<String>>,
    ) {
        self.top_level = top_level;
        self.app_nested_names = app_nested_names;
        self.app_top_level_names = app_top_level_names;
    }

    pub(super) fn set_distinct_class_scope(
        &mut self,
        lexical_owners: Vec<String>,
        app_class_names: std::rc::Rc<crate::det::HashSet<String>>,
    ) {
        self.lexical_owners = lexical_owners;
        self.app_class_names = app_class_names;
    }

    /// Whether the app itself defines or reopens the top-level constant
    /// `first` (`URI = …`, `module URI`, `URI::MailTo::X = …`), so a
    /// standard-library constant under it, rooted or not, may not hold
    /// its standard value.
    pub(super) fn app_defines_top_level(&self, first: &str) -> bool {
        self.app_top_level_names.contains(first)
    }

    /// Whether an unrooted constant path starting with `first` (the
    /// `URI` of `URI::MailTo::EMAIL_REGEXP`) can only mean the top-level
    /// constant. Ruby searches the lexical scope, then the class's
    /// ancestors, then `Object`. So: the class is not nested in a module
    /// or class, its own body defines nothing by that name, and no app
    /// class or module defines it either (which covers every app
    /// superclass and included module, however deep).
    /// The app defines a `name` that code in this body, a concern's `included do` included, could mean by it.
    pub(super) fn app_defines(&self, name: &str) -> bool {
        self.defined_names.contains(name) || self.app_nested_names.contains(name)
    }

    pub(super) fn resolves_at_top_level(&self, first: &str) -> bool {
        self.top_level && !self.defined_names.contains(first) && !self.app_nested_names.contains(first)
    }

    /// A regex literal the class body can fold: a bare `/pattern/flags`
    /// literal (`.freeze`d or not), a reference to another folded regex
    /// constant (`OTHER_RE = NAME_RE`), or an interpolation of exactly
    /// one other folded regex constant whose flags agree with the
    /// outer literal's. Ruby embeds a nested `Regexp` in an
    /// interpolated one as `(?flags-off:…)`; that group is only
    /// equivalent to a plain substitution when the inner and outer
    /// flags are identical, so a mismatch (or any other interpolated
    /// shape) resolves to `None` rather than a wrong pattern.
    pub(super) fn regex(&self, node: &Node<'_>) -> Option<(String, String)> {
        if let Some(inner) = single_parenthesized(node) {
            return self.regex(&inner);
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() {
                return self.regex(&call.receiver()?);
            }
            return self.regexp_union(&call).map(|pattern| (pattern, String::new()));
        }
        if let Some(key) = const_key(node) {
            return self.regexes.get(&key).cloned();
        }
        if node.as_regular_expression_node().is_some() {
            return super::util::regexp_literal_flags(node);
        }
        self.interpolated_regex(node)
    }

    /// `Regexp.union("a", "b")`, `Regexp.union(LIST)` or `Regexp.union(%w[…])`
    /// of Strings: the alternation of each String escaped, as Ruby builds
    /// it. No String at all (`Regexp.union`, `Regexp.union([])`) is Ruby's
    /// `/(?!)/`, which matches nothing; it is spelled `[^\s\S]` here, which
    /// also matches nothing and which every target's engine compiles (go's
    /// RE2 and Rust's regex crate reject a lookahead). A Regexp or Symbol argument, or one
    /// this table cannot fold, leaves the call unresolved.
    fn regexp_union(&self, call: &ruby_prism::CallNode<'_>) -> Option<String> {
        if constant_id_str(&call.name()) != "union" || call.block().is_some() || self.regexp_shadowed {
            return None;
        }
        let receiver = call.receiver()?;
        if !matches!(enum_constants::EnumConstants::path(&receiver).as_deref(), Some("Regexp" | "::Regexp")) {
            return None;
        }
        let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        let strings: Vec<String> = match args.as_slice() {
            [only] if only.as_string_node().is_none() && only.as_interpolated_string_node().is_none() => self
                .list(only)?
                .into_iter()
                .map(|lit| match lit {
                    Literal::Str { value } => Some(value),
                    _ => None,
                })
                .collect::<Option<_>>()?,
            _ => args.iter().map(|arg| self.text(arg)).collect::<Option<_>>()?,
        };
        if strings.is_empty() {
            return Some(r"[^\s\S]".to_string());
        }
        Some(strings.iter().map(|s| regexp_escape(s)).collect::<Vec<_>>().join("|"))
    }

    /// Whether a constant's value calls `Regexp.union` or reads a constant
    /// whose regex did.
    fn reads_union(&self, value: &Node<'_>) -> bool {
        struct Union<'a>(&'a ClassConsts, bool);
        impl<'pr> ruby_prism::Visit<'pr> for Union<'_> {
            fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
                self.1 |= constant_id_str(&node.name()) == "union";
                ruby_prism::visit_call_node(self, node);
            }
            fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
                self.1 |= self.0.from_union.contains::<str>(constant_id_str(&node.name()).as_ref());
            }
        }
        let mut union = Union(self, false);
        ruby_prism::Visit::visit(&mut union, value);
        union.1
    }

    /// Another body of the same owner (a reopened class or module): its
    /// folded constants join this table's. A name both bodies write is
    /// refused by [`enum_constants::EnumConstants::owner_constant`]'s
    /// write count, whichever value this keeps.
    pub(super) fn merge(&mut self, other: ClassConsts) {
        self.truth_values.extend(other.truth_values);
        self.scalars.extend(other.scalars);
        self.atoms.extend(other.atoms);
        self.mappings.extend(other.mappings);
        self.labels.extend(other.labels);
        self.regexes.extend(other.regexes);
        self.lists.extend(other.lists);
        self.frozen_lists.extend(other.frozen_lists);
        self.frozen_hash_keys.extend(other.frozen_hash_keys);
        self.ranges.extend(other.ranges);
        self.hash_keys.extend(other.hash_keys);
        self.hash_int_entries.extend(other.hash_int_entries);
        self.element_hash_keys.extend(other.element_hash_keys);
        self.element_hash_int_entries.extend(other.element_hash_int_entries);
        self.integers.extend(other.integers);
        self.from_union.extend(other.from_union);
        self.changed_lists.extend(other.changed_lists);
        self.runtime_array_names.extend(other.runtime_array_names);
    }

    /// Copy into this table the folded values of the constants the body
    /// reads through another owner (`Rule::TEXT_SIZE_LIMIT`, or a bare
    /// name Ruby finds in an enclosing module), keyed as the body spells
    /// them, so every lookup above finds them like its own.
    /// [`enum_constants::EnumConstants::owner_constant`] decides what
    /// may fold. A name the body itself writes resolves to the body's own
    /// owner, which this skips: its own table already answers.
    pub(super) fn import(&mut self, stmts: &[Node<'_>], constants: &enum_constants::EnumConstants, owners: &[String]) {
        self.import_foreign(stmts, constants, owners);
        self.import_owner_runtime_arrays(constants, owners);
        self.promote_element_hash_keys(constants, owners);
        self.import_enum_key_lists(stmts, constants, owners);
    }

    pub(super) fn import_owner_runtime_arrays(
        &mut self,
        constants: &enum_constants::EnumConstants,
        owners: &[String],
    ) {
        if let Some(own) = owners.first() {
            for member in constants.owner_runtime_arrays(own) {
                if !self.lists.contains_key(&member) {
                    self.runtime_array_names.insert(member);
                }
            }
        }
    }

    /// Expose locally collected `element_hash_keys` once app-wide key taint
    /// (plus reflection and write counts) confirms no other source changes the
    /// Hash's keys.
    pub(super) fn promote_element_hash_keys(
        &mut self,
        constants: &enum_constants::EnumConstants,
        owners: &[String],
    ) {
        let own = owners.first().map(String::as_str);
        for (name, keys) in &self.element_hash_keys {
            if self.hash_keys.contains_key(name) {
                continue;
            }
            if let Some((owner, _, _)) = constants.owner_constant_keys(name, owners)
                && Some(owner.as_str()) == own
            {
                self.hash_keys.insert(name.clone(), keys.clone());
            }
        }
        for (name, (source, keys)) in &self.element_key_lists {
            if self.lists.contains_key(name) {
                continue;
            }
            if self.hash_keys.contains_key(source) {
                self.lists.insert(name.clone(), keys.clone());
            }
        }
        for (name, entries) in &self.element_hash_int_entries {
            if self.hash_int_entries.contains_key(name) {
                continue;
            }
            if let Some((owner, _, _)) = constants.owner_immutable_constant(name, owners)
                && Some(owner.as_str()) == own
            {
                self.hash_int_entries.insert(name.clone(), entries.clone());
            }
        }
    }

    pub(super) fn import_foreign(&mut self, stmts: &[Node<'_>], constants: &enum_constants::EnumConstants, owners: &[String]) {
        struct Reads(Vec<String>);
        impl<'pr> ruby_prism::Visit<'pr> for Reads {
            fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
                self.0.push(constant_id_str(&node.name()).to_string());
            }
            fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
                // The whole path is the read; its parent is only a scope.
                if let Some(path) = enum_constants::EnumConstants::path(&node.as_node()) {
                    self.0.push(path);
                }
            }
        }
        if constants.defines_name("Regexp") {
            self.regexp_shadowed = true;
            for key in std::mem::take(&mut self.from_union) {
                self.regexes.remove(&key);
            }
        }
        let mut reads = Reads(Vec::new());
        let mut local_top_writes: crate::det::HashSet<String> = Default::default();
        for stmt in stmts {
            if let Some(cw) = stmt.as_constant_write_node() {
                local_top_writes.insert(constant_id_str(&cw.name()).to_string());
            }
            for (name, _) in super::multi_constants::pairs_to_fold(stmt).unwrap_or_default() {
                local_top_writes.insert(name);
            }
            ruby_prism::Visit::visit(&mut reads, stmt);
        }
        let own = owners.first().map(String::as_str);
        for key in reads.0 {
            if !key.contains("::") && (local_top_writes.contains(&key) || self.local_written_at.contains_key(&key)) && !self.element_hash_keys.contains_key(&key) {
                if owners.len() > 1 {
                    if let Some((_, member, table)) = constants.owner_constant(&key, &owners[1..])
                        && let Some(value) = table.scalars.get(&member)
                    {
                        self.enclosing_scalars.insert(key.clone(), value.clone());
                    }
                }
                continue;
            }
            if self.scalars.contains_key(&key)
                || self.atoms.contains_key(&key)
                || self.lists.contains_key(&key)
                || self.ranges.contains_key(&key)
                || self.hash_keys.contains_key(&key)
                || self.hash_int_entries.contains_key(&key)
                || self.regexes.contains_key(&key)
                || self.integers.contains_key(&key)
            {
                continue;
            }
            if let Some((owner, member, table)) = constants.owner_constant(&key, owners) {
                if Some(owner.as_str()) == own {
                    continue;
                }
                if let Some(value) = table.scalars.get(&member) {
                    self.scalars.insert(key.clone(), value.clone());
                }
                if let Some(value) = table.atoms.get(&member) {
                    self.atoms.insert(key.clone(), value.clone());
                }
                if let Some(value) = table.truth_values.get(&member) {
                    self.truth_values.insert(key.clone(), *value);
                }
                if let Some(value) = table.lists.get(&member) {
                    self.lists.insert(key.clone(), value.clone());
                }
                if let Some(value) = table.ranges.get(&member) {
                    self.ranges.insert(key.clone(), value.clone());
                }
                if let Some(value) = table.hash_keys.get(&member) {
                    self.hash_keys.insert(key.clone(), value.clone());
                }
                if let Some(value) = table.hash_int_entries.get(&member) {
                    self.hash_int_entries.insert(key.clone(), value.clone());
                }
                if let Some(value) = table.integers.get(&member) {
                    self.integers.insert(key.clone(), *value);
                }
                if let Some(value) = table.regexes.get(&member)
                    && !(self.regexp_shadowed && table.from_union.contains(&member))
                {
                    self.regexes.insert(key.clone(), value.clone());
                }
            } else {
                // A constant only an element read lets out: its keys, once
                // app-wide key taint (and reflection / write counts) agrees.
                if let Some((owner, member, table)) = constants.owner_constant_keys(&key, owners)
                    && (Some(owner.as_str()) != own || self.element_hash_keys.contains_key(&member))
                    && let Some(value) = table
                        .hash_keys
                        .get(&member)
                        .or_else(|| table.element_hash_keys.get(&member))
                {
                    self.hash_keys.insert(key.clone(), value.clone());
                }
                if let Some((owner, member, table)) = constants.owner_regex_constant(&key, owners)
                    && Some(owner.as_str()) != own
                    && let Some(value) = table.regexes.get(&member)
                    && !(self.regexp_shadowed && table.from_union.contains(&member))
                {
                    self.regexes.insert(key.clone(), value.clone());
                }
                if constants.owner_live_list(&key, owners).is_some_and(|owner| Some(owner.as_str()) != own) {
                    self.live_foreign_lists.insert(key.clone());
                }
                if let Some((owner, member, table)) = constants.owner_immutable_constant(&key, owners)
                    && Some(owner.as_str()) != own
                {
                    if let Some(value) = table.integers.get(&member) {
                        self.integers.insert(key.clone(), *value);
                    }
                    if let Some(value) = table.scalars.get(&member)
                        && matches!(
                            value,
                            Literal::Int { .. } | Literal::Float { .. } | Literal::Bool { .. } | Literal::Sym { .. }
                        )
                    {
                        self.scalars.insert(key.clone(), value.clone());
                    }
                    if table.frozen_lists.contains(&member)
                        && let Some(value) = table.lists.get(&member)
                        && value.iter().all(|lit| !matches!(lit, Literal::Str { .. }))
                    {
                        self.lists.insert(key.clone(), value.clone());
                        self.frozen_lists.insert(key.clone());
                    }
                    if table.frozen_hash_keys.contains(&member)
                        && let Some(value) = table.hash_keys.get(&member)
                    {
                        self.hash_keys.insert(key.clone(), value.clone());
                        self.frozen_hash_keys.insert(key.clone());
                    }
                    if let Some(value) = table
                        .hash_int_entries
                        .get(&member)
                        .or_else(|| table.element_hash_int_entries.get(&member))
                    {
                        self.hash_int_entries.insert(key.clone(), value.clone());
                    }
                    if let Some(value) = table.ranges.get(&member) {
                        self.ranges.insert(key.clone(), value.clone());
                    }
                }
            }
        }
    }

    fn import_enum_key_lists(&mut self, stmts: &[Node<'_>], constants: &enum_constants::EnumConstants, owners: &[String]) {
        struct Lists<'a> {
            constants: &'a enum_constants::EnumConstants,
            owners: &'a [String],
            lists: &'a mut crate::det::HashMap<(usize, usize), Vec<Literal>>,
            own: &'a mut crate::det::HashSet<(usize, usize)>,
            redefined: &'a mut crate::det::HashSet<(usize, usize)>,
        }
        impl<'pr> ruby_prism::Visit<'pr> for Lists<'_> {
            fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
                if let Some(list) = self.constants.enum_key_list(&node.as_node(), self.owners) {
                    self.lists.insert((node.location().start_offset(), node.location().end_offset()), list);
                }
                if self.constants.reads_own_enum(node, self.owners) {
                    self.own.insert((node.location().start_offset(), node.location().end_offset()));
                }
                if self.constants.redefines_own_read(node, self.owners) {
                    self.redefined.insert((node.location().start_offset(), node.location().end_offset()));
                }
                ruby_prism::visit_call_node(self, node);
            }
        }
        let mut lists = Lists { constants, owners, lists: &mut self.enum_key_lists, own: &mut self.own_enum_reads, redefined: &mut self.redefined_reads };
        for stmt in stmts {
            ruby_prism::Visit::visit(&mut lists, stmt);
        }
        let tainted = ConstTaint::scan_with_proven_reads(stmts, self.enum_key_lists.keys().copied().collect());
        for stmt in stmts {
            let Some(write) = stmt.as_constant_write_node() else { continue };
            let name = constant_id_str(&write.name()).to_string();
            if !tainted.contains(&name)
                && let Some(list) = self.derived_enum_list(&write.value())
                && constants.snapshot_constant_is_stable(&name, owners)
            {
                self.lists.insert(name.clone(), list);
                self.enum_key_constants.insert(name);
            }
        }
    }

    fn derived_enum_list(&self, node: &Node<'_>) -> Option<Vec<Literal>> {
        if let Some(inner) = single_parenthesized(node) {
            return self.derived_enum_list(&inner);
        }
        if let Some(call) = node.as_call_node()
            && matches!(constant_id_str(&call.name()).as_ref(), "freeze" | "dup")
            && call.arguments().is_none() && call.block().is_none()
        {
            return self.derived_enum_list(&call.receiver()?);
        }
        if let Some(key) = const_key(node)
            && self.enum_key_constants.contains(&key)
        {
            return self.lists.get(&key).cloned();
        }
        self.enum_key_lists.get(&(node.location().start_offset(), node.location().end_offset())).cloned()
    }

    /// `/pattern#{CONST}pattern/flags` — folds when the embedded part
    /// is itself a single expression this table can resolve to a regex
    /// whose flags match the outer literal's, wrapping its source in a
    /// non-capturing group (`(?:…)`), which is then exactly equivalent
    /// on every target this build emits to. Any other embedded shape
    /// (a different flag set, a non-regex constant, a method call)
    /// leaves the whole constant unresolved.
    fn interpolated_regex(&self, node: &Node<'_>) -> Option<(String, String)> {
        let ir = node.as_interpolated_regular_expression_node()?;
        // Not refused for `/o`: every part below folds to a constant, which evaluating once or each time reads the same
        if ir.is_euc_jp()
            || ir.is_windows_31j()
            || ir.is_utf_8()
            || ir.is_ascii_8bit()
        {
            return None;
        }
        let mut flags = String::new();
        if ir.is_ignore_case() {
            flags.push('i');
        }
        if ir.is_multi_line() {
            flags.push('m');
        }
        if ir.is_extended() {
            flags.push('x');
        }
        let mut pattern = String::new();
        for part in ir.parts().iter() {
            if let Some(sn) = part.as_string_node() {
                pattern.push_str(&String::from_utf8_lossy(sn.unescaped()));
                continue;
            }
            let es = part.as_embedded_statements_node()?;
            let stmts = es.statements()?;
            let body: Vec<Node<'_>> = stmts.body().iter().collect();
            let [only] = body.as_slice() else { return None };
            // A folded String (or Integer) constant is spliced in as raw
            // pattern source, as Ruby does (`/\A#{FRAGMENT}\z/.source ==
            // "\\A" + FRAGMENT + "\\z"`), under the outer literal's flags.
            if let Some(text) = self.text(only) {
                pattern.push_str(&text);
                continue;
            }
            let (inner_pattern, inner_flags) = self.regex(only)?;
            if inner_flags != flags {
                return None;
            }
            pattern.push_str("(?:");
            pattern.push_str(&inner_pattern);
            pattern.push(')');
        }
        Some((pattern, flags))
    }

    /// The text an interpolated String or Integer piece contributes: a
    /// folded String scalar as it is, an Integer as its digits (Ruby's
    /// `to_s`), or `<folded_list>.join(sep)` on strings/symbols/integers.
    /// A Symbol constant folds as a String scalar too, and interpolates as
    /// its name, as in Ruby.
    pub(super) fn text(&self, node: &Node<'_>) -> Option<String> {
        if node.as_regular_expression_node().is_some() || node.as_interpolated_regular_expression_node().is_some() {
            return None;
        }
        if let Some(call) = node.as_call_node()
            && constant_id_str(&call.name()) == "join"
            && call.block().is_none()
            && let Some(recv) = call.receiver()
            && let Some(list) = self.list(&recv)
        {
            let args: Vec<Node<'_>> = call
                .arguments()
                .map(|a| a.arguments().iter().collect())
                .unwrap_or_default();
            let sep = match args.as_slice() {
                [] => String::new(),
                [only] => self.string_expr(only)?,
                _ => return None,
            };
            let parts: Option<Vec<String>> = list
                .iter()
                .map(|lit| match lit {
                    Literal::Str { value } => Some(value.clone()),
                    Literal::Sym { value } => Some(value.as_str().to_string()),
                    Literal::Int { value } => Some(value.to_string()),
                    _ => None,
                })
                .collect();
            return Some(parts?.join(&sep));
        }
        match self.scalar(node)? {
            Literal::Str { value } => Some(value),
            Literal::Int { value } => Some(value.to_string()),
            _ => None,
        }
    }

    /// A folded String value — never a Symbol (Rails treats Symbol `message:`
    /// as an I18n key) or Integer. Accepts string literals, `.freeze`,
    /// parenthesized strings, interpolated strings whose parts fold via
    /// [`Self::text`], and constants whose folded atom is `Literal::Str`.
    pub(super) fn string_expr(&self, node: &Node<'_>) -> Option<String> {
        if let Some(inner) = single_parenthesized(node) {
            return self.string_expr(&inner);
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze"
                && call.arguments().is_none()
                && call.block().is_none()
            {
                return self.string_expr(&call.receiver()?);
            }
            return None;
        }
        if let Some(s) = string_value(node) {
            return Some(s);
        }
        if let Some(interp) = node.as_interpolated_string_node() {
            let mut value = String::new();
            for part in interp.parts().iter() {
                if let Some(sn) = part.as_string_node() {
                    value.push_str(&String::from_utf8_lossy(sn.unescaped()));
                    continue;
                }
                let es = part.as_embedded_statements_node()?;
                let stmts = es.statements()?;
                let body: Vec<Node<'_>> = stmts.body().iter().collect();
                let [only] = body.as_slice() else { return None };
                value.push_str(&self.text(only)?);
            }
            return Some(value);
        }
        if let Some(key) = const_key(node) {
            return match self.atoms.get(&key) {
                Some(Literal::Str { value }) => Some(value.clone()),
                _ => None,
            };
        }
        None
    }

    /// Only nil and false are falsey in Ruby; unknown expressions stay unknown.
    pub(super) fn truthiness(&self, node: &Node<'_>) -> Option<bool> {
        if let Some(inner) = single_parenthesized(node) {
            return self.truthiness(&inner);
        }
        if let Some(key) = const_key(node) {
            return self.truth_values.get(&key).copied();
        }
        if let Some(value) = list_atom(node) {
            return Some(!matches!(value, Literal::Nil | Literal::Bool { value: false }));
        }
        if node.as_integer_node().is_some() {
            return Some(true);
        }
        if let Some(hash) = node.as_hash_node() {
            return hash.elements().iter().all(|el| el.as_assoc_node().is_some_and(|a|
                list_atom(&a.key()).is_some() && self.truthiness(&a.value()).is_some())).then_some(true);
        }
        if (node.as_array_node().is_some() && self.list(node).is_some()) || node.as_regular_expression_node().is_some() {
            return Some(true);
        }
        None
    }

    /// A scalar the class body can fold: a string, a symbol (stored as
    /// its string, which is what a string column holds), an integer,
    /// a constant already folded, or a double-quoted interpolation whose
    /// every piece is literal text or one of those (`"x[#{SEPARATORS}]"`).
    /// `.freeze` is transparent.
    fn scalar(&self, node: &Node<'_>) -> Option<Literal> {
        if let Some(interp) = node.as_interpolated_string_node() {
            let mut value = String::new();
            for part in interp.parts().iter() {
                if let Some(sn) = part.as_string_node() {
                    value.push_str(&String::from_utf8_lossy(sn.unescaped()));
                    continue;
                }
                let es = part.as_embedded_statements_node()?;
                let stmts = es.statements()?;
                let body: Vec<Node<'_>> = stmts.body().iter().collect();
                let [only] = body.as_slice() else { return None };
                value.push_str(&self.text(only)?);
            }
            return Some(Literal::Str { value });
        }
        if node.as_parentheses_node().is_some() || node.as_call_node().is_some_and(|c| INTEGER_OPERATORS.contains(&constant_id_str(&c.name()).as_ref())) {
            return i64::try_from(self.int_expr(node)?).ok().map(|value| Literal::Int { value });
        }
        if let Some(call) = node.as_call_node() {
            if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() {
                return self.scalar(&call.receiver()?);
            }
            if let Some(value) = self.hash_int_lookup(node) {
                return Some(Literal::Int { value });
            }
            return None;
        }
        if let Some(s) = string_value(node).or_else(|| symbol_value(node)) {
            return Some(Literal::Str { value: s });
        }
        if let Some(i) = node.as_integer_node() {
            return Some(Literal::Int { value: super::util::integer_i64(&i.value())? });
        }
        if let Some(key) = const_key(node) {
            return self.scalars.get(&key).cloned();
        }
        None
    }

    pub(super) fn for_deferred_hook(mut self) -> Self {
        self.deferred = true;
        self
    }

    /// Like [`Self::scalar`], but when a constant's local assignment in this
    /// class body appears after `before_offset` (`has_many NAME` above
    /// `NAME = :spares`), falls back to any enclosing lexical binding instead
    /// of reading the later local write.
    fn scalar_at(&self, node: &Node<'_>, before_offset: usize) -> Option<Literal> {
        if self.deferred {
            return self.scalar(node);
        }
        if let Some(call) = node.as_call_node()
            && constant_id_str(&call.name()) == "freeze"
            && call.arguments().is_none()
        {
            return self.scalar_at(&call.receiver()?, before_offset);
        }
        if let Some(cr) = node.as_constant_read_node() {
            let name = constant_id_str(&cr.name());
            if self.local_written_at.get(name).is_some_and(|&at| at > before_offset) {
                return self.enclosing_scalars.get(name).cloned();
            }
            return self.scalars.get(name).cloned();
        }
        struct Later<'a> {
            written_at: &'a crate::det::HashMap<String, usize>,
            before_offset: usize,
            found: bool,
        }
        impl<'pr> ruby_prism::Visit<'pr> for Later<'_> {
            fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
                let name = constant_id_str(&node.name());
                if self.written_at.get(name).is_some_and(|&at| at > self.before_offset) {
                    self.found = true;
                }
            }
        }
        let mut check = Later { written_at: &self.local_written_at, before_offset, found: false };
        ruby_prism::Visit::visit(&mut check, node);
        if check.found {
            return None;
        }
        self.scalar(node)
    }


    /// Integer arithmetic the class body can fold, as Ruby computes it:
    /// an Integer literal, a folded Integer constant, a parenthesized
    /// expression, unary minus, or `+`, `-`, `*`, `**` of two of those.
    /// Overflow past `i128` (or a negative or huge exponent) does not
    /// fold, nor does any other operator or call (`/` truncates in
    /// Ruby, and a method's result is not this pass's to compute).
    pub(super) fn int_expr(&self, node: &Node<'_>) -> Option<i128> {
        if let Some(paren) = node.as_parentheses_node() {
            let body = paren.body()?;
            let stmts = body.as_statements_node()?;
            let parts: Vec<Node<'_>> = stmts.body().iter().collect();
            let [only] = parts.as_slice() else { return None };
            return self.int_expr(only);
        }
        if node.as_integer_node().is_some() {
            return super::util::integer_value(node).map(i128::from);
        }
        if let Some(key) = const_key(node) {
            return self.integers.get(&key).copied();
        }
        if let Some(n) = self.hash_int_lookup(node) {
            return Some(i128::from(n));
        }
        let call = node.as_call_node()?;
        if call.block().is_some() {
            return None;
        }
        let lhs = self.int_expr(&call.receiver()?)?;
        let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
        match (constant_id_str(&call.name()).as_ref(), args.as_slice()) {
            ("-@", []) => lhs.checked_neg(),
            ("+", [rhs]) => lhs.checked_add(self.int_expr(rhs)?),
            ("-", [rhs]) => lhs.checked_sub(self.int_expr(rhs)?),
            ("*", [rhs]) => lhs.checked_mul(self.int_expr(rhs)?),
            ("**", [rhs]) => lhs.checked_pow(u32::try_from(self.int_expr(rhs)?).ok().filter(|e| *e <= 127)?),
            // A Duration equals its Integer seconds. Its other units (`in_minutes`) are Floats, which this does not hold.
            ("to_i" | "in_seconds", []) => Some(lhs),
            ("in_milliseconds", []) => lhs.checked_mul(1_000),
            (unit, []) => lhs.checked_mul(super::util::duration_unit(unit)?.into()),
            _ => None,
        }
    }

    /// An integer the class body can fold: a literal, `.freeze`d or not,
    /// or one of the class's own integer constants (`maximum:
    /// NAME_LIMIT`), whose value Rails reads when the class body runs.
    pub(super) fn integer(&self, node: &Node<'_>) -> Option<i64> {
        match self.scalar(node)? {
            Literal::Int { value } => Some(value),
            _ => None,
        }
    }

    /// A label spelled as a symbol, a string, a folded constant, or an
    /// interpolation of folded constants (`"#{UNSET_STATUS}": 0`).
    fn label(&self, node: &Node<'_>) -> Option<String> {
        if let Some(Literal::Str { value }) = self.scalar(node) {
            return Some(value);
        }
        let parts: Vec<Node<'_>> = if let Some(d) = node.as_interpolated_symbol_node() {
            d.parts().iter().collect()
        } else if let Some(d) = node.as_interpolated_string_node() {
            d.parts().iter().collect()
        } else {
            return None;
        };
        let mut out = String::new();
        for part in parts {
            if let Some(s) = string_value(&part) {
                out.push_str(&s);
            } else if let Some(e) = part.as_embedded_statements_node() {
                let body: Vec<Node<'_>> = e.statements()?.body().iter().collect();
                let [only] = body.as_slice() else { return None };
                match self.scalar(only)? {
                    Literal::Str { value } => out.push_str(&value),
                    Literal::Int { value } => out.push_str(&value.to_string()),
                    _ => return None,
                }
            } else {
                return None;
            }
        }
        Some(out)
    }
}

// Not unbounded: a chain of `A2 = [*A1, *A1]` doubles at every step (#3163).
const MAX_JOINED_LIST_LEN: usize = 4096;

fn join_list<T>(list: &mut Vec<T>, more: Vec<T>) -> Option<()> {
    // Not refused by the sum alone: `[nil, *LIST]` and `LIST + ["x"]` grow by what the source writes, whatever `LIST` holds.
    if list.len().min(more.len()) > 1 && list.len() + more.len() > MAX_JOINED_LIST_LEN {
        return None;
    }
    list.extend(more);
    Some(())
}

/// `list` through the block of `map`: `&:to_s`, `&:to_sym` and `&:itself`, or `{ |x| x.to_s }`.
fn mapped_literals(call: &ruby_prism::CallNode<'_>, list: Vec<Literal>) -> Option<Vec<Literal>> {
    let block = call.block()?;
    let method = if let Some(passed) = block.as_block_argument_node() {
        symbol_value(&passed.expression()?)?
    } else {
        let block = block.as_block_node()?;
        let body: Vec<Node<'_>> = block.body()?.as_statements_node()?.body().iter().collect();
        let [only] = body.as_slice() else { return None };
        let sent = only.as_call_node().filter(|c| c.arguments().is_none() && c.block().is_none() && !c.is_safe_navigation())?;
        let read = sent.receiver()?;
        let params = block.parameters()?;
        let is_param = if params.as_it_parameters_node().is_some() {
            read.as_it_local_variable_read_node().is_some()
        } else {
            let params = params.as_block_parameters_node()?.parameters()?;
            let lone = params.requireds().iter().count() == 1
                && params.optionals().iter().next().is_none()
                && params.rest().is_none()
                && params.posts().iter().next().is_none();
            let param = params.requireds().iter().next()?;
            lone && constant_id_str(&param.as_required_parameter_node()?.name())
                == constant_id_str(&read.as_local_variable_read_node()?.name())
        };
        if !is_param {
            return None;
        }
        constant_id_str(&sent.name()).to_string()
    };
    list.into_iter()
        .map(|lit| match (method.as_str(), lit) {
            ("itself", lit) => Some(lit),
            ("to_s", Literal::Str { value }) => Some(Literal::Str { value }),
            ("to_s", Literal::Sym { value }) => Some(Literal::Str { value: value.as_str().to_string() }),
            ("to_s", Literal::Int { value }) => Some(Literal::Str { value: value.to_string() }),
            ("to_sym", Literal::Sym { value }) => Some(Literal::Sym { value }),
            ("to_sym", Literal::Str { value }) => Some(Literal::Sym { value: Symbol::from(value.as_str()) }),
            _ => None,
        })
        .collect()
}

/// Strict Ruby-`eql?` ASCII-safe literal key helper for frozen Hash constant
/// integer subscript folding.
///
/// Accepts ONLY direct literal atoms (unwrapping parentheses and zero-arg
/// blockless `.freeze` calls):
/// - `SymbolNode` / `StringNode`: requires `unescaped().is_ascii()` so keys
///   hash identically across all ASCII-compatible Ruby encodings (avoiding both
///   invalid-UTF-8 replacement collisions and `# encoding: binary` vs UTF-8
///   mismatches across or within files).
/// - `IntegerNode`, `FloatNode` (`-0.0 == 0.0` in Rust `f64` `PartialEq`,
///   matching Ruby `eql?`; `Literal::Int` != `Literal::Float`, matching
///   `1.eql?(1.0) == false`), `TrueNode`, `FalseNode`, `NilNode`.
///
/// Refuses everything else — including `CallNode`s like `10.minutes`
/// (Duration keys must never collapse into Integer keys), `ConstantReadNode` /
/// `ConstantPathNode` (Class/Module keys), and dynamic expressions.
fn strict_hash_int_key(node: &Node<'_>) -> Option<Literal> {
    if let Some(inner) = single_parenthesized(node) {
        return strict_hash_int_key(&inner);
    }
    if let Some(call) = node.as_call_node() {
        if constant_id_str(&call.name()) == "freeze"
            && call.arguments().is_none()
            && call.block().is_none()
            && !call.is_safe_navigation()
        {
            return strict_hash_int_key(&call.receiver()?);
        }
        return None;
    }
    if let Some(s) = node.as_string_node() {
        let bytes = s.unescaped();
        return bytes
            .is_ascii()
            .then(|| Literal::Str { value: std::str::from_utf8(bytes).unwrap().to_string() });
    }
    if let Some(s) = node.as_symbol_node() {
        let bytes = s.unescaped();
        return bytes
            .is_ascii()
            .then(|| Literal::Sym { value: Symbol::from(std::str::from_utf8(bytes).unwrap()) });
    }
    if let Some(i) = node.as_integer_node() {
        return Some(Literal::Int { value: super::util::integer_i64(&i.value())? });
    }
    if let Some(f) = node.as_float_node() {
        let value = f.value();
        return (!value.is_nan()).then_some(Literal::Float { value });
    }
    if node.as_true_node().is_some() {
        return Some(Literal::Bool { value: true });
    }
    if node.as_false_node().is_some() {
        return Some(Literal::Bool { value: false });
    }
    node.as_nil_node().is_some().then_some(Literal::Nil)
}

/// The bare labels of a `%i[…]` / `%w[…]` array (optionally `.freeze`d).
/// One literal element of a folded list, kind kept.
fn list_atom(node: &Node<'_>) -> Option<Literal> {
    if let Some(text) = string_value(node) {
        return Some(Literal::Str { value: text });
    }
    if let Some(text) = symbol_value(node) {
        return Some(Literal::Sym { value: Symbol::from(text.as_str()) });
    }
    if let Some(i) = node.as_integer_node() {
        return Some(Literal::Int { value: super::util::integer_i64(&i.value())? });
    }
    if let Some(f) = node.as_float_node() {
        return Some(Literal::Float { value: f.value() });
    }
    if node.as_true_node().is_some() {
        return Some(Literal::Bool { value: true });
    }
    if node.as_false_node().is_some() {
        return Some(Literal::Bool { value: false });
    }
    node.as_nil_node().is_some().then_some(Literal::Nil)
}

fn label_list(node: &Node<'_>) -> Option<Vec<String>> {
    if let Some(call) = node.as_call_node() {
        if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() {
            return label_list(&call.receiver()?);
        }
    }
    node.as_array_node()?
        .elements()
        .iter()
        .map(|el| symbol_value(&el).or_else(|| string_value(&el)))
        .collect()
}

/// Label → stored value for an `enum` mapping. An array literal maps by
/// index the way Rails does (`%i[active deactivated]` → 0, 1); a hash
/// literal carries its own values; `%w[…].index_by(&:itself)` — the
/// idiom for a string-backed column — maps each label to itself.
///
/// A hash label may be a symbol, a string, or a class-body constant
/// folded through `consts`; a stored value that is not a foldable scalar
/// is kept as an expression. `Ok(None)` for anything whose LABELS are not
/// known at ingest (a computed hash, a constant from another file),
/// which the caller reports as a gap rather than guessing at names.
fn enum_label_values(
    node: &Node<'_>,
    file: &str,
    consts: &ClassConsts,
    resolve_constant: &impl Fn(&Node<'_>) -> Option<Vec<(String, Literal)>>,
) -> IngestResult<Option<Vec<(String, EnumStored)>>> {
    if node.as_constant_path_node().is_some() || node.as_parentheses_node().is_some() {
        return Ok(resolve_constant(node).map(|pairs| pairs.into_iter().map(|(label, value)| (label, EnumStored::Lit(value))).collect()));
    }

    // `%i[…].freeze` / `{ … }.freeze` — the literal is the receiver.
    if let Some(call) = node.as_call_node() {
        if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() && call.block().is_none() {
            if let Some(recv) = call.receiver() {
                return enum_label_values(&recv, file, consts, resolve_constant);
            }
        }
    }
    if let Some(arr) = node.as_array_node() {
        let Some(labels) = label_list(node) else { return Ok(None) };
        let _ = arr;
        return Ok(Some(
            labels
                .into_iter()
                .enumerate()
                .map(|(i, label)| (label, EnumStored::Lit(Literal::Int { value: i as i64 })))
                .collect(),
        ));
    }
    if let Some(hash) = node.as_hash_node() {
        return enum_label_pairs(hash.elements().iter(), file, consts);
    }
    // `enum :status, processing: 'processing', ready: 'ready'` — Rails 7's
    // dominant spelling. A trailing bare-hash argument (no braces) parses
    // as a `KeywordHashNode`, not a `HashNode`; its elements are the same
    // `AssocNode`s either way, so the extraction logic is shared.
    if let Some(kwhash) = node.as_keyword_hash_node() {
        return enum_label_pairs(kwhash.elements().iter(), file, consts);
    }
    if let Some(mapping) = consts.own_enum_mapping(node) {
        return Ok(Some(mapping));
    }
    let Some(call) = node.as_call_node() else { return Ok(None) };
    let Some(recv) = call.receiver() else { return Ok(None) };
    // The labels a derived mapping starts from: a literal array, a
    // class-body constant naming one, or a folded Hash `.keys`/`.values`/
    // `.values.flatten` expression.
    let labels = || {
        consts.enum_load_labels(&recv).or_else(|| match recv.as_constant_read_node() {
            Some(cr) => consts.labels.get(constant_id_str(&cr.name())).cloned(),
            None => label_list(&recv).or_else(|| resolve_constant(&recv).map(|pairs| pairs.into_iter().map(|(label, _)| label).collect())),
        })
    };
    let identity = |labels: Vec<String>| {
        labels
            .into_iter()
            .map(|l| (l.clone(), EnumStored::Lit(Literal::Str { value: l })))
            .collect::<Vec<_>>()
    };
    match constant_id_str(&call.name()) {
        // `%w[ invisible nothing ].index_by(&:itself)`,
        // `STATUSES.index_with(&:itself)` — the labels ARE the stored
        // strings. (`&:to_s`/`&:to_sym` on symbols or strings name the
        // same label.)
        "index_by" | "index_with" if is_identity_proc(&call) => {
            Ok(labels().map(identity))
        }
        // `STATUSES.to_h { |status| [status, status.to_s] }`
        "to_h" if is_identity_pair_block(&call) => Ok(labels().map(identity)),
        // The same mapping written as `STATUSES.map { |s| [s, s.to_s] }.to_h`.
        "to_h" if call.arguments().is_none() && call.block().is_none() => {
            let Some(map) = recv.as_call_node() else { return Ok(None) };
            // `{ … }.sort.to_h`: pairs compare by their labels, of which no two are alike.
            if constant_id_str(&map.name()) == "sort" && map.arguments().is_none() && map.block().is_none() {
                let Some(source) = map.receiver().filter(|s| s.as_hash_node().is_some()) else { return Ok(None) };
                let sorted = enum_label_values(&source, file, consts, resolve_constant)?.map(dedup_mapping_labels);
                return Ok(sorted.map(|mut pairs| {
                    pairs.sort_by(|(a, _), (b, _)| a.as_bytes().cmp(b.as_bytes()));
                    pairs
                }));
            }
            if constant_id_str(&map.name()) != "map" || !is_identity_pair_block(&map) {
                return Ok(None);
            }
            let Some(source) = map.receiver() else { return Ok(None) };
            let labels = consts.enum_load_labels(&source).or_else(|| match source.as_constant_read_node() {
                Some(cr) => consts.labels.get(constant_id_str(&cr.name())).cloned(),
                None => label_list(&source).or_else(|| resolve_constant(&source).map(|pairs| pairs.into_iter().map(|(label, _)| label).collect())),
            });
            Ok(labels.map(identity))
        }
        // Another owner's mapping: `Gadget.statuses`, `.keys`, `.merge`.
        _ => Ok(resolve_constant(node).map(|pairs| pairs.into_iter().map(|(label, value)| (label, EnumStored::Lit(value))).collect())),
    }
}

/// `&:itself` / `&:to_s` / `&:to_sym` as the only argument: the block maps
/// a label to itself. (`["draft", "active"].index_by(&:to_sym)` keys by
/// symbol and stores the string; the label text and the stored value are
/// the same either way.)
fn is_identity_proc(call: &ruby_prism::CallNode<'_>) -> bool {
    let Some(block) = call.block().and_then(|b| b.as_block_argument_node()) else {
        return false;
    };
    block
        .expression()
        .and_then(|e| symbol_value(&e))
        .is_some_and(|s| s == "itself" || s == "to_s" || s == "to_sym")
}

/// `{ |x| [x, x.to_s] }` / `{ |x| [x, x] }`: a `to_h` block pairing each
/// label with its own string.
fn is_identity_pair_block(call: &ruby_prism::CallNode<'_>) -> bool {
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else { return false };
    let Some(params) = block.parameters().and_then(|p| p.as_block_parameters_node()) else {
        return false;
    };
    let Some(pn) = params.parameters() else { return false };
    let reqs: Vec<_> = pn.requireds().iter().collect();
    let [only] = reqs.as_slice() else { return false };
    let Some(rp) = only.as_required_parameter_node() else { return false };
    let param = constant_id_str(&rp.name()).to_string();
    let Some(body) = block.body() else { return false };
    let stmts: Vec<Node<'_>> = flatten_statements(body);
    let [stmt] = stmts.as_slice() else { return false };
    let Some(arr) = stmt.as_array_node() else { return false };
    let els: Vec<Node<'_>> = arr.elements().iter().collect();
    let [k, v] = els.as_slice() else { return false };
    let is_param = |n: &Node<'_>| {
        n.as_local_variable_read_node().is_some_and(|l| constant_id_str(&l.name()) == param)
    };
    is_param(k)
        && (is_param(v)
            || v.as_call_node().is_some_and(|c| {
                constant_id_str(&c.name()) == "to_s"
                    && c.arguments().is_none()
                    && c.receiver().is_some_and(|r| is_param(&r))
            }))
}

/// The one admitted consumer of enum-valued reads. Shared with the source
/// guard so a mutating block cannot hide behind a method name like `to_h`.
fn serialized_enum_receiver<'pr>(node: &Node<'pr>) -> Option<Node<'pr>> {
    let call = node.as_call_node()?;
    if constant_id_str(&call.name()) == "freeze"
        && call.arguments().is_none() && call.block().is_none() {
        return serialized_enum_receiver(&call.receiver()?);
    }
    if constant_id_str(&call.name()) != "to_h" || call.arguments().is_some() {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    let parameters = block.parameters()?.as_block_parameters_node()?;
    let params = parameters.parameters()?;
    if parameters.locals().iter().next().is_some() || params.optionals().iter().next().is_some()
        || params.rest().is_some() || params.posts().iter().next().is_some()
        || params.keywords().iter().next().is_some() || params.keyword_rest().is_some()
        || params.block().is_some() {
        return None;
    }
    let requireds: Vec<_> = params.requireds().iter().collect();
    let [parameter] = requireds.as_slice() else { return None };
    let name = parameter.as_required_parameter_node()?.name();
    let statements = flatten_statements(block.body()?);
    let [statement] = statements.as_slice() else { return None };
    let pair = statement.as_array_node()?;
    if pair.elements().iter().count() != 2 || pair.elements().iter().any(|element| {
        let Some(call) = element.as_call_node() else { return true };
        constant_id_str(&call.name()) != "serialize" || call.arguments().is_some()
            || call.block().is_some() || !call.receiver().and_then(|r| r.as_local_variable_read_node())
                .is_some_and(|read| constant_id_str(&read.name()) == constant_id_str(&name))
    }) {
        return None;
    }
    let receiver = call.receiver()?;
    let values = receiver.as_call_node()?;
    (constant_id_str(&values.name()) == "values"
        && values.arguments().is_none() && values.block().is_none()).then_some(receiver)
}

/// A mapping whose labels fold to the same string (`ROLE_B =>
/// ROLE_B, ROLE_A => ROLE_A` with `ROLE_B = ROLE_A`) is one
/// entry in the Hash Ruby builds: the first position, the last value.
/// Kept as written, the generated `self.<plural>` literal would repeat a
/// key, which Ruby warns about at parse time.
fn dedup_mapping_labels(labels: Vec<(String, EnumStored)>) -> Vec<(String, EnumStored)> {
    let mut out: Vec<(String, EnumStored)> = Vec::with_capacity(labels.len());
    for (label, stored) in labels {
        match out.iter_mut().find(|(l, _)| *l == label) {
            Some(slot) => slot.1 = stored,
            None => out.push((label, stored)),
        }
    }
    out
}

/// Shared `label => value` extraction for both a braced `HashNode` and a
/// bare trailing `KeywordHashNode` — same element shape (`AssocNode`s),
/// different Prism wrapper type depending on whether the source wrote
/// `{ … }` or left the braces off.
fn enum_label_pairs<'a>(
    elements: impl Iterator<Item = Node<'a>>,
    file: &str,
    consts: &ClassConsts,
) -> IngestResult<Option<Vec<(String, EnumStored)>>> {
    let mut out = Vec::new();
    for el in elements {
        let Some(assoc) = el.as_assoc_node() else { return Ok(None) };
        let Some(label) = consts.label(&assoc.key()) else { return Ok(None) };
        let value = assoc.value();
        // `pending: PENDING = "pending"` stores the written value and
        // defines the constant, which `mapping_constant_writes` hoists
        // into the class body. A literal value is stored as that literal;
        // only a non-literal one makes the generated methods read the
        // constant.
        let stored = match value.as_constant_write_node() {
            Some(cw) => match consts.scalar(&cw.value()) {
                Some(lit) => EnumStored::Lit(lit),
                None => EnumStored::Expr(Expr::new(
                    Span::synthetic(),
                    ExprNode::Const { path: vec![Symbol::from(constant_id_str(&cw.name()))] },
                )),
            },
            None => match consts.scalar(&value) {
                Some(lit) => EnumStored::Lit(lit),
                // `unknown: nil` names a NULL column: a literal too.
                None if value.as_nil_node().is_some() => EnumStored::Lit(Literal::Nil),
                None => EnumStored::Expr(ingest_expr(&value, file)?),
            },
        };
        out.push((label, stored));
    }
    Ok(Some(out))
}

/// The constants an enum's hash mapping assigns as it is built
/// (`pending: PENDING = "pending"`), as class-body writes. Ruby runs
/// them when the class body evaluates the `enum` call's arguments; left
/// inside the mapping they would be copied into the generated methods,
/// where a constant assignment does not parse.
fn mapping_constant_writes(node: &Node<'_>, file: &str) -> IngestResult<Vec<Expr>> {
    if let Some(call) = node.as_call_node() {
        if constant_id_str(&call.name()) == "freeze" && call.arguments().is_none() && call.block().is_none() {
            if let Some(recv) = call.receiver() {
                return mapping_constant_writes(&recv, file);
            }
        }
        return Ok(Vec::new());
    }
    let elements: Vec<Node<'_>> = if let Some(hash) = node.as_hash_node() {
        hash.elements().iter().collect()
    } else if let Some(kwhash) = node.as_keyword_hash_node() {
        kwhash.elements().iter().collect()
    } else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for el in elements {
        let Some(assoc) = el.as_assoc_node() else { continue };
        let value = assoc.value();
        if value.as_constant_write_node().is_some() {
            out.push(ingest_expr(&value, file)?);
        }
    }
    Ok(out)
}

/// Rails `scopes:` / `instance_methods:` — only the unprefixed
/// spellings; `_scopes` / `_instance_methods` are rejected by Rails 7+.
fn enum_bool_option(elements: &ruby_prism::NodeList<'_>, name: &str, default: bool) -> bool {
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else { continue };
        let Some(key) = symbol_value(&assoc.key()) else { continue };
        // `_scopes:` / `_instance_methods:` are the pre-Rails-7 spellings.
        if key.trim_start_matches('_') != name {
            continue;
        }
        let value = assoc.value();
        if value.as_false_node().is_some() {
            return false;
        }
        if value.as_true_node().is_some() {
            return true;
        }
    }
    default
}

/// Rails 7.1's `validate:` on `enum`: absent or false is `No`, `true`
/// or a literal option hash with `allow_nil:`/`allow_blank:` is `Yes`,
/// and any other option or computed value is `Unsupported`.
#[derive(Clone, Copy, PartialEq)]
enum EnumValidate {
    No,
    Yes { allow_nil: bool, allow_blank: bool },
    Unsupported,
}

/// The LAST `validate:` wins, as a repeated Ruby keyword does.
fn enum_validate_option(elements: &ruby_prism::NodeList<'_>) -> EnumValidate {
    let mut found = EnumValidate::No;
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else { continue };
        if symbol_value(&assoc.key()).as_deref() != Some("validate") {
            continue;
        }
        let value = assoc.value();
        found = if value.as_true_node().is_some() {
            EnumValidate::Yes { allow_nil: false, allow_blank: false }
        } else if value.as_false_node().is_some() || value.as_nil_node().is_some() {
            EnumValidate::No
        } else if let Some(hash) = value.as_hash_node() {
            let mut allow_nil = false;
            let mut allow_blank = false;
            let mut ok = true;
            for item in hash.elements().iter() {
                let Some(pair) = item.as_assoc_node() else {
                    ok = false;
                    break;
                };
                let Some(k) = symbol_value(&pair.key()) else {
                    ok = false;
                    break;
                };
                let v = pair.value();
                let flag = if let Some(b) = super::util::bool_value(&v) {
                    b
                } else if v.as_nil_node().is_some() {
                    false
                } else {
                    ok = false;
                    break;
                };
                match k.as_str() {
                    "allow_nil" => allow_nil = flag,
                    "allow_blank" => allow_blank = flag,
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                EnumValidate::Yes { allow_nil, allow_blank }
            } else {
                EnumValidate::Unsupported
            }
        } else {
            EnumValidate::Unsupported
        };
    }
    found
}

// `_default:` is the pre-Rails-7 spelling, as `_prefix:` is.
fn enum_default_label(elements: &ruby_prism::NodeList<'_>) -> Option<String> {
    elements.iter().find_map(|el| {
        let assoc = el.as_assoc_node()?;
        let key = symbol_value(&assoc.key())?;
        if key.trim_start_matches('_') != "default" {
            return None;
        }
        symbol_value(&assoc.value()).or_else(|| string_value(&assoc.value()))
    })
}

/// `prefix:`/`suffix:` from an `enum`'s option hash. `true` means "use
/// the column name" (Rails' own convention); a symbol or string names
/// the affix directly. Returns the strings to splice around each label,
/// already carrying their separating underscore.
fn enum_affixes(elements: &ruby_prism::NodeList<'_>, column: &str) -> (String, String) {
    let mut prefix = String::new();
    let mut suffix = String::new();
    for el in elements.iter() {
        let Some(assoc) = el.as_assoc_node() else { continue };
        let Some(key) = symbol_value(&assoc.key()) else { continue };
        // `_prefix`/`_suffix` are the pre-Rails-7 spellings.
        let which = key.trim_start_matches('_');
        if which != "prefix" && which != "suffix" {
            continue;
        }
        let value = assoc.value();
        let affix = if value.as_true_node().is_some() {
            column.to_string()
        } else if let Some(s) = symbol_value(&value).or_else(|| string_value(&value)) {
            s
        } else {
            continue;
        };
        if which == "prefix" {
            prefix = format!("{affix}_");
        } else {
            suffix = format!("_{affix}");
        }
    }
    (prefix, suffix)
}

/// Expand the singleton body while retaining the enclosing visibility decisions.
fn ingest_singleton_class_body(
    sc: &ruby_prism::SingletonClassNode<'_>,
    owner: &ClassId,
    file: &str,
    visibility: Option<&Visibility>,
) -> IngestResult<super::singleton_class::SingletonBody> {
    super::singleton_class::ingest_singleton_body(sc, owner, file, &|def| {
        let mut method = ingest_method(def, file)?;
        if let Some(visibility) = visibility {
            visibility.apply(&def.as_node(), &mut method);
        }
        Ok(method)
    }, true)
}

pub(super) fn ingest_method(
    def: &ruby_prism::DefNode<'_>,
    file: &str,
) -> IngestResult<crate::dialect::MethodDef> {
    use crate::dialect::{MethodDef, MethodReceiver};

    let formals = super::forwarding::parse(def);
    let unsupported_formals = match formals.unsupported {
        Some(crate::dialect::UnsupportedFormal::AnonymousRest)
            if formals.forwarded_rest_name.is_some() =>
        {
            None
        }
        other => other,
    };
    let name = Symbol::from(constant_id_str(&def.name()));
    // `def self.foo` / `def Post.foo` have explicit receivers; plain `def foo`
    // is an instance method.
    let receiver = if def.receiver().is_some() {
        MethodReceiver::Class
    } else {
        MethodReceiver::Instance
    };

    // Collect required positional params, then optional-with-default
    // params (`def avatar_path(size = 100)`) carrying their default expr so
    // the emitted method reproduces the arity — dropping the optional left
    // `def avatar_path` with a body still reading `size`, an ArgumentError
    // at every call site that passes one. Every parameter kind the
    // library-class path records is recorded here too, in Ruby's
    // declaration order, so the `def` keeps the source arity.
    let mut params: Vec<crate::dialect::Param> = Vec::new();
    if let Some(pn) = def.parameters() {
        for req in pn.requireds().iter() {
            if let Some(rp) = req.as_required_parameter_node() {
                params.push(crate::dialect::Param::positional(Symbol::from(
                    constant_id_str(&rp.name()),
                )));
            } else if unsupported_formals.is_none()
                && let Some(tmp) = super::expr::destructured_param_temp(&req)
            {
                params.push(crate::dialect::Param::positional(tmp));
            }
        }
        for opt in pn.optionals().iter() {
            if let Some(op) = opt.as_optional_parameter_node() {
                let mut default =
                    super::expr::with_anonymous_rest(None, || ingest_expr(&op.value(), file))?;
                if unsupported_formals.is_none() {
                    default = super::expr::bind_destructured_locals_in_default(&pn, default);
                }
                params.push(crate::dialect::Param::with_default(
                    Symbol::from(constant_id_str(&op.name())),
                    default,
                ));
            }
        }
        // `*rest`, and the required params Ruby allows after it
        // (`def pair(first, *rest)`, `def f(*rest, last)`). Dropping
        // the splat left `def tagged` with a body still reading
        // `labels` — an ArgumentError at every call site that passes
        // one, while the same method on a plain class kept it. An
        // anonymous `*`, forwarded or not, binds a generated name
        // (see `forwarding`'s module doc), matching the library-class
        // path.
        if let Some(rest) = pn.rest() {
            if let Some(loc) = rest.as_rest_parameter_node().and_then(|rp| rp.name()) {
                params.push(crate::dialect::Param::rest(Symbol::from(constant_id_str(&loc))));
            } else if let Some(name) = formals
                .anonymous_rest_name
                .as_ref()
                .or(formals.forwarded_rest_name.as_ref())
            {
                // An anonymous `*`, forwarded or not: see `forwarding`'s module doc.
                params.push(crate::dialect::Param::rest(name.clone()));
            }
        }
        for post in pn.posts().iter() {
            if let Some(pp) = post.as_required_parameter_node() {
                params.push(crate::dialect::Param::positional(Symbol::from(
                    constant_id_str(&pp.name()),
                )));
            } else if unsupported_formals.is_none()
                && let Some(tmp) = super::expr::destructured_param_temp(&post)
            {
                params.push(crate::dialect::Param::positional(tmp));
            }
        }
        // Keyword params (`def recent_threads(amount, for_user: nil)`),
        // required (`k:`) and optional (`k: default`) alike. Dropping
        // them left `def recent_threads(amount)` with a body reading
        // `for_user` — an ArgumentError at every kwarg call site.
        for kw in pn.keywords().iter() {
            if let Some(okw) = kw.as_optional_keyword_parameter_node() {
                let mut default = super::expr::with_anonymous_rest(
                    formals.forwarded_rest_name.clone(),
                    || ingest_expr(&okw.value(), file),
                )?;
                if unsupported_formals.is_none() {
                    default = super::expr::bind_destructured_locals_in_default(&pn, default);
                }
                params.push(crate::dialect::Param::keyword(
                    Symbol::from(constant_id_str(&okw.name())),
                    Some(default),
                ));
            } else if let Some(rkw) = kw.as_required_keyword_parameter_node() {
                params.push(crate::dialect::Param::keyword(
                    Symbol::from(constant_id_str(&rkw.name())),
                    None,
                ));
            }
        }
        // `**params`: the same trailing positional-defaulting-to-`{}`
        // that `ingest::library_class` records, MARKED `from_kwrest`
        // for `lower::kwrest_forward`. Dropping it left campfire's
        // `Push::Subscription#notification(**params)` as `def
        // notification` with a body still reading `params` — every
        // caller an ArgumentError, and the forward into
        // `WebPush::Notification.new(**params, …)` a bare name.
        //
        // Beside a positional `*rest` the flattening does not parse
        // (`def both(*args, options = {})`), so there the slot stays a
        // real `**kwrest`, as the library-class path keeps it.
        //
        // Beside an earlier keyword (`def notification(badge: …,
        // **params)` — campfire preview) flattening to `params = {}`
        // also does not parse: optional positionals cannot follow
        // keywords. Keep a real keyword-rest there too (same rule
        // `library_class` applies when `keeps_keywords`).
        if let Some(krest) = pn.keyword_rest() {
            if let Some(krp) = krest.as_keyword_rest_parameter_node() {
                if let Some(loc) = krp.name() {
                    let name = Symbol::from(constant_id_str(&loc));
                    let has_keywords = params.iter().any(|p| p.keyword || p.from_keyword);
                    // Match `library_class`: `from_kwrest` marks the
                    // *flattened* `params = {}` form only. A real
                    // keyword-rest kept beside keywords / `*rest` must
                    // not carry the marker — forwarding analysis treats
                    // `from_kwrest` as "flattened keyword ABI" and would
                    // reject valid `**` / full-arg forwards into it.
                    let p = if params.iter().any(|p| p.rest) || has_keywords {
                        let mut p = crate::dialect::Param::keyword(name, None);
                        p.rest = true;
                        p
                    } else {
                        let mut p = crate::dialect::Param::with_default(
                            name,
                            Expr::new(
                                Span::synthetic(),
                                ExprNode::Hash { entries: vec![], kwargs: false },
                            ),
                        );
                        p.from_kwrest = true;
                        p
                    };
                    params.push(p);
                }
            }
        }
    }

    // `&blk` rides in `MethodDef.block_param`, not the flat list, as
    // the library-class path records it: it fills the call-site
    // `block:` slot, and the emitter closes the `def` with `&blk` so a
    // body that passes it on (`each(&blk)`) still binds the name.
    // Ruby 3.4's anonymous `&` gets the same synthesized name the
    // library-class path gives it, so bare-`&` forwarding binds.
    let block_param = def
        .parameters()
        .and_then(|pn| super::prism_api::block_parameter(&pn))
        .map(|block| {
            let name = block
                .name()
                .and_then(|loc| std::str::from_utf8(loc.as_slice()).ok())
                .unwrap_or("__blk");
            crate::dialect::Param::positional(Symbol::from(name))
        });

    // Only full `...` or nameless `**` enters this canonical seam.
    // Named rest/keyword-rest above and the separate block slot stay
    // source-owned; no forwarding packet is expanded into local names.
    params.extend(formals.anonymous.map(super::forwarding::AnonymousFormal::into_param));

    let body = match def.body() {
        Some(b) => super::expr::with_block_param(
            super::expr::def_block_param(block_param.as_ref().map(|p| p.name.clone()), Some(&b)),
            || {
                super::expr::with_anonymous_rest(formals.forwarded_rest_name.clone(), || {
                    ingest_expr(&b, file)
                })
            },
        )?,
        None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
    };
    let body = match def.parameters() {
        Some(pn) if unsupported_formals.is_none() => {
            super::expr::destructure_method_params(&pn, body, file)?
        }
        _ => body,
    };

    Ok(MethodDef {
        name_span: super::util::def_name_span(def, file),
        name,
        receiver,
        visibility: crate::dialect::MethodVisibility::Public,
        params,
        unsupported_formals,
        has_anonymous_block: formals.has_anonymous_block,
        body,
        signature: None,
        effects: EffectSet::pure(),
        // Rails model methods carry their owner on the surrounding
        // Model struct (model.name); no need to duplicate here.
        enclosing_class: None,
        // Source-defined `def` in a Rails model — Method by default.
        kind: crate::dialect::AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param,
    })
}

fn parse_callback(
    call: &ruby_prism::CallNode<'_>,
    method: &str,
    file: &str,
) -> Option<crate::dialect::Callback> {
    use crate::dialect::{Callback, CallbackHook, CallbackOn};

    let mut hook = match method {
        "before_validation" => CallbackHook::BeforeValidation,
        "after_validation" => CallbackHook::AfterValidation,
        "before_save" => CallbackHook::BeforeSave,
        "after_save" => CallbackHook::AfterSave,
        "before_create" => CallbackHook::BeforeCreate,
        "after_create" => CallbackHook::AfterCreate,
        "before_update" => CallbackHook::BeforeUpdate,
        "after_update" => CallbackHook::AfterUpdate,
        "before_destroy" => CallbackHook::BeforeDestroy,
        "after_destroy" => CallbackHook::AfterDestroy,
        "after_commit" => CallbackHook::AfterCommit,
        // Rails' per-lifecycle SUGAR for `after_commit … on: <event>`.
        // Only the block form of these was ever recognized
        // (`BLOCK_CALLBACK_HOOKS`); the symbol form fell through to
        // Unknown, so campfire's `after_create_commit
        // :grant_membership_to_open_rooms` and `Rooms::Open`'s
        // `after_save_commit :grant_access_to_all_users` were DROPPED —
        // the method emitted and nothing ever called it.
        //
        // Each maps to the runtime hook of the same name, which
        // `save_after_validation` / `destroy` already fire in Rails'
        // order. `on:` is not accepted alongside them, exactly as Rails
        // refuses it ("You can't specify on with after_create_commit").
        "after_create_commit" => CallbackHook::AfterCommit,
        "after_update_commit" => CallbackHook::AfterCommit,
        "after_destroy_commit" => CallbackHook::AfterCommit,
        "after_save_commit" => CallbackHook::AfterSaveCommit,
        "after_rollback" => CallbackHook::AfterRollback,
        // Only the block form was recognized; the symbol form fell
        // through to a "not lowered" Unknown and the method never ran.
        "after_initialize" => CallbackHook::AfterInitialize,
        "after_touch" => CallbackHook::AfterTouch,
        _ => return None,
    };
    // The lifecycle the sugar spelling pins, which `push_symbol_callback`
    // reads back off `on:` to pick the hook method.
    let sugar_on = match method {
        "after_create_commit" => Some(CallbackOn::Create),
        "after_update_commit" => Some(CallbackOn::Update),
        "after_destroy_commit" => Some(CallbackOn::Destroy),
        _ => None,
    };

    let args = call.arguments()?;
    let mut targets: Vec<Symbol> = Vec::new();
    let mut on: Option<CallbackOn> = None;
    let mut saw_on = false;
    let mut also_on: Vec<CallbackOn> = Vec::new();
    let mut if_cond: Option<Expr> = None;
    let mut unless_cond: Option<Expr> = None;
    let mut prepend = false;
    for arg in args.arguments().iter() {
        if let Some(sym) = symbol_value(&arg) {
            targets.push(Symbol::from(sym.as_str()));
        } else if let Some(kh) = arg.as_keyword_hash_node() {
            for el in kh.elements().iter() {
                let assoc = el.as_assoc_node()?;
                let key = symbol_value(&assoc.key())?;
                match key.as_str() {
                    // Every lifecycle listed (rails-settings-cached's `on: %i[create update destroy]`) is no `on:`
                    // at all; a subset of them fires on each lifecycle it names.
                    "on" if matches!(
                        hook,
                        CallbackHook::AfterCommit
                            | CallbackHook::BeforeValidation
                            | CallbackHook::AfterValidation
                    ) && assoc.value().as_array_node().is_some_and(|list| {
                        let mut named: Vec<String> = list.elements().iter().filter_map(|e| symbol_value(&e)).collect();
                        named.sort();
                        named.dedup();
                        if matches!(hook, CallbackHook::AfterCommit) {
                            list.elements().iter().count() >= 3 && named == ["create", "destroy", "update"]
                        } else {
                            false
                        }
                    }) => {
                        saw_on = true;
                    }
                    // A subset of lifecycles (`on: %i[create update]`) fires on each lifecycle it names,
                    // as several single-`on:` callbacks would. Custom validation contexts stay declined.
                    "on" if matches!(
                        hook,
                        CallbackHook::AfterCommit
                            | CallbackHook::BeforeValidation
                            | CallbackHook::AfterValidation
                    ) && assoc.value().as_array_node().is_some() => {
                        saw_on = true;
                        let list = assoc.value().as_array_node()?;
                        // `on: []` never fires in Rails, and no `on` here reads as every lifecycle.
                        if list.elements().iter().next().is_none() {
                            return None;
                        }
                        for e in list.elements().iter() {
                            let one = match symbol_value(&e)?.as_str() {
                                "create" => CallbackOn::Create,
                                "update" => CallbackOn::Update,
                                "destroy" => CallbackOn::Destroy,
                                _ => return None,
                            };
                            if on.is_none() {
                                on = Some(one);
                            } else if on != Some(one) && !also_on.contains(&one) {
                                also_on.push(one);
                            }
                        }
                    }
                    "on" => {
                        saw_on = true;
                        on = Some(match symbol_value(&assoc.value())?.as_str() {
                            "create" => CallbackOn::Create,
                            "update" => CallbackOn::Update,
                            "destroy" => CallbackOn::Destroy,
                            // An unknown value is no lifecycle Rails fires.
                            _ => return None,
                        });
                    }
                    // `if:` / `unless:` — a zero-arity lambda/proc body
                    // (Rails `instance_exec`s it with `self` the record)
                    // or a Symbol naming a predicate method. Lowered to a
                    // guard around the callback body, so the callback runs
                    // in exactly Rails' circumstances. Dropping the
                    // declaration instead would run it in no circumstance
                    // at all, which is the wrong answer too.
                    "if" => if_cond = Some(condition_option("if", &assoc.value(), file)?),
                    "unless" => unless_cond = Some(condition_option("unless", &assoc.value(), file)?),
                    "prepend" => {
                        let flag = super::util::bool_value(&assoc.value())?;
                        // `prepend: true` runs ahead of earlier callbacks (and
                        // `dependent:` destroy hooks) on `before_*` chains.
                        // `after_*` chains reverse prepend in ActiveSupport; keep
                        // those declined rather than running in the wrong order.
                        if flag
                            && !matches!(
                                hook,
                                CallbackHook::BeforeValidation
                                    | CallbackHook::BeforeSave
                                    | CallbackHook::BeforeCreate
                                    | CallbackHook::BeforeUpdate
                                    | CallbackHook::BeforeDestroy
                            )
                        {
                            return None;
                        }
                        prepend = flag;
                    }
                    _ => return None,
                }
            }
        } else {
            // Lambda / block-pass target (`after_create -> { … }`):
            // stays an Unknown item (block-form bodies are handled by
            // `push_callback_methods`).
            return None;
        }
    }
    if targets.is_empty() {
        return None;
    }
    // A sugar spelling pins its own lifecycle; an explicit `on:` beside
    // it is not Rails and is not guessed at.
    if sugar_on.is_some() {
        if saw_on {
            return None;
        }
        on = sugar_on;
    }
    // `on:` is only expressible where the runtime hook surface can
    // carry it — validation hooks (new_record? guard) and after_commit
    // (mapped onto the per-lifecycle `after_*_commit` hooks). Rails
    // doesn't accept `on:` for the save/create/update/destroy/touch hooks,
    // so anything else here is either source that doesn't run in
    // Rails or a shape we can't lower faithfully.
    if on.is_some()
        && !matches!(
            hook,
            CallbackHook::BeforeValidation
                | CallbackHook::AfterValidation
                | CallbackHook::AfterCommit
        )
    {
        return None;
    }

    let condition = match (if_cond, unless_cond) {
        (None, None) => None,
        (Some(c), None) => Some(c),
        (None, Some(c)) => Some(negate_condition(c)),
        (Some(a), Some(b)) => Some(and_condition(a, negate_condition(b))),
    };

    Some(Callback { hook, targets, on, also_on, condition, prepend })
}

/// A callback's `if:`/`unless:` value → the condition expression that
/// guards the callback body. A zero-arity lambda/proc contributes its
/// body (Rails `instance_exec`s it with `self` the record, which is what
/// a spliced body sees). A Symbol is the predicate method, called on the
/// record. Anything else (a lambda with two parameters) is unmodeled and declines.
/// `option` is `if` or `unless`, which an array of conditions asks for: Rails
/// runs the callback when every `if` holds and no `unless` does.
pub(super) fn condition_option(option: &str, value: &ruby_prism::Node<'_>, file: &str) -> Option<Expr> {
    let Some(array) = value.as_array_node() else { return callback_condition(value, file) };
    let mut conditions = Vec::new();
    for element in array.elements().iter() {
        conditions.push(callback_condition(&element, file)?);
    }
    conditions.into_iter().reduce(if option == "unless" { or_condition } else { and_condition })
}

fn callback_condition(value: &ruby_prism::Node<'_>, file: &str) -> Option<Expr> {
    // `if: (:a?)`: the parentheses only group.
    if let Some(inner) = single_parenthesized(value) {
        return callback_condition(&inner, file);
    }
    if let Some(lambda) = value.as_lambda_node() {
        // Rails calls a one-parameter condition with the record, which the spliced guard reads as `self`
        if let Some(record) = record_parameter(lambda.parameters()) {
            let body = simple_condition_body_with(None, lambda.body(), Some(&record))?;
            return record_as_self(ingest_expr(&body, file).ok()?, &record);
        }
        let body = simple_condition_body(lambda.parameters(), lambda.body())?;
        return ingest_expr(&body, file).ok();
    }
    if let Some(call) = value.as_call_node() {
        let name = constant_id_str(&call.name());
        let makes_proc = match call.receiver() {
            None => name == "proc" || name == "lambda",
            Some(recv) => name == "new" && recv.as_constant_read_node().is_some_and(|c| constant_id_str(&c.name()) == "Proc"),
        };
        if makes_proc && call.arguments().is_none() {
            let block = call.block()?.as_block_node()?;
            if let Some(record) = record_parameter(block.parameters()) {
                let body = simple_condition_body_with(None, block.body(), Some(&record))?;
                return record_as_self(ingest_expr(&body, file).ok()?, &record);
            }
            let body = simple_condition_body(block.parameters(), block.body())?;
            return ingest_expr(&body, file).ok();
        }
    }
    // `if: :a? || :b?` / `if: :a? && :b?`: Ruby evaluates the operator
    // before the macro runs, and a Symbol is truthy, so the option is
    // `:a?` and `:b?` respectively. Rails stores that one Symbol and
    // calls only that predicate.
    let sym = symbol_operator_value(value)?;
    Some(Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: None,
            method: Symbol::from(sym.as_str()),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    ))
}

/// The name of the Symbol a Symbol literal, or an `||` / `&&` chain of
/// them, evaluates to in Ruby: a Symbol is truthy, so `a || b` is `a`
/// and `a && b` is `b` once `a` is known to be a Symbol
/// (`:a? || :b? || :c?` is `:a?`, `:a? && :b? && :c?` is `:c?`). `None`
/// when an operand Ruby would evaluate is not itself such a Symbol.
fn symbol_operator_value(node: &ruby_prism::Node<'_>) -> Option<String> {
    if let Some(name) = symbol_value(node) {
        return Some(name);
    }
    if let Some(inner) = single_parenthesized(node) {
        return symbol_operator_value(&inner);
    }
    if let Some(or) = node.as_or_node() {
        return symbol_operator_value(&or.left());
    }
    let and = node.as_and_node()?;
    symbol_operator_value(&and.left())?;
    symbol_operator_value(&and.right())
}

/// The one expression a lambda/proc callback condition may splice into the
/// hook as its guard. The guard runs inline in the callback, with `self`
/// as the record and no frame of its own, so only a body that is the same
/// expression there is accepted:
///
/// * no parameters (`-> {}`, `->() {}`, `proc { }`, `proc { || }`) — a
///   `->(r) { r.title… }` would splice `r` unbound (numbered params and
///   `it` are parameters too);
/// * exactly one statement, with no `return`/`next`/`break`/`redo`/
///   `retry` — inside the hook a `return` exits the whole callback chain;
/// * no local reads or writes of a name bound outside the expression.
///   A read of a local captured from the class body
///   (`flag = true; if: -> { flag }`) becomes a bare name inside
///   `def validate` / the hook and raises `NameError`. A name bound by
///   a nested block or lambda (`tags.any? { |tag| tag.blank? }`,
///   `{ _1 }`, `{ it }`) stays: that binding is still in the spliced
///   expression. A block local (`{ |; tmp| tmp }`) is not — the
///   lowered block drops that declaration, so the read would be a
///   bare name. A write would leak into the
///   hook's scope. That includes a local bound through a target: a
///   multi-write `(a, b = …)`, a `=> t` match-write, a `rescue => e`;
///   and any multi-write declines, its targets being locals or not.
///
/// Anything else declines (`None`), and the callback falls back to the
/// unsupported-DSL warning, as it did before conditions were modelled.
fn simple_condition_body<'pr>(
    params: Option<ruby_prism::Node<'pr>>,
    body: Option<ruby_prism::Node<'pr>>,
) -> Option<ruby_prism::Node<'pr>> {
    simple_condition_body_with(params, body, None)
}

/// The one expression of a `message:` Proc that Rails can call with the record and the error's data: a lambda takes both,
/// a `proc` any number of them. `None` where it reads the data, or the class as `self`.
fn message_proc_body(value: &ruby_prism::Node<'_>, file: &str) -> Option<Expr> {
    let block;
    let (params, body, strict) = if let Some(lambda) = value.as_lambda_node() {
        (lambda.parameters(), lambda.body(), true)
    } else {
        let call = value.as_call_node()?;
        let name = constant_id_str(&call.name());
        let strict = match call.receiver() {
            None => match name {
                "proc" => false,
                "lambda" => true,
                _ => return None,
            },
            Some(recv) if name == "new" && recv.as_constant_read_node().is_some_and(|c| constant_id_str(&c.name()) == "Proc") => false,
            Some(_) => return None,
        };
        if call.arguments().is_some() {
            return None;
        }
        block = call.block()?.as_block_node()?;
        (block.parameters(), block.body(), strict)
    };
    let mut names = Vec::new();
    if let Some(params) = params {
        let params = params.as_block_parameters_node()?;
        let listed = params.parameters()?;
        let requireds: Vec<_> = listed.requireds().iter().collect();
        if params.locals().iter().next().is_some()
            || listed.optionals().iter().next().is_some()
            || listed.rest().is_some()
            || listed.posts().iter().next().is_some()
            || listed.keywords().iter().next().is_some()
            || listed.keyword_rest().is_some()
            || listed.block().is_some()
        {
            return None;
        }
        for name in requireds {
            names.push(constant_id_str(&name.as_required_parameter_node()?.name()).to_string());
        }
    }
    if names.len() > 2 || (strict && names.len() != 2) {
        return None;
    }
    let body = simple_condition_body_with(None, body, names.first().map(String::as_str))?;
    let expr = ingest_expr(&body, file).ok()?;
    if super::nested_attributes::reads_implicit_self(&expr) {
        return None;
    }
    match names.first() {
        Some(record) => record_as_self(expr, record),
        None => Some(expr),
    }
}

/// `->(record) { … }`: the lambda's one required parameter, when it has
/// no other.
fn record_parameter(params: Option<ruby_prism::Node<'_>>) -> Option<String> {
    let bp = params?.as_block_parameters_node()?;
    if bp.locals().iter().next().is_some() {
        return None;
    }
    let pn = bp.parameters()?;
    let requireds: Vec<_> = pn.requireds().iter().collect();
    let [only] = requireds.as_slice() else { return None };
    if pn.optionals().iter().next().is_some()
        || pn.rest().is_some()
        || pn.posts().iter().next().is_some()
        || pn.keywords().iter().next().is_some()
        || pn.keyword_rest().is_some()
        || pn.block().is_some()
    {
        return None;
    }
    Some(constant_id_str(&only.as_required_parameter_node()?.name()).to_string())
}

/// The guard with each read of the record parameter as `self`; `None`
/// when a nested block or lambda binds that name again.
fn record_as_self(mut expr: Expr, record: &str) -> Option<Expr> {
    fn swap(e: &mut Expr, record: &str) {
        if matches!(&*e.node, ExprNode::Var { name, .. } if name.as_str() == record) {
            *e.node = ExprNode::SelfRef;
            return;
        }
        // Not among a node's children, as it is not run.
        if let ExprNode::Defined { operand } = &mut *e.node {
            return swap(operand, record);
        }
        e.node.for_each_child_mut(&mut |c| swap(c, record));
    }
    if crate::lower::rebinds_local(&expr, record) {
        return None;
    }
    swap(&mut expr, record);
    Some(expr)
}

fn simple_condition_body_with<'pr>(
    params: Option<ruby_prism::Node<'pr>>,
    body: Option<ruby_prism::Node<'pr>>,
    record: Option<&str>,
) -> Option<ruby_prism::Node<'pr>> {
    if let Some(p) = params {
        let bp = p.as_block_parameters_node()?;
        if bp.parameters().is_some() || bp.locals().iter().next().is_some() {
            return None;
        }
    }
    let stmts = body?.as_statements_node()?;
    let mut it = stmts.body().iter();
    let only = it.next()?;
    if it.next().is_some() {
        return None;
    }

    struct Escapes {
        bad: bool,
        /// Names bound by nested blocks and lambdas still in scope.
        bound: Vec<String>,
    }
    impl<'pr> Escapes {
        fn push_binding(&mut self, name: &str) {
            self.bound.push(name.to_string());
        }

        fn bind_parameters(&mut self, params: Option<ruby_prism::Node<'pr>>) {
            let Some(params) = params else { return };
            if params.as_it_parameters_node().is_some() {
                self.push_binding("it");
                return;
            }
            if let Some(numbered) = params.as_numbered_parameters_node() {
                for n in 1..=numbered.maximum() {
                    self.push_binding(&format!("_{n}"));
                }
                return;
            }
            let Some(block_params) = params.as_block_parameters_node() else { return };
            // `|; tmp|` declares a local the lowered block does not
            // keep. A read of that name would emit as a bare `tmp`.
            let Some(pn) = block_params.parameters() else { return };
            let bind_list = |this: &mut Self, list: ruby_prism::NodeList<'pr>| {
                for node in list.iter() {
                    this.bind_parameter(&node);
                }
            };
            bind_list(self, pn.requireds());
            bind_list(self, pn.optionals());
            bind_list(self, pn.posts());
            bind_list(self, pn.keywords());
            if let Some(rest) = pn.rest() {
                self.bind_parameter(&rest);
            }
            if let Some(rest) = pn.keyword_rest() {
                self.bind_parameter(&rest);
            }
            if let Some(block) = super::prism_api::block_parameter(&pn) {
                if let Some(name) = block.name() {
                    self.push_binding(&constant_id_str(&name));
                }
            }
        }

        fn bind_parameter(&mut self, node: &ruby_prism::Node<'pr>) {
            let name = if let Some(param) = node.as_required_parameter_node() {
                Some(constant_id_str(&param.name()))
            } else if let Some(param) = node.as_optional_parameter_node() {
                Some(constant_id_str(&param.name()))
            } else if let Some(param) = node.as_rest_parameter_node() {
                param.name().as_ref().map(constant_id_str)
            } else if let Some(param) = node.as_required_keyword_parameter_node() {
                Some(constant_id_str(&param.name()))
            } else if let Some(param) = node.as_optional_keyword_parameter_node() {
                Some(constant_id_str(&param.name()))
            } else if let Some(param) = node.as_keyword_rest_parameter_node() {
                param.name().as_ref().map(constant_id_str)
            } else {
                None
            };
            if let Some(name) = name {
                self.push_binding(&name);
            }
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Escapes {
        fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
            let mark = self.bound.len();
            self.bind_parameters(node.parameters());
            ruby_prism::visit_block_node(self, node);
            self.bound.truncate(mark);
        }
        fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
            let mark = self.bound.len();
            self.bind_parameters(node.parameters());
            ruby_prism::visit_lambda_node(self, node);
            self.bound.truncate(mark);
        }
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            let name = constant_id_str(&node.name());
            if !self.bound.iter().any(|bound| bound == name) {
                self.bad = true;
            }
        }
        fn visit_return_node(&mut self, _: &ruby_prism::ReturnNode<'pr>) { self.bad = true; }
        fn visit_next_node(&mut self, _: &ruby_prism::NextNode<'pr>) { self.bad = true; }
        fn visit_break_node(&mut self, _: &ruby_prism::BreakNode<'pr>) { self.bad = true; }
        fn visit_redo_node(&mut self, _: &ruby_prism::RedoNode<'pr>) { self.bad = true; }
        fn visit_retry_node(&mut self, _: &ruby_prism::RetryNode<'pr>) { self.bad = true; }
        fn visit_local_variable_write_node(&mut self, _: &ruby_prism::LocalVariableWriteNode<'pr>) {
            self.bad = true;
        }
        fn visit_local_variable_operator_write_node(
            &mut self,
            _: &ruby_prism::LocalVariableOperatorWriteNode<'pr>,
        ) {
            self.bad = true;
        }
        fn visit_local_variable_or_write_node(&mut self, _: &ruby_prism::LocalVariableOrWriteNode<'pr>) {
            self.bad = true;
        }
        fn visit_local_variable_and_write_node(&mut self, _: &ruby_prism::LocalVariableAndWriteNode<'pr>) {
            self.bad = true;
        }
        fn visit_local_variable_target_node(&mut self, _: &ruby_prism::LocalVariableTargetNode<'pr>) {
            self.bad = true;
        }
        fn visit_multi_write_node(&mut self, _: &ruby_prism::MultiWriteNode<'pr>) {
            self.bad = true;
        }
    }
    let mut v = Escapes { bad: false, bound: record.map(|r| vec![r.to_string()]).unwrap_or_default() };
    ruby_prism::Visit::visit(&mut v, &only);
    if v.bad { None } else { Some(only) }
}

pub(super) fn negate_condition(cond: Expr) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(cond),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    )
}

pub(super) fn and_condition(left: Expr, right: Expr) -> Expr {
    join_conditions(crate::expr::BoolOpKind::And, left, right)
}

fn or_condition(left: Expr, right: Expr) -> Expr {
    join_conditions(crate::expr::BoolOpKind::Or, left, right)
}

fn join_conditions(op: crate::expr::BoolOpKind, left: Expr, right: Expr) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::BoolOp {
            op,
            surface: crate::expr::BoolOpSurface::Symbol,
            left,
            right,
        },
    )
}

/// One element's `scope` from a loop `define_method_loop` unrolled, the
/// key in place: `scope "small", -> { where(size: "small") }`. Its lambda
/// takes plain required parameters only (`define_method_loop::scope_ok`).
fn unrolled_scope(expr: &Expr) -> Option<crate::dialect::Scope> {
    let ExprNode::Send { args, block: None, .. } = &*expr.node else { return None };
    let [name, lambda] = args.as_slice() else { return None };
    let name = match &*name.node {
        ExprNode::Lit { value: Literal::Str { value } } => Symbol::from(value.as_str()),
        ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
        _ => return None,
    };
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*lambda.node else { return None };
    if !extra_params.is_empty() {
        return None;
    }
    let params = params.iter().map(|p| crate::dialect::Param::positional(p.clone())).collect();
    Some(crate::dialect::Scope { name, params, body: body.clone() })
}

fn unrolled_validations(expr: &Expr) -> Option<Vec<crate::dialect::Validation>> {
    use crate::dialect::{Validation, ValidationRule};
    let ExprNode::Send { args, block: None, .. } = &*expr.node else { return None };
    let (opts, attr_args) = args.split_last()?;
    let ExprNode::Hash { entries, .. } = &*opts.node else { return None };
    if attr_args.is_empty() {
        return None;
    }
    let mut attrs = Vec::with_capacity(attr_args.len());
    for arg in attr_args {
        let attr = match &*arg.node {
            ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
            ExprNode::Lit { value: Literal::Str { value } } => Symbol::from(value.as_str()),
            _ => return None,
        };
        attrs.push(attr);
    }
    let lit_str_or_sym = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let lit_bool = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Bool { value } } => Some(*value),
        _ => None,
    };
    let cond_expr = |e: &Expr| -> Option<Expr> {
        match &*e.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(Expr::new(
                e.span,
                ExprNode::Send {
                    recv: None,
                    method: value.clone(),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                },
            )),
            ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. }
                if params.is_empty() && extra_params.is_empty() =>
            {
                Some(body.clone())
            }
            _ => None,
        }
    };
    let mut rules: Vec<ValidationRule> = Vec::new();
    let mut if_cond: Option<Expr> = None;
    let mut unless_cond: Option<Expr> = None;
    let mut message: Option<String> = None;
    for (k, v) in entries {
        let key = lit_str_or_sym(k)?;
        match key.as_str() {
            "presence" => {
                if lit_bool(v) == Some(true) {
                    rules.push(ValidationRule::Presence);
                } else if lit_bool(v) == Some(false) {
                    // no-op
                } else {
                    return None;
                }
            }
            "absence" => {
                if lit_bool(v) == Some(true) {
                    rules.push(ValidationRule::Absence);
                } else if lit_bool(v) == Some(false) {
                    // no-op
                } else {
                    return None;
                }
            }
            "if" => {
                let c = cond_expr(v)?;
                if_cond = and_guard(if_cond, Some(c));
            }
            "unless" => {
                let c = cond_expr(v)?;
                unless_cond = and_guard(unless_cond, Some(c));
            }
            "message" => {
                let ExprNode::Lit { value: Literal::Str { value } } = &*v.node else { return None };
                message = Some(value.clone());
            }
            _ => return None,
        }
    }
    if rules.is_empty() {
        return Some(Vec::new());
    }
    Some(
        attrs
            .into_iter()
            .map(|attribute| Validation {
                prepend: false,
                attribute,
                rules: rules.clone(),
                if_cond: if_cond.clone(),
                unless_cond: unless_cond.clone(),
                message: message.clone(),
                message_key: None,
                message_translation: None,
                message_proc: None,
                strict: None,
            })
            .collect(),
    )
}

fn unrolled_association(expr: &Expr, owner: &ClassId) -> Option<crate::dialect::Association> {
    use crate::dialect::{Association, Dependent, Touch};
    let ExprNode::Send { method, args, block: None, .. } = &*expr.node else { return None };
    let name_str = match &*args.first()?.node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
        ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
        _ => return None,
    };
    let name = Symbol::from(name_str.as_str());
    let mut class_name: Option<String> = None;
    let mut foreign_key: Option<String> = None;
    let mut foreign_key_explicit = false;
    let mut optional: Option<bool> = None;
    let mut polymorphic: Option<bool> = None;
    let mut foreign_type: Option<Symbol> = None;
    let mut dependent: Option<Dependent> = None;
    let mut through: Option<String> = None;
    let mut source: Option<String> = None;
    let mut source_type: Option<String> = None;
    let mut as_interface: Option<String> = None;
    let mut primary_key: Option<String> = None;
    let mut inverse_of: Option<String> = None;
    let mut autosave: Option<bool> = None;
    let mut validate: Option<bool> = None;
    let mut touch: Option<Touch> = None;
    let mut counter_cache: Option<crate::dialect::CounterCache> = None;
    let lit_str_or_sym = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let lit_bool = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Bool { value } } => Some(*value),
        _ => None,
    };
    for arg in &args[1..] {
        let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
        for (k, v) in entries {
            let key = lit_str_or_sym(k)?;
            match key.as_str() {
                "class_name" => class_name = Some(lit_str_or_sym(v)?),
                "foreign_key" => {
                    foreign_key = Some(lit_str_or_sym(v)?);
                    foreign_key_explicit = true;
                }
                "optional" => optional = Some(lit_bool(v)?),
                "required" => optional = Some(!lit_bool(v)?),
                "polymorphic" => polymorphic = Some(lit_bool(v)?),
                "foreign_type" if method.as_str() == "belongs_to" => foreign_type = Some(Symbol::from(lit_str_or_sym(v)?.as_str())),
                "dependent" => {
                    dependent = match lit_str_or_sym(v)?.as_str() {
                        "destroy" => Some(Dependent::Destroy),
                        "destroy_async" => Some(Dependent::DestroyAsync),
                        "delete" => Some(Dependent::Delete),
                        "delete_all" => Some(Dependent::DeleteAll),
                        "nullify" => Some(Dependent::Nullify),
                        "restrict_with_exception" => Some(Dependent::RestrictWithException),
                        "restrict_with_error" => Some(Dependent::RestrictWithError),
                        _ => return None,
                    };
                }
                "through" => through = Some(lit_str_or_sym(v)?),
                "source" => source = Some(lit_str_or_sym(v)?),
                "source_type" => source_type = Some(lit_str_or_sym(v)?),
                "as" => as_interface = Some(lit_str_or_sym(v)?),
                "primary_key" => primary_key = Some(lit_str_or_sym(v)?),
                "inverse_of" => {
                    if lit_bool(v) == Some(false) {
                        inverse_of = None;
                    } else {
                        inverse_of = Some(lit_str_or_sym(v)?);
                    }
                }
                "autosave" => autosave = Some(lit_bool(v)?),
                "validate" => validate = Some(lit_bool(v)?),
                "touch" => {
                    touch = if lit_bool(v) == Some(true) {
                        Some(Touch::UpdatedAt)
                    } else if lit_bool(v) == Some(false) {
                        None
                    } else {
                        Some(Touch::Column(Symbol::from(lit_str_or_sym(v)?.as_str())))
                    };
                }
                "counter_cache" if method.as_str() == "belongs_to" => {
                    counter_cache = if lit_bool(v) == Some(true) {
                        Some(crate::dialect::CounterCache::Default)
                    } else if lit_bool(v) == Some(false) {
                        None
                    } else {
                        Some(crate::dialect::CounterCache::Column(Symbol::from(lit_str_or_sym(v)?.as_str())))
                    };
                }
                _ => return None,
            }
        }
    }
    let owner_snake = snake_case(owner.0.as_str().rsplit("::").next().unwrap_or(owner.0.as_str()));
    let class_explicit = class_name.is_some() || source_type.is_some();
    let source_name = source.as_deref().map(Symbol::from);
    match method.as_str() {
        "belongs_to" => Some(Association::BelongsTo {
            name,
            target: class_name
                .map(|s| ClassId(Symbol::from(s.as_str())))
                .unwrap_or_else(|| ClassId(Symbol::from(camelize(name_str.as_str())))),
            foreign_key: foreign_key
                .map(|s| Symbol::from(s.as_str()))
                .unwrap_or_else(|| Symbol::from(format!("{name_str}_id"))),
            foreign_key_explicit,
            optional: optional.unwrap_or(false),
            optional_unwritten: optional.is_none(),
            polymorphic: polymorphic.unwrap_or(false),
            polymorphic_targets: Vec::new(),
            default: None,
            touch,
            counter_cache,
            foreign_type,
            primary_key: primary_key.as_deref().map(Symbol::from),
            scope: None,
        }),
        "has_one" => Some(Association::HasOne {
            name,
            target: class_name
                .map(|s| ClassId(Symbol::from(s.as_str())))
                .or_else(|| source_type.map(|s| ClassId(Symbol::from(s.as_str()))))
                .or_else(|| source.map(|s| ClassId(Symbol::from(camelize(s.as_str())))))
                .unwrap_or_else(|| ClassId(Symbol::from(camelize(name_str.as_str())))),
            foreign_key: foreign_key
                .map(|s| Symbol::from(s.as_str()))
                .unwrap_or_else(|| match &as_interface {
                    Some(intf) => Symbol::from(format!("{intf}_id")),
                    None => Symbol::from(format!("{owner_snake}_id")),
                }),
            foreign_key_explicit,
            dependent: dependent.unwrap_or_default(),
            through: through.map(|s| Symbol::from(s.as_str())),
            source: source_name,
            class_explicit,
            as_interface: as_interface.as_deref().map(Symbol::from),
            scope: None,
            autosave: autosave.unwrap_or(false),
            validate: validate.unwrap_or(false),
            unvalidated: validate == Some(false),
            primary_key: primary_key.as_deref().map(Symbol::from),
            inverse_of: inverse_of.as_deref().map(Symbol::from),
        }),
        "has_many" => Some(Association::HasMany {
            name,
            target: class_name
                .map(|s| ClassId(Symbol::from(s.as_str())))
                .or_else(|| source_type.map(|s| ClassId(Symbol::from(s.as_str()))))
                .or_else(|| source.map(|s| ClassId(Symbol::from(singularize_camelize(s.as_str())))))
                .unwrap_or_else(|| ClassId(Symbol::from(singularize_camelize(name_str.as_str())))),
            foreign_key: foreign_key
                .map(|s| Symbol::from(s.as_str()))
                .unwrap_or_else(|| match &as_interface {
                    Some(intf) => Symbol::from(format!("{intf}_id")),
                    None => Symbol::from(format!("{owner_snake}_id")),
                }),
            foreign_key_explicit,
            through: through.map(|s| Symbol::from(s.as_str())),
            source: source_name,
            class_explicit,
            dependent: dependent.unwrap_or_default(),
            as_interface: as_interface.as_deref().map(Symbol::from),
            scope: None,
            primary_key: primary_key.as_deref().map(Symbol::from),
            inverse_of: inverse_of.as_deref().map(Symbol::from),
            extension: Vec::new(),
            callbacks: Vec::new(),
        }),
        _ => None,
    }
}

fn parse_scope(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
) -> IngestResult<Option<crate::dialect::Scope>> {
    use crate::dialect::Scope;

    let Some(args) = call.arguments() else { return Ok(None) };
    let all_args = args.arguments();
    let mut iter = all_args.iter();

    let Some(name_node) = iter.next() else { return Ok(None) };
    let Some(name_str) = symbol_value(&name_node) else { return Ok(None) };
    let name = Symbol::from(name_str.as_str());

    let Some(body_node) = iter.next() else { return Ok(None) };
    // `scope :for_tools, (lambda do |tools| … end)` — Procore wraps the
    // spelled-out form in its own parens (`reports/app/models/
    // report.rb`'s `for_tools`, `for_data_sets`, `shared`). The parens
    // are surface-only (same treatment `ingest_expr` gives them
    // generally); unwrapping to the single inner statement is what
    // lets the `lambda`/`proc`/`->` checks below see the call or
    // lambda node they expect instead of a `ParenthesesNode`.
    let body_node = unwrap_parenthesized_single_statement(body_node);
    // A scope body is a lambda in one of two spellings: the arrow form
    // `->(x) { ... }` (a LambdaNode) or the spelled-out `lambda { |x| … }`
    // / `proc { |x| … }` (a receiverless CallNode whose block carries the
    // same parameters + body — Mastodon's multi-line scopes use this).
    let (param_node, lambda_body) = if let Some(lambda) = body_node.as_lambda_node() {
        (lambda.parameters(), lambda.body())
    } else if let Some((params, body)) = spelled_lambda_parts(&body_node) {
        (params, body)
    } else {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "scope :{name} body must be a lambda (`-> {{ ... }}` or `lambda {{ ... }}`)"
            ),
        });
    };

    // Lambda parameters: required (`->(user)`), optional-with-default
    // (`->(user = nil)`), and keywords (`->(user, unmerged: true)` —
    // lobsters' base/recent scopes). Defaults are carried so the
    // lowered class method reproduces the signature; the lowerer
    // inserts the trailing relation parameter before any keywords.
    // Block/splat scope params still fall through unrecorded.
    let mut params: Vec<crate::dialect::Param> = Vec::new();
    if let Some(pn) = param_node
        .and_then(|p| p.as_block_parameters_node().and_then(|bpn| bpn.parameters()))
    {
        for req in pn.requireds().iter() {
            if let Some(rp) = req.as_required_parameter_node() {
                params.push(crate::dialect::Param::positional(Symbol::from(
                    constant_id_str(&rp.name()),
                )));
            }
        }
        for opt in pn.optionals().iter() {
            if let Some(op) = opt.as_optional_parameter_node() {
                let default = ingest_expr(&op.value(), file)?;
                params.push(crate::dialect::Param::with_default(
                    Symbol::from(constant_id_str(&op.name())),
                    default,
                ));
            }
        }
        // A required parameter after the optional ones (`->(col = "price",
        // op = ">=", amount)`, Prism's `posts`) binds the LAST argument.
        // The class method this scope becomes has no slot for it (the
        // relation parameter follows the optionals), and dropping it left
        // the body reading an unbound name while the caller's last
        // argument landed in an optional. Refuse rather than mis-bind.
        if pn.posts().iter().next().is_some() {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!(
                    "scope :{name}: a required parameter after optional ones is not supported"
                ),
            });
        }
        for kw in pn.keywords().iter() {
            if let Some(okw) = kw.as_optional_keyword_parameter_node() {
                let default = ingest_expr(&okw.value(), file)?;
                params.push(crate::dialect::Param::keyword(
                    Symbol::from(constant_id_str(&okw.name())),
                    Some(default),
                ));
            } else if let Some(rkw) = kw.as_required_keyword_parameter_node() {
                params.push(crate::dialect::Param::keyword(
                    Symbol::from(constant_id_str(&rkw.name())),
                    None,
                ));
            }
        }
    }

    let mut body = match lambda_body {
        Some(b) => ingest_expr(&b, file)?,
        None => Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![] }),
    };
    // The body becomes a class method, where the lambda's own `next v`
    // (its early return) is `return v`; `next` in a def does not parse.
    // Rails runs the body as `instance_exec(*args, &body) || self`
    // (`ActiveRecord::Relation#_exec_scope`), so a falsy `next` answers
    // the relation: a bare `next`, `next nil` or `next false` returns
    // `all`, and any other value `v` returns `v || all` unless it is
    // `all` or `none` itself. A longer chain can still be falsy
    // (`where(x).presence`, `find_by(x)`, a helper returning nil).
    super::sql_functions::next_to_return_with(&mut body, &scope_next_value);
    scope_tail_to_relation(&mut body);

    Ok(Some(Scope { name, params, body }))
}

/// The same `|| self` for a body that ends in a branch with no value:
/// `scope :sung_by, ->(name) { where(singer: name) if name }` answers the
/// relation when no name is given, not nil. Only a tail that is written
/// (or left out, as by a modifier `if`) as nil or false is replaced.
pub(crate) fn scope_tail_to_relation(body: &mut Expr) {
    let span = body.span;
    match &mut *body.node {
        ExprNode::Lit { value: crate::expr::Literal::Nil | crate::expr::Literal::Bool { value: false } } => {
            *body = scope_next_value(None, span);
        }
        ExprNode::Seq { exprs } => match exprs.last_mut() {
            Some(last) => scope_tail_to_relation(last),
            None => *body = scope_next_value(None, span),
        },
        ExprNode::If { then_branch, else_branch, .. } => {
            scope_tail_to_relation(then_branch);
            scope_tail_to_relation(else_branch);
        }
        _ => {}
    }
}

/// The value a scope body's `next` returns from the class method it
/// becomes; see `parse_scope`.
fn scope_next_value(value: Option<Expr>, span: Span) -> Expr {
    let all = || {
        Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: Symbol::from("all"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        )
    };
    let Some(value) = value else { return all() };
    if matches!(
        &*value.node,
        ExprNode::Lit { value: crate::expr::Literal::Nil | crate::expr::Literal::Bool { value: false } }
    ) {
        return all();
    }
    if is_all_or_none(&value) {
        return value;
    }
    Expr::new(
        span,
        ExprNode::BoolOp {
            op: crate::expr::BoolOpKind::Or,
            surface: crate::expr::BoolOpSurface::Symbol,
            left: value,
            right: all(),
        },
    )
}

/// A receiverless `all` or `none`: a relation, so `|| all` after it
/// is dead.
fn is_all_or_none(e: &Expr) -> bool {
    matches!(
        &*e.node,
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if args.is_empty() && matches!(method.as_str(), "all" | "none")
    )
}

/// `(expr)` around a single statement — surface-only parens, same as
/// the ones `ingest_expr`'s own `ParenthesesNode` arm strips. Only
/// unwraps when there's exactly one statement inside: `(a; b)`'s two
/// void statements aren't a lambda in disguise, so those are left
/// alone and fail the caller's lambda check same as before.
fn unwrap_parenthesized_single_statement(node: Node<'_>) -> Node<'_> {
    let Some(paren) = node.as_parentheses_node() else { return node };
    let Some(inner) = paren.body() else { return node };
    let mut stmts = flatten_statements(inner);
    if stmts.len() == 1 {
        stmts.pop().unwrap()
    } else {
        node
    }
}

/// `lambda { |x| … }` / `proc { |x| … }` — a receiverless call whose
/// braces-block carries the parameters and body. Returns the same
/// `(parameters, body)` pair a `LambdaNode` exposes so `parse_scope`
/// treats both spellings identically. `None` for anything else
/// (including block-pass `lambda(&blk)`, which has no BlockNode).
fn spelled_lambda_parts<'a>(
    node: &Node<'a>,
) -> Option<(Option<Node<'a>>, Option<Node<'a>>)> {
    let call = node.as_call_node()?;
    if call.receiver().is_some() {
        return None;
    }
    if !matches!(constant_id_str(&call.name()), "lambda" | "proc") {
        return None;
    }
    let block = call.block()?.as_block_node()?;
    Some((block.parameters(), block.body()))
}

/// `where(…).order(…)`: sends down to one with no receiver, the shape an
/// association reader grafts onto its query.
pub(super) fn is_implicit_call_chain(e: &crate::expr::Expr) -> bool {
    match &*e.node {
        crate::expr::ExprNode::Send { recv: None, .. } => true,
        crate::expr::ExprNode::Send { recv: Some(inner), .. } => is_implicit_call_chain(inner),
        _ => false,
    }
}

/// The handlers of an association callback option: method names, and two-parameter lambdas that read nothing of the class.
fn callback_handlers(value: &ruby_prism::Node<'_>, file: &str) -> Option<Vec<crate::dialect::AssociationCallbackHandler>> {
    use crate::dialect::AssociationCallbackHandler as Handler;
    let one = |node: &ruby_prism::Node<'_>| -> Option<Handler> {
        if let Some(name) = symbol_value(node) {
            return Some(Handler::Method(Symbol::from(name.as_str())));
        }
        let lambda = node.as_lambda_node()?;
        let params = lambda.parameters()?.as_block_parameters_node()?.parameters()?;
        let names: Vec<String> = params
            .requireds()
            .iter()
            .filter_map(|p| p.as_required_parameter_node().map(|p| String::from_utf8_lossy(p.name().as_slice()).into_owned()))
            .collect();
        let [owner, record] = names.as_slice() else { return None };
        if params.requireds().iter().count() != 2 || params.optionals().iter().count() != 0 || params.rest().is_some()
            || params.posts().iter().count() != 0 || params.keywords().iter().count() != 0 || params.keyword_rest().is_some() || params.block().is_some()
        {
            return None;
        }
        let body = lambda.body()?;
        let read = ingest_expr(&body, file).ok()?;
        // Rails calls it with the class as `self`, which a method of the owner's is not.
        if reads_self(&read) {
            return None;
        }
        // Nor what a method cannot see: a local of the class body, read or written.
        let mut bound = LocalTables(names.iter().cloned().collect());
        ruby_prism::Visit::visit_lambda_node(&mut bound, &lambda);
        let mut used = Vec::new();
        local_names(&read, &mut used);
        if used.iter().any(|name| !bound.0.contains(name)) {
            return None;
        }
        Some(Handler::Proc { owner: owner.clone(), record: record.clone(), body: String::from_utf8_lossy(body.location().as_slice()).into_owned() })
    };
    match value.as_array_node() {
        Some(list) => list.elements().iter().map(|node| one(&node)).collect(),
        None => one(value).map(|handler| vec![handler]),
    }
}

/// The locals a lambda and the blocks in it introduce.
struct LocalTables(std::collections::BTreeSet<String>);

impl<'pr> ruby_prism::Visit<'pr> for LocalTables {
    fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
        self.0.extend(node.locals().iter().map(|l| constant_id_str(&l).to_string()));
        ruby_prism::visit_lambda_node(self, node);
    }
    fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
        self.0.extend(node.locals().iter().map(|l| constant_id_str(&l).to_string()));
        ruby_prism::visit_block_node(self, node);
    }
}

fn local_names(e: &Expr, used: &mut Vec<String>) {
    use crate::expr::{ExprNode, LValue};
    if let ExprNode::Var { name, .. } | ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } = &*e.node {
        used.push(name.as_str().to_string());
    }
    e.node.for_each_child(&mut |c| local_names(c, used));
}

fn reads_self(e: &Expr) -> bool {
    use crate::expr::ExprNode;
    if matches!(
        &*e.node,
        ExprNode::SelfRef
            | ExprNode::Ivar { .. }
            | ExprNode::Send { recv: None, .. }
            | ExprNode::Return { .. }
            | ExprNode::Next { .. }
            | ExprNode::Break { .. }
            | ExprNode::MultiAssign { .. }
            | ExprNode::Assign { target: crate::expr::LValue::Ivar { .. }, .. }
            | ExprNode::OpAssign { target: crate::expr::LValue::Ivar { .. }, .. }
    ) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || reads_self(c));
    found
}

fn parse_association(
    call: &ruby_prism::CallNode<'_>,
    owner: &ClassId,
    method: &str,
    file: &str,
    class_consts: &ClassConsts,
) -> Option<crate::dialect::Association> {
    use super::util::{bool_value, string_value};
    use crate::dialect::{Association, Dependent};

    let args = call.arguments()?;
    let all_args = args.arguments();
    let mut iter = all_args.iter();
    let first = iter.next()?;
    let name_str = symbol_value(&first).or_else(|| {
        match class_consts.scalar_at(&first, call.location().start_offset()) {
            Some(Literal::Sym { value }) => Some(value.as_str().to_string()),
            Some(Literal::Str { value }) => Some(value),
            _ => None,
        }
    })?;
    let name = Symbol::from(name_str.as_str());

    let mut callbacks: Vec<crate::dialect::AssociationCallback> = Vec::new();
    let mut class_name: Option<String> = None;
    let mut foreign_key: Option<String> = None;
    let mut primary_key: Option<String> = None;
    let mut through: Option<String> = None;
    let mut source: Option<String> = None;
    let mut source_type: Option<String> = None;
    let mut dependent: Option<Dependent> = None;
    let mut optional: Option<bool> = None;
    let mut required: Option<bool> = None;
    let mut join_table: Option<String> = None;
    let mut association_foreign_key: Option<String> = None;
    let mut scope: Option<crate::expr::Expr> = None;
    let mut polymorphic: Option<bool> = None;
    let mut foreign_type: Option<Symbol> = None;
    let mut as_interface: Option<String> = None;
    let mut belongs_to_default: Option<crate::expr::Expr> = None;
    let mut touch: Option<crate::dialect::Touch> = None;
    let mut counter_cache: Option<crate::dialect::CounterCache> = None;
    let mut autosave: Option<bool> = None;
    let mut validate: Option<bool> = None;
    let mut inverse_of: Option<String> = None;

    for arg in iter {
        // Positional lambda between name and kwargs — the association
        // scope (`has_many :x, -> { where(...) }, through: :y`).
        // Recorded as its raw body Expr; the reader synthesis grafts it
        // onto the relation seed. A lambda that takes the owner, through a
        // parameter of any kind (`->(owner)`, `->(owner = nil)`, `-> { it }`),
        // is skipped, and reported: the owner isn't threaded, so its
        // body would read an unbound name.
        //
        // The readers graft the body onto their query as a chain of calls
        // on the implicit receiver (`where(…).order(…)`). Any other body
        // (`-> { where(active: true) if flag }`, two statements) is dropped
        // there, so it is reported here.
        if let Some(lambda) = arg.as_lambda_node() {
            // Every macro passes through here (`scope :x, ->(k) { … }`
            // too); only an association's lambda is its scope.
            let association =
                matches!(method, "belongs_to" | "has_one" | "has_many" | "has_and_belongs_to_many");
            if scope.is_none() {
                let param_free = match lambda.parameters() {
                    None => true,
                    Some(p) => p.as_block_parameters_node().is_some_and(|b| b.parameters().is_none()),
                };
                let unapplied = |shape: String, reason: &str| {
                    let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(
                        super::util::node_span(&arg, file),
                        None,
                        shape,
                        reason,
                    );
                    diagnostic.severity = crate::diagnostic::Severity::Warning;
                    super::prism::push(diagnostic);
                };
                if param_free {
                    scope = lambda.body().and_then(|b| ingest_expr(&b, file).ok());
                    if association && scope.as_ref().is_some_and(|body| !is_implicit_call_chain(body)) {
                        // The body stays, so the analyzer still checks it
                        // (an unsupported construct in it is an error).
                        unapplied(
                            format!("{method} :{name_str}, -> {{ ... }}"),
                            "an association scope that isn't a chain of query calls is not applied, so its reads skip the scope's conditions",
                        );
                    }
                } else if association {
                    unapplied(
                        format!("{method} :{name_str}, ->(owner) {{ ... }}"),
                        "an association scope that takes the owner is not applied, so its reads skip the scope's conditions",
                    );
                }
            }
            continue;
        }
        let Some(kh) = arg.as_keyword_hash_node() else { continue };
        for el in kh.elements().iter() {
            let Some(assoc) = el.as_assoc_node() else { continue };
            let Some(key) = symbol_value(&assoc.key()) else { continue };
            let value = assoc.value();
            match key.as_str() {
                // `"::Portal"` keeps its root until `resolve_namespaced_targets`, which looks nowhere else for it.
                "class_name" => {
                    class_name = string_value(&value).or_else(|| symbol_value(&value));
                    // `class_name: Doorkeeper.config.access_token_class.to_s`: what the initializers leave it naming, once known.
                    if class_name.is_none()
                        && let Ok(expr) = ingest_expr(&value, file)
                    {
                        let span = Span {
                            file: super::sources::file_id(file),
                            start: call.location().start_offset() as u32,
                            end: call.location().end_offset() as u32,
                        };
                        super::configured_superclass::defer_class_name(span, expr);
                    }
                }
                "foreign_key" => {
                    foreign_key = string_value(&value).or_else(|| symbol_value(&value))
                }
                "primary_key" => {
                    primary_key = string_value(&value).or_else(|| symbol_value(&value))
                }
                "through" => through = symbol_or_string_value(&value),
                // A name only: `inverse_of: false` (or `nil`) derives nothing.
                "inverse_of" => inverse_of = symbol_value(&value).or_else(|| string_value(&value)),
                "source" => source = symbol_or_string_value(&value),
                "source_type" => source_type = string_value(&value).map(|s| s.trim_start_matches("::").to_string()),
                "dependent" => {
                    dependent = symbol_value(&value).and_then(|s| dependent_from_sym(&s))
                }
                // Rails reads `optional:` for its truth: a lambda or a
                // Symbol is optional, whatever it would return. Only a
                // `false` or `nil` literal, parenthesized or not, keeps
                // the association required.
                "optional" => {
                    let value = single_parenthesized(&value).unwrap_or(value);
                    optional = Some(bool_value(&value).unwrap_or_else(|| value.as_nil_node().is_none()))
                }
                // `touch: true` / `touch: :last_message_at`. A `false`
                // is Rails' explicit opt-out and reads as no touch,
                // which is what `None` already means.
                "touch" => {
                    touch = match bool_value(&value) {
                        Some(true) => Some(crate::dialect::Touch::UpdatedAt),
                        Some(false) => None,
                        None => symbol_value(&value)
                            .map(|s| crate::dialect::Touch::Column(Symbol::from(s.as_str()))),
                    }
                }
                "counter_cache" if method == "belongs_to" && (bool_value(&value).is_some() || symbol_value(&value).is_some() || string_value(&value).is_some()) => {
                    counter_cache = match bool_value(&value) {
                        Some(true) => Some(crate::dialect::CounterCache::Default),
                        Some(false) => None,
                        None => symbol_value(&value)
                            .or_else(|| string_value(&value))
                            .map(|s| crate::dialect::CounterCache::Column(Symbol::from(s.as_str()))),
                    };
                }
                "join_table" => join_table = string_value(&value),
                "association_foreign_key" => association_foreign_key = string_value(&value).or_else(|| symbol_value(&value)),
                "polymorphic" => polymorphic = bool_value(&value),
                "foreign_type" if method == "belongs_to" && (symbol_value(&value).is_some() || string_value(&value).is_some()) => {
                    foreign_type = symbol_value(&value).or_else(|| string_value(&value)).map(|s| Symbol::from(s.as_str()));
                }
                // Not a warning, as for the options below: the rows of another type column are not this association's.
                "foreign_type" => {
                    let span = Span {
                        file: super::sources::file_id(file),
                        start: el.location().start_offset() as u32,
                        end: el.location().end_offset() as u32,
                    };
                    super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                        span,
                        None,
                        format!("{method} :{name_str}, foreign_type:"),
                        "the type column of this association is not modelled",
                    ));
                }
                "as" => as_interface = symbol_or_string_value(&value),
                "autosave" => autosave = bool_value(&value),
                // A has_one's `validate: true` (`HasOne::validate`); any
                // other association's `validate:` stays reported below.
                "validate" if method == "has_one" && bool_value(&value).is_some() => validate = bool_value(&value),
                // `default: -> { Current.user }` — the lambda BODY, not
                // the lambda. Rails calls it with `instance_exec`, so
                // the body is already written against the record; a
                // param-taking form would need the record threaded and
                // nothing in the corpus writes one.
                "default" => {
                    belongs_to_default = value
                        .as_lambda_node()
                        .filter(|l| {
                            l.parameters()
                                .and_then(|p| p.as_block_parameters_node().and_then(|b| b.parameters()))
                                .map(|pn| pn.requireds().iter().next().is_none())
                                .unwrap_or(true)
                        })
                        .and_then(|l| l.body())
                        .and_then(|b| ingest_expr(&b, file).ok());
                }
                "required" if method == "belongs_to" && class_consts.truthiness(&value).is_some() => {
                    required = class_consts.truthiness(&value);
                }
                // Not reported here: only the ruby family runs them, so the target decides (`has_many_hold`).
                "before_add" | "after_add" | "before_remove" | "after_remove" if method == "has_many" => {
                    callbacks.retain(|earlier| earlier.kind.as_str() != key);
                    callbacks.push(crate::dialect::AssociationCallback {
                        kind: Symbol::from(key.as_str()),
                        handlers: callback_handlers(&value, file),
                        span: Span {
                            file: super::sources::file_id(file),
                            start: el.location().start_offset() as u32,
                            end: el.location().end_offset() as u32,
                        },
                    });
                }
                // Options that change what Rails does and that nothing here
                // models: reported rather than dropped silently.
                "index_errors" | "counter_cache" | "validate" | "required" | "before_add" | "after_add"
                | "before_remove" | "after_remove" | "ensuring_owner_was" => {
                    let span = Span {
                        file: super::sources::file_id(file),
                        start: el.location().start_offset() as u32,
                        end: el.location().end_offset() as u32,
                    };
                    let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(
                        span,
                        None,
                        format!("{method} :{name_str}, {key}:"),
                        "this association option is not modelled and is ignored",
                    );
                    diagnostic.severity = crate::diagnostic::Severity::Warning;
                    super::prism::push(diagnostic);
                }
                _ => {}
            }
        }
    }

    let foreign_key_explicit = foreign_key.is_some();

    // Rails `foreign_key` demodulizes: `Billing::Invoice` → `invoice_id`.
    let owner_snake = snake_case(crate::naming::demodulize(owner.0.as_str()));

    // Association-extension block: `has_many :memberships do def
    // grant_to(users) … end end`. Only `def`s are collected — a block
    // body that does anything else is not an extension module and is
    // left where it is rather than half-read.
    let extension: Vec<crate::dialect::MethodDef> = call
        .block()
        .and_then(|b| b.as_block_node())
        .and_then(|b| b.body())
        .and_then(|b| b.as_statements_node())
        .map(|stmts| {
            stmts
                .body()
                .iter()
                .filter_map(|s| s.as_def_node())
                .filter_map(|d| ingest_method(&d, file).ok())
                .collect()
        })
        .unwrap_or_default();

    // Rails takes the class of a `through:` association from its source
    // association when no `class_name:` or `source_type:` names it.
    // Ingest reads one model at a time, so app assembly does the
    // lookup (`resolve_through_targets`).
    let class_explicit = class_name.is_some() || source_type.is_some();
    let source_name = source.as_deref().map(Symbol::from);

    match method {
        "has_many" => Some(Association::HasMany {
            name: name.clone(),
            extension,
            callbacks,
            // `source:` names the association on the `through:` model
            // that supplies the rows (`has_many :upvoted_stories,
            // through: :votes, source: :story` → Story, not the
            // assoc-name-derived "UpvotedStory" phantom). class_name
            // still wins when both are given, per Rails.
            //
            // SINGULARIZED, because the source association can be a
            // has_many and then its name is PLURAL: campfire's
            // `has_many :reachable_messages, through: :rooms, source:
            // :messages` means Room#messages, so the class is Message.
            // Camelizing alone produced a `Messages` phantom — and
            // campfire has a `Messages::` controller MODULE by that
            // name, so the reader resolved to it and failed at the
            // `where` instead of at the missing constant. Singular
            // sources are unaffected (Rails' inflector answers
            // "story" for "story"), which is every other corpus use.
            //
            // `source_type:` disambiguates a *polymorphic* source
            // reflection, naming the concrete class directly
            // (`has_many :comment_references, through: :mod_mail_references,
            // source: :reference, source_type: "Comment"` → Comment). It
            // takes precedence over the camelized `source` name, which
            // would otherwise be the polymorphic association name
            // ("Reference") — a phantom class. Already CamelCase, so no
            // transform.
            //
            // The camelized name is only a first guess for a `through:`
            // association: `resolve_through_targets` replaces it with
            // the class of the source association once every model is
            // ingested (`source: :remarks` on `has_many :remarks,
            // class_name: "Comment"` → Comment, not Remark).
            target: class_name
                .map(|s| ClassId(Symbol::from(s.as_str())))
                .or_else(|| source_type.map(|s| ClassId(Symbol::from(s.as_str()))))
                .or_else(|| source.map(|s| ClassId(Symbol::from(singularize_camelize(s.as_str())))))
                .unwrap_or_else(|| ClassId(Symbol::from(singularize_camelize(name_str.as_str())))),
            // `as: :notifiable` — the rows point back through the
            // interface columns, not an owner-named key.
            foreign_key: foreign_key
                .map(|s| Symbol::from(s.as_str()))
                .unwrap_or_else(|| match &as_interface {
                    Some(intf) => Symbol::from(format!("{intf}_id")),
                    None => Symbol::from(format!("{owner_snake}_id")),
                }),
            foreign_key_explicit,
            through: through.map(|s| Symbol::from(s.as_str())),
            source: source_name,
            class_explicit,
            dependent: dependent.unwrap_or_default(),
            as_interface: as_interface.as_deref().map(Symbol::from),
            scope,
            primary_key: primary_key.as_deref().map(Symbol::from),
            inverse_of: inverse_of.as_deref().map(Symbol::from),
        }),
        "has_one" => Some(Association::HasOne {
            name: name.clone(),
            // As for has_many: a `through:` one's class comes from its
            // source association (`resolve_through_targets`).
            target: class_name
                .map(|s| ClassId(Symbol::from(s.as_str())))
                .or_else(|| source_type.map(|s| ClassId(Symbol::from(s.as_str()))))
                .or_else(|| source.map(|s| ClassId(Symbol::from(camelize(s.as_str())))))
                .unwrap_or_else(|| ClassId(Symbol::from(camelize(name_str.as_str())))),
            foreign_key: foreign_key
                .map(|s| Symbol::from(s.as_str()))
                .unwrap_or_else(|| match &as_interface {
                    Some(intf) => Symbol::from(format!("{intf}_id")),
                    None => Symbol::from(format!("{owner_snake}_id")),
                }),
            foreign_key_explicit,
            dependent: dependent.unwrap_or_default(),
            through: through.map(|s| Symbol::from(s.as_str())),
            source: source_name,
            class_explicit,
            as_interface: as_interface.as_deref().map(Symbol::from),
            scope,
            autosave: autosave.unwrap_or(false),
            validate: validate.unwrap_or(false),
            unvalidated: validate == Some(false),
            primary_key: primary_key.as_deref().map(Symbol::from),
            inverse_of: inverse_of.as_deref().map(Symbol::from),
        }),
        "belongs_to" => Some(Association::BelongsTo {
            name: name.clone(),
            target: class_name
                .map(|s| ClassId(Symbol::from(s.as_str())))
                .unwrap_or_else(|| ClassId(Symbol::from(camelize(name_str.as_str())))),
            foreign_key: foreign_key
                .map(|s| Symbol::from(s.as_str()))
                .unwrap_or_else(|| Symbol::from(format!("{name_str}_id"))),
            foreign_key_explicit,
            // `required:` replaces an `optional:` beside it, whichever is written first.
            optional: required.map(|r| !r).or(optional).unwrap_or(false),
            optional_unwritten: required.or(optional).is_none(),
            polymorphic: polymorphic.unwrap_or(false),
            // Filled by `resolve_polymorphic_targets` once every
            // model's inverse `as:` declarations are ingested.
            polymorphic_targets: Vec::new(),
            default: belongs_to_default,
            touch,
            counter_cache,
            foreign_type,
            primary_key: primary_key.as_deref().map(Symbol::from),
            scope,
        }),
        "has_and_belongs_to_many" => Some(Association::HasAndBelongsToMany {
            name: name.clone(),
            target: class_name
                .map(|s| ClassId(Symbol::from(s.as_str())))
                .unwrap_or_else(|| ClassId(Symbol::from(singularize_camelize(name_str.as_str())))),
            join_table: join_table
                .map(|s| Symbol::from(s.as_str()))
                .unwrap_or_else(|| Symbol::from(default_habtm_table(owner, name_str.as_str()))),
            scope,
            foreign_key: foreign_key.as_deref().map(Symbol::from),
            association_foreign_key: association_foreign_key.as_deref().map(Symbol::from),
        }),
        _ => None,
    }
}

/// A literal primary key written on the model, before schema binding.
fn parse_primary_key_decl(stmt: &Node<'_>, constants: &EnumConstants, owners: &[String]) -> Option<Symbol> {
    let call = stmt.as_call_node()?;
    if call.name().as_slice() != b"primary_key=" {
        return None;
    }
    let recv = call.receiver()?;
    if recv.as_self_node().is_none() && !EnumConstants::path(&recv).is_some_and(|p| constants.names_own_class(&p, owners)) {
        return None;
    }
    let args = call.arguments()?;
    let first = args.arguments().iter().next()?;
    let name = string_value(&first).or_else(|| symbol_value(&first))?;
    Some(Symbol::from(name.as_str()))
}

/// Bind one direct literal string/symbol `self.table_name` before reading the schema.
/// Scan the selected class's executable body first: a conditional, compound
/// or subsequent write must not leave a plausible but incorrect row bound.
/// Method and nested namespace bodies are separate scopes; their headers
/// still execute in the enclosing scope and must not hide table writes.
/// `name`'s table as Rails' `compute_table_name` gives a class nested in a concrete model, its parent's effective
/// table singular in front (`Rule::Condition::Note` is `rule_condition_notes`), or `None` for the bare default.
fn nested_table(name: &str, prefix: &str, schema: &Schema, bases: &super::library_class::ModelBases) -> Option<String> {
    let (parent, _) = name.rsplit_once("::")?;
    let parent = bases.table_owner(parent);
    let parent_table = match bases.concrete_model_table(parent)? {
        Some(declared) => declared.to_string(),
        None => nested_table(parent, prefix, schema, bases).unwrap_or_else(|| format!("{prefix}{}", crate::naming::rails_table_name(parent))),
    };
    let parent_table = parent_table.strip_prefix(prefix).unwrap_or(&parent_table);
    let table = format!("{prefix}{}_{}", crate::naming::singularize(parent_table), crate::naming::rails_table_name(name));
    schema.tables.contains_key(&Symbol::from(table.as_str())).then_some(table)
}

/// `table_name_prefix + "settings"` (rails-settings-cached's `RailsSettings::Base`): the class's own prefix, which the
/// caller knows, in front of the literal, marked to be filled in.
const TABLE_PREFIX_MARK: char = '\u{1}';

fn prefixed_table(arg: &Node<'_>) -> Option<String> {
    let call = arg.as_call_node()?;
    if constant_id_str(&call.name()) != "+" {
        return None;
    }
    let reader = call.receiver()?.as_call_node()?;
    if constant_id_str(&reader.name()) != "table_name_prefix" || reader.arguments().is_some()
        || reader.receiver().is_some_and(|r| r.as_self_node().is_none())
    {
        return None;
    }
    let args = call.arguments()?;
    let rest: Vec<_> = args.arguments().iter().collect();
    let [rest] = rest.as_slice() else { return None };
    Some(format!("{TABLE_PREFIX_MARK}{}", string_value(rest)?))
}

/// The table a class body declares (`self.table_name = "entries"`), read leniently for the model prepass.
pub(super) fn table_name_decl(class: &ruby_prism::ClassNode<'_>, file: &str) -> Option<String> {
    let name = parse_table_name_decl(class.body()?, file).ok().flatten().map(|(name, _)| name)?;
    if name.starts_with(TABLE_PREFIX_MARK) && class.body().is_some_and(|b| table_prefix::table_prefix_definitions(b) > 1) {
        return None;
    }
    // Not the marked name: the prepass reads it as a table, so the prefix the class body sets (else none) goes in front.
    Some(match name.strip_prefix(TABLE_PREFIX_MARK) {
        Some(rest) => format!("{}{rest}", class.body().and_then(table_prefix::explicit_table_prefix).unwrap_or_default()),
        None => name,
    })
}

fn parse_table_name_decl(body: Node<'_>, file: &str) -> IngestResult<Option<(String, usize)>> {
    struct Collector {
        direct: Vec<(usize, usize)>,
        writes: Vec<Option<(String, usize)>>,
    }
    impl Collector {
        fn record(&mut self, node: &Node<'_>) {
            if let Some(call) = node.as_call_node() {
                if constant_id_str(&call.name()) != "table_name=" { return; }
                let offset = node.location().start_offset();
                let valid = self.direct.contains(&(offset, node.location().end_offset()))
                    && call.receiver().is_some_and(|r| r.as_self_node().is_some())
                    && !call.is_safe_navigation() && call.block().is_none();
                let name = valid.then_some(())
                    .and_then(|_| call.arguments())
                    .filter(|args| args.arguments().len() == 1)
                    .and_then(|args| {
                        let arg = args.arguments().iter().next()?;
                        symbol_or_string_value(&arg).filter(|name| bare_table_identifier(name)).or_else(|| prefixed_table(&arg))
                    });
                self.writes.push(name.map(|name| (name, offset)));
            } else {
                let name = node.as_call_and_write_node().map(|w| w.write_name())
                    .or_else(|| node.as_call_or_write_node().map(|w| w.write_name()))
                    .or_else(|| node.as_call_operator_write_node().map(|w| w.write_name()))
                    .or_else(|| node.as_call_target_node().map(|w| w.name()));
                if name.is_some_and(|name| constant_id_str(&name) == "table_name=") {
                    self.writes.push(None);
                }
            }
        }
    }
    impl<'pr> ruby_prism::Visit<'pr> for Collector {
        fn visit_branch_node_enter(&mut self, node: Node<'pr>) { self.record(&node); }
        fn visit_leaf_node_enter(&mut self, node: Node<'pr>) { self.record(&node); }
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            if let Some(receiver) = node.receiver() { self.visit(&receiver); }
        }
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            self.visit(&node.constant_path());
            if let Some(superclass) = node.superclass() { self.visit(&superclass); }
        }
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            self.visit(&node.constant_path());
        }
    }
    let mut collector = Collector {
        direct: body.as_statements_node()
            .map(|stmts| stmts.body().iter().filter_map(|s| s.as_call_node())
                .map(|s| (s.location().start_offset(), s.location().end_offset())).collect())
            .unwrap_or_else(|| vec![(body.location().start_offset(), body.location().end_offset())]),
        writes: Vec::new(),
    };
    ruby_prism::Visit::visit(&mut collector, &body);
    if collector.writes.is_empty() {
        Ok(table_name_reader_override(&body))
    } else if collector.writes.len() == 1 && collector.writes[0].is_some() {
        Ok(collector.writes.pop().unwrap())
    } else {
        Err(IngestError::Unsupported {
            file: file.into(),
            message: "table_name binding requires one direct self.table_name assignment to a literal string or symbol naming a safe bare SQL identifier".into(),
        })
    }
}

/// Shared DDL/DML currently emits bare table names. Refuse names
/// needing qualification or SQL quoting.
fn bare_table_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !crate::naming::is_sqlite_keyword(name)
}

/// The other way to name the table: a class-side reader answering one
/// literal, `def self.table_name = "x"` or `class << self; def
/// table_name; "x"; end; end` directly in the body (a
/// `Catalog::Item::Detail`). Rails reads the table through that
/// method, so it binds the schema row. The direct `def self.` form is
/// consumed like the setter (lowering writes `def self.table_name` from
/// `Model::table`); the `class << self` form stays, saying the same name.
/// Any other shape, or more than one reader, keeps the convention.
fn table_name_reader_override(body: &Node<'_>) -> Option<(String, usize)> {
    fn literal_reader(def: &ruby_prism::DefNode<'_>) -> Option<String> {
        if constant_id_str(&def.name()) != "table_name" || def.parameters().is_some() {
            return None;
        }
        let body = def.body()?;
        let value = match body.as_statements_node() {
            Some(stmts) if stmts.body().len() == 1 => stmts.body().iter().next()?,
            Some(_) => return None,
            None => body,
        };
        symbol_or_string_value(&value).filter(|name| bare_table_identifier(name))
    }
    fn statements<'pr>(node: &Node<'pr>) -> Vec<Node<'pr>> {
        match node.as_statements_node() {
            Some(stmts) => stmts.body().iter().collect(),
            None => vec![],
        }
    }
    let mut found = Vec::new();
    for stmt in statements(body) {
        if let Some(def) = stmt.as_def_node() {
            if def.receiver().is_some_and(|r| r.as_self_node().is_some()) {
                if let Some(name) = literal_reader(&def) {
                    found.push((name, stmt.location().start_offset()));
                } else if constant_id_str(&def.name()) == "table_name" {
                    return None;
                }
            }
        } else if let Some(sclass) = stmt.as_singleton_class_node() {
            if sclass.expression().as_self_node().is_none() {
                continue;
            }
            for inner in sclass.body().map(|b| statements(&b)).unwrap_or_default() {
                let Some(def) = inner.as_def_node() else { continue };
                if def.receiver().is_some() {
                    continue;
                }
                if let Some(name) = literal_reader(&def) {
                    // Not a body statement: nothing is consumed.
                    found.push((name, usize::MAX));
                } else if constant_id_str(&def.name()) == "table_name" {
                    return None;
                }
            }
        }
    }
    (found.len() == 1).then(|| found.pop()).flatten()
}

pub(crate) fn dependent_from_sym(s: &str) -> Option<crate::dialect::Dependent> {
    use crate::dialect::Dependent;
    Some(match s {
        "destroy" => Dependent::Destroy,
        "destroy_async" => Dependent::DestroyAsync,
        "delete" => Dependent::Delete,
        "delete_all" => Dependent::DeleteAll,
        "nullify" => Dependent::Nullify,
        "restrict_with_exception" => Dependent::RestrictWithException,
        "restrict_with_error" => Dependent::RestrictWithError,
        _ => return None,
    })
}

fn default_habtm_table(owner: &ClassId, target_plural_sym: &str) -> String {
    crate::naming::habtm_join_table(owner.0.as_str(), target_plural_sym)
}

pub(crate) fn row_from_table(table: &Table) -> Row {
    let mut fields = IndexMap::new();
    for col in &table.columns {
        fields.insert(col.name.clone(), ty_of_column_slot(col));
    }
    Row { fields: fields.into(), rest: None }
}

/// The attributes-row type for a column: `ty_of_column` widened with
/// `Nil` where the schema says the column is nullable. Rails stores
/// NULL there until something sets it, so a read genuinely can be nil
/// — validations and analysis both need to see that. The primary key
/// is excluded (the INSERT assigns it and every hydration path treats
/// it as present). Twin of `lower::model_to_library::ty_of_column_slot`;
/// keep them in sync, same as the `ty_of_column` pair below. A
/// PostgreSQL array column (`array: true`) is typed `Array[<element>]`
/// only where the target stores the Array (`Column::array_stored`, set by
/// `lower::array_columns`). Elsewhere it stays its element: the analysis
/// feeds the lowered targets' method dispatch, and their storage holds one
/// element (`project::report_array_columns`).
pub(crate) fn ty_of_column_slot(col: &crate::schema::Column) -> Ty {
    let mut base = ty_of_column(&col.col_type);
    if col.array_stored {
        base = Ty::Array { elem: base.into() };
    }
    if col.nullable && !col.primary_key {
        Ty::Union { variants: vec![base, Ty::Nil].into() }
    } else {
        base
    }
}

fn ty_of_column(t: &ColumnType) -> Ty {
    // A datetime column is a `Time` at the Ruby source level (every use
    // in practice is `created_at.strftime` / `.to_i` / `.after?` /
    // `Time.current` assignment / passed to a Time helper — never a
    // String), so the analyzer sees the first-class `Ty::Time` for those
    // calls to resolve. The runtime *stores* them as ISO-8601 strings,
    // which is the target's column-seam concern (hydration/serialization),
    // not the type. The EMIT-side `lower::model_to_library::ty_of_column`
    // agrees on `Ty::Time` — a target with no native datetime type wired
    // yet surfaces the honest not-supported gap there.
    match t {
        ColumnType::Integer | ColumnType::BigInt => Ty::Int,
        ColumnType::Float | ColumnType::Decimal { .. } => Ty::Float,
        ColumnType::String { .. } | ColumnType::Text => Ty::Str,
        ColumnType::Boolean => Ty::Bool,
        ColumnType::Date => Ty::Date,
        ColumnType::DateTime | ColumnType::Time | ColumnType::Clock => Ty::Time,
        ColumnType::Binary => Ty::Str,
        // Rails exposes a schema-less JSON value here: it may be an
        // Array, Hash, scalar, or nil, so neither String nor one fixed
        // container type is honest. The emitted model keeps serialized
        // text in its DB slot and decodes/encodes at the public accessor
        // boundary (`RoundhouseJsonColumn`); analysis uses the deliberate gradual
        // type. A `has_json` declaration adds its stronger per-key schema
        // separately in `lower::has_json`.
        // An hstore is read through the same boundary, a Hash of Strings or nil.
        ColumnType::Json | ColumnType::Jsonb | ColumnType::Hstore => Ty::Untyped,
        ColumnType::Uuid => Ty::Str,
        // Rails casts a PostgreSQL interval to ActiveSupport::Duration.
        // Storage stays text (`lower::model_to_library::ty_of_column`).
        ColumnType::Interval => Ty::Class {
            id: crate::ident::ClassId(crate::ident::Symbol::from("ActiveSupport::Duration")),
            args: vec![].into(),
        },
        ColumnType::Reference { .. } => Ty::Int,
    }
}

#[cfg(test)]
mod singleton_visibility_tests {
    use super::*;

    fn ingest(src: &str) -> IngestResult<Option<crate::dialect::Model>> {
        ingest_model(
            src.as_bytes(),
            "app/models/thing.rb",
            &Schema::default(),
            &Default::default(),
        )
    }

    /// A bare `private` inside `class << self` used to abort the whole
    /// file's ingest ("unsupported statement inside `class << self`"),
    /// which drops the model rather than the marker.
    #[test]
    fn a_visibility_marker_in_a_singleton_block_is_resolved_not_refused() {
        let model = ingest(
            "class Thing < ApplicationRecord\n  \
             class << self\n    \
             def visible\n      1\n    end\n\n    \
             private\n      def hidden\n        2\n      end\n  \
             end\nend\n",
        )
        .expect("ingest must not fail on a visibility marker")
        .expect("model");
        let names: Vec<&str> = model
            .body
            .iter()
            .filter_map(|item| match item {
                crate::dialect::ModelBodyItem::Method { method, .. } => Some(method.name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(names, vec!["visible", "hidden"], "both singleton methods survive");
        let visibility: Vec<_> = model.body.iter().filter_map(|item| match item {
            crate::dialect::ModelBodyItem::Method { method, .. } => Some(method.visibility),
            _ => None,
        }).collect();
        assert_eq!(visibility, vec![crate::dialect::MethodVisibility::Public, crate::dialect::MethodVisibility::Private]);
    }

    /// A statement the walk genuinely cannot read still refuses — the
    /// skip is for the three markers, not for anything call-shaped.
    #[test]
    fn a_real_statement_in_a_singleton_block_still_refuses() {
        let err = ingest(
            "class Thing < ApplicationRecord\n  \
             class << self\n    memoize_everything :cache\n  end\nend\n",
        );
        assert!(err.is_err(), "an unmodeled singleton statement is still an error: {err:?}");
    }
}
