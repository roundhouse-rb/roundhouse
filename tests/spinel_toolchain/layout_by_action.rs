//! `layout_by_action_app` answered by the server `spin build` makes.

use super::layout_by_action_app::{ANSWERS, app};
use super::native_http;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_layout_method_is_read_for_each_action() {
    let tree = app().native_http_tree();
    let server = native_http::Server::start(&tree);
    for (path, body) in ANSWERS {
        let response = server.get(path);
        assert_eq!((response.status, response.body.as_str()), (200, *body), "{path}\n{}", server.log());
    }
}
