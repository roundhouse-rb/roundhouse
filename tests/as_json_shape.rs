//! `lower::as_json_shape` — recognizing a model's `as_json` body as an
//! ordered pair list, the analysis half of monomorphizing inline
//! `render json:`.
//!
//! Bodies are the real lobsters ones (Story, Comment, User, Message),
//! trimmed to the statements that shape the result. They are the whole
//! reason the pass exists: every one of them COMPUTES its key set
//! rather than declaring it, and two of them make that set depend on
//! the row.

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::lower::as_json_shape::{as_json_pairs, JsonPair, PairValue};

fn app_from(files: Vec<(&str, &str)>) -> roundhouse::App {
    let tree = files
        .into_iter()
        .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    ingest_app_from_tree(tree).expect("ingest tree")
}

/// Pull `<Model>#as_json`'s body out of an ingested app.
fn as_json_body(app: &roundhouse::App, model_name: &str) -> roundhouse::expr::Expr {
    let model = app
        .models
        .iter()
        .find(|m| m.name.0.as_str() == model_name)
        .unwrap_or_else(|| panic!("no model {model_name}"));
    for item in &model.body {
        if let roundhouse::dialect::ModelBodyItem::Method { method, .. } = item {
            if method.name.as_str() == "as_json" {
                return method.body.clone();
            }
        }
    }
    panic!("{model_name} has no as_json");
}

fn keys(pairs: &[JsonPair]) -> Vec<String> {
    pairs.iter().map(|p| p.key.as_str().to_string()).collect()
}

fn find<'a>(pairs: &'a [JsonPair], key: &str) -> &'a JsonPair {
    pairs
        .iter()
        .find(|p| p.key.as_str() == key)
        .unwrap_or_else(|| panic!("no pair {key}"))
}

// ── idiom A: entry list + walk ─────────────────────────────────────

#[test]
fn entry_list_reads_bare_symbols_and_renames_in_source_order() {
    // Comment's shape: bare symbols, a `{ key: :other_reader }` rename,
    // and a `{ key: <expr> }` computed value.
    let app = app_from(vec![(
        "app/models/comment.rb",
        "class Comment < ApplicationRecord\n\
         \x20 def as_json(_options = {})\n\
         \x20   h = [\n\
         \x20     :short_id,\n\
         \x20     :score,\n\
         \x20     { :commenting_user => :user },\n\
         \x20     { :tags => self.tags.map { |t| t.tag } },\n\
         \x20   ]\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   js\n\
         \x20 end\n\
         end\n",
    )]);
    let pairs = as_json_pairs(&as_json_body(&app, "Comment")).expect("recognized");

    // Source order is the JSON order — Rails emits in insertion order,
    // so a reordering here would be a visible diff against Rails.
    assert_eq!(keys(&pairs), ["short_id", "score", "commenting_user", "tags"]);

    // A bare symbol is key AND reader.
    assert!(matches!(&find(&pairs, "short_id").value,
        PairValue::Reader(r) if r.as_str() == "short_id"));

    // A rename changes only the KEY: the value still comes from a
    // reader, the differently-named one. This is the `is_a?(Symbol)`
    // test the runtime walk performs, answered statically.
    assert!(matches!(&find(&pairs, "commenting_user").value,
        PairValue::Reader(r) if r.as_str() == "user"));

    // A non-symbol hash value is the value itself, used verbatim.
    assert!(matches!(&find(&pairs, "tags").value, PairValue::Computed(_)));

    // Nothing in this idiom is row-dependent.
    assert!(pairs.iter().all(|p| p.cond.is_none()));
}

#[test]
fn entry_list_extended_by_push_is_declined() {
    // Story guards `h.push(comments: options[:with_comments])` on its
    // options argument. The key set is then argument-dependent, which
    // this analysis cannot settle — proving `options == {}` belongs to
    // the call-site specializer. Decline rather than emit a key set
    // that is wrong the moment options are passed.
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(options = {})\n\
         \x20   h = [ :short_id, :title ]\n\
         \x20   h.push(:comments => options[:with_comments]) if options && options[:with_comments]\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   js\n\
         \x20 end\n\
         end\n",
    )]);
    let err = as_json_pairs(&as_json_body(&app, "Story")).expect_err("declined");
    assert!(err.contains("push"), "error should name the blocking construct, got: {err}");
}

