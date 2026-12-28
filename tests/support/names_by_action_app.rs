//! Classes a controller names from its own path and the action being run (#1453): one presenter per action, through a
//! concern, an inherited `presenter`, a filter's ivar, `const_get`, a view and a partial.
//! Shared by `emit_and_run::names_by_action` (ruby) and `spinel_toolchain::names_by_action`.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/names_by_action_controller_test.rb";

macro_rules! files {
    ($($path:literal),* $(,)?) => { &[$(($path, include_str!(concat!("names_by_action/", $path)))),*] };
}

const FILES: &[(&str, &str)] = files![
    "app/controllers/concerns/presentable_concern.rb",
    "app/controllers/products/product_controller.rb",
    "app/controllers/shop/aliased_controller.rb",
    "app/controllers/shop/base_controller.rb",
    "app/controllers/shop/catalogs_controller.rb",
    "app/controllers/shop/gets_controller.rb",
    "app/controllers/shop/kids_controller.rb",
    "app/controllers/shop/loud_controller.rb",
    "app/controllers/shop/memos_controller.rb",
    "app/controllers/shop/readers_controller.rb",
    "app/controllers/shop/renamed_controller.rb",
    "app/controllers/shop/safes_controller.rb",
    "app/controllers/shop/widgets_controller.rb",
    "app/presenters/application_presenter.rb",
    "app/presenters/products/product/listing_presenter.rb",
    "app/presenters/products/product/show_presenter.rb",
    "app/presenters/shop/aliased_show_presenter.rb",
    "app/presenters/shop/catalog/edit_presenter.rb",
    "app/presenters/shop/catalog/index_presenter.rb",
    "app/presenters/shop/catalog/show_presenter.rb",
    "app/presenters/shop/get_show_presenter.rb",
    "app/presenters/shop/kid_page.rb",
    "app/presenters/shop/loud_show_presenter.rb",
    "app/presenters/shop/memo_first_presenter.rb",
    "app/presenters/shop/memo_fourth_presenter.rb",
    "app/presenters/shop/memo_second_presenter.rb",
    "app/presenters/shop/parent_page.rb",
    "app/presenters/shop/reader_edit_presenter.rb",
    "app/presenters/shop/reader_show_presenter.rb",
    "app/presenters/shop/renamed/special_presenter.rb",
    "app/presenters/shop/safe_show_presenter.rb",
    "app/presenters/shop/widget/show_presenter.rb",
    "app/views/shop/catalogs/_line.html.erb",
    "app/views/shop/catalogs/show.html.erb",
    "app/views/shop/memos/fourth.html.erb",
    "app/views/shop/readers/edit.html.erb",
    "app/views/shop/readers/show.html.erb",
    "app/views/shop/widgets/show.html.erb",
    "test/controllers/names_by_action_controller_test.rb",
];

const ROUTES: &str = "  namespace :shop do\n    resources :catalogs, only: [:index, :show, :edit]\n    resources :widgets, only: [:show]\n    get \"renamed/show\", to: \"renamed#show\"\n    get \"memos/first\", to: \"memos#first\"\n    get \"memos/second\", to: \"memos#second\"\n    get \"memos/third\", to: \"memos#third\"\n    get \"memos/fourth\", to: \"memos#fourth\"\n    get \"aliased/show\", to: \"aliased#show\"\n    get \"kids/show\", to: \"kids#show\"\n    get \"readers/show\", to: \"readers#show\"\n    get \"readers/edit\", to: \"readers#edit\"\n    get \"gets/show\", to: \"gets#show\"\n    get \"safes/show\", to: \"safes#show\"\n    get \"safes/other\", to: \"safes#other\"\n    get \"loud/show\", to: \"loud#show\"\n    get \"loud/other\", to: \"loud#other\"\n  end\n  namespace :products do\n    get \"product/show\", to: \"product#show\"\n    get \"product/listing\", to: \"product#listing\"\n    get \"product/plain\", to: \"product#plain\"\n  end\n";

pub fn app() -> emit_and_run::Overlay {
    let draw = "Rails.application.routes.draw do\n";
    FILES.iter().fold(emit_and_run::real_blog(), |app, (path, text)| app.write(path, text)).edit("config/routes.rb", draw, &format!("{draw}{ROUTES}"))
}
