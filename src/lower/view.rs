//! View-helper classifier.
//!
//! Shared recognition of the Rails view helpers that appear in
//! ERB templates: `csrf_meta_tags` / `content_for` / `link_to` /
//! `dom_id` / `stylesheet_link_tag` / etc. Every target emitter
//! consumes this — the method name + arity match happens once, in
//! one place, and each target writes a render-dispatch over
//! `ViewHelperKind` with its own string-formatting conventions.
//!
//! Scope: only the bare `Send { recv: None, block: None }` shapes
//! that appear inside `<%= ... %>` tags. Yield (`ExprNode::Yield`)
//! and `content_for || "default"` (`ExprNode::BoolOp`) are
//! different ExprNode variants and handled directly by each
//! emitter — classifying them through here would widen the API for
//! no shared logic.
//!
//! FormBuilder method calls (`form.label :title`) get a sibling
//! classifier (`classify_form_builder_method`) since they have a
//! different structural shape (recv is the form local).
//!
//! URL arguments that appear in the second position of `link_to`,
//! `button_to`, and `form_with`'s `model:` get
//! `classify_view_url_arg`. The classifier is identical across
//! targets; emission differs.

use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

/// Numeric and formatted counts keep their label, not `count.to_i`:
/// a delimited count must keep its commas. Ground ERB and app helpers
/// to the String entry point before expression types are available.
/// Rails' nil/false fallback remains outside this numeric/String seam;
/// do not synthesize Ruby `||` into targets with different truthiness.
/// Extract the explicit plural expression from the 3rd argument of
/// `pluralize(count, singular, plural)` or `pluralize(count, singular, plural: expr)`.
/// Rejects other keyword options (e.g. `locale:`), splats, and forwarding forms.
pub(crate) fn extract_pluralize_plural_arg(arg: &Expr) -> Option<&Expr> {
    match &*arg.node {
        ExprNode::Hash { entries, kwargs: true } => match entries.as_slice() {
            [(k, v)]
                if matches!(
                    &*k.node,
                    ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "plural"
                ) =>
            {
                Some(v)
            }
            _ => None,
        },
        ExprNode::Hash { .. }
        | ExprNode::KeywordSplat { .. }
        | ExprNode::ForwardKeywords
        | ExprNode::ForwardKeywordsWithPairs { .. }
        | ExprNode::Splat { .. } => None,
        _ => Some(arg),
    }
}

pub(crate) fn pluralize_call_args_valid(args: &[Expr]) -> bool {
    matches!(args.len(), 2 | 3)
        && !matches!(&*args[0].node, ExprNode::Splat { .. })
        && !matches!(&*args[1].node, ExprNode::Splat { .. })
        && (args.len() == 2 || extract_pluralize_plural_arg(&args[2]).is_some())
}

/// `naming::pluralize`, with an irregular word's capitals as Rails writes them: the first letter kept and the table's own
/// after it (`CHILD` is `Children`), where the shared one keeps as much of the word as the two forms share.
fn plural_in_case(word: &str) -> String {
    let many = crate::naming::pluralize(word);
    let (lower, lower_many) = (word.to_lowercase(), many.to_lowercase());
    let irregular = [("person", "people"), ("man", "men"), ("child", "children"), ("sex", "sexes"), ("move", "moves"), ("zombie", "zombies")];
    match irregular.iter().find(|(one, more)| lower.ends_with(one) && lower_many.ends_with(more)) {
        Some((one, more)) if word.is_ascii() => {
            let first = word.len() - one.len() + 1;
            format!("{}{}", &word[..first], &more[1..])
        }
        _ => many,
    }
}

pub(crate) fn pluralize_helper_call(count: Expr, word: Expr, plural: Option<Expr>) -> Expr {
    let span = count.span;
    // A word written out whose plural is more than an `s` is settled here: the strict targets' runtime only adds one.
    let plural = plural.or_else(|| match &*word.node {
        ExprNode::Lit { value: Literal::Str { value } } => {
            let many = plural_in_case(value);
            (many != format!("{value}s")).then(|| {
                let mut e = Expr::new(word.span, ExprNode::Lit { value: Literal::Str { value: many } });
                e.ty = Some(crate::ty::Ty::Str);
                e
            })
        }
        _ => None,
    });
    let mut label = if plural.is_some() {
        match &*count.node {
            ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } } => {
                Expr::new(span, ExprNode::Lit { value: Literal::Str { value: "0".to_string() } })
            }
            ExprNode::Lit { value: Literal::Bool { value: true } } => {
                Expr::new(span, ExprNode::Lit { value: Literal::Str { value: "true".to_string() } })
            }
            ExprNode::Lit {
                value: Literal::Int { .. }
                    | Literal::Float { .. }
                    | Literal::Str { .. }
                    | Literal::Sym { .. },
            } => Expr::new(span, ExprNode::Send {
                recv: Some(count),
                method: crate::ident::Symbol::from("to_s"),
                args: vec![],
                block: None,
                parenthesized: false,
            }),
            _ => Expr::new(span, ExprNode::Send {
                recv: Some(Expr::new(span, ExprNode::Const {
                    path: vec![crate::ident::Symbol::from("Inflector")],
                })),
                method: crate::ident::Symbol::from("pluralize_count_label"),
                args: vec![count],
                block: None,
                parenthesized: true,
            }),
        }
    } else {
        Expr::new(span, ExprNode::Send {
            recv: Some(count),
            method: crate::ident::Symbol::from("to_s"),
            args: vec![],
            block: None,
            parenthesized: false,
        })
    };
    label.ty = Some(crate::ty::Ty::Str);
    let (method, args) = match plural {
        Some(p) => ("pluralize_formatted_with", vec![label, word, p]),
        None => ("pluralize_formatted", vec![label, word]),
    };
    let mut call = Expr::new(span, ExprNode::Send {
        recv: Some(Expr::new(span, ExprNode::Const {
            path: vec![crate::ident::Symbol::from("Inflector")],
        })),
        method: crate::ident::Symbol::from(method),
        args,
        block: None,
        parenthesized: true,
    });
    call.ty = Some(crate::ty::Ty::Str);
    call
}

