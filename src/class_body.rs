//! The statements that ran on a class, in one list.
//!
//! A source offset doesn't say what ran before what: a Concern's `included do`
//! runs at the `include`, and a class macro's body at its call.
//! `LibraryClass::ran` says it. The walk of the body adds each statement as it
//! takes it, a block what it runs at the `include`, and an expanded macro what
//! it ran in place of its call. A model's is read off its body ([`of_model`]).
//!
//! The list holds the statements itself, and no other list does: the class's
//! methods ([`ClassBody::methods`]), its constants ([`ClassBody::constants`]),
//! its own `@x` and `@@x` writes ([`ClassBody::variables`]), its calls
//! ([`ClassBody::calls`]) and its includes ([`ClassBody::includes`]). A pass
//! that drops one of those has nothing to keep in step, as it is not asked for.

use serde::{Deserialize, Serialize};

use crate::det::HashMap;
use crate::dialect::{Include, MethodDef, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, LValue, Literal, MacroStep};
use crate::ident::Symbol;
use crate::span::{FileId, Span};

/// The statements that ran on a class, in run order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClassBody(Vec<BodyStatement>);

/// One statement that ran on the class, or one item of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BodyStatement {
    pub item: BodyItem,
    pub by: RanBy,
}

/// Who put a statement on the class.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum RanBy {
    /// The class body writes it.
    Class,
    /// The `include` or call at this span, which the class body writes, ran it.
    Call(Span),
    /// A pass made it or brought it from elsewhere.
    Pass,
}

