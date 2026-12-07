# frozen_string_literal: true
# ActiveRecord::Encryption::Errors — the error hierarchy app code and
# `runtime/spinel/active_record_encryption.rb` raise and rescue.
#
# Ruby-family home, same as ConnectionNotEstablished: the strict
# targets do not load this file.
module ActiveRecord
  module Encryption
    module Errors
      class Base < StandardError
      end

      class Decryption < Base
      end

      class Configuration < Base
      end

      class EncryptedContentIntegrity < Base
      end

      class KeyProvider < Base
      end
    end
  end
end
