//! `fresh_when`, `stale?` and `etag { … }` over the requests a browser makes: the page, the page again with its own validators, and
//! the page after a record changed. The answers are Rails 8.1.4's.

use super::emit_and_run;

/// path, Last-Modified, then the status of each second request: with its ETag, with its Last-Modified, with an older date, and with
/// another ETag beside its Last-Modified (0 where the page has no such validator); last, its ETag once a record has changed.
pub const ANSWERS: &[(&str, &str, [u16; 4], u16)] = &[
    ("/c/record", "Tue, 05 May 2026 01:02:03 GMT", [304, 304, 200, 200], 200),
    ("/c/etag_record", "", [304, 0, 0, 200], 200),
    ("/c/list", "Sat, 06 Jun 2026 01:02:03 GMT", [304, 304, 200, 200], 200),
    ("/c/loaded", "Sat, 06 Jun 2026 01:02:03 GMT", [304, 304, 200, 200], 200),
    ("/c/pair", "", [304, 0, 0, 200], 304),
    ("/c/text", "", [304, 0, 0, 200], 304),
    ("/c/strong", "", [304, 0, 0, 200], 304),
    ("/c/weak", "", [304, 0, 0, 200], 304),
    ("/c/dated", "Fri, 02 Jan 2026 03:04:05 GMT", [0, 304, 200, 200], 200),
    ("/c/both", "Fri, 02 Jan 2026 00:00:00 GMT", [304, 304, 200, 200], 304),
    ("/c/store", "", [304, 0, 0, 200], 304),
    ("/c/none", "", [304, 0, 0, 200], 304),
    ("/c/view", "Tue, 05 May 2026 01:02:03 GMT", [304, 304, 200, 200], 200),
    ("/c/fresh_record", "", [304, 0, 0, 200], 304),
    ("/c/stale_record", "Tue, 05 May 2026 01:02:03 GMT", [304, 304, 200, 200], 200),
    ("/c/stale_each", "Tue, 05 May 2026 01:02:03 GMT", [304, 304, 200, 200], 200),
    ("/c/after_no_store", "", [304, 0, 0, 200], 304),
];

/// The ETags themselves, where `template: false` leaves the view's digest out.
pub const TAGS: &[(&str, &str)] = &[
    ("/c/pair", "W/\"00549cc1c6d9a096c4b53b4b72f8a258\""),
    ("/c/text", "W/\"ba7816bf8f01cfea414140de5dae2223\""),
    ("/c/strong", "\"ba7816bf8f01cfea414140de5dae2223\""),
    ("/c/weak", "W/\"ba7816bf8f01cfea414140de5dae2223\""),
];

