//! What a strict target passes a route helper in an app where a model writes its own `to_param` (#1907).
//!
//! Such a model's segment is a String, and Rails fills it with the record's `to_param` wherever the URL is made. The
//! controllers, views, jbuilder templates and tests of the app are lowered one by one, so each asks [`RouteSlugs`]
//! once its bodies are typed. An app without such a model has none, and its output is as it was.

use crate::App;
use crate::build_target::BuildTarget;
use crate::diagnostic::Diagnostic;
use crate::dialect::{LibraryClass, MethodReceiver};
use crate::expr::{Expr, ExprNode};
use crate::lower::controller_to_library::rewrites::{passes_a_record, project_route_helper_ids_in_place, read_of, to_s_of};
use crate::ident::Symbol;
use crate::lower::routes;
use crate::ty::Ty;

pub struct RouteSlugs {
    /// Per helper, whether each segment takes the id. Any other is declared a String.
    pub segments: crate::det::HashMap<String, Vec<bool>>,
    models: crate::det::HashSet<String>,
    direct: crate::det::HashSet<String>,
}

impl RouteSlugs {
    pub fn of(app: &App) -> Option<Self> {
        let models = slug_records(&app.models);
        (!models.is_empty()).then(|| Self { segments: segments(app), models, direct: routes::direct_helper_names(app) })
    }

    /// Fills the segments of every helper call in a typed body. Whether it changed any, for the caller to type again.
    pub fn project(&self, body: &mut Expr) -> bool {
        let projected = project_route_helper_ids_in_place(body, &self.direct, &self.models, &self.segments);
        fill_string_segments(body, &self.segments, &self.direct, &self.models) || projected
    }

    pub fn project_classes(&self, classes: &mut [LibraryClass], mut retype: impl FnMut(&mut crate::dialect::MethodDef)) {
        for method in classes.iter_mut().flat_map(|c| c.methods_mut()) {
            if self.project(&mut method.body) {
                retype(method);
            }
        }
    }
}

/// A `to_param` that may answer nil (`def to_param; slug; end` over a nullable column), which Rails refuses to build a
/// URL from: a target whose String holds no nil takes none in a segment.
pub(crate) fn refuse_nilable(app: &App, target: BuildTarget) -> Vec<Diagnostic> {
    if !matches!(target, BuildTarget::Rust | BuildTarget::Kotlin | BuildTarget::Crystal | BuildTarget::Swift) {
        return Vec::new();
    }
    let nilable = |ty: &Ty| matches!(ty, Ty::Nil) || matches!(ty, Ty::Union { variants } if variants.contains(&Ty::Nil));
    app.models
        .iter()
        .flat_map(|model| model.methods().map(move |m| (model, m)))
        .filter(|(_, m)| m.name.as_str() == "to_param" && m.receiver == MethodReceiver::Instance)
        .filter(|(model, m)| {
            let declared = app.rbs_signatures.get(&model.name).and_then(|s| s.get(&m.name));
            match declared {
                Some(Ty::Fn(f)) => nilable(&f.ret),
                _ => m.body.ty.as_ref().is_some_and(nilable),
            }
        })
        .map(|(model, m)| {
            let detail = format!("`{}#to_param` may answer nil; `.to_s` makes it a String here", model.name.0);
            Diagnostic::unsupported(m.name_span, Some(Symbol::from(target.as_str())), "nilable to_param", detail)
        })
        .collect()
}

/// The classes a record at a String segment answers `to_param` as: the models that write one, and the abstract classes
/// a lookup may be typed as (`Article.last` as an `ActiveRecord::Base`), where any record answers its own.
pub(crate) fn slug_records(models: &[crate::dialect::Model]) -> crate::det::HashSet<String> {
    let mut out = routes::own_to_param_models(models);
    if !out.is_empty() {
        let bases = models.iter().filter(|m| crate::lower::model_to_library::markers::is_abstract_class(m));
        out.extend(bases.map(|m| m.name.0.to_string()).chain(["ActiveRecord::Base", "Base"].map(String::from)));
    }
    out
}

/// `routes::helper_id_segments`, as the strict helpers declare their segments: one a model's own `to_param`, a uuid
/// key or a call site makes a String takes no id.
pub fn strict_id_segments(app: &App) -> crate::det::HashMap<String, Vec<bool>> {
    if routes::own_to_param_models(&app.models).is_empty() { routes::helper_id_segments(app) } else { segments(app) }
}

