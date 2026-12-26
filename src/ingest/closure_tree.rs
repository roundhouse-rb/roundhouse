//! `has_closure_tree` (closure_tree 9.8.0), a tree kept in a table of every ancestor of every node, written as the model
//! code it stands for: the associations over `<model>_hierarchies`, the callbacks that keep that table, and the readers.
//!
//! The hierarchy's class (`RegionHierarchy`) is a model of the app's then, as the gem defines one.
//!
//! # Boundary
//!
//! * The gem is in `Gemfile.lock`, and the schema has the hierarchy table with the gem's three columns.
//! * Options: `order:`, `parent_column_name:`, `hierarchy_table_name:`, `name_column:`, `touch:` and `dependent:` with literal
//!   values. `numeric_order:`, `scope:`, `dependent: :adopt` and the rest are refused.
//! * No advisory lock: the gem holds one on PostgreSQL and MySQL while a tree is written, so two processes moving nodes of
//!   one tree at once are not kept apart here beyond the transaction of the save.
//! * Not generated, so a call stays reported: `find_by_path`, `find_or_create_by_path`, `hash_tree`, `with_ancestor`,
//!   `with_descendant`, `lowest_common_ancestor`, `find_all_by_generation` and `to_dot_digraph`.

use super::{IngestError, IngestResult, is_ident, survey};
use crate::App;
use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

struct Tree {
    model: String,
    table: String,
    hierarchy: String,
    hierarchy_table: String,
    parent: String,
    order: Option<String>,
    name: Option<String>,
    dependent: Option<String>,
    touch: bool,
}

pub(crate) fn expand(app: &mut App) -> IngestResult<()> {
    if !app.gem_lock.as_ref().is_some_and(|lock| lock.has("closure_tree")) {
        return Ok(());
    }
    let mut hierarchies = Vec::new();
    for at in 0..app.models.len() {
        let model = &app.models[at];
        let Some((index, args)) = macro_call(model) else { continue };
        let tree = match tree_of(model, &args, app) {
            Ok(tree) => tree,
            Err(why) => {
                survey::continue_or_fail(IngestError::Unsupported {
                    file: model.name.0.to_string(),
                    message: format!("`has_closure_tree` on {} is not supported: {why}", model.name.0),
                })?;
                continue;
            }
        };
        let base = model.parent.as_ref().map_or_else(|| "ApplicationRecord".to_string(), |p| p.0.to_string());
        let Some(expanded) = super::acts_as_votable::synthesize(&tree.source(&base), "<closure_tree>", "has_closure_tree", app) else {
            continue;
        };
        if !app.models.iter().any(|m| m.name.0.as_str() == tree.hierarchy) {
            hierarchies.extend(super::acts_as_votable::synthesize(&tree.hierarchy_source(), "<closure_tree>", &tree.hierarchy, app));
        }
        let model = &mut app.models[at];
        // The gem's methods come from modules, so one the model writes itself is called instead.
        let added: Vec<ModelBodyItem> = expanded.body.into_iter().filter(|item| !model.body.iter().any(|own| same_name(own, item))).collect();
        model.body.splice(index..=index, added);
    }
    app.models.extend(hierarchies);
    Ok(())
}

fn macro_call(model: &Model) -> Option<(usize, Vec<Expr>)> {
    model.body.iter().enumerate().find_map(|(at, item)| {
        let ModelBodyItem::Unknown { expr, .. } = item else { return None };
        match &*expr.node {
            ExprNode::Send { recv: None, method, args, block: None, .. } if matches!(method.as_str(), "has_closure_tree" | "acts_as_tree") => {
                Some((at, args.clone()))
            }
            _ => None,
        }
    })
}

fn same_name(a: &ModelBodyItem, b: &ModelBodyItem) -> bool {
    match (a, b) {
        (ModelBodyItem::Method { method: a, .. }, ModelBodyItem::Method { method: b, .. }) => a.name == b.name && a.receiver == b.receiver,
        (ModelBodyItem::Association { assoc: a, .. }, ModelBodyItem::Association { assoc: b, .. }) => a.name() == b.name(),
        (ModelBodyItem::Scope { scope: a, .. }, ModelBodyItem::Scope { scope: b, .. }) => a.name == b.name,
        _ => false,
    }
}

