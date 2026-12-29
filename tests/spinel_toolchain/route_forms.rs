//! `route_forms_app` answered by the server `spin build` makes: `Main.dispatch_core`, which the CRuby half asks, is that family's alone.

use super::emit_and_run::Overlay;
use super::{native_http, route_forms_app};

fn answers(app: Overlay, expected: &str) {
    let tree = app.native_http_tree();
    let server = native_http::Server::start(&tree);
    let answered: String = expected
        .lines()
        .map(|line| {
            let path = line.split(' ').next().expect("a path");
            let response = server.get_with_headers(path, &[("Accept", "text/html"), ("X-Forwarded-For", "1.1.1.1")]);
            let body = if response.status == 200 { response.body.as_str() } else { "" };
            format!("{}\n", format!("{path} {} {body}", response.status).trim_end())
        })
        .collect();
    assert_eq!(answered, expected, "{}", server.log());
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn each_form_draws_what_rails_draws() {
    answers(route_forms_app::drawn_app(), route_forms_app::DRAWN);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_constraint_the_path_has_no_segment_for_is_asked_of_the_request() {
    answers(route_forms_app::asked_app(), route_forms_app::ASKED);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_requirement_written_twice_is_the_one_rails_takes() {
    answers(route_forms_app::ordered_app(), route_forms_app::ORDERED);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn the_forms_beside_them_are_as_rails() {
    answers(route_forms_app::beside_app(), route_forms_app::BESIDE);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_helper_takes_its_optional_segments_as_rails_does() {
    answers(route_forms_app::optional_app(), route_forms_app::OPTIONAL);
}
