// SQLite host for the typed read. The model lowerer already supplies
// projection order, the table name and the matching statement reader.
use crate::db::Db;
use crate::http::RubyToS;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Default)]
pub struct ModelDescriptor<M> {
    table: String,
    raw_table: String,
    columns: String,
    schema: Option<fn() -> Vec<String>>,
    path: Option<fn(&str) -> Option<Vec<Vec<String>>>>,
    read: Option<fn(&str) -> Vec<M>>,
    load_path: Option<fn(&mut [M], &str)>,
    saved_owner: bool,
    create: Option<std::rc::Rc<dyn Fn(HashMap<String, Value>) -> M>>,
    persist: Option<fn(&mut M) -> bool>,
}

impl<M> ModelDescriptor<M> {
    // RelationCalls only binds models with a single integer id key.
    fn decode_plucked(&self, _name: impl AsRef<str>, value: Option<i64>) -> Option<i64> {
        value
    }
    fn schema_columns(&self) -> Vec<String> {
        self.schema.expect("missing model schema")()
    }
    fn _join_tail(&self, name: &str) -> Option<String> {
        self.path?(name).map(AssociationPath::render)
    }
    fn primary_key(&self) -> String {
        "id".into()
    }
    fn _table_sql(&self) -> String {
        self.table.clone()
    }
    fn _columns_sql(&self) -> String {
        self.columns.clone()
    }
    fn _hydrate_all(&self, sql: String) -> Vec<M> {
        self.read.expect("missing model descriptor")(&sql)
    }
}

