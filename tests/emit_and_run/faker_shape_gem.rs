use roundhouse::build_target::BuildTarget;

use super::faker_shape_gem;

fn tree_text(dir: &std::path::Path) -> String {
    let mut out = String::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.push_str(&tree_text(&path));
        } else if path.extension().is_some_and(|e| e == "rb") {
            out.push_str(&std::fs::read_to_string(&path).unwrap_or_default());
        }
    }
    out
}

#[test]
fn the_spinel_tree_dispatches_parse_tokens_by_name() {
    let (emitted, errors) = faker_shape_gem::overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let text = tree_text(&emitted);
    assert!(!text.contains("const_get(kls"), "parse still looks its class up at run time");
    assert!(!text.contains("cls.send(meth)"), "parse still sends a built name");
    assert!(text.contains("return Faker::Name.first_name if cls == \"Name\" && meth == \"first_name\""), "the qualified token is not dispatched");
    assert!(text.contains("return Faker::Team.creature if meth == \"creature\""), "the bare token is not dispatched on its class");
    assert!(!text.contains("class Gadget"), "a generator nothing reaches is in the Spinel tree");
}

#[test]
fn a_token_whose_last_definition_takes_an_argument_raises_in_the_spinel_tree() {
    let (emitted, errors) = faker_shape_gem::arity_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let text = tree_text(&emitted);
    assert!(
        text.contains("raise ArgumentError, \"wrong number of arguments (given 0, expected 1)\" if meth == \"nickname\""),
        "the token's call does not raise as Ruby's send does"
    );
    assert!(text.contains("raise ArgumentError, \"wrong number of arguments (given 0, expected 1)\" if meth == \"styled\""), "an optional keyword counted as a positional");
    assert!(
        text.contains("raise ArgumentError, \"wrong number of arguments (given 0, expected 1; required keyword: key)\" if meth == \"keyed\""),
        "a required keyword left out of the message"
    );
}