/// A recognized Rails view helper, keyed by Ruby method name. The
/// variant names mirror the surface method (snake_case),
/// regardless of target naming conventions. Each variant carries
/// the positional arg Exprs + optional opts hash as the raw IR —
/// emitters pull out the bits they need.
#[derive(Debug)]
pub enum ViewHelperKind<'a> {
    /// `<%= csrf_meta_tags %>` (or Rails' alias `csrf_meta_tag`) — no
    /// args.
    CsrfMetaTags,
    /// `<%= form_authenticity_token %>` — masked session CSRF token string.
    FormAuthenticityToken,
    /// `<%= csp_meta_tag %>` — no args.
    CspMetaTag,
    /// `<%= turbo_refresh_method_tag :morph %>` /
    /// `<%= turbo_refresh_scroll_tag :preserve %>` with a literal option
    /// (or none): the whole `<meta>` element, known at compile time.
    TurboRefreshTag { name: &'static str, content: &'static str },
    /// `<%= javascript_importmap_tags %>`, or with an explicit entry
    /// point (`javascript_importmap_tags "user"` — lobsters' layout).
    JavascriptImportmapTags { entry: Option<&'a Expr> },
    /// `javascript_importmap_tags "application", importmap: M.importmap`:
    /// an engine's own import map (`App::engine_importmaps`).
    EngineImportmapTags { entry: &'a Expr, module: String },
    /// `<%= turbo_stream_from "channel" %>` and the multi-streamable
    /// form campfire writes (`turbo_stream_from room, :messages`). The
    /// stream NAME is spelled by `lower::broadcasts::stream_name`,
    /// which the model-side `broadcast_*_to` lowering shares — the two
    /// sides must agree or the message goes nowhere.
    TurboStreamFrom { streamables: &'a [Expr] },
    /// `<%= dom_id(record [, prefix]) %>`.
    DomId { record: &'a Expr, prefix: Option<&'a Expr> },
    /// `render_attrs(hash)` — the attribute-hash helper the HAML and Slim
    /// compilers emit for dynamic attributes (never written in ERB).
    RenderAttrs { attrs: &'a Expr },
    /// `haml_class(static, value)` — the HAML compiler's shortcut-class
    /// merge helper (`.g{ class: k }`, see `src/haml.rs`'s `element`):
    /// `static_classes` is the folded `.class` shortcuts, `value` the
    /// hash `class:`'s own (scalar) value.
    HamlClass { static_classes: &'a Expr, value: &'a Expr },
    /// `haml_id(static, value)`: the `#id` shortcut's (`#g{ id: k }`).
    HamlId { static_id: &'a Expr, value: &'a Expr },
    /// `<%= pluralize(count, "word" [, "words"]) %>`.
    Pluralize { count: &'a Expr, word: &'a Expr, plural: Option<&'a Expr> },
    /// `<%= truncate(text [, opts]) %>`.
    Truncate { text: &'a Expr, opts: Option<&'a Expr> },
    /// `<%= escape_javascript(text) %>` / `j(text)` — Rails' `JS_ESCAPE_MAP`; the result is html-safe only when the
    /// text was, so ordinary text is HTML-escaped after.
    EscapeJavascript { text: &'a Expr },
    /// `<%= word_wrap(text [, opts]) %>` — returns ordinary text, so
    /// the lowering must escape the result before appending it.
    WordWrap { text: &'a Expr, opts: Option<&'a Expr> },
    /// `<%= simple_format(text, html_options, sanitize: false
    /// [, wrapper_tag: :div]) %>`, the one form `simple_format_form`
    /// models: the text is written as it is (Rails' `raw`), so the
    /// result is html-safe and appended unescaped.
    SimpleFormat { text: &'a Expr, html_opts: Option<&'a Expr>, wrapper_tag: Symbol },
    /// `<%= stylesheet_link_tag :name [, opts] %>`.
    StylesheetLinkTag { name: &'a Expr, opts: Option<&'a Expr> },
    /// `<%= content_tag :name, content [, opts] %>`, with no block: the
    /// escaped content's `content_tag_html`, appended as it is.
    ContentTag { name: &'a Expr, content: &'a Expr, opts: Option<&'a Expr> },
    /// `<%= content_for(:slot) %>` (getter, no body).
    ContentForGetter { slot: &'a str },
    /// `<% content_for :slot, "body" %>` (statement-form setter).
    ContentForSetter { slot: &'a str, body: &'a Expr },
    /// `<%= link_to text, url [, opts] %>`.
    LinkTo { text: &'a Expr, url: &'a Expr, opts: Option<&'a Expr> },
    /// `<%= link_to_if cond, text, url [, opts] %>` — the link when the
    /// condition holds, the escaped text alone otherwise.
    /// `link_to_unless` is the same with `negate` set: the link when the
    /// condition doesn't hold.
    LinkToIf { cond: &'a Expr, text: &'a Expr, url: &'a Expr, opts: Option<&'a Expr>, negate: bool },
    /// `<%= button_to text, target [, opts] %>`.
    ButtonTo { text: &'a Expr, target: &'a Expr, opts: Option<&'a Expr> },
}

/// A recognized `render ...` call inside an ERB view body. Each
/// variant captures the IR shape; emitters pick naming, iteration
/// syntax, and decide whether a Var/Ivar name resolves to a known
/// renderable (via `ctx.is_local`, `known_models`, etc.) at
/// emission time.
#[derive(Debug)]
pub enum RenderPartial<'a> {
    /// `render @posts` / `render posts` — iterate a named
    /// collection, calling a partial per element. `name` is the
    /// collection's surface name (used by emitters to derive the
    /// partial-fn name and any foreign-key/class lookups).
    ///
    /// `locals` is the trailing hash of `render @posts, flag: false`,
    /// which Rails passes to every element render as its locals, as an
    /// explicit `locals:` does for [`Self::CollectionNamed`]. The same
    /// holds for [`Self::Record`], [`Self::Association`] and
    /// [`Self::TypedCollection`].
    Collection { collection: &'a Expr, name: &'a str, locals: Option<&'a [(Expr, Expr)]> },
    /// `render @post` — render ONE record's partial. Rails picks
    /// between this and [`Self::Collection`] at runtime, on whether the
    /// argument answers `to_ary`; statically the discriminator is the
    /// NAME's number, which is the same rule this lowering's ivar typer
    /// (`view_to_library::ivar_ty`) already uses to decide `Array[T]`
    /// vs `T` for the very same ivar.
    ///
    /// `name` is the record local's surface name; the partial is its
    /// PLURAL directory plus its own singular (`@post` →
    /// `Views::Posts.post(post)`), mirroring Rails'
    /// `to_partial_path`. A record ivar not named after its model
    /// (`@edit_user` → `Views::EditUsers.edit_user`) resolves to the
    /// name's plural, the same convention every other name-directed
    /// consumer in this lowering follows.
    Record { record: &'a Expr, name: &'a str, locals: Option<&'a [(Expr, Expr)]> },
    /// `render @post.comments` — iterate an association method on
    /// a receiver Var/Ivar, calling a partial per element.
    Association { receiver: &'a Expr, method: &'a str, locals: Option<&'a [(Expr, Expr)]> },
    /// `render @author.posts.order(:title)` — any other call the
    /// analyzer typed as a collection of a class. No name in the
    /// expression says which partial it renders (`order` is not a
    /// model), so `partial` is the element class's `to_partial_path`
    /// (`posts/post`), as Rails picks it per record.
    TypedCollection { collection: &'a Expr, partial: String, locals: Option<&'a [(Expr, Expr)]> },
    /// `render "posts/post", post: @post` — call a named partial
    /// with the first hash entry's value as its argument. When the
    /// kwarg form carries an explicit `locals:` hash (`render partial:
    /// "stories/listdetail", locals: { story: @story, single_story:
    /// true }`), its entries ride in `locals` so the emitter can bind
    /// the record by name and thread the remaining locals into the
    /// partial's extra params; targets without that support ignore it
    /// (the historical drop-extra-entries quirk).
    Named {
        partial: &'a str,
        arg: Option<&'a Expr>,
        locals: Option<&'a [(Expr, Expr)]>,
        /// An explicit `object:`, which Rails binds under the partial's
        /// `as:` name whatever `locals:` holds.
        object: Option<&'a Expr>,
    },
    /// `render "lists/more", **more` (or `render "lists/more", a: 1, **more`) —
    /// a named partial whose locals arrive as a runtime Hash / keyword splat.
    NamedSplat {
        partial: &'a str,
        hash: &'a Expr,
    },
    /// `render partial: "stories/listdetail", collection: stories, as:
    /// :story` — the explicit-kwarg collection form: iterate `collection`,
    /// calling the explicitly-named partial per element with the element
    /// bound to the `as:` local (`as_name`; when absent the emitter
    /// derives it from the partial's base name). Distinct from
    /// `Collection` (bare `render coll`), which derives the partial name
    /// from the collection's singular.
    CollectionNamed {
        collection: &'a Expr,
        partial: &'a str,
        as_name: Option<&'a str>,
        /// An explicit `locals:` hash rides along: Rails passes it to
        /// EVERY element render alongside the element itself
        /// (`render partial: "rooms/opens/user", collection: users,
        /// locals: { room: room }`), so the partial's non-record params
        /// have to be bound per iteration like any named render's.
        locals: Option<&'a [(Expr, Expr)]>,
        /// `cached: true` — Rails' collection cache. The concatenated
        /// partials are stored under one key (each element's
        /// `cache_key_with_version`) so a warm campfire room page is
        /// one `read_str`, not 40 fragment lookups.
        cached: bool,
        /// `cached: ->(item) { key }` — Rails' collection cache with a
        /// callable key: each element's fragment is stored under the
        /// key the lambda answers, and the collection is preloaded
        /// first because the key may read associations (campfire's
        /// `message_fragment_cache_key`). Any other non-true value (a
        /// `{ key:, expires_in: }` hash) is not modeled and renders
        /// uncached.
        cached_key: Option<&'a Expr>,
    },
    /// `render partial: @above` — the partial NAME is a runtime value
    /// (an ivar/local), not a literal, so it can't be resolved to one
    /// `Views::X.method` statically. `name` is the scrutinee expression
    /// (the Var/Ivar) and `ivar` its bare name; the emitter turns this
    /// into a `case`-dispatch over the pool of name-string literals that
    /// controllers assign to `@<ivar>` (see `dynamic_partial_pools`),
    /// each arm calling the resolved partial with its threaded closure.
    DynamicNamed { name: &'a Expr, ivar: &'a str },
    /// `render layout: "rooms/layouts/new"[, locals: { … }] do … end` —
    /// the block's rendered markup becomes the layout partial's `yield`.
    ///
    /// Rails' layout partials are ordinary partials that `yield`, and the
    /// lowering already models that: a `_new.html.erb` under `layouts/`
    /// takes its body as the dir-convention record arg (`def
    /// self._new(layout, …)`) and `<%= yield %>` reads it. The only
    /// missing half was the CALL — this variant is it. `block` is the
    /// attached lambda; the emitter walks its body into a capture local
    /// and passes that as the record.
    LayoutBlock {
        layout: &'a str,
        locals: Option<&'a [(Expr, Expr)]>,
        block: &'a Expr,
    },
    /// `render template: "stories/show"` — a full ACTION VIEW rendered
    /// from another view (lobsters' new-story page previews the story).
    /// Resolves through the same `(module, stem)` key space as
    /// partials; the call passes the target's closure params only (an
    /// action view has no record arg), which the render-graph fold
    /// threads into the caller like any other edge.
    Template { name: &'a str },
}

/// Recognize a `render ...` call inside an ERB view body. Returns
/// `None` when the shape doesn't match any supported form, when
/// there's a receiver, or when a one-arg Var/Ivar doesn't name a
/// view-scope local (`is_local`).
///
/// A block is accepted for two shapes, both `LayoutBlock`, where the block
/// IS the partial's `yield`: `render layout: "…" do … end` and `render
/// "…"[, k: v] do … end`. Every other block-form render still returns
/// `None`: the block would be a Rails feature nothing here models, and
/// saying so beats guessing.
pub fn classify_render_partial<'a>(
    recv: Option<&'a Expr>,
    method: &str,
    args: &'a [Expr],
    block: Option<&'a Expr>,
    is_local: &impl Fn(&str) -> bool,
    is_options_ivar: &impl Fn(&str) -> bool,
) -> Option<RenderPartial<'a>> {
    if method != "render" || recv.is_some() {
        return None;
    }
    if let Some(block) = block {
        // `render "x"[, k: v] do … end`: Rails renders the partial with the
        // block as its `yield`, as `render layout: "x"` does. (`render
        // partial: "x", locals: … do` raises in Rails; it stays
        // unrecognized.)
        if let Some(first) = args.first()
            && let ExprNode::Lit { value: Literal::Str { value } } = &*first.node
        {
            let locals = match &args[1..] {
                [] => None,
                [h] => match &*h.node {
                    ExprNode::Hash { entries, .. } => Some(entries.as_slice()),
                    _ => return None,
                },
                _ => return None,
            };
            return Some(RenderPartial::LayoutBlock { layout: value.as_str(), locals, block });
        }
        let [arg] = args else { return None };
        let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
        return classify_render_layout(entries, block);
    }
    match args {
        [arg] => match &*arg.node {
            ExprNode::Var { name, .. } | ExprNode::Ivar { name }
                if is_local(name.as_str()) =>
            {
                // A bare `render @x` is a COLLECTION render (`@articles.each
                // { … }`) UNLESS controllers assign `@x` a partial-options
                // value (`@above = {partial: "stories/subnav"}` or the bare
                // string form) — then it's a dynamic partial whose name is
                // only known at runtime, dispatched over the assigned pool.
                if is_options_ivar(name.as_str()) {
                    Some(RenderPartial::DynamicNamed {
                        name: arg,
                        ivar: name.as_str(),
                    })
                } else if crate::naming::singularize(name.as_str()) == name.as_str() {
                    // A SINGULAR name renders one record. Rails decides
                    // this at runtime (`to_ary`); the name is what a
                    // static lowering has, and it is the same fact
                    // `ivar_ty` reads to type the ivar. Left as a
                    // Collection the emit was not merely different but
                    // BROKEN: `render @message` became
                    // `message.each { … Views::Message.message(m) }` —
                    // `each` on a record, into a module (singular
                    // `Views::Message`) that no partial ever defines.
                    Some(RenderPartial::Record {
                        record: arg,
                        name: name.as_str(),
                        locals: None,
                    })
                } else {
                    Some(RenderPartial::Collection {
                        collection: arg,
                        name: name.as_str(),
                        locals: None,
                    })
                }
            }
            ExprNode::Send {
                recv: Some(r),
                method: m,
                args: sub_args,
                ..
            } if sub_args.is_empty()
                && matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. }) =>
            {
                Some(RenderPartial::Association {
                    receiver: r,
                    method: m.as_str(),
                    locals: None,
                })
            }
            // `render "layouts/lightbox"` — a named partial with NO
            // locals. In a view a bare string is always a partial (the
            // template form is controller-side, and no controller calls
            // this classifier). The two-argument spelling below is the
            // same shape WITH locals; only the hash-less one was missing,
            // because both fixtures write `render "form", article: @a`.
            //
            // Unclassified it fell through to the generic helper
            // rewriter, which bound the bare `render` to whatever app
            // module happened to define a method by that name —
            // campfire's layout emitted
            // `Messages::AttachmentPresentation.render("layouts/lightbox")`.
            ExprNode::Lit { value: Literal::Str { value } } => Some(RenderPartial::Named {
                partial: value,
                arg: None,
                locals: None,
                object: None,
            }),
            // Explicit kwarg form: `render partial: "x/y", collection: c,
            // as: :item` / `render partial: "x/y", item: rec`.
            ExprNode::Hash { entries, .. } => classify_render_kwargs(entries),
            // `render @author.posts.order(:title)`, `render
            // @author.posts.published.limit(2)` — a chain longer than the
            // one hop `Association` reads, or a call with arguments. Left
            // unclassified, the bare `render` reached the emit and called
            // a method no view module has. Only the analyzed type knows
            // the records' class here.
            ExprNode::Send { .. } => {
                let Some(crate::ty::Ty::Class { id, .. }) =
                    arg.ty.as_ref().and_then(|ty| ty.collection_elem())
                else {
                    return None;
                };
                Some(RenderPartial::TypedCollection {
                    collection: arg,
                    partial: model_partial_path(id.0.as_str()),
                    locals: None,
                })
            }
            _ => None,
        },
        [a, b] => {
            if let ExprNode::Lit { value: Literal::Str { value: partial } } = &*a.node {
                match &*b.node {
                    ExprNode::Hash { entries, .. } => {
                        // Shorthand locals (`render "comments/comment", :comment =>
                        // c, :show_story => true`): Rails treats the whole hash as
                        // locals, so it rides in `locals` for by-name binding —
                        // record via the singular-of-dir convention, the rest at
                        // their trailing extra-param positions. Dropping the
                        // non-first entries lost /comments' show_story and /s's
                        // show_tree_lines. `arg` stays for emitters that only
                        // consume the first-entry convention.
                        let arg = entries.first().map(|(_k, v)| v);
                        return Some(RenderPartial::Named {
                            partial: partial.as_str(),
                            arg,
                            locals: Some(entries),
                            object: None,
                        });
                    }
                    ExprNode::KeywordSplat { value } => {
                        return Some(RenderPartial::NamedSplat {
                            partial: partial.as_str(),
                            hash: value,
                        });
                    }
                    _ if (b.decisions & crate::expr::ERASED_KEYWORD_SPLAT != 0)
                        || matches!(&*b.node, ExprNode::Send { method, .. } if method.as_str() == "merge") =>
                    {
                        return Some(RenderPartial::NamedSplat {
                            partial: partial.as_str(),
                            hash: b,
                        });
                    }
                    _ => return None,
                }
            }
            let ExprNode::Hash { entries, .. } = &*b.node else {
                return None;
            };
            classify_object_render_locals(a, entries, is_local, is_options_ivar)
        }
        _ => None,
    }
}

/// `render @posts, flag: false` — for any first argument but a Hash,
/// Rails renders it as `render partial: @posts, locals: { flag: false }`:
/// the object's partial, once per element for a collection, with EVERY
/// key of the hash a local (`as:` or `collection:` here are locals, not
/// options). So the first argument classifies as it does alone, and the
/// hash rides as its `locals`.
///
/// Only a literal hash with symbol keys is read. A `**opts` splat is a
/// `merge` chain, not a Hash, and never gets here. An options ivar
/// (`DynamicNamed`) stays unrecognized: Rails ignores the locals when
/// its value is a Hash and uses them when it is a String, which a static
/// lowering cannot tell apart.
fn classify_object_render_locals<'a>(
    object: &'a Expr,
    entries: &'a [(Expr, Expr)],
    is_local: &impl Fn(&str) -> bool,
    is_options_ivar: &impl Fn(&str) -> bool,
) -> Option<RenderPartial<'a>> {
    if matches!(&*object.node, ExprNode::Hash { .. })
        || !entries.iter().all(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } }))
    {
        return None;
    }
    let locals = Some(entries);
    match classify_render_partial(None, "render", std::slice::from_ref(object), None, is_local, is_options_ivar)? {
        RenderPartial::Collection { collection, name, .. } => {
            Some(RenderPartial::Collection { collection, name, locals })
        }
        RenderPartial::Record { record, name, .. } => Some(RenderPartial::Record { record, name, locals }),
        RenderPartial::Association { receiver, method, .. } => {
            Some(RenderPartial::Association { receiver, method, locals })
        }
        RenderPartial::TypedCollection { collection, partial, .. } => {
            Some(RenderPartial::TypedCollection { collection, partial, locals })
        }
        _ => None,
    }
}

/// A literal `nil` or `false`.
pub fn is_falsy_lit(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } })
}

