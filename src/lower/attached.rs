//! `has_one_attached :logo` — the reader, the writer, and the after-save
//! that attaches what the writer staged.
//!
//! # What this is and is not
//!
//! Active Storage is three things: attachment ROWS (which record, which
//! blob, under which name), BLOBS (bytes in a service), and VARIANTS
//! (derivatives produced by an image processor). The rows and the blob
//! are modeled by `runtime/ruby/active_storage.rb`; the bytes go
//! through `ActiveStorage::Service`, a per-target seam the ruby family
//! fills with a disk service; variants are IDENTITY (no processor on any
//! target) — see that file's header for the whole split.
//!
//! * `has_one_attached :name` / `has_many_attached :name` are MACROS.
//!   Each expands to a reader whose scope is the three columns Rails
//!   scopes on (`record_id`, `record_type`, `name`), written out rather
//!   than declared for the same reason `has_rich_text`'s is: a bare
//!   `has_one` would find the FIRST attachment on the record regardless
//!   of name, which is right for a model with one attachment and
//!   silently wrong for a model with two. The many form returns an
//!   `ActiveStorage::AttachedMany` proxy whose `attach_blob` APPENDS
//!   (no purge of prior) and whose `attachments` answers an Array of
//!   `ActiveStorage::Attachment` rows.
//! * The `name=` writer stages an ATTACHABLE (an uploaded file, a blob,
//!   a signed id — the runtime's `Blob.from_attachable` narrows it) and
//!   `_save_<name>_attachment`, folded into `after_save`, attaches it
//!   once the record has an id. That is Rails' own order: the blob row
//!   on assignment, the attachment row on save.
//! * `attach(io:, filename:, content_type:)` and `Blob.create_and_upload!
//!   (io:, …)` are grounded to bytes at the call site
//!   (`apply_attach_lowering`) so the runtime never names an IO.
//!
//! # Why the existence half was worth having first
//!
//! `ApplicationHelper.account_logo_body_class` is `"account-has-logo"
//! if Current.account&.logo&.attached?` — it is on the layout, so it
//! runs on EVERY rendered page, and with `logo` undefined every one of
//! those requests raised. Answering just `attached?` was +7 tests and a
//! 7th green file; the writer, the bytes and the identity variant came
//! after, and they are what makes an upload a served image.
//!
//! # The reader never returns nil
//!
//! Rails' `record.logo` hands back an `Attached::One` proxy whether or
//! not anything is attached, so `logo.attached?` is false rather than a
//! NoMethodError on nil. This keeps that contract: the reader always
//! constructs an `ActiveStorage::Attached` (the value type, in
//! `runtime/ruby/active_storage.rb` beside `ActionText::Content` for
//! the same reason — it has no table).

use crate::dialect::{AccessorKind, MethodDef, MethodReceiver, Model, ModelBodyItem};
use crate::effect::EffectSet;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;
use crate::ty::Ty;

fn attached_class() -> ClassId {
    ClassId(Symbol::from("ActiveStorage::Attached"))
}

fn attached_many_class() -> ClassId {
    ClassId(Symbol::from("ActiveStorage::AttachedMany"))
}

/// `return cached if cached.record_id == @id` — the reader's memo is
/// for the record's current id only. Rails' proxy holds the record, so
/// it follows the id that the insert gives a new record. This proxy
/// holds a copy of the id, and a read before the insert (a validation
/// that asks `attached?`) copies the id of a record not yet saved. A
/// write through that proxy would belong to the wrong record.
fn reuse_when_same_record(cached: Expr) -> Expr {
    let syn = |node: ExprNode| Expr::new(Span::synthetic(), node);
    let record_id = syn(ExprNode::Send {
        recv: Some(cached.clone()),
        method: Symbol::from("record_id"),
        args: vec![],
        block: None,
        parenthesized: false,
    });
    syn(ExprNode::If {
        cond: syn(ExprNode::Send {
            recv: Some(record_id),
            method: Symbol::from("=="),
            args: vec![syn(ExprNode::Ivar { name: Symbol::from("id") })],
            block: None,
            parenthesized: false,
        }),
        then_branch: syn(ExprNode::Return { value: cached }),
        else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
    })
}

/// `has_one_attached :logo` declarations this pass expands, with the
/// span of the declaration. The BLOCK form (`do |attachable|
/// attachable.variant … end`) declares variants, which are not
/// modeled — the attachment half still expands, and the unclaimed
/// diagnostic keeps naming the declaration so the variant gap stays
/// visible.
/// `x.attach(io: F, filename: N, content_type: C)` →
/// `x.attach_blob(ActiveStorage::Blob.create_and_upload!(F.read, N, C))`.
///
/// Ground the io at the CALL SITE, the same way `signed_id(expires_in:)`
/// and the controller's `expires_in` are grounded. The runtime's
/// `Attached#attach` wants a length it can measure and a name it can
/// store; what Rails hands it is a File, and the shared runtime's RBS
/// has no `File` or `IO` type to name — declaring the parameter
/// `untyped` instead put five new `Ty::Untyped` sites in the runtime and
/// tripped the ceiling gate. Reading the bytes here keeps every
/// parameter a String.
///
/// A literal hash needs `io:` and `filename:`; `content_type:` is
/// optional and grounded through `ActiveStorage.content_type_for_filename`
/// when absent. A Hash that is a *value* (a yielded bag, a local) and
/// the other one-argument attachables (blob, signed id, uploaded file)
/// become `attach_blob(Blob.from_attachable(…))` at the call site.
/// The ruby family unpacks `io:` hashes in `from_attachable`.
pub fn apply_attach_lowering(app: &mut crate::app::App) {
    super::for_each_hook_body(app, &mut rewrite_find_id);
    for view in &mut app.views {
        rewrite_find_id(&mut view.body);
    }
    super::for_each_test_body(app, &mut rewrite_find_id);
    super::for_each_hook_body(app, &mut rewrite_attach);
    // Test bodies too: every `attach` in the corpus today is written by
    // a test, so gating this to app code would lower nothing at all.
    super::for_each_test_body(app, &mut rewrite_attach);
    // An inline transformation — `attachment.preview(format: :webp,
    // resize_to_limit: [w, h])` in campfire's video presentation and
    // its attachment test — becomes the `Variation` the runtime's
    // `Preview` takes, built here from the same keys a declared
    // `attachable.variant` lowers. Views carry the presentation
    // helper's call, so they are walked too.
    super::for_each_hook_body(app, &mut rewrite_inline_transformation);
    for view in &mut app.views {
        rewrite_inline_transformation(&mut view.body);
    }
    super::for_each_test_body(app, &mut rewrite_inline_transformation);
}

/// `x.preview(format: :webp, resize_to_limit: [w, h])` ->
/// `x.preview(ActiveStorage::Variation.new("", w, h, "webp"))`, and the
/// same for `variant` / `representation` written inline — campfire's
/// `embeds.first.blob.variant(resize_to_limit: [ 1024, 768 ])`, the
/// variant Action Text's own blob partial would make. A declared NAME
/// (`variant(:thumb)`) is not a hash and is left for the runtime to
/// look up; a hash with a key this cannot lower is left as written.
fn rewrite_inline_transformation(e: &mut Expr) {
    e.node.for_each_child_mut(&mut rewrite_inline_transformation);
    let call_span = e.span;
    let ExprNode::Send { method, args, .. } = &mut *e.node else { return };
    if !matches!(method.as_str(), "preview" | "variant" | "representation") || args.len() != 1 {
        return;
    }
    let ExprNode::Hash { entries, .. } = &*args[0].node else { return };
    let Some(parsed) = variation_from_entries(entries, false) else { return };
    let decl = VariationDecl {
        span: call_span,
        name: String::new(),
        width: parsed.width,
        height: parsed.height,
        format: parsed.format,
        resize_mode: parsed.resize_mode,
        saver_strip: parsed.saver_strip,
        saver_quality: parsed.saver_quality,
        preprocessed: parsed.preprocessed,
    };
    args[0] = variation_new_expr(&decl, call_span);
}

/// `widget.photos.find(id)` asks the attachments by id, where `find { … }`
/// walks them: two methods of the runtime's proxy, so that each has one
/// signature on every target.
pub(crate) fn finds_attachment_by_id(recv_ty: &Ty, method: &Symbol, args: &[Expr], has_block: bool) -> bool {
    method.as_str() == "find"
        && !has_block
        // Not a union with anything else: a relation's own `find` takes the id as it is.
        && matches!(recv_ty.peel_nilable(), Ty::Class { .. })
        && ty_is_attached_many(recv_ty)
        && matches!(args, [id] if !matches!(&*id.node, ExprNode::Lambda { .. } | ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. } | ExprNode::Hash { .. })
            && !matches!(id.ty, Some(Ty::Array { .. })))
}

/// What that call answers: the attachment, where the block form answers nil too.
pub(crate) fn found_attachment_ty() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("ActiveStorage::ManyAttachment")), args: vec![].into() }
}

fn rewrite_find_id(e: &mut Expr) {
    e.node.for_each_child_mut(&mut rewrite_find_id);
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &mut *e.node else { return };
    if !recv.ty.as_ref().is_some_and(|ty| finds_attachment_by_id(ty, method, args, block.is_some())) {
        return;
    }
    let id = args.remove(0);
    let span = id.span;
    let mut text = Expr::new(
        span,
        ExprNode::Send { recv: Some(id), method: Symbol::from("to_s"), args: vec![], block: None, parenthesized: false },
    );
    text.ty = Some(Ty::Str);
    args.push(text);
    *method = Symbol::from("_find_id");
    e.ty = Some(found_attachment_ty());
}

fn rewrite_attach(e: &mut Expr) {
    e.node.for_each_child_mut(&mut rewrite_attach);
    let ExprNode::Send { recv, method, args, .. } = &mut *e.node else { return };
    // `Blob.create_and_upload!(io:, filename:, content_type:)` is the
    // same three keywords for the same reason (campfire's webhook
    // stores a bot's attachment reply through it), and grounds the
    // same way.
    let name = method.as_str();
    if name != "attach" && name != "create_and_upload!" {
        return;
    }
    if args.len() != 1 {
        return;
    }
    // Only Active Storage receivers — an unrelated `attach` /
    // `create_and_upload!` must not be rewritten.
    let on_attached = name == "attach" && recv_is_attached(recv);
    let on_blob = name == "create_and_upload!" && recv_is_blob_class(recv);
    if !on_attached && !on_blob {
        return;
    }
    if let Some((io, filename, content_type)) = attach_io_hash(&args[0]) {
        let Some(recv_expr) = recv.clone() else { return };
        crate::expr::ExprCold::set_diagnostic(&mut e.cold, None);
        e.ty = Some(if on_blob { blob_class_ty() } else { Ty::Nil });
        *e.node = grounded_io_call(recv_expr, name, io, filename, content_type);
        return;
    }
    // A Hash bag that is not a literal `io:`/`filename:` shape, or
    // any other one-argument attachable on the proxy: Rails' attach
    // goes through `from_attachable`. `create_and_upload!` of a Hash
    // is that same coercion (it already creates the blob).
    if on_blob {
        if expr_is_hash(&args[0]) {
            crate::expr::ExprCold::set_diagnostic(&mut e.cold, None);
            *method = Symbol::from("from_attachable");
        }
        return;
    }
    let Some(recv_expr) = recv.clone() else { return };
    let many = recv_expr.ty.as_ref().is_some_and(ty_is_attached_many);
    // `uploads.attach([file, …])` — Rails' array form. Each element is
    // one attachable; ground them into sequential `attach_blob`
    // / `from_attachable` calls so the Many proxy's APPEND semantics
    // run once per element (has_one still replaces via attach_blob).
    // One that can be a list itself (`[*files]`, `[cover, extras]`) makes
    // the whole one to flatten, below.
    let one_each = |elements: &[Expr]| {
        !many || !elements.iter().any(|e| matches!(&*e.node, ExprNode::Splat { .. }) || e.ty.as_ref().is_some_and(may_be_a_list))
    };
    if let ExprNode::Array { elements, .. } = &*args[0].node
        && one_each(elements)
    {
        let (bind, proxy) = bind_proxy(recv_expr);
        let mut exprs = vec![bind];
        exprs.extend(elements.iter().flat_map(|attachable| attach_one(proxy.clone(), attachable.clone())));
        e.set_diagnostic(None);
        e.ty = Some(Ty::Nil);
        *e.node = ExprNode::Seq { exprs };
        return;
    }
    // `attach(*files)` and `attach(blobs)`, a list the source holds in a
    // value: Rails attaches each of them. `from_attachable` takes one and
    // answers nil to an Array, so the call attached nothing, silently.
    if many
        && let Some(list) = attachable_list(&args[0])
    {
        e.set_diagnostic(None);
        e.ty = Some(Ty::Nil);
        *e.node = attach_each(recv_expr, list);
        return;
    }
    let attachable = args[0].clone();
    // Analyze stamped `SendDispatchFailed` on the one-arg Hash form
    // against the three-String `attach` signature; the rewrite is the
    // supported shape, so drop that annotation with the call.
    e.set_diagnostic(None);
    e.ty = Some(Ty::Nil);
    *e.node = attach_blob_from_attachable(recv_expr, attachable);
}

