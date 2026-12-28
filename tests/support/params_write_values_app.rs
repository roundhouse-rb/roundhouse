//! A write into permitted params stores any value, under a key the list permits or not. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, real_blog};

pub fn app() -> Overlay {
    let routes: String = ["cleaned", "added", "skipped", "tapped", "read_back"]
        .map(|a| format!("  post \"/loans/{a}\", to: \"loans#{a}\"\n"))
        .concat();
    real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &format!("  root \"articles#index\"\n{routes}"))
        .edit("db/schema.rb", "  create_table \"comments\", force: :cascade do |t|", TABLE)
        .write("app/models/loan.rb", "class Loan < ApplicationRecord\nend\n")
        .write("app/controllers/loans_controller.rb", CONTROLLER)
}

const TABLE: &str = r##"  create_table "loans", force: :cascade do |t|
    t.string "title"
    t.integer "copies"
    t.string "slug"
    t.string "shelf"
  end

  create_table "comments", force: :cascade do |t|"##;

const CONTROLLER: &str = r##"class LoansController < ApplicationController
  def cleaned
    given = loan_params
    given[:title] = clean(given[:title])
    given[:copies] = clean(given[:copies]).to_i + 1
    show Loan.create!(given)
  end

  def added
    given = loan_params
    given[:slug] = clean(given[:title])
    given[:shelf] = 7
    show Loan.create!(given)
  end

  def skipped
    loan = Loan.create!(title: "old", copies: 1, slug: "kept", shelf: "kept")
    given = loan_params
    given[:slug] = clean(given[:title]) if params[:rename]
    given[:shelf] = nil if params[:empty]
    loan.update!(given)
    show loan
  end

  def tapped
    given = params.require(:loan).permit(:title, :copies).tap { |loan| loan[:slug] = clean("t ") }
    show Loan.create!(given)
  end

  def read_back
    given = loan_params
    before = given.key?(:slug)
    given[:slug] = clean("s ")
    render plain: [before, given.key?(:slug), given[:slug], given["slug"], given.to_h.keys.join("+")].join(",")
  end

  private

  def loan_params
    params.require(:loan).permit(:title, :copies)
  end

  def clean(value) = value.respond_to?(:strip) ? value.strip : value

  def show(loan)
    loan.reload
    render plain: [loan.title.inspect, loan.copies.inspect, loan.slug.inspect, loan.shelf.inspect].join(",")
  end
end
"##;

pub const SCRIPT: &str = r##"
def probe(action, extra = {})
  c = LoansController.new
  c.params = { "loan" => { "title" => " a ", "copies" => "3", "slug" => "forged", "slug(1i)" => "2020" } }.merge(extra)
  c.process_action(action)
  c.response_body
end

got = [probe(:cleaned), probe(:added), probe(:skipped), probe(:skipped, { "rename" => "1", "empty" => "1" }), probe(:tapped), probe(:read_back)]
want = [
  '"a",4,nil,nil', '" a ",3,"a","7"', '" a ",3,"kept","kept"', '" a ",3,"a",nil', '" a ",3,"t",nil', "false,true,s,s,title+copies+slug"
]
raise got.inspect unless got == want
puts "params write values passed"
"##;
