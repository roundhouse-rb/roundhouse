//! `recv.try(:m)` guards DEFINEDNESS, not nilness.
//!
//! Ingest used to ground it to `recv && recv.m` — the `&.` desugar. The
//! two agree exactly when the receiver either is nil or DOES define the
//! method. campfire's own `turbo_test_helper` is where they part:
//!
//! ```ruby
//! streambles.collect { |s| s.try(:to_gid_param) || s }.join(":")
//! ```
//!
//! over `[room, :messages]`. `:messages` is not nil and answers no
//! `to_gid_param`, so Rails returns nil and takes the `|| s` arm; the
//! nil guard called it and raised.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;

const SCHEMA: &str = r#"ActiveRecord::Schema.define do
  create_table "rooms", force: :cascade do |t|
    t.string "name", null: false
  end
  create_table "users", force: :cascade do |t|
    t.string "name", null: false
  end
end
"#;

fn emit(files: &[(&str, &str)]) -> String {
    let mut all: Vec<(&str, &str)> = vec![
        ("db/schema.rb", SCHEMA),
        ("app/models/room.rb", "class Room < ApplicationRecord\nend\n"),
        // campfire has this file, and its presence is what lets the
        // cover collapse to one arm: `ApplicationRecord` is an APP class
        // there, so it can carry the synthesized `to_gid_param` the
        // narrowing tests for.
        (
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\nend\n",
        ),
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        ),
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  resources :rooms\nend\n",
        ),
    ];
    all.extend_from_slice(files);
    let tree: HashMap<PathBuf, Vec<u8>> = all
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let _ = roundhouse::session::analyze_and_lower(&mut app);
    ruby::emit_lowered_models(&app)
        .into_iter()
        .chain(ruby::emit_library(&app))
        .chain(ruby::emit_lowered_views(&app))
        .map(|f| f.content)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Campfire's shape: the base every record shares, and three form objects descending from nothing. A form
/// object is a model wherever its file lives (its `ActionText::Attachment::OpengraphEmbed` is under `lib/`),
/// so the cover is four tests. Past the bound the nil guard raised on the `:messages` of
/// `[room, :messages]`, which is campfire's `find_broadcasts_for`.
#[test]
fn form_objects_beside_the_record_base_still_narrow_the_universal_method() {
    let mut files: Vec<(String, String)> = vec![
        ("app/models/location.rb".into(), "class Location\n  include ActiveModel::Model\nend\n".into()),
        ("app/models/metadata.rb".into(), "class Metadata\n  include ActiveModel::Model\nend\n".into()),
        ("lib/rails_ext/embed.rb".into(), "class Embed\n  include ActiveModel::Model\nend\n".into()),
    ];
    files.push((
        "app/models/user.rb".to_string(),
        "class User < ApplicationRecord\n  def label(s)\n    s.try(:to_gid_param) || s\n  end\nend\n".to_string(),
    ));
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let src = emit(&refs);
    for class in ["ApplicationRecord", "Location", "Embed", "Metadata"] {
        assert!(src.contains(&format!("is_a?({class})")), "{class} is one of the four tests:\n{src}");
    }
    assert!(!src.contains("s && s.to_gid_param"), "the nil guard is what raised on a Symbol:\n{src}");
}

/// `to_gid_param` is synthesized onto EVERY model, so the test is the
/// base they share — one `is_a?`, not fifteen.
#[test]
fn a_universal_synthesized_method_narrows_to_the_shared_base() {
    let src = emit(&[(
        "app/models/user.rb",
        "class User < ApplicationRecord\n  def label(s)\n    s.try(:to_gid_param) || s\n  end\nend\n",
    )]);
    assert!(
        src.contains("is_a?(ApplicationRecord)"),
        "every model answers `to_gid_param`, so their base is the test:\n{src}"
    );
    assert!(
        !src.contains("s && s.to_gid_param"),
        "the nil guard is what raised on a Symbol:\n{src}"
    );
}