/// `recv.attach(io:, filename:, content_type?)` with hash values
/// evaluated in Ruby source order (`io`, then `filename`, then
/// `content_type`) before byte grounding, and a nil `content_type`
/// falling back to `content_type_for_filename`.
fn grounded_io_call(
    recv: Expr,
    method: &str,
    io: Expr,
    filename: Expr,
    content_type: Option<Expr>,
) -> ExprNode {
    let span = recv.span;
    let syn = |node: ExprNode, ty: Ty| {
        let mut e = Expr::new(span, node);
        e.ty = Some(ty);
        e
    };
    // Underscored so a caller's locals are not shadowed. Bind the
    // IO-side value first: Ruby evaluates hash values in source order,
    // and `.read` / `File.binread` must not run if a later keyword
    // expression raises.
    let io_name = Symbol::from("_attach_io");
    let fn_name = Symbol::from("_attach_filename");
    let ct_name = Symbol::from("_attach_content_type");
    let (io_bind, mut data) = bind_then_ground_io(io, io_name.clone(), span);
    data.ty = Some(Ty::Str);
    let fn_var = || syn(
        ExprNode::Var { id: crate::ident::VarId(0), name: fn_name.clone() },
        Ty::Str,
    );
    let ct_var = || syn(
        ExprNode::Var { id: crate::ident::VarId(0), name: ct_name.clone() },
        Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
    );
    let initial_ct = content_type.unwrap_or_else(|| syn(ExprNode::Lit { value: Literal::Nil }, Ty::Nil));
    let ret_ty = if method == "create_and_upload!" { blob_class_ty() } else { Ty::Nil };
    let send = |recv: Expr, method: &str, args: Vec<Expr>, ty: Ty| {
        syn(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true }, ty)
    };
    let upload = vec![data, fn_var(), ct_var()];
    // Not `recv.attach(data, filename, content_type)`: to Rails, three arguments are three attachables.
    let call = if method == "attach" {
        let blob = syn(ExprNode::Const { path: vec![Symbol::from("ActiveStorage"), Symbol::from("Blob")] }, blob_class_ty());
        let blob = send(blob, "create_and_upload!", upload, blob_class_ty());
        send(recv, "attach_blob", vec![blob], ret_ty)
    } else {
        send(recv, method, upload, ret_ty)
    };
    ExprNode::Seq {
        exprs: vec![
            syn(
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: io_name },
                    value: io_bind,
                },
                Ty::Str,
            ),
            syn(
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: fn_name.clone() },
                    value: filename,
                },
                Ty::Str,
            ),
            syn(
                ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: ct_name.clone() },
                    value: initial_ct,
                },
                Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
            ),
            syn(
                ExprNode::If {
                    cond: syn(
                        ExprNode::Send {
                            recv: Some(ct_var()),
                            method: Symbol::from("nil?"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        },
                        Ty::Bool,
                    ),
                    then_branch: syn(
                        ExprNode::Assign {
                            target: crate::expr::LValue::Var {
                                id: crate::ident::VarId(0),
                                name: ct_name.clone(),
                            },
                            value: content_type_from_filename_expr(fn_var()),
                        },
                        Ty::Str,
                    ),
                    else_branch: syn(ExprNode::Lit { value: Literal::Nil }, Ty::Nil),
                },
                Ty::Nil,
            ),
            call,
        ],
    }
}

/// What a `has_many_attached` proxy's `attach` goes over when its argument
/// can be a list: Rails takes `attach(*attachables)` and flattens them. An
/// Array of what cannot be lists is gone over as it is, any other Array
/// flattened; a splat as `[*files].flatten` (nil is none, one file is one);
/// a value that may be a list or not, a params read or an untyped
/// parameter, as `[files].flatten`.
fn attachable_list(arg: &Expr) -> Option<Expr> {
    let is_array = |e: &Expr| matches!(e.ty, Some(Ty::Array { .. }));
    let is_flat = |e: &Expr| matches!(&e.ty, Some(Ty::Array { elem }) if !may_be_a_list(elem));
    let list_of = |arg: Expr| {
        let span = arg.span;
        Expr::new(span, ExprNode::Array { elements: vec![arg], style: Default::default() })
    };
    let flattened = |mut list: Expr| {
        let ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
        list.ty = ty.clone();
        let mut flat = Expr::new(
            list.span,
            ExprNode::Send {
                recv: Some(list),
                method: Symbol::from("flatten"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        flat.ty = ty;
        flat
    };
    match &*arg.node {
        ExprNode::Splat { value } if is_flat(value) => Some(value.clone()),
        ExprNode::Splat { .. } => Some(flattened(list_of(arg.clone()))),
        ExprNode::Array { .. } => Some(flattened(arg.clone())),
        _ if is_flat(arg) => Some(arg.clone()),
        _ if is_array(arg) => Some(flattened(arg.clone())),
        _ if arg.ty.as_ref().is_none_or(may_be_a_list) => Some(flattened(list_of(arg.clone()))),
        _ => None,
    }
}

/// A read below the top of `params` (`params[:doc][:photos]`) has a class
/// of its own that says a scalar, a Hash or an Array.
fn may_be_a_list(ty: &Ty) -> bool {
    match ty {
        Ty::Array { .. } | Ty::Untyped | Ty::Var { .. } => true,
        Ty::Class { id, .. } => id.0.as_str() == crate::analyze::PARAM_VALUE,
        Ty::Union { variants } => variants.iter().any(may_be_a_list),
        _ => false,
    }
}

/// `list.each { |x| recv.attach(x) }`, each through `from_attachable`, with
/// `recv` read once, ahead of the list.
fn attach_each(recv: Expr, list: Expr) -> ExprNode {
    let span = list.span;
    let name = Symbol::from("_attachable");
    let list_ty = list.ty.clone();
    let mut attachable = Expr::new(
        span,
        ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() },
    );
    attachable.ty = match &list_ty {
        Some(Ty::Array { elem }) => Some((**elem).clone()),
        _ => None,
    };
    let (bind, proxy) = bind_proxy(recv);
    let mut body = Expr::new(span, ExprNode::Seq { exprs: attach_one(proxy, attachable) });
    body.ty = Some(Ty::Nil);
    let block = Expr::new(
        span,
        ExprNode::Lambda {
            params: vec![name],
            extra_params: vec![],
            rest_param: None,
            block_param: None,
            block_locals: vec![],
            body,
            block_style: crate::expr::BlockStyle::Brace,
        },
    );
    let mut each = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(list),
            method: Symbol::from("each"),
            args: vec![],
            block: Some(block),
            parenthesized: false,
        },
    );
    each.ty = list_ty;
    let mut nothing = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
    nothing.ty = Some(Ty::Nil);
    ExprNode::Seq { exprs: vec![bind, each, nothing] }
}

fn attach_blob_from_attachable(recv: Expr, attachable: Expr) -> ExprNode {
    let (bind, proxy) = bind_proxy(recv);
    let mut exprs = vec![bind];
    exprs.extend(attach_one(proxy, attachable));
    ExprNode::Seq { exprs }
}

/// `_attach_recv_N = recv`, and a read of it. Underscored so a caller's
/// locals are not shadowed, and numbered by its place, because a list's own
/// block may attach something too: with one name for both, the list went to
/// the block's record. Bound ahead of the attachable: Ruby evaluates
/// `recv.attach(x)` left-to-right, and coercing before `recv` would upload
/// an orphaned blob if `recv` then raised. Preserve One vs Many typing from
/// the call site when present.
fn bind_proxy(recv: Expr) -> (Expr, Expr) {
    let span = recv.span;
    let name = Symbol::from(format!("_attach_recv_{}", span.start));
    let ty = recv.ty.clone().unwrap_or_else(|| Ty::Class {
        id: ClassId(Symbol::from("ActiveStorage::Attached")),
        args: vec![].into(),
    });
    let mut proxy = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    proxy.ty = Some(ty);
    let mut bind = Expr::new(
        span,
        ExprNode::Assign {
            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name },
            value: recv,
        },
    );
    bind.ty = Some(Ty::Nil);
    (bind, proxy)
}

/// `blob = Blob.from_attachable(attachable)`, attached to the bound proxy
/// unless there is none.
fn attach_one(proxy: Expr, attachable: Expr) -> Vec<Expr> {
    let span = proxy.span;
    let syn = |node: ExprNode| {
        let mut e = Expr::new(span, node);
        e.ty = Some(Ty::Nil);
        e
    };
    let typed = |node: ExprNode, ty: Ty| {
        let mut e = Expr::new(span, node);
        e.ty = Some(ty);
        e
    };
    let blob = Symbol::from("_attachable_blob");
    let blob_ty = Ty::Union {
        variants: vec![blob_class_ty(), Ty::Nil].into(),
    };
    let var = || typed(
        ExprNode::Var { id: crate::ident::VarId(0), name: blob.clone() },
        blob_ty.clone(),
    );
    let coerce = typed(
        ExprNode::Send {
            recv: Some(typed(
                ExprNode::Const {
                    path: vec![Symbol::from("ActiveStorage"), Symbol::from("Blob")],
                },
                blob_class_ty(),
            )),
            method: Symbol::from("from_attachable"),
            args: vec![attachable],
            block: None,
            parenthesized: true,
        },
        blob_ty.clone(),
    );
    vec![
        syn(ExprNode::Assign {
            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: blob.clone() },
            value: coerce,
        }),
        typed(
            ExprNode::If {
                cond: typed(
                    ExprNode::Send {
                        recv: Some(var()),
                        method: Symbol::from("nil?"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                    Ty::Bool,
                ),
                then_branch: syn(ExprNode::Lit { value: Literal::Nil }),
                else_branch: syn(ExprNode::Send {
                    recv: Some(proxy),
                    method: Symbol::from("attach_blob"),
                    args: vec![var()],
                    block: None,
                    parenthesized: true,
                }),
            },
            Ty::Nil,
        ),
    ]
}

fn blob_class_ty() -> Ty {
    Ty::Class {
        id: ClassId(Symbol::from("ActiveStorage::Blob")),
        args: vec![].into(),
    }
}

fn attach_io_hash(arg: &Expr) -> Option<(Expr, Expr, Option<Expr>)> {
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    let pick = |name: &str| -> Option<Expr> {
        entries
            .iter()
            .find(|(k, _)| {
                matches!(&*k.node,
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name)
                    || matches!(&*k.node,
                    ExprNode::Lit { value: Literal::Str { value } } if value == name)
            })
            .map(|(_, v)| v.clone())
    };
    // `io:` and `filename:` required. Extra keys (`identify:`, `key:`)
    // are not reproduced here — those hashes take the attachable path
    // so a dropped option is not silent.
    for (k, _) in entries {
        let known = match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } => {
                matches!(value.as_str(), "io" | "filename" | "content_type")
            }
            ExprNode::Lit { value: Literal::Str { value } } => {
                matches!(value.as_str(), "io" | "filename" | "content_type")
            }
            _ => false,
        };
        if !known {
            return None;
        }
    }
    let (Some(io), Some(filename)) = (pick("io"), pick("filename")) else {
        return None;
    };
    Some((io, filename, pick("content_type")))
}

