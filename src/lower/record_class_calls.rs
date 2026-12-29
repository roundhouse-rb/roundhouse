//! Not left to the runtime: `Pen.build` is no method of its Base, whose `new` each model types for itself, and
//! `record.becomes(User)` has no body that one `klass` parameter could type.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{MethodDef, MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

const BECOMES_OF: &str = "__becomes_of";

struct Classes {
    /// Each model, and each class under one, with the model whose table it reads.
    tables: HashMap<ClassId, ClassId>,
    own_build: HashSet<ClassId>,
    own_becomes: HashSet<ClassId>,
}

impl Classes {
    fn new(app: &App) -> Self {
        let mut tables: HashMap<ClassId, ClassId> = app.models.iter().map(|m| (m.name.clone(), m.name.clone())).collect();
        loop {
            let under: Vec<(ClassId, ClassId)> = app
                .library_classes
                .iter()
                .filter(|lc| !tables.contains_key(&lc.name))
                .filter_map(|lc| Some((lc.name.clone(), tables.get(lc.parent.as_ref()?)?.clone())))
                .collect();
            if under.is_empty() {
                break;
            }
            tables.extend(under);
        }
        let own = |name: &str, side: MethodReceiver| -> HashSet<ClassId> {
            let has = |d: &MethodDef| d.receiver == side && d.name.as_str() == name;
            // A module's instance method answers for whatever includes or extends it, which this does not follow.
            let by_module = app
                .library_classes
                .iter()
                .any(|lc| lc.is_module && lc.methods().any(|d| d.receiver == MethodReceiver::Instance && d.name.as_str() == name));
            let mut own: HashSet<ClassId> = app.models.iter().filter(|m| by_module || m.methods().any(has)).map(|m| m.name.clone()).collect();
            own.extend(app.library_classes.iter().filter(|lc| !lc.is_module && lc.methods().any(has)).map(|lc| lc.name.clone()));
            loop {
                let under: Vec<ClassId> = app
                    .library_classes
                    .iter()
                    .filter(|lc| !own.contains(&lc.name) && lc.parent.as_ref().is_some_and(|p| own.contains(p)))
                    .map(|lc| lc.name.clone())
                    .collect();
                if under.is_empty() {
                    break own;
                }
                own.extend(under);
            }
        };
        let own_build = own("build", MethodReceiver::Class);
        let own_becomes = own("becomes", MethodReceiver::Instance);
        Classes { tables, own_build, own_becomes }
    }

    fn named(&self, e: &Expr) -> Option<ClassId> {
        let ExprNode::Const { path } = &*e.node else { return None };
        let name: Vec<&str> = path.iter().map(|s| s.as_str().trim_start_matches("::")).filter(|s| !s.is_empty()).collect();
        let id = ClassId(Symbol::from(name.join("::")));
        self.tables.contains_key(&id).then_some(id)
    }
}

pub(crate) fn apply(app: &mut App) {
    let classes = Classes::new(app);
    let mut becoming: HashSet<ClassId> = HashSet::default();
    super::for_each_sided_hook_body(app, &mut |owner, side, body| {
        rewrite(body, &classes, Owner { class: owner, side }, &mut becoming);
    });
    // Not by the walk above, which gives a library class's method no side: `class Memo < Note; def self.blank = build`.
    for lc in &mut app.library_classes {
        let class = lc.name.clone();
        for method in lc.methods_mut() {
            let side = Some(method.receiver);
            rewrite(&mut method.body, &classes, Owner { class: Some(&class), side }, &mut becoming);
        }
    }
    for view in &mut app.views {
        rewrite(&mut view.body, &classes, Owner::default(), &mut becoming);
    }
    super::for_each_test_body(app, &mut |body| rewrite(body, &classes, Owner::default(), &mut becoming));
    synthesize(app, &classes, &becoming);
}

#[derive(Clone, Copy, Default)]
struct Owner<'a> {
    class: Option<&'a ClassId>,
    side: Option<MethodReceiver>,
}

impl<'a> Owner<'a> {
    fn model(&self, classes: &Classes, side: MethodReceiver) -> Option<&'a ClassId> {
        self.class.filter(|c| self.side == Some(side) && classes.tables.contains_key(*c))
    }
}

