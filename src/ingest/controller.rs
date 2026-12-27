//! Rails controller ingestion — parses one `app/controllers/*.rb`
//! into a `Controller`, splitting class-body items into actions,
//! filters, a `private` marker, and unknown fall-throughs.

use ruby_prism::Node;

use crate::det::{HashMap, HashSet};
use crate::dialect::{Action, Comment, Controller, ControllerBodyItem, LayoutCall, LayoutDecl, LayoutValue, RenderTarget};
use crate::effect::EffectSet;
use crate::expr::{BoolOpKind, BoolOpSurface, Expr, ExprNode, LValue, Literal};
use crate::span::Span;
use crate::ty::{Row, Ty};

use super::with_options::MergedOption;
use crate::{ClassId, Symbol};

use super::expr::ingest_expr;
use super::util::{
    class_name_path, collect_comments, constant_id_str, constant_path_of, drain_comments_before,
    find_all_classes_with_nesting, flatten_statements, source_has_blank_line, string_value,
    symbol_list_style, symbol_or_string_value, symbol_value,
};
use super::{IngestError, IngestResult};

use crate::ingest::prism_api::PrismLocation;
pub fn ingest_controller(source: &[u8], file: &str) -> IngestResult<Option<Controller>> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, file);
    let root = result.node();
    // A controller file may declare several top-level classes — e.g.
    // `login_controller.rb` defines `LoginBannedError < StandardError`
    // (and siblings) *before* `class LoginController`. The controller
    // is the class whose name ends in `Controller`, not the first
    // class in the file; picking the first ingests an empty error
    // class as the controller and drops every real action (so its
    // view ivars never resolve). When no name matches, fall back to
    // the first class that descends from a controller base — so
    // nested `Admin::Base < ApplicationController` keeps filter
    // ancestry, while concern-nested `T::Struct` VOs and other plain
    // objects return `None` for the library/concern path.
    let all_classes = find_all_classes_with_nesting(&root);
    let chosen_idx = all_classes.iter().position(|(_, _, c)| {
        class_name_path(c)
            .and_then(|p| p.last().cloned())
            .is_some_and(|last| last.ends_with("Controller"))
    });
    // Empty-bodied top-level siblings (`class LoginFailedError <
    // StandardError; end` ahead of the controller class) are pure
    // declarations the actions raise/rescue — carry them as (name,
    // parent) pairs so emit can re-declare them. Captured only when a
    // conventionally-named controller class was found (the fallback
    // path below has no principled sibling/controller split), and only
    // the empty-body + explicit-superclass shape; anything richer
    // stays dropped as before.
    let mut sibling_classes: Vec<crate::dialect::SiblingClass> = Vec::new();
    if chosen_idx.is_some() {
        for (i, (scope, _, c)) in all_classes.iter().enumerate() {
            if Some(i) == chosen_idx || !scope.is_empty() {
                continue;
            }
            let body_empty = c
                .body()
                .is_none_or(|b| flatten_statements(b).is_empty());
            if !body_empty {
                continue;
            }
            let Some(path) = class_name_path(c) else { continue };
            let Some(super_node) = c.superclass() else { continue };
            let Some(parent_path) = constant_path_of(&super_node) else {
                continue;
            };
            sibling_classes.push(crate::dialect::SiblingClass {
                name: Symbol::from(path.join("::")),
                parent: Symbol::from(parent_path.join("::")),
                parent_span: super::util::node_span(&super_node, file),
            });
        }
    }
    // Keep the enclosing module scope with the chosen class:
    // `module Admin; class StatusesController` must ingest as
    // `Admin::StatusesController`, not collide with the top-level
    // `StatusesController` (which merges two controllers' actions and
    // poisons both metas' ivar seeding).
    let (scope, nesting, class) = match chosen_idx {
        Some(i) => {
            let (s, n, c) = all_classes.into_iter().nth(i).expect("chosen index in range");
            (s, n, Some(c))
        }
        None => {
            match all_classes
                .into_iter()
                .find(|(_, _, c)| descends_from_controller(c))
            {
                Some((s, n, c)) => (s, n, Some(c)),
                None => (Vec::new(), Vec::new(), None),
            }
        }
    };
    let Some(class) = class else {
        return Ok(None);
    };

    let mut name_path = scope;
    name_path.extend(class_name_path(&class).ok_or_else(|| IngestError::Unsupported {
        file: file.into(),
        message: "controller class name must be a simple constant or path".into(),
    })?);

    let parent_span = class
        .superclass()
        .map(|n| super::util::node_span(&n, file))
        .unwrap_or_default();
    let parent = class.superclass().and_then(|n| {
        constant_path_of(&n)
            .or_else(|| super::engine_config::folded_superclass(&n))
            .map(|p| ClassId(Symbol::from(p.join("::"))))
    });

    let mut comments = collect_comments(&result);
    drain_comments_before(&mut comments, class.location().start_offset());
    let mut body_items: Vec<ControllerBodyItem> = Vec::new();
    let owner = ClassId(Symbol::from(name_path.join("::")));
    // Folded into every `around_block_filter` name on this controller so a
    // parent and child controller each with their own block-form
    // `around_action` don't synthesize the SAME method name: the
    // synthesized method is an ordinary Ruby method, and the child's
    // would otherwise override the parent's instead of coexisting
    // alongside it through inheritance. Shared with `app::
    // expand_class_body_macros`'s own block-form `around_action`
    // lowering (a concern macro's body can hold one too), so the two
    // agree on one encoding rather than drifting apart.
    let around_block_owner_ident = around_block_owner_ident(&owner);
    let mut layout = LayoutDecl::Inherit;
    // Deterministic per-controller numbering for `around_block_filter`'s
    // synthesized method names — bumped once per successfully LOWERED
    // (never a refused) block-form `around_action`, in source order.
    let mut around_block_seq: u32 = 0;
    let mut class_consts = ScopeConsts::for_owner_in_nesting(owner.clone(), nesting.clone());
    let mut scope_const_barriers: Vec<crate::dialect::ScopeConstBarrier> = Vec::new();
    if let Some(class_body) = class.body() {
        let mut prev_end: Option<usize> = None;
        let statements = flatten_statements(class_body);
        let multi_constants = super::multi_constants::ClassSide::of(&owner, &statements);
        for stmt in statements {
            let barrier_span = super::util::node_span(&stmt, file);
            class_consts.begin_barrier_capture();
            record_prism_scope_const(&stmt, &mut class_consts);
            let pending_barrier = class_consts.finish_barrier_capture(barrier_span);
            let body_len_before = body_items.len();
            let stmt_start = stmt.location().start_offset();
            let leading_area_start =
                comments.first().map(|(off, _)| *off).filter(|off| *off < stmt_start)
                    .unwrap_or(stmt_start);
            let mut leading = drain_comments_before(&mut comments, stmt_start);
            let leading_blank = prev_end
                .map(|pe| source_has_blank_line(source, pe, leading_area_start))
                .unwrap_or(false);
            'stmt: {
                // Recognize `layout :name` / `layout "name"` / `layout false`
                // at the controller class level. Last declaration wins
                // (matches Rails: a later `layout` call overrides an earlier
                // one). The call still falls through to Unknown for source
                // round-trip; the side-channel `Controller.layout` is what
                // `controller_layout` resolves each action's layout from. A
                // non-literal `only:`/`except:` is a located gap (survey) or a
                // strict error, as a filter's is, and leaves `layout` as it was.
                // `alias :new :old` is the keyword spelling of `alias_method :new, :old`, which the lowering copies the method for.
                if let Some(alias) = stmt.as_alias_method_node()
                    && let (Some(to), Some(from)) = (alias.new_name().as_symbol_node(), alias.old_name().as_symbol_node())
                {
                    let span = crate::span::Span { file: super::sources::file_id(file), start: stmt_start as u32, end: stmt.location().end_offset() as u32 };
                    let sym = |s: &ruby_prism::SymbolNode<'_>| crate::expr::Expr::new(span, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value: Symbol::from(String::from_utf8_lossy(s.unescaped()).as_ref()) } });
                    body_items.push(ControllerBodyItem::Unknown {
                        expr: crate::expr::Expr::new(span, crate::expr::ExprNode::Send { recv: None, method: Symbol::from("alias_method"), args: vec![sym(&to), sym(&from)], block: None, parenthesized: false }),
                        leading_comments: std::mem::take(&mut leading),
                        leading_blank_line: leading_blank,
                    });
                    break 'stmt;
                }
                match parse_layout_call(&stmt, file, &class_consts) {
                    Ok(Some(decl)) => layout = decl,
                    Ok(None) => {}
                    Err(err) if super::survey::is_active() => super::survey::record(&err),
                    Err(err) => return Err(err),
                }
                // A `before_action :a, :b` line declares one filter per leading
                // symbol; expand to one `Filter` body item each so every target's
                // ivar assignments seed the actions it guards (the single-target
                // parse only ever captured the first symbol). Block-form filters
                // (`before_action { ... }`, no symbol target) return `Ok(None)`
                // here, fall through to `Unknown`, and round-trip verbatim —
                // analyze harvests their ivars separately. A non-literal `only:`/
                // `except:` is `Err` instead — a located gap (survey) or a strict
                // error, round-tripped as `Unknown` on the gap path rather than
                // silently applied to every action (`parse_filter_call`'s doc
                // comment).
                match parse_filter_call_with_consts(&stmt, file, None, &class_consts) {
                    Ok(Some(filters)) => {
                        for (i, filter) in filters.into_iter().enumerate() {
                            body_items.push(ControllerBodyItem::Filter {
                                filter,
                                leading_comments: if i == 0 {
                                    std::mem::take(&mut leading)
                                } else {
                                    Vec::new()
                                },
                                leading_blank_line: i == 0 && leading_blank,
                            });
                        }
                        break 'stmt;
                    }
                    Ok(None) => {}
                    Err(err) if super::survey::is_active() => {
                        super::survey::record(&err);
                        let expr = match ingest_expr(&stmt, file) {
                            Ok(expr) => expr,
                            Err(err2) if super::survey::is_active() => {
                                super::survey::record(&err2);
                                break 'stmt;
                            }
                            Err(err2) => return Err(err2),
                        };
                        body_items.push(ControllerBodyItem::Unknown {
                            expr,
                            leading_comments: std::mem::take(&mut leading),
                            leading_blank_line: leading_blank,
                        });
                        break 'stmt;
                    }
                    Err(err) => return Err(err),
                }
                // Block-form `around_action(...) { |controller, block| ... }`
                // — `parse_filter_call` only recognizes a Symbol target, so a
                // block attached with no leading symbol falls through to
                // here untouched. Lowered when possible (see
                // `around_block_filter`'s doc comment); refused shapes
                // record a survey gap and keep the call whole as `Unknown`,
                // rather than vanishing with no trace (rubys/roundhouse#778).
                if let Some(call) = stmt.as_call_node() {
                    if call.receiver().is_none()
                        && constant_id_str(&call.name()) == "around_action"
                        && call.block().as_ref().is_some_and(|b| b.as_block_node().is_some())
                    {
                        let expr = match ingest_expr(&stmt, file) {
                            Ok(expr) => expr,
                            Err(err) if super::survey::is_active() => {
                                super::survey::record(&err);
                                break 'stmt;
                            }
                            Err(err) => return Err(err),
                        };
                        let loc = stmt.location();
                        let raw_text = std::str::from_utf8(&source[loc.start_offset()..loc.end_offset()])
                            .unwrap_or("");
                        match around_block_filter_with_consts(
                            &expr,
                            Some(raw_text),
                            &around_block_owner_ident,
                            &mut around_block_seq,
                            Some(&owner),
                            &class_consts,
                        ) {
                            Some(Ok((filter, action))) => {
                                body_items.push(ControllerBodyItem::Filter {
                                    filter,
                                    leading_comments: std::mem::take(&mut leading),
                                    leading_blank_line: leading_blank,
                                });
                                body_items.push(ControllerBodyItem::Action {
                                    action,
                                    leading_comments: Vec::new(),
                                    leading_blank_line: false,
                                });
                                break 'stmt;
                            }
                            Some(Err(reason)) => {
                                if super::survey::is_active() {
                                    super::survey::record(&IngestError::Unsupported {
                                        file: file.to_string(),
                                        message: reason,
                                    });
                                }
                                body_items.push(ControllerBodyItem::Unknown {
                                    expr,
                                    leading_comments: std::mem::take(&mut leading),
                                    leading_blank_line: leading_blank,
                                });
                                break 'stmt;
                            }
                            None => {
                                // Not actually this shape (shouldn't happen
                                // given the raw check above) — keep it
                                // whole rather than lose it.
                                body_items.push(ControllerBodyItem::Unknown {
                                    expr,
                                    leading_comments: std::mem::take(&mut leading),
                                    leading_blank_line: leading_blank,
                                });
                                break 'stmt;
                            }
                        }
                    }
                }
                // `with_options unless: :signed_in? do before_action …; end` —
                // composed the same way `config/routes.rb`'s `with_options`
                // is: every receiverless, block-free call inside gets the
                // options merged into its own (the call's keys win), then is
                // ingested as if it had been spelled that way. ALL-OR-NOTHING,
                // same reasoning `expand_class_body_macros` documents for a
                // concern macro's own body: a with_options block with one
                // statement this can't compose stays `Unknown`, WHOLE, and
                // round-trips verbatim — partially composing it would drop
                // just that one statement's filter silently, the very bug
                // this fix exists for, so a decline anywhere inside declines
                // the whole statement rather than the one call. Recorded as a
                // located survey gap, never a silent drop — see
                // `ingest_controller_with_options`. `with_options` is in
                // `CONSUMED_CONTROLLER_MACROS` so a declined block doesn't
                // ALSO earn the generic "class-body block not recognized"
                // gap on top of this one's specific reason.
                if is_with_options_call(&stmt) {
                    let call = stmt.as_call_node().expect("is_with_options_call checked");
                    let expr = match ingest_expr(&stmt, file) {
                        Ok(expr) => expr,
                        Err(err) if super::survey::is_active() => {
                            super::survey::record(&err);
                            break 'stmt;
                        }
                        Err(err) => return Err(err),
                    };
                    match ingest_controller_with_options(&call, &[], file, &class_consts) {
                        Ok(items) => {
                            for (i, mut item) in items.into_iter().enumerate() {
                                if i == 0 {
                                    *item.leading_comments_mut() = std::mem::take(&mut leading);
                                    item.set_leading_blank_line(leading_blank);
                                }
                                body_items.push(item);
                            }
                        }
                        Err(err) if super::survey::is_active() => {
                            super::survey::record(&err);
                            body_items.push(ControllerBodyItem::Unknown {
                                expr,
                                leading_comments: std::mem::take(&mut leading),
                                leading_blank_line: leading_blank,
                            });
                        }
                        Err(err) => return Err(err),
                    }
                    break 'stmt;
                }
                // Class-side methods: `def self.x`, and every `def` in a
                // `class << self`. They are methods of the controller CLASS,
                // not actions — read as actions (as a `def self.x` used to
                // be) they became instance methods, and a `class << self`
                // block reached the expression ingester, which refused it.
                let class_side = if let Some(def) = stmt.as_def_node() {
                    def.receiver()
                        .is_some_and(|r| r.as_self_node().is_some())
                        .then(|| super::library_class::ingest_library_method(&def, &owner, file))
                        .map(|m| m.map(|m| (vec![m], Vec::new())))
                } else if let Some(sc) = stmt.as_singleton_class_node() {
                    Some(
                        super::singleton_class::ingest_singleton_body(&sc, &owner, file, &|def| {
                            super::library_class::ingest_library_method(def, &owner, file)
                        }, false)
                        .map(|b| (b.methods, b.class_body)),
                    )
                } else {
                    None
                };
                if let Some(result) = class_side {
                    match result {
                        Ok((methods, class_body)) => {
                            let mut leading = leading;
                            let mut blank = leading_blank;
                            let items = methods
                                .into_iter()
                                .map(|method| ControllerBodyItem::ClassMethod {
                                    configuration_slot: None,
                                    configuration_role: None,
                                    method,
                                    leading_comments: Vec::new(),
                                    leading_blank_line: false,
                                })
                                .chain(class_body.into_iter().map(|expr| ControllerBodyItem::Unknown {
                                    expr,
                                    leading_comments: Vec::new(),
                                    leading_blank_line: false,
                                }));
                            for mut item in items {
                                *item.leading_comments_mut() = std::mem::take(&mut leading);
                                item.set_leading_blank_line(std::mem::take(&mut blank));
                                body_items.push(item);
                            }
                        }
                        Err(err) if super::survey::is_active() => super::survey::record(&err),
                        Err(err) => return Err(err),
                    }
                    break 'stmt;
                }
                // Survey mode: an unsupported item costs itself, not the whole
                // controller — record the gap and keep walking (same gate as
                // the model walk; see ingest/model.rs). Strict mode aborts.
                // A nested class or module is a class of its own, not a body
                // item: `class Row < T::Struct` inside a model or controller
                // is the same declaration it would be in `app/services`, and
                // the library-class pass over this very file registers it
                // under its qualified name. Reaching the expression ingester
                // with it aborted the whole file.
                if stmt.as_class_node().is_some() || stmt.as_module_node().is_some() {
                    break 'stmt;
                }
                // `Failures = T.type_alias { … }` in a controller body is
                // the same type-only constant it is in a class body, and
                // goes the same way — here rather than in the item
                // ingester, which has no variant for "nothing".
                if stmt
                    .as_constant_write_node()
                    .is_some_and(|cw| super::library_class::is_sorbet_type_alias(&cw.value()))
                {
                    break 'stmt;
                }
                // `OPENS, CLOSES = 9.hours, 18.hours`: one constant write per target.
                let writes = match multi_constants.constant_writes(&stmt, file) {
                    Ok(writes) => writes,
                    Err(err) if super::survey::is_active() => {
                        super::survey::record(&err);
                        break 'stmt;
                    }
                    Err(err) => return Err(err),
                };
                if let Some(writes) = writes {
                    for (i, expr) in writes.into_iter().enumerate() {
                        body_items.push(ControllerBodyItem::Unknown {
                            expr,
                            leading_comments: std::mem::take(&mut leading),
                            leading_blank_line: leading_blank && i == 0,
                        });
                    }
                    break 'stmt;
                }
                let mut item = match ingest_controller_body_item(&stmt, file, leading) {
                    Ok(item) => item,
                    Err(err) if super::survey::is_active() => {
                        super::survey::record(&err);
                        break 'stmt;
                    }
                    Err(err) => return Err(err),
                };
                item.set_leading_blank_line(leading_blank);
                body_items.push(item);
            }
            if let Some(barrier) = pending_barrier {
                let kept_as_unknown = body_items[body_len_before..]
                    .iter()
                    .any(|item| matches!(item, ControllerBodyItem::Unknown { .. }));
                if !kept_as_unknown {
                    scope_const_barriers.push(barrier);
                }
            }
            prev_end = Some(stmt.location().end_offset());
        }
    }

    Ok(Some(Controller {
        name: ClassId(Symbol::from(name_path.join("::"))),
        parent,
        parent_span,
        body: body_items,
        layout,
        sibling_classes,
        csp_header: false,
        enclosing_nesting: nesting,
        scope_const_barriers,
    }))
}

