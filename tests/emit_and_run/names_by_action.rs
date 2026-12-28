//! The Ruby lane of `support/names_by_action_app.rs`, and what `check` says of a class named by the action.

use super::names_by_action_app::{TEST, app};

#[test]
fn each_action_finds_the_class_its_name_builds() {
    app().run_test(TEST).assert_passes();
}

/// More presenters than a pattern of the name's literal parts is matched against: each action still has its own.
#[test]
fn an_action_has_its_own_class_however_many_fit_the_pattern() {
    let app = (0..70).fold(app(), |app, i| {
        app.write(&format!("app/presenters/bulk/p{i}_presenter.rb"), &format!("module Bulk\n  class P{i}Presenter < ApplicationPresenter\n  end\nend\n"))
    });
    let errors = app.check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}

/// The method another action's class has is refused in an action whose class does not.
#[test]
fn a_method_of_another_actions_class_is_refused() {
    let errors = app()
        .edit("app/controllers/products/product_controller.rb", "presenter.names.join(\",\")", "presenter.product_id")
        .check_errors();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0].contains("no known method `product_id` on Products::Product::ListingPresenter"), "{errors:#?}");
}

/// A name that finds no class is the `rescue NameError` arm's.
#[test]
fn an_action_with_no_class_of_its_own_has_the_rescued_one() {
    let errors = app()
        .edit("app/controllers/products/product_controller.rb", "presenter.class.name", "presenter.product_id")
        .check_errors();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0].contains("no known method `product_id` on ApplicationPresenter"), "{errors:#?}");
}

/// A helper two actions share sees both their classes, and one more both lack is still refused.
#[test]
fn a_shared_helper_sees_the_classes_of_the_actions_that_reach_it() {
    let errors = app()
        .edit("app/controllers/shop/catalogs_controller.rb", "presenter.kind", "presenter.missing_kind")
        .check_errors();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0].contains("no known method `missing_kind` on Shop::Catalog::EditPresenter | Shop::Catalog::IndexPresenter"), "{errors:#?}");
}

/// A name built from a request value is no known string: the call keeps the classes its literal parts fit.
#[test]
fn a_part_the_request_supplies_leaves_the_call_as_it_was() {
    let errors = app()
        .edit("app/controllers/concerns/presentable_concern.rb", "params[:action].camelize", "params[:kind].to_s.camelize")
        .edit("app/controllers/products/product_controller.rb", "presenter.names.join(\",\")", "presenter.no_such")
        .check_errors();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0].contains("Products::Product::ShowPresenter"), "{errors:#?}");
}

/// A concern's method one includer alone calls sees that includer's classes, in the other's copy too.
#[test]
fn a_concerns_method_sees_the_classes_of_the_includers_that_call_it() {
    let errors = app()
        .edit("app/controllers/concerns/presentable_concern.rb", "  def presenter\n", "  def stamp\n    presenter.stamp_text\n  end\n\n  def presenter\n")
        .edit("config/routes.rb", "  resources :articles", "  get \"/gadgets/show\", to: \"gadgets#show\"\n  resources :articles")
        .write("app/controllers/gadgets_controller.rb", "class GadgetsController < ApplicationController\n  include PresentableConcern\n\n  def show\n    render plain: stamp\n  end\nend\n")
        .write("app/presenters/gadgets/show_presenter.rb", "module Gadgets\n  class ShowPresenter < ApplicationPresenter\n    def stamp_text\n      \"stamp\"\n    end\n  end\nend\n")
        .check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}
