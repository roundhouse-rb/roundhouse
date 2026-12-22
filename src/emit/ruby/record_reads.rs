//! What a page asks of the records it reads, answered without building it again each time.
//!
//! A chain on an association (`room.messages.where(…)`) asks each row `has_attribute?` before it seats the owner on
//! it (`inverse_seating`), which reads the model's lists of columns. The shared model lowering writes a list in the
//! shape every target lowers, an Array built by the method that answers it: on a Ruby VM, two new Arrays per row.
//! A `belongs_to` preload reads each row's key with `record[:creator_id]`, whose `case name.to_s` copies the name.
//!
//! CRuby and JRuby trees only, last of the model passes: the strict targets and Spinel keep the shared shape.

use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

/// The class-level lists of column names a record's reads consult.
const NAME_LISTS: [&str; 2] = ["schema_columns", "schema_attribute_api_names"];

pub(super) fn apply(lcs: &mut [LibraryClass]) {
    for method in lcs.iter_mut().flat_map(|lc| lc.methods.iter_mut()) {
        freeze_name_list(method);
        compare_a_symbol_by_its_name(method);
    }
}

/// `[:id, :title]` -> `[:id, :title].freeze`: a literal of names frozen where it is written is one Array on CRuby,
/// made when the method is compiled. Only a body that is nothing but a list of names, so a method that computes
/// its answer keeps computing it.
fn freeze_name_list(method: &mut MethodDef) {
    if method.receiver != MethodReceiver::Class || !NAME_LISTS.contains(&method.name.as_str()) {
        return;
    }
    let ExprNode::Array { elements, .. } = &*method.body.node else { return };
    if !elements.iter().all(|e| matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { .. } })) {
        return;
    }
    let list = method.body.clone();
    let freeze = Symbol::from("freeze");
    let frozen = ExprNode::Send { recv: Some(list.clone()), method: freeze, args: vec![], block: None, parenthesized: false };
    method.body = Expr { node: Box::new(frozen), ..list };
}

/// `name = name.name if name.is_a?(Symbol)` before the `case name.to_s` of a model's `[]`: `Symbol#name` is the
/// Symbol's own frozen String, where `to_s` copies it, and `to_s` of a String is that String. Only where nothing
/// else in the method reads the name, as an app's own `[]` may.
fn compare_a_symbol_by_its_name(method: &mut MethodDef) {
    if method.receiver != MethodReceiver::Instance || method.name.as_str() != "[]" {
        return;
    }
    let [param] = method.params.as_slice() else { return };
    let name = param.name.as_str();
    let ExprNode::Case { scrutinee, .. } = &*method.body.node else { return };
    let ExprNode::Send { recv: Some(recv), method: called, args, block: None, .. } = &*scrutinee.node else { return };
    let compares_name = matches!(&*recv.node, ExprNode::Var { name: read, .. } if read.as_str() == name)
        && called.as_str() == "to_s"
        && args.is_empty();
    if !compares_name || uses(&method.body, name) != 1 {
        return;
    }
    let take_name = format!("def key({name})\n  {name} = {name}.name if {name}.is_a?(Symbol)\nend\n");
    let mut parsed = crate::runtime_src::parse_methods(&take_name).expect("record_reads: generated source parses");
    let case = method.body.clone();
    method.body = Expr::new(case.span, ExprNode::Seq { exprs: vec![parsed.remove(0).body, case] });
}

/// How many times `e` reads the parameter `name`, or passes it on through a bare `super`.
fn uses(e: &Expr, name: &str) -> usize {
    let mut count = match &*e.node {
        ExprNode::Var { name: read, .. } => usize::from(read.as_str() == name),
        ExprNode::Super { .. } => 1,
        _ => 0,
    };
    e.node.for_each_child(&mut |child| count += uses(child, name));
    count
}