/// Recognize a `layout` class-body call. A String names the template, a
/// Symbol the method Rails calls for it, `false` no layout and `nil` the
/// default lookup; anything else is kept as computed, for
/// `controller_layout` to report.
///
/// Returns `Err` for an `only:`/`except:` value `is_recognized_scope_value`
/// declines, as `parse_filter_call` does: an unreadable scope would
/// otherwise read as every action.
fn parse_layout_call(
    stmt: &Node<'_>,
    file: &str,
    consts: &ScopeConsts,
) -> IngestResult<Option<LayoutDecl>> {
    let Some(call) = stmt.as_call_node() else { return Ok(None) };
    if call.receiver().is_some() || call.block().is_some() {
        return Ok(None);
    }
    if constant_id_str(&call.name()) != "layout" {
        return Ok(None);
    }
    let Some(args) = call.arguments() else { return Ok(None) };
    let all_args = args.arguments();
    let Some(first) = all_args.iter().next() else { return Ok(None) };
    let text = |bytes: &[u8]| std::str::from_utf8(bytes).ok().map(Symbol::from);
    let value = if let Some(sym) = first.as_symbol_node() {
        let Some(name) = text(sym.unescaped()) else { return Ok(None) };
        LayoutValue::Method { name }
    } else if let Some(s) = first.as_string_node() {
        let Some(name) = text(s.unescaped()) else { return Ok(None) };
        LayoutValue::Name { name }
    } else if first.as_false_node().is_some() {
        LayoutValue::None
    } else if first.as_nil_node().is_some() {
        LayoutValue::Default
    } else {
        LayoutValue::Computed
    };
    let mut only: Vec<Symbol> = Vec::new();
    let mut except: Vec<Symbol> = Vec::new();
    let mut only_present = false;
    for arg in all_args.iter().skip(1) {
        let Some(hash) = arg.as_keyword_hash_node() else { continue };
        for element in hash.elements().iter() {
            let Some(pair) = element.as_assoc_node() else { continue };
            let Some(key) = pair.key().as_symbol_node() else { continue };
            let Ok(name) = std::str::from_utf8(key.unescaped()) else { continue };
            match name {
                "only" => match resolve_prism_scope_value(&pair.value(), consts) {
                    Some(list) => {
                        only = list;
                        only_present = true;
                    }
                    None => {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!(
                                "`layout` `{name}:` is not a literal Symbol/String or an array of them; the layout is refused rather than silently applied to every action"
                            ),
                        });
                    }
                },
                "except" => match resolve_prism_scope_value(&pair.value(), consts) {
                    Some(list) => except = list,
                    None => {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!(
                                "`layout` `{name}:` is not a literal Symbol/String or an array of them; the layout is refused rather than silently applied to every action"
                            ),
                        });
                    }
                },
                _ => {}
            }
        }
    }
    Ok(Some(LayoutDecl::Declared(LayoutCall {
        value,
        only,
        except,
        only_present,
        span: super::util::node_span(stmt, file),
    })))
}

/// Classify one class-body statement into its `ControllerBodyItem` variant.
fn ingest_controller_body_item(
    stmt: &Node<'_>,
    file: &str,
    leading_comments: Vec<Comment>,
) -> IngestResult<ControllerBodyItem> {
    if let Some(def) = stmt.as_def_node() {
        if def.receiver().is_some() {
            return Err(IngestError::Unsupported {
                file: file.to_string(),
                message: "controller singleton methods are not supported; finite Concern configuration is expanded separately".to_string(),
            });
        }
        // `Action` carries required, optional, `*rest`, keyword,
        // `**rest`, anonymous `**` / `...` and `&block` formals
        // (`Action::formal_params`). What it cannot carry is refused
        // here rather than dropped: a dropped formal emits a `def` the
        // call sites no longer match.
        let formals = super::forwarding::parse(&def);
        if let Some(formal) = formals.unsupported {
            return Err(IngestError::Unsupported {
                file: file.to_string(),
                message: format!("controller method parameter declaration: {}", formal.description()),
            });
        }
        if def.parameters().is_some_and(|pn| pn.posts().iter().next().is_some()) {
            return Err(IngestError::Unsupported {
                file: file.to_string(),
                message: "required parameters after a positional rest on a controller method are not preserved yet"
                    .to_string(),
            });
        }
        let action_name = constant_id_str(&def.name()).to_string();
        let body_expr = match def.body() {
            Some(b) => ingest_expr(&b, file)?,
            None => {
                // Empty `def show; end` — no body node to take a span
                // from; use the def's own span so downstream synthesis
                // (implicit render, format dispatch) attributes to the
                // action declaration rather than rendering location-less.
                let loc = def.location();
                let span = Span {
                    file: super::sources::file_id(file),
                    start: loc.start_offset() as u32,
                    end: loc.end_offset() as u32,
                };
                Expr::new(span, ExprNode::Seq { exprs: vec![] })
            }
        };
        let body_expr = match def.parameters() {
            Some(pn) => super::expr::destructure_method_params(&pn, body_expr, file)?,
            None => body_expr,
        };
        let body_expr = fold_reverse_merge_defaults_local(body_expr);
        let renders = infer_render_template(&body_expr)
            .map(|name| RenderTarget::Template { name, formats: Vec::new() })
            .unwrap_or(RenderTarget::Inferred);
        // Capture required positional params (`def period(query)`).
        // Routed actions take none (they read `params[...]`); helper
        // methods do, and without the param names the analyzer can't
        // seed their types from call sites — so a body like
        // `query.where(...)` never resolves and the method's return
        // type is lost. Value types are placeholders (`Untyped`); the
        // real types come from the inferred-params table. The other
        // kinds follow below; `Action::formal_params` puts them back in
        // declaration order.
        let mut params = Row::closed();
        let mut opt_params: Vec<(Symbol, Expr)> = Vec::new();
        let mut kw_params: Vec<(Symbol, Option<Expr>)> = Vec::new();
        let mut block_param: Option<Symbol> = None;
        let mut kwrest_param: Option<Symbol> = None;
        let mut rest_param: Option<Symbol> = None;
        if let Some(pn) = def.parameters() {
            for req in pn.requireds().iter() {
                if let Some(rp) = req.as_required_parameter_node() {
                    params
                        .fields
                        .insert(Symbol::from(constant_id_str(&rp.name())), Ty::Untyped);
                } else if let Some(tmp) = super::expr::destructured_param_temp(&req) {
                    params.fields.insert(tmp, Ty::Untyped);
                }
            }
            // Optional positionals (`opts = {}`) — keep the name + default
            // so the emitted signature round-trips.
            for opt in pn.optionals().iter() {
                if let Some(op) = opt.as_optional_parameter_node() {
                    let name = Symbol::from(constant_id_str(&op.name()));
                    let default = super::expr::bind_destructured_locals_in_default(
                        &pn,
                        ingest_expr(&op.value(), file)?,
                    );
                    opt_params.push((name, default));
                }
            }
            // Keyword params (`def f(code:, upcase: true)`) — same
            // reason as the optionals above, and the same failure when
            // they are dropped: the body still reads the names, and
            // the call site still passes them, so the emitted `def`
            // took neither and raised.
            for kw in pn.keywords().iter() {
                if let Some(req) = kw.as_required_keyword_parameter_node() {
                    kw_params.push((Symbol::from(constant_id_str(&req.name())), None));
                } else if let Some(opt) = kw.as_optional_keyword_parameter_node() {
                    let name = Symbol::from(constant_id_str(&opt.name()));
                    let default = super::expr::bind_destructured_locals_in_default(
                        &pn,
                        ingest_expr(&opt.value(), file)?,
                    );
                    kw_params.push((name, Some(default)));
                }
            }
            if let Some(rest) = pn.rest().and_then(|r| r.as_rest_parameter_node()) {
                rest_param = match rest.name() {
                    Some(n) => Some(Symbol::from(constant_id_str(&n))),
                    // An unforwarded `*` (a forwarded one was refused
                    // above): see `forwarding`'s module doc.
                    None => formals.anonymous_rest_name.clone(),
                };
            }
            if let Some(krest) = pn.keyword_rest() {
                if let Some(krp) = krest.as_keyword_rest_parameter_node() {
                    if let Some(loc) = krp.name() {
                        kwrest_param = Some(Symbol::from(constant_id_str(&loc)));
                    }
                }
            }
            // Block param (`&block`) — methods that name their block so
            // the body can pass it on (`&block`) or that crash without the
            // arity slot.
            if let Some(bn) = super::prism_api::block_parameter(&pn) {
                block_param = Some(match bn.name() {
                    Some(n) => Symbol::from(constant_id_str(&n)),
                    // Ruby 3.4 anonymous block param (`def f(&)`) —
                    // synthesize a name so body-side bare-`&`
                    // forwarding (ingested as `__blk`) has a binding.
                    None => Symbol::from("__blk"),
                });
            }
        }
        return Ok(ControllerBodyItem::Action {
            action: Action {
                name_span: super::util::def_name_span(&def, file),
                name: Symbol::from(action_name),
                params,
                opt_params,
                kw_params,
                kwrest_param,
                block_param,
                rest_param,
                anonymous_formal: formals.anonymous,
                body: body_expr,
                renders,
                effects: EffectSet::pure(),
            },
            leading_comments,
            leading_blank_line: false,
        });
    }
    if let Some(call) = stmt.as_call_node() {
        if call.receiver().is_some() {
            return Ok(ControllerBodyItem::Unknown {
                expr: ingest_expr(stmt, file)?,
                leading_comments,
                leading_blank_line: false,
            });
        }
        let method = constant_id_str(&call.name()).to_string();
        // Filter calls (`before_action` etc.) are intercepted by the caller,
        // which expands multi-symbol forms into one `Filter` item per target.
        if method == "private" && call.arguments().is_none() && call.block().is_none() {
            return Ok(ControllerBodyItem::PrivateMarker {
                leading_blank_line: false,
                leading_comments,
            });
        }
        let expr = ingest_expr(stmt, file)?;
        // A hand-written `before_action`/`after_action`/`prepend_before_
        // action` block whose body holds a `next` `restructure_next_in_
        // block` can't lower to an if/unless would otherwise stay
        // `Unknown` and be silently dropped at lowering time (`None`
        // from `lambda_filter_target`, read as "no filter here" rather
        // than "refused") — strict mode accepted the app and survey mode
        // never saw it, since this shape carries a block and
        // `report_unrecognized_controller_macros` only scans the
        // `block: None` ones. Narrow to exactly that cause (see
        // `next_restructure_refusal`'s own doc) so this stays a located
        // diagnostic for the one shape that's actually refused, not a
        // general unclaimed-block gap.
        if next_restructure_refusal(&expr) {
            return Err(IngestError::Unsupported {
                file: file.to_string(),
                message: format!(
                    "`{method}` block holds a `next` that can't be restructured to an if/unless (filter dropped)"
                ),
            });
        }
        return Ok(ControllerBodyItem::Unknown {
            expr,
            leading_comments,
            leading_blank_line: false,
        });
    }
    Ok(ControllerBodyItem::Unknown {
        expr: ingest_expr(stmt, file)?,
        leading_comments,
        leading_blank_line: false,
    })
}

#[derive(Clone)]
struct ScopeConstEntry {
    syms: Vec<Symbol>,
    /// Mutable identity groups backing either the container (an unfrozen
    /// Array) or mutable String elements (unfrozen String literals, even
    /// inside a shallowly `.freeze`d Array like `["show"].freeze`). Empty
    /// iff both the container and every action-name element are immutable
    /// (e.g. Symbols, `"show".freeze`, `%i[show index].freeze`).
    mutable_groups: Vec<u64>,
    /// Subset of `mutable_groups` representing mutable String elements, which
    /// survive a shallow `.freeze` on an Array or a `*CONST` splat copy.
    elem_groups: Vec<u64>,
    /// True when the bound value is a single scalar String (so `.freeze`
    /// freezes the string itself rather than only an enclosing Array).
    is_scalar_string: bool,
}

struct ScopeBinding {
    syms: Vec<Symbol>,
    mutable_groups: Vec<u64>,
    elem_groups: Vec<u64>,
    fresh_container: bool,
    fresh_elem: bool,
    is_scalar_string: bool,
}

impl ScopeBinding {
    fn freeze(mut self) -> Self {
        if self.is_scalar_string {
            self.mutable_groups.clear();
            self.elem_groups.clear();
            self.fresh_container = false;
            self.fresh_elem = false;
        } else {
            // Shallow `.freeze` on an Array freezes the array container only;
            // any mutable String elements remain mutable and keep their groups.
            self.fresh_container = false;
            self.mutable_groups = self.elem_groups.clone();
        }
        self
    }

    fn into_entry(mut self, consts: &mut ScopeConsts) -> ScopeConstEntry {
        if self.fresh_container {
            let g = consts.alloc_group();
            self.mutable_groups.push(g);
        }
        if self.fresh_elem {
            let g = consts.alloc_group();
            self.mutable_groups.push(g);
            self.elem_groups.push(g);
        }
        ScopeConstEntry {
            syms: self.syms,
            mutable_groups: self.mutable_groups,
            elem_groups: self.elem_groups,
            is_scalar_string: self.is_scalar_string,
        }
    }
}

/// Cap expanded scope-constant array size so chained exponential splats
/// (`A2 = [*A1, *A1]`, ...) cannot exhaust memory during ingest.
const MAX_SCOPE_CONST_LEN: usize = 256;

#[derive(Default)]
struct BarrierCapture {
    local_names: Vec<Symbol>,
    removed: Vec<Symbol>,
    mutated: Vec<Symbol>,
    clear_all: bool,
}

fn push_unique_symbol(list: &mut Vec<Symbol>, sym: Symbol) {
    if !list.contains(&sym) {
        list.push(sym);
    }
}

/// Source-order table of static controller class-body constants eligible for
/// `only:` / `except:` scope resolution.
#[derive(Default)]
pub(crate) struct ScopeConsts {
    owner: Option<ClassId>,
    /// Enclosing lexical module/class nesting (Ruby's `Module.nesting`,
    /// innermost enclosing namespace first) when available from Prism ingest.
    enclosing_nesting: Option<Vec<String>>,
    /// Constants, nested classes, or nested modules defined directly in this
    /// controller body; any qualified write whose leading segment hits one of
    /// these may shadow an outer name or alias `self`.
    local_const_names: HashSet<Symbol>,
    entries: HashMap<Symbol, ScopeConstEntry>,
    next_group: u64,
    barriers: Vec<crate::dialect::ScopeConstBarrier>,
    next_barrier: usize,
    capture: Option<BarrierCapture>,
}

impl ScopeConsts {
    pub(crate) fn for_controller(controller: &Controller) -> Self {
        Self {
            owner: Some(controller.name.clone()),
            enclosing_nesting: Some(controller.enclosing_nesting.clone()),
            local_const_names: HashSet::default(),
            entries: HashMap::default(),
            next_group: 0,
            barriers: controller.scope_const_barriers.clone(),
            next_barrier: 0,
            capture: None,
        }
    }

    fn for_owner_in_nesting(owner: ClassId, enclosing_nesting: Vec<String>) -> Self {
        Self {
            owner: Some(owner),
            enclosing_nesting: Some(enclosing_nesting),
            local_const_names: HashSet::default(),
            entries: HashMap::default(),
            next_group: 0,
            barriers: Vec::new(),
            next_barrier: 0,
            capture: None,
        }
    }

    fn begin_barrier_capture(&mut self) {
        self.capture = Some(BarrierCapture::default());
    }

    fn finish_barrier_capture(&mut self, span: Span) -> Option<crate::dialect::ScopeConstBarrier> {
        let cap = self.capture.take()?;
        if cap.local_names.is_empty()
            && cap.removed.is_empty()
            && cap.mutated.is_empty()
            && !cap.clear_all
        {
            return None;
        }
        Some(crate::dialect::ScopeConstBarrier {
            span,
            local_names: cap.local_names,
            removed: cap.removed,
            mutated: cap.mutated,
            clear_all: cap.clear_all,
        })
    }

    fn apply_barriers_before(&mut self, span: Span) {
        if span.is_synthetic() {
            return;
        }
        while self.next_barrier < self.barriers.len() {
            let b = &self.barriers[self.next_barrier];
            if b.span.file != span.file || b.span.start >= span.start {
                break;
            }
            let barrier = self.barriers[self.next_barrier].clone();
            self.next_barrier += 1;
            for name in barrier.local_names {
                self.record_local_name(name);
            }
            if barrier.clear_all {
                self.clear_entries();
            }
            for name in barrier.mutated {
                self.invalidate_if_mutable(&name);
            }
            for name in barrier.removed {
                self.remove(&name);
            }
        }
    }

    fn alloc_group(&mut self) -> u64 {
        self.next_group += 1;
        self.next_group
    }

    fn get(&self, name: &Symbol) -> Option<&ScopeConstEntry> {
        self.entries.get(name)
    }

    fn record_local_name(&mut self, name: Symbol) {
        if let Some(cap) = self.capture.as_mut() {
            push_unique_symbol(&mut cap.local_names, name.clone());
        }
        self.local_const_names.insert(name);
    }

