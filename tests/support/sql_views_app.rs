//! Models on a SQL view (`create_view`, as scenic's schema dump writes it from PostgreSQL), against what Rails 8.1.4
//! answers over the same query (`sql_views/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    let mut overlay = empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", include_str!("sql_views/schema.rb"));
    for file in include_str!("sql_views/app.rb").split("# file ").skip(1) {
        let (path, text) = file.split_once('\n').expect("a path, then the file");
        overlay = overlay.write(path, text);
    }
    overlay
}

pub fn script() -> String {
    format!(
        "WANT = {:?}.split(\"\\n\")\ngot = ShopVisit.asked\napart = WANT.zip(got).reject {{ |want, line| want == line }}\nraise apart.map {{ |want, line| \"want #{{want}}\\n got #{{line}}\" }}.join(\"\\n\") unless apart.empty? && got.size == WANT.size\nputs \"views passed\"\n",
        include_str!("sql_views/rails.txt")
    )
}
