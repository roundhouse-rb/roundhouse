//! What `default_url_options` gives goes into each URL a record or a `controller:`/`action:` hash names, as into a route helper's.
//! The expected lines are Rails 8.1.4's.

use super::emit_and_run;

const EXPECTED: &str = r##"/ 200 
href="/notes?locale=pl"
href="/notes/1?locale=pl"
href="/pl/memos/1"
href="/notes/1/edit?locale=pl"
href="/pl/memos/1/edit"
href="/pl/memos"
href="/?locale=pl"
href="http://www.example.com/notes?locale=pl"
action="/notes/1?locale=pl"
name="_method" value="delete"
action="/notes/1?locale=pl"
name="_method" value="patch"
action="/pl/memos/1"
name="_method" value="patch"
action="/notes?locale=pl"
href="/notes?locale=pl"
href="/notes?l=en&amp;locale=pl&amp;z=1"
href="/notes/4/edit?locale=pl&amp;q=1"
href="/notes/1?locale=pl"
href="/notes/1?locale=pl"
href="/notes/1?locale=pl"
href="/pl/memos/1/edit"
action="/notes/1?locale=pl"
name="_method" value="patch"
action="/notes?locale=pl"
action="/notes/1?locale=pl"
name="_method" value="delete"
action="/pl/memos/1"
name="_method" value="patch"
href="/notes?locale=pl"
href="/pl/memos"
action="/pl/memos"
/?l=en 200 
href="/notes?locale=en"
href="/notes/1?locale=en"
href="/en/memos/1"
href="/notes/1/edit?locale=en"
href="/en/memos/1/edit"
href="/en/memos"
href="/?locale=en"
href="http://www.example.com/notes?locale=en"
action="/notes/1?locale=en"
name="_method" value="delete"
action="/notes/1?locale=en"
name="_method" value="patch"
action="/en/memos/1"
name="_method" value="patch"
action="/notes?locale=en"
href="/notes?locale=en"
href="/notes?l=en&amp;locale=en&amp;z=1"
href="/notes/4/edit?locale=en&amp;q=1"
href="/notes/1?locale=en"
href="/notes/1?locale=en"
href="/notes/1?locale=en"
href="/en/memos/1/edit"
action="/notes/1?locale=en"
name="_method" value="patch"
action="/notes?locale=en"
action="/notes/1?locale=en"
name="_method" value="delete"
action="/en/memos/1"
name="_method" value="patch"
href="/notes?locale=en"
href="/en/memos"
action="/en/memos"
/notes/1 302 http://www.example.com/notes/1?locale=pl

/notes/1/edit 302 http://www.example.com/notes?locale=pl

/notes/new 302 http://www.example.com/notes?locale=pl

/memos 200 
/pl/memos/1
/pl/memos/1?b=2
/pl/memos/1
http://www.example.com/pl/memos/1
/notes?locale=pl&z=1
/notes?l=2&locale=pl
/notes/1
/notes/1?locale=fr
/notes?locale=pl#x
/notes.json?locale=pl
http://h.test/notes?locale=pl
/en/memos 200 
/pl/memos/1
/pl/memos/1?b=2
/pl/memos/1
http://www.example.com/pl/memos/1
/notes?locale=pl&z=1
/notes?l=2&locale=pl
/notes/1
/notes/1?locale=fr
/notes?locale=pl#x
/notes.json?locale=pl
http://h.test/notes?locale=pl
/en/memos?l=en 200 
/en/memos/1
/en/memos/1?b=2
/en/memos/1
http://www.example.com/en/memos/1
/notes?locale=en&z=1
/notes?l=2&locale=en
/notes/1
/notes/1?locale=fr
/notes?locale=en#x
/notes.json?locale=en
http://h.test/notes?locale=en
/pl/memos/1 302 http://www.example.com/pl/memos/1

"##;

const SCRIPT: &str = r##"Note.create!(title: "n")
Memo.create!(title: "m")
["/", "/?l=en", "/notes/1", "/notes/1/edit", "/notes/new", "/memos", "/en/memos", "/en/memos?l=en", "/pl/memos/1"].each do |path|
  at, q = path.split("?")
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => at, "SCRIPT_NAME" => "", "QUERY_STRING" => q.to_s, "HTTP_HOST" => "www.example.com", "SERVER_NAME" => "www.example.com", "SERVER_PORT" => "80", "REMOTE_ADDR" => "1.1.1.1", "CONTENT_LENGTH" => "0", "HTTP_ACCEPT" => "text/html", "rack.url_scheme" => "http", "rack.input" => StringIO.new("") }
  status, h, body = Main.run_rack(env)
  text = +""; body.each { |c| text << c.to_s }
  text = text.scan(/(?:href|action)="[^"]*"|name="_method" value="[^"]*"|value="[a-z]+" name="_method"/).join("\n") if text.include?("<")
  puts "#{path} #{status} #{h.to_h.transform_keys(&:downcase)["location"]}", (status == 200 ? text : "")
