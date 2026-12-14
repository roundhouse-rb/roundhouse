//! Rails' `ActiveRecord::Core#clone` for a model `lower::record_clone`
//! marked: the copy shares the original's attributes, so a column written
//! through either one reads the same through both, while every other
//! state (dirty tracking, association caches) is a shallow copy.
//!
//! A model here holds each column in its own ivar, so there is no one
//! object to share. The records a clone links instead hold one Array of
//! each other (`@__clone_peers`, which `super`'s shallow copy hands the
//! copy as it is), and every method that writes a column ivar hands the
//! columns to the others when it is done (`__share_columns`). The method
//! keeps its name and arguments; its body moves to `__unshared_<name>`.
//! A model never cloned gets none of this. A `dup` leaves the peers (`_detach_for_dup`): Rails' copy shares nothing.

use crate::dialect::{MethodDef, MethodReceiver, Model};
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol};
use crate::schema::Table;
use crate::ty::Ty;

use super::HashMap;

const PEERS: &str = "@__clone_peers";

pub(super) fn apply(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    table: Option<&Table>,
    classes: &mut HashMap<ClassId, crate::analyze::ClassInfo>,
) {
    let Some(table) = table else { return };
    let mut columns: Vec<(Symbol, Ty)> =
        table.columns.iter().map(|c| (super::schema::col_storage_name(c), super::ty_of_column_slot(c))).collect();
    // Not the columns alone: Rails' clone shares the whole attribute set, an `attribute`'s storage (and whether its
    // default is spent) with them.
    let nilable = |ty: Ty| Ty::Union { variants: vec![ty, Ty::Nil].into() };
    let defaults = super::markers::attribute_api_defaults(&model.body);
    for (name, ty) in super::markers::attribute_api_decls(&model.body) {
        if table.columns.iter().any(|c| c.name == name) || columns.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let ty = match ty.as_ref().map(|t| t.as_str()) {
            Some("string" | "text") => nilable(Ty::Str),
            Some("integer" | "big_integer") => nilable(Ty::Int),
            Some("float" | "decimal") => nilable(Ty::Float),
            Some("boolean") => nilable(Ty::Bool),
            _ => continue,
        };
        if defaults.iter().any(|(n, _)| *n == name) {
            columns.push((super::markers::default_applied_ivar(&name), nilable(Ty::Bool)));
        }
        columns.push((name, ty));
    }
    let column_ivars: crate::det::HashSet<&str> = columns.iter().map(|(n, _)| n.as_str().trim_start_matches('@')).collect();

    let mut taken: crate::det::HashSet<String> = methods.iter().map(|m| m.name.as_str().to_string()).collect();
    let mut added: Vec<MethodDef> = Vec::new();
    for (index, method) in methods.iter_mut().enumerate() {
        if method.receiver != MethodReceiver::Instance
            || method.name.as_str() == "initialize"
            || !writes_any(&method.body, &column_ivars)
            || !forwardable(method)
        {
            continue;
        }
        let mut inner = unshared_name(index, method.name.as_str());
        while taken.contains(&inner) {
            inner.push('_');
        }
        taken.insert(inner.clone());
        // A `yield` with no `&block` named: the wrapper names one, or the moved body would yield to nothing.
        let names_block = method.block_param.is_none() && yields(&method.body);
        let mut args = forwarded_args(method);
        if names_block {
            args = if args.is_empty() { "&__shared_block".to_string() } else { format!("{args}, &__shared_block") };
        }
        let formals = if names_block { "(&__shared_block)" } else { "" };
        // `ensure`: a writer that raises after a write has still written it, and Rails' peers would read it.
        let source = format!(
            "def __wrap{formals}\n  begin\n    {inner}({args})\n  ensure\n    __share_columns\n  end\nend\n"
        );
        let mut parsed = crate::runtime_src::parse_methods(&source)
            .unwrap_or_else(|e| panic!("clone_share wrapper for `{}` does not parse: {e}", method.name.as_str()));
        let wrapper = parsed.remove(0);
        let mut moved = method.clone();
        moved.name = Symbol::from(inner.as_str());
        if names_block {
            moved.block_param = wrapper.block_param.clone();
            method.block_param = wrapper.block_param;
        }
        method.body = wrapper.body;
        if let Some(info) = classes.get_mut(&model.name)
            && let Some(sig) = info.instance_methods.get(&method.name).cloned()
        {
            info.instance_methods.insert(moved.name.clone(), sig);
        }
        added.push(moved);
    }
    methods.extend(added);

    // Positional names, not the columns': a column may be named like a keyword (`end`), which no local can be.
    let params = (0..columns.len()).map(|i| format!("v{i}")).collect::<Vec<_>>();
    let assigns = params.iter().zip(&columns).map(|(p, (ivar, _))| format!("  @{} = {p}\n", ivar.as_str().trim_start_matches('@'))).collect::<String>();
    let source = format!(
        "def clone\n  {PEERS} = [self] if {PEERS}.nil?\n  copy = super\n  {PEERS} << copy\n  copy\nend\n\
         def __share_columns\n  peers = {PEERS}\n  return nil if peers.nil?\n  \
         peers.each {{ |peer| peer.__adopt_columns({ivars}) unless peer.equal?(self) }}\n  nil\nend\n\
         def __adopt_columns({list})\n{assigns}  nil\nend\n\
         def _detach_for_dup\n  {PEERS} = nil\n  nil\nend\n",
        ivars = columns.iter().map(|(n, _)| format!("@{}", n.as_str().trim_start_matches('@'))).collect::<Vec<_>>().join(", "),
        list = params.join(", "),
    );
    let synth = crate::runtime_src::parse_methods(&source)
        .unwrap_or_else(|e| panic!("clone_share methods for `{}` do not parse: {e}", model.name.0.as_str()));
    let model_ty = Ty::Class { id: model.name.clone(), args: vec![].into() };
    if let Some(info) = classes.get_mut(&model.name) {
        info.instance_methods.insert(Symbol::from("clone"), super::fn_sig(vec![], model_ty));
        info.instance_methods.insert(Symbol::from("__share_columns"), super::fn_sig(vec![], Ty::Nil));
        info.instance_methods.insert(Symbol::from("_detach_for_dup"), super::fn_sig(vec![], Ty::Nil));
        info.instance_methods.insert(
            Symbol::from("__adopt_columns"),
            super::fn_sig(params.iter().zip(&columns).map(|(p, (_, ty))| (Symbol::from(p.as_str()), ty.clone())).collect(), Ty::Nil),
        );
    }
    methods.extend(synth);
}

