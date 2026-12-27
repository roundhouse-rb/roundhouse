class NoUpdateWithCommentOnlyUser < ApplicationRecord
  self.table_name = "users"
  audited update_with_comment_only: false
end