#[test]
fn entry_list_reads_a_post_hoc_write_after_the_walk() {
    // Current upstream lobsters Story appends two keys once the walk is
    // done. Reading only the list lost them without a word.
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(_options = {})\n\
         \x20   keys = [ :short_id, :title ]\n\
         \x20   json = {}\n\
         \x20   keys.each do |k|\n\
         \x20     json[k] = send(k)\n\
         \x20   end\n\
         \x20   json[:short_id_url] = Routes.story_short_id_url self\n\
         \x20   json\n\
         \x20 end\n\
         end\n",
    )]);
    let pairs = as_json_pairs(&as_json_body(&app, "Story")).expect("recognized");
    assert_eq!(keys(&pairs), ["short_id", "title", "short_id_url"]);
    assert!(matches!(find(&pairs, "short_id_url").value, PairValue::Computed(_)));
}

#[test]
fn entry_list_with_a_statement_it_does_not_know_is_declined() {
    // Anything besides the list, the result hash, the walk, a
    // `json[:k] = v` write and the trailing read could write a key this
    // reader never sees.
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(_options = {})\n\
         \x20   keys = [ :short_id ]\n\
         \x20   json = {}\n\
         \x20   keys.each do |k|\n\
         \x20     json[k] = send(k)\n\
         \x20   end\n\
         \x20   json.merge!(extra_fields)\n\
         \x20   json\n\
         \x20 end\n\
         end\n",
    )]);
    let err = as_json_pairs(&as_json_body(&app, "Story")).expect_err("declined");
    assert!(err.contains("unrecognized"), "got: {err}");
}

// ── idiom B: attrs + super(only:) + post-hoc writes ────────────────

#[test]
fn attrs_idiom_keeps_a_row_dependent_key_as_a_condition() {
    // User's shape. `karma` is present only for non-admins, so the key
    // set genuinely varies per row — the pass must NOT flatten that
    // away, or the emitted JSON stops matching Rails for half the rows.
    let app = app_from(vec![(
        "app/models/user.rb",
        "class User < ApplicationRecord\n\
         \x20 def as_json(_options = {})\n\
         \x20   attrs = [\n\
         \x20     :username,\n\
         \x20     :created_at,\n\
         \x20   ]\n\
         \x20   if !self.is_admin?\n\
         \x20     attrs.push :karma\n\
         \x20   end\n\
         \x20   attrs.push :homepage, :about\n\
         \x20   h = super(:only => attrs)\n\
         \x20   h[:avatar_url] = self.avatar_url\n\
         \x20   h\n\
         \x20 end\n\
         end\n",
    )]);
    let pairs = as_json_pairs(&as_json_body(&app, "User")).expect("recognized");

    assert_eq!(
        keys(&pairs),
        ["username", "created_at", "karma", "homepage", "about", "avatar_url"]
    );

    // The row-dependent one carries its guard; its neighbours do not.
    assert!(find(&pairs, "karma").cond.is_some(), "karma must stay conditional");
    assert!(find(&pairs, "username").cond.is_none());
    assert!(find(&pairs, "homepage").cond.is_none(), "multi-arg push is unconditional here");

    // A post-`super` write contributes a computed pair.
    assert!(matches!(&find(&pairs, "avatar_url").value, PairValue::Computed(_)));
}

#[test]
fn attrs_idiom_handles_a_body_with_no_conditional_keys() {
    // Message's shape — same idiom, nothing row-dependent.
    let app = app_from(vec![(
        "app/models/message.rb",
        "class Message < ApplicationRecord\n\
         \x20 def as_json(_options = {})\n\
         \x20   attrs = [ :short_id, :subject ]\n\
         \x20   h = super(:only => attrs)\n\
         \x20   h[:author_username] = self.author.username\n\
         \x20   h\n\
         \x20 end\n\
         end\n",
    )]);
    let pairs = as_json_pairs(&as_json_body(&app, "Message")).expect("recognized");
    assert_eq!(keys(&pairs), ["short_id", "subject", "author_username"]);
    assert!(pairs.iter().all(|p| p.cond.is_none()));
}