    fn remove(&mut self, name: &Symbol) {
        if let Some(cap) = self.capture.as_mut() {
            push_unique_symbol(&mut cap.removed, name.clone());
        }
        self.entries.remove(name);
    }

    fn clear_entries(&mut self) {
        if let Some(cap) = self.capture.as_mut() {
            cap.clear_all = true;
        }
        self.entries.clear();
    }

    fn invalidate_if_mutable(&mut self, name: &Symbol) {
        let Some(groups) = self.entries.get(name).map(|e| e.mutable_groups.clone()) else {
            return;
        };
        if groups.is_empty() {
            return;
        }
        if let Some(cap) = self.capture.as_mut() {
            push_unique_symbol(&mut cap.mutated, name.clone());
        }
        self.entries
            .retain(|_, e| !e.mutable_groups.iter().any(|g| groups.contains(g)));
    }
}

enum OwnerMatch<'a> {
    /// Definitely refers to a constant owned by `owner`.
    Exact(&'a Symbol),
    /// Could refer to `owner` (e.g. outer lexical prefix that an enclosing
    /// module might shadow, or locally shadowed/aliased prefix) — must
    /// invalidate on writes/mutations rather than keeping stale cached
    /// bindings, and never resolves on reads.
    Uncertain(&'a Symbol),
    /// Refers to a different owner (e.g. `::Top::X`, `::X`, `OtherController::X`).
    Other,
}

fn classify_const_owner<'a>(
    path: &'a [Symbol],
    owner: Option<&ClassId>,
    enclosing_nesting: Option<&[String]>,
    local_const_names: &HashSet<Symbol>,
) -> OwnerMatch<'a> {
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let segs = crate::lower::rooted_constants::const_segments(path);
    match segs {
        [name] if !rooted => OwnerMatch::Exact(name),
        [prefix @ .., name] if !prefix.is_empty() => {
            let Some(owner) = owner else {
                return OwnerMatch::Other;
            };
            let owner_parts: Vec<&str> = owner.0.as_str().split("::").collect();
            let prefix_strs: Vec<&str> = prefix.iter().map(|p| p.as_str()).collect();
            if rooted {
                return if prefix_strs == owner_parts {
                    OwnerMatch::Exact(name)
                } else {
                    OwnerMatch::Other
                };
            }
            if local_const_names.contains(&prefix[0]) {
                return OwnerMatch::Uncertain(name);
            }
            if let Some(nesting) = enclosing_nesting {
                let rel = prefix_strs.join("::");
                // Only the innermost enclosing module is guaranteed to bind
                // the controller's relative path without an intermediate
                // lexical scope shadowing `prefix[0]`.
                if let Some(inner) = nesting.first()
                    && !inner.is_empty()
                    && format!("{inner}::{rel}") == owner.0.as_str()
                {
                    return OwnerMatch::Exact(name);
                }
                if nesting.iter().skip(1).any(|enc| {
                    !enc.is_empty() && format!("{enc}::{rel}") == owner.0.as_str()
                }) {
                    return OwnerMatch::Uncertain(name);
                }
                if prefix_strs == owner_parts {
                    return if nesting.is_empty() {
                        OwnerMatch::Exact(name)
                    } else {
                        // Inside an enclosing module (e.g. `module Admin`),
                        // unrooted `Admin::WidgetsController::ACTIONS` could
                        // resolve to `::Admin::Admin::WidgetsController::ACTIONS`.
                        OwnerMatch::Uncertain(name)
                    };
                }
                OwnerMatch::Other
            } else if prefix_strs == owner_parts
                || (prefix_strs.len() < owner_parts.len() && owner_parts.ends_with(&prefix_strs))
            {
                OwnerMatch::Uncertain(name)
            } else {
                OwnerMatch::Other
            }
        }
        _ => OwnerMatch::Other,
    }
}

/// True when a constant path naming a class/module (without a trailing member
/// constant) could refer to `owner` (used for `Owner.const_set` /
/// `Owner.send(:remove_const, ...)`).
fn const_path_may_target_owner(
    path: &[Symbol],
    owner: Option<&ClassId>,
    enclosing_nesting: Option<&[String]>,
    local_const_names: &HashSet<Symbol>,
) -> bool {
    let Some(owner) = owner else {
        return false;
    };
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let segs = crate::lower::rooted_constants::const_segments(path);
    if segs.is_empty() {
        return false;
    }
    let owner_parts: Vec<&str> = owner.0.as_str().split("::").collect();
    let seg_strs: Vec<&str> = segs.iter().map(|s| s.as_str()).collect();
    if rooted {
        return seg_strs == owner_parts;
    }
    if local_const_names.contains(&segs[0]) {
        return true;
    }
    if let Some(nesting) = enclosing_nesting {
        let rel = seg_strs.join("::");
        seg_strs == owner_parts
            || nesting
                .iter()
                .any(|enc| !enc.is_empty() && format!("{enc}::{rel}") == owner.0.as_str())
    } else {
        seg_strs == owner_parts
            || (seg_strs.len() < owner_parts.len() && owner_parts.ends_with(&seg_strs))
    }
}

fn prism_const_leaf_name(node: &Node<'_>) -> Option<Symbol> {
    if let Some(read) = node.as_constant_read_node() {
        return Some(Symbol::from(constant_id_str(&read.name())));
    }
    if let Some(path) = node.as_constant_path_node() {
        return path.name().map(|n| Symbol::from(constant_id_str(&n)));
    }
    if let Some(target) = node.as_constant_path_target_node() {
        return target.name().map(|n| Symbol::from(constant_id_str(&n)));
    }
    None
}

fn prism_decl_local_name(path_node: &Node<'_>) -> Option<Symbol> {
    path_node
        .as_constant_read_node()
        .map(|r| Symbol::from(constant_id_str(&r.name())))
}

const PURE_SCOPE_CONTROLLER_MACROS: &[&str] = &[
    "before_action",
    "after_action",
    "around_action",
    "prepend_before_action",
    "append_before_action",
    "append_after_action",
    "append_around_action",
    "prepend_around_action",
    "skip_before_action",
    "skip_after_action",
    "skip_around_action",
    "layout",
    "rate_limit",
    "skip_forgery_protection",
    "protect_from_forgery",
    "with_options",
    "helper_method",
    "private",
    "protected",
    "public",
    "include",
    "extend",
    "prepend",
    "alias_method",
];

/// Calls whose attached `do ... end` / `{ ... }` block executes later
/// (per-request or when called) rather than during class-body evaluation.
/// Matches the `LambdaNode` exclusion while still visiting class-body-time
/// blocks such as `with_options`.
const DEFERRED_BLOCK_MACROS: &[&str] = &[
    "before_action",
    "after_action",
    "around_action",
    "prepend_before_action",
    "append_before_action",
    "append_after_action",
    "append_around_action",
    "prepend_around_action",
    "skip_before_action",
    "skip_after_action",
    "skip_around_action",
    "proc",
    "lambda",
];

fn prism_const_path(node: &Node<'_>) -> Option<Vec<Symbol>> {
    if let Some(read) = node.as_constant_read_node() {
        return Some(vec![Symbol::from(constant_id_str(&read.name()))]);
    }
    if let Some(path) = node.as_constant_path_node() {
        let name = Symbol::from(constant_id_str(&path.name()?));
        match path.parent() {
            None => return Some(vec![Symbol::from(""), name]),
            Some(parent) => {
                let mut segs = prism_const_path(&parent)?;
                segs.push(name);
                return Some(segs);
            }
        }
    }
    if let Some(target) = node.as_constant_path_target_node() {
        let name = Symbol::from(constant_id_str(&target.name()?));
        match target.parent() {
            None => return Some(vec![Symbol::from(""), name]),
            Some(parent) => {
                let mut segs = prism_const_path(&parent)?;
                segs.push(name);
                return Some(segs);
            }
        }
    }
    None
}

/// Resolve a Prism `only:`/`except:` value (or a class-body constant's RHS)
/// to concrete action names: a literal Symbol/String, an already-defined
/// class-body constant whose value resolved here, a `.freeze` wrapper around
/// one, or an Array of literal Symbols/Strings and `*CONST` splats. Anything
/// dynamic (a method call, an undefined/later/reassigned constant, a non-literal
/// element) returns `None` so the caller refuses the filter rather than
/// silently applying it to every action.
fn resolve_prism_scope_value(node: &Node<'_>, consts: &ScopeConsts) -> Option<Vec<Symbol>> {
    resolve_prism_scope_binding(node, consts).map(|b| b.syms)
}

fn push_unique_group(groups: &mut Vec<u64>, g: u64) {
    if !groups.contains(&g) {
        groups.push(g);
    }
}

fn resolve_prism_scope_binding(node: &Node<'_>, consts: &ScopeConsts) -> Option<ScopeBinding> {
    if let Some(name) = symbol_value(node) {
        return Some(ScopeBinding {
            syms: vec![Symbol::from(name.as_str())],
            mutable_groups: Vec::new(),
            elem_groups: Vec::new(),
            fresh_container: false,
            fresh_elem: false,
            is_scalar_string: false,
        });
    }
    if let Some(name) = string_value(node) {
        return Some(ScopeBinding {
            syms: vec![Symbol::from(name.as_str())],
            mutable_groups: Vec::new(),
            elem_groups: Vec::new(),
            fresh_container: false,
            fresh_elem: true,
            is_scalar_string: true,
        });
    }
    if node.as_constant_read_node().is_some() || node.as_constant_path_node().is_some() {
        let path = prism_const_path(node)?;
        let OwnerMatch::Exact(name) = classify_const_owner(
            &path,
            consts.owner.as_ref(),
            consts.enclosing_nesting.as_deref(),
            &consts.local_const_names,
        ) else {
            return None;
        };
        let entry = consts.get(name)?;
        return Some(ScopeBinding {
            syms: entry.syms.clone(),
            mutable_groups: entry.mutable_groups.clone(),
            elem_groups: entry.elem_groups.clone(),
            fresh_container: false,
            fresh_elem: false,
            is_scalar_string: entry.is_scalar_string,
        });
    }
    if let Some(call) = node.as_call_node() {
        if is_freeze_call(&call)
            && let Some(recv) = call.receiver()
        {
            return Some(resolve_prism_scope_binding(&recv, consts)?.freeze());
        }
        return None;
    }
    if let Some(arr) = node.as_array_node() {
        let mut out = Vec::new();
        let mut elem_groups = Vec::new();
        let mut fresh_elem = false;
        for el in arr.elements().iter() {
            if let Some(splat) = el.as_splat_node() {
                let inner = splat.expression()?;
                let inner_b = resolve_prism_scope_binding(&inner, consts)?;
                if out.len().saturating_add(inner_b.syms.len()) > MAX_SCOPE_CONST_LEN {
                    return None;
                }
                out.extend(inner_b.syms);
                for g in inner_b.elem_groups {
                    push_unique_group(&mut elem_groups, g);
                }
                fresh_elem |= inner_b.fresh_elem;
            } else if let Some(name) = symbol_value(&el) {
                if out.len() >= MAX_SCOPE_CONST_LEN {
                    return None;
                }
                out.push(Symbol::from(name.as_str()));
            } else if let Some(name) = string_value(&el) {
                if out.len() >= MAX_SCOPE_CONST_LEN {
                    return None;
                }
                out.push(Symbol::from(name.as_str()));
                fresh_elem = true;
            } else if let Some(call) = el.as_call_node()
                && is_freeze_call(&call)
                && let Some(recv) = call.receiver()
                && let Some(name) = symbol_or_string_value(&recv)
            {
                if out.len() >= MAX_SCOPE_CONST_LEN {
                    return None;
                }
                out.push(Symbol::from(name.as_str()));
            } else {
                return None;
            }
        }
        let mutable_groups = elem_groups.clone();
        return Some(ScopeBinding {
            syms: out,
            mutable_groups,
            elem_groups,
            fresh_container: true,
            fresh_elem,
            is_scalar_string: false,
        });
    }
    None
}

fn is_deferred_block_name(node: &ruby_prism::CallNode<'_>) -> bool {
    node.receiver().is_none() && DEFERRED_BLOCK_MACROS.contains(&constant_id_str(&node.name()))
}

fn is_deferred_block_call(node: &ruby_prism::CallNode<'_>) -> bool {
    is_deferred_block_name(node)
        && node.block().as_ref().is_some_and(|b| b.as_block_node().is_some())
}

fn is_pure_scope_macro_call(node: &ruby_prism::CallNode<'_>) -> bool {
    node.receiver().is_none() && PURE_SCOPE_CONTROLLER_MACROS.contains(&constant_id_str(&node.name()))
}

fn is_freeze_call(node: &ruby_prism::CallNode<'_>) -> bool {
    node.receiver().is_some()
        && constant_id_str(&node.name()) == "freeze"
        && node.arguments().is_none()
        && node.block().is_none()
}

struct PrismScopeInvalidator<'a> {
    consts: &'a mut ScopeConsts,
    /// `true` for arbitrary/composite statements and non-pure calls (any owned
    /// constant read invalidates mutable bindings); `false` inside pure
    /// controller macros (`before_action`, `with_options`, `rate_limit`, ...)
    /// so bare constant arguments stay valid while nested non-pure calls still
    /// switch to `true` and owned constant writes always remove the binding.
    invalidate_reads: bool,
    /// Depth inside nested `module` / `class` bodies within the controller.
    /// When `> 0`, unqualified constant writes and bare/`self` `remove_const`/
    /// `const_set` target the nested namespace rather than the controller,
    /// while qualified writes (`::WidgetsController::ACTIONS = ...`) and
    /// mutations of outer mutable constants still invalidate controller entries.
    nested_depth: usize,
}

impl<'pr> PrismScopeInvalidator<'_> {
    fn invalidate_write_path(&mut self, node: &Node<'pr>, mutates_old: bool) {
        if let Some(path) = prism_const_path(node) {
            match classify_const_owner(
                &path,
                self.consts.owner.as_ref(),
                self.consts.enclosing_nesting.as_deref(),
                &self.consts.local_const_names,
            ) {
                OwnerMatch::Exact(name) | OwnerMatch::Uncertain(name) => {
                    let name = name.clone();
                    if mutates_old {
                        self.consts.invalidate_if_mutable(&name);
                    }
                    self.consts.remove(&name);
                }
                OwnerMatch::Other => {}
            }
        } else if let Some(name) = prism_const_leaf_name(node) {
            // Dynamic parent (`self::ACTIONS = ...`, `klass::ACTIONS <<= ...`):
            // owner cannot be proven distinct, so invalidate the local binding.
            if mutates_old {
                self.consts.invalidate_if_mutable(&name);
            }
            self.consts.remove(&name);
        }
    }

    fn handle_const_mutation_call(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let method = constant_id_str(&node.name());
        let args: Vec<Node<'pr>> = node
            .arguments()
            .map(|a| a.arguments().iter().collect())
            .unwrap_or_default();
        let (is_const_set, target_arg) = match method {
            "remove_const" => (false, args.first()),
            "const_set" => (true, args.first()),
            "send" | "__send__" | "public_send" => match args.first().and_then(symbol_or_string_value) {
                Some(ref m) if m == "remove_const" => (false, args.get(1)),
                Some(ref m) if m == "const_set" => (true, args.get(1)),
                _ => return,
            },
            _ => return,
        };
        let targets_controller = match node.receiver() {
            None => self.nested_depth == 0,
            Some(r) if r.as_self_node().is_some() => self.nested_depth == 0,
            Some(r) if r.as_constant_read_node().is_some() || r.as_constant_path_node().is_some() => {
                prism_const_path(&r).map_or(true, |path| {
                    const_path_may_target_owner(
                        &path,
                        self.consts.owner.as_ref(),
                        self.consts.enclosing_nesting.as_deref(),
                        &self.consts.local_const_names,
                    )
                })
            }
            Some(_) => true,
        };
        if !targets_controller {
            return;
        }
        if let Some(arg) = target_arg
            && let Some(name) = symbol_or_string_value(arg)
        {
            let sym = Symbol::from(name.as_str());
            if is_const_set && self.nested_depth == 0 {
                self.consts.record_local_name(sym.clone());
            }
            // Replacing or removing a binding does not mutate the old array,
            // so aliases to that array stay valid.
            self.consts.remove(&sym);
        } else {
            self.consts.clear_entries();
        }
    }

    fn visit_invoked_callable(&mut self, expr: &Node<'pr>) {
        if let Some(parens) = expr.as_parentheses_node()
            && let Some(body) = parens.body()
        {
            let stmts = flatten_statements(body);
            if stmts.len() == 1 {
                self.visit_invoked_callable(&stmts[0]);
                return;
            }
        }
        if let Some(lambda) = expr.as_lambda_node() {
            if let Some(params) = lambda.parameters() {
                ruby_prism::Visit::visit(self, &params);
            }
            if let Some(body) = lambda.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            return;
        }
        if let Some(call) = expr.as_call_node()
            && call.receiver().is_none()
            && matches!(constant_id_str(&call.name()), "proc" | "lambda")
            && let Some(block) = call.block()
            && let Some(block_node) = block.as_block_node()
        {
            if let Some(args) = call.arguments() {
                ruby_prism::Visit::visit(self, &args.as_node());
            }
            if let Some(params) = block_node.parameters() {
                ruby_prism::Visit::visit(self, &params);
            }
            if let Some(body) = block_node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            return;
        }
        ruby_prism::Visit::visit(self, expr);
    }
}

