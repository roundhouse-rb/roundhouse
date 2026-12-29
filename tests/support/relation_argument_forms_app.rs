//! What a call hands to a parameter it queries: either branch of a condition, and a has_many declared with a scope.
//! Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/tern\", to: \"pages#tern\"\n  get \"/scoped\", to: \"pages#scoped\"\n  get \"/either\", to: \"pages#either\"\n  get \"/unsaved\", to: \"pages#unsaved\"\n  get \"/nested\", to: \"pages#nested\"\n  get \"/lend\", to: \"pages#lend\"\n  get \"/loaded\", to: \"pages#loaded\"\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/library.rb", LIBRARY)
        .write("app/models/shelf.rb", "class Shelf < ApplicationRecord\n  belongs_to :library\n  has_many :loans\nend\n")
        .write("app/models/loan.rb", "class Loan < ApplicationRecord\n  belongs_to :library, optional: true\n  belongs_to :shelf, optional: true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/concerns/limits_rows.rb", LIMITS)
        .write("app/controllers/pages_controller.rb", PAGES)
        .write(TEST, &REQUESTS.replace("HANDED", RAILS_HANDED))
}

pub const TEST: &str = "test/controllers/pages_controller_test.rb";

/// How many rows a loaded association hands over, one having been inserted since: those it loaded, as in Rails. On
/// Spinel the reader of an association with a scope keeps no rows, and asks again.
const RAILS_HANDED: &str = "%w[3 2]";
const SPINEL_HANDED: &str = "%w[4 3]";

pub fn spinel_app() -> Overlay {
    app().write(TEST, &REQUESTS.replace("HANDED", SPINEL_HANDED))
}

const SCHEMA: &str = r##"ActiveRecord::Schema.define(version: 1) do
  create_table "libraries" do |t|
    t.string "name"
  end

  create_table "shelves" do |t|
    t.integer "library_id"
  end

  create_table "loans" do |t|
    t.integer "library_id"
    t.integer "shelf_id"
    t.string "reader"
  end
end
"##;

const LIBRARY: &str = r##"class Library < ApplicationRecord
  has_many :loans
  has_many :shelves
  has_many :shelf_loans, through: :shelves, source: :loans
  has_many :newest_loans, -> { order(id: :desc) }, class_name: "Loan"
  has_many :ann_loans, -> { where(reader: "ann").order(:id) }, class_name: "Loan"
  has_many :keyed_loans, -> { order(:id) }, class_name: "Loan", foreign_key: :library
end
"##;

const LIMITS: &str = r##"module LimitsRows
  extend ActiveSupport::Concern

  def limited(scope, column: :reader)
    return scope unless params[:only]
    scope.where(column => params[:only])
  end

  def handed_on(scope, column: :reader)
    return scope if params[:every]
    limited(scope, column: column)
  end

  def lent(scope, reader)
    scope.where(reader: reader).create!
  end

  def by_id(scope, column: :id)
    return scope unless params[:id]
    scope.where(column => params[:id])
  end
end
"##;