#[test]
fn an_unrecognized_body_is_declined_rather_than_guessed() {
    // No entry list at all — the caller must ledger this and leave the
    // respond_to arm dropped, which is today's behavior. Degrading to
    // "no JSON" is correct; degrading to "wrong JSON" is not.
    let app = app_from(vec![(
        "app/models/widget.rb",
        "class Widget < ApplicationRecord\n\
         \x20 def as_json(_options = {})\n\
         \x20   build_it_somehow\n\
         \x20 end\n\
         end\n",
    )]);
    assert!(as_json_pairs(&as_json_body(&app, "Widget")).is_err());
}


// ── call-site specialization ───────────────────────────────────────

use roundhouse::lower::as_json_shape::as_json_pairs_for_no_arg_call;

/// Pull `<Model>#as_json`'s params and body together.
fn as_json_method(
    app: &roundhouse::App,
    model_name: &str,
) -> (Vec<roundhouse::dialect::Param>, roundhouse::expr::Expr) {
    let model = app
        .models
        .iter()
        .find(|m| m.name.0.as_str() == model_name)
        .unwrap_or_else(|| panic!("no model {model_name}"));
    for item in &model.body {
        if let roundhouse::dialect::ModelBodyItem::Method { method, .. } = item {
            if method.name.as_str() == "as_json" {
                return (method.params.clone(), method.body.clone());
            }
        }
    }
    panic!("{model_name} has no as_json");
}

/// The lobsters Story body, verbatim in shape: an options-guarded push
/// is what makes the per-model analysis decline it.
fn story_app() -> roundhouse::App {
    app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(options = {})\n\
         \x20   h = [ :short_id, :title, { :comment_count => :comments_count } ]\n\
         \x20   h.push(:comments => options[:with_comments]) if options && options[:with_comments]\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   js\n\
         \x20 end\n\
         end\n",
    )])
}

#[test]
fn specializing_to_a_bare_call_recovers_the_body_the_model_pass_declined() {
    let app = story_app();
    let (params, body) = as_json_method(&app, "Story");

    // Unspecialized, this is exactly the body committed as "declined".
    assert!(as_json_pairs(&body).is_err(), "per-model analysis still declines it");

    // `render json: @stories` calls as_json with NO arguments, so
    // `options` is its `{}` default, `options[:with_comments]` is nil,
    // and the guarded push is unreachable.
    let pairs = as_json_pairs_for_no_arg_call(&params, &body).expect("specialized");
    assert_eq!(keys(&pairs), ["short_id", "title", "comment_count"]);

    // The opt-in key must NOT appear: Rails would not emit it for a
    // bare `as_json` either.
    assert!(pairs.iter().all(|p| p.key.as_str() != "comments"));
}

#[test]
fn a_guard_the_binding_cannot_decide_is_left_alone() {
    // The guard reads `self`, not the options parameter, so the empty
    // -hash binding settles nothing. Folding it would be a guess, and a
    // guess here silently emits the wrong key set — decline instead.
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(options = {})\n\
         \x20   h = [ :short_id ]\n\
         \x20   h.push(:secret) if self.is_admin?\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   js\n\
         \x20 end\n\
         end\n",
    )]);
    let (params, body) = as_json_method(&app, "Story");
    let err = as_json_pairs_for_no_arg_call(&params, &body).expect_err("still declined");
    assert!(err.contains("push"), "got: {err}");
}

#[test]
fn an_options_parameter_without_an_empty_hash_default_is_declined() {
    // Nothing tells us what a bare call binds here, so the guard cannot
    // be decided and the specialization must not run.
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(options)\n\
         \x20   h = [ :short_id ]\n\
         \x20   h.push(:extra) if options[:extra]\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   js\n\
         \x20 end\n\
         end\n",
    )]);
    let (params, body) = as_json_method(&app, "Story");
    let err = as_json_pairs_for_no_arg_call(&params, &body).expect_err("declined");
    assert!(err.contains("default"), "got: {err}");
}

