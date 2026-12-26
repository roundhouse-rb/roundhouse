//! What a has_many is told to `delete`, `destroy`, `clear` or `delete_all`, and a `through:` one to take by `<<`. A
//! `through:` one deleted the records rather than the rows of the join, a scoped one deleted the rows it should unlink,
//! and `clear`, `delete` and `<<` changed nothing in the table. The expected values are Active Record 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "posts", force: :cascade do |t|
    t.string "name"
    t.integer "notes_count", default: 0
  end
  create_table "labels", force: :cascade do |t|
    t.string "name"
  end
  create_table "links", force: :cascade do |t|
    t.integer "post_id"
    t.integer "label_id"
  end
  create_table "notes", force: :cascade do |t|
    t.integer "post_id"
    t.string "name"
  end
  create_table "lines", force: :cascade do |t|
    t.integer "post_id"
    t.string "name"
  end
  create_table "logs", force: :cascade do |t|
    t.integer "subject_id"
    t.string "subject_type"
    t.string "name"
  end
end
"##;

const POST: &str = r##"class Post < ApplicationRecord
  has_many :links
  has_many :labels, through: :links
  has_many :kept_labels, through: :links, source: :label, dependent: :destroy
  has_many :notes, -> { order(:name) }
  has_many :lines, dependent: :destroy
  has_many :logs, as: :subject
  accepts_nested_attributes_for :lines

  def append(label)
    labels << label
    [labels.map(&:id).sort, Link.where(post_id: id).count]
  end

  def self.append_to_new(label)
    post = new(name: "N")
    post.labels << label
    post.save!
    [post.reload.labels.map(&:id), Link.where(post_id: post.id).count]
  end

  def unlabel(label)
    labels.delete(label)
    [labels.to_a.size, Link.count, Label.count]
  end

  def destroy_label(label)
    labels.destroy(label)
    [labels.to_a.size, Link.count, Label.count]
  end

  def clear_labels
    labels.clear
    [labels.to_a.size, Link.count, Label.count]
  end

  def delete_labels
    labels.delete_all
    [labels.to_a.size, Link.count, Label.count]
  end

  def destroy_labels
    labels.destroy_all
    [labels.to_a.size, Link.count, Label.count]
  end

  def delete_notes
    count = notes.delete_all
    [count, Note.count, Note.where(post_id: nil).count, notes_count, reload.notes_count]
  end

  def delete_note(note)
    notes.delete(note)
    [Note.count, note.reload.post_id, notes.map(&:id), reload.notes_count]
  end

  def delete_two(first, second)
    notes.delete(first, second)
    [Note.count, notes.to_a.size]
  end

  def delete_list(list)
    notes.delete(list)
    [Note.count, notes.to_a.size]
  end

  def destroy_note(note)
    notes.destroy(note)
    [Note.count, notes.map(&:id), reload.notes_count]
  end

  def clear_notes
    notes.clear
    [Note.count, notes.to_a.size]
  end

  def delete_line(line)
    lines.delete(line)
    [Line.count, Log.where(name: "gone").count, lines.map(&:id)]
  end

  def clear_lines
    lines.clear
    [Line.count, Log.where(name: "gone").count, lines.to_a.size]
  end

  def drop_built
    line = lines.build(name: "x")
    lines.delete(line)
    [save, Line.count]
  end

  def delete_ids
    ids = [2]
    notes.delete(*ids)
    notes.map(&:id)
  end

  def delete_note_ids
    notes.delete(1, 2)
    notes.map(&:id)
  end

  def destroy_other(id)
    lines.destroy(Integer(id))
  rescue ActiveRecord::RecordNotFound
    Line.count
  end

  def cleared
    [labels.clear.empty?, notes.clear.to_a]
  end

  def drop_staged
    label = labels.build(name: "s")
    labels.delete(label)
    [save, Label.count, Link.count]
  end

  def bulk_kept
    kept_labels.delete_all
    [Link.count, Log.where(name: "unlinked").count]
  end

  def delete_kept(label)
    kept_labels.delete(label)
    [Link.count, Log.where(name: "unlinked").count]
  end

  def replace_failing
    self.labels = [Label.new(name: "")]
    "saved"
  rescue ActiveRecord::RecordInvalid => e
    [e.message, Link.count]
  end

  def built_errors
    lines.build(name: "")
    [valid?, errors.full_messages, save]
  end

  def delete_logs
    logs.delete_all
    Log.pluck(:subject_id, :subject_type)
  end
