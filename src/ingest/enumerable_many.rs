//! ActiveSupport's `Enumerable#many?` on a class of the program that includes `Enumerable` (mission_control's
//! `IdentifiedElements`, whose `application.servers.many?` picks the server tabs). Rails 8.1.4 adds `many?` to
//! `Enumerable` itself, so every includer answers it; the runtimes cannot reopen `Enumerable`, so each such class gets
//! the method, written as ActiveSupport's: without a block, more than one element; with one, more than one element the
//! block accepts, stopping at the second.
//!
//! Not a class that defines its own `many?`, which Ruby finds before the module's, nor one with another mixin or a
//! parent that defines one.

use crate::app::App;
use crate::dialect::MethodReceiver;

const SOURCE: &str = "class GeneratedEnumerableMany\n  def many?\n    return to_a.length > 1 unless block_given?\n\n    count = 0\n    each do |*args|\n      count += 1 if yield(*args)\n      return true if count > 1\n    end\n    false\n  end\nend\n";

pub(crate) fn add_many(app: &mut App) {
    // (nor one whose other mixins or ancestors define many?: Ruby may find theirs first, and which comes first is
    // not decided here)
    let own_many = |lc: &crate::dialect::LibraryClass| lc.methods.iter().any(|m| m.name.as_str() == "many?" && m.receiver == MethodReceiver::Instance);
    let definers: crate::det::HashSet<String> =
        app.library_classes.iter().filter(|lc| own_many(lc)).map(|lc| lc.name.0.as_str().to_string()).collect();
    // (a name written from the top, `::M`, is that one only; a relative one may be any namespace's)
    let named = |n: &crate::ident::ClassId| match n.0.as_str().strip_prefix("::") {
        Some(top) => definers.contains(top),
        None => {
            let n = n.0.as_str();
            definers.iter().any(|d| d == n || d.ends_with(&format!("::{n}")))
        }
    };
    let enumerable = |m: &crate::ident::ClassId| m.0.as_str().trim_start_matches("::") == "Enumerable";
    let wants = |lc: &crate::dialect::LibraryClass| {
        !lc.is_module
            && lc.includes.iter().any(|m| enumerable(m))
            && !own_many(lc)
            && !lc.includes.iter().any(|m| !enumerable(m) && named(m))
            && !lc.parent.as_ref().is_some_and(|p| named(p))
    };
    if !app.library_classes.iter().any(wants) {
        return;
    }
    let Ok(Some(generated)) = super::library_class::ingest_library_class(SOURCE.as_bytes(), "<enumerable_many>") else { return };
    for lc in app.library_classes.iter_mut().filter(|lc| wants(lc)) {
        for method in &generated.methods {
            let mut method = method.clone();
            method.enclosing_class = Some(lc.name.0.clone());
            lc.methods.push(method);
        }
    }
}
