//! The statements that ran on a class, in one list.
//!
//! A `LibraryClass` keeps its constants, class variables, calls, includes and
//! methods in lists apart, so no one of them says what ran before what, and a
//! source offset doesn't either: a Concern's `included do` runs at the
//! `include`, and a class macro's body at its call. `LibraryClass::ran` says
//! it. The walk of the body adds each statement as it takes it, a block what
//! it runs at the `include`, and an expanded macro what it ran in place of its
//! call. A model's is read off its body ([`of_model`]).
//!
//! The list holds two kinds of statement itself, and no other list does: the
//! class's own `@x` and `@@x` writes ([`ClassBody::variables`]) and its calls
//! ([`ClassBody::calls`]). The rest it points at by span, in the lists beside
//! it. A pass that drops one of those has nothing to keep in step, as it is not
//! asked for. One that adds one calls [`record`], or [`record_at`] for what an
//! `include` brought. Left unrecorded, the item is placed by its own offset,
//! wrong for one another file wrote; the `emit_and_run` harness fails on it
//! ([`unrecorded`]). A class a pass puts together may have only what the list
//! holds, and is then ordered by offsets alone.

use serde::{Deserialize, Serialize};

use crate::dialect::{LibraryClass, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, LValue, Literal, MacroStep};
use crate::span::{FileId, Span};

/// The statements that ran on a class, in run order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClassBody(Vec<BodyStatement>);

/// One statement that ran on the class, or one item of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BodyStatement {
    pub item: BodyItem,
    /// Where in the class's own file it ran: its own start, or the end of the
    /// `include` or call that ran it.
    pub at: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BodyItem {
    /// A write to the class object's `@x` or to `@@x`. Held here and nowhere
    /// else.
    Variable(Expr),
    /// A call the class body makes that no other list takes: a gem's DSL
    /// (`rule(:name) { … }`), `extend`, `delegate`, a visibility marker.
    /// Kept as IR, so the Ruby targets replay it and a strict target reports
    /// the class unsupported; ingest ledgers each as `lower_residue`. Held
    /// here and nowhere else.
    Call(Expr),
    /// An item another list of the class holds: a constant by its value, a
    /// method by its name. It may be written in a Concern or a macro.
    Listed {
        span: Span,
        /// The macro call that ran it (`ExprCold::macro_step`): two calls run
        /// one written statement twice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<MacroStep>,
    },
    /// Where a call ran that no list holds now: a pass took it. What the pass
    /// makes of it, such as a write, is placed here.
    Dropped {
        span: Span,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<MacroStep>,
    },
}

impl BodyStatement {
    /// An item the class writes itself.
    pub fn own(span: Span) -> Self {
        BodyStatement { item: BodyItem::Listed { span, step: None }, at: span.start }
    }

    /// Where it is written.
    pub fn span(&self) -> Span {
        match &self.item {
            BodyItem::Variable(write) | BodyItem::Call(write) => write.span,
            BodyItem::Listed { span, .. } | BodyItem::Dropped { span, .. } => *span,
        }
    }

    pub fn step(&self) -> Option<MacroStep> {
        match &self.item {
            BodyItem::Variable(write) | BodyItem::Call(write) => write.cold().macro_step,
            BodyItem::Listed { step, .. } | BodyItem::Dropped { step, .. } => *step,
        }
    }

    fn write(&self) -> Option<&Expr> {
        match &self.item {
            BodyItem::Variable(write) => Some(write),
            BodyItem::Call(_) | BodyItem::Listed { .. } | BodyItem::Dropped { .. } => None,
        }
    }

    fn call(&self) -> Option<&Expr> {
        match &self.item {
            BodyItem::Call(call) => Some(call),
            BodyItem::Variable(_) | BodyItem::Listed { .. } | BodyItem::Dropped { .. } => None,
        }
    }

    /// Only a position: the list holds no expression for it.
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

    /// Puts each of `late` where its `at` says: after what ran there or before.
    pub fn insert(&mut self, late: impl IntoIterator<Item = BodyStatement>) {
        for statement in late {
            let index = self.0.iter().rposition(|s| s.at <= statement.at).map_or(0, |i| i + 1);
            self.0.insert(index, statement);
        }
    }