/// Bind value evaluated first, then the attach-arg expression that
/// turns the bound local into bytes after `filename` / `content_type`
/// have run. Recognized wrappers keep the Spinel-friendly grounding
/// (`StringIO.new` → payload, `path.open` → `File.binread`) without
/// re-evaluating the payload.
fn bind_then_ground_io(io: Expr, io_name: Symbol, span: Span) -> (Expr, Expr) {
    let io_var = || {
        let mut e = Expr::new(
            span,
            ExprNode::Var { id: crate::ident::VarId(0), name: io_name.clone() },
        );
        e.ty = Some(Ty::Str);
        e
    };
    // `StringIO.new(bytes).read` is `bytes`: bind the payload once and
    // pass the bound local through. The wrapper exists only to give
    // Rails an io; keeping `StringIO` off every target's plate.
    if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*io.node {
        if method.as_str() == "new"
            && args.len() == 1
            && matches!(&*recv.node, ExprNode::Const { path }
                if path.len() == 1 && path[0].as_str() == "StringIO")
        {
            return (args[0].clone(), io_var());
        }
    }
    // `file_fixture("moon.jpg").open` → bind the path, binread later.
    if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*io.node {
        if method.as_str() == "open" && args.is_empty() {
            let data = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("File")] })),
                    method: Symbol::from("binread"),
                    args: vec![Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(io_var()),
                            method: Symbol::from("to_s"),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    )],
                    block: None,
                    parenthesized: true,
                },
            );
            return (recv.clone(), data);
        }
    }
    let data = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(io_var()),
            method: Symbol::from("read"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    );
    (io, data)
}

fn content_type_from_filename_expr(filename: Expr) -> Expr {
    let span = filename.span;
    let mut expr = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(
                span,
                ExprNode::Const { path: vec![Symbol::from("ActiveStorage")] },
            )),
            method: Symbol::from("content_type_for_filename"),
            args: vec![filename],
            block: None,
            parenthesized: true,
        },
    );
    expr.ty = Some(Ty::Str);
    expr
}

fn recv_is_attached(recv: &Option<Expr>) -> bool {
    recv.as_ref().and_then(|r| r.ty.as_ref()).is_some_and(ty_is_attached)
}

fn recv_is_blob_class(recv: &Option<Expr>) -> bool {
    let Some(r) = recv else { return false };
    if let ExprNode::Const { path } = &*r.node {
        if path.last().is_some_and(|s| s.as_str() == "Blob") {
            return true;
        }
    }
    r.ty.as_ref().is_some_and(ty_is_blob_class)
}

fn ty_is_attached(ty: &Ty) -> bool {
    match ty {
        Ty::Class { id, .. } => {
            let name = id.0.as_str();
            name == "ActiveStorage::Attached"
                || name == "Attached"
                || name == "ActiveStorage::AttachedMany"
                || name == "AttachedMany"
        }
        Ty::Union { variants } => variants.iter().any(ty_is_attached),
        _ => false,
    }
}

fn ty_is_attached_many(ty: &Ty) -> bool {
    match ty {
        Ty::Class { id, .. } => matches!(id.0.as_str(), "ActiveStorage::AttachedMany" | "AttachedMany"),
        Ty::Union { variants } => variants.iter().any(ty_is_attached_many),
        _ => false,
    }
}

fn ty_is_blob_class(ty: &Ty) -> bool {
    match ty {
        Ty::Class { id, .. } => {
            let name = id.0.as_str();
            name == "ActiveStorage::Blob" || name == "Blob"
        }
        Ty::Union { variants } => variants.iter().any(ty_is_blob_class),
        _ => false,
    }
}

fn expr_is_hash(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Hash { .. }) || e.ty.as_ref().is_some_and(ty_is_hash)
}

fn ty_is_hash(ty: &Ty) -> bool {
    match ty {
        Ty::Hash { .. } => true,
        Ty::Union { variants } => variants.iter().any(ty_is_hash),
        _ => false,
    }
}

pub fn attached_attrs(model: &Model) -> Vec<(Span, Symbol)> {
    macro_attrs(model, "has_one_attached")
}

/// `has_many_attached :uploads` declarations this pass expands.
pub fn many_attached_attrs(model: &Model) -> Vec<(Span, Symbol)> {
    macro_attrs(model, "has_many_attached")
}

/// What `reload` forgets about attachments, as in Rails: each reader's
/// proxy (`@<attr>_cache = nil`), so the next read queries again, and
/// each `has_one_attached` assignment not yet saved
/// (`@<attr>_pending = nil`, Rails' `@attachment_changes = nil`).
pub fn reload_resets(model: &Model) -> Vec<Expr> {
    let nil_assign = |ivar: String| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: crate::expr::LValue::Ivar { name: Symbol::from(ivar) },
                value: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            },
        )
    };
    let mut out = Vec::new();
    for (_span, attr) in attached_attrs(model) {
        out.push(nil_assign(format!("{}_cache", attr.as_str())));
        out.push(nil_assign(format!("{}_pending", attr.as_str())));
        out.push(Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: crate::expr::LValue::Ivar { name: Symbol::from(format!("{}_purge", attr.as_str())) },
                value: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } }),
            },
        ));
    }
    for (_span, attr) in many_attached_attrs(model) {
        out.push(nil_assign(format!("{}_cache", attr.as_str())));
    }
    // CarrierWave's `reload` drops its mounter, and the upload staged on it.
    for attr in &model.mounted_uploaders {
        out.push(nil_assign(format!("_{}_mounter", attr.as_str())));
    }
    out
}

fn macro_attrs(model: &Model, macro_name: &str) -> Vec<(Span, Symbol)> {
    let mut seen: indexmap::IndexMap<Symbol, Span> = Default::default();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        // `has_*_attached :cover, dependent: :purge_later` — the
        // options hash rides after the name; the reader it declares is
        // the same. A redeclared `has_*_attached :<attr>` replaces the
        // earlier declaration (last-wins), so keep one entry per attr.
        if method.as_str() != macro_name || args.is_empty() {
            continue;
        }
        if let ExprNode::Lit { value: Literal::Sym { value } } = &*args[0].node {
            seen.insert(Symbol::from(value.as_str()), expr.span);
        }
    }
    seen.into_iter().map(|(attr, span)| (span, attr)).collect()
}

/// Whether this pass reproduces `expr` in full: a `has_*_attached :name`
/// whose only option is `dependent:` (`attached_dependent`). `macro_attrs`
/// expands any named declaration, but `service:` or `strict_loading:`
/// change what Rails does and are not read, so those forms are not claimed.
pub(crate) fn claims(expr: &Expr) -> bool {
    let ExprNode::Send { recv: None, method, args, block, .. } = &*expr.node else { return false };
    matches!(method.as_str(), "has_one_attached" | "has_many_attached")
        && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { .. } }))
        && args[1..].iter().all(|a| match &*a.node {
            // Only the policies `attached_dependent` writes: another value would be purged later all the same.
            ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| {
                matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "dependent")
                    && matches!(&*v.node,
                        ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "purge" | "purge_later"))
                        | matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: false } })
            }),
            _ => false,
        })
        && block.as_ref().is_none_or(|b| method.as_str() == "has_one_attached" && every_variant_lowers(b))
}

/// A `has_one_attached` block whose every statement is a variant `attached_variations` reads: one it leaves out
/// would be missing from the output.
fn every_variant_lowers(block: &Expr) -> bool {
    let ExprNode::Lambda { extra_params, params, body, .. } = &*block.node else { return false };
    let (true, [attachable]) = (extra_params.is_empty(), params.as_slice()) else { return false };
    let stmts: Vec<&Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    stmts.iter().all(|stmt| variation_decl(stmt, attachable).is_some())
}

/// One `attachable.variant :name, ...` declaration from a
/// `has_one_attached` block — Rails' `ActiveStorage::Variation`,
/// narrowed to what lowers: `resize_to_limit`, `resize_to_fit`,
/// `resize_to_fill`, `format:` (strict allowlist), `saver: { strip:,
/// quality: }`, and `preprocessed: true/false`. Constant dimension
/// arrays (`resize_to_fill: PLAYER_SIZE`) are inlined to literal
/// `[w, h]` arrays once at ingest/splice time (`src/ingest/app.rs`),
/// while 2-element array expressions like `[THUMBNAIL_MAX_WIDTH,
/// THUMBNAIL_MAX_HEIGHT]` remain expressions so concern constants
/// resolve inside the includer. `format` is the symbol's spelling, or
/// "" for "keep the original's".
#[derive(Debug, Clone)]
pub struct VariationDecl {
    pub span: Span,
    pub name: String,
    pub width: Expr,
    pub height: Expr,
    pub format: String,
    pub resize_mode: String,
    pub saver_strip: Option<bool>,
    pub saver_quality: Option<i64>,
    pub preprocessed: Option<bool>,
}

struct ParsedVariation {
    width: Expr,
    height: Expr,
    format: String,
    resize_mode: String,
    saver_strip: Option<bool>,
    saver_quality: Option<i64>,
    preprocessed: Option<bool>,
}

/// Extract deduplicated (last-wins per variant name) `VariationDecl`s
/// from a single `has_one_attached` statement's block, if any.
fn variations_from_item(expr: &Expr) -> Vec<VariationDecl> {
    let ExprNode::Send { block: Some(block), .. } = &*expr.node else {
        return Vec::new();
    };
    let ExprNode::Lambda { extra_params, params, body, .. } = &*block.node else {
        return Vec::new();
    };
    if !extra_params.is_empty() {
        return Vec::new();
    }
    let Some(attachable) = params.first() else {
        return Vec::new();
    };
    let stmts: Vec<&Expr> = match &*body.node {
        ExprNode::Seq { exprs } => exprs.iter().collect(),
        _ => vec![body],
    };
    let mut out: Vec<VariationDecl> = Vec::new();
    for stmt in stmts {
        if let Some(decl) = variation_decl(stmt, attachable) {
            if let Some(existing) = out.iter_mut().find(|d| d.name == decl.name) {
                *existing = decl;
            } else {
                out.push(decl);
            }
        }
    }
    out
}

/// The variants the LAST `has_one_attached :<attr>` declaration on
/// `model` declares, deduplicated last-wins by variant name (matching
/// Rails 8.1.4); empty for the blockless form. Supports
/// `resize_to_limit`, `resize_to_fit` (shrink-only `size: :down`),
/// `resize_to_fill` (`crop: :centre` on CRuby/JRuby; explicitly refused
/// on Spinel), allowlisted `format:`, `saver: { strip:, quality: }`,
/// and `preprocessed: true/false`. Any unsupported option returns `None`
/// so `claims()` leaves the declaration unclaimed rather than silently
/// dropping it.
pub fn attached_variations(model: &Model, attr: &Symbol) -> Vec<VariationDecl> {
    let mut last_decl: Option<&Expr> = None;
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else {
            continue;
        };
        if method.as_str() != "has_one_attached" || args.is_empty() {
            continue;
        }
        let ExprNode::Lit { value: Literal::Sym { value } } = &*args[0].node else { continue };
        if value.as_str() != attr.as_str() {
            continue;
        }
        last_decl = Some(expr);
    }
    last_decl.map(variations_from_item).unwrap_or_default()
}

