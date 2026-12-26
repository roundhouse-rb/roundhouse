//! The builders and readers Rails defines for a `belongs_to` (`build_shop`, `create_shop!`, `reset_shop`), against what
//! Rails 8.1.4 answers (`belongs_to_builders/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    let mut overlay = empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", include_str!("belongs_to_builders/schema.rb"));
    for file in include_str!("belongs_to_builders/app.rb").split("# file ").skip(1) {
        let (path, text) = file.split_once('\n').expect("a path, then the file");
        overlay = overlay.write(path, text);
    }
    overlay
}

pub fn script() -> String {
    format!(
        "WANT = {:?}.split(\"\\n\")\ngot = Item.asked\napart = WANT.zip(got).reject {{ |want, line| want == line }}\nraise apart.map {{ |want, line| \"want #{{want}}\\n got #{{line}}\" }}.join(\"\\n\") unless apart.empty? && got.size == WANT.size\nputs \"builders passed\"\n",
        include_str!("belongs_to_builders/rails.txt")
    )
}
