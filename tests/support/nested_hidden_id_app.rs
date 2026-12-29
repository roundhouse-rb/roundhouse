//! `fields_for` over nested attributes whose body writes the hidden id under a condition. Rails adds it after a body that did
//! not, unless that body showed nothing. Expected values: Rails 8.1.4, in ERB and HAML.

use super::emit_and_run::{Overlay, real_blog};

pub fn app() -> Overlay {
    let mut app = real_blog()
        .edit("db/schema.rb", "  create_table \"comments\", force: :cascade do |t|", TABLES)
        .write("app/models/shelf.rb", "class Shelf < ApplicationRecord\n  has_many :books\n  accepts_nested_attributes_for :books\nend\n")
        .write("app/models/book.rb", "class Book < ApplicationRecord\n  belongs_to :shelf\nend\n");
    for (name, body) in FORMS {
        app = app.write(
            &format!("app/views/shelves/_{name}.html.erb"),
            &format!("<%= form_with(model: shelf, url: \"/s\") do |f| %><%= f.fields_for :books do |b| %>{body}<% end %><% end %>"),
        );
    }
    app
}

const TABLES: &str = r##"  create_table "shelves", force: :cascade do |t|
    t.string "name"
  end

  create_table "books", force: :cascade do |t|
    t.integer "shelf_id"
    t.string "title"
  end

  create_table "comments", force: :cascade do |t|"##;

const FORMS: &[(&str, &str)] = &[
    ("alone", r##"<% if b.object.title == "a" %><b>x</b><%= b.hidden_field :id %><% end %>"##),
    ("beside", r##"x<% if b.object.title == "a" %><%= b.hidden_field :id %><% end %>"##),
    ("before_end", r##"<% if b.object.title == "a" %><%= b.hidden_field :id %><% end %>y"##),
    ("either", r##"<% if b.object.title == "a" %><%= b.hidden_field :id %><% else %>z<% end %>"##),
    ("nested", r##"<% if b.object.title != "c" %><i>n</i><% if b.object.title == "a" %><%= b.hidden_field :id %><% end %><% end %>"##),
    ("looped", r##"<% [1].each do |n| %><%= n %><% if b.object.title == "a" %><%= b.hidden_field :id %><% end %><% end %>"##),
    ("blank_last", r##"<% if b.object.title == "a" %><%= b.hidden_field :id %><% else %> <% end %>"##),
    ("blank_inside", r##"<% if b.object.title == "a" %><%= b.hidden_field :id %><% else %> <% end %><% n = 1 %>"##),
    ("skipped", r##"<% [1].each do |n| %><% next if b.object.title == "b" %>x<% if b.object.title == "a" %><%= b.hidden_field :id %><% end %><% end %>"##),
    ("inline_last", r##"<%= b.hidden_field :id if b.object.title == "a" %>"##),
    ("inline", r##"<%= b.hidden_field :id if b.object.title == "a" %><% n = 1 %>"##),
    ("shadowed", r##"<% if b.object.title == "a" %><%= b.hidden_field :id %><% end %><% [1].each do |b| %>x<% end %>"##),
    ("captured", r##"<% content_for :kept do %>x<% end %><% if b.object.title == "a" %><%= b.hidden_field :id %><% end %>"##),
];

pub const SCRIPT: &str = r##"shelf = Shelf.create!(name: "s")
%w[a b c].each { |title| Book.create!(shelf_id: shelf.id, title: title) }
def ids(name)
  io = +""
  yield io
  "#{name}=" + io.scan(/value="(\d+)" name="shelf\[books_attributes\]\[\d+\]\[id\]"/).flatten.join(",")
end
got = []
got << ids("alone") { |io| Views::Shelves.alone_into(io, shelf, nil, nil) }
got << ids("beside") { |io| Views::Shelves.beside_into(io, shelf, nil, nil) }
got << ids("before_end") { |io| Views::Shelves.before_end_into(io, shelf, nil, nil) }
got << ids("either") { |io| Views::Shelves.either_into(io, shelf, nil, nil) }
got << ids("nested") { |io| Views::Shelves.nested_into(io, shelf, nil, nil) }
got << ids("looped") { |io| Views::Shelves.looped_into(io, shelf, nil, nil) }
got << ids("blank_last") { |io| Views::Shelves.blank_last_into(io, shelf, nil, nil) }
got << ids("blank_inside") { |io| Views::Shelves.blank_inside_into(io, shelf, nil, nil) }
got << ids("skipped") { |io| Views::Shelves.skipped_into(io, shelf, nil, nil) }
got << ids("inline_last") { |io| Views::Shelves.inline_last_into(io, shelf, nil, nil) }
got << ids("inline") { |io| Views::Shelves.inline_into(io, shelf, nil, nil) }
got << ids("shadowed") { |io| Views::Shelves.shadowed_into(io, shelf, nil, nil) }
got << ids("captured") { |io| Views::Shelves.captured_into(io, shelf, nil, nil) }
want = ["alone=1", "beside=1,2,3", "before_end=1,2,3", "either=1,2,3", "nested=1,2", "looped=1,2,3", "blank_last=1,2,3", "blank_inside=1", "skipped=1,3", "inline_last=1", "inline=1", "shadowed=1,2,3", "captured=1"]
raise got.inspect unless got == want
puts "hidden id passed"
"##;