/// A model's `to_partial_path`: its `model_name.collection` and its
/// element, `Post` → `posts/post`, `Admin::Post` → `admin/posts/post`.
fn model_partial_path(class_name: &str) -> String {
    // Not the runtime class's own name: in Rails a `has_many_attached` row is an `ActiveStorage::Attachment` (#1732).
    let class_name = if class_name == "ActiveStorage::ManyAttachment" { "ActiveStorage::Attachment" } else { class_name };
    let segs: Vec<&str> = class_name.split("::").collect();
    let (last, ns) = segs.split_last().expect("a class name");
    let mut parts: Vec<String> = ns.iter().map(|s| crate::naming::snake_case(s)).collect();
    parts.push(crate::naming::pluralize_snake(last));
    parts.push(crate::naming::snake_case(last));
    parts.join("/")
}

/// The formats a `render partial: "x", formats: [:xml, :html]` names, in
/// order. Rails looks the partial up in exactly those formats for that
/// render (`ActionView::Base#in_rendering_context`): they replace the
/// lookup's (`LookupContext#with_prepended_formats`), so neither the
/// rendering template's own format nor html follows them. A list with a
/// runtime element is not one a static lowering can read.
pub fn render_formats_option(args: &[Expr]) -> Option<Vec<&str>> {
    let [arg] = args else { return None };
    let ExprNode::Hash { entries, .. } = &*arg.node else { return None };
    let (_, value) = entries.iter().find(|(k, _)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "formats")
    })?;
    let elements = match &*value.node {
        ExprNode::Array { elements, .. } => elements.as_slice(),
        _ => std::slice::from_ref(value),
    };
    let formats = elements
        .iter()
        .map(|e| match &*e.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    (!formats.is_empty()).then_some(formats)
}

/// `render layout: "<path>"[, locals: { … }] do … end` from its kwarg
/// hash. A hash with no `layout:` key returns `None` — the block-form
/// renders this lowering does not model stay unrecognized rather than
/// being mistaken for the layout shape.
fn classify_render_layout<'a>(
    entries: &'a [(Expr, Expr)],
    block: &'a Expr,
) -> Option<RenderPartial<'a>> {
    let mut layout: Option<&str> = None;
    let mut locals: Option<&[(Expr, Expr)]> = None;
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
        match key.as_str() {
            "layout" => {
                let ExprNode::Lit { value: Literal::Str { value } } = &*v.node else {
                    // A runtime layout name has no static partial to
                    // resolve; unrecognized rather than guessed.
                    return None;
                };
                layout = Some(value.as_str());
            }
            "locals" => {
                if let ExprNode::Hash { entries: le, .. } = &*v.node {
                    locals = Some(le);
                }
            }
            _ => {}
        }
    }
    Some(RenderPartial::LayoutBlock { layout: layout?, locals, block })
}

/// Classify the explicit-kwarg render forms from the trailing kwarg
/// hash: `render partial: "x/y", collection: c, as: :item`
/// (→ `CollectionNamed`) or `render partial: "x/y", item: rec`
/// (→ `Named`, with the first non-`partial` entry as the arg). A
/// String-literal `partial:` gives `Named`/`CollectionNamed`; a bare
/// ivar/local `partial:` (no `collection:`) gives `DynamicNamed` (pool
/// dispatch); anything else returns `None`.
fn classify_render_kwargs(entries: &[(Expr, Expr)]) -> Option<RenderPartial<'_>> {
    let key_of = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let mut partial: Option<&str> = None;
    let mut template: Option<&str> = None;
    let mut dyn_partial: Option<(&Expr, &str)> = None;
    let mut collection: Option<&Expr> = None;
    let mut as_name: Option<&str> = None;
    let mut object: Option<&Expr> = None;
    let mut first_local: Option<&Expr> = None;
    let mut locals_entries: Option<&[(Expr, Expr)]> = None;
    let mut cached = false;
    let mut cached_key: Option<&Expr> = None;
    for (k, v) in entries {
        match key_of(k).as_deref() {
            Some("partial") => match &*v.node {
                ExprNode::Lit { value: Literal::Str { value } } => partial = Some(value.as_str()),
                // `render partial: @above` / `render partial: some_local` —
                // a runtime name. Captured for the DynamicNamed dispatch;
                // resolved via the controller-assignment pool at emit time.
                ExprNode::Var { name, .. } | ExprNode::Ivar { name } => {
                    dyn_partial = Some((v, name.as_str()));
                }
                _ => return None,
            },
            Some("template") => {
                if let ExprNode::Lit { value: Literal::Str { value } } = &*v.node {
                    template = Some(value.as_str());
                }
            }
            Some("collection") => collection = Some(v),
            // The record, which is also the single named-partial arg
            // below.
            Some("object") => {
                object = Some(v);
                if first_local.is_none() {
                    first_local = Some(v);
                }
            }
            // `as: :name` or `as: "name"`: Rails takes `as.to_sym`.
            Some("as") => match &*v.node {
                ExprNode::Lit { value: Literal::Sym { value } } => as_name = Some(value.as_str()),
                ExprNode::Lit { value: Literal::Str { value } } => as_name = Some(value.as_str()),
                _ => {}
            },
            // Which formats the partial is looked up in, not a local
            // (`render_formats_option`).
            Some("formats") => {}
            Some("cached") => match &*v.node {
                ExprNode::Lit { value: Literal::Bool { value: true } } => cached = true,
                ExprNode::Lambda { params, .. } if params.len() == 1 => cached_key = Some(v),
                _ => {}
            },
            // An explicit `locals: {…}` hash — keep the entries so the
            // emitter can bind record + extra locals by name.
            Some("locals") => {
                if let ExprNode::Hash { entries, .. } = &*v.node {
                    locals_entries = Some(entries);
                } else if first_local.is_none() {
                    first_local = Some(v);
                }
            }
            // A bare `name: rec` local — pass the value through as the
            // single named-partial arg (Rails passes the record under its
            // local name; positional binding handles it).
            Some(_) => {
                if first_local.is_none() {
                    first_local = Some(v);
                }
            }
            None => {}
        }
    }
    let partial = match partial {
        Some(p) => p,
        None => {
            // A full-template render (`render template: "stories/show"`).
            if let Some(name) = template {
                return Some(RenderPartial::Template { name });
            }
            // No literal partial name. A bare dynamic name (`render partial:
            // @above`, no `collection:`) resolves via the pool dispatch; a
            // dynamic collection form isn't modeled yet.
            return match (dyn_partial, collection) {
                (Some((name, ivar)), None) => Some(RenderPartial::DynamicNamed { name, ivar }),
                _ => None,
            };
        }
    };
    if let Some(collection) = collection {
        Some(RenderPartial::CollectionNamed {
            collection,
            partial,
            as_name,
            locals: locals_entries,
            cached,
            cached_key,
        })
    } else {
        Some(RenderPartial::Named {
            partial,
            arg: first_local,
            locals: locals_entries,
            object,
        })
    }
}

/// Recognize a bare `Send { recv: None, args, block: None }` as
/// a Rails view helper. Returns `None` for unrecognized method
/// names or arities that don't match any variant.
/// One recognized `turbo_stream.<action>(...)` call in a
/// `.turbo_stream.erb` template.
pub struct TurboStreamCall<'a> {
    /// `append`, `remove`, … — the `<turbo-stream action="…">` value.
    pub action: &'a str,
    /// What the action targets. A record here means "its dom_id".
    pub target: &'a Expr,
    /// True for `*_all` CSS-selector variants (`remove_all`, `replace_all`, …),
    /// which emit `targets="..."` instead of `target="..."`.
    pub targets_attr: bool,
    /// The fragment's content. `None` for `remove` / `remove_all`, which
    /// carry no `<template>`.
    pub content: Option<&'a Expr>,
}

/// Classify `turbo_stream.<action>(target[, content])`.
///
/// Unlike `classify_view_helper` this needs the RECEIVER: `turbo_stream`
/// is a builder object, not a bare helper. Only the two positional
/// spellings are recognized; the `partial:`/`collection:`/`locals:`
/// option form and the block form are left alone (they need the partial
/// machinery a `render` call site gets, and no fixture drives them yet).
pub fn classify_turbo_stream_call<'a>(
    recv: Option<&'a Expr>,
    method: &'a str,
    args: &'a [Expr],
) -> Option<TurboStreamCall<'a>> {
    let recv = recv?;
    let is_builder = match &*recv.node {
        ExprNode::Send { recv: None, method: m, args, block: None, .. } => {
            m.as_str() == "turbo_stream" && args.is_empty()
        }
        ExprNode::Var { name, .. } => name.as_str() == "turbo_stream",
        _ => false,
    };
    if !is_builder {
        return None;
    }
    let (action, targets_attr) = match method {
        "append" | "prepend" | "replace" | "update" | "remove" | "before" | "after" => (method, false),
        "append_all" => ("append", true),
        "prepend_all" => ("prepend", true),
        "replace_all" => ("replace", true),
        "update_all" => ("update", true),
        "remove_all" => ("remove", true),
        "before_all" => ("before", true),
        "after_all" => ("after", true),
        _ => return None,
    };
    match args {
        // `turbo_stream.remove @message` / `turbo_stream.remove_all ".flash"` — target(s) only, no template.
        [target] if action == "remove" => Some(TurboStreamCall {
            action: "remove",
            target,
            targets_attr,
            content: None,
        }),
        // `turbo_stream.append dom_id(...), @message`. A Hash second
        // argument is the option form (`partial:`/`collection:`), which
        // this doesn't handle.
        [target, content] if !matches!(&*content.node, ExprNode::Hash { .. }) => {
            Some(TurboStreamCall { action, target, targets_attr, content: Some(content) })
        }
        _ => None,
    }
}

/// The arguments of a `simple_format` call the lowering models.
pub struct SimpleFormatForm<'a> {
    pub text: &'a Expr,
    /// `None` for no html options or a literal `{}`.
    pub html_opts: Option<&'a Expr>,
    pub wrapper_tag: Symbol,
}

const SIMPLE_FORMAT_SANITIZES: &str = "Rails runs the HTML sanitizer over the text (the default `sanitize: true`), which is not modeled; pass `sanitize: false` for text that is already safe";
const SIMPLE_FORMAT_NOT_MODELED: &str = "its arguments are not a text, html options and a literal options hash with `sanitize: false` and an optional literal `wrapper_tag:`";

/// `simple_format(text, html_options, options)` with `sanitize: false`
/// (or `nil`) in a literal options hash, or why the call is left as it
/// is: the default runs Rails' HTML sanitizer, which removes tags and
/// re-serializes entities, so even an escaped text isn't the
/// unsanitized form's output (`analyze::diagnostics` refuses the call
/// with the reason). `wrapper_tag:` is a literal Symbol or String;
/// `sanitize_options:` and any other key are left as written.
pub fn simple_format_form(args: &[Expr]) -> Result<SimpleFormatForm<'_>, &'static str> {
    let opaque = |a: &Expr| {
        matches!(
            &*a.node,
            ExprNode::Splat { .. }
                | ExprNode::KeywordSplat { .. }
                | ExprNode::ForwardArgs
                | ExprNode::ForwardKeywords
                | ExprNode::ForwardKeywordsWithPairs { .. }
        )
    };
    fn hash_entries(a: &Expr) -> Option<&Vec<(Expr, Expr)>> {
        match &*a.node {
            ExprNode::Hash { entries, .. } => Some(entries),
            _ => None,
        }
    }
    if args.iter().any(opaque)
        || args.iter().filter_map(hash_entries).any(|es| es.iter().any(|(k, v)| opaque(k) || opaque(v)))
    {
        return Err(SIMPLE_FORMAT_NOT_MODELED);
    }
    let [text, html_opts, options] = args else {
        return match args.len() {
            1 | 2 => Err(SIMPLE_FORMAT_SANITIZES),
            _ => Err(SIMPLE_FORMAT_NOT_MODELED),
        };
    };
    let Some(options) = hash_entries(options) else { return Err(SIMPLE_FORMAT_NOT_MODELED) };
    let key = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let mut sanitize_off = false;
    let mut wrapper_tag = Symbol::from("p");
    for (k, v) in options {
        match key(k).as_deref() {
            Some("sanitize") => match &*v.node {
                ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil } => sanitize_off = true,
                _ => return Err(SIMPLE_FORMAT_SANITIZES),
            },
            Some("wrapper_tag") => match &*v.node {
                ExprNode::Lit { value: Literal::Sym { value } } => wrapper_tag = value.clone(),
                ExprNode::Lit { value: Literal::Str { value } } => wrapper_tag = Symbol::from(value.as_str()),
                _ => return Err(SIMPLE_FORMAT_NOT_MODELED),
            },
            _ => return Err(SIMPLE_FORMAT_NOT_MODELED),
        }
    }
    if !sanitize_off {
        return Err(SIMPLE_FORMAT_SANITIZES);
    }
    let html_opts = match &*html_opts.node {
        ExprNode::Hash { entries, .. } if entries.is_empty() => None,
        ExprNode::Hash { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Send { .. } => Some(html_opts),
        _ => return Err(SIMPLE_FORMAT_NOT_MODELED),
    };
    Ok(SimpleFormatForm { text, html_opts, wrapper_tag })
}

