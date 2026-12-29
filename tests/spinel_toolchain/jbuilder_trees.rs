//! `jbuilder_trees_app` answered by the server `spin build` makes.

use super::jbuilder_trees_app::{TEMPLATES, app};
use super::native_http;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_template_is_the_json_jbuilder_builds() {
    let tree = app().native_http_tree();
    let server = native_http::Server::start(&tree);
    for (name, _, body) in TEMPLATES {
        let response = server.get(&format!("/{name}"));
        assert_eq!((response.status, response.body.as_str()), (200, *body), "{name}\n{}", server.log());
    }
}