rescue Exception => e
  puts "#{path} RAISED #{e.class} #{e.message[0, 200]}"
end
"##;

#[test]
fn a_records_own_url_takes_default_url_options() {
    let run = emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", r##"class ApplicationController < ActionController::Base
  def default_url_options
    { locale: params[:l] || "pl" }
  end
end
"##)
        .write("app/controllers/notes_controller.rb", r##"class NotesController < ApplicationController
  def index
    @note = Note.find(1)
    @memo = Memo.find(1)
    @draft = Note.new
    @sketch = Memo.new
  end

  def show
    @note = Note.find(params[:id])
    redirect_to @note
  end

  def edit
    redirect_to notes_path
  end

  def new
    @note = Note.new
    redirect_to @note
  end
end
"##)
        .write("app/controllers/memos_controller.rb", r##"class MemosController < ApplicationController
  def index
    @memo = Memo.find(1)
    render plain: [memo_path(@memo), memo_path(@memo, b: 2), polymorphic_path(@memo), url_for(@memo), notes_path(z: 1), notes_path(l: 2), note_path(1, locale: nil), note_path(1, locale: "fr"), notes_path(anchor: "x"), notes_path(format: :json), notes_url(host: "h.test")].join("\n")
  end

  def show
    redirect_to Memo.find(params[:id])
  end
end
"##)
        .write("app/models/note.rb", r##"class Note < ApplicationRecord
end
"##)
        .write("app/models/memo.rb", r##"class Memo < ApplicationRecord
end
"##)
        .write("app/views/notes/index.html.erb", r##"<%= link_to "a", notes_path %>
<%= link_to "b", @note %>
<%= link_to "c", @memo %>
<%= link_to "d", edit_note_path(@note) %>
<%= link_to "e", [:edit, @memo] %>
<%= link_to "f", memos_path %>
<%= link_to "g", root_path %>
<%= link_to "h", notes_url %>
<%= button_to "i", @note, method: :delete, authenticity_token: false %>
<%= form_with model: @note, authenticity_token: false do |f| %><%= f.text_field :title %><% end %>
<%= form_with model: @memo, authenticity_token: false do |f| %><%= f.text_field :title %><% end %>
<%= form_with url: notes_path, method: :get do |f| %>x<% end %>
<%= link_to "j", controller: "notes", action: "index" %>
<%= link_to "k", notes_path(l: "en", z: 1) %>
<%= link_to "l", { controller: "notes", action: :edit, id: 4, q: 1 }, class: "x" %>
<%= link_to @note do %>m<% end %>
<%= link_to "n", [@note] %>
<%= url_for(@memo) %>
<%= link_to_if true, "o", @note %>
<%= link_to "p", polymorphic_path([:edit, @memo]) %>
<%= button_to "q1", @note, authenticity_token: false %>
<%= button_to "q2", @draft, authenticity_token: false %>
<%= button_to "q3", @note, method: :delete, authenticity_token: false %>
<%= button_to "q4", @memo, class: "b", authenticity_token: false %>
<%= link_to "q5", @draft %>
<%= link_to "q6", [@sketch] %>
<%= url_for(@sketch) %>
<%= form_with model: @sketch, authenticity_token: false do |f| %><%= f.text_field :title %><% end %>
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  resources :notes
  scope "(:locale)", locale: /en|pl/ do
    resources :memos
  end
  root "notes#index"
end
"##)
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"notes\" do |t|\n    t.string \"title\"\n  end\n  create_table \"memos\" do |t|\n    t.string \"title\"\n  end\nend\n")
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(EXPECTED), "{}", run.stdout);
}

/// The values travel as text, so a list among them is not read.
#[test]
fn a_list_in_default_url_options_is_reported() {
    let warnings = emit_and_run::real_blog()
        .edit("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base", "class ApplicationController < ActionController::Base\n  def default_url_options\n    { tags: [\"a\", \"b\"] }\n  end\n")
        .analyze_warnings(roundhouse::project::BuildTarget::Ruby);
    assert!(warnings.iter().any(|w| format!("{w:?}").contains("default_url_options")), "{warnings:?}");
}