#[test]
fn specialization_leaves_a_row_dependent_key_conditional() {
    // Specializing the options binding must not disturb a guard that
    // depends on the ROW. User's `karma` has to survive as a condition.
    let app = app_from(vec![(
        "app/models/user.rb",
        "class User < ApplicationRecord\n\
         \x20 def as_json(_options = {})\n\
         \x20   attrs = [ :username ]\n\
         \x20   attrs.push :karma if !self.is_admin?\n\
         \x20   h = super(:only => attrs)\n\
         \x20   h\n\
         \x20 end\n\
         end\n",
    )]);
    let (params, body) = as_json_method(&app, "User");
    let pairs = as_json_pairs_for_no_arg_call(&params, &body).expect("recognized");
    assert_eq!(keys(&pairs), ["username", "karma"]);
    assert!(find(&pairs, "karma").cond.is_some(), "karma stays row-dependent");
}

#[test]
fn a_key_listed_twice_collapses_the_way_the_hash_would() {
    // lobsters Story really does list `:score` twice. The Hash the walk
    // builds holds ONE score entry — first position, last value — so a
    // pair list with two would emit a duplicate JSON key Rails never
    // sends.
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(_options = {})\n\
         \x20   h = [ :short_id, :score, :flags, :score ]\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   js\n\
         \x20 end\n\
         end\n",
    )]);
    let pairs = as_json_pairs(&as_json_body(&app, "Story")).expect("recognized");
    assert_eq!(keys(&pairs), ["short_id", "score", "flags"]);
}

// ── specializing to the keys a call passes ─────────────────────────

use roundhouse::lower::as_json_shape::as_json_pairs_for_keyword_call;

#[test]
fn a_keyword_call_takes_the_push_its_key_decides_and_reads_the_option_as_a_parameter() {
    let app = story_app();
    let (params, body) = as_json_method(&app, "Story");
    let given = [(roundhouse::ident::Symbol::from("with_comments"), roundhouse::ty::Ty::Str)];
    let pairs = as_json_pairs_for_keyword_call(&params, &body, &given).expect("specialized");
    assert_eq!(keys(&pairs), ["short_id", "title", "comment_count", "comments"]);
    match &find(&pairs, "comments").value {
        PairValue::Computed(e) => assert!(
            matches!(&*e.node, roundhouse::expr::ExprNode::Var { name, .. } if name.as_str() == "option_with_comments"),
            "{e:?}"
        ),
        other => panic!("{other:?}"),
    }
    // A call that passes no `with_comments` drops the push, as the bare call does.
    let other = [(roundhouse::ident::Symbol::from("unrelated"), roundhouse::ty::Ty::Str)];
    let pairs = as_json_pairs_for_keyword_call(&params, &body, &other).expect("specialized");
    assert_eq!(keys(&pairs), ["short_id", "title", "comment_count"]);
}

#[test]
fn a_push_after_the_walk_is_not_an_entry() {
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(options = {})\n\
         \x20   h = [ :short_id ]\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   h.push(:title)\n\
         \x20   js\n\
         \x20 end\n\
         end\n",
    )]);
    let (params, body) = as_json_method(&app, "Story");
    let given = [(roundhouse::ident::Symbol::from("x"), roundhouse::ty::Ty::Str)];
    assert!(as_json_pairs_for_keyword_call(&params, &body, &given).is_err());
}

#[test]
fn an_only_entry_and_a_later_write_of_its_name_stay_apart_until_the_attributes_are_known() {
    let app = app_from(vec![(
        "app/models/thing.rb",
        "class Thing < ApplicationRecord\n\
         \x20 def as_json\n\
         \x20   attrs = [:title, :missing]\n\
         \x20   h = super(only: attrs)\n\
         \x20   h[:missing] = 1\n\
         \x20   h\n\
         \x20 end\n\
         end\n",
    )]);
    let pairs = as_json_pairs(&as_json_body(&app, "Thing")).expect("pairs");
    let missing: Vec<bool> = pairs.iter().filter(|p| p.key.as_str() == "missing").map(|p| p.only).collect();
    assert_eq!(missing, [true, false]);
}

