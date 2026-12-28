use crate::dialect::{MethodDef, MethodReceiver};
use crate::ident::Symbol;

use super::params::ParamsSpec;

/// `ActionController::Parameters#require`: the value of `key`, or
/// `ParameterMissing` when it is absent or blank. `false` is a value.
const REQUIRE_METHOD: &str = r#"
  def require(key)
    value = self[key]
    if value != false && ActiveSupport.blank?(value)
      raise ActionController::ParameterMissing.new(key.to_s)
    end
    value
  end
"#;

/// `ActionController::Parameters#merge`: a String-keyed Hash combining
/// the permitted values with `other`, which may be a Hash or another
/// Params object.
const MERGE_METHOD: &str = r#"
  def merge(other)
    values = {}
    self.to_h.each do |key, value|
      values[key.to_s] = value
    end
    other.to_h.each do |key, value|
      values[key.to_s] = value
    end
    values
  end
"#;

/// `ActionController::Parameters#fetch`: reads `key` from permitted params,
/// falling back to a block or default argument, or raising `ParameterMissing`.
const FETCH_METHOD: &str = r#"
  def fetch(key, *args)
    values = self.to_h
    k = key.to_s
    return values[k] if values.key?(k)
    return yield(key) if block_given?
    return args[0] if args.length == 1
    raise ArgumentError, "wrong number of arguments (given #{args.length + 1}, expected 1..2)" if args.length > 1
    raise ActionController::ParameterMissing.new(k)
  end
"#;

/// [`FETCH_METHOD`] for the record form of the params class.
pub(super) fn fetch_method(spec: &ParamsSpec) -> MethodDef {
    let owner = spec.class_id.0.as_str();
    let source = format!("class {owner}{FETCH_METHOD}end\n");
    let signatures = format!("class {owner}\n  def fetch: (String | Symbol, *untyped) -> untyped\nend\n");
    let mut method = crate::runtime_src::parse_library_with_rbs(source.as_bytes(), &signatures, "<params_fetch>")
        .expect("params fetch template")
        .into_iter().flat_map(|class| class.into_methods())
        .next().expect("params fetch method");
    method.enclosing_class = Some(spec.class_id.0.clone());
    method
}

/// [`MERGE_METHOD`] for the record form of the params class.
pub(super) fn merge_method(spec: &ParamsSpec) -> MethodDef {
    let owner = spec.class_id.0.as_str();
    // Not in `to_h`, which holds Strings: what a controller's own merge wrote.
    let written: String = spec
        .fields
        .iter()
        .filter(|field| super::params::merged_only_ty(spec, field).is_some())
        .map(|field| {
            let (slot, given) = (super::params::slot_name(field), super::params::provided_field(field));
            format!("    values[{:?}] = @{} if @{}\n", field.as_str(), slot.as_str(), given.as_str())
        })
        .collect();
    let body = MERGE_METHOD.replacen("    other.to_h", &format!("{written}    other.to_h"), 1);
    let source = format!("class {owner}{body}end\n");
    let signatures = format!("class {owner}\n  def merge: (untyped) -> Hash[String, untyped]\nend\n");
    let mut method = crate::runtime_src::parse_library_with_rbs(source.as_bytes(), &signatures, "<params_merge>")
        .expect("params merge template")
        .into_iter().flat_map(|class| class.into_methods())
        .next().expect("params merge method");
    method.enclosing_class = Some(spec.class_id.0.clone());
    method
}

/// [`REQUIRE_METHOD`] for the record form of the params class, whose
/// `[]` reads the fields.
pub(super) fn require_method(spec: &ParamsSpec) -> MethodDef {
    let owner = spec.class_id.0.as_str();
    let source = format!("class {owner}{REQUIRE_METHOD}end\n");
    let signatures = format!("class {owner}\n  def require: (Symbol) -> untyped\nend\n");
    let mut method = crate::runtime_src::parse_library_with_rbs(source.as_bytes(), &signatures, "<params_require>")
        .expect("params require template")
        .into_iter().flat_map(|class| class.into_methods())
        .next().expect("params require method");
    method.enclosing_class = Some(spec.class_id.0.clone());
    method
}

