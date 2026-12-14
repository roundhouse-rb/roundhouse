//! A condition on an `includes`d belongs_to joins the target's table when
//! that table's name is a word SQLite lists as a keyword and still reads
//! bare: `groups`, the conventional table of a model named `Group`. The
//! JOIN names the table as it always did; the batch that preloads the
//! same association quotes it in its own SELECT, and that spelling stays
//! the batch's. The queries stand in app code, so the model's preload
//! methods are emitted.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write("app/models/group.rb", "class Group < ApplicationRecord\nend\n")
        .write("app/models/seat.rb", "class Seat < ApplicationRecord\n  belongs_to :group\nend\n")
        .write(
            "app/models/roster.rb",
            r##"class Roster
  def by_table
    Seat.order(:id).includes(:group).where(groups: { text: "g" }).map(&:id)
  end

  def referenced
    Seat.order(:id).includes(:group).references(:groups).where("groups.text = ?", "g").map(&:id)
  end

  def preloaded
    Seat.order(:id).includes(:group).map { |seat| seat.group.text }
  end
end
"##,
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema.define do
  create_table "groups", force: :cascade do |t|
    t.string "text"
  end
  create_table "seats", force: :cascade do |t|
    t.integer "group_id"
  end
end
"##,
        )
}

#[test]
fn an_included_belongs_to_joins_a_table_named_by_a_keyword_on_ruby() {
    app()
        .run_ruby(
            r##"g = Group.create!(text: "g")
other = Group.create!(text: "other")
seat = Seat.create!(group_id: g.id)
Seat.create!(group_id: other.id)
roster = Roster.new
by_table = roster.by_table
referenced = roster.referenced
raise "a hash condition on the table: #{by_table.inspect}, want #{[seat.id].inspect}" unless by_table == [seat.id]
raise "a string condition after references: #{referenced.inspect}, want #{[seat.id].inspect}" unless referenced == [seat.id]
raise "the preload alone: #{roster.preloaded.inspect}" unless roster.preloaded == ["g", "other"]
puts "probe passed"
"##,
        )
        .assert_passes();
}
