//! Not left to `apply_alias_methods`: its copy comes after the actions, filters and templates are settled (#2651).

use crate::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{Action, Controller, ControllerBodyItem, MethodReceiver, MethodVisibility};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};

fn name_of(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Visibility {
    after_private: bool,
    public: HashMap<Symbol, bool>,
}

impl Visibility {
    pub(super) fn is_public(&self, name: &Symbol) -> bool {
        self.public.get(name).copied().unwrap_or(false)
    }

    pub(super) fn run(&mut self, item: &ControllerBodyItem) -> Option<()> {
        match item {
            ControllerBodyItem::PrivateMarker { .. } => self.after_private = true,
            ControllerBodyItem::Action { action, .. } => {
                self.public.insert(action.name.clone(), !self.after_private);
            }
            ControllerBodyItem::Unknown { expr, .. } => {
                let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { return Some(()) };
                match method.as_str() {
                    "private" | "protected" | "public" => {
                        let public = method.as_str() == "public";
                        if args.is_empty() {
                            self.after_private = !public;
                        }
                        for arg in args {
                            let names = match (&*arg.node, arg.nested_def()) {
                                (_, Some(def)) => vec![def.name.clone()],
                                (ExprNode::Array { elements, .. }, None) => elements.iter().map(name_of).collect::<Option<Vec<_>>>()?,
                                _ => vec![name_of(arg)?],
                            };
                            self.public.extend(names.into_iter().map(|name| (name, public)));
                        }
                    }
                    "alias_method" => {
                        if let [to, from] = args.as_slice()
                            && let (Some(to), Some(from)) = (name_of(to), name_of(from))
                        {
                            let public = self.is_public(&from);
                            self.public.insert(to, public);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Some(())
    }
}

pub(super) fn make_actions(app: &mut App, routed: &HashMap<ClassId, HashSet<Symbol>>) {
    let App { controllers, library_classes, concern_spliced_actions, .. } = app;
    for controller in controllers {
        let Some(routed) = routed.get(&controller.name) else { continue };
        let is_alias = |item: &ControllerBodyItem| {
            matches!(item, ControllerBodyItem::Unknown { expr, .. }
                if matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "alias_method"))
        };
        if !controller.body.iter().any(is_alias) {
            continue;
        }
        // Not the copy's place: the splice puts a concern's public helper behind `private` too.
        let spliced: Vec<(Symbol, bool)> = concern_spliced_actions
            .get(&controller.name)
            .into_iter()
            .flatten()
            .filter_map(|(name, module)| {
                let def = library_classes
                    .iter()
                    .filter(|lc| lc.name == *module)
                    .flat_map(|lc| lc.methods())
                    .rfind(|m| m.name == *name && matches!(m.receiver, MethodReceiver::Instance))?;
                Some((name.clone(), matches!(def.visibility, MethodVisibility::Public)))
            })
            .collect();
        promote(controller, routed, spliced);
    }
}

pub(super) fn reads_method_name(action: &Action) -> bool {
    let defaults = action.opt_params.iter().map(|(_, default)| default).chain(action.kw_params.iter().filter_map(|(_, default)| default.as_ref()));
    defaults.chain([&action.body]).any(reads_name)
}

fn reads_name(e: &crate::expr::Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { recv: None, method, args, .. } if args.is_empty() && method.as_str() == "__method__");
    e.node.for_each_child(&mut |c| found |= reads_name(c));
    found
}

fn promote(controller: &mut Controller, routed: &HashSet<Symbol>, spliced: Vec<(Symbol, bool)>) {
    let defined: HashSet<Symbol> = controller.actions().map(|a| a.name.clone()).collect();
    let from_concern: HashMap<Symbol, bool> = spliced.into_iter().filter(|(name, _)| defined.contains(name)).collect();
    let mut methods: HashMap<Symbol, Action> =
        controller.actions().filter(|a| from_concern.contains_key(&a.name)).map(|a| (a.name.clone(), a.clone())).collect();
    let mut visibility = Visibility { public: from_concern.clone(), ..Visibility::default() };
    let mut promoted: HashMap<usize, Action> = HashMap::default();
    let mut times: HashMap<Symbol, usize> = HashMap::default();
    let mut refused: Vec<(Symbol, crate::diagnostic::Diagnostic)> = Vec::new();
    let mut undefined: HashSet<Symbol> = HashSet::default();
    for (index, item) in controller.body.iter().enumerate() {
        if visibility.run(item).is_none() {
            return;
        }
        match item {
            ControllerBodyItem::Action { action, .. } => match from_concern.get(&action.name) {
                Some(&public) => {
                    visibility.public.insert(action.name.clone(), public);
                }
                None => {
                    methods.insert(action.name.clone(), action.clone());
                }
            },
            ControllerBodyItem::Unknown { expr, .. } => {
                let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
                if method.as_str() == "undef_method" {
                    undefined.extend(args.iter().filter_map(name_of));
                }
                if method.as_str() != "alias_method" {
                    continue;
                }
                let [to, from] = args.as_slice() else { continue };
                let (Some(to), Some(from)) = (name_of(to), name_of(from)) else { continue };
                *times.entry(to.clone()).or_default() += 1;
                refused.retain(|(name, _)| *name != to);
                let Some(mut copy) = methods.get(&from).cloned() else {
                    methods.remove(&to);
                    continue;
                };
                copy.name = to.clone();
                copy.name_span = crate::span::Span::synthetic();
                methods.insert(to.clone(), copy.clone());
                if routed.contains(&to) && !defined.contains(&to) {
                    let by_name = if super::app::calls_super(&copy.body) || super::app::defaults_call_super(&copy) {
                        Some("`super` Ruby looks up")
                    } else if reads_method_name(&copy) {
                        Some("`__method__` Ruby answers")
                    } else {
                        None
                    };
                    if let Some(by_name) = by_name {
                        refused.push((
                            to.clone(),
                            crate::diagnostic::Diagnostic::unsupported(
                                expr.span,
                                None,
                                "alias",
                                format!("the action `{}` is an alias of `{}`, whose {by_name} as `{}`, which the copy cannot", to.as_str(), from.as_str(), from.as_str()),
                            ),
                        ));
                        continue;
                    }
                    promoted.insert(index, copy);
                }
            }
            _ => {}
        }
    }
    // Not decided at the alias: a later `private :saved` or second alias of the name has the last word.
    let stays = |name: &Symbol| visibility.is_public(name) && !undefined.contains(name);
    refused.into_iter().filter(|(name, _)| stays(name)).for_each(|(_, d)| super::prism::push(d));
    promoted.retain(|_, action| stays(&action.name) && times.get(&action.name) == Some(&1));
    if promoted.is_empty() {
        return;
    }
    let marker = controller.body.iter().position(|item| matches!(item, ControllerBodyItem::PrivateMarker { .. }));
    let (mut public, mut private) = (Vec::with_capacity(controller.body.len()), Vec::new());
    for (index, item) in std::mem::take(&mut controller.body).into_iter().enumerate() {
        match promoted.remove(&index) {
            Some(action) => public.push(ControllerBodyItem::Action { action, leading_comments: Vec::new(), leading_blank_line: true }),
            None if marker.is_some_and(|at| index >= at) => private.push(item),
            None => public.push(item),
        }
    }
    public.append(&mut private);
    controller.body = public;
}