impl<'pr> ruby_prism::Visit<'pr> for PrismScopeInvalidator<'_> {
    fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {}
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        let cp = node.constant_path();
        if self.nested_depth == 0 {
            if let Some(name) = prism_decl_local_name(&cp) {
                self.consts.record_local_name(name.clone());
                self.consts.remove(&name);
            } else {
                self.invalidate_write_path(&cp, false);
            }
        } else if cp.as_constant_path_node().is_some() {
            self.invalidate_write_path(&cp, false);
        }
        let prev_reads = self.invalidate_reads;
        self.invalidate_reads = true;
        if let Some(cp_node) = cp.as_constant_path_node()
            && let Some(parent) = cp_node.parent()
        {
            ruby_prism::Visit::visit(self, &parent);
        }
        if let Some(superclass) = node.superclass() {
            ruby_prism::Visit::visit(self, &superclass);
        }
        self.nested_depth += 1;
        if let Some(body) = node.body() {
            ruby_prism::Visit::visit(self, &body);
        }
        self.nested_depth -= 1;
        self.invalidate_reads = prev_reads;
    }
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let cp = node.constant_path();
        if self.nested_depth == 0 {
            if let Some(name) = prism_decl_local_name(&cp) {
                self.consts.record_local_name(name.clone());
                self.consts.remove(&name);
            } else {
                self.invalidate_write_path(&cp, false);
            }
        } else if cp.as_constant_path_node().is_some() {
            self.invalidate_write_path(&cp, false);
        }
        let prev_reads = self.invalidate_reads;
        self.invalidate_reads = true;
        if let Some(cp_node) = cp.as_constant_path_node()
            && let Some(parent) = cp_node.parent()
        {
            ruby_prism::Visit::visit(self, &parent);
        }
        self.nested_depth += 1;
        if let Some(body) = node.body() {
            ruby_prism::Visit::visit(self, &body);
        }
        self.nested_depth -= 1;
        self.invalidate_reads = prev_reads;
    }
    fn visit_lambda_node(&mut self, _node: &ruby_prism::LambdaNode<'pr>) {}

    fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
        if self.invalidate_reads {
            let name = Symbol::from(constant_id_str(&node.name()));
            self.consts.invalidate_if_mutable(&name);
        }
    }

    fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
        if self.invalidate_reads {
            let n = node.as_node();
            if let Some(path) = prism_const_path(&n) {
                if let OwnerMatch::Exact(name) | OwnerMatch::Uncertain(name) = classify_const_owner(
                    &path,
                    self.consts.owner.as_ref(),
                    self.consts.enclosing_nesting.as_deref(),
                    &self.consts.local_const_names,
                ) {
                    let name = name.clone();
                    self.consts.invalidate_if_mutable(&name);
                }
            } else if let Some(name) = prism_const_leaf_name(&n) {
                self.consts.invalidate_if_mutable(&name);
            }
        }
        ruby_prism::visit_constant_path_node(self, node);
    }

    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        if is_deferred_block_call(node) {
            if let Some(args) = node.arguments() {
                ruby_prism::Visit::visit(self, &args.as_node());
            }
            return;
        }
        if !self.invalidate_reads && !is_pure_scope_macro_call(node) && !is_freeze_call(node) {
            let prev = self.invalidate_reads;
            self.invalidate_reads = true;
            self.visit_call_node(node);
            self.invalidate_reads = prev;
            return;
        }
        self.handle_const_mutation_call(node);
        if !is_deferred_block_name(node)
            && let Some(block) = node.block()
            && let Some(block_arg) = block.as_block_argument_node()
            && let Some(expr) = block_arg.expression()
        {
            if let Some(recv) = node.receiver() {
                ruby_prism::Visit::visit(self, &recv);
            }
            if let Some(args) = node.arguments() {
                ruby_prism::Visit::visit(self, &args.as_node());
            }
            self.visit_invoked_callable(&expr);
            return;
        }
        if matches!(constant_id_str(&node.name()), "call" | "[]" | "yield" | "===")
            && let Some(recv) = node.receiver()
        {
            self.visit_invoked_callable(&recv);
            if let Some(args) = node.arguments() {
                ruby_prism::Visit::visit(self, &args.as_node());
            }
            if let Some(block) = node.block() {
                ruby_prism::Visit::visit(self, &block);
            }
            return;
        }
        ruby_prism::visit_call_node(self, node);
    }

    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        if self.nested_depth == 0 {
            let name = Symbol::from(constant_id_str(&node.name()));
            self.consts.record_local_name(name.clone());
            self.consts.remove(&name);
        }
        ruby_prism::visit_constant_write_node(self, node);
    }

    fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
        if self.nested_depth == 0 {
            let name = Symbol::from(constant_id_str(&node.name()));
            self.consts.record_local_name(name.clone());
            self.consts.remove(&name);
        }
        ruby_prism::visit_constant_or_write_node(self, node);
    }

    fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
        if self.nested_depth == 0 {
            let name = Symbol::from(constant_id_str(&node.name()));
            self.consts.record_local_name(name.clone());
            self.consts.remove(&name);
        }
        ruby_prism::visit_constant_and_write_node(self, node);
    }

    fn visit_constant_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantOperatorWriteNode<'pr>,
    ) {
        let name = Symbol::from(constant_id_str(&node.name()));
        // Even inside a nested module, `ACTIONS <<= :x` reads and mutates the
        // outer constant before binding the result in the nested namespace.
        self.consts.invalidate_if_mutable(&name);
        if self.nested_depth == 0 {
            self.consts.record_local_name(name.clone());
            self.consts.remove(&name);
        }
        ruby_prism::visit_constant_operator_write_node(self, node);
    }

    fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
        if self.nested_depth == 0 {
            let name = Symbol::from(constant_id_str(&node.name()));
            self.consts.record_local_name(name.clone());
            self.consts.remove(&name);
        }
    }

    fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
        self.invalidate_write_path(&node.target().as_node(), false);
        ruby_prism::visit_constant_path_write_node(self, node);
    }

    fn visit_constant_path_or_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathOrWriteNode<'pr>,
    ) {
        self.invalidate_write_path(&node.target().as_node(), false);
        ruby_prism::visit_constant_path_or_write_node(self, node);
    }

    fn visit_constant_path_and_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathAndWriteNode<'pr>,
    ) {
        self.invalidate_write_path(&node.target().as_node(), false);
        ruby_prism::visit_constant_path_and_write_node(self, node);
    }

    fn visit_constant_path_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>,
    ) {
        self.invalidate_write_path(&node.target().as_node(), true);
        ruby_prism::visit_constant_path_operator_write_node(self, node);
    }

    fn visit_constant_path_target_node(&mut self, node: &ruby_prism::ConstantPathTargetNode<'pr>) {
        self.invalidate_write_path(&node.as_node(), false);
        ruby_prism::visit_constant_path_target_node(self, node);
    }
}

fn invalidate_prism_mutable_refs(node: &Node<'_>, consts: &mut ScopeConsts) {
    let mut visitor = PrismScopeInvalidator { consts, invalidate_reads: true, nested_depth: 0 };
    ruby_prism::Visit::visit(&mut visitor, node);
}

fn invalidate_prism_call_receivers(node: &Node<'_>, consts: &mut ScopeConsts) {
    let mut visitor = PrismScopeInvalidator { consts, invalidate_reads: false, nested_depth: 0 };
    ruby_prism::Visit::visit(&mut visitor, node);
}

/// Record (or invalidate) class-body constant assignments as controller
/// statements are scanned in source order:
/// - plain `NAME = rhs` and lexically same-owner `Owner::NAME = rhs` update on
///   static RHS and remove on dynamic RHS;
/// - qualified writes whose owner cannot be resolved safely invalidate the
///   potentially affected local binding instead of retaining stale values;
/// - compound writes (`||=`, `&&=`, `<<=`, multi-assign) and constant writes
///   inside conditional/composite statements invalidate owned targets (with
///   operator assignments invalidating mutable aliases too);
/// - arbitrary statements referencing a mutable constant (unfrozen Array or
///   unfrozen String, even inside a shallowly frozen Array) invalidate that
///   mutable group and its aliases.
fn record_prism_scope_const(stmt: &Node<'_>, consts: &mut ScopeConsts) {
    if let Some(write) = stmt.as_constant_write_node() {
        let name = Symbol::from(constant_id_str(&write.name()));
        consts.record_local_name(name.clone());
        let rhs = write.value();
        match resolve_prism_scope_binding(&rhs, consts) {
            Some(binding) => {
                let entry = binding.into_entry(consts);
                consts.entries.insert(name, entry);
            }
            None => {
                invalidate_prism_mutable_refs(&rhs, consts);
                consts.remove(&name);
            }
        }
        return;
    }
    if let Some(write) = stmt.as_constant_path_write_node() {
        let target_node = write.target().as_node();
        let rhs = write.value();
        if let Some(path) = prism_const_path(&target_node) {
            match classify_const_owner(
                &path,
                consts.owner.as_ref(),
                consts.enclosing_nesting.as_deref(),
                &consts.local_const_names,
            ) {
                OwnerMatch::Exact(name) => {
                    let name = name.clone();
                    match resolve_prism_scope_binding(&rhs, consts) {
                        Some(binding) => {
                            let entry = binding.into_entry(consts);
                            consts.entries.insert(name, entry);
                        }
                        None => {
                            invalidate_prism_mutable_refs(&rhs, consts);
                            consts.remove(&name);
                        }
                    }
                }
                OwnerMatch::Uncertain(name) => {
                    let name = name.clone();
                    invalidate_prism_mutable_refs(&rhs, consts);
                    consts.remove(&name);
                }
                OwnerMatch::Other => {
                    invalidate_prism_mutable_refs(&rhs, consts);
                }
            }
        } else {
            invalidate_prism_mutable_refs(&rhs, consts);
            if let Some(name) = prism_const_leaf_name(&target_node) {
                consts.remove(&name);
            }
        }
        return;
    }
    if stmt.as_class_node().is_some() || stmt.as_module_node().is_some() {
        invalidate_prism_mutable_refs(stmt, consts);
        return;
    }
    if stmt.as_def_node().is_some() || stmt.as_alias_method_node().is_some() {
        return;
    }
    if let Some(call) = stmt.as_call_node()
        && is_pure_scope_macro_call(&call)
    {
        invalidate_prism_call_receivers(stmt, consts);
        return;
    }
    invalidate_prism_mutable_refs(stmt, consts);
}

/// IR twin of [`resolve_prism_scope_value`], shared by block/lambda filters
/// (`lambda_filter_target_with_consts`), `around_block_filter_with_consts`,
/// and `rate_limit`.
pub(crate) fn resolve_expr_symbol_list(
    expr: &Expr,
    owner: Option<&ClassId>,
    consts: &ScopeConsts,
) -> Option<Vec<Symbol>> {
    resolve_expr_scope_binding(expr, owner, consts).map(|b| b.syms)
}

fn resolve_expr_scope_binding(
    expr: &Expr,
    owner: Option<&ClassId>,
    consts: &ScopeConsts,
) -> Option<ScopeBinding> {
    match &*expr.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(ScopeBinding {
            syms: vec![value.clone()],
            mutable_groups: Vec::new(),
            elem_groups: Vec::new(),
            fresh_container: false,
            fresh_elem: false,
            is_scalar_string: false,
        }),
        ExprNode::Lit { value: Literal::Str { value } } => Some(ScopeBinding {
            syms: vec![Symbol::from(value.as_str())],
            mutable_groups: Vec::new(),
            elem_groups: Vec::new(),
            fresh_container: false,
            fresh_elem: true,
            is_scalar_string: true,
        }),
        ExprNode::Const { path } => {
            let OwnerMatch::Exact(name) = classify_const_owner(
                path,
                owner.or(consts.owner.as_ref()),
                consts.enclosing_nesting.as_deref(),
                &consts.local_const_names,
            ) else {
                return None;
            };
            let entry = consts.get(name)?;
            Some(ScopeBinding {
                syms: entry.syms.clone(),
                mutable_groups: entry.mutable_groups.clone(),
                elem_groups: entry.elem_groups.clone(),
                fresh_container: false,
                fresh_elem: false,
                is_scalar_string: entry.is_scalar_string,
            })
        }
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
            if method.as_str() == "freeze" && args.is_empty() =>
        {
            Some(resolve_expr_scope_binding(recv, owner, consts)?.freeze())
        }
        ExprNode::Array { elements, .. } => {
            let mut out = Vec::new();
            let mut elem_groups = Vec::new();
            let mut fresh_elem = false;
            for el in elements {
                match &*el.node {
                    ExprNode::Splat { value } => {
                        let inner_b = resolve_expr_scope_binding(value, owner, consts)?;
                        if out.len().saturating_add(inner_b.syms.len()) > MAX_SCOPE_CONST_LEN {
                            return None;
                        }
                        out.extend(inner_b.syms);
                        for g in inner_b.elem_groups {
                            push_unique_group(&mut elem_groups, g);
                        }
                        fresh_elem |= inner_b.fresh_elem;
                    }
                    ExprNode::Lit { value: Literal::Sym { value } } => {
                        if out.len() >= MAX_SCOPE_CONST_LEN {
                            return None;
                        }
                        out.push(value.clone());
                    }
                    ExprNode::Lit { value: Literal::Str { value } } => {
                        if out.len() >= MAX_SCOPE_CONST_LEN {
                            return None;
                        }
                        out.push(Symbol::from(value.as_str()));
                        fresh_elem = true;
                    }
                    ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                        if method.as_str() == "freeze" && args.is_empty() =>
                    {
                        if out.len() >= MAX_SCOPE_CONST_LEN {
                            return None;
                        }
                        match &*recv.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => {
                                out.push(value.clone());
                            }
                            ExprNode::Lit { value: Literal::Str { value } } => {
                                out.push(Symbol::from(value.as_str()));
                            }
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            }
            let mutable_groups = elem_groups.clone();
            Some(ScopeBinding {
                syms: out,
                mutable_groups,
                elem_groups,
                fresh_container: true,
                fresh_elem,
                is_scalar_string: false,
            })
        }
        _ => None,
    }
}

fn invalidate_expr_const_target(
    target: &LValue,
    owner: Option<&ClassId>,
    consts: &mut ScopeConsts,
    mutates_old: bool,
) {
    if let LValue::Const { path } = target {
        if path.len() == 1 && !path[0].as_str().is_empty() {
            consts.record_local_name(path[0].clone());
        }
        if let OwnerMatch::Exact(name) | OwnerMatch::Uncertain(name) = classify_const_owner(
            path,
            owner.or(consts.owner.as_ref()),
            consts.enclosing_nesting.as_deref(),
            &consts.local_const_names,
        ) {
            let name = name.clone();
            if mutates_old {
                consts.invalidate_if_mutable(&name);
            }
            consts.remove(&name);
        }
    }
}

fn is_deferred_block_expr_call(
    recv: &Option<Expr>,
    method: &Symbol,
    block: &Option<Expr>,
) -> bool {
    recv.is_none()
        && DEFERRED_BLOCK_MACROS.contains(&method.as_str())
        && block.as_ref().is_some_and(|b| matches!(&*b.node, ExprNode::Lambda { .. }))
}

fn expr_sym_or_str(expr: &Expr) -> Option<&str> {
    match &*expr.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
        _ => None,
    }
}

fn handle_expr_const_mutation_call(
    recv: &Option<Expr>,
    method: &Symbol,
    args: &[Expr],
    owner: Option<&ClassId>,
    consts: &mut ScopeConsts,
) {
    let (is_const_set, target_arg) = match method.as_str() {
        "remove_const" => (false, args.first()),
        "const_set" => (true, args.first()),
        "send" | "__send__" | "public_send" => match args.first().and_then(expr_sym_or_str) {
            Some("remove_const") => (false, args.get(1)),
            Some("const_set") => (true, args.get(1)),
            _ => return,
        },
        _ => return,
    };
    let targets_controller = match recv {
        None => true,
        Some(r) => match &*r.node {
            ExprNode::SelfRef => true,
            ExprNode::Const { path } => const_path_may_target_owner(
                path,
                owner.or(consts.owner.as_ref()),
                consts.enclosing_nesting.as_deref(),
                &consts.local_const_names,
            ),
            _ => true,
        },
    };
    if !targets_controller {
        return;
    }
    if let Some(arg) = target_arg
        && let Some(name) = expr_sym_or_str(arg)
    {
        let sym = Symbol::from(name);
        if is_const_set {
            consts.record_local_name(sym.clone());
        }
        consts.remove(&sym);
    } else {
        consts.clear_entries();
    }
}

fn visit_invoked_expr_callable(
    expr: &Expr,
    owner: Option<&ClassId>,
    consts: &mut ScopeConsts,
    invalidate_reads: bool,
) {
    match &*expr.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => {
            visit_invoked_expr_callable(&exprs[0], owner, consts, invalidate_reads);
        }
        ExprNode::Lambda { .. } => {
            expr.node.for_each_child(&mut |child| {
                invalidate_expr_scope_refs(child, owner, consts, invalidate_reads);
            });
        }
        ExprNode::Send { recv: None, method, args, block: Some(b), .. }
            if matches!(method.as_str(), "proc" | "lambda")
                && matches!(&*b.node, ExprNode::Lambda { .. }) =>
        {
            for a in args {
                invalidate_expr_scope_refs(a, owner, consts, invalidate_reads);
            }
            b.node.for_each_child(&mut |child| {
                invalidate_expr_scope_refs(child, owner, consts, invalidate_reads);
            });
        }
        _ => invalidate_expr_scope_refs(expr, owner, consts, invalidate_reads),
    }
}

fn invalidate_expr_scope_refs(
    expr: &Expr,
    owner: Option<&ClassId>,
    consts: &mut ScopeConsts,
    invalidate_reads: bool,
) {
    match &*expr.node {
        ExprNode::Lambda { .. } => return,
        ExprNode::Const { path } => {
            if invalidate_reads
                && let OwnerMatch::Exact(name) | OwnerMatch::Uncertain(name) = classify_const_owner(
                    path,
                    owner.or(consts.owner.as_ref()),
                    consts.enclosing_nesting.as_deref(),
                    &consts.local_const_names,
                )
            {
                let name = name.clone();
                consts.invalidate_if_mutable(&name);
            }
            return;
        }
        ExprNode::Assign { target, .. } => {
            invalidate_expr_const_target(target, owner, consts, false);
        }
        ExprNode::OpAssign { target, op, .. } => {
            let mutates_old =
                !matches!(op, crate::expr::OpAssignOp::OrOr | crate::expr::OpAssignOp::AndAnd);
            invalidate_expr_const_target(target, owner, consts, mutates_old);
        }
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                invalidate_expr_const_target(target, owner, consts, false);
            }
        }
        ExprNode::Send { recv, method, args, block, .. } => {
            if is_deferred_block_expr_call(recv, method, block) {
                for a in args {
                    invalidate_expr_scope_refs(a, owner, consts, invalidate_reads);
                }
                return;
            }
            handle_expr_const_mutation_call(recv, method, args, owner, consts);
            let is_pure = recv.is_none() && PURE_SCOPE_CONTROLLER_MACROS.contains(&method.as_str());
            let is_freeze = recv.is_some()
                && method.as_str() == "freeze"
                && args.is_empty()
                && block.is_none();
            let next_reads = invalidate_reads || (!is_pure && !is_freeze);
            if let Some(r) = recv {
                if matches!(method.as_str(), "call" | "[]" | "yield" | "===") {
                    visit_invoked_expr_callable(r, owner, consts, next_reads);
                } else {
                    invalidate_expr_scope_refs(r, owner, consts, next_reads);
                }
            }
            for a in args {
                invalidate_expr_scope_refs(a, owner, consts, next_reads);
            }
            if let Some(b) = block {
                visit_invoked_expr_callable(b, owner, consts, next_reads);
            }
            return;
        }
        _ => {}
    }
    expr.node.for_each_child(&mut |child| {
        invalidate_expr_scope_refs(child, owner, consts, invalidate_reads);
    });
}

