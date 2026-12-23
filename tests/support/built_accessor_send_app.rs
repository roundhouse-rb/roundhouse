//! A model's accessors read and written by a name built when it runs, beside a method of the same shape.
//! Shared by `emit_and_run::built_accessor_send` (ruby) and `spinel_toolchain::built_accessor_send`.

use super::emit_and_run;

const BODY: &str = r#"  validates :title, presence: true

  COLS = %w[devices theme].freeze
  LISTED = %i[permissions_first permissions_second].freeze
  attr_accessor :permissions_devices
  attr_accessor *LISTED
  alias_attribute :permissions_heading, :title
  has_many :permissions_comments, class_name: "Comment", foreign_key: :article_id

  def permissions_theme
    @permissions_theme
  end

  def permissions_theme=(value)
    @permissions_theme = value
  end

  def fill_permissions
    COLS.each { |c| send(:"permissions_#{c}=", "invisible") if send(:"permissions_#{c}").nil? }
    COLS.map { |c| send(:"permissions_#{c}") }
  end

  def permission(name)
    send(:"permissions_#{name}")
  end
"#;

pub const SCRIPT: &str = r#"a = Article.new(title: "Heading", body: "A body long enough")
a.permissions_theme = "dark"
a.permissions_first = 1
got = [a.fill_permissions, a.permission("first"), a.permission("heading"), a.permission("comments").to_a]
raise "got #{got.inspect}" unless got == [["invisible", "dark"], 1, "Heading", []]
refused = begin
  a.permission("missing")
  false
rescue NoMethodError
  true
end
raise "missing" unless refused
puts "built accessor passed"
"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit("app/models/article.rb", "  validates :title, presence: true\n", BODY)
}