/// turbo-rails 2.0.23 `Turbo::DriveHelper`:
///
/// ```ruby
/// def turbo_refresh_method_tag(method = :replace)
///   raise ArgumentError, "Invalid refresh option '#{method}'" unless method.to_sym.in?(%i[ replace morph ])
///   tag.meta(name: "turbo-refresh-method", content: method)
/// end
/// ```
///
/// and `turbo_refresh_scroll_tag(scroll = :reset)` the same over
/// `%i[ reset preserve ]` and `turbo-refresh-scroll`. A literal option
/// folds to the element: the `<meta>` name and its content. Any other
/// form is refused with the reason (`analyze::diagnostics` reports it):
/// an option outside the allowed pair is Rails' `ArgumentError`, and a
/// non-literal is a value only the request knows, so neither has a
/// lowering and no runtime defines the bare call.
pub fn turbo_refresh_tag_form(method: &str, args: &[Expr]) -> Result<(&'static str, &'static str), &'static str> {
    let (name, default, allowed): (&'static str, &'static str, [&'static str; 2]) = match method {
        "turbo_refresh_method_tag" => ("turbo-refresh-method", "replace", ["replace", "morph"]),
        _ => ("turbo-refresh-scroll", "reset", ["reset", "preserve"]),
    };
    let given = match args {
        [] => default.to_string(),
        [arg] => match &*arg.node {
            ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str().to_string(),
            ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.clone(),
            _ => return Err("its option is not a literal Symbol or String, which the lowering needs to write the element"),
        },
        _ => return Err("it takes at most one option"),
    };
    let content = allowed
        .into_iter()
        .find(|a| *a == given)
        .ok_or("its option is not one turbo-rails accepts, so Rails raises ArgumentError at render")?;
    Ok((name, content))
}

pub fn classify_view_helper<'a>(
    method: &str,
    args: &'a [Expr],
) -> Option<ViewHelperKind<'a>> {
    match (method, args.len()) {
        ("csrf_meta_tags" | "csrf_meta_tag", 0) => Some(ViewHelperKind::CsrfMetaTags),
        ("form_authenticity_token", 0) => Some(ViewHelperKind::FormAuthenticityToken),
        ("csp_meta_tag", 0) => Some(ViewHelperKind::CspMetaTag),
        ("turbo_refresh_method_tag" | "turbo_refresh_scroll_tag", _) => turbo_refresh_tag_form(method, args)
            .ok()
            .map(|(name, content)| ViewHelperKind::TurboRefreshTag { name, content }),
        ("javascript_importmap_tags", 0) => {
            Some(ViewHelperKind::JavascriptImportmapTags { entry: None })
        }
        ("javascript_importmap_tags", 1) => {
            Some(ViewHelperKind::JavascriptImportmapTags { entry: Some(&args[0]) })
        }
        ("javascript_importmap_tags", 2) => {
            let ExprNode::Hash { entries, .. } = &*args[1].node else { return None };
            let [(key, value)] = entries.as_slice() else { return None };
            let is_importmap_key = matches!(&*key.node, ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == "importmap");
            let ExprNode::Send { recv: Some(recv), method, args: margs, block: None, .. } = &*value.node else { return None };
            let ExprNode::Const { path } = &*recv.node else { return None };
            (is_importmap_key && method.as_str() == "importmap" && margs.is_empty()).then(|| ViewHelperKind::EngineImportmapTags {
                entry: &args[0],
                module: path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::"),
            })
        }
        ("turbo_stream_from", n) if n >= 1 => {
            Some(ViewHelperKind::TurboStreamFrom { streamables: args })
        }
        ("render_attrs", 1) => Some(ViewHelperKind::RenderAttrs { attrs: &args[0] }),
        ("haml_class", 2) => Some(ViewHelperKind::HamlClass {
            static_classes: &args[0],
            value: &args[1],
        }),
        ("haml_id", 2) => Some(ViewHelperKind::HamlId { static_id: &args[0], value: &args[1] }),
        ("dom_id", 1) => Some(ViewHelperKind::DomId {
            record: &args[0],
            prefix: None,
        }),
        ("dom_id", 2) => Some(ViewHelperKind::DomId {
            record: &args[0],
            prefix: Some(&args[1]),
        }),
        ("pluralize", 2) if pluralize_call_args_valid(args) => Some(ViewHelperKind::Pluralize {
            count: &args[0],
            word: &args[1],
            plural: None,
        }),
        ("pluralize", 3) if pluralize_call_args_valid(args) => {
            Some(ViewHelperKind::Pluralize {
                count: &args[0],
                word: &args[1],
                plural: extract_pluralize_plural_arg(&args[2]),
            })
        }
        ("escape_javascript" | "j", 1) => Some(ViewHelperKind::EscapeJavascript { text: &args[0] }),
        ("truncate", 1) => Some(ViewHelperKind::Truncate {
            text: &args[0],
            opts: None,
        }),
        ("truncate", 2) => Some(ViewHelperKind::Truncate {
            text: &args[0],
            opts: Some(&args[1]),
        }),
        ("simple_format", _) => simple_format_form(args).ok().map(|f| ViewHelperKind::SimpleFormat {
            text: f.text,
            html_opts: f.html_opts,
            wrapper_tag: f.wrapper_tag,
        }),
        ("word_wrap", 1) => Some(ViewHelperKind::WordWrap {
            text: &args[0],
            opts: None,
        }),
        ("word_wrap", 2) => Some(ViewHelperKind::WordWrap {
            text: &args[0],
            opts: Some(&args[1]),
        }),
        ("stylesheet_link_tag", 1) => Some(ViewHelperKind::StylesheetLinkTag {
            name: &args[0],
            opts: None,
        }),
        ("stylesheet_link_tag", 2) => Some(ViewHelperKind::StylesheetLinkTag {
            name: &args[0],
            opts: Some(&args[1]),
        }),
        // A Hash second argument with no third is Rails' content (it
        // renders the Hash's `to_s`), not options: left to the generic path.
        ("content_tag", 2) if !matches!(&*args[1].node, ExprNode::Hash { .. }) => {
            Some(ViewHelperKind::ContentTag { name: &args[0], content: &args[1], opts: None })
        }
        // The options as a Hash literal, or a value typed as a Hash (an
        // `attrs` local), which the runtime takes the same way.
        ("content_tag", 3)
            if matches!(&*args[2].node, ExprNode::Hash { .. }) || matches!(args[2].ty, Some(crate::ty::Ty::Hash { .. })) =>
        {
            Some(ViewHelperKind::ContentTag { name: &args[0], content: &args[1], opts: Some(&args[2]) })
        }
        ("content_for", 1) => {
            let slot = extract_sym_or_str(&args[0])?;
            Some(ViewHelperKind::ContentForGetter { slot })
        }
        // No content reads the slot, as Rails' `content_for` does when
        // its content is nil or false.
        ("content_for", 2) if is_falsy_lit(&args[1]) => {
            let slot = extract_sym_or_str(&args[0])?;
            Some(ViewHelperKind::ContentForGetter { slot })
        }
        ("content_for" | "provide", 2) => {
            let slot = extract_sym_or_str(&args[0])?;
            Some(ViewHelperKind::ContentForSetter {
                slot,
                body: &args[1],
            })
        }
        ("link_to", 2) if !args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. })) => Some(ViewHelperKind::LinkTo {
            text: &args[0],
            url: &args[1],
            opts: None,
        }),
        ("link_to", 3) if !args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. })) => Some(ViewHelperKind::LinkTo {
            text: &args[0],
            url: &args[1],
            opts: Some(&args[2]),
        }),
        ("link_to_if" | "link_to_unless", 3) => Some(ViewHelperKind::LinkToIf {
            cond: &args[0],
            text: &args[1],
            url: &args[2],
            opts: None,
            negate: method == "link_to_unless",
        }),
        ("link_to_if" | "link_to_unless", 4) => Some(ViewHelperKind::LinkToIf {
            cond: &args[0],
            text: &args[1],
            url: &args[2],
            opts: Some(&args[3]),
            negate: method == "link_to_unless",
        }),
        ("button_to", 2) => Some(ViewHelperKind::ButtonTo {
            text: &args[0],
            target: &args[1],
            opts: None,
        }),
        ("button_to", 3) => Some(ViewHelperKind::ButtonTo {
            text: &args[0],
            target: &args[1],
            opts: Some(&args[2]),
        }),
        _ => None,
    }
}

/// Pull out a `:sym` or `"str"` literal's value as a `&str`. Used
/// by the `content_for` slot-name extraction.
pub(crate) fn extract_sym_or_str(e: &Expr) -> Option<&str> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.as_str()),
        _ => None,
    }
}

// ── FormBuilder method classifier ──────────────────────────────

/// A FormBuilder method call (`form.label`, `form.text_field`,
/// `form.text_area`, `form.submit`). The recognized method set is
/// the scaffold-relevant subset; emitters lower these to their
/// target's FormBuilder API (camelCased in TS, snake_case in rust
/// + python, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormBuilderMethod {
    Label,
    TextField,
    TextArea,
    Submit,
    PasswordField,
    HiddenField,
    CheckBox,
    RadioButton,
    Select,
    /// `collection_select(field, collection, value_method, text_method,
    /// options, html_options)`: `Tags::CollectionSelect`, a `select`
    /// whose options are `options_from_collection_for_select` over the
    /// collection, selected by the record's value (or `selected:`).
    CollectionSelect,
    /// `grouped_collection_select(field, collection, group_method, group_label_method, value_method, text_method,
    /// options, html_options)`: the same, each element of the collection an `<optgroup>` of its own options.
    GroupedCollectionSelect,
    /// `collection_check_boxes(field, collection, value_method,
    /// text_method)`, with or without a block: `Tags::CollectionCheckBoxes`.
    /// The forms it lowers are `collection_check_boxes_refusal`'s.
    CollectionCheckBoxes,
    Button,
    UrlField,
    EmailField,
    /// `number_field` / `range_field` / `search_field` /
    /// `telephone_field` (alias `phone_field`): Rails' `Tags::TextField`
    /// subclasses, the same `<input>` under another `type`. The options
    /// their `render` rewrites (`in:`/`within:` → `min`/`max`;
    /// `autosave:`/`onsearch:`) are refused at analyze
    /// (`unlowered_form_builder_calls`).
    NumberField,
    RangeField,
    SearchField,
    TelephoneField,
    /// `color_field`: `Tags::ColorField`, whose `render` always writes a
    /// value — an explicit `value:`, else the record's when it holds a
    /// `#rrggbb`, else `#000000`.
    ColorField,
    /// `datetime_local_field`: `Tags::DatetimeLocalField`, whose `render`
    /// formats a time as `%Y-%m-%dT%T`. A datetime or date column's value
    /// is formatted; the calls whose value the lowering can't format are
    /// refused at analyze (`unlowered_form_builder_calls`).
    DatetimeLocalField,
    /// `date_field`, `month_field`, `week_field`, `time_field`: the other `Tags::DatetimeField`s, each its own format of the
    /// same values under the same refusals (`temporal_kind`).
    DateField,
    MonthField,
    WeekField,
    TimeField,
    /// `time_select`: `Tags::TimeSelect`, the date as three hidden fields, then the hour and minute selects
    /// (`ViewHelpers.time_select_html`). The forms it lowers are `time_select_refusal`'s.
    TimeSelect,
    FileField,
    RichTextArea,
    /// `form.fields_for :settings, obj do |nested| … end` — Rails'
    /// nested object-name scope. Unlike every sibling it renders no
    /// markup of its own: it BINDS a second builder whose object name
    /// is `parent[nested]` and whose fields render inside the parent
    /// form. Block form only (see the blockless arm in form_builder.rs).
    FieldsFor,
}

/// Method name for a view template stem. A digit-leading stem
/// (`about/404.html.erb`) can't name a Ruby/most-target method — prefix
/// `_` (`Views::About._404`). A `new` stem (stories/new.html.erb →
/// `Views::Stories.new`) collides with the CONSTRUCTOR under spinel
/// AOT — callers get instantiation semantics and the argument
/// unification poisons every downstream param type (stories/show's
/// `comments` param unified to Proc) — so it gets the same prefix.
/// Def site (view_to_library), render call sites (controller
/// rewrites), and the partial/template dispatch arms share this so
/// they can't drift.
/// Formats whose templates render through the ERB view path.
///
/// `html` is the default. `turbo_stream` joins it because a Turbo form
/// submission negotiates `text/vnd.turbo-stream.html` and Rails renders
/// `<action>.turbo_stream.erb` for it — same ERB, different response
/// format. The `.text.erb` mailer variants stay out (analysis-only):
/// nothing dispatches to them yet.
pub fn renders_through_view_path(format: &str) -> bool {
    // `svg` joins them: campfire renders a user's initials as an SVG
    // avatar (`users/avatars/show.svg.erb`). The stem-collision worry
    // that kept non-html ERB out is answered the same way — the lowered
    // method carries the format suffix (`show_svg`) via
    // `view_method_name_for`, so it sits BESIDE `show`.
    //
    // Paired with the ingest gate in `ingest::app`'s `walk_erb`: one
    // decides whether the template is READ, this one whether it is
    // EMITTED, and a format listed in only one of them is silently
    // dropped somewhere in between.
    // `rss` / `atom` / `xml`: feed templates (lobsters' `home/stories
    // .rss.builder`), `<action>_rss` beside the html view. `xls` joins
    // them: same Builder XML markup, an `.xls` extension so Excel opens
    // the SpreadsheetML it produces.
    // `json` / `js`: TEXT templates in those formats — campfire's PWA
    // `manifest.json.erb` and its raw `service_worker.js` — as
    // `<action>_json` / `<action>_js`. A jbuilder template is json too,
    // but it is DSL, not text: `lowers_through_view_path` keeps it out.
    // `pdf` / `csv` / `txt`: also TEXT templates in those formats — a
    // PDF-renderer's HTML input, a `CSV.generate` body, a mailer's
    // plaintext part — as `<action>_pdf` / `<action>_csv` /
    // `<action>_txt`. Paired with the ingest gate in `ingest::app`'s
    // `walk_erb` the same way `svg`/`json` are: a format admitted only
    // here or only there is silently dropped in between.
    // `css`: joins them the same way — a CSS responder with no html
    // sibling (Mastodon's `custom_css#show`), as `<action>_css`.
    // `text`: a mailer's plain-text part and its layout, as
    // `<action>_text`, which `lower::mailer_templates` renders.
    matches!(
        format,
        "html" | "turbo_stream" | "svg" | "rss" | "atom" | "xml" | "xls" | "json" | "js" | "pdf"
            | "csv" | "txt" | "css" | "md" | "text"
    )
}

