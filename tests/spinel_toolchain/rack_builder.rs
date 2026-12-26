//! The Spinel twin of `tests/emit_and_run/rack_builder.rs`.

use super::{native_http, rack_builder_app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_middleware_stacks_its_own_with_rack_builder_natively() {
    let tree = rack_builder_app::app().native_http_tree();
    let server = native_http::Server::start(&tree);
    for (path, tags, log) in rack_builder_app::CASES {
        let response = server.get(path);
        let header = |name: &str| response.headers.get(name).map_or("", String::as_str);
        assert_eq!((response.status, header("x-tags"), header("x-log")), (200, *tags, *log), "{path}\n{}", server.log());
    }
}
