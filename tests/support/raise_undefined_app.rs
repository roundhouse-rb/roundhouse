//! `raise X` where the app has an `X` only inside a class the raising one does not reach, against what Rails 8.1.4
//! answers (`raise_undefined/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    let mut overlay = empty_app()
        .write("Gemfile.lock", "GEM\n  remote: https://rubygems.org/\n  specs:\n    rails (8.1.4)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  rails\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\n  create_table \"shops\" do |t|\n    t.string \"name\"\n  end\nend\n");
    for file in include_str!("raise_undefined/app.rb").split("# file ").skip(1) {
        let (path, text) = file.split_once('\n').expect("a path, then the file");
        overlay = overlay.write(path, text);
    }
    overlay
}

pub fn script() -> String {
    format!(
        "WANT = {:?}.split(\"\\n\")\ngot = Asker.asked\napart = WANT.zip(got).reject {{ |want, line| want == line }}\nraise apart.map {{ |want, line| \"want #{{want}}\\n got #{{line}}\" }}.join(\"\\n\") unless apart.empty? && got.size == WANT.size\nputs \"raises as Rails\"\n",
        include_str!("raise_undefined/rails.txt")
    )
}