/// IR twin of [`record_prism_scope_const`] for passes walking `Controller.body`.
pub(crate) fn record_expr_scope_const(
    expr: &Expr,
    owner: Option<&ClassId>,
    consts: &mut ScopeConsts,
) {
    consts.apply_barriers_before(expr.span);
    let eff_owner = owner.or(consts.owner.as_ref()).cloned();
    match &*expr.node {
        ExprNode::Assign { target: LValue::Const { path }, value } => {
            if path.len() == 1 && !path[0].as_str().is_empty() {
                consts.record_local_name(path[0].clone());
            }
            match classify_const_owner(
                path,
                eff_owner.as_ref(),
                consts.enclosing_nesting.as_deref(),
                &consts.local_const_names,
            ) {
                OwnerMatch::Exact(name) => {
                    let name = name.clone();
                    match resolve_expr_scope_binding(value, eff_owner.as_ref(), consts) {
                        Some(binding) => {
                            let entry = binding.into_entry(consts);
                            consts.entries.insert(name, entry);
                        }
                        None => {
                            invalidate_expr_scope_refs(value, eff_owner.as_ref(), consts, true);
                            consts.remove(&name);
                        }
                    }
                }
                OwnerMatch::Uncertain(name) => {
                    let name = name.clone();
                    invalidate_expr_scope_refs(value, eff_owner.as_ref(), consts, true);
                    consts.remove(&name);
                }
                OwnerMatch::Other => {
                    invalidate_expr_scope_refs(value, eff_owner.as_ref(), consts, true);
                }
            }
        }
        ExprNode::Send { recv: None, method, .. }
            if PURE_SCOPE_CONTROLLER_MACROS.contains(&method.as_str()) =>
        {
            invalidate_expr_scope_refs(expr, eff_owner.as_ref(), consts, false);
        }
        _ => invalidate_expr_scope_refs(expr, eff_owner.as_ref(), consts, true),
    }
}

/// A `only:`/`except:` value `is_recognized_scope_value` declined —
/// named the same way every other `IngestError::Unsupported` in this
/// module is, just without `with_options`'s shared prefix (this fires
/// for a plain filter call too, not only a composed one).
fn scope_gap(file: &str, macro_name: &str, key: &str) -> IngestError {
    IngestError::Unsupported {
        file: file.into(),
        message: format!(
            "`{macro_name}` `{key}:` is not a literal Symbol/String or an array of them; the filter is refused rather than silently applied to every action"
        ),
    }
}

#[derive(Clone, Copy)]
enum GuardRefusal {
    RailsRaises,
    Unread,
}

fn guard_gap(file: &str, macro_name: &str, key: &str, refusal: GuardRefusal) -> IngestError {
    let why = match refusal {
        GuardRefusal::RailsRaises => {
            "holds a String, for which Rails raises ArgumentError as the class loads (it takes a Symbol, a lambda/proc or an array of them)"
        }
        GuardRefusal::Unread => {
            "is not a Symbol, a lambda/proc or a literal array of them; the filter is refused rather than silently run without its condition"
        }
    };
    IngestError::Unsupported { file: file.into(), message: format!("`{macro_name}` `{key}:` {why}") }
}

fn unread_options_gap(file: &str, macro_name: &str) -> IngestError {
    IngestError::Unsupported {
        file: file.into(),
        message: format!(
            "`{macro_name}` takes an argument or option that is not a literal, which may hold its conditions; the filter is refused rather than silently run without them"
        ),
    }
}

pub(super) fn unread_filter_gap(file: &str, filter: &crate::dialect::Filter) -> IngestError {
    use crate::dialect::FilterKind;
    let macro_name = match filter.kind {
        FilterKind::Before => "before_action",
        FilterKind::Around => "around_action",
        FilterKind::After => "after_action",
        FilterKind::Skip => "skip_before_action",
        FilterKind::SkipAround => "skip_around_action",
        FilterKind::SkipAfter => "skip_after_action",
    };
    let call = format!("{macro_name} :{}", filter.target.as_str());
    if filter.unread_options {
        unread_options_gap(file, &call)
    } else {
        guard_gap(file, &call, "if:`/`unless", GuardRefusal::Unread)
    }
}

#[derive(Default)]
struct FilterGuards {
    if_cond: Option<Symbol>,
    unless_cond: Option<Symbol>,
    if_cond_expr: Option<Expr>,
    unless_cond_expr: Option<Expr>,
}

impl FilterGuards {
    fn read(&mut self, key: &str, value: &Expr, skip: bool) -> Result<(), GuardRefusal> {
        let is_if = key == "if";
        let (cond, cond_expr) = if is_if {
            (&mut self.if_cond, &mut self.if_cond_expr)
        } else {
            (&mut self.unless_cond, &mut self.unless_cond_expr)
        };
        (*cond, *cond_expr) = (None, None);
        let lit_bool = |value: bool| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value } });
        let elements = match &*value.node {
            ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } } => &[],
            ExprNode::Lit { value: Literal::Str { value } } if value.trim().is_empty() => &[],
            ExprNode::Array { elements, .. } => elements.as_slice(),
            _ => std::slice::from_ref(value),
        };
        if elements.iter().any(|e| matches!(&*e.node, ExprNode::Lit { value: Literal::Str { .. } })) {
            return Err(GuardRefusal::RailsRaises);
        }
        match elements {
            // Rails replaces the callback with an unconditional copy here, so the skip must stay and never hold.
            [] if skip => *cond_expr = Some(lit_bool(!is_if)),
            [] => {}
            [only] if ir_symbol(only).is_some() => *cond = ir_symbol(only),
            _ => {
                // Rails appends a skip's conditions to the opposite option of the callback, which swaps "all" and "any".
                let op = if is_if != skip { BoolOpKind::And } else { BoolOpKind::Or };
                let conds: Option<Vec<Expr>> = elements.iter().map(guard_condition).collect();
                *cond_expr = conds.ok_or(GuardRefusal::Unread)?.into_iter().reduce(|left, right| {
                    let surface = BoolOpSurface::Symbol;
                    Expr::new(Span::synthetic(), ExprNode::BoolOp { op, surface, left, right })
                });
            }
        }
        Ok(())
    }
}

fn guard_condition(e: &Expr) -> Option<Expr> {
    if let Some(method) = ir_symbol(e) {
        return Some(Expr::new(
            e.span,
            ExprNode::Send { recv: None, method, args: vec![], block: None, parenthesized: false },
        ));
    }
    let lambda = match &*e.node {
        ExprNode::Send { recv: None, method, args, block: Some(b), .. }
            if args.is_empty() && matches!(method.as_str(), "lambda" | "proc") =>
        {
            b
        }
        _ => e,
    };
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*lambda.node else {
        return None;
    };
    let mut body = without_tail_jump(body);
    if matches!(&*body.node, ExprNode::Seq { exprs } if exprs.is_empty()) {
        return Some(Expr::new(body.span, ExprNode::Lit { value: Literal::Bool { value: false } }));
    }
    if jumps_out_of_guard(&body) {
        return None;
    }
    // Not extracted without it: the default's code runs before the body in Rails.
    if extra_params.iter().any(|p| p.default.is_some()) {
        return None;
    }
    let formals = params.iter().chain(rest_param).chain(block_param).chain(extra_params.iter().map(|p| &p.name));
    if formals.clone().any(|name| reads_local(&body, name)) {
        let [controller] = params.as_slice() else { return None };
        if formals.count() != 1 || super::app::body_shadows_param(&body, controller) {
            return None;
        }
        call_on_self(&mut body, controller);
        super::app::rewrite_var_to_self_ref(&mut body, controller);
    }
    Some(body)
}

fn call_on_self(e: &mut Expr, controller: &Symbol) {
    e.node.for_each_child_mut(&mut |c| call_on_self(c, controller));
    if let ExprNode::Send { recv, method, .. } = &mut *e.node
        && method.as_str().starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && !method.as_str().ends_with('=')
        && recv.as_ref().is_some_and(|r| matches!(&*r.node, ExprNode::Var { name, .. } if name == controller))
    {
        // Not `self.params`: the later passes know the request's readers by their receiverless spelling.
        *recv = None;
    }
}

fn without_tail_jump(body: &Expr) -> Expr {
    match &*body.node {
        ExprNode::Return { value } | ExprNode::Next { value: Some(value) } => value.clone(),
        ExprNode::Seq { exprs } if !exprs.is_empty() => {
            let mut exprs = exprs.clone();
            let last = exprs.pop().expect("checked non-empty");
            exprs.push(without_tail_jump(&last));
            Expr::new(body.span, ExprNode::Seq { exprs })
        }
        _ => body.clone(),
    }
}

fn jumps_out_of_guard(body: &Expr) -> bool {
    fn returns(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Return { .. });
        // A `-> { … }` held as a value keeps its own `return`; one in a call's block leaves the guard.
        let is_call_block = |c: &Expr| match &*e.node {
            ExprNode::Send { block: Some(b), method, .. } => std::ptr::eq(b, c) && method.as_str() != "lambda",
            _ => false,
        };
        e.node.for_each_child(&mut |c| match &*c.node {
            ExprNode::Lambda { body, .. } if is_call_block(c) => found = found || returns(body),
            ExprNode::Lambda { .. } => {}
            _ => found = found || returns(c),
        });
        found
    }
    fn breaks(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Break { .. });
        if !matches!(&*e.node, ExprNode::Lambda { .. } | ExprNode::While { .. }) {
            e.node.for_each_child(&mut |c| found = found || breaks(c));
        }
        found
    }
    contains_next_outside_loop_or_block(body) || returns(body) || breaks(body)
}

fn reads_local(e: &Expr, name: &Symbol) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Var { name: n, .. } if n == name);
    e.node.for_each_child(&mut |c| found = found || reads_local(c, name));
    found
}

fn option_pairs<'a>(options: &Node<'a>) -> (Vec<ruby_prism::AssocNode<'a>>, bool) {
    let elements = match (options.as_keyword_hash_node(), options.as_hash_node()) {
        (Some(hash), _) => hash.elements(),
        (_, Some(hash)) => hash.elements(),
        _ => return (Vec::new(), false),
    };
    let mut pairs = Vec::new();
    let mut complete = true;
    for element in elements.iter() {
        if let Some(pair) = element.as_assoc_node() {
            pairs.push(pair);
        } else if let Some(value) = element.as_assoc_splat_node().and_then(|splat| splat.value()) {
            let (inner, inner_complete) = option_pairs(&value);
            pairs.extend(inner);
            complete &= inner_complete;
        } else {
            complete = false;
        }
    }
    (pairs, complete)
}

/// Recognize a controller filter declaration (`before_action`,
/// `around_action`, `after_action`, `skip_before_action`) and return one
/// [`Filter`] per leading symbol target, all sharing the call's `only:` /
/// `except:` scoping. Rails runs every named target on the same actions,
/// so `before_action :a, :b, only: [:x]` becomes two filters guarding `x`
/// — the previous single-target parse silently dropped every symbol after
/// the first, hiding their ivar assignments from analyze and their calls
/// from the emitted dispatch chain.
///
/// Returns `Ok(None)` for non-filter calls and for filter calls with no
/// symbol target — notably the block form `before_action { ... }`, which
/// has no named method to reference. Those fall through to `Unknown`,
/// round-trip verbatim, and have their ivars harvested directly during
/// analyze.
///
/// Returns `Err` for an `only:`/`except:` value
/// `is_recognized_scope_value` declines — never silently, since an
/// unreadable scope would otherwise read as "every action" (see that
/// function's doc comment) — for a String `if:`/`unless:`, and for a
/// block or lambda target whose conditions cannot be read. Every other
/// unmodeled shape still falls through to `Ok(None)`.
pub(super) fn parse_filter_call(
    stmt: &Node<'_>,
    file: &str,
) -> IngestResult<Option<Vec<crate::dialect::Filter>>> {
    parse_filter_call_on(stmt, file, None)
}

/// [`parse_filter_call`], also reading a call on the local `receiver`: the
/// `base` of a `def self.included(base)` hook.
pub(super) fn parse_filter_call_on(
    stmt: &Node<'_>,
    file: &str,
    receiver: Option<&str>,
) -> IngestResult<Option<Vec<crate::dialect::Filter>>> {
    parse_filter_call_with_consts(stmt, file, receiver, &ScopeConsts::default())
}

fn parse_filter_call_with_consts(
    stmt: &Node<'_>,
    file: &str,
    receiver: Option<&str>,
    consts: &ScopeConsts,
) -> IngestResult<Option<Vec<crate::dialect::Filter>>> {
    use crate::dialect::{Filter, FilterKind};

    let Some(call) = stmt.as_call_node() else { return Ok(None) };
    let on_receiver = call.receiver().is_some_and(|r| {
        r.as_local_variable_read_node().is_some_and(|read| Some(constant_id_str(&read.name())) == receiver)
    });
    if call.receiver().is_some() && !on_receiver {
        return Ok(None);
    }
    let macro_name = constant_id_str(&call.name());
    if macro_name == "protect_from_forgery" || macro_name == "skip_forgery_protection" {
        return parse_forgery_macro(&call, macro_name == "protect_from_forgery", file, consts);
    }
    let kind = match macro_name {
        // `append_*` is Rails' alias of the plain macro (AbstractController::Callbacks).
        "before_action" | "prepend_before_action" | "append_before_action" => FilterKind::Before,
        "around_action" | "append_around_action" | "prepend_around_action" => FilterKind::Around,
        "after_action" | "append_after_action" => FilterKind::After,
        "skip_before_action" => FilterKind::Skip,
        "skip_around_action" => FilterKind::SkipAround,
        "skip_after_action" => FilterKind::SkipAfter,
        _ => return Ok(None),
    };
    // Rails moves a `prepend_before_action` or `prepend_around_action`
    // callback to the head of the WHOLE chain, ahead of inherited filters
    // too — see `Filter::prepend`. `prepend_after_action` is not modeled:
    // no controller in this codebase's fixtures uses it, so it stays
    // unrecognized rather than risk a wrong-order claim.
    let mut prepend = matches!(macro_name, "prepend_before_action" | "prepend_around_action");

    let Some(args) = call.arguments() else { return Ok(None) };

    let mut targets: Vec<(Symbol, Span)> = Vec::new();
    let mut only: Vec<Symbol> = Vec::new();
    let mut except: Vec<Symbol> = Vec::new();
    let mut only_style = crate::expr::ArrayStyle::default();
    let mut except_style = crate::expr::ArrayStyle::default();
    let mut guards = FilterGuards::default();
    let mut unread_guard = false;
    let mut unread_options = false;
    let mut only_present = false;
    let mut block_target = call.block().is_some_and(|b| b.as_block_node().is_some());
    let mut unread: Option<IngestError> = None;

    for arg in args.arguments().iter() {
        if let Some(sym) = symbol_value(&arg) {
            let loc = arg.location();
            targets.push((
                Symbol::from(sym.as_str()),
                Span {
                    file: super::sources::file_id(file),
                    start: loc.start_offset() as u32,
                    end: loc.end_offset() as u32,
                },
            ));
            continue;
        }
        if targets.is_empty() && !block_target && is_lambda_literal(&arg) {
            block_target = true;
            continue;
        }
        let (pairs, complete) = option_pairs(&arg);
        // Not read for a block target: ingest writes `**{ if: :a? }, only: :b` as a `merge` call, whose options the lowering never sees.
        let merged = block_target
            && arg.as_keyword_hash_node().is_some_and(|hash| {
                let elements = hash.elements();
                elements.len() > 1 && elements.iter().any(|e| e.as_assoc_splat_node().is_some())
            });
        if !complete || merged {
            unread_guard = true;
            unread_options = true;
        }
        for assoc in pairs {
            let Some(key) = symbol_value(&assoc.key()) else {
                // Rails looks its options up by Symbol, so a String key is one it never reads.
                if assoc.key().as_string_node().is_none() {
                    unread_guard = true;
                    unread_options = true;
                }
                continue;
            };
            let value = assoc.value();
            match key.as_str() {
                "only" => {
                    only_present = true;
                    let Some(list) = resolve_prism_scope_value(&value, consts) else {
                        return Err(scope_gap(file, macro_name, "only"));
                    };
                    only = list;
                    only_style = symbol_list_style(&value);
                }
                "except" => {
                    let Some(list) = resolve_prism_scope_value(&value, consts) else {
                        return Err(scope_gap(file, macro_name, "except"));
                    };
                    except = list;
                    except_style = symbol_list_style(&value);
                }
                "if" | "unless" => {
                    let read = match ingest_expr(&value, file) {
                        Ok(value) => guards.read(&key, &value, kind.is_skip()),
                        Err(_) => Err(GuardRefusal::Unread),
                    };
                    match read {
                        Ok(()) => {}
                        Err(refusal @ GuardRefusal::RailsRaises) => {
                            return Err(guard_gap(file, macro_name, &key, refusal));
                        }
                        Err(refusal) => {
                            unread_guard = true;
                            unread.get_or_insert_with(|| guard_gap(file, macro_name, &key, refusal));
                        }
                    }
                }
                "prepend" => {
                    if value.as_true_node().is_some() {
                        prepend = true;
                    } else if value.as_false_node().is_none() && value.as_nil_node().is_none() {
                        unread_guard = true;
                        unread_options = true;
                    }
                }
                _ => {}
            }
        }
    }

    if targets.is_empty() {
        if block_target && unread_guard {
            return Err(unread.unwrap_or_else(|| unread_options_gap(file, macro_name)));
        }
        return Ok(None);
    }

    Ok(Some(
        targets
            .into_iter()
            .map(|(target, target_span)| Filter {
                kind: kind.clone(),
                target,
                target_span,
                from_concern: None,
                only: only.clone(),
                except: except.clone(),
                only_style,
                except_style,
                if_cond: guards.if_cond.clone(),
                unless_cond: guards.unless_cond.clone(),
                if_cond_expr: guards.if_cond_expr.clone(),
                unless_cond_expr: guards.unless_cond_expr.clone(),
                unread_guard,
                unread_options,
                only_present,
                block: None,
                prepend,
                forgery_strategy: None,
            })
            .collect(),
    ))
}