/// Active `resize_to_fill:` variant declarations on `model`, for target
/// refusal checks (`project::report_spinel_resize_to_fill`).
pub fn model_fill_variants(model: &Model) -> Vec<(Span, Symbol, String)> {
    let mut seen: crate::det::HashSet<Symbol> = Default::default();
    let mut out = Vec::new();
    for (_span, attr) in attached_attrs(model) {
        if !seen.insert(attr.clone()) {
            continue;
        }
        for decl in attached_variations(model, &attr) {
            if decl.resize_mode == "fill" {
                out.push((decl.span, attr.clone(), decl.name));
            }
        }
    }
    out
}

fn variation_decl(stmt: &Expr, attachable: &Symbol) -> Option<VariationDecl> {
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &*stmt.node else { return None };
    let ExprNode::Var { name, .. } = &*recv.node else { return None };
    if name != attachable || method.as_str() != "variant" || args.len() != 2 {
        return None;
    }
    let ExprNode::Lit { value: Literal::Sym { value: vname } } = &*args[0].node else {
        return None;
    };
    let ExprNode::Hash { entries, .. } = &*args[1].node else { return None };
    let parsed = variation_from_entries(entries, true)?;
    Some(VariationDecl {
        span: stmt.span,
        name: vname.as_str().to_string(),
        width: parsed.width,
        height: parsed.height,
        format: parsed.format,
        resize_mode: parsed.resize_mode,
        saver_strip: parsed.saver_strip,
        saver_quality: parsed.saver_quality,
        preprocessed: parsed.preprocessed,
    })
}

/// Parse a variant transformation hash. `allow_preprocessed` is `true`
/// for `has_one_attached` declarations and `false` for inline
/// `variant`/`preview`/`representation` calls. Any unrecognized key,
/// duplicate key, conflicting resize mode, out-of-range quality,
/// non-allowlisted format, or non-literal `saver:`/`preprocessed:`
/// returns `None` (refused).
fn variation_from_entries(entries: &[(Expr, Expr)], allow_preprocessed: bool) -> Option<ParsedVariation> {
    let mut width = None;
    let mut height = None;
    let mut resize_mode = "limit".to_string();
    let mut seen_resize = false;
    let mut format = String::new();
    let mut seen_format = false;
    let mut saver_strip: Option<bool> = None;
    let mut saver_quality: Option<i64> = None;
    let mut seen_saver = false;
    let mut preprocessed: Option<bool> = None;
    let mut seen_preprocessed = false;

    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
        match key.as_str() {
            "resize_to_limit" | "resize_to_fit" | "resize_to_fill" => {
                if seen_resize {
                    return None;
                }
                let ExprNode::Array { elements, .. } = &*v.node else { return None };
                if elements.len() != 2
                    || elements.iter().any(|el| matches!(&*el.node, ExprNode::Splat { .. }))
                {
                    return None;
                }
                width = Some(elements[0].clone());
                height = Some(elements[1].clone());
                resize_mode = match key.as_str() {
                    "resize_to_fit" => "fit".to_string(),
                    "resize_to_fill" => "fill".to_string(),
                    _ => "limit".to_string(),
                };
                seen_resize = true;
            }
            "format" => {
                if seen_format {
                    return None;
                }
                let ExprNode::Lit { value: Literal::Sym { value: f } } = &*v.node else {
                    return None;
                };
                if !matches!(f.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif") {
                    return None;
                }
                format = f.as_str().to_string();
                seen_format = true;
            }
            "saver" => {
                if seen_saver {
                    return None;
                }
                let ExprNode::Hash { entries: saver_entries, .. } = &*v.node else {
                    return None;
                };
                if saver_entries.is_empty() {
                    return None;
                }
                let mut seen_strip = false;
                let mut seen_quality = false;
                for (sk, sv) in saver_entries {
                    let ExprNode::Lit { value: Literal::Sym { value: skey } } = &*sk.node else {
                        return None;
                    };
                    match skey.as_str() {
                        "strip" => {
                            if seen_strip {
                                return None;
                            }
                            let ExprNode::Lit { value: Literal::Bool { value } } = &*sv.node else {
                                return None;
                            };
                            saver_strip = Some(*value);
                            seen_strip = true;
                        }
                        "quality" => {
                            if seen_quality {
                                return None;
                            }
                            let ExprNode::Lit { value: Literal::Int { value } } = &*sv.node else {
                                return None;
                            };
                            if !(1..=100).contains(value) {
                                return None;
                            }
                            saver_quality = Some(*value);
                            seen_quality = true;
                        }
                        _ => return None,
                    }
                }
                seen_saver = true;
            }
            "preprocessed" => {
                if !allow_preprocessed || seen_preprocessed {
                    return None;
                }
                let ExprNode::Lit { value: Literal::Bool { value } } = &*v.node else {
                    return None;
                };
                preprocessed = Some(*value);
                seen_preprocessed = true;
            }
            _ => return None,
        }
    }
    let int = |n: i64| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: n } });
    Some(ParsedVariation {
        width: width.unwrap_or_else(|| int(0)),
        height: height.unwrap_or_else(|| int(0)),
        format,
        resize_mode,
        saver_strip,
        saver_quality,
        preprocessed,
    })
}

fn is_compact_variation(d: &VariationDecl) -> bool {
    d.resize_mode == "limit"
        && d.saver_strip.is_none()
        && d.saver_quality.is_none()
        && d.preprocessed.is_none()
}

fn variation_new_expr(d: &VariationDecl, span: Span) -> Expr {
    let syn = |node: ExprNode| Expr::new(span, node);
    let str_lit = |v: &str| syn(ExprNode::Lit { value: Literal::Str { value: v.to_string() } });
    let opt_bool = |v: Option<bool>| match v {
        Some(b) => syn(ExprNode::Lit { value: Literal::Bool { value: b } }),
        None => syn(ExprNode::Lit { value: Literal::Nil }),
    };
    let opt_int = |v: Option<i64>| match v {
        Some(n) => syn(ExprNode::Lit { value: Literal::Int { value: n } }),
        None => syn(ExprNode::Lit { value: Literal::Nil }),
    };
    let mut args = vec![str_lit(&d.name), d.width.clone(), d.height.clone(), str_lit(&d.format)];
    if !is_compact_variation(d) {
        args.push(str_lit(&d.resize_mode));
        args.push(opt_bool(d.saver_strip));
        args.push(opt_int(d.saver_quality));
        args.push(opt_bool(d.preprocessed));
    }
    syn(ExprNode::Send {
        recv: Some(syn(ExprNode::Const {
            path: vec![Symbol::from("ActiveStorage"), Symbol::from("Variation")],
        })),
        method: Symbol::from("new"),
        args,
        block: None,
        parenthesized: true,
    })
}

/// `[ActiveStorage::Variation.new("thumb", W, H, "png"), …]` — the
/// reader's fourth constructor argument.
fn variations_expr(model: &Model, attr: &Symbol) -> Expr {
    variations_list_expr(&attached_variations(model, attr))
}

fn variations_list_expr(decls: &[VariationDecl]) -> Expr {
    let syn = |node: ExprNode| Expr::new(Span::synthetic(), node);
    let elements = decls
        .iter()
        .map(|d| variation_new_expr(d, Span::synthetic()))
        .collect();
    syn(ExprNode::Array { elements, style: Default::default() })
}

/// The same list as Ruby source, for the ruby emitter's batch-loader
/// template (`_preload_batch_<attr>_attachment` constructs the proxy
/// too). The dimension expressions are rendered through the ruby
/// emitter so a constant reference spells as it did in the source.
pub fn variations_ruby_source(model: &Model, attr: &Symbol) -> String {
    let fmt_opt_bool = |v: Option<bool>| match v {
        Some(true) => "true",
        Some(false) => "false",
        None => "nil",
    };
    let fmt_opt_int = |v: Option<i64>| match v {
        Some(n) => n.to_string(),
        None => "nil".to_string(),
    };
    let items: Vec<String> = attached_variations(model, attr)
        .iter()
        .map(|d| {
            let w = crate::emit::ruby::emit_expr(&d.width);
            let h = crate::emit::ruby::emit_expr(&d.height);
            if is_compact_variation(d) {
                format!(
                    "ActiveStorage::Variation.new({:?}, {}, {}, {:?})",
                    d.name, w, h, d.format
                )
            } else {
                format!(
                    "ActiveStorage::Variation.new({:?}, {}, {}, {:?}, {:?}, {}, {}, {})",
                    d.name,
                    w,
                    h,
                    d.format,
                    d.resize_mode,
                    fmt_opt_bool(d.saver_strip),
                    fmt_opt_int(d.saver_quality),
                    fmt_opt_bool(d.preprocessed),
                )
            }
        })
        .collect();
    format!("[{}]", items.join(", "))
}


/// Synthesize each `has_one_attached` / `has_many_attached` reader onto
/// the declaring model, plus attachment reflection metadata merged over
/// the model's superclass chain.
pub(crate) fn push_attached_methods(methods: &mut Vec<MethodDef>, model: &Model, app_models: &[Model]) {
    for (span, attr) in attached_attrs(model) {
        let before = methods.len();
        push_reader(methods, model, &attr);
        for m in &mut methods[before..] {
            m.body.inherit_span(span);
        }
    }
    for (span, attr) in many_attached_attrs(model) {
        let before = methods.len();
        push_many_reader(methods, model, &attr);
        for m in &mut methods[before..] {
            m.body.inherit_span(span);
        }
    }
    push_attachment_changes(methods, model);
    push_purge_on_destroy(methods, model);
    push_attachment_reflections(methods, model, app_models);
}

