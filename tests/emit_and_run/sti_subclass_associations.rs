use super::sti_subclass_associations_app::{SCRIPT, app};

#[test]
fn a_subclass_s_associations_are_its_own_records() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("subclass associations passed"), "{}", run.stdout);
}

/// `::Photo` is not the `Item::Photo` beside it. Not in the native half: Spinel takes the one for the other there, for a model's
/// own association as well, and raises.
#[test]
fn a_rooted_target_is_not_the_class_of_its_name_inside_the_model() {
    let run = app()
        .edit("db/schema.rb", "  create_table \"seats\" do |t|\n", "  create_table \"item_photos\" do |t|\n    t.integer \"item_id\"\n    t.string \"name\"\n  end\n  create_table \"seats\" do |t|\n")
        .write("app/models/item/photo.rb", "class Item::Photo < ApplicationRecord\n  self.table_name = \"item_photos\"\nend\n")
        .write("app/models/item_run.rb", "class ItemRun\n  def self.lines\n    loose = LooseItem.create!(name: \"l\")\n    loose.notes.create!(name: \"n\")\n    Item::Photo.create!(name: \"inside\", item_id: loose.id)\n    lines = [loose.notes.first.class.name, LooseItem.find(loose.id).notes.map(&:name)]\n    loose.destroy\n    lines << Item::Photo.pluck(:item_id).map(&:nil?) << Photo.pluck(:item_id)\n  end\nend\n")
        .run_ruby("p ItemRun.lines\n");
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "[\"Photo\", [\"n\"], [false], [nil]]");
}

/// Rails runs the hook first, on rows that are still there; here it would run after them.
#[test]
fn a_dependent_that_a_hook_precedes_is_reported() {
    let ticket = |before: &str, after: &str| format!("class TicketItem < Item\n{before}  has_many :photos, dependent: :destroy\n{after}end\n");
    let hook = "  before_destroy { throw :abort if photos.any? }\n";
    let errors = |ticket: String, vip: &str| {
        let app = app().write("app/models/ticket_item.rb", &ticket).write("app/models/vip_item.rb", vip).write("app/models/item_run.rb", "class ItemRun\nend\n");
        let app = app.write("app/models/concerns/keeping.rb", "module Keeping\n  extend ActiveSupport::Concern\n\n  included do\n    before_destroy :keep\n  end\n\n  def keep = nil\nend\n");
        let app = app.write("app/models/concerns/holding.rb", "module Holding\n  extend ActiveSupport::Concern\n\n  included do\n    before_destroy { throw :abort if name == \"held\" }\n  end\nend\n");
        app.emit(roundhouse::project::BuildTarget::Ruby).1.join("\n")
    };
    let plain = "class VipItem < TicketItem\nend\n";
    let vip = "class VipItem < TicketItem\n  has_many :extras, class_name: \"Photo\", foreign_key: :item_id, dependent: :destroy\nend\n";
    let mut silent = Vec::new();
    for (what, ticket, vip) in [
        ("before it", ticket(hook, ""), plain),
        ("prepended", ticket("", "  before_destroy :keep, prepend: true\n  def keep = nil\n"), plain),
        ("around", ticket("  around_destroy :keep\n  def keep = yield\n", ""), plain),
        ("a concern's", ticket("  include Keeping\n", ""), plain),
        ("a concern's block", ticket("  include Holding\n", ""), plain),
        ("a class between", format!("class TicketItem < Item\n{hook}  has_many :photos\nend\n"), vip),
    ] {
        if !errors(ticket, vip).contains("has_many") {
            silent.push(what);
        }
    }
    let photos = |options: &str| format!("class TicketItem < Item\n  has_many :photos{options}\nend\n");
    for (what, ticket) in [
        ("a reopened class", format!("class TicketItem < Item\n{hook}end\n\nclass TicketItem < Item\n  has_many :photos, dependent: :destroy\nend\n")),
        ("a reopening with no superclass", format!("class TicketItem < Item\nend\n\nclass TicketItem\n{hook}end\n\nclass TicketItem < Item\n  has_many :photos, dependent: :destroy\nend\n")),
        ("a scope that is no query", photos(", -> { where(name: \"p\") if true }")),
        ("a block's include", photos(" do\n    include Keeping\n  end")),
        ("an owner's scope", photos(", ->(item) { where(name: item.name) }, dependent: :delete_all")),
        ("a scope", photos(", -> { where(name: \"p\") }, dependent: :destroy")),
        ("a computed class", photos(", class_name: Photo.name")),
        ("options from elsewhere", photos(", **OPTIONS")),
        ("an inverse's key", photos(", inverse_of: :parent")),
    ] {
        if !errors(ticket, plain).contains("has_many") {
            silent.push(what);
        }
    }
    let app = app().write("app/models/item_run.rb", "class ItemRun\nend\n").write("app/models/ticket_item/keeping.rb", &format!("class TicketItem\n{hook}end\n"));
    if !app.write("app/models/ticket_item.rb", &ticket("", "")).emit(roundhouse::project::BuildTarget::Ruby).1.join("\n").contains("has_many") {
        silent.push("another file's reopening");
    }
    assert!(silent.is_empty(), "{silent:?}");
}

