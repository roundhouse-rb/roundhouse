//! `render_strings_app` answered by the server `spin build` makes.

use super::native_http;
use super::render_strings_app::{ANSWERS, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_rendered_string_and_a_variants_arm_are_as_rails() {
    let tree = app().native_http_tree();
    let server = native_http::Server::start(&tree);
    for (path, status, body) in ANSWERS {
        let response = server.get_with_headers(path, &[("Accept", "text/html")]);
        assert_eq!((response.status, response.body.as_str()), (*status, *body), "{path}\n{}", server.log());
    }
}
