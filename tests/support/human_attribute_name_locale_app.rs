//! `Model.human_attribute_name` with a `locale:` or a `default:`, and under an app's own `human_attribute_name`
//! further up the model's ancestry (#2729). The answers are Rails 8.1.4's.

use super::emit_and_run;

const LOCALE: &str = "en:\n  activerecord:\n    attributes:\n      widget:\n        title: 'Issue'\n        body: 'Normal name'\n  activemodel:\n    attributes:\n      signup:\n        email: 'Mail'\nfr:\n  activemodel:\n    attributes:\n      signup:\n        email: 'Courriel'\n  attributes:\n    title: 'Titre'\n    profile:\n      name: 'Nom'\n";

fn base() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n")
        .write("app/models/signup.rb", "class Signup\n  include ActiveModel::Model\n\n  attr_accessor :email, :zip_code\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"title\"\n    t.string \"body\"\n  end\nend\n")
        .write("config/locales/en.yml", LOCALE)
}

pub fn locales() -> emit_and_run::Overlay {
    base().write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
}

pub fn overridden() -> emit_and_run::Overlay {
    base().write(
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n\n  def self.human_attribute_name(attr, options = {})\n    \"custom \" + attr.to_s\n  end\nend\n",
    )
}

pub const LOCALES: &str = r##"
def check(what, got, want)
  raise "#{what}: #{got.inspect}, not #{want.inspect}" unless got == want
end
body = [:body].first
title = [:title].first
check "body", Widget.human_attribute_name(body), "Normal name"
check "body in fr", Widget.human_attribute_name(body, locale: :fr), "Body"
check "title in fr", Widget.human_attribute_name(title, locale: "fr"), "Titre"
check "title, no locale", Widget.human_attribute_name(title, locale: nil), "Issue"
check "default", Widget.human_attribute_name("zip_code", default: "Z"), "Z"
check "named, with a default", Widget.human_attribute_name(body, default: "Z"), "Normal name"
check "a false default", Widget.human_attribute_name("zip_code", default: false), "Zip code"
check "unnamed", Widget.human_attribute_name("zip_code"), "Zip code"
email = [:email].first
zip = [:zip_code].first
check "a form object", [Signup.human_attribute_name(:email), Signup.human_attribute_name(email)], ["Mail", "Mail"]
check "a form object in fr", Signup.human_attribute_name(email, locale: :fr), "Courriel"
check "a form object, unnamed", [Signup.human_attribute_name(zip), Signup.human_attribute_name(zip, default: "Z")], ["Zip code", "Z"]
I18n.locale = :fr
check "a form object under fr", [Signup.human_attribute_name(:email), Signup.human_attribute_name(email)], ["Courriel", "Courriel"]
check "literal under fr", Widget.human_attribute_name(:title), "Titre"
check "body under fr", Widget.human_attribute_name(body), "Body"
check "en under fr", Widget.human_attribute_name(body, locale: :en), "Normal name"
I18n.locale = :en
puts "locales passed"
"##;

pub const OVERRIDDEN: &str = r##"
body = [:body].first
got = [Widget.human_attribute_name(body), Widget.human_attribute_name(:title)]
raise got.inspect unless got == ["custom body", "custom title"]
puts "override passed"
"##;
