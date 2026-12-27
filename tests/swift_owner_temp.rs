//! A local bound from a controller's `@ivar` on Swift. The ivar is
//! declared implicitly unwrapped (`var article: Article!`, Swift's
//! lateinit), and a member read on it unwraps it implicitly. A local
//! inferred from it is a plain `Article?` instead, so the association-
//! build temp `let rhBuildOwner0 = article` (#1181) made the next
//! `rhBuildOwner0.id` a compile error (`value of optional type
//! 'Article?' must be unwrapped`). The local now takes the ivar's
//! non-optional type, which unwraps it as the member read did. The
//! compile itself is `swift_toolchain` / `emit_and_run`'s ignored Swift
//! tests, which CI runs.

use roundhouse::project::BuildTarget;

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

#[test]
fn an_owner_temp_from_an_implicitly_unwrapped_ivar_is_not_optional() {
    let (emitted, errors) = emit_and_run::real_blog().emit(BuildTarget::Swift);
    assert!(errors.is_empty(), "{errors:#?}");
    let controller = std::fs::read_to_string(emitted.join("Sources/App/app/controllers/CommentsController.swift")).expect("CommentsController.swift");
    assert!(controller.contains("var article: Article!"), "{controller}");
    assert!(controller.contains("let rhBuildOwner0: Article = article"), "{controller}");
    assert!(controller.contains("rhBuildOwner0.id"), "{controller}");
}

/// Only the build's owner temp: a lazy reader binds its implicitly-unwrapped
/// ivar to a local precisely to test it for nil, so that local stays optional.
#[test]
fn a_local_that_tests_an_ivar_for_nil_stays_optional() {
    let last = "  validates :body, presence: true, length: { minimum: 10 }\n";
    let reader = "\n  def first_comment\n    cached = @first_comment\n    return cached unless cached.nil?\n    @first_comment = comments.first\n    @first_comment\n  end\n";
    let (emitted, errors) = emit_and_run::real_blog().edit("app/models/article.rb", last, &format!("{last}{reader}")).emit(BuildTarget::Swift);
    assert!(errors.is_empty(), "{errors:#?}");
    let article = std::fs::read_to_string(emitted.join("Sources/App/app/models/Article.swift")).expect("Article.swift");
    assert!(article.contains("let cached = "), "{article}");
}

/// The provenance is the build's own, not the name: an app local that
/// happens to be spelled like the temp (`rh_build_owner_7 = @article`)
/// is the user's and keeps its inferred optional.
#[test]
fn a_user_local_named_like_the_owner_temp_stays_optional() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/controllers/comments_controller.rb",
            "    @comment = @article.comments.find(params.expect(:id))\n",
            "    rh_build_owner_7 = @article\n    head :not_found if rh_build_owner_7.nil?\n    @comment = @article.comments.find(params.expect(:id))\n",
        )
        .emit(BuildTarget::Swift);
    assert!(errors.is_empty(), "{errors:#?}");
    let controller = std::fs::read_to_string(emitted.join("Sources/App/app/controllers/CommentsController.swift")).expect("CommentsController.swift");
    assert!(controller.contains("let rhBuildOwner0: Article = article"), "{controller}");
    assert!(!controller.contains("rhBuildOwner7: Article"), "{controller}");
}