fn rewrite(e: &mut Expr, classes: &Classes, owner: Owner<'_>, becoming: &mut HashSet<ClassId>) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, classes, owner, becoming));
    let ExprNode::Send { recv, method, args, block, .. } = &mut *e.node else { return };
    match method.as_str() {
        "build" => {
            let class = match recv {
                Some(r) if !matches!(&*r.node, ExprNode::SelfRef) => classes.named(r),
                _ => owner.model(classes, MethodReceiver::Class).cloned(),
            };
            // An Array of attributes builds a record from each.
            let many = args.first().is_some_and(|a| matches!(&*a.node, ExprNode::Array { .. }) || matches!(a.ty, Some(Ty::Array { .. })));
            if class.is_some_and(|c| !classes.own_build.contains(&c)) && args.len() <= 1 && !many {
                *method = Symbol::from("new");
            }
        }
        // Not a class's own (`Desk.becomes(Note)`), nor one a class method calls bare.
        "becomes"
            if args.len() == 1
                && block.is_none()
                && match recv.as_ref() {
                    Some(r) if !matches!(&*r.node, ExprNode::SelfRef) => !matches!(&*r.node, ExprNode::Const { .. }),
                    _ => owner.model(classes, MethodReceiver::Instance).is_some(),
                } =>
        {
            let Some(target) = classes.named(&args[0]) else { return };
            // With no type to say whose method it is, an app's own `becomes` may be the one called.
            let class = match recv.as_ref() {
                Some(r) if !matches!(&*r.node, ExprNode::SelfRef) => match r.ty.as_ref().map(Ty::peel_nilable) {
                    Some(Ty::Class { id, .. }) => Some(id),
                    _ => None,
                },
                _ => owner.class,
            };
            let own = class.map_or(!classes.own_becomes.is_empty(), |c| classes.own_becomes.contains(c));
            if own {
                return;
            }
            let source = recv.take().unwrap_or_else(|| Expr::new(e.span, ExprNode::SelfRef));
            *recv = Some(args.remove(0));
            args.push(source);
            *method = Symbol::from(BECOMES_OF);
            becoming.insert(target);
        }
        _ => {}
    }
}

fn synthesize(app: &mut App, classes: &Classes, becoming: &HashSet<ClassId>) {
    let mut made: HashMap<ClassId, MethodDef> = HashMap::default();
    for class in becoming {
        let base = &classes.tables[class];
        let Some(model) = app.models.iter().find(|m| &m.name == base) else { continue };
        let columns = app.schema.tables.get(&model.table.0).map(|t| t.columns.as_slice()).unwrap_or_default();
        let copy = |value: &dyn Fn(&str) -> String| -> String {
            columns
                .iter()
                .filter(|c| c.name.as_str() != "id")
                .map(|c| format!("  record[:{0:?}] = {1}\n", c.name.as_str(), value(&format!("{:?}", c.name.as_str()))))
                .collect()
        };
        let (saved, current) = (copy(&|c| format!("source.attribute_in_database({c})")), copy(&|c| format!("source[:{c}]")));
        let source = format!(
            "def self.{BECOMES_OF}(source)\n  record = {}.new\n  if source.persisted? && source.changed?\n{saved}    record.id = source.id\n    \
             record.mark_persisted!\n    record._note_hydrated\n  end\n{current}  record.id = source.id\n  if source.persisted? && !source.changed?\n    \
             record.mark_persisted!\n    record._note_hydrated\n  end\n  record._take_errors(source)\n  record\nend\n",
            class.0.as_str(),
        );
        let mut method = crate::runtime_src::parse_methods(&source).expect("becomes source parses").remove(0);
        method.enclosing_class = Some(class.0.clone());
        let ty = |id: &ClassId| Ty::Class { id: id.clone(), args: vec![].into() };
        method.signature = Some(super::typing::fn_sig(vec![(Symbol::from("source"), ty(base))], ty(class)));
        made.insert(class.clone(), method);
    }
    for model in &mut app.models {
        if let Some(method) = made.remove(&model.name) {
            model.body.push(ModelBodyItem::Method { method, leading_comments: vec![], leading_blank_line: true });
        }
    }
    for lc in &mut app.library_classes {
        if let Some(method) = made.remove(&lc.name) {
            lc.add_method(method);
        }
    }
}