struct ActiveRecord;
impl ActiveRecord {
    fn adapter() -> Self {
        Self
    }
    fn escape_value(&self, value: impl Into<Value>) -> String {
        match value.into() {
            Value::String(s) => Db::escape_string(&s),
            Value::Bool(v) => Db::escape_bool(v),
            Value::Number(v) => v.to_string(),
            // An uncastable integer binds SQL NULL in an equality, unlike
            // a Ruby nil, which the Relation handles earlier as IS NULL.
            Value::Object(map) if map.is_empty() => "NULL".into(),
            _ => panic!("expected a non-null scalar"),
        }
    }
    fn select_rows(&self, sql: impl AsRef<str>) -> Vec<HashMap<String, String>> {
        let stmt = Db::prepare(sql.as_ref());
        let mut rows = Vec::new();
        while Db::step_pred(stmt) {
            rows.push(HashMap::from([(
                "n".into(),
                Db::column_int(stmt, 0).to_string(),
            )]));
        }
        Db::finalize(stmt);
        rows
    }
    fn select_integer_rows(&self, sql: impl AsRef<str>) -> Vec<HashMap<String, Option<i64>>> {
        let stmt = Db::prepare(sql.as_ref());
        let mut rows = Vec::new();
        while Db::step_pred(stmt) {
            rows.push(HashMap::from([(
                "value".into(),
                Db::column_int_opt(stmt, 0),
            )]));
        }
        Db::finalize(stmt);
        rows
    }
    fn quote_column_name(&self, name: impl AsRef<str>) -> String {
        let name = name.as_ref();
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

fn conditions<K: ToString, V: Into<Value>>(map: HashMap<K, V>) -> HashMap<String, Value> {
    map.into_iter()
        .map(|(k, v)| (k.to_string(), v.into()))
        .collect()
}

pub trait SqliteColumn: Sized {
    fn read(stmt: i64, pos: i64) -> Self;
}
macro_rules! sqlite_column {
    ($ty:ty, $read:ident) => {
        impl SqliteColumn for $ty {
            fn read(stmt: i64, pos: i64) -> Self {
                Db::$read(stmt, pos)
            }
        }
    };
}
sqlite_column!(i64, column_int);
sqlite_column!(Option<i64>, column_int_opt);
sqlite_column!(String, column_text);
sqlite_column!(Option<String>, column_text_opt);
sqlite_column!(bool, column_bool);
sqlite_column!(Option<bool>, column_bool_opt);

// A projected relation can only be used as an operand. Its SQL is
// rendered by the typed Ruby library and never accepted from a string.
#[derive(Clone)]
pub struct Subquery(String);
impl Subquery {
    fn to_subquery_sql(&self) -> String {
        self.0.clone()
    }
}

impl<M: Clone> Relation<M> {
    pub fn select(&mut self, column: &str) -> Subquery {
        Subquery(self.select_symbols(vec![column.into()]).to_subquery_sql())
    }
    pub fn where_subquery(&mut self, column: &str, query: Subquery) -> Self {
        self.filter_subquery(HashMap::from([(column.into(), query)]), vec![])
    }
    pub fn where_not_subquery(&mut self, column: &str, query: Subquery) -> Self {
        self.exclude_subquery(HashMap::from([(column.into(), query)]), vec![])
    }
}

impl<M: Clone> Relation<M> {
    pub fn pluck<T: SqliteColumn>(&self, column: &str) -> Vec<T> {
        if self.null_relation_pred() {
            return vec![];
        }
        let sql = self.pluck_projection_sql(vec![self.predicate_column_sql(column)]);
        let stmt = Db::prepare(&sql);
        let mut rows = vec![];
        while Db::step_pred(stmt) {
            rows.push(T::read(stmt, 0));
        }
        Db::finalize(stmt);
        rows
    }

    pub fn ids(&self) -> Vec<i64> {
        self.pluck(&self.model.primary_key())
    }
    pub fn pluck2<A: SqliteColumn, B: SqliteColumn>(&self, a: &str, b: &str) -> Vec<(A, B)> {
        self.read_fields(&[a, b], |s| (A::read(s, 0), B::read(s, 1)))
    }
    pub fn pluck3<A: SqliteColumn, B: SqliteColumn, C: SqliteColumn>(
        &self,
        a: &str,
        b: &str,
        c: &str,
    ) -> Vec<(A, B, C)> {
        self.read_fields(&[a, b, c], |s| {
            (A::read(s, 0), B::read(s, 1), C::read(s, 2))
        })
    }
    fn read_fields<T>(&self, fields: &[&str], read: impl Fn(i64) -> T) -> Vec<T> {
        if self.null_relation_pred() {
            return vec![];
        }
        let names = fields
            .iter()
            .map(|name| self.predicate_column_sql(name))
            .collect();
        let stmt = Db::prepare(&self.pluck_projection_sql(names));
        let mut rows = vec![];
        while Db::step_pred(stmt) {
            rows.push(read(stmt));
        }
        Db::finalize(stmt);
        rows
    }
    pub fn order_column(&mut self, column: &str, direction: &str) -> Self {
        assert!(matches!(direction, "ASC" | "DESC"));
        self.order_sql(&self.column_order(column, direction))
    }
    pub fn reorder_column(&mut self, column: &str, direction: &str) -> Self {
        assert!(matches!(direction, "ASC" | "DESC"));
        self.reorder_sql(&self.column_order(column, direction))
    }
    pub fn where_from(&mut self, column: &str, start: i64) -> Self {
        let clause = self.bounds_sql(
            &self.qualified_column_sql(column),
            Some(start.to_string()),
            None,
            false,
        );
        self.where_sql(&clause, vec![])
    }

    pub fn order_key(&mut self, direction: &str) -> Self {
        assert!(matches!(direction, "ASC" | "DESC"));
        self.order_sql(&self.key_order(direction))
    }
    pub fn group_column(&mut self, column: &str) -> Self {
        self.group(vec![column.to_string()])
    }
    pub fn having_values(&mut self, condition: &str, args: Vec<serde_json::Value>) -> Self {
        assert!(
            args.iter().all(|v| v.is_number() || v.is_string()),
            "expected numeric or string bind"
        );
        self.having(condition, args)
    }
    pub fn having_sql(&mut self, condition: &str, args: Vec<i64>) -> Self {
        self.having_values(condition, args.into_iter().map(Value::from).collect())
    }
    pub fn where_values(&mut self, condition: &str, args: Vec<serde_json::Value>) -> Self {
        assert!(
            args.iter().all(|v| v.is_number() || v.is_string()),
            "expected numeric or string bind"
        );
        self.bind_values(condition, args)
    }
    pub fn where_sql(&mut self, condition: &str, args: Vec<i64>) -> Self {
        self.where_values(condition, args.into_iter().map(Value::from).collect())
    }
    pub fn r#where<K: ToString, V: Into<Value>>(&mut self, map: HashMap<K, V>) -> Self {
        self.filter_hash(conditions(map), vec![])
    }
    pub fn where_not<K: ToString, V: Into<Value>>(&mut self, map: HashMap<K, V>) -> Self {
        self.exclude_hash(conditions(map), vec![])
    }
}

// A model may already define another member of this family. Install
// only the class entry points actually used by validated calls.
macro_rules! bind_join {
    (@arg where_missing, $path:ident) => { $path };
    (@arg where_associated, $path:ident) => { $path };
    (@arg $method:ident, $path:ident) => { vec![$path.into()] };
    ($model:ty, $method:ident) => {
        impl $model {
            pub fn $method(path: &str) -> Relation<Self> {
                Self::_shared_relation().$method(bind_join!(@arg $method, path))
            }
        }
    };
}

macro_rules! bind_model {
    ($model:ty) => {
        impl $model {
            pub fn _shared_relation() -> Relation<Self> {
                Relation::new(ModelDescriptor {
                    table: Self::_table_sql(),
                    raw_table: Self::table_name(),
                    columns: Self::_columns_sql(),
                    schema: Some(Self::schema_columns),
                    path: Some(Self::_relation_path),
                    read: Some(Self::_hydrate_all),
                    load_path: Some(Self::_load_path),
                    saved_owner: false,
                    create: None,
                    persist: None,
                })
            }
            pub fn none() -> Relation<Self> {
                Self::_shared_relation().none()
            }
            pub fn where_subquery(column: &str, query: Subquery) -> Relation<Self> {
                Self::_shared_relation().where_subquery(column, query)
            }
            pub fn where_not_subquery(column: &str, query: Subquery) -> Relation<Self> {
                Self::_shared_relation().where_not_subquery(column, query)
            }
            pub fn group_column(column: &str) -> Relation<Self> {
                Self::_shared_relation().group_column(column)
            }
            pub fn order_column(column: &str, direction: &str) -> Relation<Self> {
                Self::_shared_relation().order_column(column, direction)
            }
            pub fn reorder_column(column: &str, direction: &str) -> Relation<Self> {
                Self::_shared_relation().reorder_column(column, direction)
            }
            pub fn where_from(column: &str, start: i64) -> Relation<Self> {
                Self::_shared_relation().where_from(column, start)
            }
            pub fn order_key(direction: &str) -> Relation<Self> {
                Self::_shared_relation().order_key(direction)
            }
            pub fn where_values(condition: &str, args: Vec<serde_json::Value>) -> Relation<Self> {
                Self::_shared_relation().where_values(condition, args)
            }
            pub fn where_sql(condition: &str, args: Vec<i64>) -> Relation<Self> {
                Self::_shared_relation().where_sql(condition, args)
            }
            pub fn r#where<K: ToString, V: Into<Value>>(map: HashMap<K, V>) -> Relation<Self> {
                Self::_shared_relation().r#where(map)
            }
            pub fn where_not<K: ToString, V: Into<Value>>(map: HashMap<K, V>) -> Relation<Self> {
                Self::_shared_relation().where_not(map)
            }
        }
    };
}