impl RanBy {
    /// For what comes with a statement this one ran: the same call, so that all it ran stays together, or `own` when
    /// the class body writes the statement.
    fn or_if_written(self, own: RanBy) -> RanBy {
        if self == RanBy::Class { own } else { self }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BodyItem {
    /// A constant's name and its value, held here and nowhere else.
    Constant((Symbol, Expr)),
    /// The same of a top-level constant, which the class only hosts: the file
    /// wrote it outside any class, or in the block of a file-level
    /// `Data.define`, whose lexical scope is the top level. The class's own of
    /// the same name is another constant, which code in the class finds first.
    TopLevelConstant((Symbol, Expr)),
    /// A write to the class object's `@x` or to `@@x`. Held here and nowhere
    /// else.
    Variable(Expr),
    /// A call the class body makes that no other list takes: a gem's DSL
    /// (`rule(:name) { … }`), `extend`, `delegate`, a visibility marker.
    /// Kept as IR, so the Ruby targets replay it and a strict target reports
    /// the class unsupported; ingest ledgers each as `lower_residue`. Held
    /// here and nowhere else.
    Call(Expr),
    /// One module an `include` took, held here and nowhere else.
    Include(Include),
    /// A method, held here and nowhere else. The step is that of the macro
    /// call that defined it, whose index counts the statements ahead of it:
    /// such a method stands where the list has it, whatever its span says.
    Method(Box<MethodDef>, Option<MacroStep>),
    /// Where a method or a statement being walked is, until the list takes it
    /// in. A method may be written in a Concern or a macro.
    Listed {
        span: Span,
        /// The macro call that ran it (`ExprCold::macro_step`): two calls run
        /// one written statement twice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<MacroStep>,
    },
    /// Where a call or an `include` ran that no list holds now: a pass took it.
    /// What the pass makes of it, such as a write, is placed here, and it still
    /// says which file wrote the class.
    Dropped {
        span: Span,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<MacroStep>,
    },
}

impl BodyItem {
    pub(crate) fn method(&self) -> Option<&MethodDef> {
        match self {
            BodyItem::Method(method, _) => Some(method),
            _ => None,
        }
    }
}

impl BodyStatement {
    /// An item the class writes itself.
    pub fn own(span: Span) -> Self {
        BodyStatement { item: BodyItem::Listed { span, step: None }, by: RanBy::Class }
    }

    /// Where it is written.
    pub fn span(&self) -> Span {
        match &self.item {
            BodyItem::Constant((_, expr)) | BodyItem::TopLevelConstant((_, expr)) | BodyItem::Variable(expr) | BodyItem::Call(expr) => expr.span,
            BodyItem::Include(include) => include.span,
            BodyItem::Method(method, _) => method.name_span,
            BodyItem::Listed { span, .. } | BodyItem::Dropped { span, .. } => *span,
        }
    }

    pub fn step(&self) -> Option<MacroStep> {
        match &self.item {
            BodyItem::Constant((_, expr)) | BodyItem::TopLevelConstant((_, expr)) | BodyItem::Variable(expr) | BodyItem::Call(expr) => expr.cold().macro_step,
            BodyItem::Include(_) => None,
            BodyItem::Method(_, step) | BodyItem::Listed { step, .. } | BodyItem::Dropped { step, .. } => *step,
        }
    }

    pub fn write(&self) -> Option<&Expr> {
        match &self.item {
            BodyItem::Variable(write) => Some(write),
            _ => None,
        }
    }

    pub fn call(&self) -> Option<&Expr> {
        match &self.item {
            BodyItem::Call(call) => Some(call),
            _ => None,
        }
    }

    pub fn constant(&self) -> Option<&(Symbol, Expr)> {
        match &self.item {
            BodyItem::Constant(constant) | BodyItem::TopLevelConstant(constant) => Some(constant),
            _ => None,
        }
    }

    pub(crate) fn method(&self) -> Option<&MethodDef> {
        self.item.method()
    }

    fn method_mut(&mut self) -> Option<&mut MethodDef> {
        match &mut self.item {
            BodyItem::Method(method, _) => Some(method),
            _ => None,
        }
    }

    /// A method a pass made has no place a span could name.
    fn is_generated_method(&self) -> bool {
        self.method().is_some_and(|method| is_generated(method.name_span))
    }

    /// Takes a method out and leaves its place; false when no span names it, and the entry is to go.
    fn vacate(&mut self) -> Option<MethodDef> {
        let (span, step) = (self.method()?.name_span, self.step());
        match std::mem::replace(&mut self.item, BodyItem::Listed { span, step }) {
            BodyItem::Method(method, _) => Some(*method),
            _ => unreachable!("checked above"),
        }
    }

    /// The place a method left that no span names.
    fn is_vacated(&self) -> bool {
        matches!(self.item, BodyItem::Listed { span, .. } if is_generated(span))
    }

    pub fn include(&self) -> Option<&Include> {
        match &self.item {
            BodyItem::Include(include) => Some(include),
            _ => None,
        }
    }

    /// Only a position: the list holds no statement for it.
    fn is_position(&self) -> bool {
        matches!(self.item, BodyItem::Listed { .. } | BodyItem::Dropped { .. })
    }
}

impl ClassBody {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn statements(&self) -> &[BodyStatement] {
        &self.0
    }

    pub fn into_statements(self) -> Vec<BodyStatement> {
        self.0
    }

    /// After all that ran so far.
    pub fn push(&mut self, statement: BodyStatement) {
        self.0.push(statement);
    }

    pub fn extend(&mut self, statements: impl IntoIterator<Item = BodyStatement>) {
        self.0.extend(statements);
    }

    /// Puts each of `late` where it is written. For what one file writes on the class at one level, which runs from
    /// top to bottom: another opening, a constant beside the class.
    pub fn insert_written(&mut self, late: impl IntoIterator<Item = BodyStatement>) {
        for statement in late {
            self.0.insert(self.written_place(statement.span()), statement);
        }
    }

    /// Ahead of the first statement the class writes below `span` in its file, else at the end.
    fn written_place(&self, span: Span) -> usize {
        let below = |s: &BodyStatement| {
            let own = s.step().map_or(s.span(), |step| step.at);
            s.by == RanBy::Class && own.file == span.file && own.start > span.start
        };
        self.0.iter().position(below).unwrap_or(self.0.len())
    }

    /// Lists what a Concern's block ran on the class: behind the include at `index` of [`ClassBody::includes`] and what
    /// that has run so far. `call` is the `include` in the class body that led to it.
    pub fn note_run(&mut self, index: usize, call: Span, item: BodyItem) {
        let by = RanBy::Call(call);
        let include = self.include_position(index).expect("an include at this index");
        let last = self.0[include..].iter().rposition(|s| s.by == by).unwrap_or(0);
        self.0.insert(include + last + 1, BodyStatement { item, by });
    }

    /// Puts what calls ran in place of them: `ran` has it by the call's index
    /// in [`ClassBody::calls`]. Of a call that ran nothing, the place stays.
    pub fn replace_calls(&mut self, mut ran: HashMap<usize, Vec<BodyItem>>) {
        let mut index = 0;
        for mut statement in std::mem::take(&mut self.0) {
            let Some(call) = statement.call().map(|call| call.span) else {
                self.0.push(statement);
                continue;
            };
            let run = ran.remove(&index);
            index += 1;
            match run {
                None => self.0.push(statement),
                Some(run) if run.is_empty() => {
                    statement.item = BodyItem::Dropped { span: call, step: statement.step() };
                    self.0.push(statement);
                }
                Some(run) => {
                    let by = statement.by.or_if_written(RanBy::Call(call));
                    self.0.extend(run.into_iter().map(|item| BodyStatement { item, by }));
                }
            }
        }
    }

    /// Spans of the file that writes the class, in run order: of its constants, its methods and what a pass dropped,
    /// or of what in its body ran them. Not the writes and calls.
    pub fn own_spans(&self) -> impl Iterator<Item = Span> {
        self.0.iter().filter(|s| s.is_position() || s.constant().is_some() || s.method().is_some()).filter_map(|s| match s.by {
            RanBy::Class => Some(s.span()),
            RanBy::Call(span) => Some(span),
            RanBy::Pass => None,
        })
    }

    /// What `pick` takes of the statements, each with its place.
    pub fn placed<'a, T>(&'a self, pick: impl Fn(&'a BodyStatement) -> Option<T>) -> impl Iterator<Item = (BodyPlace, T)> {
        self.0.iter().enumerate().filter_map(move |(index, s)| Some((BodyPlace { index, behind: false }, pick(s)?)))
    }

    /// The class's methods, in run order.
    pub fn methods(&self) -> impl DoubleEndedIterator<Item = &MethodDef> + Clone {
        self.0.iter().filter_map(BodyStatement::method)
    }

    pub fn methods_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut MethodDef> {
        self.0.iter_mut().filter_map(BodyStatement::method_mut)
    }

    /// The body of each method, then the value of each constant.
    pub fn bodies_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        let (mut methods, mut constants) = (Vec::new(), Vec::new());
        for statement in &mut self.0 {
            match &mut statement.item {
                BodyItem::Method(method, _) => methods.push(&mut method.body),
                BodyItem::Constant((_, value)) | BodyItem::TopLevelConstant((_, value)) => constants.push(value),
                _ => {}
            }
        }
        methods.into_iter().chain(constants)
    }

    /// Takes in a method: in the place the list has for it, else right behind
    /// what its span came from ([`ClassBody::behind`]), else after all that
    /// ran. Never ahead of an earlier definition of its name, which it
    /// replaces. A pass that knows where else its methods run puts them there
    /// ([`ClassBody::insert_methods`]).
    ///
    /// Not always at the end, so a method's index can change: a pass that holds
    /// some adds its methods once it is done with them.
    pub fn add_method(&mut self, method: MethodDef) {
        let span = method.name_span;
        let written = !is_generated(span);
        // A copy takes no listed place, or it could get ahead of the copies of earlier `def`s.
        let copy = self.methods().any(|m| m.name_span == span && m.name == method.name);
        if written && !copy {
            let listed = |s: &BodyStatement| matches!(s.item, BodyItem::Listed { .. }) && s.span() == span;
            if let Some(mut i) = self.0.iter().position(listed) {
                // A generated one of its name that was added first (a Struct's reader) is what it replaces, so that goes
                // ahead of it.
                let replaced = |s: &BodyStatement| {
                    s.is_generated_method() && s.method().is_some_and(|m| m.name == method.name && m.receiver == method.receiver)
                };
                while let Some(after) = self.0[i..].iter().position(replaced) {
                    let earlier = self.0.remove(i + after);
                    self.0.insert(i, earlier);
                    i += 1;
                }
                self.0[i].item = BodyItem::Method(Box::new(method), self.0[i].step());
                return;
            }
        }
        let replaced = self.0.iter().rposition(|s| {
            s.method().is_some_and(|m| m.name == method.name && m.receiver == method.receiver)
        });
        let beside = written.then(|| self.behind(span)).flatten();
        let index = beside.unwrap_or(self.0.len()).max(replaced.map_or(0, |i| i + 1));
        self.insert_behind(index, BodyItem::Method(Box::new(method), None));
    }

    /// `item` at `index`, as part of what ran the statement ahead of it.
    fn insert_behind(&mut self, index: usize, item: BodyItem) {
        let by = index.checked_sub(1).map_or(RanBy::Pass, |ahead| self.0[ahead].by.or_if_written(RanBy::Pass));
        self.0.insert(index, BodyStatement { item, by });
    }

    pub fn add_methods(&mut self, methods: impl IntoIterator<Item = MethodDef>) {
        methods.into_iter().for_each(|method| self.add_method(method));
    }

    /// Right behind what `span` came from: the last method with the same span,
    /// whose copy it is, else the statement that most closely holds it.
    fn behind(&self, span: Span) -> Option<usize> {
        let same = self.0.iter().rposition(|s| s.method().is_some_and(|m| m.name_span == span));
        same.or_else(|| self.find(span, None)).map(|i| i + 1)
    }

    /// `methods`, ahead of the first statement `there` picks, which needs them
    /// as it runs; taken in as others are when it picks none.
    pub fn insert_methods(&mut self, methods: impl IntoIterator<Item = MethodDef>, there: impl Fn(&BodyStatement) -> bool) {
        let Some(index) = self.0.iter().position(there) else {
            return self.add_methods(methods);
        };
        let by = self.0[index].by.or_if_written(RanBy::Pass);
        let methods = methods.into_iter().map(|method| BodyStatement { item: BodyItem::Method(Box::new(method), None), by });
        self.0.splice(index..index, methods);
    }

    /// Methods the class's own of the same name override, so none goes behind one of those. A generated one goes
    /// ahead of every method. A written one is placed as [`ClassBody::add_method`] places it, unless the class has
    /// its name: then it is ahead of that one.
    pub fn add_overridable_methods(&mut self, methods: impl IntoIterator<Item = MethodDef>) {
        let mut ahead = 0;
        for method in methods {
            let span = method.name_span;
            if !is_generated(span) {
                let same = |s: &BodyStatement| s.method().is_some_and(|m| m.name == method.name && m.receiver == method.receiver);
                match self.0.iter().position(same) {
                    Some(i) => self.0.insert(i, BodyStatement { by: self.0[i].by.or_if_written(RanBy::Pass), item: BodyItem::Method(Box::new(method), None) }),
                    None => self.add_method(method),
                }
                continue;
            }
            let first = self.0.iter().position(|s| s.method().is_some());
            let index = first.map_or(self.0.len(), |i| i + ahead);
            self.insert_behind(index, BodyItem::Method(Box::new(method), None));
            ahead += 1;
        }
    }

    /// Removes the methods `taken` picks, and gives them. Where each was written stays listed.
    pub fn extract_methods(&mut self, mut taken: impl FnMut(&mut MethodDef) -> bool) -> Vec<MethodDef> {
        let mut out = Vec::new();
        self.0.retain_mut(|statement| {
            if !statement.method_mut().is_some_and(&mut taken) {
                return true;
            }
            out.extend(statement.vacate());
            !statement.is_vacated()
        });
        out
    }

    /// The methods as a list to change: each goes back to a place a method had, in the list's new order.
    pub fn edit_methods<R>(&mut self, edit: impl FnOnce(&mut Vec<MethodDef>) -> R) -> R {
        let slots: Vec<usize> = (0..self.0.len()).filter(|&i| self.0[i].method().is_some()).collect();
        let mut methods: Vec<MethodDef> = slots.iter().filter_map(|&i| self.0[i].vacate()).collect();
        let result = edit(&mut methods);
        let mut methods = methods.into_iter();
        for &i in &slots {
            let Some(method) = methods.next() else { break };
            self.0[i].item = BodyItem::Method(Box::new(method), self.0[i].step());
        }
        self.0.retain(|s| !s.is_vacated());
        methods.for_each(|method| self.add_method(method));
        result
    }

    /// The class's constants, in run order.
    pub fn constants(&self) -> impl DoubleEndedIterator<Item = &(Symbol, Expr)> + Clone {
        self.0.iter().filter_map(BodyStatement::constant)
    }

    /// Those that are the class's own, and the top-level ones it only hosts.
    pub fn own_constants(&self) -> impl DoubleEndedIterator<Item = &(Symbol, Expr)> + Clone {
        self.0.iter().filter(|s| matches!(s.item, BodyItem::Constant(_))).filter_map(BodyStatement::constant)
    }

    pub fn hosted_constants(&self) -> impl DoubleEndedIterator<Item = &(Symbol, Expr)> + Clone {
        self.0.iter().filter(|s| matches!(s.item, BodyItem::TopLevelConstant(_))).filter_map(BodyStatement::constant)
    }

    pub fn constants_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut (Symbol, Expr)> {
        self.0.iter_mut().filter_map(|s| match &mut s.item {
            BodyItem::Constant(constant) | BodyItem::TopLevelConstant(constant) => Some(constant),
            _ => None,
        })
    }

    /// One more constant: in the place the list has for it, else ahead of the
    /// statement it is written in, which Ruby finishes last, else after all
    /// that ran. Of two written at one place, the later one added is behind.
    /// One no source wrote is ahead of the body, whose statements may read it,
    /// behind those already there.
    pub fn add_constant(&mut self, name: Symbol, value: Expr) {
        self.place_constant(BodyItem::Constant((name, value)));
    }

    fn place_constant(&mut self, item: BodyItem) {
        let (BodyItem::Constant((_, value)) | BodyItem::TopLevelConstant((_, value))) = &item else { return };
        let (span, step) = (value.span, value.cold().macro_step);
        if is_generated(span) {
            // Past the place of one a pass dropped, too.
            let made = |s: &&BodyStatement| (s.constant().is_some() || matches!(s.item, BodyItem::Dropped { .. })) && is_generated(s.span());
            let ahead = self.0.iter().take_while(made).count();
            return self.0.insert(ahead, BodyStatement { item, by: RanBy::Pass });
        }
        if let Some(listed) = self.0.iter_mut().find(|s| matches!(s.item, BodyItem::Listed { .. }) && s.span() == span && s.step() == step) {
            listed.item = item;
            return;
        }
        if let Some(same) = self.0.iter().rposition(|s| s.span() == span && s.step() == step) {
            return self.insert_behind(same + 1, item);
        }
        match self.find(span, step) {
            Some(around) => {
                let by = self.0[around].by.or_if_written(RanBy::Pass);
                self.0.insert(around, BodyStatement { item, by });
            }
            // The walk of the file, not of the body, found it: above the class or below.
            None if matches!(item, BodyItem::TopLevelConstant(_)) => self.insert_written([BodyStatement { item, by: RanBy::Class }]),
            None => self.insert_behind(self.0.len(), item),
        }
    }

    pub fn add_constants(&mut self, constants: impl IntoIterator<Item = (Symbol, Expr)>) {
        constants.into_iter().for_each(|(name, value)| self.add_constant(name, value));
    }

    /// The same for top-level constants the class is to host.
    pub fn host_constants(&mut self, constants: impl IntoIterator<Item = (Symbol, Expr)>) {
        constants.into_iter().for_each(|constant| self.place_constant(BodyItem::TopLevelConstant(constant)));
    }

    /// Every constant so far is a top-level one the class only hosts.
    pub fn host_all_constants(&mut self) {
        for statement in &mut self.0 {
            if let BodyItem::Constant(constant) = &statement.item {
                statement.item = BodyItem::TopLevelConstant(constant.clone());
            }
        }
    }

    /// A constant after all that ran, wherever it is written.
    pub fn push_constant(&mut self, name: Symbol, value: Expr) {
        self.insert_behind(self.0.len(), BodyItem::Constant((name, value)));
    }

    /// `constants`, ahead of all that ran.
    pub fn prepend_constants(&mut self, constants: impl IntoIterator<Item = (Symbol, Expr)>) {
        self.0.splice(0..0, constants.into_iter().map(|constant| BodyStatement { item: BodyItem::Constant(constant), by: RanBy::Pass }));
    }

    /// Drops the constants `keep` refuses. Where each ran stays listed.
    pub fn retain_constants(&mut self, mut keep: impl FnMut(&(Symbol, Expr)) -> bool) {
        for statement in &mut self.0 {
            if statement.constant().is_some_and(|constant| !keep(constant)) {
                statement.item = BodyItem::Dropped { span: statement.span(), step: statement.step() };
            }
        }
    }

    /// The writes to the class's variables, in run order.
    pub fn variables(&self) -> impl DoubleEndedIterator<Item = &Expr> + Clone {
        self.0.iter().filter_map(BodyStatement::write)
    }

    pub fn variables_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.0.iter_mut().filter_map(|s| match &mut s.item {
            BodyItem::Variable(write) => Some(write),
            _ => None,
        })
    }

