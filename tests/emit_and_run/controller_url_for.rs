use super::controller_url_for_app::{TEST, app};
use super::emit_and_run::real_blog;

#[test]
fn a_controllers_url_for_writes_the_routes_url() {
    app().run_test(TEST).assert_passes();
}

const OWN: &str = r##"class MineController < ApplicationController
  def show
    render plain: url_for(action: "show")
  end

  private

  def url_for(options)
    "mine " + options[:action]
  end
end
"##;

const OTHER: &str = r##"class OthersController < ApplicationController
  def show
    render plain: url_for(action: "show")
  end
end
"##;

#[test]
fn a_controllers_own_url_for_is_called_there_and_nowhere_else() {
    real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/mine\", to: \"mine#show\"\n  get \"/other\", to: \"others#show\"\n",
        )
        .write("app/controllers/mine_controller.rb", OWN)
        .write("app/controllers/others_controller.rb", OTHER)
        .write(
            "test/controllers/mine_controller_test.rb",
            "require \"test_helper\"\n\nclass MineControllerTest < ActionDispatch::IntegrationTest\n  test \"own\" do\n    get \"/mine\"\n    assert_equal \"mine show\", response.body\n    get \"/other\"\n    assert_equal \"http://www.example.com/other\", response.body\n  end\nend\n",
        )
        .run_test("test/controllers/mine_controller_test.rb")
        .assert_passes();
}