/// Does this view lower to a view-path class? The one filter every
/// emitter pairs its lowered classes with — `lower_views_to_library_
/// classes` builds them from exactly this set, so a caller zipping
/// views against classes must use it too.
pub fn lowers_through_view_path(v: &crate::dialect::View) -> bool {
    !v.analysis_only && !v.jbuilder && renders_through_view_path(v.format.as_str())
}

/// A view's output file stem: its name, format-qualified when it is not
/// the html template — `comments/index.rss.builder` writes
/// `comments/index_rss` BESIDE `comments/index`, the same answer the
/// method name gives. With the bare name the two collided on one file
/// and the feed overwrote the page.
pub fn view_output_stem(v: &crate::dialect::View) -> String {
    if v.format.as_str() == "html" {
        v.name.as_str().to_string()
    } else {
        format!("{}_{}", v.name.as_str(), v.format.as_str())
    }
}

/// The template a fragment key names (`articles/_note`), format-qualified
/// when it is not the html one: `_note.turbo_stream.erb` keys under
/// `articles/_note.turbo_stream`. Rails names it by its digest path,
/// `articles/_note:<digest>`, and the digest is the variant's own source,
/// so the html and turbo_stream fragments of one record never meet.
/// Without a digest (`walker::cache_key_parts`) the format is what keeps
/// them apart. The html template keeps the bare path its keys always had.
pub fn fragment_template_path(path: &str, format: &str) -> String {
    if format == "html" {
        path.to_string()
    } else {
        format!("{path}.{format}")
    }
}

/// The lowered method name for a view, format-qualified when the view
/// is not the html one: `messages/create.turbo_stream.erb` becomes
/// `create_turbo_stream`, sitting BESIDE `create` rather than colliding
/// with it. Same shape jbuilder's `_json` variants already use, which is
/// what answers the stem-collision objection that kept non-html ERB out
/// of the view path.
pub fn view_method_name_for(stem: &str, format: &str) -> crate::ident::Symbol {
    if format == "html" {
        return view_method_name(stem);
    }
    view_method_name(&format!("{stem}_{format}"))
}

pub fn view_method_name(stem: &str) -> crate::ident::Symbol {
    // A template file name need not be an identifier (`shop-404.html.erb`).
    let stem = &stem.replace(|c: char| !(c.is_alphanumeric() || c == '_'), "_");
    if stem.chars().next().is_some_and(|c| c.is_ascii_digit()) || stem == "new" {
        crate::ident::Symbol::from(format!("_{stem}"))
    } else {
        crate::ident::Symbol::from(stem.as_str())
    }
}

/// Map a Ruby form method name to the lowered method kind. Rails
/// accepts both `text_area` and `textarea` as aliases; fold them.
/// The stock fields each app builder (`class StyledFormBuilder < ActionView::Helpers::FormBuilder`) or a builder it
/// descends from defines again, keyed by the builder's class path: Rails dispatches them to that override.
pub fn form_builder_overrides(app: &crate::App) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    form_builder_overrides_in(&app.library_classes)
}

pub fn form_builder_overrides_in(classes: &[crate::dialect::LibraryClass]) -> crate::det::HashMap<String, crate::det::HashSet<String>> {
    // Every declaration of a name is one class: a reopening names no superclass, and its methods are the class's.
    let decls = |id: &crate::ident::ClassId| -> Vec<&crate::dialect::LibraryClass> {
        classes.iter().filter(|l| l.name == *id).collect()
    };
    let mut out: crate::det::HashMap<String, crate::det::HashSet<String>> = crate::det::HashMap::default();
    let mut names: Vec<&crate::ident::ClassId> = classes.iter().map(|c| &c.name).collect();
    names.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    names.dedup();
    for name in names {
        let mut overrides = crate::det::HashSet::default();
        let mut current = Some(name.clone());
        let mut descends = false;
        for _ in 0..32 {
            let Some(id) = current.take() else { break };
            // The class's own methods and its included modules', nested includes too.
            let mut owners: Vec<&crate::dialect::LibraryClass> = decls(&id);
            let mut seen: crate::det::HashSet<*const crate::dialect::LibraryClass> = crate::det::HashSet::default();
            while let Some(owner) = owners.pop() {
                if !seen.insert(owner as *const _) {
                    continue;
                }
                for m in owner.methods().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance) {
                    // `index` too, which no FormBuilderMethod names: a builder's own `index` takes `form.index` from the stock read.
                    if classify_form_builder_method(m.name.as_str()).is_some() || m.name.as_str() == "index" {
                        overrides.insert(m.name.as_str().to_string());
                    }
                }
                owners.extend(owner.includes().flat_map(|inc| decls(inc)));
            }
            let Some(parent) = decls(&id).iter().find_map(|c| c.parent.clone()) else { break };
            if parent.0.as_str().trim_start_matches("::") == "ActionView::Helpers::FormBuilder" {
                descends = true;
                break;
            }
            current = Some(parent);
        }
        if descends && !overrides.is_empty() {
            out.insert(name.0.as_str().to_string(), overrides);
        }
    }
    out
}

/// The associations each model accepts nested attributes for (`accepts_nested_attributes_for`, or its generated
/// `<assoc>_attributes=`), keyed by model class and association name, valued true for a collection (has_many).
pub fn nested_attribute_associations(app: &crate::App) -> crate::det::HashMap<(String, String), bool> {
    use crate::dialect::{Association, ModelBodyItem};
    let mut out = crate::det::HashMap::default();
    for model in &app.models {
        let accepts = |assoc: &str| {
            let writer = format!("{assoc}_attributes=");
            model.body.iter().any(|item| match item {
                ModelBodyItem::Method { method, .. } => method.name.as_str() == writer,
                ModelBodyItem::Unknown { expr, .. } => matches!(&*expr.node, crate::expr::ExprNode::Send { recv: None, method, args, .. }
                    if method.as_str() == "accepts_nested_attributes_for"
                        && args.iter().any(|a| matches!(&*a.node, crate::expr::ExprNode::Lit { value: crate::expr::Literal::Sym { value } } if value.as_str() == assoc))),
                _ => false,
            })
        };
        for association in model.associations() {
            let (name, collection) = match association {
                Association::HasMany { name, .. } | Association::HasAndBelongsToMany { name, .. } => (name, true),
                Association::HasOne { name, .. } | Association::BelongsTo { name, .. } => (name, false),
            };
            if accepts(name.as_str()) {
                out.insert((model.name.0.as_str().to_string(), name.as_str().to_string()), collection);
            }
        }
    }
    // A writer a plain module the model includes defines (ingest splices a concern's `included do`, not a module's
    // methods): Rails' `nested_attributes_association?` answers by `respond_to?`, so the module's writer counts.
    let modules: crate::det::HashMap<&str, &crate::dialect::LibraryClass> =
        app.library_classes.iter().filter(|c| c.is_module).map(|c| (c.name.0.as_str(), c)).collect();
    let models: crate::det::HashMap<&str, &crate::dialect::Model> = app.models.iter().map(|m| (m.name.0.as_str(), m)).collect();
    let included = |model: &crate::dialect::Model| -> Vec<String> {
        model.body.iter().filter_map(|item| match item {
            ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                crate::expr::ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "include" => Some(args.iter().filter_map(|a| match &*a.node {
                    crate::expr::ExprNode::Const { path } => Some(path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::")),
                    _ => None,
                }).collect::<Vec<_>>()),
                _ => None,
            },
            _ => None,
        }).flatten().collect()
    };
    for model in &app.models {
        // Ruby's lookup order: the model's later includes first, each followed by what it includes, then the parent
        // model's. The first definition of a name decides it.
        let mut order: Vec<String> = Vec::new();
        let mut lineage = Some(model);
        let mut seen_models = crate::det::HashSet::default();
        while let Some(m) = lineage {
            if !seen_models.insert(m.name.0.as_str()) { break; }
            let mut stack: Vec<String> = included(m);
            while let Some(name) = stack.pop() {
                if order.contains(&name) { continue; }
                order.push(name.clone());
                if let Some(module) = modules.get(name.as_str()) {
                    stack.extend(module.includes().map(|i| i.0.as_str().to_string()));
                }
            }
            lineage = m.parent.as_ref().and_then(|p| models.get(p.0.as_str()).copied());
        }
        let writes = |assoc: &str| -> bool {
            let writer = format!("{assoc}_attributes=");
            for name in &order {
                let Some(module) = modules.get(name.as_str()) else { continue };
                if let Some(m) = module.methods().find(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.name.as_str() == writer) {
                    return m.visibility == crate::dialect::MethodVisibility::Public;
                }
            }
            false
        };
        for association in model.associations() {
            let (name, collection) = match association {
                Association::HasMany { name, .. } | Association::HasAndBelongsToMany { name, .. } => (name, true),
                Association::HasOne { name, .. } | Association::BelongsTo { name, .. } => (name, false),
            };
            if writes(name.as_str()) {
                out.entry((model.name.0.as_str().to_string(), name.as_str().to_string())).or_insert(collection);
            }
        }
    }
    out
}

pub fn classify_form_builder_method(method: &str) -> Option<FormBuilderMethod> {
    match method {
        "label" => Some(FormBuilderMethod::Label),
        "text_field" => Some(FormBuilderMethod::TextField),
        "text_area" | "textarea" => Some(FormBuilderMethod::TextArea),
        "submit" => Some(FormBuilderMethod::Submit),
        "password_field" => Some(FormBuilderMethod::PasswordField),
        "hidden_field" => Some(FormBuilderMethod::HiddenField),
        "check_box" | "checkbox" => Some(FormBuilderMethod::CheckBox),
        "fields_for" => Some(FormBuilderMethod::FieldsFor),
        "radio_button" => Some(FormBuilderMethod::RadioButton),
        "select" => Some(FormBuilderMethod::Select),
        "collection_select" => Some(FormBuilderMethod::CollectionSelect),
        "grouped_collection_select" => Some(FormBuilderMethod::GroupedCollectionSelect),
        "collection_check_boxes" | "collection_checkboxes" => Some(FormBuilderMethod::CollectionCheckBoxes),
        "button" => Some(FormBuilderMethod::Button),
        "url_field" => Some(FormBuilderMethod::UrlField),
        "email_field" => Some(FormBuilderMethod::EmailField),
        "number_field" => Some(FormBuilderMethod::NumberField),
        "range_field" => Some(FormBuilderMethod::RangeField),
        "search_field" => Some(FormBuilderMethod::SearchField),
        "telephone_field" | "phone_field" => Some(FormBuilderMethod::TelephoneField),
        "color_field" => Some(FormBuilderMethod::ColorField),
        "datetime_local_field" | "datetime_field" => Some(FormBuilderMethod::DatetimeLocalField),
        "date_field" => Some(FormBuilderMethod::DateField),
        "month_field" => Some(FormBuilderMethod::MonthField),
        "week_field" => Some(FormBuilderMethod::WeekField),
        "time_field" => Some(FormBuilderMethod::TimeField),
        "time_select" => Some(FormBuilderMethod::TimeSelect),
        // The INPUT TAG only. Receiving the upload is Active Storage,
        // which is deferred by design — but rendering `<input
        // type="file">` needs none of it, and without this the call
        // survives into the emit as a literal `form.file_field(…)` with
        // `form` unbound, taking the whole page down at render.
        "file_field" => Some(FormBuilderMethod::FileField),
        // Action Text's editor pair. Same story as `file_field`: the
        // upload half is Active Storage and deferred, but the MARKUP
        // needs none of it — and without this the call survives into
        // the emit as a literal `form.rich_text_area(…)` with `form`
        // unbound, which is a NameError on every render of the page.
        "rich_text_area" | "rich_textarea" => Some(FormBuilderMethod::RichTextArea),
        _ => None,
    }
}

