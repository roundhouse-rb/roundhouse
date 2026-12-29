use super::relation_argument_forms_app::{TEST, app};

/// Expected values: Rails 8.1.4.
const ORDERED: &str = r##"require "test_helper"

class PagesControllerTest < ActionDispatch::IntegrationTest
  test "the default scope and the association's order both hold" do
    library = Library.create!(name: "One")
    %w[ann cat bob ann].each { |reader| Loan.unscoped.create!(library_id: library.id, reader: reader) }
    get "/either?new=1"
    assert_equal "bob,ann,ann", response.body
    get "/either?new=1&only=ann"
    assert_equal "ann,ann", response.body
  end
end
"##;

#[test]
fn a_branch_or_a_scoped_association_is_handed_over_as_its_relation() {
    app().run_test(TEST).assert_passes();
}

/// Nor is one that would not answer the association's rows: a scope that takes the owner's key back out or names it, a
/// default scope of the target's on that key, and an association with methods of its own.
#[test]
fn a_scope_the_query_would_not_answer_alike_stays_reported() {
    let library = |newest: &str| format!("class Library < ApplicationRecord\n  has_many :loans\n  has_many :newest_loans, {newest}\n  has_many :ann_loans, -> {{ order(:id) }}, class_name: \"Loan\"\n  has_many :keyed_loans, -> {{ order(:id) }}, class_name: \"Loan\"\nend\n");
    let scoped = "class Loan < ApplicationRecord\n  belongs_to :library, optional: true\n  default_scope { where(library_id: 1) }\nend\n";
    let named = "class Loan < ApplicationRecord\n  belongs_to :library, optional: true\n  scope :for_main, -> { where(library_id: 1) }\n  default_scope { for_main }\nend\n";
    let overlapping = "class Loan < ApplicationRecord\n  belongs_to :library, optional: true\n  default_scope { where(reader: \"bob\") }\nend\n";
    let ordered = library("-> { order(id: :desc) }, class_name: \"Loan\"");
    for case in [
        app().write("app/models/library.rb", &library("-> { unscope(where: :library_id) }, class_name: \"Loan\"")),
        app().write("app/models/library.rb", &library("-> { where(library_id: 1) }, class_name: \"Loan\"")),
        app().write("app/models/library.rb", &library("-> { order(:id) }, class_name: \"Loan\" do\n    def recent = limit(1)\n  end")),
        app().write("app/models/library.rb", &ordered).write("app/models/loan.rb", scoped),
        app().write("app/models/library.rb", &ordered).write("app/models/loan.rb", named),
        app().write("app/models/library.rb", &library("-> { where(reader: \"ann\") }, class_name: \"Loan\"")).write("app/models/loan.rb", overlapping),
        app().write("app/models/library.rb", &library("-> { where(loans: { reader: \"ann\" }) }, class_name: \"Loan\"")).write("app/models/loan.rb", overlapping),
    ] {
        let (_emitted, errors) = case.emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("records passed as a relation")), "{errors:?}");
    }
}

/// `order(reader: :desc)` compares nothing a default scope on that column would.
#[test]
fn an_order_by_a_default_scopes_column_is_handed_over() {
    let library = "class Library < ApplicationRecord\n  has_many :loans\n  has_many :shelves\n  has_many :shelf_loans, through: :shelves, source: :loans\n  has_many :newest_loans, -> { order(reader: :desc) }, class_name: \"Loan\"\n  has_many :ann_loans, -> { order(:id) }, class_name: \"Loan\"\n  has_many :keyed_loans, -> { order(:id) }, class_name: \"Loan\", foreign_key: :library\nend\n";
    let loan = "class Loan < ApplicationRecord\n  belongs_to :library, optional: true\n  belongs_to :shelf, optional: true\n  default_scope { where(reader: [\"ann\", \"bob\"]) }\nend\n";
    app().write("app/models/library.rb", library).write("app/models/loan.rb", loan).write(TEST, ORDERED).run_test(TEST).assert_passes();
}

/// A scope that works something out is not written out at the call.
#[test]
fn a_scope_with_a_value_worked_out_stays_reported() {
    let scoped = "class Library < ApplicationRecord\n  has_many :loans\n  has_many :newest_loans, -> { where(reader: [\"a\", \"b\"].sample) }, class_name: \"Loan\"\n  has_many :ann_loans, -> { order(:id) }, class_name: \"Loan\"\nend\n";
    // Not `check_errors`: the lowering reports it.
    let (_emitted, errors) = app().write("app/models/library.rb", scoped).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("records passed as a relation")), "{errors:?}");
}

/// One branch that is loaded records leaves the whole argument refused.
#[test]
fn a_loaded_branch_stays_reported() {
    let page = "class PagesController < ApplicationController\n  include LimitsRows\n\n  def tern\n    library = Library.first\n    render plain: limited(params[:all] ? library.loans.to_a : library.loans).size.to_s\n  end\nend\n";
    let errors = app().write("app/controllers/pages_controller.rb", page).check_errors();
    assert!(errors.iter().any(|e| e.contains("records passed as a relation")), "{errors:?}");
}