/// THE PARENTHESES ARE THE FIX AS MUCH AS THE NARROWING IS. A
/// modifier-`if` binds looser than `||`, so `s.to_gid_param if s.is_a?(X)
/// || s` swallows the fallback INTO the condition and answers nil.
#[test]
fn a_conditional_operand_is_parenthesized() {
    let src = emit(&[(
        "app/models/user.rb",
        "class User < ApplicationRecord\n  def label(s)\n    s.try(:to_gid_param) || s\n  end\nend\n",
    )]);
    let line = src
        .lines()
        .find(|l| l.contains("to_gid_param") && l.contains("|| s"))
        .expect("the try site")
        .trim();
    assert!(
        line.starts_with('(') && line.contains(") || s"),
        "without the parens the `|| s` lands inside the condition:\n{line}"
    );
}

/// A method the tree declares on ONE class narrows to that class. Nil
/// still answers nil — `nil.is_a?(X)` is false — so the narrowing does
/// everything the nil guard did.
#[test]
fn a_single_definer_narrows_to_itself() {
    let src = emit(&[(
        "app/models/user.rb",
        "class User < ApplicationRecord\n  def nickname\n    \"nick\"\n  end\n\n  \
         def show(other)\n    other.try(:nickname)\n  end\nend\n",
    )]);
    assert!(
        src.contains("is_a?(User)"),
        "only User answers `nickname`:\n{src}"
    );
}

#[test]
fn a_schema_predicate_counts_even_without_a_source_definition() {
    let src = emit(&[(
        "app/models/probe.rb",
        "class Probe\n  def self.check(record)\n    record.try(:name?)\n  end\nend\n",
    )]);
    assert!(src.contains("record.respond_to?(:name?)"), "{src}");
    assert!(src.contains("record.name?"), "{src}");
}

/// A name no APP class declares may still be a RUNTIME method
/// (`to_param`, `strip`). This pass sees app classes only, so folding to
/// nil would be wrong for exactly those — the nil guard stays.
#[test]
fn an_unknown_name_keeps_the_nil_guard() {
    let src = emit(&[(
        "app/models/user.rb",
        "class User < ApplicationRecord\n  def show(other)\n    other.try(:strip)\n  end\nend\n",
    )]);
    assert!(
        src.contains("other && other.strip"),
        "a runtime method is invisible here; guessing nil would be worse:\n{src}"
    );
}

/// `try!` RAISES where `try` returns nil, so its semantics for a missing
/// method are already the nil guard's. Narrowing it into a silent nil
/// would be the wrong direction.
#[test]
fn try_bang_keeps_the_nil_guard() {
    let src = emit(&[(
        "app/models/user.rb",
        "class User < ApplicationRecord\n  def nickname\n    \"nick\"\n  end\n\n  \
         def show(other)\n    other.try!(:nickname)\n  end\nend\n",
    )]);
    assert!(
        src.contains("other && other.nickname"),
        "try! must not become a silent nil:\n{src}"
    );
}

/// THE DRIFT GUARD on `SYNTHESIZED_ON_EVERY_MODEL`. That list exists
/// because `to_gid_param` is pushed at emit-prep time, after this pass
/// runs — so the pass cannot see it and has to be told. If the synthesis
/// moves or stops, the list silently narrows `try(:to_gid_param)` to
/// classes that no longer answer it.
#[test]
fn the_synthesized_method_list_still_matches_the_synthesizer() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(root.join("src/lower/broadcasts.rs"))
        .expect("src/lower/broadcasts.rs");
    assert!(
        src.contains("pub fn push_to_gid_param"),
        "`lower::try_guard::SYNTHESIZED_ON_EVERY_MODEL` names `to_gid_param` because \
         `lower::broadcasts::push_to_gid_param` puts it on every model. That function \
         is gone or renamed — the list is now a claim nothing backs."
    );
}

