//! The aws-sdk-s3 gem: which of its calls `runtime/gems/aws_sdk_s3/` answers.
//!
//! The runtime is a client of its own, not the gem's generated source. A method it lacks has no signature, so calling it
//! is an error as on any class. An option it lacks is reported here, since a Hash carries any key: a dropped
//! `sse_customer_key:` would store an object the app believes is encrypted.

use crate::App;
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ty::Ty;

pub const GEM: &str = "aws-sdk-s3";

/// The classes under `Aws::S3` the runtime defines, an app's own there aside.
pub const CLASSES: &[&str] = &["Bucket", "Client", "CopyOutput", "CopyResult", "Listed", "ListOutput", "Object", "Output", "Presigner", "Resource"];

const HEADERS: &[&str] = &[
    "acl", "cache_control", "content_disposition", "content_encoding", "content_language", "content_type", "metadata_directive", "server_side_encryption",
    "ssekms_key_id", "storage_class", "tagging",
];
const SETTINGS: &[&str] = &["region", "credentials", "access_key_id", "secret_access_key", "session_token", "endpoint", "force_path_style"];
const PLACE: &[&str] = &["bucket", "key"];
const LIST: &[&str] = &["prefix", "delimiter", "max_keys", "start_after", "continuation_token"];
const SIGN: &[&str] = &[
    "expires_in", "response_cache_control", "response_content_disposition", "response_content_encoding", "response_content_language",
    "response_content_type", "response_expires",
];

pub fn locked(app: &App) -> bool {
    app.gem_lock.as_ref().is_some_and(|lock| lock.has(GEM))
}

fn names_it(path: &[crate::ident::Symbol]) -> bool {
    let mut names = path.iter().map(|s| s.as_str()).skip_while(|s| s.is_empty());
    names.next() == Some("Aws") && matches!(names.next(), Some("S3" | "Credentials" | "Errors"))
}

/// Each constant of the gem's the app names, where the runtime ships.
pub fn uses(app: &App) -> Vec<crate::span::Span> {
    let mut out = Vec::new();
    if locked(app) {
        fn walk(e: &Expr, out: &mut Vec<crate::span::Span>) {
            if matches!(&*e.node, ExprNode::Const { path } if names_it(path)) {
                out.push(e.span);
            }
            e.node.for_each_child(&mut |c| walk(c, out));
        }
        super::for_each_emit_body_ref(app, &mut |body| walk(body, &mut out));
        // A superclass is in no body.
        let parents = app.library_classes.iter().map(|c| (&c.parent, c.parent_span)).chain(app.models.iter().map(|m| (&m.parent, m.parent_span)));
        for (parent, span) in parents {
            if parent.as_ref().is_some_and(|p| names_it(&p.0.as_str().split("::").map(crate::ident::Symbol::from).collect::<Vec<_>>())) {
                out.push(span);
            }
        }
    }
    out
}

/// What the operation takes, by the receiver's class.
fn options(class: &str, method: &str) -> Option<Vec<&'static str>> {
    let sets: &[&[&str]] = match (class, method) {
        ("Client", "put_object") => &[PLACE, HEADERS, &["metadata", "body"]],
        ("Client", "get_object") => &[PLACE, &["range"]],
        ("Client", "head_object" | "delete_object") => &[PLACE],
        ("Client", "copy_object") => &[PLACE, HEADERS, &["metadata", "copy_source"]],
        ("Client", "list_objects_v2") => &[&["bucket"], LIST],
        ("Object", "put") => &[HEADERS, &["metadata", "body"]],
        ("Object", "upload_file") => &[HEADERS, &["metadata"]],
        ("Object", "get") => &[&["range"]],
        ("Object", "delete") => &[],
        ("Object", "copy_to" | "copy_from" | "move_to") => &[PLACE, HEADERS, &["metadata"]],
        ("Object", "presigned_url") => &[SIGN, HEADERS],
        ("Presigner", "presigned_url") => &[PLACE, SIGN, HEADERS],
        ("Bucket", "objects") => &[LIST, &["bucket"]],
        ("Client", "new") => &[SETTINGS],
        ("Resource" | "Bucket" | "Object" | "Presigner", "new") => &[SETTINGS, &["client"]],
        _ => return None,
    };
    Some(sets.concat())
}

/// Each literal option of a call that the runtime does not carry out.
pub fn unmodeled(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if !locked(app) {
        return out;
    }
    fn walk(e: &Expr, out: &mut Vec<Diagnostic>) {
        if let ExprNode::Send { recv: Some(recv), method, args, .. } = &*e.node {
            let class = match (&*recv.node, &recv.ty) {
                (ExprNode::Const { path }, _) if names_it(path) && method.as_str() == "new" => path.last().map(|s| s.as_str().to_string()),
                (_, Some(Ty::Class { id, .. })) => id.0.as_str().strip_prefix("Aws::S3::").map(str::to_string),
                _ => None,
            };
            if let Some(known) = class.and_then(|class| options(&class, method.as_str())) {
                for arg in args {
                    let ExprNode::Hash { entries, .. } = &*arg.node else { continue };
                    for (key, _) in entries {
                        if let ExprNode::Lit { value: Literal::Sym { value } } = &*key.node
                            && !known.contains(&value.as_str())
                        {
                            out.push(Diagnostic::unsupported(e.span, None, GEM, format!("`{method}` with `{value}:` is not modeled")));
                        }
                    }
                }
            }
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    super::for_each_emit_body_ref(app, &mut |body| walk(body, &mut out));
    out
}
