//! A chained empty seed (`a = b = []`, `a = b = {}`) takes the type its later writes give it down to the literal, as
//! the direct `b = []` does: Crystal declares the literal, and a stale `[] of String` rejects `b << 1`.
use roundhouse::analyze::Analyzer;
use std::collections::HashMap;
use std::path::PathBuf;

const SOURCE: &str = r#"class SeedProbe
  def direct_array
    b = []
    b << 1
    b
  end

  def chained_array
    a = b = []
    b << 1
    a
  end

  def direct_hash
    h = {}
    h[:count] = 1
    h
  end

  def chained_hash
    g = h = {}
    h[:count] = 1
    g
  end
end
"#;

fn crystal_bodies() -> HashMap<String, String> {
    let mut app = roundhouse::ingest::ingest_app_from_tree(HashMap::from([(
        PathBuf::from("app/lib/seed_probe.rb"),
        SOURCE.as_bytes().to_vec(),
    )]))
    .unwrap();
    Analyzer::new(&app).analyze(&mut app);
    let class = app.library_classes.iter().find(|c| c.name.0.as_str() == "SeedProbe").unwrap();
    class
        .methods
        .iter()
        .map(|m| (m.name.as_str().to_string(), roundhouse::emit::crystal::emit_expr_for_runtime(&m.body)))
        .collect()
}

fn literal_decl(body: &str, open: &str) -> String {
    let at = body.find(open).unwrap_or_else(|| panic!("no `{open}` in {body}"));
    body[at..].lines().next().unwrap().to_string()
}

#[test]
fn a_chained_empty_seed_is_declared_as_its_direct_form() {
    let b = crystal_bodies();
    assert_eq!(literal_decl(&b["chained_array"], "[] of"), literal_decl(&b["direct_array"], "[] of"), "{b:#?}");
    assert_eq!(literal_decl(&b["chained_hash"], "{} of"), literal_decl(&b["direct_hash"], "{} of"), "{b:#?}");
}