/// A VIEW is a body too. The ingest desugar this pass replaced was
/// universal; `for_each_hook_body` is not, and views are the bodies it
/// leaves out. lobsters' layout is where that showed: `<body
/// data-username='<%= @user.try(:username) %>'>` reached the Ruby lane
/// as `user.try(:username)`, and every request raised before the page
/// rendered — no target's runtime defines `try`.
#[test]
fn a_try_in_a_view_is_grounded_like_any_other_body() {
    let src = emit(&[
        (
            "app/models/user.rb",
            "class User < ApplicationRecord\n  def nickname\n    \"nick\"\n  end\nend\n",
        ),
        (
            "app/controllers/rooms_controller.rb",
            "class RoomsController < ApplicationController\n  def show\n    @user = User.first\n  end\nend\n",
        ),
        ("app/views/rooms/show.html.erb", "<p><%= @user.try(:nickname) %></p>\n"),
    ]);
    assert!(
        !src.contains(".try("),
        "a view keeps no raw `try` — nothing at runtime answers it:\n{src}"
    );
    assert!(
        src.contains("is_a?(User)"),
        "only User answers `nickname`, in a view as in a method:\n{src}"
    );
}

/// A `try` on a name only the RUNTIME defines keeps the nil guard — and
/// the call it desugars to carries the type the analyzer gave the
/// `try`, so the post-lowering diagnose does not read a typed receiver
/// with an untyped send as a dispatch failure. The Action Text blob
/// partial's `blob.try(:caption)` — `ActionText::Attachment` is a
/// registry class, not an app class — is the site that turned a clean
/// `check` into a transpile error.
#[test]
fn a_runtime_method_try_keeps_its_type_through_the_guard() {
    let mut all: Vec<(&str, &str)> = vec![
        ("db/schema.rb", SCHEMA),
        ("app/models/room.rb", "class Room < ApplicationRecord\n  has_rich_text :body\nend\n"),
        (
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\nend\n",
        ),
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        ),
        ("config/routes.rb", "Rails.application.routes.draw do\n  resources :rooms\nend\n"),
        (
            "app/views/active_storage/blobs/_blob.html.erb",
            "<figcaption><% if caption = blob.try(:caption) %><%= caption %><% end %></figcaption>\n",
        ),
    ];
    all.sort();
    let tree: HashMap<PathBuf, Vec<u8>> = all
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let _ = roundhouse::session::analyze_and_lower(&mut app);
    let errors: Vec<String> = roundhouse::analyze::diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == roundhouse::analyze::Severity::Error)
        .map(|d| d.message)
        .collect();
    assert!(
        errors.is_empty(),
        "the desugared `blob.caption` must not diagnose as a failed dispatch:\n{errors:#?}"
    );
}

/// More unrelated definers than the arm bound can cover: the cover would
/// need an `is_a?` per class, so the nil guard stays.
#[test]
fn a_name_with_more_unrelated_definers_than_the_arm_bound_keeps_the_nil_guard() {
    let mut files: Vec<(String, String)> = (0..5)
        .map(|i| (format!("app/services/pinger{i}.rb"), format!("class Pinger{i}\n  def ping\n    {i}\n  end\nend\n")))
        .collect();
    files.push((
        "app/models/user.rb".to_string(),
        "class User < ApplicationRecord\n  def show(other)\n    other.try(:ping)\n  end\nend\n".to_string(),
    ));
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let src = emit(&refs);
    assert!(src.contains("other && other.ping"), "five unrelated definers need five tests:\n{src}");
    assert!(!src.contains("is_a?(Pinger"), "{src}");
}

