//! Emitter shapes the router tests leaned on: a block of several params over an Array of Arrays unpacks one row,
//! a one-argument String `split` drops trailing empty fields as Ruby does, and `(a || b) && c` keeps its grouping.
use roundhouse::analyze::Analyzer;
use std::collections::HashMap;
use std::path::PathBuf;

const SOURCE: &str = r#"class RowProbe
  def rows
    [["a", "b"], ["c", "d"]].map { |x, y| x + y }
  end

  def rows_without_params
    [["a", "b"]].each { puts "x" }
  end

  def split_bare
    "a,b,".split ","
  end

  def grouped
    (1 == 1 || 2 == 2) && 3 == 3
  end
end
"#;

fn bodies(emit: fn(&roundhouse::expr::Expr) -> String) -> HashMap<String, String> {
    let mut app = roundhouse::ingest::ingest_app_from_tree(HashMap::from([(
        PathBuf::from("app/lib/row_probe.rb"),
        SOURCE.as_bytes().to_vec(),
    )]))
    .unwrap();
    Analyzer::new(&app).analyze(&mut app);
    let class = app.library_classes.iter().find(|c| c.name.0.as_str() == "RowProbe").unwrap();
    class.methods.iter().map(|m| (m.name.as_str().to_string(), emit(&m.body))).collect()
}

#[test]
fn crystal_unpacks_rows_and_trims_split() {
    let b = bodies(roundhouse::emit::crystal::emit_expr_for_runtime);
    assert!(b["rows"].contains("|(x, y)|"), "{}", b["rows"]);
    assert!(b["split_bare"].contains(").reverse.skip_while(&.empty?).reverse"), "{}", b["split_bare"]);
}

#[test]
fn kotlin_unpacks_rows_trims_split_and_keeps_grouping() {
    let b = bodies(roundhouse::emit::kotlin::emit_expr_for_runtime);
    assert!(b["rows"].contains("(x, y) ->"), "{}", b["rows"]);
    assert!(b["split_bare"].contains("dropLastWhile"), "{}", b["split_bare"]);
    assert!(b["grouped"].starts_with("(") && b["grouped"].contains(") && "), "{}", b["grouped"]);
    assert!(!b["rows_without_params"].is_empty());
}

const WIDE_SOURCE: &str = r#"class WideRowProbe
  def wide
    [[1, 2, 3, 4, 5, 6]].map { |a, b, c, d, e, f| f }
  end
end
"#;

#[test]
fn kotlin_binds_a_row_past_five_params_by_index() {
    let mut app = roundhouse::ingest::ingest_app_from_tree(HashMap::from([(
        PathBuf::from("app/lib/wide_row_probe.rb"),
        WIDE_SOURCE.as_bytes().to_vec(),
    )]))
    .unwrap();
    Analyzer::new(&app).analyze(&mut app);
    let class = app.library_classes.iter().find(|c| c.name.0.as_str() == "WideRowProbe").unwrap();
    let wide = roundhouse::emit::kotlin::emit_expr_for_runtime(&class.methods[0].body);
    assert!(wide.contains("var f = __row[5]") && !wide.contains("(a, b, c, d, e, f) ->"), "{wide}");
}

const ACC_SOURCE: &str = r#"class AccRowProbe
  def total
    [["a", "b"]].inject(0) { |sum, row| sum + row.size }
  end
end
"#;

#[test]
fn kotlin_leaves_an_accumulator_block_unsplit() {
    let mut app = roundhouse::ingest::ingest_app_from_tree(HashMap::from([(
        PathBuf::from("app/lib/acc_row_probe.rb"),
        ACC_SOURCE.as_bytes().to_vec(),
    )]))
    .unwrap();
    Analyzer::new(&app).analyze(&mut app);
    let class = app.library_classes.iter().find(|c| c.name.0.as_str() == "AccRowProbe").unwrap();
    let total = roundhouse::emit::kotlin::emit_expr_for_runtime(&class.methods[0].body);
    assert!(!total.contains("(sum, row)") && !total.contains("__row"), "{total}");
}