pub(super) fn methods(spec: &ParamsSpec) -> Vec<MethodDef> {
    let owner = spec.class_id.0.as_str();
    let mut source = format!(r#"class {owner}
  def initialize
    @__rh_permitted_values = {{}}
  end

  attr_accessor :__rh_permitted_values

  def __rh_values
    @__rh_permitted_values || {{}}
  end

  def self.__rh_copy(values)
    instance = {owner}.new
    instance.__rh_permitted_values = values
    instance
  end

  def [](key)
    {owner}.__rh_param_value(self.__rh_values, key.to_s)
  end

  def to_h
    self.__rh_values.dup
  end

  def to_hash
    self.to_h
  end

  def slice(*keys)
    wanted = {{}}
    i = 0
    while i < keys.length
      wanted[keys[i].to_s] = true
      i = i + 1
    end
    values = {{}}
    self.__rh_values.each do |key, value|
      values[key] = value if wanted.key?(key)
    end
    {owner}.__rh_copy(values)
  end
"#);
    let mut signatures = format!(r#"class {owner}
  def initialize: () -> void
  @__rh_permitted_values: Hash[String, Roundhouse::ParamValue]
  def __rh_permitted_values: () -> Hash[String, Roundhouse::ParamValue]
  def __rh_permitted_values=: (Hash[String, Roundhouse::ParamValue]) -> Hash[String, Roundhouse::ParamValue]
  def __rh_values: () -> Hash[String, Roundhouse::ParamValue]
  def self.__rh_copy: (Hash[String, Roundhouse::ParamValue]) -> {owner}
  def []: (String | Symbol) -> Roundhouse::ParamValue
  def to_h: () -> Hash[String, Roundhouse::ParamValue]
  def to_hash: () -> Hash[String, Roundhouse::ParamValue]
  def slice: (*(String | Symbol)) -> {owner}
"#);
    for method in ["key?", "has_key?", "include?"] {
        if spec.preserve_nil_index || spec.lookup_methods.contains(&Symbol::from(method)) {
            source.push_str(&format!(r#"
  def {method}(key)
    self.__rh_values.key?(key.to_s)
  end
"#));
            signatures.push_str(&format!("  def {method}: (String | Symbol) -> bool\n"));
        }
    }
    if spec.lookup_methods.contains(&Symbol::from("[]=")) {
        source.push_str(r#"
  def []=(key, value)
    values = self.__rh_values
    values[key.to_s] = value
    self.__rh_permitted_values = values
    value
  end
"#);
        signatures.push_str("  def []=: (String | Symbol, untyped) -> untyped\n");
    }
    if spec.lookup_methods.contains(&Symbol::from("values_at")) {
        source.push_str(r#"
  def values_at(*keys)
    keys.map { |key| self[key] }
  end
"#);
        signatures.push_str("  def values_at: (*(String | Symbol)) -> Array[Roundhouse::ParamValue]\n");
    }
    if spec.preserve_nil_index {
        source.push_str(r#"
  def empty?
    self.__rh_values.empty?
  end
"#);
        signatures.push_str("  def empty?: () -> bool\n");
    }
    if spec.lookup_methods.contains(&Symbol::from("delete")) {
        source.push_str(r#"
  def delete(key)
    values = self.__rh_values
    removed = values.delete(key.to_s)
    self.__rh_permitted_values = values
    removed
  end
"#);
        signatures.push_str("  def delete: (String | Symbol) -> Roundhouse::ParamValue\n");
    }
    if spec.wants_except || spec.preserve_nil_index {
        source.push_str(&format!(r#"
  def except(*keys)
    values = self.__rh_values.dup
    i = 0
    while i < keys.length
      values.delete(keys[i].to_s)
      i = i + 1
    end
    {owner}.__rh_copy(values)
  end
"#));
        signatures.push_str(&format!("  def except: (*(String | Symbol)) -> {owner}\n"));
    }
    if spec.lookup_methods.contains(&Symbol::from("require")) {
        source.push_str(REQUIRE_METHOD);
        signatures.push_str("  def require: (Symbol) -> Roundhouse::ParamValue\n");
    }
    if spec.lookup_methods.contains(&Symbol::from("compact")) {
        source.push_str(&format!(r#"
  def compact
    values = {{}}
    self.__rh_values.each do |key, value|
      values[key] = value unless value.nil?
    end
    {owner}.__rh_copy(values)
  end
"#));
        signatures.push_str(&format!("  def compact: () -> {owner}\n"));
    }
    if spec.lookup_methods.contains(&Symbol::from("reverse_merge")) {
        let (named, keeps_named, named_ty) = if spec.names_multiparameter() {
            (", named", " && !named.include?(key)", ", Array[String]")
        } else {
            ("", "", "")
        };
        source.push_str(&format!(r#"
  def __rh_reverse_merge(defaults, forced, compact{named})
    values = defaults.dup
    self.__rh_values.each do |key, value|
      kept = !(compact && value.nil?)
      forced.each do |name|
        kept = false if (key == name || Params.multiparameter_key(key, name)){keeps_named}
      end
      values[key] = value if kept
    end
    self.__rh_permitted_values = values
    self
  end
"#));
        source.push_str(r#"
  def self.__rh_written_provided(values, key)
    values.key?(key) || Params.scalar_provided(values, key)
  end

  def self.__rh_written_value(values, key)
    cast = Params.multiparameter_cast(values, key)
    return cast if cast != ""
    values.fetch(key, nil)
  end
"#);
        signatures.push_str(&format!("  def __rh_reverse_merge: (Hash[String, Roundhouse::ParamValue], Array[String], bool{named_ty}) -> {owner}\n"));
        signatures.push_str("  def self.__rh_written_provided: (Hash[String, Roundhouse::ParamValue], String) -> bool\n");
        signatures.push_str("  def self.__rh_written_value: (Hash[String, Roundhouse::ParamValue], String) -> Roundhouse::ParamValue\n");
    }
    if spec.wants_to_attrs {
        source.push_str(r#"
  def to_attrs
    values = {}
    self.__rh_values.each do |key, value|
      values[key.to_sym] = value
    end
    values
  end
"#);
        signatures.push_str("  def to_attrs: () -> Hash[Symbol, Roundhouse::ParamValue]\n");
    }
    if spec.wants_as_json {
        source.push_str(r#"
  def as_json
    self.to_h
  end
"#);
        signatures.push_str("  def as_json: () -> Hash[String, Roundhouse::ParamValue]\n");
    }
    if spec.preserve_nil_index && !spec.fields.iter().any(|f| f.as_str() == "fetch") {
        source.push_str(FETCH_METHOD);
        signatures.push_str("  def fetch: (String | Symbol, *untyped) -> untyped\n");
    }
    if (spec.wants_merge || spec.ruby_values) && !spec.fields.iter().any(|f| f.as_str() == "merge") {
        source.push_str(MERGE_METHOD);
        signatures.push_str("  def merge: (untyped) -> Hash[String, untyped]\n");
    }
    // The receiver of a String inflection grounded on a `[]` read: the
    // String itself, or the NoMethodError the inflection raises in Rails
    // on nil (a key the request left out) or another value, named as
    // Ruby names it (the ParamValue variants; no `value.class`, which a
    // generated body cannot type).
    source.push_str(r#"
  def self.__rh_param_value(values, key)
    values.fetch(key, nil)
  end

  def self.__rh_string_receiver(value, method)
    return value if value.is_a?(String)
    receiver = "nil"
    receiver = "an instance of Integer" if value.is_a?(Integer)
    receiver = "an instance of Float" if value.is_a?(Float)
    receiver = "true" if value == true
    receiver = "false" if value == false
    receiver = "an instance of Hash" if value.is_a?(Hash)
    receiver = "an instance of Array" if value.is_a?(Array)
    raise NoMethodError, "undefined method '" + method + "' for " + receiver
  end
end
"#);
    signatures.push_str("  def self.__rh_param_value: (Hash[String, Roundhouse::ParamValue], String) -> Roundhouse::ParamValue\n");
    signatures.push_str("  def self.__rh_string_receiver: (Roundhouse::ParamValue, String) -> String\n");
    signatures.push_str("end\n");
    crate::runtime_src::parse_library_with_rbs(source.as_bytes(), &signatures, "<params_values>")
        .expect("typed permitted values template")
        .into_iter().flat_map(|class| class.into_methods())
        .map(|mut method| {
            method.enclosing_class = Some(spec.class_id.0.clone());
            if matches!(method.name.as_str(), "delete" | "[]=" | "__rh_reverse_merge") {
                method.mutates_self = true;
            }
            if method.receiver == MethodReceiver::Instance && method.name.as_str() == "initialize" {
                method.visibility = crate::dialect::MethodVisibility::Private;
            }
            method
        }).collect()
}