#[test]
fn a_keyword_call_reads_a_push_inside_an_if_block() {
    // lobsters' Story spells the guard as a block `if`, not a modifier.
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(options = {})\n\
         \x20   h = [ :short_id ]\n\
         \x20   if options && options[:with_comments]\n\
         \x20     h.push(comments: options[:with_comments])\n\
         \x20   end\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   js\n\
         \x20 end\n\
         end\n",
    )]);
    let (params, body) = as_json_method(&app, "Story");
    let given = [(roundhouse::ident::Symbol::from("with_comments"), roundhouse::ty::Ty::Str)];
    let pairs = as_json_pairs_for_keyword_call(&params, &body, &given).expect("specialized");
    assert_eq!(keys(&pairs), ["short_id", "comments"]);
}

#[test]
fn a_guard_whose_left_operand_is_unknown_is_not_decided_by_the_right() {
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(options = {})\n\
         \x20   h = [ :short_id ]\n\
         \x20   h.push(:title) if fail_serialization! && options[:missing]\n\
         \x20   js = {}\n\
         \x20   h.each do |k|\n\
         \x20     js[k] = self.send(k)\n\
         \x20   end\n\
         \x20   js\n\
         \x20 end\n\
         \x20 def fail_serialization!\n\
         \x20   raise \"no\"\n\
         \x20 end\n\
         end\n",
    )]);
    let (params, body) = as_json_method(&app, "Story");
    let given = [(roundhouse::ident::Symbol::from("other"), roundhouse::ty::Ty::Str)];
    assert!(as_json_pairs_for_keyword_call(&params, &body, &given).is_err());
}

#[test]
fn a_list_replaced_under_a_kept_guard_is_not_specialized() {
    let app = app_from(vec![(
        "app/models/story.rb",
        "class Story < ApplicationRecord\n\
         \x20 def as_json(options = {})\n\
         \x20   attrs = [:id]\n\
         \x20   if options[:extra]\n\
         \x20     attrs = [:title]\n\
         \x20   end\n\
         \x20   h = super(only: attrs)\n\
         \x20   h\n\
         \x20 end\n\
         end\n",
    )]);
    let (params, body) = as_json_method(&app, "Story");
    let given = [(roundhouse::ident::Symbol::from("extra"), roundhouse::ty::Ty::Str)];
    assert!(as_json_pairs_for_keyword_call(&params, &body, &given).is_err());
}

#[test]
fn a_conditional_first_key_writes_a_dynamic_separator_only_where_asked() {
    use roundhouse::lower::as_json_writer::{PairEncoding, typed_writer_method_named};
    use roundhouse::lower::as_json_shape::JsonPair;
    let flag = roundhouse::expr::Expr::new(
        roundhouse::span::Span::synthetic(),
        roundhouse::expr::ExprNode::Lit { value: roundhouse::expr::Literal::Bool { value: true } },
    );
    let pair = |key: &str, cond: Option<roundhouse::expr::Expr>| JsonPair {
        key: roundhouse::ident::Symbol::from(key),
        value: PairValue::Reader(roundhouse::ident::Symbol::from(key)),
        cond,
        only: false,
    };
    let pairs = vec![pair("title", Some(flag)), pair("id", None)];
    let encodings = vec![PairEncoding::Scalar(roundhouse::ty::Ty::Str), PairEncoding::Scalar(roundhouse::ty::Ty::Int)];
    let owner = roundhouse::ident::ClassId(roundhouse::ident::Symbol::from("Story"));
    // Not on every target: Elixir keeps one local of a branch that writes two.
    assert!(typed_writer_method_named(&owner, "as_json_str", Vec::new(), &pairs, &encodings, false).is_err());
    assert!(typed_writer_method_named(&owner, "as_json_str", Vec::new(), &pairs, &encodings, true).is_ok());
}