    /// The calls no other list takes, in run order.
    pub fn calls(&self) -> impl DoubleEndedIterator<Item = &Expr> + Clone {
        self.0.iter().filter_map(BodyStatement::call)
    }

    pub fn calls_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Expr> {
        self.0.iter_mut().filter_map(|s| match &mut s.item {
            BodyItem::Call(call) => Some(call),
            _ => None,
        })
    }

    /// The value of each constant, the writes and the calls, in run order,
    /// each with whether it is a write to a class variable.
    pub fn expressions(&self) -> impl Iterator<Item = (&Expr, bool)> {
        self.0.iter().filter_map(|s| match &s.item {
            BodyItem::Variable(write) => Some((write, true)),
            BodyItem::Call(expr) | BodyItem::Constant((_, expr)) | BodyItem::TopLevelConstant((_, expr)) => Some((expr, false)),
            _ => None,
        })
    }

    /// The writes and calls, in run order: what the list itself holds.
    pub fn held(&self) -> impl Iterator<Item = &Expr> {
        self.0.iter().filter_map(|s| match &s.item {
            BodyItem::Variable(expr) | BodyItem::Call(expr) => Some(expr),
            _ => None,
        })
    }

    pub fn held_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.0.iter_mut().filter_map(|s| match &mut s.item {
            BodyItem::Variable(expr) | BodyItem::Call(expr) => Some(expr),
            _ => None,
        })
    }

    /// Drops the calls `keep` refuses. Where each ran stays listed: what a
    /// pass makes of one, such as a write, is placed by it.
    pub fn retain_calls(&mut self, mut keep: impl FnMut(&Expr) -> bool) {
        self.retain_calls_mut(|call| keep(call));
    }

    /// The same, for what also changes a call it keeps.
    pub fn retain_calls_mut(&mut self, mut keep: impl FnMut(&mut Expr) -> bool) {
        for statement in &mut self.0 {
            if let BodyItem::Call(call) = &mut statement.item
                && !keep(call)
            {
                statement.item = BodyItem::Dropped { span: statement.span(), step: statement.step() };
            }
        }
    }

    /// Drops the calls at `indices` of [`ClassBody::calls`].
    pub fn remove_calls(&mut self, indices: &[usize]) {
        let mut index = 0;
        self.retain_calls(|_| {
            index += 1;
            !indices.contains(&(index - 1))
        });
    }

    /// Takes in a call the walk of a body has listed, in the place the list
    /// has for it.
    fn take_call(&mut self, call: Expr) {
        let (span, step) = (call.span, call.cold().macro_step);
        match self.0.iter_mut().find(|s| s.is_position() && s.span() == span && s.step() == step) {
            Some(listed) => listed.item = BodyItem::Call(call),
            None => self.add_call(call),
        }
    }

    /// A call a pass makes: after the statement it is written in or came
    /// from, else after all that ran.
    pub fn add_call(&mut self, call: Expr) {
        let (span, step) = (call.span, call.cold().macro_step);
        if span.is_synthetic() {
            return self.insert_behind(self.0.len(), BodyItem::Call(call));
        }
        let near = self.0.iter().enumerate().filter(|(_, s)| s.step() == step && s.span().contains(span));
        let near = near.min_by_key(|(i, s)| (s.span().end - s.span().start, std::cmp::Reverse(*i))).map(|(i, _)| i + 1);
        self.insert_behind(near.unwrap_or(self.0.len()), BodyItem::Call(call));
    }

    /// Takes in the calls the walk of a body has listed, each in the place
    /// the list has for it.
    pub fn take_calls(&mut self, calls: impl IntoIterator<Item = Expr>) {
        calls.into_iter().for_each(|call| self.take_call(call));
    }

    /// Takes in the lists of a walk, in this order: all a `class_eval` loop's
    /// string runs has the loop's span, and its constants stand ahead of its
    /// includes there, and those ahead of its calls, whichever it wrote first.
    pub fn take_walked(
        &mut self,
        constants: impl IntoIterator<Item = (Symbol, Expr)>,
        includes: impl IntoIterator<Item = Include>,
        calls: impl IntoIterator<Item = Expr>,
    ) {
        self.add_constants(constants);
        self.take_includes(includes);
        self.take_calls(calls);
    }

    /// `calls`, ahead of the call at `index` of [`ClassBody::calls`] and
    /// where it runs, or after all that ran when there is none.
    pub fn insert_calls(&mut self, index: usize, calls: impl IntoIterator<Item = Expr>) {
        let found = self.0.iter().enumerate().filter(|(_, s)| s.call().is_some()).nth(index).map(|(i, _)| i);
        let position = found.unwrap_or(self.0.len());
        let by = self.0.get(position).or(self.0.last()).map_or(RanBy::Pass, |s| s.by.or_if_written(RanBy::Pass));
        self.0.splice(position..position, calls.into_iter().map(|call| BodyStatement { item: BodyItem::Call(call), by }));
    }

    /// A list of calls alone, for a class a pass makes.
    pub fn of_calls(calls: impl IntoIterator<Item = Expr>) -> Self {
        ClassBody(calls.into_iter().map(|call| BodyStatement { item: BodyItem::Call(call), by: RanBy::Class }).collect())
    }

    /// The modules the class includes, in run order. What it inherits reads off
    /// it: a later one is nearer, and one already there stays where it is.
    pub fn includes(&self) -> impl DoubleEndedIterator<Item = &Include> + Clone {
        self.0.iter().filter_map(BodyStatement::include)
    }

    pub fn includes_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Include> {
        self.0.iter_mut().filter_map(|s| match &mut s.item {
            BodyItem::Include(include) => Some(include),
            _ => None,
        })
    }

    /// Where in the list the include at `index` of [`ClassBody::includes`] is.
    fn include_position(&self, index: usize) -> Option<usize> {
        self.0.iter().enumerate().filter(|(_, s)| s.include().is_some()).nth(index).map(|(i, _)| i)
    }

    /// Takes in the includes the walk of a body has listed, each in the place
    /// the list has for it. One it has none for is after the includes ahead of
    /// it, and where it is written when its file writes others of the statements.
    pub fn take_includes(&mut self, includes: impl IntoIterator<Item = Include>) {
        let mut from = 0;
        for include in includes {
            let span = include.span;
            let listed = |s: &BodyStatement| matches!(s.item, BodyItem::Listed { step: None, .. }) && s.span() == span;
            let found = self.0[from..].iter().position(listed).filter(|_| !span.is_synthetic());
            let position = match found {
                Some(i) => {
                    self.0[from + i].item = BodyItem::Include(include);
                    from + i
                }
                None if span.is_synthetic() => {
                    self.insert_behind(from, BodyItem::Include(include));
                    from
                }
                None => self.place_include(from, include),
            };
            from = position + 1;
        }
    }

    /// `include` where it is written, but no earlier than `from`.
    fn place_include(&mut self, from: usize, include: Include) -> usize {
        let position = self.written_place(include.span).max(from);
        self.0.insert(position, BodyStatement { item: BodyItem::Include(include), by: RanBy::Class });
        position
    }

    /// One more include, after those there are: where it is written, or right
    /// behind them when no source wrote it.
    pub fn add_include(&mut self, include: Include) {
        let last = self.0.iter().rposition(|s| s.include().is_some());
        if !include.span.is_synthetic() {
            self.place_include(last.map_or(0, |i| i + 1), include);
            return;
        }
        self.insert_behind(last.map_or(self.0.len(), |i| i + 1), BodyItem::Include(include));
    }

    /// `include` at `index` of [`ClassBody::includes`]: right behind the one
    /// ahead of it, which ran it, or ahead of them all.
    pub fn insert_include(&mut self, index: usize, include: Include) {
        let (position, by) = match index.checked_sub(1).and_then(|ahead| self.include_position(ahead)) {
            Some(i) => (i + 1, self.0[i].by.or_if_written(RanBy::Call(self.0[i].span()))),
            None => (self.include_position(0).unwrap_or(0), RanBy::Pass),
        };
        self.0.insert(position, BodyStatement { item: BodyItem::Include(include), by });
    }

    /// Puts what `with` has for each include, by its index, in its place.
    pub fn replace_includes(&mut self, with: Vec<Vec<Include>>) {
        let mut with = with.into_iter();
        for BodyStatement { item, by } in std::mem::take(&mut self.0) {
            match item {
                BodyItem::Include(_) => {
                    let these = with.next().into_iter().flatten();
                    self.0.extend(these.map(|include| BodyStatement { item: BodyItem::Include(include), by }));
                }
                item => self.0.push(BodyStatement { item, by }),
            }
        }
    }

    /// Drops the includes `keep` refuses. Where each was written stays listed.
    pub fn retain_includes(&mut self, mut keep: impl FnMut(&Include) -> bool) {
        self.0.retain_mut(|statement| {
            let BodyItem::Include(include) = &statement.item else { return true };
            if keep(include) {
                return true;
            }
            let span = include.span;
            statement.item = BodyItem::Dropped { span, step: None };
            !span.is_synthetic()
        });
    }

    /// A list of constants alone, for a class a pass makes.
    pub fn of_constants(constants: impl IntoIterator<Item = (Symbol, Expr)>) -> Self {
        let mut body = ClassBody::default();
        constants.into_iter().for_each(|(name, value)| body.push_constant(name, value));
        body
    }

    /// A list of includes alone, for a class a pass makes.
    pub fn of_includes(includes: impl IntoIterator<Item = Include>) -> Self {
        let mut body = ClassBody::default();
        body.take_includes(includes);
        body
    }

    pub fn has_variables(&self) -> bool {
        self.variables().next().is_some()
    }

    pub fn retain_variables(&mut self, mut keep: impl FnMut(&Expr) -> bool) {
        self.0.retain(|s| s.write().is_none_or(&mut keep));
    }

    /// Takes in a write, in the place the list has for it: that of the
    /// statement it is or came from, else after all that ran. A generated one
    /// is ahead of the body.
    pub fn take(&mut self, write: Expr) {
        let step = write.cold().macro_step;
        if write.span.is_synthetic() {
            // Behind what else a pass put there.
            let ahead = self.0.iter().take_while(|s| s.by == RanBy::Pass && is_generated(s.span())).count();
            return self.0.insert(ahead, BodyStatement { item: BodyItem::Variable(write), by: RanBy::Pass });
        }
        // The last of the closest, so that writes one span made keep their order.
        let near = self.0.iter().enumerate().filter(|(_, s)| s.step() == step && s.span().contains(write.span));
        match near.min_by_key(|(i, s)| (s.span().end - s.span().start, std::cmp::Reverse(*i))).map(|(i, _)| i) {
            Some(i) if self.0[i].span() == write.span && self.0[i].is_position() => {
                self.0[i].item = BodyItem::Variable(write);
            }
            Some(i) => self.insert_behind(i + 1, BodyItem::Variable(write)),
            None => self.insert_behind(self.0.len(), BodyItem::Variable(write)),
        }
    }

    /// Writes that run ahead of the body.
    pub fn start_with(&mut self, writes: impl IntoIterator<Item = Expr>) {
        self.0.splice(0..0, writes.into_iter().map(|write| BodyStatement { item: BodyItem::Variable(write), by: RanBy::Pass }));
    }

    /// The statement that is, or most closely holds, `span`.
    fn find(&self, span: Span, step: Option<MacroStep>) -> Option<usize> {
        let near = self.0.iter().enumerate().filter(|(_, s)| s.step() == step && !s.is_generated_method() && s.span().contains(span));
        near.min_by_key(|(_, s)| s.span().end - s.span().start).map(|(i, _)| i)
    }
}