/// Why a `form.collection_check_boxes` call has no lowering, or `None`
/// for the forms it has (`form_builder::emit_collection_check_boxes`),
/// so the analysis refuses exactly what the lowering declines.
///
/// Lowered: the field, collection, and value and text methods named by
/// literals, the value method `:id` (a primary key's `to_s` is already
/// the sanitized suffix Rails' `sanitize_attribute_name` gives the box's
/// id); no options but a literal `include_hidden:`; and a block, if any,
/// that uses its builder only as `check_box`/`checkbox`, `label`, `text`,
/// `value` or `object`, each without arguments.
pub fn collection_check_boxes_refusal(args: &[Expr], block: Option<&Expr>) -> Option<&'static str> {
    let literal = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    };
    let [field, _collection, value_method, text_method, rest @ ..] = args else {
        return Some("it needs the field, the collection, and the value and text methods");
    };
    if literal(field).is_none() || literal(text_method).is_none() {
        return Some("the field and the text method must be literal Symbols or Strings");
    }
    if literal(value_method).is_none() {
        return Some("the value method must be a literal Symbol or String");
    }
    for option in rest {
        let ExprNode::Hash { entries, .. } = &*option.node else {
            return Some("its options must be literal Hashes");
        };
        for (k, v) in entries {
            let asked = matches!(&*v.node, ExprNode::Lambda { .. } | ExprNode::MethodRef { .. })
                || matches!(&*v.node, ExprNode::Send { recv: None, method, block: Some(_), .. } if matches!(method.as_str(), "lambda" | "proc"));
            let allowed = match literal(k).as_deref() {
                Some("include_hidden") => matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { .. } }),
                Some("checked") => !asked,
                _ => false,
            };
            if !allowed {
                return Some("an option other than a literal `include_hidden:` or a `checked:` that is a value or a list (html attributes, …) is not modeled");
            }
        }
    }
    let Some(block) = block else { return None };
    let ExprNode::Lambda { params, extra_params, rest_param: None, body, .. } = &*block.node else {
        return Some("its block must take the builder as its one parameter");
    };
    let [builder] = params.as_slice() else {
        return Some("its block must take the builder as its one parameter");
    };
    if !extra_params.is_empty() {
        return Some("its block must take the builder as its one parameter");
    }
    /// `{ c.text }`, what the label shows without a block.
    fn shows_text(block: &Expr, builder: &crate::ident::Symbol) -> bool {
        let ExprNode::Lambda { params, extra_params, rest_param: None, body, .. } = &*block.node else { return false };
        let body = match &*body.node {
            ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
            _ => body,
        };
        params.is_empty()
            && extra_params.is_empty()
            && matches!(&*body.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                if method.as_str() == "text" && args.is_empty() && matches!(&*r.node, ExprNode::Var { name, .. } if name == builder))
    }
    fn uses_only_known(e: &Expr, builder: &crate::ident::Symbol) -> bool {
        // An inner block naming its own parameter like the builder would
        // shadow it: its calls are on another object.
        if let ExprNode::Lambda { params, extra_params, rest_param, block_param, block_locals, .. } = &*e.node
            && (params.contains(builder)
                || extra_params.iter().any(|p| &p.name == builder)
                || rest_param.as_ref() == Some(builder)
                || block_param.as_ref() == Some(builder)
                || block_locals.contains(builder))
        {
            return false;
        }
        if let ExprNode::Send { recv: Some(r), method, args, block, .. } = &*e.node
            && matches!(&*r.node, ExprNode::Var { name, .. } if name == builder)
        {
            // Attributes written out, less those Rails' builder decides or its tags read as options.
            let attributes = || match args.as_slice() {
                [] => true,
                [options] => matches!(&*options.node, ExprNode::Hash { entries, .. } if entries.iter().all(|(k, v)| {
                    matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } }
                        if !matches!(value.as_str(), "checked" | "value" | "index" | "multiple" | "object" | "namespace" | "include_hidden" | "skip_default_ids" | "type"))
                        && uses_only_known(v, builder)
                })),
                _ => false,
            };
            return match method.as_str() {
                // Rails takes no block there: one is never run.
                "check_box" | "checkbox" => attributes(),
                "label" => attributes() && block.as_ref().is_none_or(|block| shows_text(block, builder)),
                "text" | "value" | "object" => args.is_empty() && block.is_none(),
                _ => false,
            };
        }
        if matches!(&*e.node, ExprNode::Var { name, .. } if name == builder) {
            return false;
        }
        let mut ok = true;
        e.node.for_each_child(&mut |c| ok &= uses_only_known(c, builder));
        ok
    }
    if !uses_only_known(body, builder) {
        return Some("its block uses the builder other than as `text`, `value`, `object`, or `check_box` and `label` with attributes written out, or rebinds its name");
    }
    None
}

/// Why a `form.collection_select` call has no lowering, or `None` for the
/// forms `form_builder::emit_collection_select` writes as Rails does.
///
/// Lowered: the field, value and text methods named by literals; options,
/// if any, a literal Hash of `include_blank:`, `prompt:` and `selected:`
/// (Rails' collection options), then a literal Hash of HTML attributes.
/// Refused: `disabled:` among the options (it disables options, which the
/// lowering does not model), a `multiple:` select (its selection compares
/// as a collection), and options passed in a variable (the split between
/// the two hashes is positional).
pub fn collection_select_refusal(args: &[Expr], grouped: bool) -> Option<&'static str> {
    let literal = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } });
    let methods = if grouped { 4 } else { 2 };
    if args.len() < 2 + methods {
        return Some("it needs the field, the collection, and each method that reads it");
    }
    let (named, rest) = args.split_at(2 + methods);
    // Not a field name worked out at render: the lowering writes it, or refuses it by the form's model.
    if !(literal(&named[0]) || !matches!(&*named[0].node, ExprNode::Lit { .. })) || !named[2..].iter().all(literal) {
        return Some("needs its collection, then its value and text methods as literal Symbols or Strings: each option reads them by name, and a method named at render has no lowering");
    }
    if matches!(&*named[1].node, ExprNode::Hash { .. }) {
        return Some("a collection written out as a Hash would be read as the select's options");
    }
    // Symbol keys only: the lowering reads options and attributes by Symbol
    // and would drop a String-keyed one (`"class" => "pick"`) unwritten.
    let keys = |e: &Expr| -> Option<Vec<String>> {
        let ExprNode::Hash { entries, .. } = &*e.node else { return None };
        entries
            .iter()
            .map(|(k, _)| match &*k.node {
                ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
                _ => None,
            })
            .collect()
    };
    let (options, html) = (rest.first(), rest.get(1));
    if rest.len() > 2 {
        return Some("takes at most its options and its HTML attributes");
    }
    if let Some(options) = options {
        let Some(keys) = keys(options) else {
            return Some("its options must be a literal Hash with Symbol keys: which keys are options and which HTML attributes is decided by position");
        };
        if keys.iter().any(|k| !matches!(k.as_str(), "include_blank" | "prompt" | "selected")) {
            return Some("an option other than `include_blank:`, `prompt:` or `selected:` (`disabled:` disables options) is not modeled");
        }
        if let ExprNode::Hash { entries, .. } = &*options.node {
            for (k, v) in entries {
                let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
                let callable = matches!(&*v.node, ExprNode::Lambda { .. } | ExprNode::MethodRef { .. })
                    || matches!(&*v.node, ExprNode::Send { recv: None, method, block: Some(_), .. } if matches!(method.as_str(), "lambda" | "proc"));
                if key.as_str() == "selected" && callable {
                    return Some("a `selected:` that is asked of each element is not modeled");
                }
                if key.as_str() == "include_blank"
                    && matches!(&*v.node, ExprNode::Lit { value } if !matches!(value, Literal::Bool { .. } | Literal::Str { .. } | Literal::Nil))
                {
                    return Some("an `include_blank:` that is neither a flag nor a String is not modeled");
                }
            }
        }
    }
    if let Some(html) = html {
        let Some(keys) = keys(html) else {
            return Some("its HTML attributes must be a literal Hash with Symbol keys");
        };
        if keys.iter().any(|k| matches!(k.as_str(), "multiple" | "include_blank" | "prompt" | "include_hidden")) {
            return Some("a `multiple:` select (its selection compares as a collection), or an option among its HTML attributes, is not modeled");
        }
    }
    None
}

/// Why a `form.time_select` call has no lowering, or `None` for the forms it has
/// (`form_builder::emit_time_select`): a literal field, an options Hash whose only key is `default:` with literal
/// `hour:`/`minute:` integers, and an html options Hash keyed by Symbol literals.
pub fn time_select_refusal(args: &[Expr]) -> Option<&'static str> {
    let field = args.first().map(|a| &*a.node);
    if !matches!(field, Some(ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } })) {
        return Some("a field name that is not a Symbol or String literal names no attribute the lowering can render");
    }
    if args.len() > 3 {
        return Some("arguments past the options and html options are not modeled");
    }
    let hash = |a: Option<&Expr>| match a.map(|a| &*a.node) {
        None => Some(Vec::new()),
        Some(ExprNode::Hash { entries, .. }) => Some(entries.clone()),
        Some(_) => None,
    };
    let Some(options) = hash(args.get(1)) else { return Some("options that are not a Hash literal are read by Rails at render") };
    for (k, v) in &options {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else {
            return Some("an option keyed by anything but a Symbol literal is not modeled");
        };
        if key.as_str() == "time_separator" {
            if !matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } | Literal::Nil }) {
                return Some("a `time_separator:` that is not a String literal or nil is not modeled");
            }
            continue;
        }
        if key.as_str() != "default" {
            return Some("only `default:` and `time_separator:` are modeled among time_select's options (no `minute_step:`, `ignore_date:`, `prompt:` …)");
        }
        let ExprNode::Hash { entries, .. } = &*v.node else { return Some("a `default:` that is not a Hash literal is not modeled") };
        for (dk, dv) in entries {
            let named = matches!(&*dk.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "hour" | "minute"));
            let limit = if matches!(&*dk.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "hour") { 23 } else { 59 };
            if !named || !time_select_default_value(dv).is_some_and(|v| (0..=limit).contains(&v)) {
                return Some("a `default:` other than literal `hour:` (0..23) and `minute:` (0..59) integers is not modeled");
            }
        }
    }
    let Some(html) = hash(args.get(2)) else { return Some("html options that are not a Hash literal are read by Rails at render") };
    if html.iter().any(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } })) {
        return Some("an html option keyed by anything but a Symbol literal is not modeled");
    }
    for (k, v) in &html {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { continue };
        if matches!(key.as_str(), "id" | "name") {
            return Some("an html `id:` or `name:` is not modeled: Rails builds each select's own from the field");
        }
        if key.as_str() == "disabled" && !matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { .. } | Literal::Nil }) {
            return Some("a `disabled:` that is not a literal true, false or nil is not modeled");
        }
    }
    None
}

/// A `default:` hour or minute as Rails reads it (`Time.utc(…, "09", …)`): an Integer literal, or a String of digits.
pub fn time_select_default_value(e: &Expr) -> Option<i64> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Int { value } } => Some(*value),
        ExprNode::Lit { value: Literal::Str { value } } if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => value.parse().ok(),
        _ => None,
    }
}

/// The builder methods Rails' default `field_error_proc` wraps in
/// `<div class="field_with_errors">` when their field has errors: every
/// control that goes through `Tags::Base#tag`, and the label. A hidden
/// field, a button, the submit and Action Text's editor are not.
pub fn wraps_field_errors(method: &str) -> bool {
    classify_form_builder_method(method).is_some_and(FormBuilderMethod::wraps_field_errors)
}

impl FormBuilderMethod {
    pub fn wraps_field_errors(self) -> bool {
        matches!(
            self,
            FormBuilderMethod::Label
                | FormBuilderMethod::TextField
                | FormBuilderMethod::TextArea
                | FormBuilderMethod::PasswordField
                | FormBuilderMethod::CheckBox
                | FormBuilderMethod::RadioButton
                | FormBuilderMethod::Select
                | FormBuilderMethod::CollectionSelect
                | FormBuilderMethod::GroupedCollectionSelect
                | FormBuilderMethod::UrlField
                | FormBuilderMethod::EmailField
                | FormBuilderMethod::NumberField
                | FormBuilderMethod::RangeField
                | FormBuilderMethod::SearchField
                | FormBuilderMethod::TelephoneField
                | FormBuilderMethod::ColorField
                | FormBuilderMethod::DatetimeLocalField
                | FormBuilderMethod::DateField
                | FormBuilderMethod::MonthField
                | FormBuilderMethod::WeekField
                | FormBuilderMethod::TimeField
                | FormBuilderMethod::TimeSelect
                | FormBuilderMethod::FileField
        )
    }
}

/// The `type` of a date or time field's input, which names the format `ViewHelpers.temporal_attr` writes its values in.
pub(crate) fn temporal_kind(method: &str) -> Option<&'static str> {
    Some(match method {
        "datetime_local_field" | "datetime_field" => "datetime-local",
        "date_field" => "date",
        "month_field" => "month",
        "week_field" => "week",
        "time_field" => "time",
        _ => return None,
    })
}

