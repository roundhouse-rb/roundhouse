impl ActiveRecord {
    fn execute_ddl(&self, sql: impl AsRef<str>) {
        Db::exec(sql.as_ref());
    }
    fn changes(&self) -> i64 {
        Db::changes()
    }
}
impl<M> ModelDescriptor<M> {
    fn table_name(&self) -> String {
        self.raw_table.clone()
    }
    fn _written_sql(&self, key: impl AsRef<str>, value: impl Into<Value>) -> String {
        assert!(self.schema_columns().iter().any(|k| k == key.as_ref()));
        let v = value.into();
        if v.is_null() {
            "NULL".into()
        } else {
            ActiveRecord::adapter().escape_value(v)
        }
    }
    fn _lock_column(&self) -> String {
        String::new()
    }
    fn _lock_bump_sql(&self) -> String {
        unreachable!()
    }
}
impl<M: Clone> Relation<M> {
    pub fn update_all<K: ToString, V: Into<Value>>(&mut self, map: HashMap<K, V>) -> i64 {
        self.update_fields(conditions(map))
    }
}

pub struct BatchWrites<M>(Relation<M>, i64);

impl<M: Clone> Relation<M> {
    pub fn in_batches(self, size: i64) -> BatchWrites<M> {
        BatchWrites(self, size)
    }
}

impl<M: Clone> BatchWrites<M> {
    pub fn update_all<K: ToString, V: Into<Value>>(mut self, values: HashMap<K, V>) -> i64 {
        self.0.write_in_batches(self.1, conditions(values), false)
    }
    pub fn delete_all(mut self) -> i64 {
        self.0.write_in_batches(self.1, HashMap::new(), true)
    }
}

pub enum TransactionOutcome {
    Commit,
    Rollback,
}
impl TransactionOutcome {
    pub fn commit() -> Self {
        Self::Commit
    }
    pub fn rollback() -> Self {
        Self::Rollback
    }
}
macro_rules! bind_transaction {
    ($model:ty) => {
        impl $model {
            pub fn transaction(block: impl FnOnce() -> TransactionOutcome) {
                Db::write_transaction(|| matches!(block(), TransactionOutcome::Commit))
                    .expect("SQLite write transaction");
            }
        }
    };
}
