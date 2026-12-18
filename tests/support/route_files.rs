//! The app behind the extra route files contract: real-blog whose
//! application.rb appends `config/routes/**/*.rb` to the route paths, with
//! the files and controller in `route_files/` (the lines application.rb
//! gains are `route_files/application_lines.rb`). Its Rails control is
//! `route_files/oracle.rb`.

use super::emit_and_run;

const ROUTES: &str = include_str!("route_files/routes.rb");
const ROUTE_CONSTANTS: &str = include_str!("route_files/route_constants.rb");
const API_V1: &str = include_str!("route_files/api_v1.rb");
const ZZ: &str = include_str!("route_files/zz.rb");
const ZZ_A: &str = include_str!("route_files/zz_a.rb");
const CONTROLLER: &str = include_str!("route_files/controller.rb");
const API_CONTROLLER: &str = include_str!("route_files/api_controller.rb");
const APPLICATION_LINES: &str = include_str!("route_files/application_lines.rb");
const PRIORITY: &str = include_str!("route_files/priority.rb");
const LISTED: &str = include_str!("route_files/listed.rb");
const NEVER: &str = include_str!("route_files/never.rb");
const HIDDEN: &str = include_str!("route_files/hidden.rb");
pub const EXPECTED: &str = include_str!("route_files/expected.json");

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/application.rb",
            "  class Application < Rails::Application\n",
            &format!("  class Application < Rails::Application\n{APPLICATION_LINES}"),
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", ROUTES)
        .edit("config/routes.rb", "Rails.application.routes.draw do\n", &format!("{ROUTE_CONSTANTS}Rails.application.routes.draw do\n"))
        .write("config/routes/api/v1.rb", API_V1)
        .write("config/routes/zz.rb", ZZ)
        .write("config/routes/zz/a.rb", ZZ_A)
        .write("config/priority.rb", PRIORITY)
        .write("config/listed.rb", LISTED)
        .write("config/never.rb", NEVER)
        .write("config/routes/.hidden.rb", HIDDEN)
        .write("app/controllers/items_controller.rb", CONTROLLER)
        .write("app/controllers/api/v1/items_controller.rb", API_CONTROLLER)
}
