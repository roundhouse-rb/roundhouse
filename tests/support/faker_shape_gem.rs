//! A gem shaped as faker is: its entry requires its generators by a `Dir.glob` and puts its locale files on
//! `I18n.load_path`; `Base.parse` reads a translation's `#{Name.first_name}` / `#{creature}` tokens and calls each
//! through `Faker.const_get` and `send`. The Spinel tree compiles it from source, the tokens dispatched by name, and
//! leaves out a generator nothing reaches. Shared by `emit_and_run::faker_shape_gem` and the Spinel lane.

use super::emit_and_run;

const GEM: &str = "vendor/bundle/ruby/3.4.0/gems/faker-9.9.0/lib";

const ENTRY: &str = r##"mydir = __dir__

require 'i18n'

I18n.load_path += Dir[File.join(mydir, 'locales', '**/*.yml')]

module Faker
  class Base
    def self.translate(*args, **opts)
      I18n.translate(*args, **opts)
    end

    def self.fetch(key)
      fetched = translate("faker.#{key}")
      fetched.is_a?(Array) ? fetched.first : fetched
    end

    def self.parse(key)
        fetched = fetch(key)
        parts = fetched.scan(/(\(?)#\{([A-Za-z]+\.)?([^}]+)\}([^#]+)?/).map do |prefix, kls, meth, etc|
          cls = kls ? Faker.const_get(kls.chop) : self
          text = prefix
          text += if cls.respond_to?(meth)
                    cls.send(meth)
                  else
                    fetch("#{cls.to_s.split('::').last.downcase}.#{meth.downcase}")
                  end
          text + etc.to_s
        end
        parts.join
    end
  end
end

Dir.glob(File.join(mydir, 'faker', '/**/*.rb')).each { |file| require file }
"##;

const NAME: &str = "module Faker\n  class Name < Base\n    def self.first_name\n      fetch('name.first_name')\n    end\n\n    def self.last_name\n      fetch('name.last_name')\n    end\n\n    def self.name\n      parse('name.name')\n    end\n\n    private_class_method def self.nickname\n      'hidden'\n    end\n  end\nend\n";

const TEAM: &str = "module Faker\n  class Team < Base\n    def self.creature\n      fetch('team.creature')\n    end\n\n    def self.name\n      parse('team.name')\n    end\n  end\nend\n";

const NICK: &str = "module Faker\n  class Nick < Name\n    def self.first_name\n      fetch('nick.first_name')\n    end\n\n    def self.tag\n      parse('nick.tag')\n    end\n  end\nend\n";

const UNUSED: &str = "module Faker\n  class Gadget < Base\n    def self.word\n      fetch('gadget.word')\n    end\n\n    def self.name\n      parse('gadget.name')\n    end\n  end\nend\n";

const LOCALE: &str = "en:\n  faker:\n    name:\n      first_name: [Ann]\n      last_name: [Lee]\n      name: [\"#{first_name} #{last_name}\"]\n    team:\n      creature: [owls]\n      name: [\"#{Name.first_name} #{creature}\"]\n    nick:\n      first_name: [Zed]\n      nickname: [z]\n      tag: [\"#{Nick.last_name}#{Nick.nickname}!\"]\n    gadget:\n      word: [gizmo]\n      name: [\"#{word} #{plural}\"]\n      plural: [s]\n";

pub fn overlay() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    faker (9.9.0)\n      i18n (>= 1.8.11, < 2)\n    debug (1.11.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  faker\n")
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
        .write(&format!("{GEM}/faker.rb"), ENTRY)
        .write(&format!("{GEM}/faker/default/name.rb"), NAME)
        .write(&format!("{GEM}/faker/default/team.rb"), TEAM)
        .write(&format!("{GEM}/faker/default/nick.rb"), NICK)
        .write(&format!("{GEM}/faker/default/gadget.rb"), UNUSED)
        .write(&format!("{GEM}/locales/en/faker.yml"), LOCALE)
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.byline\n    Faker::Name.name + \" / \" + Faker::Team.name + \" / \" + Faker::Nick.name + \" / \" + Faker::Nick.tag\n  end\n\n",
        )
}

pub const ASSERTIONS: &str = r#"got = Article.byline
raise "got #{got.inspect}" unless got == "Ann Lee / Ann owls / Zed Lee / Leez!"
puts "faker shape OK"
"#;

const PET: &str = "module Faker\n  class Pet < Base\n    def self.nickname\n      'Rex'\n    end\n\n    def self.nickname(required)\n      required\n    end\n\n    def self.label\n      parse('pet.label')\n    end\n  end\nend\n";

/// Keyword parameters in a token's method: an optional one is no positional, and a required one is named in Ruby's
/// message.
const PET_KW: &str = "module Faker\n  class PetKw < Base\n    def self.styled(required, style: nil)\n      required\n    end\n\n    def self.keyed(required, key:)\n      required\n    end\n\n    def self.label\n      parse('pet_kw.label')\n    end\n  end\nend\n";

/// A generator whose last public definition of a token's method takes an argument: `respond_to?` finds it and
/// `send(meth)` raises Ruby's ArgumentError, where a translation fallback would hide the gem's error.
pub fn arity_overlay() -> emit_and_run::Overlay {
    overlay()
        .write(&format!("{GEM}/faker/default/pet.rb"), PET)
        .write(&format!("{GEM}/faker/default/pet_kw.rb"), PET_KW)
        .write(&format!("{GEM}/locales/en/pet_kw.yml"), "en:\n  faker:\n    pet_kw:\n      label: [\"#{styled} #{keyed}\"]\n")
        .write(&format!("{GEM}/locales/en/pet.yml"), "en:\n  faker:\n    pet:\n      label: [\"#{nickname}!\"]\n      nickname: [Fallback]\n")
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.pet_label\n    Faker::Pet.label\n  end\n\n  def self.pet_kw_label\n    Faker::PetKw.label\n  end\n\n",
        )
}

pub const ARITY_ASSERTIONS: &str = r#"begin
  got = Article.pet_label
  raise "answered #{got.inspect}"
rescue ArgumentError => e
  raise "message #{e.message.inspect}" unless e.message == "wrong number of arguments (given 0, expected 1)"
end
puts "faker arity OK"
"#;
