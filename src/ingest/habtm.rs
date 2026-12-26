//! `has_and_belongs_to_many :tags` as Rails 8.1.4 itself writes it (`Builder::HasAndBelongsToMany`): a model of the join
//! table's rows, a has_many of those, and the `through:` has_many the app reads.
//!
//! ```ruby
//! class Post::HABTM_Tags < ActiveRecord::Base
//!   self.table_name = "posts_tags"
//!   belongs_to :left_side, class_name: "Post", foreign_key: :post_id, optional: true
//!   belongs_to :tag, class_name: "Tag", foreign_key: :tag_id, optional: true
//! end
//! has_many :posts_tags, class_name: "Post::HABTM_Tags", foreign_key: :post_id, dependent: :delete_all
//! has_many :tags, through: :posts_tags, source: :tag
//! ```
//!
//! On the ruby family, before the passes that give a has_many its writers. Where the join table is not in the schema with
//! those two keys, or the ones `foreign_key:` and `association_foreign_key:` name, the declaration stays as it was, and unsupported.

use crate::app::App;
use crate::dialect::{Association, Model, ModelBodyItem};
use crate::ident::ClassId;
use crate::naming::{camelize, demodulize, singularize, underscore};

/// In the name of every join model written here, as in Rails'.
pub(crate) const JOIN_MARK: &str = "::HABTM_";

pub(crate) fn expand(app: &mut App) {
    let names: Vec<ClassId> = app.models.iter().map(|m| m.name.clone()).collect();
    let mut joins: Vec<Model> = Vec::new();
    for model in &mut app.models {
        let owner = model.name.0.as_str().to_string();
        let mut at = 0;
        while at < model.body.len() {
            let index = at;
            at += 1;
            let ModelBodyItem::Association { assoc: Association::HasAndBelongsToMany { name, target, join_table, scope, foreign_key, association_foreign_key }, .. } = &model.body[index] else {
                continue;
            };
            if !names.contains(target) {
                continue;
            }
            let key = |class: &str| format!("{}_id", underscore(demodulize(class)));
            let named = |given: &Option<crate::ident::Symbol>, class: &str| given.as_ref().map_or_else(|| key(class), |k| k.as_str().to_string());
            let (left, right) = (named(foreign_key, &owner), named(association_foreign_key, target.0.as_str()));
            let Some(table) = app.schema.tables.get(join_table) else { continue };
            // One key for both sides (a class joined to itself) is a table Rails cannot write without the options.
            if left == right || ![&left, &right].iter().all(|k| table.columns.iter().any(|c| c.name.as_str() == k.as_str())) {
                continue;
            }
            let (n, t) = (name.as_str(), target.0.as_str());
            let one = singularize(n);
            let join = format!("{owner}{JOIN_MARK}{}", camelize(n));
            let mut sides = [crate::naming::pluralize(&owner.to_lowercase()), n.to_string()];
            sides.sort();
            let middle = sides.join("_").replace("::", "_");
            let source = format!(
                "class {join} < ActiveRecord::Base\n  self.table_name = \"{join_table}\"\n  belongs_to :left_side, class_name: \"{owner}\", foreign_key: :{left}, optional: true\n  belongs_to :{one}, class_name: \"{t}\", foreign_key: :{right}, optional: true\nend\n"
            );
            let (parsed, diagnostics) =
                super::prism::scope(|| super::model::ingest_model(source.as_bytes(), "<has_and_belongs_to_many>", &app.schema, &Default::default()));
            let Ok(Some(join_model)) = parsed else { continue };
            let pair = format!(
                "class Generated\n  has_many :{middle}, class_name: \"{join}\", foreign_key: :{left}, dependent: :delete_all\n  has_many :{n}, through: :{middle}, source: :{one}, class_name: \"{t}\"\nend\n"
            );
            let Some(items) = super::validates_with::ingest_source(&pair, &model.name) else { continue };
            if !diagnostics.is_empty() || items.len() != 2 {
                continue;
            }
            let scope = scope.clone();
            let span = model.body[index].span();
            let items = items.into_iter().map(|mut item| {
                if let ModelBodyItem::Association { span: own, assoc, .. } = &mut item {
                    *own = span;
                    if let Association::HasMany { through: Some(_), scope: narrowed, .. } = assoc {
                        *narrowed = scope.clone();
                    }
                }
                item
            });
            model.body.splice(index..=index, items);
            at += 1;
            joins.push(join_model);
        }
    }
    app.models.extend(joins);
}