/// Static superclass-chain merge of declared attachments (parent-first,
/// child-wins per attachment name), powering `Model.reflect_on_attachment`
/// and `Model.reflect_on_all_attachments` on `ActiveRecord::Base`.
fn push_attachment_reflections(methods: &mut Vec<MethodDef>, model: &Model, app_models: &[Model]) {
    let defines = |methods: &Vec<MethodDef>, name: &Symbol| {
        model.methods().any(|m| m.name == *name && m.receiver == MethodReceiver::Class)
            || methods.iter().any(|m| m.name == *name && m.receiver == MethodReceiver::Class)
    };
    let mut chain: Vec<&Model> = Vec::new();
    let mut visited: crate::det::HashSet<ClassId> = Default::default();
    let mut cur: Option<&Model> = Some(model);
    while let Some(m) = cur {
        if !visited.insert(m.name.clone()) {
            break;
        }
        chain.push(m);
        cur = m
            .parent
            .as_ref()
            .and_then(|parent_id| app_models.iter().find(|cand| cand.name == *parent_id));
    }
    chain.reverse();

    let mut entries: indexmap::IndexMap<Symbol, (Symbol, Vec<VariationDecl>)> = Default::default();
    for m in chain {
        for item in &m.body {
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
            let macro_name = method.as_str();
            if !matches!(macro_name, "has_one_attached" | "has_many_attached") || args.is_empty() {
                continue;
            }
            let ExprNode::Lit { value: Literal::Sym { value: attr } } = &*args[0].node else {
                continue;
            };
            let decls = if macro_name == "has_one_attached" {
                variations_from_item(expr)
            } else {
                Vec::new()
            };
            entries.insert(attr.clone(), (Symbol::from(macro_name), decls));
        }
    }
    if entries.is_empty() {
        return;
    }

    let syn = |node: ExprNode| Expr::new(Span::synthetic(), node);
    let sym_lit = |s: Symbol| {
        let mut e = syn(ExprNode::Lit { value: Literal::Sym { value: s } });
        e.ty = Some(Ty::Sym);
        e
    };
    let variation_ty = Ty::Class {
        id: ClassId(Symbol::from("ActiveStorage::Variation")),
        args: vec![].into(),
    };
    let variations_arr_ty = Ty::Array { elem: std::sync::Arc::new(variation_ty) };

    let mut names = Vec::with_capacity(entries.len());
    let mut macros = Vec::with_capacity(entries.len());
    let mut variations = Vec::with_capacity(entries.len());
    for (attr, (macro_sym, decls)) in entries {
        names.push(sym_lit(attr));
        macros.push(sym_lit(macro_sym));
        let mut list = variations_list_expr(&decls);
        list.ty = Some(variations_arr_ty.clone());
        variations.push(list);
    }

    for (method_name, elements, elem_ty) in [
        ("_attachment_names", names, Ty::Sym),
        ("_attachment_macros", macros, Ty::Sym),
        ("_attachment_variations", variations, variations_arr_ty),
    ] {
        let name = Symbol::from(method_name);
        if defines(methods, &name) {
            continue;
        }
        let array_ty = Ty::Array { elem: std::sync::Arc::new(elem_ty) };
        let mut body = syn(ExprNode::Array {
            elements,
            style: crate::expr::ArrayStyle::Brackets,
        });
        body.ty = Some(array_ty.clone());
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: Span::synthetic(),
            name,
            receiver: MethodReceiver::Class,
            params: Vec::new(),
            body,
            signature: Some(super::model_to_library::fn_sig(vec![], array_ty)),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
}

/// What destroying the owner does to an attachment, from the macro's
/// `dependent:` — Rails' default `:purge_later` (the join row now, the
/// blob in an `ActiveStorage::PurgeJob`), `:purge` (both now), or
/// `false` (neither). `None` for a value Rails doesn't define, which
/// keeps the default rather than guessing.
fn attached_dependent(model: &Model, attr: &Symbol) -> Option<&'static str> {
    let mut found = None;
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if !matches!(method.as_str(), "has_one_attached" | "has_many_attached") {
            continue;
        }
        let Some(ExprNode::Lit { value: Literal::Sym { value } }) = args.first().map(|a| &*a.node) else {
            continue;
        };
        if value.as_str() != attr.as_str() {
            continue;
        }
        found = Some("purge_later");
        for arg in &args[1..] {
            let ExprNode::Hash { entries, .. } = &*arg.node else { continue };
            for (k, v) in entries {
                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
                if key.as_str() != "dependent" {
                    continue;
                }
                found = match &*v.node {
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "purge" => Some("purge"),
                    ExprNode::Lit { value: Literal::Bool { value: false } } => Some(""),
                    _ => Some("purge_later"),
                };
            }
        }
    }
    // The last declaration's, as Rails redefines the attachment each time.
    found.or(Some("purge_later"))
}

/// ```ruby
/// def after_destroy
///   self.attachment.purge_later
/// end
/// ```
///
/// Destroying the owner takes its attachments with it, as Rails'
/// `has_one :<attr>_attachment, dependent: :destroy` does, and the
/// blob goes as `dependent:` says. Without it campfire's
/// `Room#destroy_one_message_at_a_time` left every message's
/// attachment row (and its file) behind.
fn push_purge_on_destroy(methods: &mut Vec<MethodDef>, model: &Model) {
    let attrs = attached_attrs(model).into_iter().chain(many_attached_attrs(model));
    for (span, attr) in attrs {
        let action = attached_dependent(model, &attr).unwrap_or("purge_later");
        if action.is_empty() {
            continue;
        }
        let syn = |node: ExprNode| Expr::new(span, node);
        let call = syn(ExprNode::Send {
            recv: Some(syn(ExprNode::Send {
                recv: Some(syn(ExprNode::SelfRef)),
                method: attr.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            })),
            method: Symbol::from(action),
            args: vec![],
            block: None,
            parenthesized: false,
        });
        super::model_to_library::markers::fold_into_or_push(methods, model, "after_destroy", call);
    }
}

/// The type of `attachment_changes`: attribute name -> the blob the
/// writer staged.
pub fn attachment_changes_ty() -> Ty {
    Ty::Hash {
        key: std::sync::Arc::new(Ty::Str),
        value: std::sync::Arc::new(Ty::Union {
            variants: vec![blob_class_ty(), Ty::Nil].into(),
        }),
    }
}

/// ```ruby
/// def attachment_changes
///   changes = {}
///   staged = @logo_pending
///   if staged.nil?
///     cached = @logo_cache
///     staged = cached.staged_blob if !cached.nil?
///   end
///   if staged.nil?
///     changes["logo"] = nil if @logo_purge
///   else
///     changes["logo"] = staged
///   end
///   changes
/// end
/// ```
///
/// Rails' dirty record of attachments assigned but not yet saved,
/// keyed by attribute name — campfire's `Message::Searchable` asks
/// `attachment_changes.key?("attachment")` in a `before_update` to learn
/// the file was replaced. The writer's staged blob IS that record here:
/// it is set by `<attr>=`, transferred into `@<attr>_cache` if the proxy
/// is read before save (e.g., in `before_validation` or `validate`), and
/// cleared once the save attaches it, so the hash answers through every
/// callback up to `after_save`. Rails keeps an
/// `ActiveStorage::Attached::Changes::CreateOne` as the value; this
/// keeps the blob it wraps, so a caller reading the value's own API
/// (`.attachable`, `.upload`) does not type.
fn push_attachment_changes(methods: &mut Vec<MethodDef>, model: &Model) {
    let attrs = attached_attrs(model);
    let name = Symbol::from("attachment_changes");
    if attrs.is_empty()
        || super::model_to_library::model_defines_instance_method(model, &name)
        || methods.iter().any(|m| m.name == name)
    {
        return;
    }
    let syn = |node: ExprNode| Expr::new(Span::synthetic(), node);
    let changes = Symbol::from("changes");
    let staged = Symbol::from("staged");
    let cached = Symbol::from("cached");
    let var = |name: &Symbol| syn(ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    let mut exprs = vec![syn(ExprNode::Assign {
        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: changes.clone() },
        value: syn(ExprNode::Hash { entries: vec![], kwargs: false }),
    })];
    for (_span, attr) in &attrs {
        let pending = || syn(ExprNode::Ivar { name: Symbol::from(format!("{}_pending", attr.as_str())) });
        let cache = || syn(ExprNode::Ivar { name: Symbol::from(format!("{}_cache", attr.as_str())) });
        let purge = || syn(ExprNode::Ivar { name: Symbol::from(format!("{}_purge", attr.as_str())) });
        let key = || syn(ExprNode::Lit { value: Literal::Str { value: attr.as_str().to_string() } });
        exprs.push(syn(ExprNode::Assign {
            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: staged.clone() },
            value: pending(),
        }));
        exprs.push(syn(ExprNode::If {
            cond: syn(ExprNode::Send {
                recv: Some(var(&staged)),
                method: Symbol::from("nil?"),
                args: vec![],
                block: None,
                parenthesized: false,
            }),
            then_branch: syn(ExprNode::Seq {
                exprs: vec![
                    syn(ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: cached.clone() },
                        value: cache(),
                    }),
                    syn(ExprNode::If {
                        cond: syn(ExprNode::Send {
                            recv: Some(syn(ExprNode::Send {
                                recv: Some(var(&cached)),
                                method: Symbol::from("nil?"),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            })),
                            method: Symbol::from("!"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        }),
                        then_branch: syn(ExprNode::Assign {
                            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: staged.clone() },
                            value: syn(ExprNode::Send {
                                recv: Some(var(&cached)),
                                method: Symbol::from("staged_blob"),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            }),
                        }),
                        else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
                    }),
                ],
            }),
            else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
        }));
        exprs.push(syn(ExprNode::If {
            cond: syn(ExprNode::Send {
                recv: Some(var(&staged)),
                method: Symbol::from("nil?"),
                args: vec![],
                block: None,
                parenthesized: false,
            }),
            then_branch: syn(ExprNode::If {
                cond: purge(),
                then_branch: syn(ExprNode::Send {
                    recv: Some(var(&changes)),
                    method: Symbol::from("[]="),
                    args: vec![key(), syn(ExprNode::Lit { value: Literal::Nil })],
                    block: None,
                    parenthesized: false,
                }),
                else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
            }),
            else_branch: syn(ExprNode::Send {
                recv: Some(var(&changes)),
                method: Symbol::from("[]="),
                args: vec![key(), var(&staged)],
                block: None,
                parenthesized: false,
            }),
        }));
    }
    exprs.push(var(&changes));
    super::model_to_library::push_synth_instance_method(
        methods,
        model,
        name,
        Vec::new(),
        syn(ExprNode::Seq { exprs }),
        Some(super::model_to_library::fn_sig(vec![], attachment_changes_ty())),
        AccessorKind::Method,
        true,
    );
}

