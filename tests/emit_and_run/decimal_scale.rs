//! A decimal column is rounded to its scale where it is written and where a condition names it, as Rails casts both.

use super::decimal_scale_app::{SCRIPT, app};

#[test]
fn a_decimal_is_written_and_found_at_its_scale() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("decimals keep their scale"), "{}", run.stdout);
}

#[test]
fn a_bulk_insert_rounds_a_decimal() {
    let run = app().run_ruby(
        r#"Item.insert_all([{ price: "4.449", name: "i" }])
got = Item.stored(Item.last.id)
raise got.inspect unless got == 4.45
puts "a bulk insert rounds"
"#,
    );
    run.assert_passes();
    assert!(run.stdout.contains("a bulk insert rounds"), "{}", run.stdout);
}