    /// `run`, which the call at `index` of [`ClassBody::calls`] made, in place
    /// of the call. By index, as several calls may be written at one place.
    pub fn replace_call(&mut self, index: usize, run: Vec<BodyStatement>) {
        let found = self.0.iter().enumerate().filter(|(_, s)| s.call().is_some()).nth(index);
        let Some((i, call)) = found.map(|(i, s)| (i, s.span())) else { return };
        // A call a Concern's block made runs where the block does.
        let there = self.0[i].at;
        let moved = |s: BodyStatement| if there == call.start { s } else { BodyStatement { at: there, ..s } };
        self.0.splice(i..=i, run.into_iter().map(moved));
    }

    /// The writes to the class's variables, in run order.
    pub fn variables(&self) -> impl DoubleEndedIterator<Item = &Expr> + Clone {
        self.0.iter().filter_map(BodyStatement::write)
    }

    pub fn variables_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.0.iter_mut().filter_map(|s| match &mut s.item {
            BodyItem::Variable(write) => Some(write),
            BodyItem::Call(_) | BodyItem::Listed { .. } | BodyItem::Dropped { .. } => None,
        })
    }

    /// The calls no other list takes, in run order.
    pub fn calls(&self) -> impl DoubleEndedIterator<Item = &Expr> + Clone {
        self.0.iter().filter_map(BodyStatement::call)
    }

    pub fn calls_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Expr> {
        self.0.iter_mut().filter_map(|s| match &mut s.item {
            BodyItem::Call(call) => Some(call),
            BodyItem::Variable(_) | BodyItem::Listed { .. } | BodyItem::Dropped { .. } => None,
        })
    }

    /// The writes and calls, in run order: what the list itself holds.
    pub fn held(&self) -> impl Iterator<Item = &Expr> {
        self.0.iter().filter_map(|s| match &s.item {
            BodyItem::Variable(expr) | BodyItem::Call(expr) => Some(expr),
            BodyItem::Listed { .. } | BodyItem::Dropped { .. } => None,
        })
    }

    pub fn held_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.0.iter_mut().filter_map(|s| match &mut s.item {
            BodyItem::Variable(expr) | BodyItem::Call(expr) => Some(expr),
            BodyItem::Listed { .. } | BodyItem::Dropped { .. } => None,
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
    /// from, else after what ran by its own offset. A generated one is after
    /// all that ran.
    pub fn add_call(&mut self, call: Expr) {
        let (span, step) = (call.span, call.cold().macro_step);
        if span.is_synthetic() {
            let at = self.0.last().map_or(0, |s| s.at);
            return self.0.push(BodyStatement { item: BodyItem::Call(call), at });
        }
        let near = self.0.iter().enumerate().filter(|(_, s)| s.step() == step && s.span().contains(span));
        match near.min_by_key(|(i, s)| (s.span().end - s.span().start, std::cmp::Reverse(*i))).map(|(i, _)| i) {
            Some(i) => {
                let at = self.0[i].at;
                self.0.insert(i + 1, BodyStatement { item: BodyItem::Call(call), at });
            }
            None => {
                let at = step.map_or(span.start, |step| step.at.start);
                self.insert([BodyStatement { item: BodyItem::Call(call), at }]);
            }
        }
    }

    /// Takes in the calls the walk of a body has listed, each in the place
    /// the list has for it.
    pub fn take_calls(&mut self, calls: impl IntoIterator<Item = Expr>) {
        calls.into_iter().for_each(|call| self.take_call(call));
    }

    /// `calls`, ahead of the call at `index` of [`ClassBody::calls`] and
    /// where it runs, or after all that ran when there is none.
    pub fn insert_calls(&mut self, index: usize, calls: impl IntoIterator<Item = Expr>) {
        let found = self.0.iter().enumerate().filter(|(_, s)| s.call().is_some()).nth(index).map(|(i, _)| i);
        let position = found.unwrap_or(self.0.len());
        let at = self.0.get(position).or(self.0.last()).map_or(0, |s| s.at);
        self.0.splice(position..position, calls.into_iter().map(|call| BodyStatement { item: BodyItem::Call(call), at }));
    }

    /// A list of calls alone, for a class a pass makes.
    pub fn of_calls(calls: impl IntoIterator<Item = Expr>) -> Self {
        ClassBody(calls.into_iter().map(|call| BodyStatement { at: call.span.start, item: BodyItem::Call(call) }).collect())
    }

    pub fn has_variables(&self) -> bool {
        self.variables().next().is_some()
    }

    pub fn retain_variables(&mut self, mut keep: impl FnMut(&Expr) -> bool) {
        self.0.retain(|s| s.write().is_none_or(&mut keep));
    }

    /// Takes in a write, in the place the list has for it: that of the
    /// statement it is or came from, else its own offset. A generated one is
    /// ahead of the body.
    pub fn take(&mut self, write: Expr) {
        let step = write.cold().macro_step;
        if write.span.is_synthetic() {
            return self.insert([BodyStatement { item: BodyItem::Variable(write), at: 0 }]);
        }
        // The last of the closest, so that writes one span made keep their order.
        let near = self.0.iter().enumerate().filter(|(_, s)| s.step() == step && s.span().contains(write.span));
        match near.min_by_key(|(i, s)| (s.span().end - s.span().start, std::cmp::Reverse(*i))).map(|(i, _)| i) {
            Some(i) if self.0[i].span() == write.span && self.0[i].is_position() => {
                self.0[i].item = BodyItem::Variable(write);
            }
            Some(i) => {
                let at = self.0[i].at;
                self.0.insert(i + 1, BodyStatement { item: BodyItem::Variable(write), at });
            }
            None => {
                let at = step.map_or(write.span.start, |step| step.at.start);
                self.insert([BodyStatement { item: BodyItem::Variable(write), at }]);
            }
        }
    }

    /// The statement that is, or most closely holds, `span`.
    fn find(&self, span: Span, step: Option<MacroStep>) -> Option<usize> {
        let near = self.0.iter().enumerate().filter(|(_, s)| s.step() == step && s.span().contains(span));
        near.min_by_key(|(_, s)| s.span().end - s.span().start).map(|(i, _)| i)
    }
}

/// The expression the list knows a statement by: a constant is its value.
fn statement_of(expr: &Expr) -> &Expr {
    match &*expr.node {
        ExprNode::Assign { target: LValue::Const { .. }, value } => value,
        _ => expr,
    }
}

/// What ran on a model: its body, which is in run order already. What a
/// Concern's block or a macro gave it stands after the `include` or call.
pub fn of_model(model: &Model) -> ClassBody {
    use crate::ingest::library_class::{mattr_nil_seed, mattr_seed};
    let mut at = 0;
    let mut ran = ClassBody::default();
    for item in &model.body {
        let listed = |span: Span, step: Option<MacroStep>| BodyItem::Listed { span, step };
        let item = match item {
            ModelBodyItem::Method { method, .. } => listed(method.name_span, None),
            ModelBodyItem::Unknown { expr, .. } if crate::lower::model_to_library::writes_class_ivar(expr) => {
                BodyItem::Variable(expr.clone())
            }
            ModelBodyItem::Unknown { expr, .. } => {
                let statement = statement_of(expr);
                listed(statement.span, statement.cold().macro_step)
            }
            _ => listed(item.span(), None),
        };
        let statement = BodyStatement { item, at };
        let own = statement.step().map_or(statement.span(), |step| step.at);
        if own.is_synthetic() && statement.write().is_none() {
            continue;
        }
        // One written above where the body has come to is what an `include` or a call ran there.
        if own.file == model.span.file {
            at = at.max(own.start);
        }
        ran.push(BodyStatement { at, ..statement });
    }
    // `mattr_*` defaults are kept beside the body.
    ran.insert(model.class_attr_defaults.iter().map(|(name, value)| {
        let own = value.cold().macro_step.map_or(value.span, |step| step.at);
        let seed = match &*value.node {
            ExprNode::Lit { value: Literal::Nil } => mattr_nil_seed(name),
            _ => mattr_seed(name, value.clone()),
        };
        let at = if own.file == model.span.file { own.start } else { 0 };
        BodyStatement { item: BodyItem::Variable(seed), at }
    }));
    ran
}

/// A class's list, as what orders the class reads it.
#[derive(Clone, Copy, Debug)]
pub struct RunOrder<'a> {
    /// The file of a model's own statements. What another file wrote, and no
    /// block ran, is ahead of them.
    pub file: Option<FileId>,
    pub body: &'a ClassBody,
}

