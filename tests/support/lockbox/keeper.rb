class Keeper < ApplicationRecord
  has_encrypted :word, encrypted_attribute: "sealed", key_table: "accounts", key_attribute: "secret_ciphertext", type: :string

  # The account's key, by the options.
  def self.asked
    keeper = create!(word: "shared", label: "l" * 60)
    account = Account.create!(name: "k")
    Account.where(id: account.id).update_all(secret_ciphertext: keeper.sealed)
    [Account.find(account.id).secret, keeper.to_json, keeper.inspect].to_s
  end
end
