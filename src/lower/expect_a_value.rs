//! `params.expect(:title)` answers what was sent, on the Ruby targets. The
//! controller lowering reads every one-symbol `expect` as a record's id
//! (`@params.fetch("title", "0").to_s.to_i`), so `article.update!(title:
//! params.expect(:title))` wrote "0". It becomes the scalar `params[:title]`
//! reads, and raises where there is none, as Rails' `expect` (permit, then
//! require) does. What takes `params[:title]` casts it: a finder, a
//! condition, a writer, a bulk write.
//!
//! A key that names an id (`:id`, an integer `…_id` column) stays the
//! Integer it was, 0 where nothing was sent, but where a String belongs: a
//! String column, a String primary key (the model's `self.primary_key` or
//! the schema's `create_table primary_key:`), and a bulk write, whose
//! values the runtime casts by the column anyway. A bulk write is where the
//! 0 would be stored on every matched row, so there the key is required and
//! a request without it is the bad request Rails answers. A key is an id
//! only where the column of that name is an integer in every table that has
//! one, `:id` included: a schema that keys a table on a String `id` makes
//! `:id` the text that was sent, wherever it is read. A value a condition
//! picks stands where the `if` stands, and is read for that place. What
//! stays the Integer is a value the action holds in a local first, where
//! nothing says what will take it: that is main's reading.

use crate::app::App;
use crate::dialect::ControllerBodyItem;
use crate::expr::{Expr, ExprNode, Literal};
use crate::lower::expect_string_key::{expected_key, CONDITION_METHODS};
use crate::lower::params_permit::expected_scalar;
use crate::schema::ColumnType;
use crate::ty::Ty;

/// Conditions beside [`CONDITION_METHODS`].
const FURTHER_CONDITIONS: &[&str] = &["not", "rewhere"];

/// Writes that skip the model. The runtime casts their values by the column.
const BULK_WRITES: &[&str] = &["update_all", "insert", "insert!", "insert_all", "insert_all!", "upsert", "upsert_all"];

pub fn apply_expected_values(app: &mut App) {
    let mut expected = false;
    app.controllers.iter_mut().for_each(|c| each_body(&mut c.body, &mut |body| expected = expected || expects(body)));
    if !expected {
        return;
    }
    let columns = Columns::of(app);
    for controller in &mut app.controllers {
        each_body(&mut controller.body, &mut |body| columns.rewrite(body, Place::Value));
    }
}

/// All the Ruby a controller runs: its methods, a block filter, a
/// `rescue_from` block, a filter's `if:` and `unless:`.
fn each_body(body: &mut [ControllerBodyItem], visit: &mut dyn FnMut(&mut Expr)) {
    for item in body {
        match item {
            ControllerBodyItem::Action { action, .. } => visit(&mut action.body),
            ControllerBodyItem::Unknown { expr, .. } => visit(expr),
            ControllerBodyItem::Filter { filter, .. } => {
                [&mut filter.if_cond_expr, &mut filter.unless_cond_expr].into_iter().flatten().for_each(&mut *visit);
            }
            _ => {}
        }
    }
}

/// Where a value goes, as far as it changes how an `expect` there is read.
#[derive(Clone, Copy, PartialEq)]
enum Place<'a> {
    Value,
    /// What was sent, also under a key that names an id.
    Sent,
    /// The columns of a condition, or those of another table in it.
    Condition(Option<&'a str>),
    /// The columns of a bulk write.
    Row,
}

/// Whether a column holds a number; false where two of the name disagree.
type Numbers = crate::det::HashMap<String, bool>;

struct Columns {
    /// Over all tables.
    all: Numbers,
    /// By a table's name and by an association's, which a condition on
    /// another table is written under.
    tables: crate::det::HashMap<String, Numbers>,
    /// The models whose primary key is no integer.
    text_keyed: crate::det::HashSet<String>,
}

impl Columns {
    fn of(app: &App) -> Self {
        let mut columns = Self { all: Default::default(), tables: Default::default(), text_keyed: Default::default() };
        let number = |ty: &ColumnType| matches!(ty, ColumnType::Integer | ColumnType::BigInt | ColumnType::Reference { .. });
        for table in app.schema.tables.values() {
            let named = columns.tables.entry(table.name.as_str().to_string()).or_default();
            for column in &table.columns {
                note(&mut columns.all, column.name.as_str(), number(&column.col_type));
                note(named, column.name.as_str(), number(&column.col_type));
            }
        }
        let mut of_model = crate::det::HashMap::default();
        for model in &app.models {
            let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
            // The model's own `self.primary_key`, else the column the
            // schema declares (`create_table "tags", primary_key: "slug"`),
            // which a model that keys its records on a slug need not repeat.
            let declared = table.columns.iter().find(|c| c.primary_key).map(|c| c.name.as_str());
            let key = model.primary_key.as_ref().map(|key| key.as_str()).or(declared).unwrap_or("id");
            if table.columns.iter().any(|c| c.name.as_str() == key && !number(&c.col_type)) {
                columns.text_keyed.insert(model.name.0.as_str().to_string());
            }
            of_model.insert(&model.name, table);
        }
        for association in app.models.iter().flat_map(|model| model.associations()) {
            let Some(table) = association.target().and_then(|target| of_model.get(target)) else { continue };
            let named = columns.tables.entry(association.name().as_str().to_string()).or_default();
            table.columns.iter().for_each(|column| note(named, column.name.as_str(), number(&column.col_type)));
        }
        columns
    }