/// ```ruby
/// def logo
///   cached = @logo_cache
///   return cached if !cached.nil? && cached.record_id == @id
///   fresh = ActiveStorage::Attached.new("Account", @id, "logo")
///   @logo_cache = fresh
///   fresh
/// end
///
/// def _preload_logo_attachment(att)   # the batch loader's setter
///   @logo_cache = att
///   nil
/// end
/// ```
///
/// ONE proxy per record, as in Rails: `record.logo` hands back the same
/// `Attached::One` on every read, and the proxy remembers its
/// attachment row until `reload`. The proxy used to be constructed
/// fresh on every call, and it queries at ask time, so two reads of
/// `message.attachment.attached?` in one render were two round trips —
/// campfire's `Message#content_type` asks twice per message, and the
/// room page paid 80 attachment lookups for 40 messages. The memo makes
/// it one per record, and `_preload_<attr>_attachment` (which
/// `with_attached_<attr>` drives through the batch loader) makes it
/// one per PAGE.
///
/// A plain constructor, NOT a folded `ActiveStorage::Attachment
/// .where(...).exists?` chain: the query specializer inlines such a
/// chain into a multi-statement SQL block (`stmt = Db.prepare(…);
/// results = []; while Db.step?(stmt) …`), which cannot sit in an
/// argument position — the emit was syntactically invalid and took the
/// whole suite from 47 passing tests to 0. The query belongs in the
/// value object.
///
/// The cache ivar is nilable and never seeded, so a strict target types
/// it `Attached?`; the reader answers the NON-nil local it just checked
/// or built, which keeps the never-nil contract in the signature.
fn push_reader(methods: &mut Vec<MethodDef>, model: &Model, attr: &Symbol) {
    if super::model_to_library::model_defines_instance_method(model, attr)
        || methods
            .iter()
            .any(|m| m.name == *attr && m.receiver == MethodReceiver::Instance)
    {
        return;
    }
    let syn = |node: ExprNode| Expr::new(Span::synthetic(), node);
    let str_lit = |v: &str| syn(ExprNode::Lit { value: Literal::Str { value: v.to_string() } });
    let cache = Symbol::from(format!("{}_cache", attr.as_str()));
    let cached = Symbol::from("cached");
    let fresh = Symbol::from("fresh");
    let var = |name: &Symbol| syn(ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    let construct = syn(ExprNode::Send {
        recv: Some(syn(ExprNode::Const {
            path: attached_class().0.as_str().split("::").map(Symbol::from).collect(),
        })),
        method: Symbol::from("new"),
        args: vec![
            str_lit(model.name.0.as_str()),
            syn(ExprNode::Ivar { name: Symbol::from("id") }),
            str_lit(attr.as_str()),
            variations_expr(model, attr),
            syn(ExprNode::SelfRef),
        ],
        block: None,
        parenthesized: true,
    });
    let body = syn(ExprNode::Seq {
        exprs: vec![
            syn(ExprNode::Assign {
                target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: cached.clone() },
                value: syn(ExprNode::Ivar { name: cache.clone() }),
            }),
            syn(ExprNode::If {
                cond: syn(ExprNode::Send {
                    recv: Some(syn(ExprNode::Send {
                        recv: Some(var(&cached)),
                        method: Symbol::from("nil?"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    })),
                    method: Symbol::from("!"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                }),
                then_branch: reuse_when_same_record(var(&cached)),
                else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
            }),
            syn(ExprNode::Assign {
                target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: fresh.clone() },
                value: construct,
            }),
            {
                let pending_ivar = Symbol::from(format!("{}_pending", attr.as_str()));
                let pending_local = Symbol::from("pending");
                syn(ExprNode::Seq {
                    exprs: vec![
                        syn(ExprNode::Assign {
                            target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: pending_local.clone() },
                            value: syn(ExprNode::Ivar { name: pending_ivar.clone() }),
                        }),
                        syn(ExprNode::If {
                            cond: syn(ExprNode::Send {
                                recv: Some(syn(ExprNode::Send {
                                    recv: Some(var(&pending_local)),
                                    method: Symbol::from("nil?"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                })),
                                method: Symbol::from("!"),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            }),
                            then_branch: syn(ExprNode::Seq {
                                exprs: vec![
                                    syn(ExprNode::Send {
                                        recv: Some(var(&fresh)),
                                        method: Symbol::from("stage_blob"),
                                        args: vec![var(&pending_local)],
                                        block: None,
                                        parenthesized: true,
                                    }),
                                    syn(ExprNode::Assign {
                                        target: crate::expr::LValue::Ivar { name: pending_ivar },
                                        value: syn(ExprNode::Lit { value: Literal::Nil }),
                                    }),
                                ],
                            }),
                            else_branch: {
                                let carried = Symbol::from("carried");
                                syn(ExprNode::If {
                                    cond: syn(ExprNode::Send {
                                        recv: Some(syn(ExprNode::Send {
                                            recv: Some(var(&cached)),
                                            method: Symbol::from("nil?"),
                                            args: vec![],
                                            block: None,
                                            parenthesized: false,
                                        })),
                                        method: Symbol::from("!"),
                                        args: vec![],
                                        block: None,
                                        parenthesized: false,
                                    }),
                                    then_branch: syn(ExprNode::Seq {
                                        exprs: vec![
                                            syn(ExprNode::Assign {
                                                target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: carried.clone() },
                                                value: syn(ExprNode::Send {
                                                    recv: Some(var(&cached)),
                                                    method: Symbol::from("take_staged"),
                                                    args: vec![],
                                                    block: None,
                                                    parenthesized: false,
                                                }),
                                            }),
                                            syn(ExprNode::If {
                                                cond: syn(ExprNode::Send {
                                                    recv: Some(syn(ExprNode::Send {
                                                        recv: Some(var(&carried)),
                                                        method: Symbol::from("nil?"),
                                                        args: vec![],
                                                        block: None,
                                                        parenthesized: false,
                                                    })),
                                                    method: Symbol::from("!"),
                                                    args: vec![],
                                                    block: None,
                                                    parenthesized: false,
                                                }),
                                                then_branch: syn(ExprNode::Send {
                                                    recv: Some(var(&fresh)),
                                                    method: Symbol::from("stage_blob"),
                                                    args: vec![var(&carried)],
                                                    block: None,
                                                    parenthesized: true,
                                                }),
                                                else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
                                            }),
                                        ],
                                    }),
                                    else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
                                })
                            },
                        }),
                    ],
                })
            },
            syn(ExprNode::If {
                cond: syn(ExprNode::Ivar { name: Symbol::from(format!("{}_purge", attr.as_str())) }),
                then_branch: syn(ExprNode::Send {
                    recv: Some(var(&fresh)),
                    method: Symbol::from("mark_pending_purge"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                }),
                else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
            }),
            syn(ExprNode::Assign {
                target: crate::expr::LValue::Ivar { name: cache.clone() },
                value: var(&fresh),
            }),
            var(&fresh),
        ],
    });
    let attached_ty = Ty::Class { id: attached_class(), args: vec![].into() };
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: attr.clone(),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(super::model_to_library::fn_sig(vec![], attached_ty.clone())),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });

    push_writer_and_save(methods, model, attr);

    // The batch loader's setter: `with_attached_<attr>` preloads one
    // proxy per record, row already known, and installs it here.
    let att = Symbol::from("att");
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: preload_setter_name(attr),
        receiver: MethodReceiver::Instance,
        params: vec![crate::dialect::Param::positional(att.clone())],
        body: syn(ExprNode::Seq {
            exprs: vec![
                syn(ExprNode::Assign {
                    target: crate::expr::LValue::Ivar { name: cache.clone() },
                    value: var(&att),
                }),
                syn(ExprNode::Lit { value: Literal::Nil }),
            ],
        }),
        signature: Some(super::model_to_library::fn_sig(vec![(att, attached_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    });

    // `def <attr>_attachment_loaded?; !@<attr>_cache.nil?; end` — Rails'
    // `association(:<attr>_attachment).loaded?`, the flat predicate
    // `lower::assoc_loaded` rewrites that spelling onto. The proxy is
    // cached by the preload and by the first read, both of which Rails
    // counts as loading the attachment.
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: attachment_loaded_name(attr),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body: syn(ExprNode::Send {
            recv: Some(syn(ExprNode::Send {
                recv: Some(syn(ExprNode::Ivar { name: cache })),
                method: Symbol::from("nil?"),
                args: vec![],
                block: None,
                parenthesized: false,
            })),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        }),
        signature: Some(super::model_to_library::fn_sig(vec![], Ty::Bool)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// `<attr>_attachment_loaded?` — the flat loaded flag of a
/// `has_one_attached :<attr>`.
pub fn attachment_loaded_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("{}_loaded?", attachment_assoc_name(attr).as_str()))
}

/// ```ruby
/// def avatar=(value)
///   @avatar_pending = ActiveStorage::Blob.from_attachable(value)
///   @avatar_cache = nil
///   nil
/// end
///
/// def _save_avatar_attachment       # folded into after_save
///   cached = @avatar_cache
///   if !cached.nil?
///     staged = cached.take_staged
///     @avatar_pending = staged if !staged.nil?
///   end
///   pending = @avatar_pending
///   if pending.nil?
///     nil
///   else
///     @avatar_pending = nil
///     avatar.attach_blob(pending)
///   end
/// end
/// ```
///
/// Rails' `record.avatar = file` (and so `create!(avatar: file)`,
/// `update!(avatar: file)`, and a permitted `:avatar` param) is an
/// attachable the model holds until it is saved: the blob is created
/// on assignment, the attachment ROW only when the record has an id to
/// point it at — a create assigns before the insert. Same shape as
/// `has_rich_text`'s `_save_rich_text_<attr>`, for the same reason.
///
/// `avatar.attach(…)` on a record that is not saved yet is the same
/// change: the proxy stages the blob (`Attached#take_staged`), and the
/// save takes it. The last change before the save wins, as in Rails:
/// the writer drops the cached proxy and the blob it staged, and a
/// blob staged after the writer replaces the pending one.
///
/// `value` is `untyped` on purpose: what arrives is whatever the
/// params tree or the caller held — an `UploadedFile`, a `Blob`, a
/// signed id String, the bare filename a non-multipart form posts —
/// and `Blob.from_attachable` (ruby-family runtime) is the one place
/// that narrows it by class. A writer typed to one of those would make
/// the honest caller the illegal one.
fn push_writer_and_save(methods: &mut Vec<MethodDef>, model: &Model, attr: &Symbol) {
    let syn = |node: ExprNode| Expr::new(Span::synthetic(), node);
    let pending = Symbol::from(format!("{}_pending", attr.as_str()));
    let purge = Symbol::from(format!("{}_purge", attr.as_str()));
    let value = Symbol::from("value");
    let local = Symbol::from("pending");
    let cache = Symbol::from(format!("{}_cache", attr.as_str()));
    let cached = Symbol::from("cached");
    let staged = Symbol::from("staged");
    let var = |name: &Symbol| syn(ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    let ivar = |name: &Symbol| syn(ExprNode::Ivar { name: name.clone() });
    let nil_lit = || syn(ExprNode::Lit { value: Literal::Nil });
    let bool_lit = |b: bool| syn(ExprNode::Lit { value: Literal::Bool { value: b } });

    let coerce = syn(ExprNode::Send {
        recv: Some(syn(ExprNode::Const {
            path: vec![Symbol::from("ActiveStorage"), Symbol::from("Blob")],
        })),
        method: Symbol::from("from_attachable"),
        args: vec![var(&value)],
        block: None,
        parenthesized: true,
    });
    let is_clear = syn(ExprNode::BoolOp {
        op: crate::expr::BoolOpKind::Or,
        surface: crate::expr::BoolOpSurface::Symbol,
        left: syn(ExprNode::Send {
            recv: Some(var(&value)),
            method: Symbol::from("nil?"),
            args: vec![],
            block: None,
            parenthesized: false,
        }),
        right: syn(ExprNode::Send {
            recv: Some(var(&value)),
            method: Symbol::from("=="),
            args: vec![syn(ExprNode::Lit { value: Literal::Str { value: String::new() } })],
            block: None,
            parenthesized: false,
        }),
    });
    super::model_to_library::push_synth_instance_method(
        methods,
        model,
        Symbol::from(format!("{}=", attr.as_str())),
        vec![crate::dialect::Param::positional(value.clone())],
        syn(ExprNode::Seq {
            exprs: vec![
                syn(ExprNode::If {
                    cond: is_clear,
                    then_branch: syn(ExprNode::Seq {
                        exprs: vec![
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Ivar { name: pending.clone() },
                                value: nil_lit(),
                            }),
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Ivar { name: purge.clone() },
                                value: bool_lit(true),
                            }),
                        ],
                    }),
                    else_branch: syn(ExprNode::Seq {
                        exprs: vec![
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Ivar { name: pending.clone() },
                                value: coerce,
                            }),
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Ivar { name: purge.clone() },
                                value: bool_lit(false),
                            }),
                        ],
                    }),
                }),
                syn(ExprNode::Assign {
                    target: crate::expr::LValue::Ivar { name: cache.clone() },
                    value: nil_lit(),
                }),
                nil_lit(),
            ],
        }),
        Some(super::model_to_library::fn_sig(vec![(value, Ty::Untyped)], Ty::Nil)),
        AccessorKind::Method,
        true,
    );

    let saver = Symbol::from(format!("_save_{}", attachment_assoc_name(attr).as_str()));
    let attach = syn(ExprNode::Send {
        recv: Some(syn(ExprNode::Send {
            recv: None,
            method: attr.clone(),
            args: vec![],
            block: None,
            parenthesized: false,
        })),
        method: Symbol::from("attach_blob"),
        args: vec![var(&local)],
        block: None,
        parenthesized: true,
    });
    let do_purge = syn(ExprNode::Send {
        recv: Some(syn(ExprNode::Send {
            recv: None,
            method: attr.clone(),
            args: vec![],
            block: None,
            parenthesized: false,
        })),
        method: Symbol::from("purge"),
        args: vec![],
        block: None,
        parenthesized: false,
    });
    super::model_to_library::push_synth_instance_method(
        methods,
        model,
        saver.clone(),
        Vec::new(),
        syn(ExprNode::Seq {
            exprs: vec![
                syn(ExprNode::Assign {
                    target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: cached.clone() },
                    value: ivar(&cache),
                }),
                syn(ExprNode::If {
                    cond: syn(ExprNode::Send {
                        recv: Some(syn(ExprNode::Send {
                            recv: Some(var(&cached)),
                            method: Symbol::from("nil?"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        })),
                        method: Symbol::from("!"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    }),
                    then_branch: syn(ExprNode::Seq {
                        exprs: vec![
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: staged.clone() },
                                value: syn(ExprNode::Send {
                                    recv: Some(var(&cached)),
                                    method: Symbol::from("take_staged"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                }),
                            }),
                            syn(ExprNode::If {
                                cond: syn(ExprNode::Send {
                                    recv: Some(syn(ExprNode::Send {
                                        recv: Some(var(&staged)),
                                        method: Symbol::from("nil?"),
                                        args: vec![],
                                        block: None,
                                        parenthesized: false,
                                    })),
                                    method: Symbol::from("!"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                }),
                                then_branch: syn(ExprNode::Seq {
                                    exprs: vec![
                                        syn(ExprNode::Assign {
                                            target: crate::expr::LValue::Ivar { name: pending.clone() },
                                            value: var(&staged),
                                        }),
                                        syn(ExprNode::Assign {
                                            target: crate::expr::LValue::Ivar { name: purge.clone() },
                                            value: bool_lit(false),
                                        }),
                                    ],
                                }),
                                else_branch: nil_lit(),
                            }),
                            syn(ExprNode::If {
                                cond: syn(ExprNode::Send {
                                    recv: Some(var(&cached)),
                                    method: Symbol::from("take_replaced"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                }),
                                then_branch: syn(ExprNode::Assign {
                                    target: crate::expr::LValue::Ivar { name: purge.clone() },
                                    value: bool_lit(false),
                                }),
                                else_branch: nil_lit(),
                            }),
                        ],
                    }),
                    else_branch: nil_lit(),
                }),
                syn(ExprNode::If {
                    cond: ivar(&purge),
                    then_branch: syn(ExprNode::Seq {
                        exprs: vec![
                            do_purge,
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Ivar { name: purge.clone() },
                                value: bool_lit(false),
                            }),
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Ivar { name: pending.clone() },
                                value: nil_lit(),
                            }),
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Ivar { name: cache.clone() },
                                value: nil_lit(),
                            }),
                        ],
                    }),
                    else_branch: syn(ExprNode::Seq {
                        exprs: vec![
                            syn(ExprNode::Assign {
                                target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: local.clone() },
                                value: ivar(&pending),
                            }),
                            syn(ExprNode::If {
                                cond: syn(ExprNode::Send {
                                    recv: Some(var(&local)),
                                    method: Symbol::from("nil?"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                }),
                                then_branch: nil_lit(),
                                else_branch: syn(ExprNode::Seq {
                                    exprs: vec![
                                        syn(ExprNode::Assign {
                                            target: crate::expr::LValue::Ivar { name: pending.clone() },
                                            value: nil_lit(),
                                        }),
                                        attach,
                                    ],
                                }),
                            }),
                        ],
                    }),
                }),
            ],
        }),
        Some(super::model_to_library::fn_sig(vec![], Ty::Nil)),
        AccessorKind::Method,
        true,
    );
    super::model_to_library::markers::fold_into_or_push(
        methods,
        model,
        "after_save",
        syn(ExprNode::Send {
            recv: None,
            method: saver,
            args: vec![],
            block: None,
            parenthesized: false,
        }),
    );
}

