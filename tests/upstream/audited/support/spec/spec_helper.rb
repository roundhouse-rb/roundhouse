# frozen_string_literal: true

# In place of upstream's helper, which loads the gem and a Rails app: the models of upstream's `support/active_record/models.rb`
# are `app/`, compiled, so what the specs exercise is what `src/ingest/audited.rs` writes into a model.
require "audited_spec_helpers"

ENV["BLOG_DB"] = ":memory:"
require File.join($LOADED_FEATURES.grep(%r{/boot\.rb\z}).map { |f| File.dirname(f) }.find { |dir| File.exist?(File.join(dir, "main.rb")) }, "main")
Main.configure_default_adapter!

# Upstream's names for them. Not the modules themselves in `app/`: `ActiveRecord::Base` inside `Models::ActiveRecord` is
# looked for there first.
module Models
  module ActiveRecord
    %w[
      AccessibleAfterDeclarationUser AccessibleBeforeDeclarationUser CommentRequiredUser Company MaxAuditsUser
      NoAttributeProtectionUser NoUpdateWithCommentOnlyUser OnCreateCommentRequiredUser OnCreateDestroy
      OnCreateDestroyExceptName OnCreateDestroyUser OnCreateUpdate OnDestroyCommentRequiredUser OnTouchOnly
      OnUpdateCommentRequiredUser OnUpdateDestroy OwnedCompany Owner User UserExceptPassword
      UserMultipleRedactedAttributes UserOnlyName UserOnlyPassword UserRedactedPassword
      UserRedactedPasswordCustomRedaction UserWithAfterAudit UserWithEncryptedPassword UserWithReadOnlyAttrs
    ].each { |name| const_set(name, Object.const_get(name)) }
  end
end

# Folded away where an app reads it.
module ActiveRecord::VERSION
  MAJOR = 8
end

# What the specs name of the gem's own modules, and the settings the compiler reads instead.
module Audited
  module Auditor
    module AuditedInstanceMethods
      REDACTED = "[REDACTED]"
    end

    module AuditedClassMethods; end
  end

  def self.audit_class = Audited::Audit
end

module SingleCov
  def self.covered!(**) = nil
end

# Written out where an app calls them.
class Integer
  { day: 86_400, hour: 3_600, week: 604_800, month: 2_629_746, year: 31_556_952 }.each { |unit, seconds| define_method(unit) { self * seconds } }
  def seconds = self
  def ago = Time.now.utc - self
end

# A class a spec makes as it runs is not compiled. Not left undefined, which would stop the file before its other examples.
class ActiveRecord::Base
  def self.audited(*) = nil
  def self.non_audited_columns=(_columns)
  end
end

RSpec.configure do |config|
  config.include AuditedSpecHelpers
  config.before { ActiveRecord::Base.connection.execute("DELETE FROM audits") }
end