fn tree_of(model: &Model, args: &[Expr], app: &App) -> Result<Tree, String> {
    let class = model.name.0.to_string();
    let table = model.table.0.to_string();
    let mut tree = Tree {
        hierarchy: format!("{class}Hierarchy"),
        hierarchy_table: format!("{}_hierarchies", crate::naming::singularize(&table)),
        model: class,
        table,
        parent: "parent_id".to_string(),
        order: None,
        name: Some("name".to_string()),
        dependent: Some("nullify".to_string()),
        touch: false,
    };
    let options = match args {
        [] => &[][..],
        [only] => match &*only.node {
            ExprNode::Hash { entries, .. } => entries,
            _ => return Err("its options are not written out".into()),
        },
        _ => return Err("its options are not written out".into()),
    };
    for (key, value) in options {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else { return Err("its options are not written out".into()) };
        let text = match &*value.node {
            ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.to_string()),
            _ => None,
        };
        let named = || text.clone().filter(|t| is_ident(t)).ok_or_else(|| format!("`{key}:` is not a name"));
        match key.as_str() {
            "parent_column_name" => tree.parent = named()?,
            "hierarchy_table_name" => tree.hierarchy_table = named()?,
            "name_column" => tree.name = Some(named()?),
            "order" => {
                let words = |t: &String| t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ',' | ' '));
                tree.order = Some(text.clone().filter(words).ok_or("`order:` is not a column")?);
            }
            "dependent" => match (&*value.node, text.as_deref()) {
                (ExprNode::Lit { value: Literal::Nil }, _) => tree.dependent = None,
                (_, Some("nullify" | "destroy" | "delete_all")) => tree.dependent = text.clone(),
                _ => return Err("`dependent:` is other than :nullify, :destroy and :delete_all".into()),
            },
            "touch" | "with_advisory_lock" | "numeric_order" => match (&*value.node, key.as_str()) {
                (ExprNode::Lit { value: Literal::Bool { value } }, "touch") => tree.touch = *value,
                (ExprNode::Lit { value: Literal::Bool { .. } }, "with_advisory_lock") => {}
                (ExprNode::Lit { value: Literal::Bool { value: false } }, _) => {}
                _ => return Err(format!("`{key}:` is not modelled")),
            },
            _ => return Err(format!("`{key}:` is not modelled")),
        }
    }
    let has = |table: &str, column: &str| {
        app.schema.tables.get(&Symbol::from(table)).is_some_and(|t| t.columns.iter().any(|c| c.name.as_str() == column))
    };
    if !["ancestor_id", "descendant_id", "generations"].iter().all(|c| has(&tree.hierarchy_table, c)) {
        return Err(format!("the schema has no table `{}` with the gem's columns", tree.hierarchy_table));
    }
    if !has(&tree.table, "id") || model.primary_key.as_ref().is_some_and(|key| key.as_str() != "id") {
        return Err("its primary key is not `id`".into());
    }
    if !has(&tree.table, &tree.parent) {
        return Err(format!("`{}` has no column `{}`", tree.table, tree.parent));
    }
    tree.name = tree.name.filter(|name| has(&tree.table, name));
    Ok(tree)
}

/// `module Admin; class Region < base; …; end; end`.
fn in_class(name: &str, base: &str, body: &str) -> String {
    let class = ClassId(Symbol::from(name)).0.to_string();
    let (modules, class) = class.rsplit_once("::").map_or((Vec::new(), class.as_str()), |(outer, class)| (outer.split("::").collect(), class));
    let opened: String = modules.iter().map(|m| format!("module {m}\n")).collect();
    format!("{opened}class {class} < {base}\n{body}end\n{}", "end\n".repeat(modules.len()))
}

impl Tree {
    fn hierarchy_source(&self) -> String {
        let (model, table) = (&self.model, &self.hierarchy_table);
        in_class(
            &self.hierarchy,
            "ApplicationRecord",
            &format!("  self.table_name = \"{table}\"\n  belongs_to :ancestor, class_name: \"::{model}\"\n  belongs_to :descendant, class_name: \"::{model}\"\n"),
        )
    }

