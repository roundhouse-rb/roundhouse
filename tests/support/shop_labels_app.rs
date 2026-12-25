//! An enum that takes another enum's mapping, and a has_one whose class inherits its table, against what Rails 8.1.4
//! answers (`shop_labels/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", include_str!("shop_labels/schema.rb"))
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/custom_label.rb", include_str!("shop_labels/labels.rb"))
        .write("app/models/shop_label.rb", include_str!("shop_labels/shop_label.rb"))
        .write("app/models/staff_label.rb", include_str!("shop_labels/staff_label.rb"))
        .write("app/models/shop.rb", include_str!("shop_labels/shop.rb"))
        // The assignments the script makes, where the app makes them.
        .write(
            "app/models/relabel.rb",
            "class Relabel\n  def self.shop(shop, label) = shop.shop_label = label\n  def self.staff(shop, label) = shop.staff_label = label\nend\n",
        )
}

pub fn script() -> String {
    format!(
        r##"{}
WANT = {:?}.split("\n")
raise "#{{LINES.size}} lines, want #{{WANT.size}}" unless LINES.size == WANT.size
apart = WANT.zip(LINES).reject {{ |want, got| want == got }}
raise apart.map {{ |want, got| "want #{{want}}\n got #{{got}}" }}.join("\n") unless apart.empty?
puts "shop labels passed"
"##,
        include_str!("shop_labels/probe.rb"),
        include_str!("shop_labels/rails.txt")
    )
}