/// A definer that is an ancestor of other definers is the test for all of
/// them: it is on each descendant's ancestry, so each answers the name.
#[test]
fn a_definer_covers_its_definer_descendants_with_one_test() {
    let mut files: Vec<(String, String)> = vec![(
        "app/services/pinger.rb".to_string(),
        "class Pinger\n  def ping\n    0\n  end\nend\n".to_string(),
    )];
    for i in 0..5 {
        files.push((
            format!("app/services/pinger{i}.rb"),
            format!("class Pinger{i} < Pinger\n  def ping\n    {i}\n  end\nend\n"),
        ));
    }
    files.push((
        "app/models/user.rb".to_string(),
        "class User < ApplicationRecord\n  def show(other)\n    other.try(:ping)\n  end\nend\n".to_string(),
    ));
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let src = emit(&refs);
    assert!(src.contains("is_a?(Pinger)"), "the base is the test:\n{src}");
    assert!(!src.contains("is_a?(Pinger0)"), "{src}");
    assert!(!src.contains("other && other.ping"), "{src}");
}

/// A `try` on a NULLABLE receiver types like one on the class itself
/// (`nil.try` is nil, already in the answer), and the `is_a?` test the
/// narrowing builds is a Bool. lobsters' layout reads
/// `@user.try(:username)` with `@user: User?`, and both used to read at
/// the post-lowering diagnose as failed dispatches on `User?` — errors
/// on every page that left every route of the app to Rails under
/// `--target futamura`'s whole-route replacement.
#[test]
fn a_try_on_a_nullable_receiver_resolves_through_the_narrowing() {
    let errors = nullable_receiver_errors("@label = @user.try(:name)\n    @shout = @user.try(\"name\")");
    assert!(errors.is_empty(), "{errors:#?}");
}

/// The same receiver under the nil guard, which a name every object answers keeps: `@user && @user.to_param` has
/// to resolve on `User?` as the narrowed call did.
#[test]
fn a_try_on_a_nullable_receiver_resolves_through_the_nil_guard() {
    let errors = nullable_receiver_errors("@label = @user.try(:to_param)\n    @shout = @user.try(:presence)");
    assert!(errors.is_empty(), "{errors:#?}");
}

/// The errors `diagnose` reports for an action that looks a `User?` up and runs `tries` on it.
fn nullable_receiver_errors(tries: &str) -> Vec<String> {
    let controller = format!(
        "class RoomsController < ApplicationController\n  def index\n    @user = User.find_by(name: params[:name])\n    {tries}\n  end\nend\n"
    );
    let mut all: Vec<(&str, &str)> = vec![
        ("db/schema.rb", SCHEMA),
        ("app/models/room.rb", "class Room < ApplicationRecord\nend\n"),
        ("app/models/user.rb", "class User < ApplicationRecord\nend\n"),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        ),
        ("app/controllers/rooms_controller.rb", &controller),
        ("app/views/rooms/index.html.erb", "<p><%= @label %> <%= @shout %></p>\n"),
        ("config/routes.rb", "Rails.application.routes.draw do\n  resources :rooms\nend\n"),
    ];
    all.sort();
    let tree: HashMap<PathBuf, Vec<u8>> = all
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let _ = roundhouse::session::analyze_and_lower(&mut app);
    roundhouse::analyze::diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == roundhouse::analyze::Severity::Error)
        .map(|d| d.message)
        .collect()
}

/// A name Ruby's own Hash / String / … define too is not narrowed to the
/// app's definers when the receiver may be one of them. lobsters'
/// `current_vote` holds `{vote: 1}` or a hydrated row, and
/// `current_vote.try(:[], :vote)` narrowed to the row's class answered
/// nil for the Hash: no `upvoted` class on the CRuby lane.
#[test]
fn a_core_value_method_on_an_untyped_receiver_keeps_the_nil_guard() {
    let src = emit(&[
        (
            "app/models/vote_row.rb",
            "class VoteRow\n  def [](key)\n    1\n  end\nend\n",
        ),
        (
            "app/models/user.rb",
            "class User < ApplicationRecord\n  attr_accessor :current_vote\n\n  \
             def upvoted?\n    current_vote.try(:[], :vote) == 1\n  end\nend\n",
        ),
    ]);
    assert!(!src.contains("is_a?(VoteRow)"), "a Hash answers `[]` too:\n{src}");
    let body = src.split_once("def upvoted?").unwrap().1.split_once("  end").unwrap().0;
    assert_eq!(body.matches("current_vote").count(), 1, "{body}");
    let (local, _) = body.trim().trim_start_matches('(').split_once(" = current_vote").unwrap();
    assert!(body.contains(&format!("{local} && {local}[:vote]")), "{body}");
}

