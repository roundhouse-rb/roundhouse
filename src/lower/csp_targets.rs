//! Only the Ruby family's runtime has `ActionDispatch::ContentSecurityPolicy`. Elsewhere the header write named a class
//! that is not there, so every page of an app with a policy answered 500 (TypeScript) or did not compile (Crystal).

use crate::app::App;
use crate::build_target::BuildTarget;
use crate::diagnostic::Diagnostic;
use crate::dialect::ControllerBodyItem;
use crate::expr::{Expr, ExprNode};

pub(super) fn apply(app: &mut App, target: BuildTarget) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    if matches!(target, BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel | BuildTarget::Roda | BuildTarget::Futamura) || !app.controllers.iter().any(|c| c.csp_header) {
        return diags;
    }
    // Not dropped in silence: the responses would be less restricted than the app says.
    let mut refuse = |span, whose: String| {
        diags.push(Diagnostic::unsupported(
            span,
            Some(crate::ident::Symbol::from(target.as_str())),
            "content_security_policy",
            format!("{whose} policy: only the ruby family writes the Content-Security-Policy header"),
        ));
    };
    if let Some(policy) = app.rails_application.as_ref().and_then(|lc| lc.methods.iter().find(|m| m.name.as_str() == "content_security_policy")) {
        refuse(policy.body.span, "the app's".to_string());
    }
    for controller in &mut app.controllers {
        controller.csp_header = false;
        let name = controller.name.0.as_str().to_string();
        for item in &mut controller.body {
            let ControllerBodyItem::Action { action, .. } = item else { continue };
            // `ingest::controller_csp` names these.
            let Some(index) = action.name.as_str().strip_prefix("content_security_policy_") else { continue };
            if index.parse::<usize>().is_ok() {
                refuse(action.body.span, format!("`{name}`'s"));
                action.body = Expr::new(action.body.span, ExprNode::Seq { exprs: Vec::new() });
            }
        }
    }
    diags
}
