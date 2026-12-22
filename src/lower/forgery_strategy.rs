//! `protect_from_forgery with:` names what a forged request gets: a 422, or the action run with an empty session.
//! The framework's own filter picks the runtime's method for it as the app is compiled. The app may ask
//! `verify_authenticity_token` itself as well, by name or as the `super` of its override, from a method that
//! controllers with other strategies inherit. So the runtime asks the controller that runs.

use super::controller_to_library::{ancestor_chain, forgery_strategy};
use crate::dialect::{Controller, LibraryClass, MethodVisibility};
use crate::ty::Ty;

/// A `_forgery_strategy` on each controller with another strategy than its parent's.
///
/// ```ruby
/// def _forgery_strategy
///   "null_session"
/// end
/// ```
pub(crate) fn state_forgery_strategies(lcs: &mut [LibraryClass], controllers: &[Controller]) {
    for controller in controllers {
        let ancestors = ancestor_chain(controller, controllers);
        let inherited = ancestors.split_last().map_or("exception", |(parent, above)| forgery_strategy(parent, above));
        let strategy = forgery_strategy(controller, &ancestors);
        if strategy == inherited {
            continue;
        }
        let Some(lc) = lcs.iter_mut().find(|lc| lc.name == controller.name) else { continue };
        let source = format!("def _forgery_strategy\n  \"{strategy}\"\nend\n");
        let methods = crate::runtime_src::parse_methods(&source)
            .unwrap_or_else(|e| panic!("_forgery_strategy: generated source failed to parse: {e}\n{source}"));
        for mut method in methods {
            method.enclosing_class = Some(lc.name.0.clone());
            method.signature = Some(crate::lower::typing::fn_sig(vec![], Ty::Str));
            method.visibility = MethodVisibility::Private;
            lc.methods.push(method);
        }
    }
}