end
"##;

const LABEL: &str = r##"class Label < ApplicationRecord
  has_many :links
  validates :name, presence: true
end
"##;

const LINK: &str = r##"class Link < ApplicationRecord
  belongs_to :post
  belongs_to :label
  after_destroy { Log.create!(name: "unlinked") }
end
"##;

const NOTE: &str = r##"class Note < ApplicationRecord
  belongs_to :post, optional: true, counter_cache: true
end
"##;

const LINE: &str = r##"class Line < ApplicationRecord
  belongs_to :post
  validates :name, presence: true
  after_destroy { Log.create!(name: "gone") }
end
"##;

const LOG: &str = r##"class Log < ApplicationRecord
  belongs_to :subject, polymorphic: true, optional: true
end
"##;

pub const SCRIPT: &str = r##"def fresh
  Link.delete_all
  Label.delete_all
  Note.delete_all
  Line.delete_all
  Log.delete_all
  Post.delete_all
  post = Post.create!(id: 1, name: "P")
  Label.create!(id: 1, name: "a")
  Label.create!(id: 2, name: "b")
  Link.create!(post_id: 1, label_id: 1)
  Note.create!(id: 1, post_id: 1, name: "n1")
  Note.create!(id: 2, post_id: 1, name: "n2")
  Line.create!(id: 1, post_id: 1, name: "l1")
  Line.create!(id: 2, post_id: 1, name: "l2")
  Log.create!(id: 1, subject_id: post.id, subject_type: "Post", name: "g1")
  Post.find(1)
end

def same(label, got, want)
  raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
end

same "append", fresh.append(Label.find(2)), [[1, 2], 2]
fresh
same "append to a new owner", Post.append_to_new(Label.find(2)), [[2], 1]
same "delete through", fresh.unlabel(Label.find(1)), [0, 0, 2]
same "destroy through", fresh.destroy_label(Label.find(1)), [0, 0, 2]
same "clear through", fresh.clear_labels, [0, 0, 2]
same "delete_all through", fresh.delete_labels, [0, 0, 2]
same "destroy_all through", fresh.destroy_labels, [0, 0, 2]
same "delete_all", fresh.delete_notes, [2, 2, 2, 0, 0]
same "delete", fresh.delete_note(Note.find(1)), [2, nil, [2], 1]
same "delete two", fresh.delete_two(Note.find(1), Note.find(2)), [2, 0]
same "delete a list", fresh.delete_list([Note.find(1), Note.find(2)]), [2, 0]
same "destroy", fresh.destroy_note(Note.find(1)), [1, [2], 1]
same "clear", fresh.clear_notes, [2, 0]
same "delete, dependent destroy", fresh.delete_line(Line.find(1)), [1, 1, [2]]
same "clear, dependent destroy", fresh.clear_lines, [0, 0, 0]
same "delete one built", fresh.drop_built, [true, 2]
same "a built one's errors", Post.new(name: "Z").built_errors, [false, ["Lines name can't be blank"], false]
same "delete_all, polymorphic", fresh.delete_logs, [[nil, nil]]
same "delete by ids", fresh.delete_ids, [1]
same "delete two ids", fresh.delete_note_ids, []
fresh
other = Post.create!(id: 2, name: "O")
same "destroy another's by id", other.destroy_other("1"), 2
same "clear answers the association", fresh.cleared, [true, []]
same "delete one staged", fresh.drop_staged, [true, 2, 1]
same "delete_all, through dependent destroy", fresh.bulk_kept, [0, 0]
same "delete, through dependent destroy", fresh.delete_kept(Label.find(1)), [0, 1]
same "a replacement that fails", fresh.replace_failing, ["Validation failed: Name can't be blank", 1]
puts "collection writes passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/post.rb", POST)
        .write("app/models/label.rb", LABEL)
        .write("app/models/link.rb", LINK)
        .write("app/models/note.rb", NOTE)
        .write("app/models/line.rb", LINE)
        .write("app/models/log.rb", LOG)
}