/// Rails' name for the attachment association behind `has_one_attached
/// :<attr>`: `<attr>_attachment`. It is the spec `with_attached_<attr>`
/// preloads and the arm `_preload_dispatch` answers, so an app that
/// writes Rails' own `includes(logo_attachment: :blob)` lands on the
/// same loader.
pub fn attachment_assoc_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("{}_attachment", attr.as_str()))
}

/// Rails' name behind `has_many_attached :<attr>`: `<attr>_attachments`.
pub fn many_attachments_assoc_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("{}_attachments", attr.as_str()))
}

/// `<attr>_attachments_loaded?` — the flat loaded flag of a
/// `has_many_attached :<attr>`.
pub fn many_attachments_loaded_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("{}_loaded?", many_attachments_assoc_name(attr).as_str()))
}

/// `_preload_<attr>_attachment` — the setter the batch loader calls.
pub fn preload_setter_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("_preload_{}", attachment_assoc_name(attr).as_str()))
}

/// `_preload_<attr>_attachments` — Many form of the batch-loader setter.
pub fn many_preload_setter_name(attr: &Symbol) -> Symbol {
    Symbol::from(format!("_preload_{}", many_attachments_assoc_name(attr).as_str()))
}

/// ```ruby
/// def uploads
///   cached = @uploads_cache
///   return cached if !cached.nil? && cached.record_id == @id
///   fresh = ActiveStorage::AttachedMany.new("Doc", @id, "uploads")
///   @uploads_cache = fresh
///   fresh
/// end
///
/// def _preload_uploads_attachments(att)
///   @uploads_cache = att
///   nil
/// end
/// ```
///
/// Always a non-nil Many proxy — same never-nil contract as
/// `has_one_attached`, so `uploads.attach` / `uploads.attachments.last`
/// do not need a nil guard.
fn push_many_reader(methods: &mut Vec<MethodDef>, model: &Model, attr: &Symbol) {
    if super::model_to_library::model_defines_instance_method(model, attr)
        || methods
            .iter()
            .any(|m| m.name == *attr && m.receiver == MethodReceiver::Instance)
    {
        return;
    }
    let syn = |node: ExprNode| Expr::new(Span::synthetic(), node);
    let str_lit = |v: &str| syn(ExprNode::Lit { value: Literal::Str { value: v.to_string() } });
    let cache = Symbol::from(format!("{}_cache", attr.as_str()));
    let cached = Symbol::from("cached");
    let fresh = Symbol::from("fresh");
    let var = |name: &Symbol| syn(ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    let construct = syn(ExprNode::Send {
        recv: Some(syn(ExprNode::Const {
            path: attached_many_class().0.as_str().split("::").map(Symbol::from).collect(),
        })),
        method: Symbol::from("new"),
        args: vec![
            str_lit(model.name.0.as_str()),
            syn(ExprNode::Ivar { name: Symbol::from("id") }),
            str_lit(attr.as_str()),
        ],
        block: None,
        parenthesized: true,
    });
    let body = syn(ExprNode::Seq {
        exprs: vec![
            syn(ExprNode::Assign {
                target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: cached.clone() },
                value: syn(ExprNode::Ivar { name: cache.clone() }),
            }),
            syn(ExprNode::If {
                cond: syn(ExprNode::Send {
                    recv: Some(syn(ExprNode::Send {
                        recv: Some(var(&cached)),
                        method: Symbol::from("nil?"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    })),
                    method: Symbol::from("!"),
                    args: vec![],
                    block: None,
                    parenthesized: false,
                }),
                then_branch: reuse_when_same_record(var(&cached)),
                else_branch: syn(ExprNode::Lit { value: Literal::Nil }),
            }),
            syn(ExprNode::Assign {
                target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: fresh.clone() },
                value: construct,
            }),
            syn(ExprNode::Assign {
                target: crate::expr::LValue::Ivar { name: cache.clone() },
                value: var(&fresh),
            }),
            var(&fresh),
        ],
    });
    let many_ty = Ty::Class { id: attached_many_class(), args: vec![].into() };
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: attr.clone(),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(super::model_to_library::fn_sig(vec![], many_ty.clone())),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });

    let att = Symbol::from("att");
    let var_att = |name: &Symbol| syn(ExprNode::Var { id: crate::ident::VarId(0), name: name.clone() });
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: many_preload_setter_name(attr),
        receiver: MethodReceiver::Instance,
        params: vec![crate::dialect::Param::positional(att.clone())],
        body: syn(ExprNode::Seq {
            exprs: vec![
                syn(ExprNode::Assign {
                    target: crate::expr::LValue::Ivar { name: cache.clone() },
                    value: var_att(&att),
                }),
                syn(ExprNode::Lit { value: Literal::Nil }),
            ],
        }),
        signature: Some(super::model_to_library::fn_sig(vec![(att, many_ty.clone())], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    });

    // Rails' `has_many :<attr>_attachments` reader (e.g.
    // `ActionText::RichText#embeds_attachments` or `doc.uploads_attachments`).
    // Delegates to the memoized `ActiveStorage::AttachedMany` proxy so
    // `.loaded?`, `.includes(:blob)`, and Enumerable reads observe the
    // batch-preloaded rows installed by `_preload_<attr>_attachments`.
    let attachments_name = many_attachments_assoc_name(attr);
    if !super::model_to_library::model_defines_instance_method(model, &attachments_name)
        && !methods
            .iter()
            .any(|m| m.name == attachments_name && m.receiver == MethodReceiver::Instance)
    {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: attachments_name,
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: syn(ExprNode::Send {
                recv: Some(syn(ExprNode::SelfRef)),
                method: attr.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            }),
            signature: Some(super::model_to_library::fn_sig(vec![], many_ty)),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }

    // `def <attr>_attachments_loaded?` — flat predicate `lower::assoc_loaded`
    // rewrites `association(:<attr>_attachments).loaded?` onto.
    let loaded_name = many_attachments_loaded_name(attr);
    if !super::model_to_library::model_defines_instance_method(model, &loaded_name)
        && !methods
            .iter()
            .any(|m| m.name == loaded_name && m.receiver == MethodReceiver::Instance)
    {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: loaded_name,
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: syn(ExprNode::Seq {
                exprs: vec![
                    syn(ExprNode::Assign {
                        target: crate::expr::LValue::Var {
                            id: crate::ident::VarId(0),
                            name: cached.clone(),
                        },
                        value: syn(ExprNode::Ivar { name: cache }),
                    }),
                    syn(ExprNode::If {
                        cond: syn(ExprNode::Send {
                            recv: Some(syn(ExprNode::Send {
                                recv: Some(var(&cached)),
                                method: Symbol::from("nil?"),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            })),
                            method: Symbol::from("!"),
                            args: vec![],
                            block: None,
                            parenthesized: false,
                        }),
                        then_branch: syn(ExprNode::If {
                            cond: syn(ExprNode::Send {
                                recv: Some(syn(ExprNode::Send {
                                    recv: Some(var(&cached)),
                                    method: Symbol::from("record_id"),
                                    args: vec![],
                                    block: None,
                                    parenthesized: false,
                                })),
                                method: Symbol::from("=="),
                                args: vec![syn(ExprNode::Ivar { name: Symbol::from("id") })],
                                block: None,
                                parenthesized: false,
                            }),
                            then_branch: syn(ExprNode::Send {
                                recv: Some(var(&cached)),
                                method: Symbol::from("loaded?"),
                                args: vec![],
                                block: None,
                                parenthesized: false,
                            }),
                            else_branch: syn(ExprNode::Lit {
                                value: Literal::Bool { value: false },
                            }),
                        }),
                        else_branch: syn(ExprNode::Lit {
                            value: Literal::Bool { value: false },
                        }),
                    }),
                ],
            }),
            signature: Some(super::model_to_library::fn_sig(vec![], Ty::Bool)),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
}

// ── the preload scope ──────────────────────────────────────────

/// The scope Rails' macro declares beside the attachment:
/// `with_attached_<attr>`.
///
/// Shared by the analyzer (which registers it as a relation-returning
/// class method so call sites type) and the ruby emit seam (which gives
/// it a body), so the two cannot disagree about which names exist —
/// the same split `rich_text::preload_scope_names` uses, and for the
/// same reason.
pub fn preload_scope_names(model: &Model) -> Vec<Symbol> {
    preload_scopes(model).into_iter().map(|(scope, _assoc)| scope).collect()
}

