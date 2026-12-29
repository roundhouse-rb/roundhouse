//! `redirect_options_app` answered by the server `spin build` makes.

use super::native_http;
use super::redirect_options_app::{ANSWERS, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_redirect_goes_where_rails_sends_it() {
    let tree = app().native_http_tree();
    let server = native_http::Server::start(&tree);
    for (path, status, location) in ANSWERS {
        let response = server.get(path);
        // The client asks as `Host: 127.0.0.1`, where the answers are for `x`.
        let location = location.replace("//x/", "//127.0.0.1/").replace("//x:", "//127.0.0.1:");
        assert_eq!((response.status, response.headers.get("location").map_or("", String::as_str)), (*status, location.as_str()), "{path}\n{}", server.log());
    }
}