    /// `:id` and an `…_id` key, where the column of that name is an integer
    /// in every table that has one. A schema that keys a table on a String
    /// `id` (`create_table "passes", id: :string`) makes `:id` no id either,
    /// so a key a `find` is handed through a local is still what was sent,
    /// which is the record Rails finds.
    fn names_an_id(&self, key: &str) -> bool {
        (key == "id" || key.ends_with("_id")) && self.all.get(key) == Some(&true)
    }

    fn rewrite(&self, expr: &mut Expr, place: Place<'_>) {
        if let Some(key) = expected_key(expr) {
            let ExprNode::Send { recv: Some(params), .. } = &*expr.node else { return };
            if place == Place::Sent || !self.names_an_id(key.as_str()) {
                *expr = expected_scalar(expr.span, params, key.as_str().to_string());
            }
            return;
        }
        match &mut *expr.node {
            ExprNode::Array { elements, .. } => elements.iter_mut().for_each(|e| self.rewrite(e, place)),
            ExprNode::Hash { entries, .. } => {
                for (key, value) in entries.iter_mut() {
                    self.rewrite(key, Place::Value);
                    match (place, column_name(key)) {
                        // A bulk write's value is what was sent, whatever the
                        // key: the runtime casts it by the column, so a key
                        // that names an id is no exception there, and one that
                        // was not sent is the bad request Rails answers
                        // instead of a 0 written to every matched row.
                        (Place::Row, Some(_)) => self.rewrite(value, Place::Sent),
                        (Place::Condition(table), Some(name)) => self.condition(table, name, value),
                        _ => self.rewrite(value, Place::Value),
                    }
                }
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                let m = method.as_str();
                let condition = CONDITION_METHODS.contains(&m);
                let text_key = (m == "find" || condition) && recv.as_ref().is_some_and(|recv| self.finds_by_text(recv));
                for (i, arg) in args.iter_mut().enumerate() {
                    let argument = match i {
                        _ if text_key && expected_key(arg).is_some() => Place::Sent,
                        0 if condition || FURTHER_CONDITIONS.contains(&m) => Place::Condition(None),
                        0 if BULK_WRITES.contains(&m) => Place::Row,
                        _ => Place::Value,
                    };
                    self.rewrite(arg, argument);
                }
                [recv, block].into_iter().flatten().for_each(|e| self.rewrite(e, Place::Value));
            }
            // A value a condition picks (`update_all(article_id: moved ?
            // params.expect(:to) : params.expect(:from))`) stands where the
            // `if` stands, so each branch is read as the place it answers
            // for, and the condition itself is a value like any other.
            ExprNode::If { cond, then_branch, else_branch } => {
                self.rewrite(cond, Place::Value);
                self.rewrite(then_branch, place);
                self.rewrite(else_branch, place);
            }
            node => node.for_each_child_mut(&mut |c| self.rewrite(c, Place::Value)),
        }
    }

    /// `name: value`, on the model's own table or on `table`.
    fn condition(&self, table: Option<&str>, name: &str, value: &mut Expr) {
        // `"comments.article_id" => …` is `comments: { article_id: … }`.
        let (table, name) = name.split_once('.').map_or((table, name), |(table, name)| (Some(table), name));
        if matches!(&*value.node, ExprNode::Hash { .. }) {
            return self.rewrite(value, Place::Condition(Some(name)));
        }
        self.column(table.and_then(|table| self.tables.get(table)).unwrap_or(&self.all).get(name), value);
    }

    /// A value for a column. One of no number has what was sent, whatever the key.
    fn column(&self, number: Option<&bool>, value: &mut Expr) {
        self.rewrite(value, if number == Some(&false) { Place::Sent } else { Place::Value });
    }

    /// Whether a receiver is a model with a String key, or a relation or an
    /// association's collection over one.
    fn finds_by_text(&self, recv: &Expr) -> bool {
        match &*recv.node {
            // Without the root: `::Pass` is the `Pass` the models list, and
            // the ingest writes the rooted form itself.
            ExprNode::Const { path } => self.text_keyed.contains(
                &crate::lower::rooted_constants::const_segments(path).iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"),
            ),
            _ => recv.ty.as_ref().is_some_and(|ty| self.is_over_text_keyed(ty)),
        }
    }

    fn is_over_text_keyed(&self, ty: &Ty) -> bool {
        match ty.peel_nilable() {
            Ty::Class { id, args } => self.text_keyed.contains(id.0.as_str()) || args.iter().any(|a| self.is_over_text_keyed(a)),
            Ty::Array { elem } => self.is_over_text_keyed(elem),
            Ty::Relation { of } => self.text_keyed.contains(of.0.as_str()),
            _ => false,
        }
    }
}

fn note(numbers: &mut Numbers, column: &str, number: bool) {
    numbers.entry(column.to_string()).and_modify(|had| *had = *had && number).or_insert(number);
}

fn column_name(key: &Expr) -> Option<&str> {
    match &*key.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
        _ => None,
    }
}

fn expects(expr: &Expr) -> bool {
    let mut found = expected_key(expr).is_some();
    expr.node.for_each_child(&mut |c| found = found || expects(c));
    found
}