/// A date or time, or nil: what `temporal_attr` formats. A String is written as given or, for `min:` and `max:`, reparsed.
pub(crate) fn is_temporal(ty: Option<&crate::ty::Ty>) -> bool {
    use crate::ty::Ty;
    match ty {
        Some(Ty::Date | Ty::Time) => true,
        Some(Ty::Union { variants }) => {
            variants.iter().any(|t| matches!(t, Ty::Date | Ty::Time)) && variants.iter().all(|t| matches!(t, Ty::Date | Ty::Time | Ty::Nil))
        }
        _ => false,
    }
}

/// Split a FormBuilder method's positional args into its two
/// Rails-shaped halves: the field name (a Symbol or String) and the trailing
/// options hash. `form.text_field :title, class: "..."` yields
/// `(Some("title"), Some(&[(class, "...")]))`; `form.submit` with
/// no args yields `(None, None)`. Emitters format the opts pairs
/// themselves — the IR walk is target-neutral.
pub fn classify_form_builder_args(
    args: &[Expr],
) -> (Option<&str>, Option<&[(Expr, Expr)]>) {
    if args.is_empty() {
        return (None, None);
    }
    let (field, rest): (Option<&str>, &[Expr]) = match &*args[0].node {
        // A String field name is the same field (`f.text_field "title"`), as the lowering reads it.
        ExprNode::Lit { value: Literal::Sym { value } } => (Some(value.as_str()), &args[1..]),
        ExprNode::Lit { value: Literal::Str { value } } => (Some(value.as_str()), &args[1..]),
        _ => (None, args),
    };
    let opts = rest.iter().find_map(|a| match &*a.node {
        ExprNode::Hash { entries, .. } => Some(entries.as_slice()),
        _ => None,
    });
    (field, opts)
}

// ── URL-arg classifier ─────────────────────────────────────────

/// The URL position of `link_to` / `button_to` / `form_with(model:
/// …)` can take several shapes. This enum names them so each
/// target's URL-rendering logic can dispatch cleanly instead of
/// pattern-matching the same Expr shapes six times.
#[derive(Debug)]
pub enum ViewUrlArg<'a> {
    /// `"literal/path"` — a plain string.
    Literal { value: &'a str },
    /// `articles_path` / `new_article_path` / `edit_article_path
    /// (article)` — a path-helper method call. `name` is the Ruby
    /// method (still snake_case with the `_path` suffix).
    PathHelper { name: &'a str, args: &'a [Expr] },
    /// `@article` / bare `article` — a reference to a record. The
    /// `name` is the local's identifier; emitters pair it with a
    /// singularize-and-camelize step for the path helper.
    RecordRef { name: &'a str },
    /// `[@article, Comment.new]` — array form for nested resources.
    /// `elements` is the raw element list; emitters classify each
    /// element (recursively via RecordRef / association read).
    NestedArray { elements: &'a [Expr] },
    /// A view-scope LOCAL whose name ends `_path`/`_url` — it already
    /// holds the url string, so there is nothing to resolve.
    ///
    /// Rails partials pass paths around as locals (campfire's
    /// `rooms/_form` takes `type_change_path:` and hands it straight to
    /// `link_to`), and the `_path` suffix rule above would otherwise
    /// claim the name and emit a call to a route helper that does not
    /// exist. The suffix is the whole reason to distinguish this from
    /// `RecordRef`: a local named `article` is a record to route FOR, a
    /// local named `article_path` is the route itself.
    LocalUrl { name: &'a str },
}

/// Classify the URL-position arg of a nav helper. `is_local`
/// checks whether a bare name is in the current view scope — used
/// to distinguish a local-bound record from an unrelated Const or
/// global call. Passed as a closure so callers don't have to
/// export their `TsViewCtx` / `ViewEmitCtx` here.
pub fn classify_view_url_arg<'a, F>(arg: &'a Expr, is_local: &F) -> Option<ViewUrlArg<'a>>
where
    F: Fn(&str) -> bool,
{
    match &*arg.node {
        ExprNode::Lit { value: Literal::Str { value } } => {
            Some(ViewUrlArg::Literal { value: value.as_str() })
        }
        // A LOCAL named `<x>_path` / `<x>_url` holds the url already —
        // checked before the suffix rule below, which would otherwise
        // rewrite the name to a route helper of the same spelling.
        // (Prism parses a partial-scope local as an implicit-self Send,
        // so both node shapes have to be tested.)
        ExprNode::Var { name, .. } | ExprNode::Ivar { name }
            if is_local_url_name(name.as_str()) && is_local(name.as_str()) =>
        {
            Some(ViewUrlArg::LocalUrl { name: name.as_str() })
        }
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if args.is_empty()
                && is_local_url_name(method.as_str())
                && is_local(method.as_str()) =>
        {
            Some(ViewUrlArg::LocalUrl { name: method.as_str() })
        }
        // Path helper: `articles_path()` / `article_path(x)` — any
        // method ending in `_path`.
        ExprNode::Send { recv: None, method, args, block: None, .. }
            if method.as_str().ends_with("_path") =>
        {
            Some(ViewUrlArg::PathHelper { name: method.as_str(), args })
        }
        // Record ref — either Var/Ivar (regular local) or a bare
        // no-arg Send (partial-scope local that Prism parsed as
        // implicit-self method call before scope analysis).
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } if is_local(name.as_str()) => {
            Some(ViewUrlArg::RecordRef { name: name.as_str() })
        }
        ExprNode::Send {
            recv: None,
            method,
            args,
            block: None,
            ..
        } if args.is_empty() && is_local(method.as_str()) => {
            Some(ViewUrlArg::RecordRef { name: method.as_str() })
        }
        // Nested-resource array: `[parent, child]` or deeper.
        ExprNode::Array { elements, .. } if elements.len() >= 2 => {
            Some(ViewUrlArg::NestedArray { elements })
        }
        _ => None,
    }
}

/// True for a name that reads as a url rather than a record — the
/// `_path` / `_url` suffix Rails' own helpers use.
fn is_local_url_name(name: &str) -> bool {
    name.ends_with("_path") || name.ends_with("_url")
}

// ── Nested URL/form element classifier ────────────────────────

/// One element of a `[parent, child]` array used in link_to /
/// button_to / form_with's `model:` kwarg. Emitters compose these
/// into a nested path-helper call and its positional id arguments.
///
/// The variants drop the distinction between Var/Ivar/partial-scope
/// bare Send — all three are "local reference" from the emitter's
/// perspective; the binding-kind differences matter to Ruby's
/// parser but not to code generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestedUrlElement<'a> {
    /// Bare local record — `article`, `comment`, etc. The singular
    /// name is the local's identifier; the id source is `{name}.id`.
    DirectLocal { name: &'a str },
    /// `owner.assoc` belongs-to read — `comment.article`. The
    /// singular name is `assoc`; the id source is `{owner}.{assoc}_id`
    /// (the foreign-key column on the owner).
    Association { owner: &'a str, assoc: &'a str },
}

/// Classify one element of a nested-URL array. Returns None for
/// element shapes we don't recognize (literals, complex chains).
pub fn classify_nested_url_element<'a, F>(
    el: &'a Expr,
    is_local: &F,
) -> Option<NestedUrlElement<'a>>
where
    F: Fn(&str) -> bool,
{
    match &*el.node {
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } if is_local(name.as_str()) => {
            Some(NestedUrlElement::DirectLocal { name: name.as_str() })
        }
        ExprNode::Send {
            recv: None,
            method,
            args,
            block: None,
            ..
        } if args.is_empty() && is_local(method.as_str()) => {
            Some(NestedUrlElement::DirectLocal { name: method.as_str() })
        }
        // `owner.assoc` — belongs_to read. `owner` is a local;
        // `assoc` is the association name (singular).
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if args.is_empty() =>
        {
            let owner = match &*r.node {
                ExprNode::Var { name, .. } | ExprNode::Ivar { name }
                    if is_local(name.as_str()) =>
                {
                    Some(name.as_str())
                }
                ExprNode::Send {
                    recv: None,
                    method: m,
                    args: ra,
                    block: None,
                    ..
                } if ra.is_empty() && is_local(m.as_str()) => Some(m.as_str()),
                _ => None,
            }?;
            Some(NestedUrlElement::Association {
                owner,
                assoc: method.as_str(),
            })
        }
        _ => None,
    }
}

// ── Errors-field predicate classifier ──────────────────────────

/// `.errors[:field].none?` / `.errors[:field].any?` (and their
/// aliases `.empty?` / `.present?`). The scaffold's class-array-hash
/// pattern uses this shape to toggle validation-error styling on
/// form inputs. Each emitter lowers to its target's equivalent of
/// `fieldHasError(record.errors, "field")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorsFieldPredicate<'a> {
    /// Local record holding the `errors` collection.
    pub record: &'a str,
    /// Field name the predicate is checking (snake_case).
    pub field: String,
    /// True when the predicate asserts "there IS an error"
    /// (`.any?` / `.present?`); false for absence (`.none?` /
    /// `.empty?`).
    pub expect_present: bool,
}

/// Classify an expression as an errors-field predicate. Returns
/// None for unrecognized shapes.
pub fn classify_errors_field_predicate<'a, F>(
    expr: &'a Expr,
    is_local: &F,
) -> Option<ErrorsFieldPredicate<'a>>
where
    F: Fn(&str) -> bool,
{
    let ExprNode::Send { recv: Some(outer), method: outer_method, args: outer_args, .. } = &*expr.node else {
        return None;
    };
    if !outer_args.is_empty() {
        return None;
    }
    let expect_present = match outer_method.as_str() {
        "none?" | "empty?" => false,
        "any?" | "present?" => true,
        _ => return None,
    };
    // `outer.recv` should be `<record>.errors[:field]`. Match the
    // `[]` send with a single symbol arg and recv of `.errors`.
    let ExprNode::Send { recv: Some(errs_recv), method: brackets, args: idx_args, .. } = &*outer.node else {
        return None;
    };
    if brackets.as_str() != "[]" || idx_args.len() != 1 {
        return None;
    }
    let field = match &*idx_args[0].node {
        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
        ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
        _ => return None,
    };
    let ExprNode::Send { recv: Some(rec), method: errs_method, args: ra, .. } = &*errs_recv.node else {
        return None;
    };
    if errs_method.as_str() != "errors" || !ra.is_empty() {
        return None;
    }
    let record = match &*rec.node {
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } if is_local(name.as_str()) => {
            name.as_str()
        }
        ExprNode::Send {
            recv: None,
            method,
            args,
            block: None,
            ..
        } if args.is_empty() && is_local(method.as_str()) => method.as_str(),
        _ => return None,
    };
    Some(ErrorsFieldPredicate {
        record,
        field,
        expect_present,
    })
}

// ── class: value classifier ────────────────────────────────────

