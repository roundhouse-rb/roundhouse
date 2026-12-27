use super::sti_belongs_to_app::{app, SCRIPT};

#[test]
fn a_subclass_has_the_belongs_to_and_scopes_it_declares() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("merchants passed"), "{}", run.stdout);
}

/// One that writes when its record is saved would do so for the parent and the siblings, and a name two subclasses give
/// different classes has no one meaning on the parent.
#[test]
fn a_belongs_to_the_parent_cannot_hold_is_reported() {
    for provider in [
        "class ProviderMerchant < Merchant\n  belongs_to :target, class_name: \"Family\", touch: true\nend\n",
        "class ProviderMerchant < Merchant\n  belongs_to :family, class_name: \"Merchant\", optional: true\nend\n",
    ] {
        let (_, errors) = app().write("app/models/provider_merchant.rb", provider).emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("belongs_to") && e.contains("`ProviderMerchant`")), "{provider}\n{errors:#?}");
    }
}

#[test]
fn a_scope_of_the_subclass_s_own_names_is_reported() {
    for scope in ["LIMIT = 2\n  scope :few, -> { limit(LIMIT) }", "def self.most = 2\n  scope :few, -> { limit(most) }",
        "class << self\n    attr_accessor :most\n  end\n  scope :few, -> { limit(most) }", "def self.most(id) = id\n  scope :few, -> { where(id: [1].map(&method(:most))) }",
        "scope :few, -> { limit(2) }\n\n  def self.few = limit(1)"] {
        let provider = format!("class ProviderMerchant < Merchant\n  {scope}\nend\n");
        let (_, errors) = app().write("app/models/provider_merchant.rb", &provider).emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("`scope`") && e.contains("`ProviderMerchant`")), "{provider}\n{errors:#?}");
    }
}

/// Rails finds `ProviderMerchant::Family` from the subclass, and not from its parent.
#[test]
fn a_target_inside_the_subclass_is_reported() {
    let (_, errors) = app()
        .write("app/models/provider_merchant.rb", "class ProviderMerchant < Merchant\n  belongs_to :shop, class_name: \"Family\", foreign_key: :target_id, optional: true\nend\n")
        .write("app/models/provider_merchant/family.rb", "class ProviderMerchant::Family < ApplicationRecord\n  self.table_name = \"families\"\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("belongs_to") && e.contains("`ProviderMerchant`")), "{errors:#?}");
}