/// Where an item of a class body runs. Compares within one class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct BodyPlace {
    index: usize,
    /// Whether the list has it; if not, it is ahead of the statement at `index`.
    listed: bool,
    /// Its own start, among those of one `index`.
    start: u32,
}

impl<'a> RunOrder<'a> {
    /// The writes to the class's variables, each where it runs.
    pub fn variables(&self) -> impl Iterator<Item = (BodyPlace, &'a Expr)> + use<'a> {
        self.body.0.iter().enumerate().filter_map(|(index, s)| {
            let write = s.write()?;
            Some((BodyPlace { index, listed: true, start: write.span.start }, write))
        })
    }

    /// Where the item `span` names runs.
    pub fn place(&self, span: Span) -> BodyPlace {
        self.find(span, None).unwrap_or_else(|| {
            let foreign = self.file.is_some_and(|file| span.file != file);
            self.place_at(if foreign { 0 } else { span.start })
        })
    }

    /// The same for a statement, which a macro's call may have run.
    pub fn place_of(&self, statement: &Expr) -> BodyPlace {
        let statement = statement_of(statement);
        match statement.cold().macro_step {
            Some(step) => self.find(statement.span, Some(step)).unwrap_or_else(|| self.place(step.at)),
            None => self.place(statement.span),
        }
    }

    /// Whether `a` runs no later than `b`; none when the list has not both,
    /// and two files wrote them.
    pub fn runs_by(&self, a: &Expr, b: &Expr) -> Option<bool> {
        let (first, second) = (self.place_of(a), self.place_of(b));
        ((first.listed && second.listed) || a.span.file == b.span.file).then(|| first <= second)
    }

    /// Where the class's own statement at `offset` runs; with none there,
    /// after those ahead of it.
    pub fn place_at(&self, offset: u32) -> BodyPlace {
        let statements = &self.body.0;
        let own = statements.iter().position(|s| s.step().is_none() && s.at == offset && s.span().start == offset);
        let index = own.unwrap_or_else(|| statements.iter().rposition(|s| s.at < offset).map_or(0, |i| i + 1));
        BodyPlace { index, listed: own.is_some(), start: offset }
    }

    fn find(&self, span: Span, step: Option<MacroStep>) -> Option<BodyPlace> {
        self.body.find(span, step).map(|index| BodyPlace { index, listed: true, start: span.start })
    }
}

/// Records what a pass has just given `lc`, each where it is written in the
/// class's own file. For what another file wrote, [`record_at`].
pub fn record(lc: &mut LibraryClass) {
    let late: Vec<_> = unrecorded(lc).map(|(_, s)| s).collect();
    lc.ran.insert(late);
}

/// The same for what ran at `at` in the class's file, wherever it is written:
/// the end of the `include` that brought it.
pub fn record_at(lc: &mut LibraryClass, at: u32) {
    let late: Vec<_> = unrecorded(lc).map(|(_, s)| BodyStatement { at, ..s }).collect();
    lc.ran.insert(late);
}

/// What `lc` holds in another list and `ran` does not have, with its kind. Not
/// what no source file wrote, whose offsets say nothing, nor its methods, most
/// of which a pass generates.
pub fn unrecorded(lc: &LibraryClass) -> impl Iterator<Item = (&'static str, BodyStatement)> {
    let of = |kind: &'static str, e: &Expr| {
        let step = e.cold().macro_step;
        let at = step.map_or(e.span.start, |step| step.at.start);
        (kind, BodyStatement { item: BodyItem::Listed { span: e.span, step }, at })
    };
    lc.constants
        .iter()
        .map(move |(_, value)| of("constant", value))
        .chain(lc.include_spans.iter().map(|span| ("include", BodyStatement::own(*span))))
        .filter(|(_, s)| {
            s.span().file != FileId(0) && !lc.ran.0.iter().any(|r| r.span() == s.span() && r.step() == s.step())
        })
}
