//! `new`, `create!` and `update` given a Hash whose keys are not written at
//! the call: a name with a public writer is assigned wherever the writer
//! comes from, any other raises `UnknownAttributeError`, as on Rails 8.1.4.1.
//! Before, a name the generated method did not read lost its value in silence.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n\n  def app_wide=(value)\n    @app_wide = value\n  end\n\n  def app_wide\n    @app_wide\n  end\nend\n",
        )
        .write(
            "app/models/concerns/nicknamed.rb",
            "module Nicknamed\n  def nick=(value)\n    @nick = value\n  end\n\n  def nick\n    @nick\n  end\nend\n",
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  include Nicknamed\n  attr_accessor :draft\n  attr_reader :read_only\n  accepts_nested_attributes_for :comments\n\n  def shown\n    [ title, draft, nick, app_wide ]\n  end\n\n  private def hidden=(value)\n    @hidden = value\n  end\n\n  public\n\n",
        )
        .write(
            "app/models/form.rb",
            r##"class Form
  BASE = { "title" => "Given", "body" => "A body that is long enough" }

  def self.built(extra)
    Article.new(BASE.merge(extra)).shown
  end

  def self.updated(extra)
    article = Article.create!(BASE)
    article.update(extra)
    article.shown
  end

  def self.saved(extra)
    Article.create!(BASE.merge(extra)).reload.comments.map(&:body)
  end

  def self.refused(extra)
    built(extra)
    "assigned"
  rescue ActiveModel::UnknownAttributeError => e
    e.message
  end

  def self.refused_update(extra)
    updated(extra)
    "assigned"
  rescue ActiveModel::UnknownAttributeError => e
    e.message
  end
end
"##,
        )
}

const SCRIPT: &str = r##"def check(name, got, want)
  raise "#{name}: #{got.inspect}, not #{want.inspect}" unless got == want
end
{ "draft" => ["Given", 1, nil, nil], "nick" => ["Given", nil, 1, nil], "app_wide" => ["Given", nil, nil, 1] }.each do |name, want|
  check("new #{name}", Form.built({ name => 1 }), want)
  check("update #{name}", Form.updated({ name => 1 }), want)
  check("update :#{name}", Form.updated({ name.to_sym => 1 }), want)
end
check("nested", Form.saved({ "comments_attributes" => [{ "commenter" => "a", "body" => "b" }] }), ["b"])
%w[nope read_only hidden errors title_was].each do |name|
  message = "unknown attribute '#{name}' for Article."
  check("new #{name}", Form.refused({ name => 1 }), message)
  check("update #{name}", Form.refused_update({ name.to_sym => 1 }), message)
end
check("nothing extra", Form.built({}), ["Given", nil, nil, nil])
puts "every name is assigned or refused"
"##;

#[test]
fn a_name_the_method_does_not_read_is_assigned_or_refused() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("every name is assigned or refused"), "{}", run.stdout);
}

/// Campfire's `room_class.create!(room_params)`: the permitted parameters come as the object that stands for them.
#[test]
fn permitted_parameters_are_taken_as_they_are() {
    let run = app()
        .write(
            "app/models/maker.rb",
            "class Maker\n  def self.make(kind, given)\n    kind.new(given).title\n  end\nend\n",
        )
        .run_ruby(
            r##"given = ArticleParams.from_raw({ "article" => { "title" => "Permitted", "body" => "A body that is long enough" } })
title = Maker.make(Article, given)
raise title.inspect unless title == "Permitted"
puts "permitted parameters are taken"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("permitted parameters are taken"), "{}", run.stdout);
}