/// An option or a name that is not read as Rails reads it would leave a default, and a `dependent:` would act on the rows of that.
#[test]
fn an_association_that_is_not_read_whole_is_reported() {
    let class = |body: &str| format!("class TicketItem < Item\n{body}end\n");
    let photo = "class Photo < ApplicationRecord\nend\n";
    let mut silent = Vec::new();
    for (what, body) in [
        ("a constant key", "  FK = :item_id\n  has_many :photos, foreign_key: FK, dependent: :delete_all\n"),
        ("a constant owner key", "  PK = :code\n  has_many :photos, primary_key: PK, dependent: :destroy\n"),
        ("a constant inverse", "  INV = :boss\n  has_many :photos, inverse_of: INV, dependent: :destroy\n"),
        ("a through in a string", "  has_many :photos, through: \"links\", dependent: :delete_all\n"),
        ("an interface in a string", "  has_many :uploads, as: \"owner\", foreign_key: :owner_id, dependent: :delete_all\n"),
        ("a computed option", "  OPT = :class_name\n  has_many :photos, OPT => \"Upload\", dependent: :destroy\n"),
        ("an option not known here", "  has_many :photos, anonymous_class: Upload, dependent: :destroy\n"),
        ("a composite key", "  has_many :photos, foreign_key: [:item_id, :ticket_item_id], primary_key: [:code, :id], dependent: :delete_all\n"),
        ("a composite owner", "  query_constraints :code, :id\n  has_many :photos, dependent: :destroy\n"),
        ("another model_name", "  def self.model_name = Item.model_name\n  has_many :photos, dependent: :destroy\n"),
        ("a reader of its own", "  has_many :photos, dependent: :destroy\n  def photos = Photo.all\n"),
        ("a reader from a module", "  include Showing\n  has_many :photos, dependent: :destroy\n"),
        ("a reader from a module's module", "  include Shown\n  has_many :photos, dependent: :destroy\n"),
        ("a has_many of its own", "  def self.has_many(name, **options) = nil\n  has_many :photos, dependent: :destroy\n"),
        ("a scope from elsewhere", "  has_many :photos, SCOPE, dependent: :destroy\n"),
    ] {
        // The modules only where the case is about them: a reader in one declines any `photos`.
        let mut app = app().write("app/models/item_run.rb", "class ItemRun\nend\n");
        if what.starts_with("a reader from") {
            app = app.write("app/models/concerns/showing.rb", "module Showing\n  def photos = Photo.all\nend\n");
            app = app.write("app/models/concerns/shown.rb", "module Shown\n  include Showing\nend\n");
        }
        if !app.write("app/models/ticket_item.rb", &class(body)).emit(roundhouse::project::BuildTarget::Ruby).1.join("\n").contains("has_many") {
            silent.push(what);
        }
    }
    for (what, path, text) in [
        ("an acronym", "app/models/api_item.rb", "class APIItem < Item\n  has_many :photos, foreign_key: :item_id, dependent: :delete_all\nend\n"),
        ("a nearer subclass of a model", "app/models/ticket_item/photo.rb", "class TicketItem::Photo < Upload\nend\n"),
        ("a nearer class that is no model", "app/models/ticket_item/photo.rb", "class TicketItem::Photo\nend\n"),
        ("a reader of a class below", "app/models/vip_item.rb", "class VipItem < TicketItem\n  def photos = Photo.all\nend\n"),
    ] {
        let app = app().write("app/models/item_run.rb", "class ItemRun\nend\n").write("app/models/photo.rb", photo).write("app/models/ticket_item.rb", &class("  has_many :photos, dependent: :destroy\n"));
        if !app.write(path, text).emit(roundhouse::project::BuildTarget::Ruby).1.join("\n").contains("has_many") {
            silent.push(what);
        }
    }
    // `McDonaldItem` is `mcdonald_item` once the app says so.
    let app = app().write("app/models/item_run.rb", "class ItemRun\nend\n").write("config/initializers/inflections.rb", "ActiveSupport::Inflector.inflections(:en) do |inflect|\n  inflect.acronym \"McDonald\"\nend\n");
    let own = "class McDonaldItem < Item\n  has_many :photos, foreign_key: :item_id, dependent: :delete_all\nend\n";
    if !app.write("app/models/mcdonald_item.rb", own).emit(roundhouse::project::BuildTarget::Ruby).1.join("\n").contains("has_many") {
        silent.push("the app's acronym");
    }
    assert!(silent.is_empty(), "{silent:?}");
}