/// The framework method both forgery macros name. Rails defines them as
/// callbacks on it (actionpack's `request_forgery_protection.rb`):
///
/// ```ruby
/// def protect_from_forgery(options = {})
///   # …strategy/storage setup…
///   before_action :verify_authenticity_token, options
/// end
///
/// def skip_forgery_protection(options = {})
///   skip_before_action :verify_authenticity_token, options.reverse_merge(raise: false)
/// end
/// ```
///
/// so they ingest as exactly those filters, and every downstream pass
/// (concern splice, skip narrowing, `if:`/`unless:` guards, the IDE's
/// filter chain) treats them like any other. The method itself is the
/// ruby family's runtime (`runtime/spinel/request_forgery_protection.rb`
/// reopens `ActionController::Base`); the strict targets define none.
pub const VERIFY_AUTHENTICITY_TOKEN: &str = "verify_authenticity_token";

/// `protect_from_forgery with: :exception, unless: -> { … }` /
/// `skip_forgery_protection only: […]` → the filter Rails registers.
///
/// `protect_from_forgery` / `skip_forgery_protection` → the filter Rails
/// registers on `verify_authenticity_token`.
///
/// Rails' handler for an unverified request depends on `with:`
/// (`:exception` 422, `:null_session` empty session, `:reset_session`
/// wipe; a bare `protect_from_forgery` is `:null_session`). The filter
/// carries it as `forgery_strategy`, and `build_filter_preamble` picks the
/// handler from the last one the chain declares. A `prepend:` or custom
/// `store:` still returns `Ok(None)` (unrecognized-macro survey). An
/// `only:`/`except:` `is_recognized_scope_value` declines returns `Err`
/// instead — skipping CSRF verification on every action instead of just
/// the ones the source named would be the fail-open direction's worst
/// case, so this refuses rather than guesses.
fn parse_forgery_macro(
    call: &ruby_prism::CallNode<'_>,
    protect: bool,
    file: &str,
    consts: &ScopeConsts,
) -> IngestResult<Option<Vec<crate::dialect::Filter>>> {
    use crate::dialect::{Filter, FilterKind};

    let macro_name = if protect { "protect_from_forgery" } else { "skip_forgery_protection" };
    let mut only: Vec<Symbol> = Vec::new();
    let mut except: Vec<Symbol> = Vec::new();
    let mut only_style = crate::expr::ArrayStyle::default();
    let mut except_style = crate::expr::ArrayStyle::default();
    let mut guards = FilterGuards::default();
    let mut only_present = false;
    let mut known_with = true;
    let mut strategy = Symbol::from("null_session");

    for arg in call.arguments().iter().flat_map(|a| a.arguments().iter()) {
        let Some(kh) = arg.as_keyword_hash_node() else { return Ok(None) };
        for el in kh.elements().iter() {
            let Some(assoc) = el.as_assoc_node() else { return Ok(None) };
            let Some(key) = symbol_value(&assoc.key()) else { return Ok(None) };
            let value = assoc.value();
            match key.as_str() {
                "with" if protect => {
                    let with = symbol_value(&value);
                    known_with = matches!(with.as_deref(), Some("exception" | "null_session" | "reset_session"));
                    if let Some(with) = with {
                        strategy = Symbol::from(with.as_str());
                    }
                }
                "only" => {
                    only_present = true;
                    let Some(list) = resolve_prism_scope_value(&value, consts) else {
                        return Err(scope_gap(file, macro_name, "only"));
                    };
                    only = list;
                    only_style = symbol_list_style(&value);
                }
                "except" => {
                    let Some(list) = resolve_prism_scope_value(&value, consts) else {
                        return Err(scope_gap(file, macro_name, "except"));
                    };
                    except = list;
                    except_style = symbol_list_style(&value);
                }
                "if" | "unless" => {
                    let read = match ingest_expr(&value, file) {
                        Ok(value) => guards.read(&key, &value, !protect),
                        Err(_) => Err(GuardRefusal::Unread),
                    };
                    read.map_err(|refusal| guard_gap(file, macro_name, &key, refusal))?;
                }
                // `skip_forgery_protection`'s own default; nothing to model.
                "raise" if !protect => {}
                // The verification strategy is lifted app-wide at ingest
                // (`read_forgery_verification_strategy` in ingest/app.rs);
                // the filter itself is the same either way.
                "using" if protect => {
                    if !matches!(
                        symbol_value(&value).as_deref(),
                        Some("header_only" | "header_or_legacy_token")
                    ) {
                        return Ok(None);
                    }
                }
                _ => return Ok(None),
            }
        }
    }
    if protect && !known_with {
        return Ok(None);
    }

    let loc = call.message_loc().unwrap_or_else(|| call.location());
    Ok(Some(vec![Filter {
        kind: if protect { FilterKind::Before } else { FilterKind::Skip },
        target: Symbol::from(VERIFY_AUTHENTICITY_TOKEN),
        target_span: Span {
            file: super::sources::file_id(file),
            start: loc.start_offset() as u32,
            end: loc.end_offset() as u32,
        },
        from_concern: None,
        only,
        except,
        only_style,
        except_style,
        if_cond: guards.if_cond,
        unless_cond: guards.unless_cond,
        if_cond_expr: guards.if_cond_expr,
        unless_cond_expr: guards.unless_cond_expr,
        unread_guard: false,
        unread_options: false,
        only_present,
        block: None,
        prepend: false,
        forgery_strategy: protect.then_some(strategy),
    }]))
}

/// `with_options`, receiverless, no receiver qualification — the shape
/// `ingest_controller_with_options` composes. Checked ahead of time so
/// the caller can get the `CallNode` back out without re-matching.
fn is_with_options_call(stmt: &Node<'_>) -> bool {
    stmt.as_call_node()
        .is_some_and(|call| call.receiver().is_none() && constant_id_str(&call.name()) == "with_options")
}

/// `with_options unless: :signed_in? do before_action :reject_paging, if:
/// :paging? … end` — ActiveSupport's `Object#with_options`. A block
/// without parameters is `instance_eval`ed on an `OptionMerger`, which
/// deep-merges the options into the trailing hash of every call it
/// receives (the call's own keys win) or appends them as keywords when
/// there is none. Replayed here exactly as `config/routes.rb`'s
/// `with_options` is (`ingest_with_options` in `ingest/routes.rs`): each
/// call is re-read with the merged options written into its source,
/// keeping its byte offsets, and ingested as if it had been spelled that
/// way — a filter macro through `parse_filter_call`, anything else
/// through the general controller body item dispatch.
///
/// Declined as a located gap (never a silent drop): a block parameter
/// (`do |o|`), a non-literal or splatted option hash, a child call with
/// its own block (the block's closure still sees the merger as `self`,
/// so Rails merges the options into the calls nested in it too — a
/// fan-out this replay does not model), a receiver-qualified call or a
/// non-call statement, and a merged `if:`/`unless:` whose value is
/// neither a Symbol nor a lambda/proc. Nested `with_options` compose.
///
/// ALL-OR-NOTHING: unlike `config/routes.rb`'s `with_options` (which
/// drops just the one route it can't compose and keeps the rest), a
/// decline anywhere inside — including a nested `with_options` — fails
/// every statement in THIS call's block, propagated with `?` rather than
/// caught and skipped per statement. A controller filter that silently
/// lost its guard because a SIBLING statement in the same block was
/// unsupported would be the #785 bug again, one level down; the caller
/// (`ingest_controller`) is the one place this bubbles up
/// to and turns into a single gap plus a single whole-statement
/// `Unknown` round-trip — matching `expand_class_body_macros`'s own
/// ALL-OR-NOTHING reasoning for a concern macro's body.
fn ingest_controller_with_options(
    call: &ruby_prism::CallNode<'_>,
    outer: &[MergedOption],
    file: &str,
    consts: &ScopeConsts,
) -> IngestResult<Vec<ControllerBodyItem>> {
    let Some(block) = call.block().and_then(|b| b.as_block_node()) else {
        return Err(super::with_options::gap(file, "only the block form is composed"));
    };
    if block.parameters().is_some() {
        return Err(super::with_options::gap(
            file,
            "a block with a parameter (`|options|`) is not composed",
        ));
    }
    let merged = super::with_options::block_options(call, outer, file)?;
    let Some(body) = block.body() else { return Ok(Vec::new()) };

    let mut items = Vec::new();
    for stmt in flatten_statements(body) {
        let inner = match stmt.as_call_node() {
            Some(inner)
                if inner.receiver().is_none()
                    && constant_id_str(&inner.name()) == "with_options" =>
            {
                ingest_controller_with_options(&inner, &merged, file, consts)?
            }
            Some(inner) if inner.receiver().is_none() && inner.block().is_none() => {
                ingest_with_options_filter_call(&inner, &merged, file, consts)?
            }
            Some(inner) if inner.receiver().is_none() => {
                return Err(super::with_options::gap(
                    file,
                    &format!(
                        "`{}` with a block is not composed (Rails merges the options into its nested calls too)",
                        constant_id_str(&inner.name())
                    ),
                ));
            }
            _ => {
                return Err(super::with_options::gap(
                    file,
                    "only receiverless calls inside the block are composed",
                ));
            }
        };
        items.extend(inner);
    }
    Ok(items)
}

/// One call inside a controller-body `with_options` block, re-read with
/// `options` merged into its trailing hash, then ingested as if it had
/// been spelled that way — a filter macro through `parse_filter_call`
/// first (the common case), falling back to the general controller body
/// item dispatch otherwise (a lambda-target filter, `rescue_from`,
/// `helper_method`, …).
fn ingest_with_options_filter_call(
    call: &ruby_prism::CallNode<'_>,
    options: &[MergedOption],
    file: &str,
    consts: &ScopeConsts,
) -> IngestResult<Vec<ControllerBodyItem>> {
    let args: Vec<Node<'_>> = call
        .arguments()
        .map(|a| a.arguments().iter().collect())
        .unwrap_or_default();
    if let [only] = args.as_slice() {
        if only.as_lambda_node().is_some() {
            return Err(super::with_options::gap(
                file,
                "a call whose only argument is a lambda is not composed",
            ));
        }
    }
    let walk = |stmt: Node<'_>| -> IngestResult<Vec<ControllerBodyItem>> {
        match parse_filter_call_with_consts(&stmt, file, None, consts)? {
            Some(filters) => Ok(filters
                .into_iter()
                .map(|filter| ControllerBodyItem::Filter {
                    filter,
                    leading_comments: Vec::new(),
                    leading_blank_line: false,
                })
                .collect()),
            None => Ok(vec![ingest_controller_body_item(&stmt, file, Vec::new())?]),
        }
    };
    // A merged `if:`/`unless:` that is not a Symbol or a lambda is
    // declined rather than silently dropped.
    let Some(source) = super::with_options::merged_call_source(call, options, 0, true, file)? else {
        return walk(call.as_node());
    };
    let result = super::prism::parse(&source, file);
    let root = result.node();
    let Some(stmt) = root
        .as_program_node()
        .and_then(|p| p.statements().body().iter().next())
    else {
        return Err(super::with_options::gap(file, "merged call did not re-parse"));
    };
    walk(stmt)
}

fn is_lambda_literal(node: &Node<'_>) -> bool {
    node.as_lambda_node().is_some()
        || node.as_call_node().is_some_and(|call| {
            call.receiver().is_none() && call.block().is_some() && matches!(constant_id_str(&call.name()), "lambda" | "proc")
        })
}

/// The filter macros whose target may be a lambda/proc/block literal
/// instead of a Symbol — `before_action -> { ensure_permission(…) },
/// only: […]` (233 controllers write this for a policy check that
/// closes over the action's own locals) and its block-attached twin
/// `before_action { … }`, plus `after_action` and `prepend_before_action`
/// the same way. `around_action` is deliberately absent: a lambda/block
/// around-filter has to `yield` to continue the chain, which neither
/// surface here models, and no controller in this codebase's fixtures
/// writes one — recognizing the shape without the runtime behind it
/// would be exactly the invariant-6 mistake (a diagnostic that claims
/// support the emitted program doesn't have).
pub(crate) fn is_lambda_filter_macro(method: &str) -> bool {
    matches!(method, "before_action" | "after_action" | "prepend_before_action")
}

/// The length-prefixed encoding of a controller's qualified name that
/// `around_block_filter` folds into every synthesized method name it
/// places on that controller. Each `::` segment is kept as written
/// (case included) and prefixed with its own length, so the encoding is
/// one-to-one: neither `Admin::WidgetsController`
/// (`5Admin_17WidgetsController`) vs a flat `AdminWidgetsController`
/// (`22AdminWidgetsController`), nor two names that only underscore
/// alike (`HTMLParser`, `HtmlParser`), can share it.
///
/// One function so the two places that need it — this file's own
/// hand-written block-form `around_action` pass
/// (`ingest_controller`) and `app::
/// expand_class_body_macros`'s macro-expanded one — agree on the same
/// encoding instead of drifting apart.
pub(super) fn around_block_owner_ident(name: &ClassId) -> String {
    name.0.as_str().split("::").map(|seg| format!("{}{seg}", seg.len())).collect::<Vec<_>>().join("_")
}