const PAGES: &str = r##"class PagesController < ApplicationController
  include LimitsRows

  def tern
    rows = limited(params[:all] ? current_library.loans : current_library.loans.where(reader: "ann"))
    render plain: rows.order(:id).map(&:reader).join(",")
  end

  def scoped
    current_library.newest_loans.to_a
    names = limited(current_library.newest_loans, column: :reader).map(&:reader).join(",")
    render plain: "#{names} #{within?(current_library.ann_loans, params[:ids])}"
  end

  def either
    rows = limited(params[:new] ? current_library.newest_loans : current_library.ann_loans)
    render plain: rows.map(&:reader).join(",")
  end

  def nested
    through = by_id(handed_on(current_library.shelf_loans)).order(:id).map(&:reader).join(",")
    own = by_id(handed_on(current_library.loans)).order(:id).map(&:reader).join(",")
    chained = current_library.shelf_loans.where.not(reader: "bob")
    chained = by_id(handed_on(chained))
    render plain: "#{through} #{own} #{chained.count}"
  end

  def loaded
    library = current_library
    before = [library.newest_loans.to_a.size, library.ann_loans.to_a.size]
    Loan.create!(library_id: library.id, reader: "ann")
    handed = [limited(library.newest_loans).map(&:id).size, limited(library.ann_loans).map(&:id).size]
    narrowed = [by_id(library.newest_loans, column: :reader).count, by_id(library.ann_loans, column: :reader).count]
    render plain: [before, handed, narrowed].flatten.join(",")
  end

  def lend
    owner = params[:id] ? Library.new(id: params[:id].to_i) : current_library
    loan = lent(owner.newest_loans, "eve")
    render plain: "#{loan.reader} #{loan.library_id == current_library.id} #{current_library.newest_loans.count}"
  rescue ActiveRecord::RecordNotSaved
    render plain: "refused #{Loan.where(reader: "eve").count}"
  end

  def unsaved
    fresh = Library.new(name: "New")
    render plain: "#{limited(fresh.newest_loans).count} #{limited(params[:x] ? fresh.ann_loans : fresh.loans).count} #{limited(fresh.keyed_loans).count}"
  end

  private

  def current_library
    @current_library ||= Library.first
  end

  def within?(scope, ids)
    ids = Array(ids).map(&:to_i).uniq
    scope.where(id: ids).count == ids.size
  end
end
"##;

const REQUESTS: &str = r##"require "test_helper"

class PagesControllerTest < ActionDispatch::IntegrationTest
  setup do
    Loan.delete_all
    Library.delete_all
    library = Library.create!(name: "One")
    other = Library.create!(name: "Two")
    @ann = library.loans.create!(reader: "ann")
    @bob = library.loans.create!(reader: "bob")
    @cat = library.loans.create!(reader: "ann")
    @far = other.loans.create!(reader: "ann")
    Loan.create!(reader: "ann")
  end

  def page(path)
    get path
    assert_response :success
    response.body
  end

  test "either branch of a condition is a relation" do
    assert_equal "ann,ann", page("/tern")
    assert_equal "ann,bob,ann", page("/tern?all=1")
    assert_equal "bob", page("/tern?all=1&only=bob")
  end

  test "an association keeps its scope, loaded or not" do
    assert_equal "ann,bob,ann true", page("/scoped")
    assert_equal "bob true", page("/scoped?only=bob&ids[]=#{@ann.id}&ids[]=#{@cat.id}")
    assert_equal "ann,bob,ann false", page("/scoped?ids[]=#{@bob.id}")
    assert_equal "ann,bob,ann false", page("/scoped?ids[]=#{@far.id}")
  end

  test "each branch keeps its own scope" do
    assert_equal "ann,ann", page("/either")
    assert_equal "ann,bob,ann", page("/either?new=1")
    assert_equal "bob", page("/either?new=1&only=bob")
  end

  test "a helper hands on what it was handed" do
    shelf = Shelf.create!(library: @ann.library)
    [@ann, @bob].each { |loan| loan.update!(shelf: shelf) }
    assert_equal "ann,bob ann,bob,ann 1", page("/nested")
    assert_equal "bob bob 0", page("/nested?only=bob")
    assert_equal "ann ann 1", page("/nested?only=bob&every=1&id=#{@ann.id}")
  end

  test "loaded rows are handed over, and a narrowed list is asked again" do
    got = page("/loaded?id=ann").split(",")
    assert_equal %w[3 2], got.first(2)
    assert_equal %w[3 3], got.last(2)
    assert_equal HANDED, got[2, 2]
  end

  test "a record made through it is the owner's" do
    assert_equal "refused 0", page("/lend?id=77")
    assert_equal "eve true 4", page("/lend")
  end

  test "an unsaved owner has none" do
    assert_equal "0 0 0", page("/unsaved?only=ann")
    assert_equal "0 0 0", page("/unsaved?only=ann&x=1")
  end
end
"##;