/// Every object answers `to_s`, so an app class that defines its own is
/// no reason to answer nil for the rest.
#[test]
fn an_object_method_keeps_the_nil_guard() {
    let src = emit(&[(
        "app/models/user.rb",
        "class User < ApplicationRecord\n  def to_s\n    \"user\"\n  end\n\n  \
         def show(other)\n    other.try(:to_s)\n  end\nend\n",
    )]);
    assert!(!src.contains("is_a?(User)"), "{src}");
}

/// A receiver whose class is not known may be a runtime object that answers the name as well as the app class
/// that defines it: `Rails.application.config` answers `relative_url_root` (Devise's FailureApp asks it), which
/// `is_a?` on the app's definers alone answered nil for. Past the arms the narrowing writes, the nil guard stands.
#[test]
fn an_untyped_receiver_counts_the_runtime_classes_that_answer_the_name() {
    let src = emit(&[
        ("app/services/mounted.rb", "class Mounted\n  def relative_url_root\n    \"/m\"\n  end\nend\n"),
        (
        "app/models/user.rb",
        "class User < ApplicationRecord\n  def relative_url_root\n    \"/u\"\n  end\n\n  def root_of(config)\n    config.try(:relative_url_root)\n  end\nend\n",
        ),
    ]);
    assert!(!src.contains("config.is_a?(User)"), "Rails' config answers `relative_url_root` too:\n{src}");
    assert!(src.contains("config && config.relative_url_root"), "{src}");
}

/// What `User#probe(other)` lowers to with `body` as its statements. `Stack` is an app class that defines every name
/// these tests ask for, so each `try` has a definer the guard could narrow to.
fn probe(body: &str) -> String {
    let stack = "class Stack\n  def push(x)\n    x\n  end\n\n  def truncate(n)\n    n\n  end\n\n  \
                 def squish\n    1\n  end\n\n  def to_param\n    \"s\"\n  end\n\n  def duplicable?\n    false\n  end\nend\n";
    let user = format!("class User < ApplicationRecord\n  def probe(other)\n{body}  end\nend\n");
    emit(&[("app/models/stack.rb", stack), ("app/models/user.rb", &user)])
}

/// A receiver known to be one core value is asked about its own class. A Hash has no `push`, though an Array does:
/// Rails answers nil, where the nil guard called `push` on the Hash (and the call diagnosed as `no known method`).
#[test]
fn a_core_value_is_asked_about_its_own_class() {
    let src = probe("    h = { a: 1 }\n    h.try(:push, 2)\n");
    assert!(!src.contains("h && h.push(2)"), "a Hash answers no `push`:\n{src}");
    assert!(src.contains("h.push(2) if h.is_a?(Stack)"), "{src}");
}

/// ...and its own class is Rails', not Ruby's alone. `truncate` is Integer's and Float's in Ruby, and ActiveSupport
/// gives a String one too, so a String's `try(:truncate)` is still the call.
#[test]
fn a_core_value_answers_what_active_support_adds_to_its_class() {
    let src = probe("    s = \"abc\"\n    s.try(:truncate, 2)\n");
    assert!(!src.contains("is_a?(Stack)"), "{src}");
    assert!(src.contains("s && s.truncate(2)"), "{src}");
}

/// A name only ActiveSupport gives a core value (`String#squish`) is not narrowed to the app's definers either:
/// `is_a?(Stack)` answered nil for every String.
#[test]
fn an_active_support_method_of_a_core_value_keeps_the_nil_guard() {
    let src = probe("    s = \"abc\"\n    s.try(:squish)\n");
    assert!(!src.contains("is_a?(Stack)"), "a String answers `squish` too:\n{src}");
}