/// The sequence number `around_block_filter` should start COUNTING UP
/// FROM for `owner_ident` on this controller — one past the highest
/// `__rh_around_<owner_ident>_<n>` suffix any EARLIER pass already
/// placed in `body`. `ingest_controller`'s own hand-written
/// block-form `around_action` pass always runs first and starts its own
/// counter at 0; `app::expand_class_body_macros` runs afterward, over
/// the same controller, for whatever block-form `around_action` a
/// concern macro's body holds — without this, both passes would start
/// at 0 independently and could synthesize the SAME name (`__rh_around_
/// <owner_ident>_1`), one definition silently overriding the other
/// instead of the two filters coexisting as Rails runs them.
pub(super) fn next_around_block_seq(body: &[ControllerBodyItem], owner_ident: &str) -> u32 {
    let prefix = format!("__rh_around_{owner_ident}_");
    body.iter()
        .filter_map(|item| match item {
            ControllerBodyItem::Action { action, .. } => action.name.as_str().strip_prefix(prefix.as_str()),
            _ => None,
        })
        .filter_map(|suffix| suffix.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
}

/// A recognized lambda/proc/block-target filter, already ingested to
/// IR — the shared shape `report_unrecognized_controller_macros`,
/// `build_filter_preamble`, and `build_sourced_filter_chain` all read,
/// so the three agree on what counts as "supported" (the ledger
/// exclusion, the emitted dispatch, and the ivar-seeding respectively).
pub(crate) struct LambdaFilterTarget {
    /// Which macro this was — `"before_action"`, `"after_action"`, or
    /// `"prepend_before_action"` — so a caller that routes by kind
    /// (before vs after vs prepend-to-head-of-chain) doesn't have to
    /// re-match the call itself.
    pub method: Symbol,
    /// The lambda/proc/block's body — what runs, in controller-instance
    /// context (Rails calls it via `instance_exec`), when the filter
    /// fires.
    pub body: Expr,
    pub only: Vec<Symbol>,
    pub except: Vec<Symbol>,
    pub if_cond: Option<Symbol>,
    pub unless_cond: Option<Symbol>,
    pub if_cond_expr: Option<Expr>,
    pub unless_cond_expr: Option<Expr>,
    /// An `if:`/`unless:` this could not read; see `Filter::unread_guard`.
    pub unread_guard: bool,
    pub unread_options: bool,
    pub only_present: bool,
    pub prepend: bool,
}

impl LambdaFilterTarget {
    pub fn is_after(&self) -> bool {
        self.method.as_str() == "after_action"
    }
    pub fn is_prepend(&self) -> bool {
        self.prepend
    }
}

/// Unwrap a lambda/proc literal already ingested to IR — `-> { … }`
/// (`ExprNode::Lambda` directly) or `lambda { … }` / `proc { … }` (a
/// receiverless `Send` to that name carrying the block, itself a
/// `Lambda`).
pub(super) fn ir_lambda_body(e: &Expr) -> Option<Expr> {
    match &*e.node {
        ExprNode::Lambda { body, .. } => Some(body.clone()),
        ExprNode::Send { recv: None, method, args, block: Some(b), .. }
            if args.is_empty() && matches!(method.as_str(), "lambda" | "proc") =>
        {
            match &*b.node {
                ExprNode::Lambda { body, .. } => Some(body.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

pub(super) fn ir_symbol(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    }
}

/// Recognize a `before_action`/`after_action`/`prepend_before_action`
/// class-body call — already ingested as an `Unknown` body item's
/// `Expr` (it has no Symbol target, so `parse_filter_call` returned
/// `None` for it and it round-tripped verbatim) — whose target is a
/// lambda/proc/block instead. Two surface forms, both recognized:
///
///   * block-form:    `before_action(only: […]) { … }` — the lambda is
///     the call's attached block; every positional arg is options.
///   * argument-form: `before_action -> { … }, only: […]` — the lambda
///     is the first positional arg (Rails runs the callback exactly
///     the same either way; the block form is the one campfire's
///     `before_action { Current.request = request }` already used,
///     the argument form is the one Procore controllers write for a
///     guard that needs `only:`/`except:`/`if:`/`unless:` alongside
///     it, which the block form's trailing-hash-only argument list
///     can't carry next to a `do … end`).
///
/// A call with BOTH — an attached block and a lambda-literal first
/// argument — is not a shape Ruby callers write for these macros and
/// is not recognized (the attached block wins; the "argument" is then
/// just an options hash to the block-form scan, which finds nothing to
/// use it for and returns `None` for `only`/`except`/`if`/`unless`
/// harmlessly).
/// Lower `next unless cond` / `next if cond` followed by the rest of a
/// block filter's body into `if cond … end` / `unless cond … end`
/// wrapping that rest — the structured form `process_action` can inline
/// directly, where the source shape cannot: unmodified, a block-form
/// filter's `next` is copied into the dispatcher method's own body,
/// which is not a block or a loop, so `ruby -c` rejects it ("Invalid
/// next"). Called from the one resolver (`lambda_filter_target`) both a
/// hand-written `before_action do … end` and a concern macro's
/// reconstructed block (`ingest::app::block_filter_from_macro_stmt`) go
/// through, so this covers both without a separate lowering to drift
/// out of step.
///
/// `None` only when a `next` remains that this can't account for — a
/// bare `next` not guarded by exactly this modifier-if/unless shape, one
/// carrying a value, or one in the middle of some other expression —
/// rather than one legitimately nested in a block or loop of its OWN
/// (`.each do |x| next if x.odd?; … end`, `while … next if … end`):
/// those survive emission as real Ruby blocks and loops, so a `next`
/// inside one was always fine and is left untouched.
pub(crate) fn restructure_next_in_block(body: &Expr) -> Option<Expr> {
    if !contains_next_outside_loop_or_block(body) {
        return Some(body.clone());
    }
    let stmts: Vec<Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.clone(),
        _ => vec![body.clone()],
    };
    let rebuilt = restructure_next_stmts(&stmts)?;
    Some(match rebuilt.len() {
        1 => rebuilt.into_iter().next().expect("checked non-empty"),
        _ => Expr::new(body.span, ExprNode::Seq { exprs: rebuilt }),
    })
}

/// `restructure_next_in_block`'s statement-list half: find the first
/// `next unless`/`next if` guard, recursively restructure everything
/// after it (which may hold a guard of its own), and wrap that
/// (restructured) remainder in the equivalent `if`/`unless`. Statements
/// ahead of the guard are untouched — they always ran unconditionally,
/// and still do.
fn restructure_next_stmts(stmts: &[Expr]) -> Option<Vec<Expr>> {
    for (i, stmt) in stmts.iter().enumerate() {
        if let Some((cond, is_unless)) = next_guard_cond(stmt) {
            let rest = restructure_next_stmts(&stmts[i + 1..])?;
            let rest_expr = match rest.len() {
                0 => Expr::new(stmt.span, ExprNode::Seq { exprs: vec![] }),
                1 => rest.into_iter().next().expect("checked non-empty"),
                _ => Expr::new(stmt.span, ExprNode::Seq { exprs: rest }),
            };
            let empty = Expr::new(stmt.span, ExprNode::Seq { exprs: vec![] });
            let wrapped = if is_unless {
                // `next unless cond` — the rest runs only when cond holds.
                ExprNode::If { cond: cond.clone(), then_branch: rest_expr, else_branch: empty }
            } else {
                // `next if cond` — the rest runs only when cond does NOT.
                ExprNode::If { cond: cond.clone(), then_branch: empty, else_branch: rest_expr }
            };
            let mut out: Vec<Expr> = stmts[..i].to_vec();
            out.push(Expr::new(stmt.span, wrapped));
            return Some(out);
        }
        // Any OTHER `next` reachable without crossing into a nested
        // block/loop is a shape this restructuring does not understand —
        // refuse rather than let it ride through to invalid Ruby.
        if contains_next_outside_loop_or_block(stmt) {
            return None;
        }
    }
    Some(stmts.to_vec())
}

/// `next unless cond` / `next if cond` as Prism's unless-desugar leaves
/// it (`ingest::expr`'s `UnlessNode` arm swaps branches, same IR as an
/// `if` with the condition negated): a modifier-if whose "no else"
/// branch is the `nil` default and whose other branch is a bare `next`
/// with no value. Returns the condition and which branch held the
/// `next` — `true` for `next unless` (the `next` sat in `else_branch`).
fn next_guard_cond(stmt: &Expr) -> Option<(&Expr, bool)> {
    let ExprNode::If { cond, then_branch, else_branch } = &*stmt.node else { return None };
    let is_nil = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: Literal::Nil });
    let is_bare_next = |e: &Expr| matches!(&*e.node, ExprNode::Next { value: None });
    if is_bare_next(then_branch) && is_nil(else_branch) {
        return Some((cond, false));
    }
    if is_nil(then_branch) && is_bare_next(else_branch) {
        return Some((cond, true));
    }
    None
}

/// Whether `expr` holds a `Next` reachable WITHOUT crossing into a
/// nested block or loop of its own — the region that, left as `next` in
/// a block-form filter's body, would be inlined directly into
/// `process_action`, a plain method with no block or loop to jump
/// within. A `Next` found only inside a `Lambda` (any block/proc
/// literal — `.each do |x| … end`) or a `While` (while/until) belongs to
/// THAT block/loop, which survives emission as a real one, so this does
/// not descend into either.
fn contains_next_outside_loop_or_block(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Next { .. } => true,
        ExprNode::Lambda { .. } | ExprNode::While { .. } => false,
        _ => {
            let mut found = false;
            expr.node.for_each_child(&mut |c| {
                if !found && contains_next_outside_loop_or_block(c) {
                    found = true;
                }
            });
            found
        }
    }
}

/// True when `expr` is a recognized lambda/proc/block-target filter
/// macro call (`before_action`/`after_action`/`prepend_before_action`,
/// with an attached block or a lambda-literal first argument — exactly
/// what `lambda_filter_target` itself requires to extract a body) whose
/// ONE reason for refusal is a `next` inside that body
/// `restructure_next_in_block` can't lower to an `if`/`unless` — never
/// any other reason `lambda_filter_target` might return `None` for (the
/// wrong macro name, no block/lambda argument at all, or some other
/// shape `ir_lambda_body` doesn't recognize). Narrowing to exactly this
/// one cause is what lets the caller report it specifically, rather than
/// claim every unclaimed block shape as a gap — a wider ledger entry is
/// #778's, not this one's.
///
/// `pub(super)` (not private): `ingest::app`'s `expand_class_body_macros`
/// reuses this exact check for the MACRO-expanded path — a concern
/// macro's own block filter (`block_filter_from_macro_stmt`) refuses the
/// same shape the same way, and the two call sites agree on what counts
/// by sharing this one function rather than drifting apart.
pub(super) fn next_restructure_refusal(expr: &Expr) -> bool {
    let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node else {
        return false;
    };
    if !is_lambda_filter_macro(method.as_str()) {
        return false;
    }
    let body = match block {
        Some(b) => ir_lambda_body(b),
        None => args.first().and_then(ir_lambda_body),
    };
    let Some(body) = body else { return false };
    restructure_next_in_block(&body).is_none()
}

pub(crate) fn lambda_filter_target_with_consts(
    expr: &Expr,
    owner: Option<&ClassId>,
    consts: &ScopeConsts,
) -> Option<LambdaFilterTarget> {
    let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node else {
        return None;
    };
    if !is_lambda_filter_macro(method.as_str()) {
        return None;
    }
    let method = method.clone();
    let (body, option_args): (Expr, &[Expr]) = match block {
        Some(b) => (ir_lambda_body(b)?, args.as_slice()),
        None => {
            let first = args.first()?;
            (ir_lambda_body(first)?, &args[1..])
        }
    };
    // `next` inside this body would otherwise be copied verbatim into
    // `process_action` — a plain method, not a block or a loop — which
    // `ruby -c` rejects. Both surface forms funnel through here (a
    // hand-written `before_action do … end` and a concern macro's
    // reconstructed block alike), so lowering it once here covers both.
    let body = restructure_next_in_block(&body)?;
    let mut only: Vec<Symbol> = Vec::new();
    let mut except: Vec<Symbol> = Vec::new();
    let mut guards = FilterGuards::default();
    let mut unread_guard = false;
    let mut unread_options = false;
    let mut only_present = false;
    let mut prepend = method.as_str() == "prepend_before_action";
    for a in option_args {
        // A concern macro's `before_action(**kwargs) { ... }` substitutes
        // the call's options Hash under a `**` splat rather than the
        // bare trailing Hash literal a hand-written filter uses — unwrap
        // it the same way `filter_from_send` does, so a macro's expanded
        // block-form filter (`ingest::app::block_filter_from_macro_stmt`)
        // carries `only:`/`except:`/`if:`/`unless:` exactly as a
        // hand-written one would.
        let a = match &*a.node {
            ExprNode::KeywordSplat { value } => value,
            _ => a,
        };
        let ExprNode::Hash { entries, .. } = &*a.node else {
            unread_guard = true;
            unread_options = true;
            continue;
        };
        for (k, v) in entries {
            if matches!(&*k.node, ExprNode::Lit { value: Literal::Str { .. } }) {
                continue;
            }
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
                unread_guard = true;
                unread_options = true;
                continue;
            };
            match key.as_str() {
                "only" => match resolve_expr_symbol_list(v, owner, consts) {
                    Some(list) => {
                        only_present = true;
                        only = list;
                    }
                    None => {
                        unread_guard = true;
                        unread_options = true;
                    }
                },
                "except" => match resolve_expr_symbol_list(v, owner, consts) {
                    Some(list) => except = list,
                    None => {
                        unread_guard = true;
                        unread_options = true;
                    }
                },
                "if" | "unless" => unread_guard |= guards.read(key.as_str(), v, false).is_err(),
                "prepend" => match &*v.node {
                    ExprNode::Lit { value: Literal::Bool { value: true } } => prepend = true,
                    ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil } => {}
                    _ => {
                        unread_guard = true;
                        unread_options = true;
                    }
                },
                _ => {}
            }
        }
    }
    Some(LambdaFilterTarget {
        method,
        body,
        only,
        except,
        if_cond: guards.if_cond,
        unless_cond: guards.unless_cond,
        if_cond_expr: guards.if_cond_expr,
        unless_cond_expr: guards.unless_cond_expr,
        unread_guard,
        unread_options,
        only_present,
        prepend,
    })
}

/// Lower a block-form `around_action` — the one macro `is_lambda_filter_macro`
/// deliberately excludes (see its doc comment): a before/after block's body
/// is inlined as a plain conditional statement, but an around filter has to
/// run the REST OF THE CHAIN from inside its own body, which that path has
/// no way to express.
///
/// Rails 8.1 calls an arity-2 around block as `instance_exec(controller,
/// continuation)`: the first param rebinds `self` to the controller (same
/// as a one-param before/after block already does); the second is a
/// callable whose bare `.call` resumes the chain — exactly what a NAMED
/// around filter's own method body does with a bare `yield`
/// (`build_filter_preamble`'s doc comment: "`around_action :m` — `m` runs
/// the action by yielding"). So the block becomes exactly that kind of
/// method: synthesize a private `__rh_around_<controller>_<n>` whose
/// body is the block's, with the first param's reads rewritten to `self`
/// (`app::rewrite_var_to_self_ref`, the same helper the macro-expanded
/// block filters use) and every bare `<continuation>.call` — no args, no
/// attached block, nothing else done with the name — rewritten to `yield`.
/// `ensure`/`rescue` in the block body carry over for free: they are
/// already `BeginRescue` nodes in the ingested IR, same as any other
/// method body. Registered as an ordinary NAMED `Around` filter
/// (`target_span` synthetic, same as any filter a lowering synthesizes —
/// see `Filter::target_span`'s doc comment), it rides the exact dispatch
/// a hand-written `around_action :method` already does
/// (`build_filter_preamble` / `synthesize_process_action`), in declaration
/// order among whatever other filters surround it.
///
/// `owner_ident` (the controller's `underscore`d name, `::` folded to
/// `_`) is folded into the synthesized name alongside `seq`, which only
/// counts per-controller: without it, a parent controller's
/// `__rh_around_1` and an unrelated child controller's own
/// `__rh_around_1` would be the SAME method name, and since the child
/// inherits the parent's method table, one definition would silently
/// override the other instead of the two filters coexisting as Rails
/// runs them.
///
/// Returns `None` when `expr` is not a block-form `around_action` call at
/// all — the caller falls through to its own handling (most commonly: a
/// Symbol-target form `parse_filter_call` already typed, which never
/// reaches here).
///
/// Returns `Some(Err(reason))` when it IS one, but refused: the
/// continuation was used for something other than a bare `.call`, the
/// block takes 3 or more params, or an option can't be represented. The
/// caller keeps the statement whole (`Unknown`, round-tripped verbatim)
/// and records `reason` as a survey gap — never silently dropped, which
/// is the bug this lowering exists to fix (rubys/roundhouse#778).
///
/// `raw_text` is the ORIGINAL SOURCE of `expr` (see `sugar_dot_paren_
/// used`'s doc comment for why it has to be source text, not IR) —
/// `Some` for a hand-written block in a controller body, where that
/// text is just the statement's own span. `app::expand_class_body_
/// macros` calls this a second time for a concern macro's own
/// block-form `around_action`, after `substitute_params` has already
/// rebuilt the body from IR with no source text of its own to point
/// to; it passes `None`, which skips exactly that one check (every
/// other refusal in this function reads `expr` itself, substituted or
/// not, so none of them are affected) — the narrow, DOCUMENTED gap
/// between the two paths: a macro-expanded around whose continuation is
/// called as `block.()` is accepted here, where the same spelling
/// True when `expr` is a block-form `around_action do ... end` macro call
/// that stayed as `ControllerBodyItem::Unknown`.
pub(crate) fn is_around_block_filter(expr: &Expr) -> bool {
    matches!(
        &*expr.node,
        ExprNode::Send { recv: None, method, block: Some(_), .. }
            if method.as_str() == "around_action"
    )
}

/// written directly in a controller would be refused.
pub(super) fn around_block_filter(
    expr: &Expr,
    raw_text: Option<&str>,
    owner_ident: &str,
    seq: &mut u32,
) -> Option<Result<(crate::dialect::Filter, Action), String>> {
    around_block_filter_with_consts(expr, raw_text, owner_ident, seq, None, &ScopeConsts::default())
}

pub(crate) fn around_block_filter_with_consts(
    expr: &Expr,
    raw_text: Option<&str>,
    owner_ident: &str,
    seq: &mut u32,
    owner: Option<&ClassId>,
    consts: &ScopeConsts,
) -> Option<Result<(crate::dialect::Filter, Action), String>> {
    use crate::dialect::{Filter, FilterKind};

    // Every refusal below goes through `refuse`: a located survey gap,
    // with the call kept WHOLE (`Unknown`, round-tripped verbatim) —
    // never a silent drop, which is the other half of #778's bug (the
    // SAME shape that previously vanished with no trace at all).
    let refuse = |reason: String| -> Option<Result<(Filter, Action), String>> { Some(Err(reason)) };

    let ExprNode::Send { recv: None, method, args, block: Some(blk), .. } = &*expr.node else {
        return None;
    };
    if method.as_str() != "around_action" {
        return None;
    }
    let ExprNode::Lambda { params, rest_param, block_param, extra_params, body, .. } = &*blk.node
    else {
        return None;
    };
    if rest_param.is_some() || block_param.is_some() || !extra_params.is_empty() {
        return refuse(
            "around_action block declares a splat, keyword, or block parameter, which this cannot represent as a named filter method".to_string(),
        );
    }
    if params.len() > 2 {
        return refuse(format!(
            "around_action block declares {} parameters (only 0, 1, or 2 — controller and continuation — are supported)",
            params.len()
        ));
    }

    // `only:`/`except:`/`if:`/`unless:`, read exactly as faithfully as
    // `lambda_filter_target` and `app::block_filter_from_macro_stmt` do
    // for the before/after block forms (see the latter's doc comment for
    // why this is ALL-OR-NOTHING): any other key, or a shape neither of
    // those two can already read back, refuses the WHOLE call rather than
    // silently running it with the wrong scope or guard.
    let mut only: Vec<Symbol> = Vec::new();
    let mut except: Vec<Symbol> = Vec::new();
    let mut only_present = false;
    let mut guards = FilterGuards::default();
    for a in args {
        let unwrapped = match &*a.node {
            ExprNode::KeywordSplat { value } => value,
            _ => a,
        };
        let ExprNode::Hash { entries, .. } = &*unwrapped.node else {
            return refuse(
                "around_action block takes a non-keyword argument, which this cannot represent".to_string(),
            );
        };
        for (k, v) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
                return refuse(
                    "around_action's options hash has a non-Symbol key, which this cannot represent".to_string(),
                );
            };
            match key.as_str() {
                "only" if resolve_expr_symbol_list(v, owner, consts).is_some() => {
                    only = resolve_expr_symbol_list(v, owner, consts).expect("checked");
                    only_present = true;
                }
                "except" if resolve_expr_symbol_list(v, owner, consts).is_some() => {
                    except = resolve_expr_symbol_list(v, owner, consts).expect("checked");
                }
                "if" | "unless" if guards.read(key.as_str(), v, false).is_ok() => {}
                _ => {
                    return refuse(format!(
                        "around_action's `{}:` option is not a Symbol/Array-of-Symbols (only/except) or a Symbol/lambda/Array of them (if/unless), which this cannot represent",
                        key.as_str()
                    ));
                }
            }
        }
    }

    let mut body = body.clone();
    let (self_param, cont_param) = match params.as_slice() {
        [] => (None, None),
        [one] => (Some(one.clone()), None),
        [a, b] => (Some(a.clone()), Some(b.clone())),
        _ => unreachable!("checked above: params.len() <= 2"),
    };

    if let Some(self_param) = &self_param {
        if super::app::body_shadows_param(&body, self_param) {
            return refuse(
                "around_action block's first parameter is shadowed by a nested block/lambda or reassigned, which this cannot safely rewrite to `self`".to_string(),
            );
        }
    }

    match &cont_param {
        Some(cont) => {
            if raw_text.is_some_and(|text| sugar_dot_paren_used(text, cont.as_str())) {
                return refuse(format!(
                    "around_action's continuation parameter `{cont}` is invoked as `.()` rather than `.call`, which this does not rewrite"
                ));
            }
            let mut ok = true;
            rewrite_continuation_calls(&mut body, cont, &mut ok);
            if !ok {
                return refuse(format!(
                    "around_action's continuation parameter `{cont}` is used as something other than a bare `.call` (stored, forwarded, or called with arguments/a block), which this does not rewrite"
                ));
            }
        }
        None => {
            // Arity 0 or 1: Rails gives the block no continuation object
            // at all for that shape, so the only way it can resume the
            // chain is a literal `yield` already present — which valid
            // Ruby source can never write inside a block literal
            // (`yield` outside a `def` is a parse error), so this path
            // only ever accepts a body that already has one; otherwise
            // there is no way to tell whether the synthesized method
            // would ever run the wrapped action, and refusing is safer
            // than silently making it always halt the chain.
            if !contains_yield(&body) {
                return refuse(
                    "around_action block takes no continuation parameter and never yields, so this cannot tell whether it runs the wrapped action".to_string(),
                );
            }
        }
    }

    if let Some(self_param) = &self_param {
        super::app::rewrite_var_to_self_ref(&mut body, self_param);
    }

    *seq += 1;
    let name = Symbol::from(format!("__rh_around_{owner_ident}_{seq}"));
    let filter = Filter {
        kind: FilterKind::Around,
        target: name.clone(),
        target_span: Span::synthetic(),
        from_concern: None,
        only,
        except,
        only_style: crate::expr::ArrayStyle::default(),
        except_style: crate::expr::ArrayStyle::default(),
        if_cond: guards.if_cond,
        unless_cond: guards.unless_cond,
        if_cond_expr: guards.if_cond_expr,
        unless_cond_expr: guards.unless_cond_expr,
        unread_guard: false,
        unread_options: false,
        only_present,
        block: None,
        prepend: false,
        forgery_strategy: None,
    };
    let action = Action {
        name_span: Span::synthetic(),
        name,
        params: Row::closed(),
        opt_params: Vec::new(),
        kw_params: Vec::new(),
        kwrest_param: None,
        block_param: None,
        rest_param: None,
        anonymous_formal: None,
        body,
        renders: RenderTarget::Inferred,
        effects: EffectSet::pure(),
    };
    Some(Ok((filter, action)))
}

