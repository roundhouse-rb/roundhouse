//! An `after_initialize` callback of an abstract class runs for every model
//! below it, and the lambda form runs like a block. Both were dropped with no
//! error. Every answer is compared with Rails'.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/prerequisite.rs"]
mod prerequisite;

const SCHEMA: &str = "ActiveRecord::Schema.define do
  create_table :notes do |t|
    t.string :title
    t.string :body
  end
  create_table :users do |t|
    t.string :name
  end
  create_table :items do |t|
    t.string :type
    t.string :title
    t.string :label
    t.integer :user_id
  end
  create_table :tags do |t|
    t.string :name
    t.string :code
    t.string :owner_type
    t.integer :owner_id
  end
  create_table :gifts do |t|
    t.string :name
    t.string :account
    t.integer :user_id, default: 7
    t.integer :giver_id, null: false, default: 8
    t.string :owner_type, default: \"Item\"
    t.integer :owner_id, default: 9
  end
  create_table :bills do |t|
    t.string :title
    t.integer :user_id
    t.integer :payer_id
  end
  create_table :slips do |t|
    t.integer :user_id, null: false
  end
end
";

const APPLICATION_RECORD: &str = "class ApplicationRecord < ActiveRecord::Base
  primary_abstract_class
  after_initialize -> { step(\"app\") }

  def step(name)
    @steps = steps + name + \" \"
  end

  def steps = @steps.to_s
end
";

// Registers nothing of its own.
const NOTE: &str = "class Note < ApplicationRecord
end
";

const USER: &str = "class User < ApplicationRecord
  has_many :items
end
";

const TRACKED: &str = "class Tracked < ApplicationRecord
  self.abstract_class = true
  after_initialize :track
  after_initialize(if: :new_record?) { step(\"new\") }

  private

  def track
    step(\"tracked\")
  end
end
";

// Between the callbacks' class and the model.
const OWNED: &str = "class Owned < Tracked
  self.abstract_class = true
end
";

const ITEM: &str = "class Item < Owned
  belongs_to :user, optional: true
  after_initialize do
    step(\"own\" + type.to_s)
    self.label ||= [title, user_id.to_i > 0].join(\" \")
  end
end
";

const SALE: &str = "class Sale < Item
end
";

const NAMED: &str = "class Named < ApplicationRecord
  self.abstract_class = true
  after_initialize { step(type.to_s + label.to_s) }
end
";

const HIRE: &str = "class Hire < Named
  self.table_name = \"items\"
end
";

// The callback it inherits sees its name and default.
const RENTAL: &str = "class Rental < Hire
  attribute :label, default: \"rented\"
end
";

// Takes no second argument.
const MADE: &str = "class Made < ApplicationRecord
  self.table_name = \"notes\"
  after_initialize { self.body ||= \"made\" }

  def self.new(attrs = {})
    super(attrs)
  end
end
";

const TAG: &str = "class Tag < ApplicationRecord
  belongs_to :owner, polymorphic: true, optional: true
  after_initialize -> { self.code ||= name.to_s.upcase }, if: -> { name != \"raw\" }
end
";

// The constructor of `Draft` is a generated one, and its table has no `type`.
const MEMO: &str = "class Memo < ApplicationRecord
  self.table_name = \"notes\"
  after_initialize -> { step(title.to_s + body.to_s) }
end
";

const DRAFT: &str = "class Draft < Memo
  attribute :body, default: \"draft\"
end
";

const SKETCH: &str = "class Sketch < Draft
end
";

// Rails gives the new record a list for this column.
const BASKET: &str = "class Basket < ApplicationRecord
  self.table_name = \"notes\"
  serialize :body, type: Array, coder: YAML
  after_initialize -> { step([id, title, body.size].inspect) }
end
";

const PARCEL: &str = "class Parcel < ApplicationRecord
  self.table_name = \"notes\"
  serialize :body, coder: JSON
  after_initialize -> { step(title.to_s + body.inspect) }
end
";

const LINKED: &str = "class Linked < ApplicationRecord
  self.abstract_class = true
  belongs_to :user, optional: true
  belongs_to :owner, polymorphic: true, optional: true
end
";

// The keys have defaults.
const GIFT: &str = "class Gift < Linked
  belongs_to :giver, class_name: \"User\", optional: true
  belongs_to :owner, polymorphic: true, optional: true
  after_initialize -> { step([user_id, giver_id, owner_type, owner_id, account].inspect) }
end
";

const TREAT: &str = "class Treat < Gift
  attribute :user_id, default: 5
end
";

const MEMBER: &str = "class Member < Linked
  self.table_name = \"gifts\"
  after_initialize -> { self.name ||= user.name if user }

  def user_id
    super || (self.user_id = nil)
  end
end
";

// The same for an association of its own, with the reader in a concern.
const HOLDER: &str = "class Holder < ApplicationRecord
  include Keyed
  self.table_name = \"gifts\"
  belongs_to :user, optional: true
  after_initialize -> { self.account = name }
end
";

const KEYED: &str = "module Keyed
  extend ActiveSupport::Concern

  def user_id
    self.user_id = 5 if super == 7 && name == \"W\"
    super
  end
end
";

// Its default waits for the first read, which is the callback's.
const PRIZE: &str = "class Prize < Linked
  self.table_name = \"gifts\"
  attribute :user_id, default: -> { User.none.count + 40 }
  after_initialize { self.name ||= \"prize\" if user_id }
end
";

// The same with a writer of its own, which has the attributes assigned in the order they are given.
const COUPON: &str = "class Coupon < Linked
  self.table_name = \"gifts\"
  attribute :user_id, default: -> { User.none.count + 40 }
  attribute :owner_id, default: -> { User.none.count + 50 }
  after_initialize { self.name ||= \"coupon\" if user_id && owner_id }

  def account=(value)
    super(value.to_s.upcase)
  end
end
";

// The same with the associations' writers in a class between; one reads the key.
const SIGNED: &str = "class Signed < Linked
  self.abstract_class = true

  def owner=(value)
    self.account = \"was #{owner_id}\"
    super
  end

  def user=(value)
    self.name = value.name if value
    super
  end
end
";

const TICKET: &str = "class Ticket < Signed
  self.table_name = \"gifts\"
  attribute :owner_id, default: -> { User.none.count + 50 }
  after_initialize { self.name ||= \"ticket\" }
end
";

const BILLED: &str = "class Billed < ApplicationRecord
  self.abstract_class = true
  belongs_to :user, optional: true
end
";

// Saves its own new record and not the one it declares again, and none where it is not valid.
const BILL: &str = "class Bill < Billed
  belongs_to :payer, class_name: \"User\", optional: true
  belongs_to :user, optional: true, autosave: false
  validates :title, presence: true
end
";

// Another association over the inherited one's key.
const RECEIPT: &str = "class Receipt < Billed
  self.table_name = \"bills\"
  belongs_to :author, class_name: \"User\", foreign_key: :user_id, optional: true
end
";

// Has none but the one it declares again, by another key.
const DUTY: &str = "class Duty < Billed
  self.table_name = \"bills\"
  belongs_to :user, foreign_key: :payer_id, optional: true, autosave: false
end
";

// Keeps its key apart, for the check.
const SLIP: &str = "class Slip < Billed
  validates :user_id, presence: true
end
";

// Has an association of the name of a column of `Gift`'s.
const VISIT: &str = "class Visit < ApplicationRecord
  self.table_name = \"tags\"
  belongs_to :account, class_name: \"User\", foreign_key: :code, primary_key: :name, optional: true
  after_initialize -> { step(code.to_s) }
end
";

const CONTROLLER: &str = r##"class NotesController < ApplicationController
  def bare = show_note(Note.new)

  def built = show_note(Note.new(note_params))

  def created = show_note(Note.create!(note_params))

  def loaded
    Note.create!(title: "Old")
    show_note(Note.last)
  end

  def listed
    Note.delete_all
    Note.create!(title: "One")
    Note.create!(title: "Two")
    render plain: Note.order(:id).map { |note| note.title.to_s + ":" + note.steps }.join(",")
  end

  def found_or_created
    note = Note.find_or_create_by!(title: "Found") { |n| n.body = n.steps + "block" }
    show_note(note)
  end

  def item_bare = show_item(Item.new)

  def item_built
    @user = User.create!(name: "U")
    @item = @user.items.build(item_params)
    show_item(@item)
  end

  def item_created
    @user = User.create!(name: "U")
    @item = @user.items.create!(item_params)
    show_item(@item)
  end

  def item_block
    item = Item.create!(title: "A") { |i| i.title = "B" + i.steps }
    show_item(item)
  end

  def item_loaded
    Item.create!(title: "A", label: "L")
    show_item(Item.find_by(title: "A"))
  end

  def sale_built = show_item(Sale.new(title: "S"))

  def sale_loaded
    Sale.create!(title: "S")
    show_item(Item.last)
  end

  def sale_bare = show_item(Sale.new)

  def sale_given
    attrs = { title: "S" }
    show_item(Sale.new(attrs))
  end

  def sale_block
    item = Sale.create!(title: "S") { |i| i.title = "B" + i.steps }
    show_item(item)
  end

  def rental_bare = show_item(Rental.new)

  def rental_created = show_item(Rental.create!(title: "R"))

  def rental_block
    item = Rental.new(title: "R") { |i| i.label = i.steps + "block" }
    show_item(item)
  end

  def rental_found
    item = Rental.find_or_create_by!(title: "New") { |i| i.label = i.steps + "block" }
    show_item(item)
  end

  def rental_given = show_item(Rental.new(label: "mine"))

  def rental_loaded
    Rental.create!(title: "R", label: "mine")
    show_item(Hire.last)
  end

  def item_found_or_new = show_item(Item.find_or_initialize_by(title: "F"))

  def item_first_or_new
    title = item_params[:title]
    item = Item.where(title: title).first_or_create
    show_item(item)
  end

  # Rails gives the new record no list.
  def item_first_of_users
    ids = [1, 2]
    item = Item.where(title: "U", user_id: ids).first_or_initialize
    show_item(item)
  end

  def draft_first_or_new
    title = params[:title]
    draft = Draft.where(title: title).first_or_create
    show_note(draft)
  end

  def basket_first_of_id
    basket = Basket.where(id: params[:id], title: 12).first_or_initialize
    render plain: [basket.id, basket.title, basket.steps].inspect
  end

  def basket_first_or_new
    goods = ["a", "b"]
    basket = Basket.where(title: "G", body: goods).first_or_initialize
    render plain: [basket.title, basket.body, basket.steps].inspect
  end

  # The new record is given all of it, where a `where` leaves the list out.
  def parcel_found_or_new
    goods = ["a", "b"]
    parcel = Parcel.find_or_initialize_by(title: "P", body: goods)
    parcel.save!
    render plain: [Parcel.find_by(title: "P").body, parcel.steps].inspect
  end

  def item_first_of_any_user
    ids = params[:any] ? nil : [1, 2]
    item = Item.where(title: "N", user_id: ids).first_or_initialize
    show_item(item)
  end

  def tag_first_or_new_of_notes
    titles = params[:any] ? ["a", "b"] : Note.where(body: "b").select(:title)
    titles = nil if params[:none]
    titles = "one" if params[:one]
    if params[:pair]
      Note.create!(title: "Old", body: "old")
      titles = Note.where(title: "Old").pick(:title, :body)
    end
    titles = Set.new(["a", "b"]) if params[:set]
    tag = Tag.where(name: titles).first_or_initialize
    show_tag(tag)
  end

  def tag_found_or_created_of_owner
    user = User.create!(name: "U")
    tag = Tag.find_or_create_by(name: "own", owner: user)
    same = Tag.find_or_create_by(name: "own", owner: user)
    render plain: [tag.code, tag.owner_type, tag.owner_id == user.id, tag.id == same.id].inspect
  end

  # The column holds text, whatever it is given.
  def tag_found_or_created_of_symbol
    name = :sym
    tag = Tag.find_or_create_by(name: name)
    show_tag(tag)
  end

  def tag_first_or_created_of_owner
    user = User.create!(name: "U")
    tag = Tag.where(name: "own", owner: user).first_or_create
    same = Tag.where(name: "own", owner: user).first_or_create
    render plain: [tag.code, tag.owner_type, tag.owner_id == user.id, tag.id == same.id].inspect
  end

  # An association given as nil has no key, whatever its default.
  def gift_found_or_new
    none = User.find_by(name: "none")
    gift = Gift.find_or_initialize_by(user: nil)
    other = Gift.find_or_initialize_by(giver: none, owner: nil)
    first = Gift.where(user: none).first_or_initialize
    show_steps([gift, other, first])
  end

  def gift_found_or_created
    none = User.find_by(name: "none")
    gift = Gift.find_or_create_by(user: none)
    same = Gift.find_or_create_by(user: nil)
    render plain: [gift.user_id, gift.steps, gift.id == same.id].inspect
  end

  def treat_found_or_new
    user = User.create!(name: "U")
    treat = Treat.find_or_initialize_by(user: user)
    other = Treat.find_or_initialize_by(user: nil)
    render plain: [treat.user_id == user.id, other.user_id, Treat.new.user_id].inspect
  end

  def prize_found_or_created
    user = User.create!(name: "U")
    prize = Prize.find_or_create_by(user: user)
    same = Prize.find_or_create_by(user: user)
    render plain: [prize.user_id == user.id, prize.name, prize.id == same.id].inspect
  end

  # The record saves a new one it is given.
  def gift_of_new_user
    [User, Gift].each(&:delete_all)
    user = User.new(name: "N")
    gift = Gift.find_or_create_by(user: user)
    render plain: [gift.user.equal?(user), Gift.find(gift.id).user.name, User.count].inspect
  end

  def coupon_of_new_user
    [User, Coupon].each(&:delete_all)
    user = User.new(name: "N")
    coupon = Coupon.find_or_create_by(user: user)
    render plain: [coupon.user.equal?(user), Coupon.find(coupon.id).user.name, User.count].inspect
  end

  # Beside one of its own association, and where the attributes are assigned in turn.
  def gift_created_of_new_users
    User.delete_all
    gift = Gift.find(Gift.create!(user: User.new(name: "M"), giver: User.new(name: "G")).id)
    user = User.new(name: "N")
    coupon = Coupon.new(user: user, account: "a")
    coupon.save!
    render plain: [gift.user.name, gift.giver.name, coupon.user.equal?(user), Coupon.find(coupon.id).user.name, User.count].inspect
  end

  def bill_of_new_user
    User.delete_all
    bill = Bill.create!(title: "B", user: User.new(name: "N"), payer: User.new(name: "P"))
    refused = Bill.new(payer: User.new(name: "R"))
    saved = Bill.transaction { refused.save }
    render plain: [bill.user.name, bill.user_id, bill.payer_id == bill.payer.id, saved, refused.payer_id, User.pluck(:name)].inspect
  end

  def receipt_of_author
    User.delete_all
    receipt = Receipt.new(title: "R", user: User.new(name: "N"))
    receipt.author = User.create!(name: "A")
    receipt.save!
    render plain: [receipt.user.name, receipt.user_id == receipt.author.id, User.count].inspect
  end

  # What a class above saves it does not.
  def duty_of_new_user
    User.delete_all
    duty = Duty.create!(user: User.new(name: "N"))
    other = Duty.find(Duty.create!(user: User.create!(name: "S")).id)
    other.user
    other.update!(title: "T")
    render plain: [duty.user.name, duty.payer_id, other.user.name, other.reload.user_id, User.pluck(:name)].inspect
  end

  def slip_created
    User.delete_all
    user = User.create!(name: "U")
    slip = Slip.create!(user: user)
    other = Slip.new(user: User.new(name: "N"))
    saved = Slip.transaction { other.save }
    render plain: [Slip.find(slip.id).user_id == user.id, saved, other.user_id, User.count].inspect
  end

  # The callback has read the association by then.
  def member_moved
    user = User.create!(name: "A")
    other = User.create!(name: "B")
    member = Member.new(user: user)
    named = member.name
    member.user_id = nil
    member.save!
    moved = Member.new(user: user)
    moved.user_id = other.id
    render plain: [named, Member.find(member.id).user_id, moved.user.name].inspect
  end

  def holder_found_or_created
    user = User.create!(name: "U")
    holder = Holder.find_or_create_by(name: "W", user: user)
    same = Holder.find_or_create_by(name: "W", user: user)
    render plain: [holder.user_id == user.id, holder.account, holder.id == same.id].inspect
  end

  def member_of_owner
    user = User.create!(name: "U")
    member = Member.find_or_create_by(owner: user)
    same = Member.find_or_create_by(owner: user)
    none = Member.new(owner: nil)
    render plain: [member.owner_type, member.owner_id == user.id, member.id == same.id, none.owner_type, none.owner_id].inspect
  end

  def coupon_created
    user = User.create!(name: "U")
    coupon = Coupon.find(Coupon.create!(user: user, account: "a").id)
    other = Coupon.find(Coupon.create!(user: nil).id)
    owned = Coupon.find(Coupon.create!(owner: user).id)
    render plain: [coupon.user_id == user.id, coupon.account, other.user_id, Coupon.new.user_id, owned.owner_id == user.id].inspect
  end

  def ticket_created
    user = User.create!(name: "A")
    ticket = Ticket.find(Ticket.create!(owner: user, user: user).id)
    coupon = Coupon.new(user: nil)
    coupon.owner = user
    coupon.save!
    render plain: [ticket.account, ticket.name, ticket.owner_id == user.id, Coupon.find(coupon.id).owner_id == user.id].inspect
  end

  def ticket_found_or_created
    user = User.create!(name: "A")
    ticket = Ticket.find_or_create_by(user: user)
    same = Ticket.find_or_create_by(user: user)
    render plain: [ticket.name, ticket.user_id == user.id, ticket.id == same.id].inspect
  end

  def gift_first_of_accounts
    accounts = ["a", "b"]
    gift = Gift.where(account: accounts).first_or_initialize
    show_steps([gift])
  end

  def visit_first_or_new
    user = User.create!(name: "U")
    visit = Visit.where(account: user).first_or_initialize
    show_steps([visit])
  end

  def tag_first_or_new_nested
    name = params[:tag][:name]
    tag = Tag.where(name: name).first_or_create
    show_tag(tag)
  end

  def tag_first_or_new_given
    tag = Tag.where(name: params[:name]).first_or_create
    show_tag(tag)
  end

  def parcel_first_or_new
    goods = ["a", "b"]
    parcel = Parcel.where(title: "P", body: goods).first_or_initialize
    render plain: [parcel.body, parcel.steps].inspect
  end

  # Takes the constructor of `Draft`.
  def sketch_first_or_new
    title = params[:title]
    sketch = Sketch.where(title: title).first_or_create
    show_note(sketch)
  end

  def made_block
    made = Made.create!(title: "M") { |m| m.title = "N" }
    render plain: [made.title, made.body, made.steps].inspect
  end

  def tag_built
    show_tag(Tag.new(tag_params))
  end

  # Text or a list, by its type.
  def tag_first_or_new
    name = params[:name]
    tag = Tag.where(name: name).first_or_create
    show_tag(tag)
  end

  private

  def note_params
    params.require(:note).permit(:title)
  end

  def item_params
    params.require(:item).permit(:title)
  end

  def tag_params
    params.require(:tag).permit(:name)
  end

  def show_note(note)
    render plain: [note.title, note.body, note.steps].inspect
  end

  def show_item(item)
    render plain: [item.type, item.title, item.label, item.steps].inspect
  end

  def show_steps(records)
    render plain: records.map { |record| record.steps }.join(", ")
  end

  def show_tag(tag)
    render plain: [tag.name, tag.code, tag.steps].inspect
  end
end
"##;

/// The action, what is sent, and the answer.
const ANSWERS: &[(&str, &str, &str)] = &[
    ("bare", "", r#"[nil, nil, "app "]"#),
    ("built", "note[title]=Abc", r#"["Abc", nil, "app "]"#),
    ("created", "note[title]=Abc", r#"["Abc", nil, "app "]"#),
    ("loaded", "", r#"["Old", nil, "app "]"#),
    ("listed", "", "One:app ,Two:app "),
    ("found_or_created", "", r#"["Found", "block", "app "]"#),
    ("item_bare", "", r#"[nil, nil, " false", "app tracked new own "]"#),
    ("item_built", "item[title]=Abc", r#"[nil, "Abc", "Abc true", "app tracked new own "]"#),
    ("item_created", "item[title]=Abc", r#"[nil, "Abc", "Abc true", "app tracked new own "]"#),
    ("item_block", "", r#"[nil, "B", "B false", "app tracked new own "]"#),
    ("item_loaded", "", r#"[nil, "A", "L", "app tracked own "]"#),
    ("sale_built", "", r#"["Sale", "S", "S false", "app tracked new ownSale "]"#),
    ("sale_loaded", "", r#"["Sale", "S", "S false", "app tracked ownSale "]"#),
    ("sale_bare", "", r#"["Sale", nil, " false", "app tracked new ownSale "]"#),
    ("sale_given", "", r#"["Sale", "S", "S false", "app tracked new ownSale "]"#),
    ("sale_block", "", r#"["Sale", "B", "B false", "app tracked new ownSale "]"#),
    ("rental_bare", "", r#"["Rental", nil, "rented", "app Rentalrented "]"#),
    ("rental_created", "", r#"["Rental", "R", "rented", "app Rentalrented "]"#),
    ("rental_block", "", r#"["Rental", "R", "block", "app Rentalblock "]"#),
    ("rental_found", "", r#"["Rental", "New", "block", "app Rentalblock "]"#),
    ("rental_given", "", r#"["Rental", nil, "mine", "app Rentalmine "]"#),
    ("rental_loaded", "", r#"["Rental", "R", "mine", "app Rentalmine "]"#),
    ("item_found_or_new", "", r#"[nil, "F", "F false", "app tracked new own "]"#),
    ("item_first_or_new", "item[title]=P", r#"[nil, "P", "P false", "app tracked new own "]"#),
    ("item_first_of_users", "", r#"[nil, "U", "U false", "app tracked new own "]"#),
    ("draft_first_or_new", "title=Abc", r#"["Abc", "draft", "app Abcdraft "]"#),
    ("basket_first_of_id", "id=1234", r#"[1234, "12", "app [1234, \"12\", 0] "]"#),
    ("basket_first_or_new", "", r#"["G", ["a", "b"], "app [nil, \"G\", 2] "]"#),
    ("item_first_of_any_user", "any=1", r#"[nil, "N", "N false", "app tracked new own "]"#),
    ("parcel_found_or_new", "", r#"[["a", "b"], "app P[\"a\", \"b\"] "]"#),
    ("parcel_first_or_new", "", r#"[nil, "app Pnil "]"#),
    ("sketch_first_or_new", "title=Abc", r#"["Abc", "draft", "app Abcdraft "]"#),
    ("made_block", "", r#"["N", "made", "app "]"#),
    ("tag_first_or_new", "name=pqr", r#"["pqr", "PQR", "app "]"#),
    ("tag_first_or_new", "name[]=a&name[]=b", r#"[nil, "", "app "]"#),
    ("tag_first_or_new_of_notes", "", r#"[nil, "", "app "]"#),
    ("tag_first_or_new_of_notes", "any=1", r#"[nil, "", "app "]"#),
    ("tag_first_or_new_of_notes", "none=1", r#"[nil, "", "app "]"#),
    ("tag_first_or_new_of_notes", "pair=1", r#"[nil, "", "app "]"#),
    ("tag_first_or_new_of_notes", "set=1", r#"[nil, "", "app "]"#),
    ("tag_first_or_new_of_notes", "one=1", r#"["one", "ONE", "app "]"#),
    ("tag_first_or_new_given", "name=vwx", r#"["vwx", "VWX", "app "]"#),
    ("tag_first_or_new_given", "name[]=a&name[]=b", r#"[nil, "", "app "]"#),
    ("tag_found_or_created_of_owner", "", r#"["OWN", "User", true, true]"#),
    ("tag_found_or_created_of_symbol", "", r#"["sym", "SYM", "app "]"#),
    ("tag_first_or_created_of_owner", "", r#"["OWN", "User", true, true]"#),
    ("tag_first_or_new_nested", "tag[name]=stu", r#"["stu", "STU", "app "]"#),
    ("tag_first_or_new_nested", "tag[name][]=a&tag[name][]=b", r#"[nil, "", "app "]"#),
    ("gift_found_or_new", "", r#"app [nil, 8, "Item", 9, nil] , app [7, nil, nil, nil, nil] , app [nil, 8, "Item", 9, nil] "#),
    ("gift_found_or_created", "", r#"[nil, "app [nil, 8, \"Item\", 9, nil] ", true]"#),
    ("treat_found_or_new", "", "[true, nil, 5]"),
    ("prize_found_or_created", "", r#"[true, "prize", true]"#),
    ("member_moved", "", r#"["A", nil, "B"]"#),
    ("holder_found_or_created", "", r#"[true, "W", true]"#),
    ("member_of_owner", "", r#"["User", true, true, nil, nil]"#),
    ("coupon_created", "", r#"[true, "A", nil, 40, true]"#),
    ("ticket_created", "", r#"["was 50", "A", true, true]"#),
    ("ticket_found_or_created", "", r#"["A", true, true]"#),
    ("gift_of_new_user", "", r#"[true, "N", 1]"#),
    ("coupon_of_new_user", "", r#"[true, "N", 1]"#),
    ("gift_created_of_new_users", "", r#"["M", "G", true, "N", 3]"#),
    ("bill_of_new_user", "", r#"["N", nil, true, false, nil, ["P"]]"#),
    ("receipt_of_author", "", r#"["A", true, 1]"#),
    ("duty_of_new_user", "", r#"["N", nil, "S", nil, ["S"]]"#),
    ("slip_created", "", "[true, false, nil, 1]"),
    ("gift_first_of_accounts", "", r#"app [7, 8, "Item", 9, nil] "#),
    ("visit_first_or_new", "", "app U "),
    ("tag_built", "tag[name]=abc", r#"["abc", "ABC", "app "]"#),
    ("tag_built", "tag[name]=raw", r#"["raw", nil, "app "]"#),
];

fn app(verb: &str) -> emit_and_run::Overlay {
    let mut actions: Vec<&str> = ANSWERS.iter().map(|(action, ..)| *action).collect();
    actions.dedup();
    let routes: String = actions.iter().map(|action| format!("  {verb} \"/{action}\", to: \"notes#{action}\"\n")).collect();
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/note.rb", NOTE)
        .write("app/models/user.rb", USER)
        .write("app/models/tracked.rb", TRACKED)
        .write("app/models/owned.rb", OWNED)
        .write("app/models/item.rb", ITEM)
        .write("app/models/sale.rb", SALE)
        .write("app/models/named.rb", NAMED)
        .write("app/models/hire.rb", HIRE)
        .write("app/models/rental.rb", RENTAL)
        .write("app/models/made.rb", MADE)
        .write("app/models/tag.rb", TAG)
        .write("app/models/memo.rb", MEMO)
        .write("app/models/draft.rb", DRAFT)
        .write("app/models/sketch.rb", SKETCH)
        .write("app/models/basket.rb", BASKET)
        .write("app/models/parcel.rb", PARCEL)
        .write("app/models/linked.rb", LINKED)
        .write("app/models/gift.rb", GIFT)
        .write("app/models/treat.rb", TREAT)
        .write("app/models/member.rb", MEMBER)
        .write("app/models/holder.rb", HOLDER)
        .write("app/models/concerns/keyed.rb", KEYED)
        .write("app/models/prize.rb", PRIZE)
        .write("app/models/coupon.rb", COUPON)
        .write("app/models/signed.rb", SIGNED)
        .write("app/models/ticket.rb", TICKET)
        .write("app/models/billed.rb", BILLED)
        .write("app/models/bill.rb", BILL)
        .write("app/models/receipt.rb", RECEIPT)
        .write("app/models/duty.rb", DUTY)
        .write("app/models/slip.rb", SLIP)
        .write("app/models/visit.rb", VISIT)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\n  skip_forgery_protection\nend\n")
        .write("app/controllers/notes_controller.rb", CONTROLLER)
        .write("config/routes.rb", &format!("Rails.application.routes.draw do\n{routes}end\n"))
}

fn probe() -> String {
    let mut probe = String::from(
        r##"
def post(path, body)
  env = { "REQUEST_METHOD" => "POST", "PATH_INFO" => path, "QUERY_STRING" => "", "CONTENT_TYPE" => "application/x-www-form-urlencoded", "CONTENT_LENGTH" => body.bytesize.to_s, "rack.input" => StringIO.new(body) }
  _status, _headers, out = Main.run_rack(env)
  text = +""
  out.each { |part| text << part }
  text
end
bad = []
"##,
    );
    for (action, sent, want) in ANSWERS {
        probe.push_str("[Note, User, Item, Tag, Gift].each(&:delete_all)\n");
        probe.push_str(&format!("got = post(\"/{action}\", \"{sent}\")\nbad << \"{action} {sent}: #{{got}}\" unless got == %q({want})\n"));
    }
    probe.push_str("raise bad.join(\"\\n\") unless bad.empty?\nputs \"ALL OK\"\n");
    probe
}

#[test]
fn an_abstract_classes_callbacks_run_for_its_models() {
    app("post").run_ruby(&probe()).assert_passes();

    let paths: Vec<String> = ANSWERS.iter().map(|(action, ..)| format!("/{action}")).collect();
    let requests: Vec<(&str, &str)> = paths.iter().zip(ANSWERS).map(|(path, (_, sent, _))| (path.as_str(), *sent)).collect();
    // `GET`, as the Rails side takes a path and a query.
    let Some(given) = app("get").requests_under_rails(&[], "", &requests) else {
        return prerequisite::missing("inherited after_initialize: Rails is not installed");
    };
    for ((action, sent, want), given) in ANSWERS.iter().zip(&given) {
        assert_eq!(*given, serde_json::json!([200, want]), "{action} {sent} under Rails");
    }
}

/// A mixed-in method which happens to have the hook's name is not called for it.
#[test]
fn a_mixed_in_method_of_the_hooks_name_is_not_called() {
    let prepends = |target: &str| format!("Rails.application.config.to_prepare do\n  {target}.prepend(Stamped)\nend\n");
    let in_the_body = "class Sale < Item\n  prepend Stamped\nend\n";
    let defined = "class Sale < Item\n  define_method(\"after_initialize\") { |stamp| self.title = stamp }\nend\n";
    for (initializer, sale) in [
        (prepends("Note"), SALE),
        (prepends("Sale"), SALE),
        (prepends("ApplicationRecord"), SALE),
        (prepends("Between").replace("prepend(", "include("), SALE),
        (String::new(), in_the_body),
        (String::new(), defined),
    ] {
        emit_and_run::empty_app()
            .write("db/schema.rb", SCHEMA)
            .write("app/models/application_record.rb", APPLICATION_RECORD)
            .write("app/models/note.rb", NOTE)
            .write("app/models/between.rb", "class Between < ApplicationRecord\n  self.abstract_class = true\nend\n")
            .write("app/models/item.rb", "class Item < Between\nend\n")
            .write("app/models/sale.rb", sale)
            .write("app/models/stamped.rb", "module Stamped\n  def after_initialize(stamp)\n    self.title = stamp\n  end\nend\n")
            .write("config/initializers/stamped.rb", &initializer)
            .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .run_ruby(
                "[Note, Item, Sale].each do |model|
  model.create!(title: \"T\")
  titles = [model.new(title: \"T\").title, model.find_by(title: \"T\").title]
  raise \"#{model}: #{titles}\" unless titles == [\"T\", \"T\"]
end
puts \"ALL OK\"
",
            )
            .assert_passes();
    }
}

/// Active Storage's own records are no `ApplicationRecord`, whatever class they are given here.
#[test]
fn a_record_of_rails_own_runs_no_callback_of_the_app() {
    let schema = SCHEMA.trim_end().strip_suffix("end").expect("the schema's end").to_string()
        + "  create_table :active_storage_blobs do |t|
    t.string :key, null: false
    t.string :filename, null: false
    t.bigint :byte_size, null: false
  end
  create_table :active_storage_attachments do |t|
    t.string :name, null: false
    t.string :record_type, null: false
    t.bigint :record_id, null: false
    t.bigint :blob_id, null: false
  end
end
";
    let (emitted, errors) = emit_and_run::empty_app()
        .write("db/schema.rb", &schema)
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/user.rb", "class User < ApplicationRecord\n  has_one_attached :picture\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let calls = |name: &str| std::fs::read_to_string(emitted.join(name)).unwrap_or_else(|e| panic!("{name}: {e}")).contains("instance.after_initialize");
    assert!(calls("app/models/user.rb"));
    assert!(!calls("app/models/active_storage/attachment.rb"));
}

/// A blob is a class of the runtime's own, given to an association of the model's and to an inherited one.
#[test]
fn a_new_blob_is_saved_with_its_record() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do
  create_table :active_storage_blobs do |t|
    t.string :key, null: false
    t.string :filename, null: false
    t.string :content_type
    t.text :metadata
    t.string :service_name, null: false
    t.bigint :byte_size, null: false
    t.string :checksum
    t.datetime :created_at, null: false
  end
  create_table :assets do |t|
    t.integer :blob_id
  end
end
",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/filed.rb", "class Filed < ApplicationRecord\n  self.abstract_class = true\n  belongs_to :blob, class_name: \"ActiveStorage::Blob\"\nend\n")
        .write("app/models/upload.rb", "class Upload < Filed\n  self.table_name = \"assets\"\nend\n")
        .write("app/models/asset.rb", "class Asset < ApplicationRecord\n  belongs_to :blob, class_name: \"ActiveStorage::Blob\"\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby(
            r##"Schema.statements.each { |sql| Db.exec(sql) }
[Asset, Upload].each do |model|
  blob = ActiveStorage::Blob.new(filename: "a.txt", content_type: "text/plain", byte_size: 1, checksum: "c")
  made = model.create!(blob: blob)
  raise "#{model}: new" unless blob.persisted? && model.find(made.id).blob_id == blob.id
  by_key = model.create!(blob_id: blob.id)
  by_record = model.create!(blob: blob)
  raise "#{model}: saved" unless [by_key, by_record].all? { |one| one.blob.id == blob.id }
end
raise "count" unless ActiveStorage::Blob.count == 2"##,
        )
        .assert_passes();
}

/// The association writes its encrypted key in plain text, the key's own writer encrypts it. A model's own association
/// compares what the key's reader answers for both, an inherited one compares nothing and decrypts nothing.
/// One whose writer is the app's still has its key converted, an enum's too.
#[test]
fn an_encrypted_key_is_written_after_its_association() {
    let key = "k".repeat(32);
    let key = key.as_str();
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table :teams, id: :string do |t|\n    t.string :slug\n  end\n  create_table :members do |t|\n    t.string :team_key\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/team.rb", "class Team < ApplicationRecord\nend\n")
        .write("app/models/member.rb", "class Member < ApplicationRecord\n  belongs_to :team, foreign_key: :team_key, primary_key: :slug, optional: true\n  encrypts :team_key, support_unencrypted_data: true\nend\n")
        .write("app/models/linked.rb", "class Linked < ApplicationRecord\n  self.abstract_class = true\n  belongs_to :team, foreign_key: :team_key, primary_key: :slug, optional: true\nend\n")
        .write("app/models/guest.rb", "class Guest < Linked\n  self.table_name = \"members\"\n  encrypts :team_key\nend\n")
        .write("app/models/signed.rb", "class Signed < Joined\n  self.abstract_class = true\n\n  def team=(value)\n    super\n  end\nend\n")
        .write("app/models/joined.rb", "class Joined < ApplicationRecord\n  self.abstract_class = true\n  belongs_to :team, foreign_key: :team_key, optional: true\nend\n")
        .write("app/models/pass.rb", "class Pass < Signed\n  self.table_name = \"members\"\n  encrypts :team_key\nend\n")
        .write("app/models/badge.rb", "class Badge < Signed\n  self.table_name = \"members\"\n  enum :team_key, { t1: \"first\" }\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby_env(
            r#"Schema.statements.each { |sql| Db.exec(sql) }
team = Team.create!(id: "t1", slug: "s1")
member = Member.new(team: team)
member.team_key = "s1"
raise "the key it has" unless member.team.equal?(team)
member.team_key = nil
raise "no key" unless member.team.nil?
guest = Guest.new
guest.team = team
guest.team_key = "s2"
raise "another key" unless guest.team_key == "s2"
pass = Pass.create!(team: team)
raise "encrypted" unless Pass.find(pass.id).team_key == "t1"
badge = Badge.create!(team: team)
raise "enum" unless Badge.find(badge.id).team_key == "t1""#,
            &[
                ("ACTIVE_RECORD_ENCRYPTION_PRIMARY_KEY", key),
                ("ACTIVE_RECORD_ENCRYPTION_DETERMINISTIC_KEY", key),
                ("ACTIVE_RECORD_ENCRYPTION_KEY_DERIVATION_SALT", key),
            ],
        )
        .assert_passes();
}

/// A Rust struct and an Elixir module have no method of their parent's to call, and their constructors cannot run a hook.
#[test]
fn a_strict_target_gets_no_new_callback() {
    use roundhouse::project::BuildTarget;
    let app = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", SCHEMA)
            .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n  after_initialize { puts(\"app\") }\nend\n")
            .write("app/models/note.rb", NOTE)
            .write("app/models/tag.rb", "class Tag < ActiveRecord::Base\n  after_initialize -> { self.code = name }\nend\n")
            .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
    };
    for (target, files) in [(BuildTarget::Elixir, ["lib/note.ex", "lib/tag.ex"]), (BuildTarget::Rust, ["src/models/note.rs", "src/models/tag.rs"])] {
        let (emitted, errors) = app().emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:#?}");
        for name in files {
            let text = std::fs::read_to_string(emitted.join(name)).unwrap_or_else(|e| panic!("{target:?}: {name}: {e}"));
            assert!(!text.contains("HYDRATE_ATTRS"), "{target:?}: {name}");
        }
    }
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_abstract_classes_callbacks_run_for_its_models_on_spinel() {
    app("post")
        .run_spinel_with_db(
            r##"
def answer(action, params)
  c = NotesController.new
  c.params = params
  c.process_action(action)
  c.response_body
end
got = answer(:built, { "note" => { "title" => "Abc" } })
raise "built #{got}" unless got == %q(["Abc", nil, "app "])
got = answer(:loaded, {})
raise "loaded #{got}" unless got == %q(["Old", nil, "app "])
got = answer(:item_built, { "item" => { "title" => "Abc" } })
raise "item_built #{got}" unless got == %q([nil, "Abc", "Abc true", "app tracked new own "])
got = answer(:item_loaded, {})
raise "item_loaded #{got}" unless got == %q([nil, "A", "L", "app tracked own "])
got = answer(:sale_block, {})
raise "sale_block #{got}" unless got == %q(["Sale", "B", "B false", "app tracked new ownSale "])
got = answer(:rental_bare, {})
raise "rental_bare #{got}" unless got == %q(["Rental", nil, "rented", "app Rentalrented "])
got = answer(:tag_built, { "tag" => { "name" => "abc" } })
raise "tag_built #{got}" unless got == %q(["abc", "ABC", "app "])
got = answer(:member_moved, {})
raise "member_moved #{got}" unless got == %q(["A", nil, "B"])
got = answer(:holder_found_or_created, {})
raise "holder_found_or_created #{got}" unless got == %q([true, "W", true])
got = answer(:coupon_created, {})
raise "coupon_created #{got}" unless got == %q([true, "A", nil, 40, true])
got = answer(:gift_created_of_new_users, {})
raise "gift_created_of_new_users #{got}" unless got == %q(["M", "G", true, "N", 3])
got = answer(:bill_of_new_user, {})
raise "bill_of_new_user #{got}" unless got == %q(["N", nil, true, false, nil, ["P"]])
got = answer(:receipt_of_author, {})
raise "receipt_of_author #{got}" unless got == %q(["A", true, 1])
got = answer(:duty_of_new_user, {})
raise "duty_of_new_user #{got}" unless got == %q(["N", nil, "S", nil, ["S"]])
got = answer(:slip_created, {})
raise "slip_created #{got}" unless got == %q([true, false, nil, 1])
got = answer(:ticket_created, {})
raise "ticket_created #{got}" unless got == %q(["was 50", "A", true, true])
puts "inherited"
"##,
        )
        .assert_passes();
}
