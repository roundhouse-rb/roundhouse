impl<M> ModelDescriptor<M> {
    fn preload_associations(&self, mut owners: Vec<M>, names: Vec<String>) -> Vec<M> {
        for name in names {
            self.load_path.unwrap()(&mut owners, &name);
        }
        owners
    }
}
fn load_edge<M: Clone>(
    parents: Vec<Vec<i64>>,
    key: &str,
    filter: fn(HashMap<String, Value>) -> Relation<M>,
    fk: fn(&M) -> Option<i64>,
) -> Vec<Vec<M>> {
    let mut by_key = HashMap::<i64, Vec<M>>::new();
    let mut keys = vec![];
    for &id in parents.iter().flatten() {
        if by_key.insert(id, vec![]).is_none() {
            keys.push(id);
        }
    }
    if !keys.is_empty() {
        for row in filter(HashMap::from([(key.to_owned(), Value::from(keys))])).to_a() {
            if let Some(id) = fk(&row) {
                by_key.entry(id).or_default().push(row);
            }
        }
    }
    parents
        .into_iter()
        .map(|ids| ids.into_iter().flat_map(|id| by_key[&id].clone()).collect())
        .collect()
}
use crate::hash_ext::merge_attrs;
impl<M> ModelDescriptor<M> {
    fn build(&self, attributes: HashMap<String, Value>) -> M {
        assert!(
            self.saved_owner,
            "cannot create through an unsaved association owner"
        );
        self.create.as_ref().expect("missing model constructor")(attributes)
    }
    fn persist(&self, mut row: M) -> M {
        self.persist.expect("missing model save")(&mut row);
        row
    }
}