fn segments(app: &App) -> crate::det::HashMap<String, Vec<bool>> {
    let mut out = routes::helper_id_segments(app);
    for helper in crate::lower::lower_routes_to_library_functions(app) {
        let Some(Ty::Fn(f)) = &helper.signature else { continue };
        let name = helper.name.as_str();
        // A format variant (`article_json_path`) takes what its route's helper does.
        let base = std::iter::successors(name.strip_suffix("_path"), |n| n.rsplit_once('_').map(|(stem, _)| stem))
            .find_map(|stem| out.get(&format!("{stem}_path")));
        let Some(base) = base else { continue };
        let shape = base.iter().enumerate().map(|(i, id)| *id && f.params.get(i).is_none_or(|p| !is_text(&p.ty))).collect();
        out.insert(name.to_string(), shape);
    }
    out
}

fn is_text(ty: &Ty) -> bool {
    matches!(ty.peel_nilable(), Ty::Str)
}

/// `article_path(comment.article_id)`: Rails writes an Integer with `to_s`, and a segment declared a String takes no
/// other. A record nothing types (`@article`, which a helper method assigns) is known by its own name or its helper's.
pub(crate) fn fill_string_segments(
    e: &mut Expr,
    segments: &crate::det::HashMap<String, Vec<bool>>,
    direct: &crate::det::HashSet<String>,
    models: &crate::det::HashSet<String>,
) -> bool {
    let mut changed = false;
    e.node.for_each_child_mut(&mut |c| changed |= fill_string_segments(c, segments, direct, models));
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &mut *e.node else { return changed };
    if !matches!(&*recv.node, ExprNode::Const { path } if matches!(path.as_slice(), [only] if only.as_str() == "RouteHelpers"))
        || direct.contains(method.as_str())
    {
        return changed;
    }
    let Some(shape) = segments.get(method.as_str()) else { return changed };
    let helper = method.as_str().trim_end_matches("_path").to_string();
    for (at, arg) in args.iter_mut().zip(shape).enumerate().filter(|(_, (_, id))| !**id).map(|(at, (arg, _))| (at, arg)) {
        let named = match &*arg.node {
            ExprNode::Ivar { name } => models.contains(&crate::naming::singularize_camelize(name.as_str())),
            _ => false,
        };
        let by_helper = || at + 1 == shape.len() && routes::id_models("", &helper).iter().any(|m| models.contains(m));
        let untyped = arg.ty.as_ref().is_none_or(|t| matches!(t, Ty::Untyped | Ty::Var { .. }));
        if untyped && passes_a_record(arg) && (named || by_helper()) {
            *arg = Expr { ty: Some(Ty::Str), ..read_of(arg, "to_param") };
            changed = true;
        }
        let id_read = matches!(&*arg.node, ExprNode::Send { recv: Some(_), method, args, .. } if method.as_str() == "id" && args.is_empty());
        if matches!(arg.ty, Some(Ty::Int | Ty::Sym)) || (arg.ty.is_none() && id_read) {
            let span = arg.span;
            let written = std::mem::replace(arg, Expr::new(span, ExprNode::Seq { exprs: Vec::new() }));
            *arg = Expr { ty: Some(Ty::Str), ..to_s_of(written) };
            changed = true;
        } else {
            changed |= call_on_the_record(arg);
        }
    }
    changed
}

/// `comment.article.to_param` as a call (Python reads one without parentheses as the method itself), and on the record
/// where the association may be nil: Rails raises for a nil there, and Rust and Kotlin take no `to_param` of one.
fn call_on_the_record(arg: &mut Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, parenthesized, .. } = &mut *arg.node else { return false };
    if method.as_str() != "to_param" || !args.is_empty() {
        return false;
    }
    *parenthesized = true;
    let Some(record) = recv.ty.as_ref().map(Ty::peel_nilable).filter(|t| matches!(t, Ty::Class { .. })).cloned() else { return false };
    if recv.ty.as_ref() == Some(&record) {
        return false;
    }
    let span = recv.span;
    let value = std::mem::replace(recv, Expr::new(span, ExprNode::Seq { exprs: Vec::new() }));
    *recv = Expr { ty: Some(record.clone()), ..Expr::new(span, ExprNode::Cast { value, target_ty: record }) };
    true
}

/// What fills segment `at` of `<helper>_path` in a test the emitter renders from its source.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TestSegment {
    /// The value as it stands: a record's `id`.
    Id,
    /// A record's `to_param`.
    ToParam,
    /// The value's text.
    Text,
}

pub fn test_segments(app: &App, helper: &str) -> impl Fn(usize) -> TestSegment + use<> {
    let slugs = RouteSlugs::of(app);
    let name = format!("{helper}_path");
    let own = slugs.as_ref().and_then(|_| routes::own_to_param_segments(app).remove(&name)).unwrap_or_default();
    let shape = slugs.filter(|s| !s.direct.contains(&name)).and_then(|mut s| s.segments.remove(&name)).unwrap_or_default();
    move |at| match (own.get(at), shape.get(at)) {
        (Some(true), _) => TestSegment::ToParam,
        (_, Some(false)) => TestSegment::Text,
        _ => TestSegment::Id,
    }
}