pub fn app() -> emit_and_run::Overlay {
    let mut app = emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"notes\", force: :cascade do |t|\n    t.string \"title\"\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/note.rb", "class Note < ApplicationRecord\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/users_controller.rb", r##"class UsersController < ApplicationController
  etag { request.headers["X-User"] }
  etag do |options|
    next 8 if options[:public]

    7
  end

  def one
    render plain: "for #{request.headers["X-User"]}" if stale?(etag: "page", template: false)
  end
end
"##)
        .write("app/controllers/notes_controller.rb", r##"class NotesController < ApplicationController
  def seed
    Note.create!(title: "n", updated_at: Time.utc(2026, 5, 5, 1, 2, 3))
    Note.create!(title: "o", updated_at: Time.utc(2026, 6, 6, 1, 2, 3))
    head :ok
  end

  def change
    Note.find(1).update!(title: "changed")
    head :ok
  end

  def record = fresh_when(Note.find(1), template: false)
  def etag_record = fresh_when(etag: Note.find(1), template: false)
  def list = fresh_when(Note.order(:id), template: false)
  def loaded = fresh_when(Note.order(:id).to_a, template: false)
  def pair = fresh_when(etag: ["v1", 3, nil, :sym], template: false)
  def text = fresh_when(etag: "abc", template: false)
  def strong = fresh_when(strong_etag: "abc", template: false)
  def weak = fresh_when(weak_etag: "abc", template: false)
  def dated = fresh_when(last_modified: Time.utc(2026, 1, 2, 3, 4, 5), template: false)
  def both = fresh_when(etag: "x", last_modified: Time.utc(2026, 1, 2), public: true, template: false)
  def store = fresh_when(etag: "x", cache_control: { max_age: 60, must_revalidate: true }, template: false)
  def none = fresh_when(Note.none, template: false)
  def view = fresh_when(Note.find(1))
  def fresh_record = fresh_when(Note.new, template: false)

  def stale_record
    render plain: "body" if stale?(Note.find(1), template: false)
  end

  def stale_each
    if stale?(etag: Note.find(1), last_modified: Note.find(1).updated_at, public: true, template: false)
      expires_in 300, stale_while_revalidate: 60
      render plain: "body"
    end
  end

  def forever
    http_cache_forever(public: true) { render plain: "forever" }
  end

  def understood
    must_understand
    render plain: "ok"
  end

  def shared
    expires_in 60, public: true, "s-maxage": 30
    render plain: "shared"
  end

  def after_no_store
    no_store
    fresh_when etag: "z", template: false
  end
end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  get "/seed", to: "notes#seed"
  get "/change", to: "notes#change"
  match "/c/record", to: "notes#record", via: [:get, :post]
  match "/c/etag_record", to: "notes#etag_record", via: [:get, :post]
  match "/c/list", to: "notes#list", via: [:get, :post]
  match "/c/loaded", to: "notes#loaded", via: [:get, :post]
  match "/c/pair", to: "notes#pair", via: [:get, :post]
  match "/c/text", to: "notes#text", via: [:get, :post]
  match "/c/strong", to: "notes#strong", via: [:get, :post]
  match "/c/weak", to: "notes#weak", via: [:get, :post]
  match "/c/dated", to: "notes#dated", via: [:get, :post]
  match "/c/both", to: "notes#both", via: [:get, :post]
  match "/c/store", to: "notes#store", via: [:get, :post]
  match "/c/none", to: "notes#none", via: [:get, :post]
  match "/c/view", to: "notes#view", via: [:get, :post]
  match "/c/fresh_record", to: "notes#fresh_record", via: [:get, :post]
  match "/c/stale_record", to: "notes#stale_record", via: [:get, :post]
  match "/c/stale_each", to: "notes#stale_each", via: [:get, :post]
  match "/c/forever", to: "notes#forever", via: [:get, :post]
  match "/c/understood", to: "notes#understood", via: [:get, :post]
  match "/c/after_no_store", to: "notes#after_no_store", via: [:get, :post]
  match "/c/shared", to: "notes#shared", via: [:get, :post]
  get "/u/one", to: "users#one"
end
"##);
    for (path, ..) in ANSWERS.iter().filter(|(path, ..)| !path.contains("stale")) {
        let action = &path[3..];
        app = app.write(&format!("app/views/notes/{action}.html.erb"), &format!("v {action}\n"));
    }
    app
}

/// Asks each page as `ANSWERS` lists it. `ask` answers a request's status, ETag and Last-Modified.
pub fn check(ask: &dyn Fn(&str, &[(&str, &str)]) -> (u16, String, String)) {
    ask("/seed", &[]);
    let mut held = Vec::new();
    for (path, modified, again, _) in ANSWERS {
        let (status, tag, at) = ask(path, &[]);
        assert_eq!((status, at.as_str()), (200, *modified), "{path}");
        let second = |given: bool, headers: &[(&str, &str)]| if given { ask(path, headers).0 } else { 0 };
        let got = [
            second(!tag.is_empty(), &[("If-None-Match", &tag)]),
            second(!at.is_empty(), &[("If-Modified-Since", &at)]),
            second(!at.is_empty(), &[("If-Modified-Since", "Mon, 05 Jan 2015 00:00:00 GMT")]),
            second(true, &[("If-None-Match", "\"zz\""), ("If-Modified-Since", if at.is_empty() { "Mon, 05 Jan 2015 00:00:00 GMT" } else { &at })]),
        ];
        assert_eq!(got, *again, "{path} {tag}");
        if let Some((_, want)) = TAGS.iter().find(|(p, _)| p == path) {
            assert_eq!(tag, *want, "{path}");
        }
        held.push(tag);
    }
    let (_, forever, _) = ask("/c/forever", &[]);
    assert_eq!(ask("/c/forever", &[("If-None-Match", &forever)]).0, 304);
    let (_, ann, _) = ask("/u/one", &[("X-User", "ann")]);
    assert_eq!(ask("/u/one", &[("X-User", "ann"), ("If-None-Match", &ann)]).0, 304);
    assert_eq!(ask("/u/one", &[("X-User", "bob"), ("If-None-Match", &ann)]).0, 200, "one user's ETag answered another");
    ask("/change", &[]);
    for ((path, _, _, after), tag) in ANSWERS.iter().zip(&held).filter(|(_, tag)| !tag.is_empty()) {
        assert_eq!(ask(path, &[("If-None-Match", tag)]).0, *after, "{path} after a change");
    }
}
