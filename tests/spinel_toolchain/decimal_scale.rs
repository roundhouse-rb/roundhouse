//! The native half of `emit_and_run::decimal_scale`, and what the BigDecimal in the slot is worth there.

use super::decimal_scale_app::{SCRIPT, app};

/// What the same rows answer on Rails 8.1.4.1.
const ANSWERS: &str = r##"decimals keep their scale
0.3
1.5/4/4.5
3.75
6
1.5
2.25
1.5 2.25
x=3.75
0.0
{"price":"1.5","whole":4}
{"p":"1.5"}
[true, false, false]
decimals add up exactly
"##;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_decimal_is_written_and_found_at_its_scale_natively() {
    let script = format!(
        r##"Db.configure(":memory:")
Schema.statements.each {{ |sql| Db.exec(sql) }}
ActiveRecord.adapter = SqliteAdapter
{SCRIPT}
a = Item.create!(rate: "0.1", price: "1.5", whole: "4.7", name: "x")
b = Item.create!(rate: "0.2", price: "2.25", whole: 2, name: "x")
a = Item.find(a.id)
b = Item.find(b.id)
puts (a.rate + b.rate).to_s
puts "#{{a.price}}/#{{a.whole}}/#{{b.price * 2}}"
puts Item.answers("x")
puts "decimals add up exactly"
"##
    );
    let run = app().run_spinel_with_rbs(&script);
    run.assert_passes();
    assert!(run.stdout.contains(ANSWERS), "{}", run.stdout);
}
