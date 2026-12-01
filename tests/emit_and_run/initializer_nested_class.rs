use super::emit_and_run;

/// A class nested in a module an initializer defines (`SiteSettings::Hosts`) loads with that module at boot, so a read
/// of it from the app is as live as one of the module: it is kept with its root, written nested or compact. An unread
/// root and its classes (which read a constant nothing defines) are still left out, and a namespace a kept class's
/// superclass sits in (`Support`, whose `PREFIX` `Support::Base` reads) is kept with it. A class nested in a core
/// class's reopen (`String::InitializerProbe`) is that class's, not the initializer's, read or not.
#[test]
fn an_initializer_modules_nested_class_is_kept_with_it() {
    emit_and_run::real_blog()
        .write(
            "config/initializers/site_settings.rb",
            "module SiteSettings\n  class Hosts < Support::Base\n    def self.primary\n      \"https://example.test\"\n    end\n  end\nend\n\nclass SiteSettings::Mirror\n  def self.host\n    \"https://mirror.test\"\n  end\nend\n",
        )
        .write("config/initializers/a_support.rb", "module Support\n  PREFIX = \"site\"\n\n  class Base\n    def self.prefix\n      PREFIX\n    end\n  end\nend\n")
        .write("config/initializers/rooted.rb", "module ::RootedSettings\n  class Hosts\n    def self.primary\n      \"rooted\"\n    end\n  end\nend\n")
        .write("config/initializers/core_reopen.rb", "class String\n  class InitializerProbe\n    def self.call\n      Missing.call\n    end\n  end\nend\n")
        .write("config/initializers/unread.rb", "module UnreadSettings\n  class Hosts\n    def self.primary\n      Missing.call\n    end\n  end\nend\n")
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.site_hosts\n    [SiteSettings::Hosts.primary, SiteSettings::Mirror.host, SiteSettings::Hosts.prefix, String.new(\"s\"), RootedSettings::Hosts.primary]\n  end\n\n",
        )
        .run_ruby(
            r#"got = Article.site_hosts
raise "got: #{got.inspect}" unless got == ["https://example.test", "https://mirror.test", "site", "s", "rooted"]
puts "PASS"
"#,
        )
        .assert_passes();
}