/// ...where the receiver is known to be that core value. One whose type does not say is still narrowed: the nil
/// guard would call `squish` on whatever arrives, and the emitted runtime has no `String#squish` to answer it (the
/// call on a typed String is a lowering), so it would raise where it answers nil.
#[test]
fn an_active_support_method_of_a_core_value_stays_narrowed_on_an_untyped_receiver() {
    let src = probe("    other.try(:squish)\n");
    assert!(!src.contains("other && other.squish"), "{src}");
    assert!(src.contains("other.squish if other.is_a?(Stack)"), "{src}");
}

/// ActiveSupport gives every object `to_param`, `presence` and the like, as Ruby gives every object `to_s`.
/// `3.try(:to_param)` is `"3"`, which `is_a?(Stack)` answered nil for.
#[test]
fn an_active_support_method_of_every_object_keeps_the_nil_guard() {
    let src = probe("    n = 3\n    n.try(:to_param)\n");
    assert!(!src.contains("is_a?(Stack)"), "{src}");
    assert!(src.contains("n && n.to_param"), "{src}");

    let src = probe("    other.try(:to_param)\n");
    assert!(!src.contains("other.is_a?("), "{src}");
    assert!(src.contains("other && other.to_param"), "{src}");
}

/// ...of the names the emitted Ruby gives every object. ActiveSupport gives every object `duplicable?` as well, but no
/// emitted file defines it on an Integer, so the nil guard would raise for the `7` Rails answers true for. Such a
/// name stays narrowed to the app's definers, on a receiver of any type.
#[test]
fn an_every_object_method_the_emitted_ruby_lacks_stays_narrowed() {
    let src = probe("    other.try(:duplicable?)\n    n = 3\n    n.try(:duplicable?)\n");
    assert!(!src.contains("&& other.duplicable?"), "{src}");
    assert!(!src.contains("&& n.duplicable?"), "{src}");
    assert!(src.contains("other.duplicable? if other.is_a?(Stack)"), "{src}");
    assert!(src.contains("n.duplicable? if n.is_a?(Stack)"), "{src}");
}

/// A receiver that may be one of two core values keeps the nil guard only if both answer: `String | Integer` with
/// `squish` would otherwise call it on the Integer, where Rails answers nil.
#[test]
fn a_union_of_core_values_keeps_the_nil_guard_only_if_every_variant_answers() {
    let src = probe("    x = other ? \"a b\" : 7\n    x.try(:squish)\n");
    assert!(!src.contains("x && x.squish"), "an Integer answers no `squish`:\n{src}");
    assert!(src.contains("x.squish if x.is_a?(Stack)"), "{src}");
}

/// ...and the core variants that do answer are tested beside the app's definers: an Array in `Array | Integer` still
/// pushes, where the app-only narrowing answered nil for it.
#[test]
fn a_union_tests_its_answering_core_variant_beside_the_app_definers() {
    let src = probe("    x = other ? [1] : 7\n    x.try(:push, 2)\n");
    assert!(src.contains("x.is_a?(Array)") && src.contains("x.is_a?(Stack)"), "{src}");
}

/// Past the arm bound the core arms still go in: with three app definers of `push` and an Array variant, the nil
/// guard the bound fell back to would call `push` on the Integer.
#[test]
fn a_union_core_arm_is_kept_past_the_arm_bound() {
    let extra = "class Pile\n  def push(x)\n    x\n  end\nend\n\nclass Heap\n  def push(x)\n    x\n  end\nend\n";
    let stack = "class Stack\n  def push(x)\n    x\n  end\nend\n";
    let user = "class User < ApplicationRecord\n  def probe(other)\n    x = other ? [1] : 7\n    x.try(:push, 2)\n  end\nend\n";
    let src = emit(&[("app/models/stack.rb", stack), ("app/models/extra.rb", extra), ("app/models/user.rb", user)]);
    assert!(!src.contains("x && x.push(2)"), "{src}");
    assert!(src.contains("x.is_a?(Array)"), "{src}");
}