/// Each preload scope with the association it preloads:
/// `(with_attached_logo, logo_attachment)` /
/// `(with_attached_uploads, uploads_attachments)`. The emitter's
/// relation delegate and the class-side body both read this, so they
/// cannot disagree about what the scope does.
pub fn preload_scopes(model: &Model) -> Vec<(Symbol, Symbol)> {
    let mut out: Vec<(Symbol, Symbol)> = attached_attrs(model)
        .into_iter()
        .map(|(_span, attr)| {
            (
                Symbol::from(format!("with_attached_{}", attr.as_str())),
                attachment_assoc_name(&attr),
            )
        })
        .collect();
    out.extend(many_attached_attrs(model).into_iter().map(|(_span, attr)| {
        (
            Symbol::from(format!("with_attached_{}", attr.as_str())),
            many_attachments_assoc_name(&attr),
        )
    }));
    out
}

/// Give the preload scope a body: `def self.with_attached_avatar(__rel
/// = ActiveRecord::Relation.new(self)) = __rel.preload(:avatar_attachment)`.
///
/// In Rails this is `includes(<attr>_attachment: :blob)` — a query-plan
/// hint that changes how many round trips a page costs and nothing
/// about which rows come back. It used to be IDENTITY here, because the
/// reader queried per record at ask time and the hint had nothing to
/// attach to; that was an N+1 stated rather than hidden, and on
/// campfire's room page it was 80 of 233 round trips. The reader
/// memoizes now (`push_reader`) and `_preload_dispatch` carries an arm
/// for `<attr>_attachment` (`emit::ruby::library::preload_targets`),
/// so the relation's `to_a` batches every record's attachment row into
/// one query and installs a row-bearing proxy on each record. Leaving
/// the method undefined was never an option: campfire's
/// `Message.with_attached_attachment` is inside the scope chain
/// `rooms#show` renders from, so a NameError there is every room page.
///
/// Ruby-family only, for the same reason `push_scope_methods` is:
/// `ActiveRecord::Relation` is a CRuby/JRuby runtime class.
pub(crate) fn push_preload_scope_methods(methods: &mut Vec<MethodDef>, model: &Model) {
    let rel = Symbol::from("__rel");
    for (name, assoc) in preload_scopes(model) {
        if methods
            .iter()
            .any(|m| m.receiver == MethodReceiver::Class && m.name == name)
        {
            continue;
        }
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name,
            receiver: MethodReceiver::Class,
            params: vec![crate::dialect::Param::with_default(
                rel.clone(),
                super::model_to_library::relation_new_self(),
            )],
            body: Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Var { id: crate::ident::VarId(0), name: rel.clone() },
                    )),
                    method: Symbol::from("preload"),
                    args: vec![Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit { value: Literal::Sym { value: assoc.clone() } },
                    )],
                    block: None,
                    parenthesized: true,
                },
            ),
            // No signature — see the note on the rich-text twin: a
            // `Ty::Relation` in a signature is a relation REACHING EMIT,
            // which every emitter reports as unsupported. The analyzer's
            // own registration types the CALL SITE, which is the half
            // that matters.
            signature: None,
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::Model;
    use std::path::PathBuf;

    fn parse_stmt(src: &str) -> Expr {
        let parsed = ruby_prism::parse(src.as_bytes());
        let program = parsed.node().as_program_node().unwrap();
        let stmt = program.statements().body().iter().next().unwrap();
        crate::ingest::expr::ingest_expr(&stmt, "<test>").unwrap()
    }

    fn ingest_models(files: &[(&str, &str)]) -> Vec<Model> {
        let schema = r#"ActiveRecord::Schema.define do
  create_table "cards", force: :cascade do |t|
    t.string "name"
  end
  create_table "podcasts", force: :cascade do |t|
    t.string "name"
  end
end
"#;
        let mut entries: Vec<(PathBuf, Vec<u8>)> = vec![
            (PathBuf::from("db/schema.rb"), schema.as_bytes().to_vec()),
            (
                PathBuf::from("app/models/application_record.rb"),
                b"class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n".to_vec(),
            ),
        ];
        entries.extend(
            files
                .iter()
                .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec())),
        );
        crate::ingest::ingest_app_from_tree(entries.into_iter().collect())
            .expect("ingest")
            .models
    }

    #[test]
    fn claims_accepts_supported_variant_options_and_refuses_invalid_ones() {
        let accepted = [
            "has_one_attached :thumb do |a|\n  a.variant :card, resize_to_fill: [640, 360], format: :webp, saver: { strip: true, quality: 80 }, preprocessed: true\nend",
            "has_one_attached :thumb do |a|\n  a.variant :fit_v, resize_to_fit: [200, 100], format: :jpeg, saver: { strip: false }, preprocessed: false\nend",
            "has_one_attached :thumb do |a|\n  a.variant :lim_v, resize_to_limit: [100, 100], format: :avif, saver: { quality: 1 }\n  a.variant :q100, format: :png, saver: { quality: 100 }\n  a.variant :gif_v, format: :gif\n  a.variant :jpg_v, format: :jpg\n  a.variant :no_resize, saver: { strip: true }\nend",
        ];
        for src in accepted {
            let expr = parse_stmt(src);
            assert!(claims(&expr), "expected claims() == true for:\n{src}");
        }

        let refused = [
            // Invalid / non-allowlisted formats (including libvips option injection).
            "has_one_attached :thumb do |a|\n  a.variant :bad, format: :bmp\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, format: :WEBP\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, format: \"png[compression=0,interlace]\"\nend",
            // Conflicting resize keys.
            "has_one_attached :thumb do |a|\n  a.variant :bad, resize_to_limit: [10, 10], resize_to_fill: [10, 10]\nend",
            // Unresolved constant dimensions.
            "has_one_attached :thumb do |a|\n  a.variant :bad, resize_to_fill: UNKNOWN_SIZE\nend",
            // Wrong arity / splat dimensions.
            "has_one_attached :thumb do |a|\n  a.variant :bad, resize_to_fill: [100]\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, resize_to_fill: [*DIMS]\nend",
            // Invalid saver options.
            "has_one_attached :thumb do |a|\n  a.variant :bad, saver: {}\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, saver: { compression: 9 }\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, saver: { quality: 0 }\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, saver: { quality: 101 }\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, saver: { strip: \"yes\" }\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, saver: { strip: true, strip: false }\nend",
            // Non-boolean preprocessed.
            "has_one_attached :thumb do |a|\n  a.variant :bad, preprocessed: ->(r) { r.published? }\nend",
            "has_one_attached :thumb do |a|\n  a.variant :bad, preprocessed: :later\nend",
            // Unknown transformation key.
            "has_one_attached :thumb do |a|\n  a.variant :bad, rotate: 90\nend",
        ];
        for src in refused {
            let expr = parse_stmt(src);
            assert!(!claims(&expr), "expected claims() == false for:\n{src}");
        }
    }

    #[test]
    fn inline_transformation_refuses_preprocessed_and_lowers_fill_and_saver() {
        let mut with_pre = parse_stmt("doc.image.variant(resize_to_limit: [100, 100], preprocessed: true)");
        rewrite_inline_transformation(&mut with_pre);
        let rendered_pre = crate::emit::ruby::emit_expr(&with_pre);
        assert!(
            !rendered_pre.contains("ActiveStorage::Variation.new"),
            "inline variant(preprocessed: true) must stay unlowered:\n{rendered_pre}"
        );

        let mut with_fill = parse_stmt(
            "doc.image.variant(resize_to_fill: [100, 100], format: :webp, saver: { strip: true, quality: 80 })",
        );
        rewrite_inline_transformation(&mut with_fill);
        let rendered_fill = crate::emit::ruby::emit_expr(&with_fill);
        assert_eq!(
            rendered_fill,
            r#"doc.image.variant(ActiveStorage::Variation.new("", 100, 100, "webp", "fill", true, 80, nil))"#
        );
    }

    #[test]
    fn duplicate_variants_and_redeclared_macro_keep_last_and_match_ruby_source() {
        let models = ingest_models(&[(
            "app/models/card.rb",
            "class Card < ApplicationRecord\n\
               has_one_attached :cover do |a|\n\
                 a.variant :thumb, resize_to_limit: [10, 10]\n\
               end\n\
               has_one_attached :cover do |a|\n\
                 a.variant :thumb, resize_to_limit: [50, 50], format: :png\n\
                 a.variant :thumb, resize_to_fill: [200, 100], format: :webp, saver: { strip: false, quality: 80 }, preprocessed: true\n\
                 a.variant :simple, resize_to_limit: [80, 80]\n\
               end\n\
             end\n",
        )]);
        let m = models.iter().find(|m| m.name.0.as_str() == "Card").unwrap();
        let attr = Symbol::from("cover");
        let vars = attached_variations(m, &attr);
        assert_eq!(vars.len(), 2);
        assert_eq!(vars[0].name, "thumb");
        assert_eq!(vars[0].resize_mode, "fill");
        assert_eq!(vars[0].saver_strip, Some(false));
        assert_eq!(vars[0].saver_quality, Some(80));
        assert_eq!(vars[0].preprocessed, Some(true));
        assert_eq!(vars[1].name, "simple");
        assert_eq!(vars[1].resize_mode, "limit");

        let expr_src = crate::emit::ruby::emit_expr(&variations_expr(m, &attr));
        let ruby_src = variations_ruby_source(m, &attr);
        assert_eq!(expr_src, ruby_src);
        assert_eq!(
            ruby_src,
            r#"[ActiveStorage::Variation.new("thumb", 200, 100, "webp", "fill", false, 80, true), ActiveStorage::Variation.new("simple", 80, 80, "")]"#
        );

        // Redeclaring blockless clears earlier variants (last declaration wins).
        let cleared_models = ingest_models(&[(
            "app/models/card.rb",
            "class Card < ApplicationRecord\n\
               has_one_attached :cover do |a|\n\
                 a.variant :thumb, resize_to_limit: [10, 10]\n\
               end\n\
               has_one_attached :cover\n\
             end\n",
        )]);
        let cleared = cleared_models.iter().find(|m| m.name.0.as_str() == "Card").unwrap();
        assert!(attached_variations(cleared, &attr).is_empty());
    }

    #[test]
    fn push_attachment_reflections_merges_superclass_chain_with_child_override() {
        let app_models = ingest_models(&[
            (
                "app/models/media_item.rb",
                "class MediaItem < ApplicationRecord\n\
                   self.abstract_class = true\n\
                   has_one_attached :cover do |a|\n\
                     a.variant :thumb, resize_to_limit: [100, 100]\n\
                   end\n\
                   has_many_attached :docs\n\
                 end\n",
            ),
            (
                "app/models/podcast.rb",
                "class Podcast < MediaItem\n\
                   has_one_attached :cover do |a|\n\
                     a.variant :thumb, resize_to_fill: [300, 300], format: :webp\n\
                   end\n\
                   has_one_attached :audio\n\
                 end\n",
            ),
        ]);
        let child = app_models.iter().find(|m| m.name.0.as_str() == "Podcast").unwrap();
        let mut methods = Vec::new();
        push_attachment_reflections(&mut methods, child, &app_models);
        let body_of = |name: &str| {
            let m = methods
                .iter()
                .find(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            crate::emit::ruby::emit_expr(&m.body)
        };
        assert_eq!(body_of("_attachment_names"), "[:cover, :docs, :audio]");
        assert_eq!(
            body_of("_attachment_macros"),
            "[:has_one_attached, :has_many_attached, :has_one_attached]"
        );
        assert_eq!(
            body_of("_attachment_variations"),
            r#"[[ActiveStorage::Variation.new("thumb", 300, 300, "webp", "fill", nil, nil, nil)], [], []]"#
        );
    }
}
