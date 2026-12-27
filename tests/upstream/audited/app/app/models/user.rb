class User < ApplicationRecord
  audited except: :password
  attribute :non_column_attr
  enum :status, {active: 0, reliable: 1, banned: 2}

  def name=(val)
    write_attribute(:name, CGI.escapeHTML(val))
  end
end