fn integer_prefix(text: &str) -> String {
    let bytes = text
        .trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b')
        .as_bytes();
    let mut i = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let digits = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
            if bytes.get(i) == Some(&b'_') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        i
    };
    i = digits(i);
    bytes[..i]
        .iter()
        .filter(|&&b| b != b'_')
        .map(|&b| b as char)
        .collect()
}

// A decimal prefix can exceed the range of a SQLite integer. Only SQL
// placeholders use SQLite's real-number fallback. A key must stay exact.
enum IntegerInput {
    Invalid,
    Exact(i64),
    Overflow(f64),
}

impl IntegerInput {
    fn parse(value: Value) -> Self {
        match value {
            Value::Null => Self::Exact(0),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    return Self::Exact(i);
                }
                let f = n.as_f64().unwrap().trunc();
                if (i64::MIN as f64..-(i64::MIN as f64)).contains(&f) {
                    Self::Exact(f as i64)
                } else {
                    Self::Overflow(f)
                }
            }
            Value::String(s) => {
                let digits = integer_prefix(&s);
                if let Ok(i) = digits.parse() {
                    Self::Exact(i)
                } else if let Ok(f) = digits.parse::<f64>() {
                    Self::Overflow(f)
                } else {
                    Self::Invalid
                }
            }
            _ => panic!("undefined method to_i for {value}"),
        }
    }

    fn key(self, explicit: bool) -> Value {
        match self {
            Self::Exact(i) => i.into(),
            // Ruby String#to_i returns zero for a missing decimal prefix.
            Self::Invalid if explicit => 0.into(),
            Self::Invalid => QueryParameter::sql_null(),
            // An empty IN list has the right semantics even under NOT.
            Self::Overflow(_) => Value::Array(vec![]),
        }
    }
}