/// The shape of a `class:` option value on link_to / button_to /
/// form-field calls. Rails scaffolds use three common shapes:
///   - A plain string (literal or interp).
///   - `[base_string, {cond_class: cond_expr, …}]` where each
///     `cond_expr` is a recognized errors-field predicate.
///   - Anything else (dynamic), which emitters typically render as
///     an empty class.
///
/// Emitters consume the structured form and produce their target's
/// conditional-concatenation idiom.
#[derive(Debug)]
pub enum ClassValueShape<'a> {
    /// Simple expression (literal string, interp, or other
    /// simple-classifier-accepted shape). Emitters render via the
    /// target's usual expr emitter.
    Simple { expr: &'a Expr },
    /// `[base, {cls: pred, …}]` — conditional-class decorations on
    /// a base string. Order preserved from the source hash.
    Conditional {
        base: &'a Expr,
        clauses: Vec<(String, ErrorsFieldPredicate<'a>)>,
    },
    /// Shape not recognized — emitters fall back to empty class.
    Unknown,
}

/// Classify a `class:` value. `is_local` is threaded to the errors-
/// field predicate classifier for each clause.
pub fn classify_class_value<'a, F>(v: &'a Expr, is_local: &F) -> ClassValueShape<'a>
where
    F: Fn(&str) -> bool,
{
    // Array form: `[base_string, {cond_class: cond_expr, ...}]`.
    if let ExprNode::Array { elements, .. } = &*v.node {
        let Some(base) = elements.first() else {
            return ClassValueShape::Unknown;
        };
        let mut clauses: Vec<(String, ErrorsFieldPredicate<'a>)> = Vec::new();
        for el in elements.iter().skip(1) {
            let ExprNode::Hash { entries, .. } = &*el.node else {
                continue;
            };
            for (hk, hv) in entries {
                let cls_text = match &*hk.node {
                    ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
                    ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
                    _ => continue,
                };
                if let Some(pred) = classify_errors_field_predicate(hv, is_local) {
                    clauses.push((cls_text, pred));
                }
            }
        }
        return ClassValueShape::Conditional { base, clauses };
    }
    // Anything else → delegate the simple-check to the emitter.
    // The classifier can't know what "simple" means for each target
    // (the simple-expr gate differs), so we just hand back the expr
    // and let the emitter decide.
    ClassValueShape::Simple { expr: v }
}

// ── Nested form_with child classifier ──────────────────────────

/// The child element of a nested `form_with model: [parent, child]`.
/// Determines both the record expression and the field-name prefix
/// (`"comment"` → `comment[body]` for field names).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestedFormChild<'a> {
    /// `Class.new` — construct a fresh instance. Prefix is the
    /// snake_case form of the class name.
    ClassNew { class: &'a str },
    /// Bare local or partial-scope Send — an existing record.
    /// Prefix is the local's name (conventionally the singular
    /// snake_case).
    Local { name: &'a str },
}

impl NestedFormChild<'_> {
    /// The field-name prefix Rails uses in the form's `name="…"`
    /// attributes: `"comment"` for both `Comment.new` and a bare
    /// `comment` local.
    pub fn prefix(&self) -> String {
        match self {
            NestedFormChild::ClassNew { class } => crate::naming::snake_case(class),
            NestedFormChild::Local { name } => (*name).to_string(),
        }
    }
}

/// Classify the child element of a nested form_with's `model:`
/// array. Returns None for shapes we don't recognize.
pub fn classify_nested_form_child(el: &Expr) -> Option<NestedFormChild<'_>> {
    match &*el.node {
        // `Class.new`.
        ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if method.as_str() == "new" && args.is_empty() =>
        {
            if let ExprNode::Const { path } = &*r.node {
                if let Some(class) = path.last() {
                    return Some(NestedFormChild::ClassNew { class: class.as_str() });
                }
            }
            None
        }
        ExprNode::Var { name, .. } | ExprNode::Ivar { name } => {
            Some(NestedFormChild::Local { name: name.as_str() })
        }
        ExprNode::Send {
            recv: None,
            method,
            args,
            block: None,
            ..
        } if args.is_empty() => Some(NestedFormChild::Local { name: method.as_str() }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ident::Symbol;
    use crate::span::Span;

    fn sym(s: &str) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Lit {
                value: Literal::Sym {
                    value: Symbol::from(s),
                },
            },
        )
    }

    fn str_lit(s: &str) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Lit {
                value: Literal::Str { value: s.to_string() },
            },
        )
    }

    #[test]
    fn classifies_csrf_meta_tags() {
        let kind = classify_view_helper("csrf_meta_tags", &[]).unwrap();
        assert!(matches!(kind, ViewHelperKind::CsrfMetaTags));
    }

    #[test]
    fn classifies_csrf_meta_tag_alias() {
        let kind = classify_view_helper("csrf_meta_tag", &[]).unwrap();
        assert!(matches!(kind, ViewHelperKind::CsrfMetaTags));
    }

    #[test]
    fn classifies_content_for_getter() {
        let args = vec![sym("title")];
        let kind = classify_view_helper("content_for", &args).unwrap();
        match kind {
            ViewHelperKind::ContentForGetter { slot } => assert_eq!(slot, "title"),
            _ => panic!("expected ContentForGetter"),
        }
    }

    #[test]
    fn classifies_content_for_setter() {
        let args = vec![sym("title"), str_lit("Articles")];
        let kind = classify_view_helper("content_for", &args).unwrap();
        assert!(matches!(
            kind,
            ViewHelperKind::ContentForSetter { slot: "title", .. }
        ));
    }

    #[test]
    fn dom_id_arity_distinguishes_prefix() {
        let one_args = vec![str_lit("x")];
        let one = classify_view_helper("dom_id", &one_args).unwrap();
        assert!(matches!(
            one,
            ViewHelperKind::DomId { prefix: None, .. }
        ));
        let two_args = vec![str_lit("x"), sym("n")];
        let two = classify_view_helper("dom_id", &two_args).unwrap();
        assert!(matches!(
            two,
            ViewHelperKind::DomId { prefix: Some(_), .. }
        ));
    }

    #[test]
    fn link_to_three_arg_captures_opts() {
        let args = vec![str_lit("Show"), str_lit("/articles/1"), sym("cls")];
        assert!(matches!(
            classify_view_helper("link_to", &args),
            Some(ViewHelperKind::LinkTo { opts: Some(_), .. })
        ));
    }

    #[test]
    fn word_wrap_keeps_options_for_the_shared_runtime_helper() {
        let args = vec![str_lit("one two"), sym("options")];
        assert!(matches!(
            classify_view_helper("word_wrap", &args),
            Some(ViewHelperKind::WordWrap { opts: Some(_), .. })
        ));
    }

    #[test]
    fn unknown_method_returns_none() {
        assert!(classify_view_helper("not_a_helper", &[]).is_none());
    }

    #[test]
    fn form_builder_method_aliases() {
        assert_eq!(
            classify_form_builder_method("text_area"),
            Some(FormBuilderMethod::TextArea)
        );
        assert_eq!(
            classify_form_builder_method("textarea"),
            Some(FormBuilderMethod::TextArea)
        );
        assert_eq!(classify_form_builder_method("unknown"), None);
    }

    #[test]
    fn url_arg_literal() {
        let arg = str_lit("/articles");
        let kind = classify_view_url_arg(&arg, &|_: &str| false).unwrap();
        match kind {
            ViewUrlArg::Literal { value } => assert_eq!(value, "/articles"),
            _ => panic!("expected Literal"),
        }
    }

    #[test]
    fn url_arg_path_helper() {
        let arg = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("articles_path"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        match classify_view_url_arg(&arg, &|_: &str| false).unwrap() {
            ViewUrlArg::PathHelper { name, args } => {
                assert_eq!(name, "articles_path");
                assert!(args.is_empty());
            }
            _ => panic!("expected PathHelper"),
        }
    }

    #[test]
    fn url_arg_record_ref_respects_is_local() {
        let arg = Expr::new(
            Span::synthetic(),
            ExprNode::Var {
                id: crate::ident::VarId(0),
                name: Symbol::from("article"),
            },
        );
        assert!(classify_view_url_arg(&arg, &|n: &str| n == "article").is_some());
        assert!(classify_view_url_arg(&arg, &|_: &str| false).is_none());
    }

    fn var(name: &str) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Var {
                id: crate::ident::VarId(0),
                name: Symbol::from(name),
            },
        )
    }

    fn send(recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv,
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: false,
            },
        )
    }

    #[test]
    fn nested_element_direct_local() {
        let el = var("comment");
        let k = classify_nested_url_element(&el, &|n: &str| n == "comment").unwrap();
        assert_eq!(k, NestedUrlElement::DirectLocal { name: "comment" });
    }

    #[test]
    fn nested_element_association() {
        // `comment.article` — owner is a local, method is assoc.
        let el = send(Some(var("comment")), "article", vec![]);
        let k = classify_nested_url_element(&el, &|n: &str| n == "comment").unwrap();
        assert_eq!(
            k,
            NestedUrlElement::Association {
                owner: "comment",
                assoc: "article",
            }
        );
    }

    #[test]
    fn errors_field_predicate_none() {
        // `article.errors[:title].none?`
        let errors = send(Some(var("article")), "errors", vec![]);
        let indexed = send(Some(errors), "[]", vec![sym("title")]);
        let pred_expr = send(Some(indexed), "none?", vec![]);
        let pred = classify_errors_field_predicate(&pred_expr, &|n: &str| n == "article").unwrap();
        assert_eq!(pred.record, "article");
        assert_eq!(pred.field, "title");
        assert!(!pred.expect_present);
    }

    #[test]
    fn errors_field_predicate_any() {
        let errors = send(Some(var("article")), "errors", vec![]);
        let indexed = send(Some(errors), "[]", vec![sym("body")]);
        let pred_expr = send(Some(indexed), "any?", vec![]);
        let pred = classify_errors_field_predicate(&pred_expr, &|n: &str| n == "article").unwrap();
        assert!(pred.expect_present);
    }

    #[test]
    fn nested_form_child_class_new() {
        let comment_class = Expr::new(
            Span::synthetic(),
            ExprNode::Const {
                path: vec![Symbol::from("Comment")],
            },
        );
        let el = send(Some(comment_class), "new", vec![]);
        let k = classify_nested_form_child(&el).unwrap();
        assert_eq!(k, NestedFormChild::ClassNew { class: "Comment" });
        assert_eq!(k.prefix(), "comment");
    }

    #[test]
    fn nested_form_child_bare_local() {
        let el = var("comment");
        let k = classify_nested_form_child(&el).unwrap();
        assert_eq!(k, NestedFormChild::Local { name: "comment" });
        assert_eq!(k.prefix(), "comment");
    }

    fn hash(entries: Vec<(Expr, Expr)>) -> Expr {
        Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: true })
    }

    #[test]
    fn render_singular_ivar_is_a_record_render() {
        // `render @message` renders ONE record. Read as a Collection it
        // emitted `message.each { … Views::Message.message(m) }` — an
        // `each` on a record, into a singular module no partial defines.
        let args = vec![var("message")];
        let rp =
            classify_render_partial(None, "render", &args, None, &|_| true, &|_| false).unwrap();
        match rp {
            RenderPartial::Record { name, .. } => assert_eq!(name, "message"),
            other => panic!("expected Record, got {other:?}"),
        }
    }

    #[test]
    fn render_plural_ivar_is_still_a_collection() {
        let args = vec![var("messages")];
        let rp =
            classify_render_partial(None, "render", &args, None, &|_| true, &|_| false).unwrap();
        match rp {
            RenderPartial::Collection { name, .. } => assert_eq!(name, "messages"),
            other => panic!("expected Collection, got {other:?}"),
        }
    }

    #[test]
    fn render_options_ivar_still_wins_over_the_record_arm() {
        // An options ivar (`@above = { partial: "stories/subnav" }`) is
        // singular-named too; the dynamic dispatch must keep priority.
        let args = vec![var("above")];
        let rp =
            classify_render_partial(None, "render", &args, None, &|_| true, &|n| n == "above")
                .unwrap();
        assert!(matches!(rp, RenderPartial::DynamicNamed { ivar: "above", .. }));
    }

    #[test]
    fn render_bare_string_is_a_named_partial() {
        // `render "layouts/lightbox"` — a partial with NO locals. Both
        // fixtures write the two-argument form (`render "form", article:
        // @a`), so the hash-less spelling had no arm and fell through to
        // the generic helper rewriter, which bound the bare `render` to
        // whatever app module defined a method by that name.
        let args = vec![str_lit("layouts/lightbox")];
        let rp =
            classify_render_partial(None, "render", &args, None, &|_| true, &|_| false).unwrap();
        match rp {
            RenderPartial::Named { partial, arg, locals, .. } => {
                assert_eq!(partial, "layouts/lightbox");
                assert!(arg.is_none() && locals.is_none());
            }
            other => panic!("expected Named, got {other:?}"),
        }
    }

    #[test]
    fn render_partial_dynamic_name_classifies_as_dynamic_named() {
        // `render partial: above` — a runtime name (Var/Ivar).
        let args = vec![hash(vec![(sym("partial"), var("above"))])];
        let rp = classify_render_partial(None, "render", &args, None, &|_| true, &|_| false).unwrap();
        match rp {
            RenderPartial::DynamicNamed { ivar, .. } => assert_eq!(ivar, "above"),
            other => panic!("expected DynamicNamed, got {other:?}"),
        }
    }

    #[test]
    fn render_partial_literal_name_stays_named_not_dynamic() {
        // `render partial: "stories/subnav"` — a literal name resolves
        // statically; must NOT become the dynamic dispatch.
        let args = vec![hash(vec![(sym("partial"), str_lit("stories/subnav"))])];
        let rp = classify_render_partial(None, "render", &args, None, &|_| true, &|_| false).unwrap();
        assert!(matches!(rp, RenderPartial::Named { partial: "stories/subnav", .. }));
    }

    #[test]
    fn render_partial_dynamic_name_with_collection_is_unsupported() {
        // A dynamic name paired with `collection:` isn't modeled — the pool
        // dispatch only covers the bare `partial: @x` form.
        let args = vec![hash(vec![
            (sym("partial"), var("above")),
            (sym("collection"), var("stories")),
        ])];
        assert!(classify_render_partial(None, "render", &args, None, &|_| true, &|_| false).is_none());
    }

    #[test]
    fn render_bare_ivar_is_collection_unless_options_ivar() {
        // `render @articles` with no options-pool entry → Collection.
        let args = vec![var("articles")];
        let rp = classify_render_partial(None, "render", &args, None, &|_| true, &|_| false).unwrap();
        assert!(matches!(rp, RenderPartial::Collection { name: "articles", .. }));

        // `render @above` where `@above` is a known partial-options ivar
        // (`@above = {partial: "stories/subnav"}` in a controller) →
        // DynamicNamed pool dispatch, not a `.each` collection render.
        let args = vec![var("above")];
        let rp = classify_render_partial(
            None,
            "render",
            &args,
            None,
            &|_| true,
            &|n| n == "above",
        )
        .unwrap();
        match rp {
            RenderPartial::DynamicNamed { ivar, .. } => assert_eq!(ivar, "above"),
            other => panic!("expected DynamicNamed, got {other:?}"),
        }
    }
}