fn yields(expr: &Expr) -> bool {
    let mut found = matches!(&*expr.node, ExprNode::Yield { .. });
    expr.node.for_each_child(&mut |child| found = found || yields(child));
    found
}

fn writes_any(expr: &Expr, ivars: &crate::det::HashSet<&str>) -> bool {
    let hit = match &*expr.node {
        ExprNode::Assign { target: LValue::Ivar { name }, .. }
        | ExprNode::OpAssign { target: LValue::Ivar { name }, .. } => ivars.contains(name.as_str().trim_start_matches('@')),
        _ => false,
    };
    let mut found = hit;
    expr.node.for_each_child(&mut |child| found = found || writes_any(child, ivars));
    found
}

// Not a method whose formals cannot be spelled again at the call (`...`, an anonymous block, an unsupported one).
fn forwardable(method: &MethodDef) -> bool {
    method.unsupported_formals.is_none()
        && !method.has_anonymous_block
        && method.params.iter().all(|p| !p.forwarding)
}

fn forwarded_args(method: &MethodDef) -> String {
    let mut out: Vec<String> = method
        .params
        .iter()
        .map(|p| {
            let n = p.name.as_str();
            if p.from_kwrest {
                format!("**{n}")
            } else if p.keyword {
                format!("{n}: {n}")
            } else if p.rest {
                format!("*{n}")
            } else {
                n.to_string()
            }
        })
        .collect();
    if let Some(b) = &method.block_param {
        out.push(format!("&{}", b.name.as_str()));
    }
    out.join(", ")
}

// Every character outside an identifier's spelled out, so an operator's name (`[]=`, `-@`) makes one too; the index
// keeps two names that spell out alike (`token=`, `token_3d`) apart.
fn unshared_name(index: usize, name: &str) -> String {
    let stem: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_string() } else { format!("_{:x}", c as u32) })
        .collect();
    format!("__unshared{index}_{stem}")
}