// The JSON boundary can carry a scalar or an IN list. Keep nil distinct
// from non-numeric text, and never clamp an out-of-range key to a real ID.
impl QueryParameter {
    pub fn boolean(value: Value) -> Value {
        Self::predicate(value, |item| {
            ActiveSupport::cast_boolean(item)
                .map(Value::Bool)
                .unwrap_or_else(Self::sql_null)
        })
    }

    // The closed hash contract never accepts a nested object. Use an empty
    // object for a failed scalar cast, distinct from an actual nil input.
    fn sql_null() -> Value {
        Value::Object(Default::default())
    }

    pub fn integer_bind(value: Value) -> Value {
        match IntegerInput::parse(value) {
            IntegerInput::Overflow(f) => Value::from(f.clamp(f64::MIN, f64::MAX)),
            IntegerInput::Exact(i) => i.into(),
            IntegerInput::Invalid => 0.into(),
        }
    }

    pub fn integer_key(value: Value) -> Value {
        IntegerInput::parse(value).key(true)
    }

    pub fn integer(value: Value) -> Value {
        Self::predicate(value, |item| match item {
            Value::Bool(b) => i64::from(b).into(),
            Value::Object(_) | Value::Array(_) => Self::sql_null(),
            other => IntegerInput::parse(other).key(false),
        })
    }

    fn predicate(value: Value, cast: fn(Value) -> Value) -> Value {
        let mut values = match value {
            Value::Null => return Value::Null,
            Value::Array(values) => values,
            scalar => return cast(scalar),
        };

        // Rails separates explicit nils before rebuilding a singleton
        // predicate. A nested array among multiple values is a scalar.
        let mut has_nil = false;
        loop {
            let len = values.len();
            values.retain(|v| !v.is_null());
            has_nil |= len != values.len();
            let [Value::Array(inner)] = values.as_mut_slice() else {
                break;
            };
            values = std::mem::take(inner);
        }

        // IN drops failed casts if any scalar survives. An entirely
        // invalid list needs IN (NULL), even under NOT. A single
        // overflowing integer instead represents a contradiction.
        let multiple = values.len() > 1;
        let mut invalid = false;
        let mut kept = Vec::with_capacity(values.len() + usize::from(has_nil));
        for item in values {
            match cast(item) {
                Value::Array(_) => (),
                Value::Object(_) => invalid = true,
                scalar => kept.push(scalar),
            }
        }
        if kept.is_empty() && (invalid || multiple) {
            kept.push(Self::sql_null());
        }
        if has_nil {
            kept.push(Value::Null);
        }
        Value::Array(kept)
    }
}