/// Whether a pass made it: no source file has the span.
fn is_generated(span: Span) -> bool {
    span.is_synthetic() || span.file == FileId(0)
}

/// The expression the list knows a statement by: a constant is its value.
fn statement_of(expr: &Expr) -> &Expr {
    match &*expr.node {
        ExprNode::Assign { target: LValue::Const { .. }, value } => value,
        _ => expr,
    }
}

/// The constant a statement of a body writes.
pub fn constant_of(expr: &Expr) -> Option<(Symbol, Expr)> {
    match &*expr.node {
        ExprNode::Assign { target: LValue::Const { path }, value } => match path.as_slice() {
            [name] => Some((name.clone(), value.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// What ran on a model: its body, which is in run order already. What a
/// Concern's block or a macro gave it stands after the `include` or call.
pub fn of_model(model: &Model) -> ClassBody {
    use crate::ingest::library_class::{mattr_nil_seed, mattr_seed};
    let mut ran = ClassBody::default();
    for item in &model.body {
        let listed = |span: Span, step: Option<MacroStep>| BodyItem::Listed { span, step };
        let statement = match item {
            ModelBodyItem::Method { method, .. } => listed(method.name_span, None),
            ModelBodyItem::Unknown { expr, .. } if crate::lower::model_to_library::writes_class_ivar(expr) => {
                BodyItem::Variable(expr.clone())
            }
            ModelBodyItem::Unknown { expr, .. } if let Some(constant) = constant_of(expr) => BodyItem::Constant(constant),
            ModelBodyItem::Unknown { expr, .. } => {
                let statement = statement_of(expr);
                listed(statement.span, statement.cold().macro_step)
            }
            _ => listed(item.span(), None),
        };
        let mut statement = BodyStatement { item: statement, by: RanBy::Class };
        let own = statement.step().map_or(statement.span(), |step| step.at);
        // What an `include` or a call brought from another file.
        if own.file != model.span.file {
            statement.by = RanBy::Pass;
        }
        // A place no span names finds nothing.
        if !own.is_synthetic() || statement.write().is_some() || statement.constant().is_some() {
            ran.push(statement);
        }
        // Its includes stay in the body with their spans, so those here have none. A macro's `include` has none there either.
        let includes = crate::analyze::body_includes(std::slice::from_ref(item));
        ran.extend(includes.into_iter().map(|module| BodyStatement { item: BodyItem::Include(Include::generated(module)), by: RanBy::Pass }));
    }
    // `mattr_*` defaults are kept beside the body. One of another file, a Concern's, is ahead of it.
    let mut brought = Vec::new();
    for (name, value) in &model.class_attr_defaults {
        let own = value.cold().macro_step.map_or(value.span, |step| step.at);
        let seed = match &*value.node {
            ExprNode::Lit { value: Literal::Nil } => mattr_nil_seed(name),
            _ => mattr_seed(name, value.clone()),
        };
        if own.file == model.span.file {
            ran.0.insert(ran.written_place(own), BodyStatement { item: BodyItem::Variable(seed), by: RanBy::Class });
        } else {
            brought.push(seed);
        }
    }
    ran.start_with(brought);
    ran
}

/// Where a statement is in its class's list. Compares within one class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BodyPlace {
    index: usize,
    behind: bool,
}

impl BodyPlace {
    /// Right behind this one, ahead of the next.
    pub fn behind(self) -> Self {
        BodyPlace { behind: true, ..self }
    }
}

#[cfg(test)]
mod tests {
    use crate::dialect::LibraryClass;

    fn class(source: &str) -> LibraryClass {
        crate::ingest::ingest_library_classes(source.as_bytes(), "a.rb").unwrap().remove(0)
    }

    fn names(lc: &LibraryClass) -> Vec<&str> {
        lc.methods().map(|m| m.name.as_str()).collect()
    }

    const THREE: &str = "class A\n  def a = 1\n  def b = 2\n  def c = 3\nend\n";

    #[test]
    fn a_method_taken_out_goes_back_to_its_place() {
        let mut lc = class(THREE);
        let b = lc.extract_methods(|m| m.name.as_str() == "b").remove(0);
        assert_eq!(names(&lc), ["a", "c"]);
        lc.add_method(b);
        assert_eq!(names(&lc), ["a", "b", "c"]);
    }

    #[test]
    fn a_def_follows_the_generated_method_it_replaces() {
        let mut lc = class(THREE);
        let b = lc.extract_methods(|m| m.name.as_str() == "b").remove(0);
        lc.add_method(crate::dialect::MethodDef { name_span: crate::span::Span::synthetic(), ..b.clone() });
        lc.add_method(b.clone());
        assert_eq!(names(&lc), ["a", "b", "b", "c"]);
        assert_eq!(lc.method_at(2).name_span, b.name_span);
    }

    #[test]
    fn a_method_with_no_place_goes_after_all_that_ran() {
        let mut lc = class(THREE);
        let b = lc.extract_methods(|m| m.name.as_str() == "b").remove(0);
        // Another class of the same file has no place listed for it.
        let mut other = class("class A\n  def a = 1\n\n\n\n\n  def c = 3\nend\n");
        other.add_method(b);
        assert_eq!(names(&other), ["a", "c", "b"]);
    }

    #[test]
    fn a_second_method_of_one_def_is_right_behind_the_first() {
        let mut lc = class(THREE);
        let mut copy = lc.method_at(0).clone();
        copy.name = "x".into();
        lc.add_method(copy);
        assert_eq!(names(&lc), ["a", "x", "b", "c"]);
    }

    #[test]
    fn a_copy_takes_no_listed_place() {
        let mut lc = class(THREE);
        let original = lc.method_at(0).clone();
        lc.ran.insert_written([super::BodyStatement::own(original.name_span)]);
        lc.add_method(original);
        assert_eq!(names(&lc), ["a", "a", "b", "c"]);
    }

    #[test]
    fn a_copy_is_behind_the_definition_it_replaces() {
        let mut lc = class(THREE);
        let mut copy = lc.method_at(0).clone();
        copy.name = "b".into();
        lc.add_method(copy);
        assert_eq!(names(&lc), ["a", "b", "b", "c"]);
        assert_eq!(lc.method_at(2).name_span, lc.method_at(0).name_span);
    }

    #[test]
    fn a_method_can_go_ahead_of_an_empty_body() {
        let mut lc = class("class A\nend\n");
        let a = class(THREE).method_at(0).clone();
        lc.ran.insert_methods([a], |_| true);
        assert_eq!(names(&lc), ["a"]);
    }

    #[test]
    fn methods_go_ahead_of_the_statement_that_needs_them() {
        let mut lc = class("class A\n  def a = 1\n  include M\n  def b = 2\nend\n");
        let made = |name: &str| crate::dialect::MethodDef { name: name.into(), ..lc.method_at(1).clone() };
        let (x, y, z) = (made("x"), made("y"), made("z"));
        lc.ran.insert_methods([x, y], |s| s.include().is_some());
        assert_eq!(names(&lc), ["a", "x", "y", "b"]);
        let include = lc.ran.statements().iter().position(|s| s.include().is_some());
        assert_eq!(include, Some(3));
        // With nothing to go ahead of: as any other method, here a copy of `b`.
        lc.ran.insert_methods([z], |_| false);
        assert_eq!(names(&lc), ["a", "x", "y", "b", "z"]);
    }

    #[test]
    fn a_generated_method_prepended_is_ahead_of_all_and_one_appended_behind() {
        let mut lc = class(THREE);
        let made = |name: &str, from: &LibraryClass| {
            let mut method = from.method_at(0).clone();
            method.name = name.into();
            method.name_span = crate::span::Span::synthetic();
            method
        };
        let (first, second, last) = (made("x", &lc), made("y", &lc), made("z", &lc));
        lc.add_overridable_methods([first, second]);
        lc.add_method(last);
        assert_eq!(names(&lc), ["x", "y", "a", "b", "c", "z"]);
    }

    #[test]
    fn a_written_method_prepended_stays_ahead_of_the_one_that_replaces_it() {
        let mut lc = class(THREE);
        let mut accessor = lc.method_at(0).clone();
        accessor.name_span.start = 1000;
        lc.add_overridable_methods([accessor]);
        assert_eq!(names(&lc), ["a", "a", "b", "c"]);
        assert_eq!(lc.method_at(0).name_span.start, 1000);
    }

    #[test]
    fn an_include_from_another_file_runs_after_the_body() {
        // Wherever that file has it: offsets of two files say nothing.
        for start in [0, 1000] {
            let mut lc = class("class A\n  include K\n  def a = 1\n  LIMIT = 2\nend\n");
            let span = crate::span::Span { file: crate::span::FileId(9), start, end: start + 9 };
            lc.push_include(crate::ident::ClassId("M".into()), span);
            let last = lc.ran.statements().last().and_then(|s| s.include());
            assert_eq!(last.map(|include| include.module.0.as_str()), Some("M"), "written at {start}");
        }
    }

    #[test]
    fn what_a_block_ran_follows_its_own_include() {
        let mut lc = class("class A\n  include K\n  def a = 1\nend\n");
        // One a pass adds, which the call at `K` stands for.
        lc.push_include(crate::ident::ClassId("L".into()), crate::span::Span::synthetic());
        let call = lc.include_span_at(0);
        let made = |name: &str| crate::dialect::MethodDef { name: name.into(), ..lc.method_at(0).clone() };
        let methods = ["k", "k2", "l", "l2"].map(made);
        for (method, index) in methods.into_iter().zip([0, 0, 1, 1]) {
            lc.ran.note_run(index, call, super::BodyItem::Method(Box::new(method), None));
        }
        let order: Vec<&str> = lc.ran.statements().iter()
            .map(|s| s.method().map_or_else(|| s.include().unwrap().module.0.as_str(), |m| m.name.as_str())).collect();
        assert_eq!(order, ["K", "k", "k2", "L", "l", "l2", "a"]);
    }

    #[test]
    fn edited_methods_take_the_places_in_their_new_order() {
        let mut lc = class(THREE);
        lc.edit_methods(|methods| methods.reverse());
        assert_eq!(names(&lc), ["c", "b", "a"]);
        lc.edit_methods(|methods| methods.truncate(1));
        assert_eq!(names(&lc), ["c"]);
    }
}
