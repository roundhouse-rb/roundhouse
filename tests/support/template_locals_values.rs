//! What a template's `locals:` may hold and leave out: a render inside a value, and the defaults of the template's own
//! `locals:` header. Answers are Rails 8.1.4.1's.

use super::emit_and_run;

const CONTROLLER: &str = r#"class PagesController < ApplicationController
  def nested
    render :show, layout: false, locals: { slug: render_to_string(:heading, layout: false) }
  end

  def twice
    render :show, layout: false, locals: { slug: render_to_string(:show, layout: false, locals: { slug: render_to_string(:heading, layout: false) }) }
  end

  def defaulted
    render :declared, layout: false
  end

  def given
    render :declared, layout: false, locals: { title: "given" }
  end

  def given_nil
    render :declared, layout: false, locals: { title: nil }
  end

  def assigned
    render :assigns, layout: false
  end

  def assigned_given
    render :assigns, layout: false, locals: { title: "given" }
  end

  def chained
    render :chain, layout: false, locals: { a: "x" }
  end
end
"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  resources :articles do",
            "  %w[nested twice defaulted given given_nil assigned assigned_given chained].each { |name| get name, to: \"pages##{name}\" }\n  resources :articles do",
        )
        .write("app/controllers/pages_controller.rb", CONTROLLER)
        .write("app/views/pages/show.html.erb", "[<%= slug %>]")
        .write("app/views/pages/heading.html.erb", "HEAD")
        .write("app/views/pages/declared.html.erb", "<%# locals: (title: \"dflt\") %>\n<%= title.inspect %>")
        .write("app/views/pages/assigns.html.erb", "<%# locals: (title: \"dflt\") %>\n<%= title %>|<%= local_assigns.key?(:title) %>|<%= local_assigns[:title].inspect %>")
        .write("app/views/pages/chain.html.erb", "<%# locals: (a:, b: \"#{a}y\", c: \"#{b}!\") %>\n<%= a %>,<%= b %>,<%= c %>")
}

pub const SCRIPT: &str = r##"
def check(action, want)
  controller = PagesController.new
  controller.params = {}
  controller.process_action(action)
  got = controller.body.to_s.strip
  raise "#{action}: #{got.inspect} (want #{want.inspect})" unless got == want
end
check(:nested, "[HEAD]")
check(:twice, "[[HEAD]]")
check(:defaulted, "&quot;dflt&quot;")
check(:given, "&quot;given&quot;")
check(:given_nil, "nil")
check(:chained, "x,xy,xy!")
check(:assigned, "dflt|false|nil")
check(:assigned_given, "given|true|&quot;given&quot;")
puts "template locals: passed"
"##;