    fn source(&self, base: &str) -> String {
        let Tree { model, table, hierarchy, hierarchy_table, parent, .. } = self;
        // Quoted: either may be a word of SQL's own.
        let (rows, nodes) = (format!("\\\"{hierarchy_table}\\\""), format!("\\\"{table}\\\""));
        let ordered = self.order.as_ref().map(|o| format!(".order(\"{o}\")")).unwrap_or_default();
        let children_order = self.order.as_ref().map(|o| format!(" -> {{ order(\"{o}\") }},")).unwrap_or_default();
        let by_generation = format!("Arel.sql(\"{rows}.generations ASC\")");
        let and_order = self.order.as_ref().map(|o| format!(", \"{o}\"")).unwrap_or_default();
        let dependent = self.dependent.as_ref().map(|d| format!(", dependent: :{d}")).unwrap_or_default();
        let touch = if self.touch { ", touch: true" } else { "" };
        // The gem's own order: its callbacks are declared before the associations, so the children are still the node's when it goes.
        let orphans = if self.dependent.as_deref() == Some("nullify") {
            format!("    ::{model}.find(id).children.each {{ |node| node.rebuild! }}\n")
        } else {
            String::new()
        };
        let path = self
            .name
            .as_ref()
            .map(|name| format!("  def ancestry_path\n    self_and_ancestors.map {{ |node| node.{name} }}.reverse\n  end\n"))
            .unwrap_or_default();
        let body = format!(
            r#"  validate :_ct_validate
  before_save :_ct_before_save
  after_save :_ct_after_save
  before_destroy :_ct_before_destroy
  belongs_to :parent, class_name: "::{model}", foreign_key: "{parent}", inverse_of: :children, optional: true{touch}
  has_many :children,{children_order} class_name: "::{model}", foreign_key: "{parent}", inverse_of: :parent{dependent}
  has_many :ancestor_hierarchies, -> {{ order({by_generation}) }}, class_name: "::{hierarchy}", foreign_key: "descendant_id"
  has_many :self_and_ancestors, -> {{ order({by_generation}) }}, through: :ancestor_hierarchies, source: :ancestor
  has_many :descendant_hierarchies, -> {{ order({by_generation}) }}, class_name: "::{hierarchy}", foreign_key: "ancestor_id"
  has_many :self_and_descendants, -> {{ order({by_generation}{and_order}) }}, through: :descendant_hierarchies, source: :descendant
  scope :roots, -> {{ where({parent}: nil){ordered} }}
  scope :leaves, -> {{ joins("INNER JOIN (SELECT ancestor_id FROM {rows} GROUP BY ancestor_id HAVING MAX(generations) = 0) leaves ON {nodes}.id = leaves.ancestor_id"){ordered} }}
  def self.root
    roots.first
  end
  def self.rebuild!
    ::{hierarchy}.connection.execute("DELETE FROM {rows} WHERE ancestor_id NOT IN (SELECT id FROM {nodes}) OR descendant_id NOT IN (SELECT id FROM {nodes})")
    roots.each {{ |node| node.rebuild! }}
    nil
  end
  def root?
    persisted? ? {parent}.nil? : parent.nil?
  end
  def child?
    !root?
  end
  def leaf?
    children.empty?
  end
  def root
    self_and_ancestors.where({parent}: nil).first
  end
  def leaves
    self_and_descendants.leaves
  end
  def depth
    ancestor_hierarchies.size - 1
  end
  def level
    depth
  end
  def ancestors
    self_and_ancestors.where.not(id: id)
  end
  def ancestor_ids
    ancestors.pluck(:id)
  end
  def self_and_ancestors_ids
    self_and_ancestors.pluck(:id)
  end
  def descendants
    self_and_descendants.where.not(id: id)
  end
  def descendant_ids
    descendants.pluck(:id)
  end
  def self_and_descendant_ids
    self_and_descendants.pluck(:id)
  end
  def self_and_siblings
    ::{model}.where({parent}: {parent}){ordered}
  end
  def siblings
    self_and_siblings.where.not(id: id)
  end
  def sibling_ids
    siblings.pluck(:id)
  end
  def parent_of?(node)
    self == node.parent
  end
  def root_of?(node)
    self == node.root
  end
  def ancestor_of?(node)
    node.ancestors.include?(self)
  end
  def descendant_of?(node)
    ancestors.include?(node)
  end
  def child_of?(node)
    parent == node
  end
  def family_of?(node)
    root == node.root
  end
  def add_child(node)
    children << node
    node
  end
{path}  def _ct_validate
    return if new_record? || !{parent}_changed?
    above = parent
    return if above.nil?
    errors.add(:{parent}, "You cannot add an ancestor as a descendant") if above.self_and_ancestors.include?(self)
  end
  def _ct_before_save
    @_ct_new = new_record?
  end
  def _ct_after_save
    moved = saved_change_to_{parent}?
    rebuild! if moved || @_ct_new
    if moved && !@_ct_new
      ancestor_hierarchies.reload
      self_and_ancestors.reload
    end
    @_ct_new = false
  end
  def _ct_before_destroy
    delete_hierarchy_references
{orphans}  end
  def rebuild!
    delete_hierarchy_references unless @_ct_new
    ::{hierarchy}.create!(ancestor: self, descendant: self, generations: 0)
    unless root?
      db = ::{hierarchy}.connection
      db.execute("INSERT INTO {rows} (ancestor_id, descendant_id, generations) SELECT x.ancestor_id, #{{db.quote(id)}}, x.generations + 1 FROM {rows} x WHERE x.descendant_id = #{{db.quote({parent})}}")
    end
    children.each {{ |node| node.rebuild! }}
  end
  def delete_hierarchy_references
    db = ::{hierarchy}.connection
    db.execute("DELETE FROM {rows} WHERE descendant_id IN (SELECT descendant_id FROM (SELECT descendant_id FROM {rows} WHERE ancestor_id = #{{db.quote(id)}} OR descendant_id = #{{db.quote(id)}}) x)")
  end
"#
        );
        in_class(model, base, &body)
    }
}