/// `true` when `name` appears in `text` immediately followed (modulo
/// whitespace) by a bare `.(` with nothing between the dot and the paren
/// — Ruby's `Proc#call` shorthand, `block.()`. Prism normalizes THAT
/// call's method name to `call` the same as an explicit `block.call`
/// (both are `CallNode { name: "call" }`; the only difference prism
/// retains is `message_loc`, which is `None` for the sugar form and
/// `Some` for the written-out one), so by the time a call reaches this
/// IR as a `Send { method: "call", .. }` there is nothing left to tell
/// the two apart. This scans the ORIGINAL SOURCE TEXT instead,
/// specifically to keep refusing this one surface spelling, without
/// teaching the IR a new field only this one caller would ever read.
fn sugar_dot_paren_used(text: &str, name: &str) -> bool {
    fn is_ident_byte(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_'
    }
    let bytes = text.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = text.get(start..).and_then(|t| t.find(name)) {
        let s = start + rel;
        let e = s + name.len();
        let before_ok = s == 0 || !is_ident_byte(bytes[s - 1]);
        let after_ok = e >= bytes.len() || !is_ident_byte(bytes[e]);
        if before_ok && after_ok {
            let mut j = e;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'.' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    return true;
                }
            }
        }
        start = e;
    }
    false
}

/// `true` if `expr` contains an `ExprNode::Yield` anywhere. See
/// `around_block_filter`'s 0/1-param arm.
fn contains_yield(expr: &Expr) -> bool {
    if matches!(&*expr.node, ExprNode::Yield { .. }) {
        return true;
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if !found && contains_yield(c) {
            found = true;
        }
    });
    found
}

/// Rewrite every bare `<name>.call` (no args, no attached block) to
/// `yield` — the move that turns a block-form around filter's
/// continuation into the thing a NAMED around filter's method body
/// already does with its own `yield` (see `around_block_filter`'s doc
/// comment). Sets `*ok = false`, leaving the tree untouched from that
/// point down, on any OTHER use of `name`: passed as a plain value,
/// reassigned, or called with arguments/a block — none of which this can
/// safely turn into `yield`. A nested block/lambda that redeclares `name`
/// as its own parameter shadows it; reads inside that nested scope are
/// left alone (same rule `app::body_shadows_param`/`rewrite_var_to_self_ref`
/// use for the self-parameter).
fn rewrite_continuation_calls(expr: &mut Expr, name: &Symbol, ok: &mut bool) {
    use crate::expr::LValue;
    match &mut *expr.node {
        ExprNode::Lambda { params, rest_param, block_param, .. }
            if params.iter().any(|p| p == name)
                || rest_param.as_ref() == Some(name)
                || block_param.as_ref() == Some(name) =>
        {
            return;
        }
        ExprNode::Assign { target: LValue::Var { name: n, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name: n, .. }, .. }
            if n == name =>
        {
            *ok = false;
            return;
        }
        ExprNode::MultiAssign { targets, .. }
            if targets.iter().any(|t| matches!(t, LValue::Var { name: n, .. } if n == name)) =>
        {
            *ok = false;
            return;
        }
        ExprNode::Send { recv, method, args, block, .. } => {
            let bare_call = recv
                .as_ref()
                .is_some_and(|r| matches!(&*r.node, ExprNode::Var { name: n, .. } if n == name))
                && method.as_str() == "call"
                && args.is_empty()
                && block.is_none();
            if bare_call {
                *expr = Expr::new(expr.span, ExprNode::Yield { args: vec![] });
                return;
            }
            if let Some(r) = recv.as_mut() {
                rewrite_continuation_calls(r, name, ok);
            }
            for a in args.iter_mut() {
                rewrite_continuation_calls(a, name, ok);
            }
            if let Some(b) = block.as_mut() {
                rewrite_continuation_calls(b, name, ok);
            }
            return;
        }
        ExprNode::Var { name: n, .. } if n == name => {
            *ok = false;
            return;
        }
        _ => {}
    }
    expr.node.for_each_child_mut(&mut |c| rewrite_continuation_calls(c, name, ok));
}

/// Resolve the template an action explicitly renders, so the analyzer can
/// bind its ivars to the view it actually produces rather than the
/// convention `controller/<action_name>`. Returns `Some(name)` only when
/// the body renders exactly one distinct template *outside* any
/// `respond_to` block.
///
/// The `respond_to do |format| … end` exclusion is the safety property:
/// format dispatch routinely renders several templates by MIME type
/// (`format.json { render :show }` next to `format.html { render :new }`),
/// so no single one is "the action's view" — those actions keep their
/// convention name. A plain top-level `render :show` (the "reuse another
/// action's template" idiom — e.g. RepliesController's
/// all/comments/stories/unread all `render :show`) is unambiguous, and is
/// exactly the shape whose view otherwise received no controller ivars.
pub(super) fn infer_render_template(body: &Expr) -> Option<Symbol> {
    let mut names: Vec<Symbol> = Vec::new();
    collect_template_renders(body, &mut names);
    let first = names.first()?.clone();
    // Conflicting templates (`if … render :a else render :b`) are
    // ambiguous — fall back to the convention name.
    names.iter().all(|n| *n == first).then_some(first)
}

/// Walk an action body collecting every explicit template-render name,
/// skipping `respond_to` blocks (their renders are format-specific).
fn collect_template_renders(expr: &Expr, out: &mut Vec<Symbol>) {
    if let ExprNode::Send { recv, method, args, .. } = &*expr.node {
        if recv.is_none() {
            match method.as_str() {
                "respond_to" => return,
                "render" => {
                    if let Some(name) = render_template_name(args) {
                        out.push(name);
                    }
                }
                _ => {}
            }
        }
    }
    expr.node.for_each_child(&mut |c| collect_template_renders(c, out));
}

/// Extract a template name from `render` arguments for the forms that name
/// a template view: `render :show`, `render "users/show"`,
/// `render template: "x"`, `render action: :y`. Returns `None` for the
/// non-template forms (`render json:/plain:/partial:/inline:/…`,
/// `render @record`, bare `render`) so they keep convention semantics.
pub fn render_template_name(args: &[Expr]) -> Option<Symbol> {
    let first = args.first()?;
    match &*first.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        // `render template: "x"` / `render action: :y` — a leading options
        // hash. Only `template:`/`action:` name a view; every other key
        // (`json:`, `plain:`, `partial:`, `status:`, …) does not.
        ExprNode::Hash { entries, .. } => entries.iter().find_map(|(k, v)| {
            let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
                return None;
            };
            if !matches!(key.as_str(), "template" | "action") {
                return None;
            }
            match &*v.node {
                ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                ExprNode::Lit { value: Literal::Str { value } } => {
                    Some(Symbol::from(value.as_str()))
                }
                _ => None,
            }
        }),
        _ => None,
    }
}

/// Whether `class`'s superclass names a controller: anything under
/// `ActionController::` (`Base`, `API`, `Metal`), or a constant whose
/// last segment ends in `Controller` (`ApplicationController`,
/// `Admin::SectionController`).
fn descends_from_controller(class: &ruby_prism::ClassNode<'_>) -> bool {
    let Some(parent) = class
        .superclass()
        .and_then(|n| constant_path_of(&n).or_else(|| super::engine_config::folded_superclass(&n)))
    else {
        return false;
    };
    parent.first().is_some_and(|s| s == "ActionController")
        || parent.last().is_some_and(|s| s.ends_with("Controller"))
}

/// `defaults = { k: v, … }` followed at once by a statement whose
/// `<permit-chain>.reverse_merge(defaults)` is the local's only read:
/// ingest has already spelled that call `defaults.merge(<chain>)`, which
/// the params lowering cannot fold, so it raised TypeError at request
/// time. Put the Hash in the local's place and drop the assignment: the
/// merge then has the shape a written-out `reverse_merge(k: v, …)` has,
/// and is lowered the same way, the struct keeping each key the request
/// provided and taking the default for the rest (#2182).
///
/// The Hash is evaluated where the merge reads it, so the merge must run
/// whenever the statement does: the statement itself, an assignment's or
/// `return`'s value, or a call's receiver or argument there, never a
/// branch or a block. The statement must not assign the local, and no
/// other read may see it, `defined?` included.
fn fold_reverse_merge_defaults_local(mut body: Expr) -> Expr {
    use crate::expr::LValue;
    let ExprNode::Seq { exprs } = &mut *body.node else { return body };
    let mut i = 0;
    while i + 1 < exprs.len() {
        let name = match &*exprs[i].node {
            ExprNode::Assign { target: LValue::Var { name, .. }, value }
                if matches!(&*value.node, ExprNode::Hash { entries, .. }
                    if entries.iter().all(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } }))) =>
            {
                name.clone()
            }
            _ => {
                i += 1;
                continue;
            }
        };
        let reads: usize = exprs.iter().map(|e| local_reads(e, &name)).sum();
        if reads == 1 && !assigns_local(&exprs[i + 1], &name) && has_reverse_merge_of(&exprs[i + 1], &name) {
            let assign = exprs.remove(i);
            let span = assign.span;
            let ExprNode::Assign { value, .. } = *assign.node else { unreachable!() };
            let mut hash = value;
            // Each value that could run code or read a variable is
            // evaluated where the source evaluates it, once, into a
            // fresh local the folded Hash reads: the merge may sit after
            // other arguments that change what it would compute, and the
            // lowering assigns a default only for a key the request left
            // out.
            let mut hoisted = Vec::new();
            let mut taken: Vec<Expr> = vec![hash.clone()];
            if let ExprNode::Hash { entries, kwargs } = &mut *hash.node {
                *kwargs = false;
                for (key, value) in entries.iter_mut() {
                    if is_inert_literal(value) {
                        continue;
                    }
                    let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else { unreachable!() };
                    let temp = fresh_local(exprs.iter().chain(&taken), &format!("__{}_{}", name.as_str(), key.as_str()));
                    let read = Expr::new(value.span, ExprNode::Var { id: crate::ident::VarId(0), name: temp.clone() });
                    let computed = std::mem::replace(value, read.clone());
                    taken.push(read);
                    hoisted.push(Expr::new(
                        span,
                        ExprNode::Assign { target: LValue::Var { id: crate::ident::VarId(0), name: temp }, value: computed },
                    ));
                }
            }
            let n = hoisted.len();
            for (k, h) in hoisted.into_iter().enumerate() {
                exprs.insert(i + k, h);
            }
            i += n;
            replace_reverse_merge_receiver(&mut exprs[i], &name, &mut Some(hash));
            continue;
        }
        i += 1;
    }
    body
}

/// `base`, or `base_2`, `base_3`, …: the first that nothing in `body`
/// (the method's statements, the defaults Hash, the names already
/// chosen) reads or assigns as a local or calls without a receiver, so
/// the hoisted value is neither overwritten by user code nor overwrites
/// a user local, and a bare helper call is not read as it.
fn fresh_local<'a>(body: impl Iterator<Item = &'a Expr> + Clone, base: &str) -> Symbol {
    fn mentions(e: &Expr, n: &str) -> bool {
        use crate::expr::LValue;
        let own = match &*e.node {
            ExprNode::Var { name, .. } => name.as_str() == n,
            ExprNode::Assign { target: LValue::Var { name, .. }, .. }
            | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => name.as_str() == n,
            ExprNode::MultiAssign { targets, .. } => {
                targets.iter().any(|t| matches!(t, LValue::Var { name, .. } if name.as_str() == n))
            }
            ExprNode::Defined { operand } => mentions(operand, n),
            // A receiverless call of that name: once a local of the name
            // is assigned before it, a bare one reads the local instead.
            ExprNode::Send { recv: None, method, .. } => method.as_str() == n,
            _ => false,
        };
        let mut nested = false;
        e.node.for_each_child(&mut |c| nested = nested || mentions(c, n));
        own || nested
    }
    let mut candidate = base.to_string();
    let mut k = 2;
    while body.clone().any(|e| mentions(e, &candidate)) {
        candidate = format!("{base}_{k}");
        k += 1;
    }
    Symbol::from(candidate)
}

/// A value with nothing to evaluate: a literal, or an Array or Hash of
/// them. Moving it changes nothing.
fn is_inert_literal(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(is_inert_literal),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| is_inert_literal(k) && is_inert_literal(v)),
        _ => false,
    }
}

/// How often `e` reads the local `name`: a `Var` of it, a compound write
/// (`name ||= …`), which reads it first, or one under `defined?`, which
/// `for_each_child` does not visit.
fn local_reads(e: &Expr, name: &Symbol) -> usize {
    let own = match &*e.node {
        ExprNode::Var { name: n, .. } if n == name => 1,
        ExprNode::OpAssign { target: crate::expr::LValue::Var { name: n, .. }, .. } if n == name => 1,
        ExprNode::Defined { operand } => local_reads(operand, name),
        _ => 0,
    };
    let mut nested = 0;
    e.node.for_each_child(&mut |c| nested += local_reads(c, name));
    own + nested
}

/// Whether `e` assigns the local `name` anywhere.
fn assigns_local(e: &Expr, name: &Symbol) -> bool {
    use crate::expr::LValue;
    let own = match &*e.node {
        ExprNode::Assign { target: LValue::Var { name: n, .. }, .. }
        | ExprNode::OpAssign { target: LValue::Var { name: n, .. }, .. } => n == name,
        ExprNode::MultiAssign { targets, .. } => {
            targets.iter().any(|t| matches!(t, LValue::Var { name: n, .. } if n == name))
        }
        _ => false,
    };
    let mut nested = false;
    e.node.for_each_child(&mut |c| nested = nested || assigns_local(c, name));
    own || nested
}

/// Whether `e` is a `params` permit or expect chain
/// (`params.require(:w).permit(…)`, `params.expect(w: […])`).
fn is_params_permit_chain(e: &Expr) -> bool {
    let mut permits = false;
    let mut cur = e;
    loop {
        let ExprNode::Send { recv, method, .. } = &*cur.node else { return false };
        permits |= matches!(method.as_str(), "permit" | "expect");
        match recv {
            Some(r) => cur = r,
            None => return permits && method.as_str() == "params",
        }
    }
}

/// Whether `e` is the `defaults.merge(<permit-chain>)` that ingest made
/// of `<permit-chain>.reverse_merge(defaults)`, with the local `name` as
/// its receiver.
fn is_reverse_merge_of(e: &Expr, name: &Symbol) -> bool {
    e.decisions & crate::expr::REVERSE_MERGE != 0
        && matches!(&*e.node, ExprNode::Send { recv: Some(recv), method, args, .. }
            if method.as_str() == "merge"
                && matches!(&*recv.node, ExprNode::Var { name: n, .. } if n == name)
                && matches!(args.as_slice(), [chain] if is_params_permit_chain(chain)))
}

/// The positions of `e` that run whenever `e` does: `e` itself, an
/// assignment's or `return`'s value, and a call's receiver and
/// arguments, but not its block, a branch or a loop.
fn for_each_unconditional_mut(e: &mut Expr, f: &mut dyn FnMut(&mut Expr) -> bool) -> bool {
    if f(e) {
        return true;
    }
    match &mut *e.node {
        ExprNode::Assign { value, .. } => for_each_unconditional_mut(value, f),
        ExprNode::Return { value } => for_each_unconditional_mut(value, f),
        ExprNode::Send { recv, args, .. } => {
            if let Some(r) = recv
                && for_each_unconditional_mut(r, f)
            {
                return true;
            }
            args.iter_mut().any(|a| for_each_unconditional_mut(a, f))
        }
        _ => false,
    }
}

/// Whether `e` holds such a merge in a position that always runs.
fn has_reverse_merge_of(e: &Expr, name: &Symbol) -> bool {
    let mut copy = e.clone();
    for_each_unconditional_mut(&mut copy, &mut |c| is_reverse_merge_of(c, name))
}

/// Put `hash` in that merge's receiver slot.
fn replace_reverse_merge_receiver(e: &mut Expr, name: &Symbol, hash: &mut Option<Expr>) {
    for_each_unconditional_mut(e, &mut |c| {
        if !is_reverse_merge_of(c, name) {
            return false;
        }
        if let ExprNode::Send { recv: Some(recv), .. } = &mut *c.node
            && let Some(h) = hash.take()
        {
            *recv = h;
        }
        true
    });
}
