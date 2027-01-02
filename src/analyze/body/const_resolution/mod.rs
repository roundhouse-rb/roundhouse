//! Ruby constant references indexed from the application's Ruby sources.
//!
//! Rubydex resolves Ruby lexical names once, then releases its graph.
//! Roundhouse retains source-position answers and keys inferred values
//! by Rubydex declaration IDs.

use crate::ingest::prism_api::PrismLocation;
mod hoist;
mod load_order;

use std::collections::hash_map::Entry;
use crate::det::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, OnceLock};

use rubydex::diagnostic::{Diagnostic as RubydexDiagnostic, Rule};
use rubydex::indexing::local_graph::LocalGraph;
use rubydex::indexing::{IndexerBackend, LanguageId, build_local_graph};
use rubydex::model::built_in::BUILT_IN_URI;
use rubydex::model::declaration::{Ancestor, Declaration};
use rubydex::model::document::Document as RubydexDocument;
use rubydex::model::definitions::{Definition, Receiver};
use rubydex::model::graph::Graph;
use rubydex::model::identity_maps::IdentityHashMap;
use rubydex::model::name::ParentScope;
use rubydex::model::ids::{DeclarationId, NameId, UriId};
use rubydex::resolution::Resolver;

use crate::ident::{ClassId, Symbol};
use crate::span::{FileId, SourceFile, Span};
use crate::ty::Ty;
use hoist::{hoisted_name, nested_namespaces_index, runtime_value_types};

// Rubydex's minimal built-ins stop at Object/Module/Class. Classes
// without value Consts live in `CORE_RBS_BASE`; value Consts are one
// table (`CORE_VALUE_CONSTS`) that builds both the RBS fields and the
// typed answer — a second copy is how the type drifts from the graph.
// A core class that neither this block nor the class registry declares
// reads as an untyped constant (`raise LocalJumpError`, `Enumerator.new`).
const CORE_RBS_BASE: &str = "\
class Numeric < Object\nend\n\
class Integer < Numeric\nend\n\
class String < Object\nend\n\
class Array < Object\nend\n\
class Hash < Object\nend\n\
class Symbol < Object\nend\n\
class Data < Object\nend\n\
class TrueClass < Object\nend\n\
class FalseClass < Object\nend\n\
class NilClass < Object\nend\n\
class Regexp < Object\nend\n\
class Exception < Object\nend\n\
class StandardError < Exception\nend\n\
class LocalJumpError < StandardError\nend\n\
class Enumerator < Object\nend\n";

/// `(owner, field, type)` — Ruby's `Owner::FIELD` value Consts.
/// `core_rbs()` emits the RBS; `core_value_type` answers the type.
const CORE_VALUE_CONSTS: &[(&str, &str, fn() -> Ty)] = &[
    ("Float", "INFINITY", || Ty::Float),
    // `2 * Math::PI * radius` (maybe's progress circle).
    ("Math", "PI", || Ty::Float),
    ("Math", "E", || Ty::Float),
    // `Date::ABBR_MONTHNAMES.compact` (maybe's budget picker): index 0 is nil, as Ruby's are.
    ("Date", "MONTHNAMES", || Ty::Array { elem: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }) }),
    ("Date", "ABBR_MONTHNAMES", || Ty::Array { elem: std::sync::Arc::new(Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }) }),
    ("Date", "DAYNAMES", || Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
    ("Date", "ABBR_DAYNAMES", || Ty::Array { elem: std::sync::Arc::new(Ty::Str) }),
    ("Float", "NAN", || Ty::Float),
    ("Float", "EPSILON", || Ty::Float),
    ("Float", "MAX", || Ty::Float),
    ("Float", "MIN", || Ty::Float),
    ("IO", "NULL", || Ty::Str),
    // `io.seek(-n, IO::SEEK_CUR)` (tzinfo's zoneinfo reader); CRuby and spinel answer the same values.
    ("IO", "SEEK_SET", || Ty::Int),
    ("IO", "SEEK_CUR", || Ty::Int),
    ("IO", "SEEK_END", || Ty::Int),
    // `DateTime.jd(jd, …, Date::ITALY)` (tzinfo's DateTimeWithOffset): the Julian day of the Gregorian reform.
    ("Date", "ITALY", || Ty::Int),
    ("Date", "ENGLAND", || Ty::Int),
    ("Date", "GREGORIAN", || Ty::Float),
    ("Date", "JULIAN", || Ty::Float),
    // `Regexp.new(selector, Regexp::IGNORECASE)` — lobsters' domain selectors.
    ("Regexp", "IGNORECASE", || Ty::Int),
    ("Regexp", "EXTENDED", || Ty::Int),
    ("Regexp", "MULTILINE", || Ty::Int),
    ("File", "NULL", || Ty::Str),
    // `File.open(path, File::RDWR | File::CREAT, 0644)` and
    // `file.flock(File::LOCK_EX | File::LOCK_NB)` — campfire's WAL
    // checkpointer. Ruby defines them on `File::Constants`, which `File`
    // includes; CRuby and spinel answer the same POSIX values.
    ("File", "RDONLY", || Ty::Int),
    ("File", "WRONLY", || Ty::Int),
    ("File", "RDWR", || Ty::Int),
    ("File", "CREAT", || Ty::Int),
    ("File", "EXCL", || Ty::Int),
    ("File", "TRUNC", || Ty::Int),
    ("File", "APPEND", || Ty::Int),
    ("File", "LOCK_SH", || Ty::Int),
    ("File", "LOCK_EX", || Ty::Int),
    ("File", "LOCK_NB", || Ty::Int),
    ("File", "LOCK_UN", || Ty::Int),
    // `path.start_with?(root + File::SEPARATOR)`, a `PATH` joined with
    // `File::PATH_SEPARATOR`, and `File.open(path, File::RDONLY |
    // File::NOFOLLOW | File::NONBLOCK)`; CRuby and spinel answer the same
    // values.
    ("File", "SEPARATOR", || Ty::Str),
    ("File", "PATH_SEPARATOR", || Ty::Str),
    ("File", "NOFOLLOW", || Ty::Int),
    ("File", "NONBLOCK", || Ty::Int),
    ("File", "NOCTTY", || Ty::Int),
    ("File", "SYNC", || Ty::Int),
    ("File", "DSYNC", || Ty::Int),
    ("File", "BINARY", || Ty::Int),
    // `Dir.glob("**/*", File::FNM_DOTMATCH)`; CRuby and spinel answer the same value.
    ("File", "FNM_DOTMATCH", || Ty::Int),
    // `Process.wait2(pid, Process::WNOHANG)`; CRuby and spinel answer the same value.
    ("Process", "WNOHANG", || Ty::Int),
    ("Encoding", "UTF_8", encoding_ty),
    ("Encoding", "BINARY", encoding_ty),
    ("Encoding", "ASCII_8BIT", encoding_ty),
    ("Encoding", "US_ASCII", encoding_ty),
    ("Encoding", "ASCII", encoding_ty),
    ("Encoding", "UTF_16BE", encoding_ty),
    ("Encoding", "UTF_16LE", encoding_ty),
    ("Encoding", "UTF_32BE", encoding_ty),
    ("Encoding", "UTF_32LE", encoding_ty),
    ("Encoding", "ISO_8859_1", encoding_ty),
    // `http.verify_mode = OpenSSL::SSL::VERIFY_PEER` — lobsters' Sponge.
    // The openssl library's on the ruby family, spinel's
    // `packages/openssl` (same values) on spinel.
    ("OpenSSL::SSL", "VERIFY_NONE", || Ty::Int),
    ("OpenSSL", "VERSION", || Ty::Str),
    ("OpenSSL", "OPENSSL_VERSION", || Ty::Str),
    ("OpenSSL", "OPENSSL_LIBRARY_VERSION", || Ty::Str),
    ("OpenSSL", "OPENSSL_VERSION_NUMBER", || Ty::Int),
    ("OpenSSL::SSL", "VERIFY_PEER", || Ty::Int),
    // ActionMailer's SMTP `openssl_verify_mode` names (runtime/ruby/action_mailer_delivery.rb).
    ("OpenSSL::SSL", "VERIFY_FAIL_IF_NO_PEER_CERT", || Ty::Int),
    ("OpenSSL::SSL", "VERIFY_CLIENT_ONCE", || Ty::Int),
    // `sock.setsockopt(Socket::IPPROTO_TCP, Socket::TCP_NODELAY, 1)` — a network client's connection options.
    // The values both CRuby and spinel answer on every platform the trees build on (not SOL_TCP or
    // TCP_KEEPIDLE, which one of them lacks on macOS).
    ("Socket", "IPPROTO_TCP", || Ty::Int),
    ("Socket", "IPPROTO_IPV6", || Ty::Int),
    ("Socket", "SOL_SOCKET", || Ty::Int),
    ("Socket", "SO_KEEPALIVE", || Ty::Int),
    ("Socket", "SO_REUSEADDR", || Ty::Int),
    ("Socket", "TCP_NODELAY", || Ty::Int),
    ("Socket", "TCP_KEEPINTVL", || Ty::Int),
    ("Socket", "TCP_KEEPCNT", || Ty::Int),
    ("Socket", "AF_INET", || Ty::Int),
    ("Socket", "AF_INET6", || Ty::Int),
    ("Socket", "AF_UNSPEC", || Ty::Int),
    ("Socket", "SOCK_STREAM", || Ty::Int),
    ("Zlib", "BEST_COMPRESSION", || Ty::Int),
    ("Zlib", "BEST_SPEED", || Ty::Int),
    ("Zlib", "NO_COMPRESSION", || Ty::Int),
    ("Zlib", "DEFAULT_COMPRESSION", || Ty::Int),
    ("Zlib", "DEFAULT_STRATEGY", || Ty::Int),
    ("Zlib", "MAX_WBITS", || Ty::Int),
    ("Zlib", "FINISH", || Ty::Int),
    ("BigDecimal", "ROUND_UP", || Ty::Int),
    ("BigDecimal", "ROUND_DOWN", || Ty::Int),
    ("BigDecimal", "ROUND_HALF_UP", || Ty::Int),
    ("BigDecimal", "ROUND_HALF_DOWN", || Ty::Int),
    ("BigDecimal", "ROUND_HALF_EVEN", || Ty::Int),
    ("BigDecimal", "ROUND_CEILING", || Ty::Int),
    ("BigDecimal", "ROUND_FLOOR", || Ty::Int),
    ("BigDecimal", "ROUND_MODE", || Ty::Int),
    ("Nokogiri", "VERSION", || Ty::Str),
    ("Loofah", "VERSION", || Ty::Str),
    ("Rails::HTML::Sanitizer", "VERSION", || Ty::Str),
    // `URI::RFC2396_PARSER.escape(url)` — lobsters' webmention job. The
    // uri library's on the ruby family, spinel's `packages/uri` on spinel;
    // DEFAULT_PARSER is RFC 3986's, as on Ruby 3.4.
    // `Math.cos(deg * Math::PI / 180)` — svg-graph's label rotation.
    ("Math", "PI", || Ty::Float),
    ("Math", "E", || Ty::Float),
    ("URI", "DEFAULT_PARSER", uri_rfc3986_parser),
    ("URI", "RFC3986_PARSER", uri_rfc3986_parser),
    ("URI", "RFC2396_PARSER", uri_rfc2396_parser),
    ("URI::MailTo", "EMAIL_REGEXP", regexp_ty),
    // `RbConfig::CONFIG["host_os"]` — a gem's platform branch. Ruby's own on the ruby family, spinel's
    // `builtins/rbconfig.rb` (the machine it compiled for, String values throughout) on spinel.
    ("RbConfig", "CONFIG", str_str_hash),
];

fn str_str_hash() -> Ty {
    Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Str) }
}

fn uri_rfc2396_parser() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("URI::RFC2396_Parser")), args: vec![].into() }
}

fn uri_rfc3986_parser() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("URI::RFC3986_Parser")), args: vec![].into() }
}

/// Owners of value Consts that Ruby defines as modules, not classes.
const CORE_VALUE_MODULES: &[&str] = &["URI", "Math", "Zlib", "RbConfig", "Nokogiri", "Loofah", "Process", "OpenSSL"];

/// Ruby's top-level value Consts: `STDERR.puts "…"` (discourse's
/// warnings) reads the process's own stream, which `$stderr` is only
/// until something reassigns it.
const CORE_TOP_CONSTS: &[&str] = &["STDIN", "STDOUT", "STDERR"];

/// `if RUBY_VERSION >= "2.7.1"` (aasm, hashie): the running Ruby's own
/// version, which a compile-time answer would freeze to the wrong one.
const CORE_TOP_STR_CONSTS: &[&str] = &["RUBY_VERSION", "RUBY_PLATFORM", "RUBY_ENGINE", "RUBY_DESCRIPTION"];

fn io_ty() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("IO")), args: vec![].into() }
}

/// Classes that own rows in `CORE_VALUE_CONSTS`, with their RBS parents.
const CORE_VALUE_CLASSES: &[(&str, &str)] = &[
    ("Float", "Numeric"),
    ("IO", "Object"),
    ("File", "IO"),
    ("Encoding", "Object"),
    ("OpenSSL::SSL", "Object"),
    ("Socket", "IO"),
    ("Regexp", "Object"),
    ("Date", "Object"),
    ("BigDecimal", "Numeric"),
    ("URI::MailTo", "Object"),
    ("Rails::HTML::Sanitizer", "Object"),
];

fn encoding_ty() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("Encoding")), args: vec![].into() }
}

fn regexp_ty() -> Ty {
    Ty::Class { id: ClassId(Symbol::from("Regexp")), args: vec![].into() }
}

fn rbs_type_name(ty: &Ty) -> &'static str {
    match ty {
        Ty::Float => "Float",
        Ty::Int => "Integer",
        Ty::Str => "String",
        Ty::Class { id, .. } if id.0.as_str() == "Regexp" => "Regexp",
        Ty::Class { id, .. } if id.0.as_str() == "Encoding" => "Encoding",
        Ty::Hash { key, value } if matches!((&**key, &**value), (Ty::Str, Ty::Str)) => "Hash[String, String]",
        Ty::Array { elem } if matches!(&**elem, Ty::Str) => "Array[String]",
        Ty::Array { elem } if matches!(&**elem, Ty::Union { variants } if variants.len() == 2 && variants.contains(&Ty::Str) && variants.contains(&Ty::Nil)) => "Array[String?]",
        _ => "untyped",
    }
}

fn core_rbs() -> &'static str {
    static RBS: OnceLock<String> = OnceLock::new();
    RBS.get_or_init(|| {
        let mut out = String::from(CORE_RBS_BASE);
        // (the namespace too: a `class OpenSSL::SSL` alone leaves `OpenSSL` undeclared, and a read of
        // `OpenSSL::SSL::VERIFY_NONE` from inside a nested module found no `OpenSSL` to start the path from)
        let mut declared: Vec<&str> = Vec::new();
        for class in CORE_VALUE_CLASSES.iter().map(|(c, _)| *c).chain(CORE_VALUE_MODULES.iter().copied()) {
            let mut at = 0;
            while let Some(i) = class[at..].find("::") {
                let outer = &class[..at + i];
                if !declared.contains(&outer)
                    && !CORE_VALUE_CLASSES.iter().any(|(c, _)| *c == outer)
                    && !CORE_VALUE_MODULES.iter().any(|m| *m == outer)
                {
                    declared.push(outer);
                    out.push_str("module ");
                    out.push_str(outer);
                    out.push_str("\nend\n");
                }
                at += i + 2;
            }
        }
        for (class, parent) in CORE_VALUE_CLASSES {
            out.push_str("class ");
            out.push_str(class);
            out.push_str(" < ");
            out.push_str(parent);
            out.push('\n');
            for (owner, field, ty) in CORE_VALUE_CONSTS {
                if owner == class {
                    out.push_str("  ");
                    out.push_str(field);
                    out.push_str(": ");
                    out.push_str(rbs_type_name(&ty()));
                    out.push('\n');
                }
            }
            out.push_str("end\n");
        }
        for module in CORE_VALUE_MODULES {
            out.push_str("module ");
            out.push_str(module);
            out.push('\n');
            for (owner, field, ty) in CORE_VALUE_CONSTS {
                if owner == module {
                    out.push_str("  ");
                    out.push_str(field);
                    out.push_str(": ");
                    out.push_str(rbs_type_name(&ty()));
                    out.push('\n');
                }
            }
            out.push_str("end\n");
        }
        for name in CORE_TOP_CONSTS {
            out.push_str(name);
            out.push_str(": IO\n");
        }
        for name in CORE_TOP_STR_CONSTS {
            out.push_str(name);
            out.push_str(": String\n");
        }
        out.push_str("interface _RoundhouseEnvironment\nend\nENV: _RoundhouseEnvironment\n");
        out.push_str(STDLIB_NAMESPACES_RBS);
        out
    })
    .as_str()
}

/// Default-gem namespaces, and library namespaces an app `include`s to name their classes bare
/// (svg-graph's `include REXML`, then `Document.new`, `Comment.new`): Ruby
/// looks the name up in the included module before `Object`, so the app's
/// own top-level `Comment` model is not the one meant. Only the classes
/// spinel's package defines too (`packages/rexml`).
const STDLIB_NAMESPACES_RBS: &str = "\
module DidYouMean\n\
  class SpellChecker\n  end\n\
end\n\
module REXML\n\
  class Child\n  end\n\
  class Parent < Child\n  end\n\
  class Element < Parent\n  end\n\
  class Document < Element\n  end\n\
  class Text < Child\n  end\n\
  class CData < Text\n  end\n\
  class Comment < Child\n  end\n\
  class Instruction < Child\n  end\n\
  class XMLDecl < Child\n  end\n\
  class DocType < Parent\n  end\n\
  module Formatters\n\
    class Default\n    end\n\
    class Pretty < Default\n    end\n\
  end\n\
  class Attribute\n  end\n\
  class Attributes\n  end\n\
  class Elements\n  end\n\
  class ParseException < StandardError\n  end\n\
end\n";

/// Whether `core_rbs()` declares `name` as a value constant (`Float::INFINITY`).
pub(crate) fn is_core_value_constant(name: &str) -> bool {
    core_value_type(name).is_some()
}

/// Whether `name` is a built-in Ruby core class or module declared in `core_rbs()`.
pub(crate) fn is_core_runtime_namespace(name: &str) -> bool {
    matches!(
        name,
        "BasicObject"
            | "Object"
            | "Module"
            | "Class"
            | "Kernel"
            | "Numeric"
            | "Integer"
            | "String"
            | "Array"
            | "Hash"
            | "Symbol"
            | "Data"
            | "TrueClass"
            | "FalseClass"
            | "NilClass"
            | "Regexp"
            | "Exception"
            | "StandardError"
            | "LocalJumpError"
            | "Enumerator"
    ) || CORE_VALUE_CLASSES.iter().any(|(c, _)| *c == name)
        || CORE_VALUE_MODULES.iter().any(|m| *m == name)
}

/// The type of a value constant `core_rbs()` declares (`Math::PI`), for a reference no source document answers.
pub(crate) fn core_value_constant_type(name: &str) -> Option<Ty> {
    core_value_type(name)
}

/// The type of a value constant an embedded runtime file declares (`Mime::ALL`),
/// for a reference no indexed Ruby document answers (such as an `.erb` view).
pub(crate) fn runtime_value_constant_type(name: &str) -> Option<Ty> {
    runtime_value_types()
        .get(name.trim_start_matches("::"))
        .map(|ty| (**ty).clone())
}

/// The constants a platform may lack, read where a load-time branch has tested for them
/// (`ingest::platform_guards`); not core values, since a read anywhere else may raise NameError.
const PLATFORM_CONSTANTS: &[&str] = &["Socket::SOL_TCP", "Socket::TCP_KEEPIDLE", "Socket::TCP_KEEPALIVE"];

pub(crate) fn platform_constant_type(name: &str) -> Option<Ty> {
    PLATFORM_CONSTANTS.contains(&name.trim_start_matches("::")).then_some(Ty::Int)
}

/// The value contract contributed by a constant declared in `core_rbs()`.
fn core_value_type(name: &str) -> Option<Ty> {
    if name.trim_start_matches("Object::") == "ENV" {
        return Some(Ty::Class { id: ClassId(Symbol::from("_RoundhouseEnvironment")), args: vec![].into() });
    }
    if CORE_TOP_CONSTS.contains(&name.trim_start_matches("Object::")) {
        return Some(io_ty());
    }
    if CORE_TOP_STR_CONSTS.contains(&name.trim_start_matches("Object::")) {
        return Some(Ty::Str);
    }
    let name = name.trim_start_matches("Object::");
    CORE_VALUE_CONSTS.iter().find_map(|(owner, field, ty)| {
        let need = owner.len() + 2 + field.len();
        (name.len() == need
            && name.as_bytes().get(..owner.len()) == Some(owner.as_bytes())
            && name.as_bytes().get(owner.len()..owner.len() + 2) == Some(b"::".as_slice())
            && name.as_bytes().get(owner.len() + 2..) == Some(field.as_bytes()))
        .then(|| ty())
    })
}

const CORE_URI: &str = "roundhouse-core:rbs";
const IMPLICIT_URI: &str = "roundhouse-implicit:namespaces";
const RUNTIME_URI_PREFIX: &str = "roundhouse-runtime:";

#[cfg_attr(feature = "memory-census", derive(Clone))]
pub(super) enum ResolvedConstant {
    Namespace { class: Arc<ClassId>, runtime: bool },
    /// `runtime_decl`: declared only by the runtime's sources, so a
    /// registry class of the same exact name describes this constant.
    /// `singleton`: declared in a `class << self` (`X::<X>::NAME`), whose
    /// segment `name` leaves out.
    Value { declaration: DeclarationId, name: Arc<ClassId>, runtime: Option<Arc<Ty>>, runtime_decl: bool, singleton: bool },
}

/// Rubydex answers for one source file.
#[derive(Default)]
struct FileAnswers {
    /// Keyed by the byte offset where each written constant name starts.
    references: HashMap<u32, Option<ResolvedConstant>>,
    class_references: HashSet<u32>,
    /// Canonical class/module body owners, keyed by the end of their header name.
    namespace_bodies: HashMap<u32, ClassId>,
    /// Each constant definition as (offset where its name ends, name,
    /// declaration), sorted by offset.
    constants: Vec<(u32, Box<str>, DeclarationId)>,
    /// A multiple assignment's values (`A, B = 1, 2`), each keyed by
    /// where it starts, to the end of its own target's name.
    multi_values: HashMap<u32, u32>,
    /// Exact source declaration names, including their lexical owners.
    constant_classes: IdentityHashMap<DeclarationId, ClassId>,
    namespace_definitions: HashSet<Box<str>>,
    class_definitions: HashSet<Box<str>>,
    /// Each `class`/`module` definition as (full name, start, end): the
    /// byte range of the whole definition, keyword through `end`.
    class_bodies: Vec<(Box<str>, u32, u32)>,
    alias_definitions: HashSet<Box<str>>,
    runtime_namespace_aliases: HashMap<Box<str>, Box<str>>,
    /// Source-only factory admission facts; they do not alter name resolution.
    sole_namespaces: HashSet<Box<str>>,
    singleton_methods: HashMap<Box<str>, HashSet<Box<str>>>,
    singleton_owners: HashSet<Box<str>>,
    /// References read while the file loads that an enclosing namespace's constant, defined only later, does not
    /// shadow yet: the typer writes them from the top level, as the emitted tree may define that namespace first.
    rooted: HashSet<u32>,
}

/// The identity map's hasher is not `Clone`, so its entries are copied.
#[cfg(feature = "memory-census")]
impl Clone for FileAnswers {
    fn clone(&self) -> Self {
        FileAnswers {
            references: self.references.clone(),
            class_references: self.class_references.clone(),
            namespace_bodies: self.namespace_bodies.clone(),
            constants: self.constants.clone(),
            multi_values: self.multi_values.clone(),
            constant_classes: self.constant_classes.iter().map(|(k, v)| (*k, v.clone())).collect(),
            namespace_definitions: self.namespace_definitions.clone(),
            class_definitions: self.class_definitions.clone(),
            class_bodies: self.class_bodies.clone(),
            alias_definitions: self.alias_definitions.clone(),
            runtime_namespace_aliases: self.runtime_namespace_aliases.clone(),
            sole_namespaces: self.sole_namespaces.clone(),
            singleton_methods: self.singleton_methods.clone(),
            singleton_owners: self.singleton_owners.clone(),
            rooted: self.rooted.clone(),
        }
    }
}

#[cfg_attr(feature = "memory-census", derive(Clone))]
pub(crate) struct ConstResolver {
    /// Indexed by `FileId - 1`. `None` marks a source that Rubydex did
    /// not index, such as an ERB template.
    files: Vec<Option<FileAnswers>>,
    /// Each source class or module that others are nested in by name,
    /// with those nested ones (`A` to `A::B` and `A::B::C`).
    nested_namespaces: HashMap<Box<str>, Vec<Box<str>>>,
    /// The names `has_source_namespace` answers yes for, gathered once.
    source_namespaces: HashSet<Box<str>>,
    /// Includes paths, full text and order because answers use file IDs
    /// and byte offsets. Retain no second copy of the source snapshot.
    source_fingerprint: u64,
    /// Complete, canonical ancestry from the same graph, for source admission.
    class_ancestry: HashMap<ClassId, Vec<ClassId>>,
}

fn is_indexed(source: &SourceFile) -> bool {
    source.path.ends_with(".rb")
}

fn source_fingerprint(sources: &[SourceFile]) -> u64 {
    let mut hash = DefaultHasher::new();
    sources.len().hash(&mut hash);
    for source in sources {
        source.path.hash(&mut hash);
        source.text.hash(&mut hash);
    }
    hash.finish()
}

/// One Rubydex input document. The indexing thread builds its URI.
struct Document<'a> {
    uri_prefix: &'static str,
    path: &'a str,
    text: &'a str,
    language: LanguageId,
}

impl Document<'_> {
    fn index(&self) -> LocalGraph {
        let uri: Box<str> = [self.uri_prefix, self.path].concat().into();
        let flat = match self.language {
            LanguageId::Ruby => crate::ingest::multi_constants::flat_targets(self.text),
            _ => None,
        };
        let text = flat.as_deref().unwrap_or(self.text);
        constant_graph(build_local_graph(uri, text, &self.language, IndexerBackend::RubyIndexer), text)
    }
}

/// Roundhouse asks Rubydex only about constants written in the source.
/// Instance methods, variables, attributes, visibility calls, and method
/// aliases do not change how a constant resolves, so they leave the graph
/// before the merge. Methods with a receiver stay, because `def self.x`
/// and `def X.y` create singleton classes. The indexer also records a
/// `<X>` reference to the singleton class of each method call receiver.
/// No written name resolves through those references, and in a large
/// app they are 38% of all references, so they leave too. The rebuilt
/// document lists only the kept entries.
fn constant_graph(local: LocalGraph, text: &str) -> LocalGraph {
    let (uri_id, document, definitions, strings, names, constant_references, _, _) =
        local.into_parts();
    let mut constant_document = RubydexDocument::new(document.uri().into(), text);
    for diagnostic in document.diagnostics().iter()
        .filter(|diagnostic| *diagnostic.rule() == Rule::DynamicSingletonDefinition)
    {
        constant_document.add_diagnostic(RubydexDiagnostic::new(
            *diagnostic.rule(), *diagnostic.uri_id(), diagnostic.offset().clone(), diagnostic.message().into(),
        ));
    }
    let mut graph = LocalGraph::from_parts(uri_id, constant_document, strings, names);
    for definition in definitions.into_values() {
        let keep = match &definition {
            Definition::Class(_)
            | Definition::SingletonClass(_)
            | Definition::Module(_)
            | Definition::Constant(_)
            | Definition::ConstantAlias(_)
            | Definition::ConstantVisibility(_) => true,
            Definition::Method(method) => method.receiver().is_some(),
            _ => false,
        };
        if keep {
            graph.add_definition(definition);
        }
    }
    for reference in constant_references.into_values() {
        let singleton_receiver = matches!(
            graph
                .names()
                .get(reference.name_id())
                .map(|name| name.parent_scope()),
            Some(ParentScope::Attached(_))
        );
        if !singleton_receiver {
            graph.add_constant_reference(reference);
        }
    }
    graph
}

/// Rubydex work runs on at most this many threads. The caller thread
/// merges local graphs one at a time. On an app with 60 MB of Ruby, more
/// than 8 parsers made the merge no faster and held more parse memory.
#[cfg(not(target_arch = "wasm32"))]
const MAX_WORKERS: usize = 8;

/// Rubydex parses each document independently, so workers build the
/// local graphs in parallel. This thread merges them in input order, so
/// the graph does not depend on thread timing. Every URI is new in this
/// analysis: a bulk merge skips incremental invalidation.
#[cfg(not(target_arch = "wasm32"))]
fn index_documents(documents: &[Document<'_>]) -> Graph {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(MAX_WORKERS)
        .min(documents.len());
    let next = AtomicUsize::new(0);
    let mut graph = Graph::new();
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel();
        for _ in 0..workers {
            let sender = sender.clone();
            let next = &next;
            std::thread::Builder::new()
                .name("rubydex-index".into())
                // The indexer recurses through each expression, like the
                // compiler walkers, so it gets the same stack budget.
                .stack_size(crate::stack::COMPILER_STACK_BYTES)
                .spawn_scoped(scope, move || {
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(document) = documents.get(index) else {
                            break;
                        };
                        if sender.send((index, document.index())).is_err() {
                            break;
                        }
                    }
                })
                .expect("spawn a Rubydex indexing thread");
        }
        drop(sender);
        let mut pending = BTreeMap::new();
        let mut merged = 0;
        for (index, local) in receiver {
            pending.insert(index, local);
            while let Some(local) = pending.remove(&merged) {
                graph.extend(local);
                merged += 1;
            }
        }
    });
    graph
}

/// The browser build has no threads.
#[cfg(target_arch = "wasm32")]
fn index_documents(documents: &[Document<'_>]) -> Graph {
    let mut graph = Graph::new();
    for document in documents {
        graph.extend(document.index());
    }
    graph
}

/// Roundhouse models the Ruby core: the RBS block above, the Ruby
/// runtime, and the classes that Rubydex itself installs (`BasicObject`,
/// `Kernel`, `Object`, `Module`, `Class`).
fn is_runtime_declaration(graph: &Graph, declaration: &Declaration) -> bool {
    declaration.definitions().iter().any(|id| {
        graph
            .definitions()
            .get(id)
            .and_then(|definition| graph.documents().get(definition.uri_id()))
            .is_some_and(|document| {
                let uri = document.uri();
                uri == CORE_URI || uri == BUILT_IN_URI || uri.starts_with(RUNTIME_URI_PREFIX)
            })
    })
}

fn resolved_namespace(graph: &Graph, name: NameId) -> Option<&Declaration> {
    let id = graph.name_id_to_declaration_id(name)?;
    let id = graph.resolve_alias(id).unwrap_or(*id);
    graph.declarations().get(&id).filter(|declaration| declaration.as_namespace().is_some())
}

/// Rubydex promotes `X = <method call>` to a module when code calls a
/// method on `X`, because the call could build a class (`Struct.new`).
/// Roundhouse types the assigned value instead. A `class` or `module`
/// definition, including `Class.new` and `Module.new`, keeps the namespace.
fn is_assigned_value(graph: &Graph, declaration: &Declaration) -> bool {
    let mut assigned = false;
    for id in declaration.definitions() {
        match graph.definitions().get(id) {
            Some(Definition::Constant(_)) => assigned = true,
            Some(Definition::Class(_) | Definition::Module(_) | Definition::SingletonClass(_)) => {
                return false;
            }
            _ => {}
        }
    }
    assigned
}

/// Where each class and module is defined, and what its ancestors are,
/// read from Rubydex alone. A scoped fractal build asks this before it
/// ingests anything, to decide which files to ingest.
#[derive(Debug, Default)]
pub struct DefinitionIndex {
    /// Fully qualified name -> the source paths that define it
    /// (`class`/`module` bodies, reopenings included), sorted.
    pub files: HashMap<Box<str>, Vec<String>>,
    /// Fully qualified name -> its resolved ancestors, nearest first,
    /// itself excluded. A gem's ancestor that left the chain incomplete
    /// ends it.
    pub ancestors: HashMap<Box<str>, Vec<Box<str>>>,
}

/// Index `sources` with Rubydex and keep only [`DefinitionIndex`]'s
/// answers. Cheaper than ingest: it parses each file once for constants
/// and resolves names, and keeps nothing else.
pub(crate) fn definition_index(sources: &[SourceFile]) -> DefinitionIndex {
    let mut graph = crate::timings::phase("rubydex: index", || index_sources(sources));
    crate::timings::phase("rubydex: resolve", || Resolver::new(&mut graph).resolve());
    let app_paths: HashSet<&str> = sources.iter().map(|source| source.path.as_str()).collect();
    let mut index = DefinitionIndex::default();
    for declaration in graph.declarations().values() {
        let Some(namespace) = declaration.as_namespace() else { continue };
        let name: Box<str> = hoisted_name(declaration.name()).as_ref().into();
        let mut paths: Vec<String> = declaration
            .definitions()
            .iter()
            .filter_map(|id| graph.definitions().get(id))
            .filter(|definition| matches!(definition, Definition::Class(_) | Definition::Module(_)))
            .filter_map(|definition| graph.documents().get(definition.uri_id()))
            .map(|document| document.uri())
            .filter(|uri| app_paths.contains(uri))
            .map(str::to_string)
            .collect();
        paths.sort();
        paths.dedup();
        let mut ancestors = Vec::new();
        for ancestor in namespace.ancestors() {
            let Ancestor::Complete(id) = ancestor else { break };
            let Some(ancestor) = graph.declarations().get(id) else { continue };
            let ancestor: Box<str> = hoisted_name(ancestor.name()).as_ref().into();
            if ancestor != name && !ancestors.contains(&ancestor) {
                ancestors.push(ancestor);
            }
        }
        if !paths.is_empty() {
            index.files.entry(name.clone()).or_default().extend(paths);
        }
        index.ancestors.entry(name).or_default().extend(ancestors);
    }
    for paths in index.files.values_mut() {
        paths.sort();
        paths.dedup();
    }
    index
}

/// Does any `class`/`module` definition in `sources` name its namespace
/// with a relative constant path (`class B::C` written inside `module A`)
/// whose namespace the indexed sources do not define? Ruby looks that
/// namespace up lexically first (`A::B`), so the fully qualified name
/// depends on files the graph has not seen. A scoped fractal build asks
/// this of the files it compiles, to know when naming their bodies needs
/// the rest of the app.
pub(crate) fn has_ambiguous_namespace(sources: &[SourceFile]) -> bool {
    if sources.is_empty() {
        return false;
    }
    let mut graph = index_sources(sources);
    Resolver::new(&mut graph).resolve();
    sources.iter().filter(|source| is_indexed(source)).any(|source| {
        let Some(document) = graph.documents().get(&UriId::from(source.path.as_str())) else { return false };
        document.definitions().iter().any(|definition_id| {
            let Some(definition @ (Definition::Class(_) | Definition::Module(_))) = graph.definitions().get(definition_id) else {
                return false;
            };
            definition.name_id().is_some_and(|name_id| namespace_is_ambiguous(&graph, *name_id))
        })
    })
}

/// Is `name_id` a relative path (`B::C`) written inside a body, whose
/// namespace (`B`) no indexed `class`, `module` or constant defines?
/// Rubydex still creates a declaration for such a namespace; it just has
/// no definitions.
fn namespace_is_ambiguous(graph: &Graph, name_id: NameId) -> bool {
    let Some(name) = graph.names().get(&name_id) else { return false };
    let ParentScope::Some(namespace_id) = name.parent_scope() else { return false };
    let mut leftmost_id = *namespace_id;
    loop {
        let Some(segment) = graph.names().get(&leftmost_id) else { return false };
        match segment.parent_scope() {
            ParentScope::Some(next_id) => leftmost_id = *next_id,
            // `::B::C`, or a path on a singleton, resolves without lexical scope.
            ParentScope::TopLevel | ParentScope::Attached(_) => return false,
            ParentScope::None => {
                if segment.nesting().is_none() {
                    // Written at the top level: `B` can only be `::B`.
                    return false;
                }
                break;
            }
        }
    }
    graph
        .name_id_to_declaration_id(*namespace_id)
        .and_then(|declaration_id| graph.declarations().get(declaration_id))
        .is_none_or(|namespace| namespace.definitions().is_empty())
}

impl ConstResolver {
    /// Index real Ruby app sources with their original 1-based file IDs.
    pub(crate) fn from_app_sources(sources: &[SourceFile]) -> Self {
        let mut graph = crate::timings::phase("rubydex: index", || index_sources(sources));
        // Rubydex resolves all source references after every file enters
        // its graph, including declarations in later files.
        crate::timings::phase("rubydex: resolve", || Resolver::new(&mut graph).resolve());
        // Match ingest and reference answers even for singleton-class nesting.
        let class_ancestry = graph.declarations().values().filter_map(|declaration| {
            let namespace = declaration.as_namespace()?;
            if namespace.kind() != "Class" { return None; }
            let own = ClassId(Symbol::from(hoisted_name(declaration.name()).as_ref()));
            // Rubydex lists the class itself after its prepended modules, as
            // Ruby's `ancestors` does; keep that position rather than forcing
            // the class first.
            let mut ancestors = Vec::new();
            for ancestor in namespace.ancestors() {
                // Mutation reachability needs the known edges even when a
                // gem superclass leaves the rest of the ancestry incomplete.
                let Ancestor::Complete(id) = ancestor else { continue };
                let Some(ancestor) = graph.declarations().get(id) else { continue };
                if matches!(ancestor.kind(), "Class" | "Module") {
                    let id = ClassId(Symbol::from(hoisted_name(ancestor.name()).as_ref()));
                    if !ancestors.contains(&id) { ancestors.push(id); }
                }
            }
            if !ancestors.contains(&own) { ancestors.insert(0, own.clone()); }
            Some((own, ancestors))
        }).collect();
        let order = load_order::LoadOrder::of(sources);
        let files = crate::timings::phase("rubydex: answers", || collect_answers(&graph, sources, &order));
        drop(graph);
        let mut declared: Vec<&str> = files.iter().flatten().flat_map(|file| file.class_definitions.iter().map(|name| name.as_ref())).collect();
        declared.sort_unstable();
        declared.dedup();
        let nested_namespaces = nested_namespaces_index(&declared);
        let class_definitions: HashSet<&str> = declared.into_iter().collect();
        let mut source_namespaces: HashSet<Box<str>> = files.iter().flatten()
            .flat_map(|file| file.namespace_definitions.iter().cloned()).collect();
        for (alias, target) in files.iter().flatten().flat_map(|file| file.runtime_namespace_aliases.iter()) {
            if class_definitions.contains(alias.as_ref()) {
                source_namespaces.insert(target.clone());
            }
        }
        Self { files, nested_namespaces, source_namespaces, source_fingerprint: source_fingerprint(sources), class_ancestry }
    }

    fn file(&self, file: FileId) -> Option<&FileAnswers> {
        let index = file.0.checked_sub(1)?;
        self.files.get(index as usize)?.as_ref()
    }

    /// Every `class`/`module` definition in the app, as (fully qualified
    /// name, span of the whole definition), reopenings included, in file
    /// order. A definition's span contains the definitions nested in it.
    pub(crate) fn class_bodies(&self) -> Vec<(Box<str>, Span)> {
        let mut out = Vec::new();
        for (index, file) in self.files.iter().enumerate() {
            let Some(file) = file else { continue };
            for (name, start, end) in &file.class_bodies {
                out.push((name.clone(), Span { file: FileId(index as u32 + 1), start: *start, end: *end }));
            }
        }
        out.sort_by_key(|(_, span)| (span.file.0, span.start));
        out
    }

    /// Every constant (fully qualified) `file` declares: its classes and
    /// modules, and its assigned constants and aliases.
    pub(crate) fn namespaces_declared_in(&self, file: FileId) -> impl Iterator<Item = &str> {
        self.file(file).into_iter().flat_map(|file| file.namespace_definitions.iter().map(|name| name.as_ref()))
    }

    /// `namespaces_declared_in` less the aliases: `Alias = Bar` names
    /// `Bar`'s class, not one `file` makes.
    pub(crate) fn receivers_declared_in(&self, file: FileId) -> impl Iterator<Item = &str> {
        self.file(file).into_iter().flat_map(|file| {
            file.namespace_definitions
                .iter()
                .filter(|name| !file.alias_definitions.contains(*name))
                .map(|name| name.as_ref())
        })
    }

    pub(super) fn has_source_file(&self, file: FileId) -> bool {
        self.file(file).is_some()
    }

    pub(super) fn has_registered_source(&self, file: FileId) -> bool {
        file.0
            .checked_sub(1)
            .is_some_and(|index| (index as usize) < self.files.len())
    }

    /// IR spans cover the entire `A::B::C` path. Rubydex records the
    /// final name at the span end minus the name's byte length. The typer
    /// can qualify a relative path, but the final name stays the same.
    pub(super) fn reference(
        &self,
        span: Span,
        path: &[Symbol],
    ) -> Option<Option<&ResolvedConstant>> {
        let length = u32::try_from(path.last()?.as_str().len()).ok()?;
        let start = span.end.checked_sub(length)?;
        self.file(span.file)?
            .references
            .get(&start)
            .map(Option::as_ref)
    }

    /// App and runtime sources define this reference; RBI declarations do
    /// not enter this graph and cannot establish source ownership.
    /// [`FileAnswers::rooted`].
    pub(crate) fn rooted(&self, span: Span, path: &[Symbol]) -> bool {
        let Some(length) = path.last().and_then(|last| u32::try_from(last.as_str().len()).ok()) else { return false };
        span.end.checked_sub(length).is_some_and(|start| self.file(span.file).is_some_and(|file| file.rooted.contains(&start)))
    }

    pub(crate) fn has_definition(&self, span: Span, path: &[Symbol]) -> bool {
        self.reference(span, path).is_some_and(|resolved| resolved.is_some())
    }

    /// Exact resolved source names for declaration edges without expression
    /// spans. The borrowed identifiers remain owned by this snapshot.
    pub(crate) fn defined_names(&self) -> HashSet<&str> {
        self.files.iter().flatten().flat_map(|file| file.references.values()).filter_map(|resolved| {
            match resolved.as_ref()? {
                ResolvedConstant::Namespace { class, .. } => Some(class.0.as_str()),
                ResolvedConstant::Value { name, .. } => Some(name.0.as_str()),
            }
        }).collect()
    }

    /// Exact source-resolved namespace, also used by ingest admission gates
    /// that must distinguish lexical namesakes from the activated concern.
    pub(crate) fn namespace(&self, span: Span, path: &[Symbol]) -> Option<&ClassId> {
        match self.reference(span, path)?? {
            ResolvedConstant::Namespace { class, .. } => Some(class),
            ResolvedConstant::Value { .. } => None,
        }
    }

    /// The fully qualified name a reference resolves to, a namespace's or
    /// a value's; None when Rubydex found no source declaration for it.
    pub(crate) fn resolved_name(&self, span: Span, path: &[Symbol]) -> Option<&str> {
        match self.reference(span, path)?? {
            ResolvedConstant::Namespace { class, .. } => Some(class.0.as_str()),
            ResolvedConstant::Value { name, .. } => Some(name.0.as_str()),
        }
    }

    /// A declaration header is not a constant reference. Its body still runs
    /// on the resolved namespace, including qualified reopenings and aliases.
    pub(crate) fn namespace_body(&self, span: Span) -> Option<&ClassId> {
        self.file(span.file)?.namespace_bodies.get(&span.end)
    }

    /// The fully qualified declaration a reference resolves to, whether a
    /// namespace or a value.
    pub(crate) fn declaration_name(&self, span: Span, path: &[Symbol]) -> Option<&str> {
        match self.reference(span, path)?? {
            ResolvedConstant::Namespace { class, .. } => Some(class.0.as_str()),
            ResolvedConstant::Value { declaration, .. } => self
                .files
                .iter()
                .flatten()
                .find_map(|file| file.constant_classes.get(declaration))
                .map(|name| name.0.as_str()),
        }
    }

    /// The declaration that a constant assignment defines. The IR keeps
    /// the assigned value, and Ruby writes the name just before it, so
    /// the definition is the last one in the file whose name ends at or
    /// before the value. Ingest can give the value another IR owner (a
    /// file-level constant goes to the first class of its file), but
    /// the source position does not change.
    pub(crate) fn constant_declaration(&self, value: Span, name: &str) -> Option<DeclarationId> {
        if value.is_synthetic() {
            return None;
        }
        let constants = &self.file(value.file)?.constants;
        let index = constants
            .partition_point(|(end, ..)| *end <= value.start)
            .checked_sub(1)?;
        let (_, defined, id) = &constants[index];
        if defined.as_ref() == name {
            return Some(*id);
        }
        // `A, B = 1, 2`: every target precedes every value, so the value
        // `1` follows `B`; the parsed assignment pairs it with `A`.
        let target = *self.file(value.file)?.multi_values.get(&value.start)?;
        let at = constants.partition_point(|(end, ..)| *end < target);
        constants[at..]
            .iter()
            .take_while(|(end, ..)| *end == target)
            .find(|(_, defined, _)| defined.as_ref() == name)
            .map(|(_, _, id)| *id)
    }

    pub(crate) fn constant_class(&self, value: Span, name: &str) -> Option<ClassId> {
        let declaration = self.constant_declaration(value, name)?;
        self.file(value.file)?.constant_classes.get(&declaration).cloned()
    }

    /// The source classes and modules declared inside the source class
    /// or module `name` (`A::B` and `A::B::C` for `A`).
    pub(crate) fn nested_source_namespaces(&self, name: &str) -> &[Box<str>] {
        self.nested_namespaces.get(name).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn has_source_namespace(&self, name: &str) -> bool {
        self.source_namespaces.contains(name)
    }

    pub(crate) fn has_source_constant(&self, name: &str) -> bool {
        self.files
            .iter()
            .flatten()
            .any(|file| file.constant_classes.values().any(|class| class.0.as_str() == name))
    }

    pub(crate) fn is_runtime_class(&self, span: Span, path: &[Symbol], name: &str) -> bool {
        matches!(self.reference(span, path),
            Some(Some(ResolvedConstant::Namespace { class, runtime: true }))
                if class.0.as_str() == name)
    }

    pub(in crate::analyze) fn sole_namespace(&self, file: FileId, name: &str) -> bool {
        self.file(file).is_some_and(|file| file.sole_namespaces.contains(name))
    }

    pub(in crate::analyze) fn is_class_namespace(&self, span: Span, path: &[Symbol]) -> bool {
        path.last().and_then(|name| span.end.checked_sub(name.as_str().len() as u32))
            .is_some_and(|start| self.file(span.file).is_some_and(|file| file.class_references.contains(&start)))
    }

    pub(in crate::analyze) fn has_source_singleton_body(&self, owner: &str) -> bool {
        self.files.iter().flatten().any(|file| {
            file.singleton_owners.contains(owner) || file.singleton_methods.contains_key(owner)
        })
    }

    pub(in crate::analyze) fn source_singleton_method(&self, owner: &str, method: &str) -> bool {
        self.files.iter().flatten().any(|file| {
            file.singleton_methods.get(owner).is_some_and(|methods| methods.contains(method))
        })
    }

    pub(in crate::analyze) fn class_ancestry(&self, name: &ClassId) -> Option<&[ClassId]> {
        self.class_ancestry.get(name).map(Vec::as_slice)
    }
}

/// Rubydex answers that ingest resolved for `App::sources`. They derive
/// from the sources, so `App` does not serialize or compare them.
#[derive(Clone, Default)]
pub struct PreparedConstResolver(Option<Arc<ConstResolver>>);

impl PreparedConstResolver {
    /// The bytes the prepared answers hold. The handle is an `Arc`, so
    /// cloning it measures nothing; this copies the answers themselves.
    #[cfg(feature = "memory-census")]
    pub(crate) fn census_bytes(&self) -> i64 {
        crate::memory_census::live_delta(|| self.0.as_deref().cloned())
    }

    /// The answers that ingest prepared, if they cover these sources.
    /// Cloning an app retains the cache, but callers can edit its public
    /// sources. Rebuild when paths, text or file order have changed.
    pub(crate) fn for_sources(&self, sources: &[SourceFile]) -> Arc<ConstResolver> {
        match &self.0 {
            Some(resolver) if resolver.source_fingerprint == source_fingerprint(sources) => {
                Arc::clone(resolver)
            }
            _ => Arc::new(ConstResolver::from_app_sources(sources)),
        }
    }
}

impl PartialEq for PreparedConstResolver {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for PreparedConstResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = if self.0.is_some() { "ready" } else { "absent" };
        write!(f, "PreparedConstResolver({state})")
    }
}

/// Rubydex resolution that runs while ingest finishes the passes that
/// register no sources. The browser build has no threads, so it
/// resolves before those passes.
pub(crate) struct ConstResolverTask {
    #[cfg(not(target_arch = "wasm32"))]
    thread: std::thread::JoinHandle<ConstResolver>,
    #[cfg(target_arch = "wasm32")]
    resolver: ConstResolver,
}

impl ConstResolverTask {
    pub(crate) fn start(sources: Arc<Vec<SourceFile>>) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let thread = std::thread::Builder::new()
                .name("rubydex".into())
                .stack_size(crate::stack::COMPILER_STACK_BYTES)
                .spawn(move || ConstResolver::from_app_sources(&sources))
                .expect("spawn the Rubydex thread");
            Self { thread }
        }
        #[cfg(target_arch = "wasm32")]
        Self {
            resolver: ConstResolver::from_app_sources(&sources),
        }
    }

    pub(crate) fn finish(self) -> PreparedConstResolver {
        #[cfg(not(target_arch = "wasm32"))]
        let resolver = self
            .thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        #[cfg(target_arch = "wasm32")]
        let resolver = self.resolver;
        PreparedConstResolver(Some(Arc::new(resolver)))
    }
}

/// Framework declarations come from embedded Ruby implementations and
/// Ruby core RBS, never from fabricated suffix aliases. App sources keep
/// their paths as URIs so answers map back to their file IDs.
fn index_sources(sources: &[SourceFile]) -> Graph {
    let implicit = implicit_namespaces(sources);
    let mut documents = vec![Document {
        uri_prefix: CORE_URI,
        path: "",
        text: core_rbs(),
        language: LanguageId::Rbs,
    }];
    documents.extend(
        crate::runtime_files::ruby_sources().map(|(path, text)| Document {
            uri_prefix: RUNTIME_URI_PREFIX,
            path,
            text,
            language: LanguageId::Ruby,
        }),
    );
    documents.extend(
        sources
            .iter()
            .filter(|source| is_indexed(source))
            .map(|source| Document {
                uri_prefix: "",
                path: &source.path,
                text: &source.text,
                language: LanguageId::Ruby,
            }),
    );
    if !implicit.is_empty() {
        documents.push(Document { uri_prefix: IMPLICIT_URI, path: "", text: &implicit, language: LanguageId::Ruby });
    }
    index_documents(&documents)
}

/// The `class`, `module` and assigned constant names of a file: those written at the left margin, and those indented, whose
/// full names a line does not tell.
fn header_names(text: &str) -> impl Iterator<Item = (bool, &str)> {
    text.lines().filter_map(|line| {
        let code = line.trim_start();
        let name = match code.strip_prefix("module ").or_else(|| code.strip_prefix("class ")) {
            Some(rest) => rest.trim_start().split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':')).next()?,
            None if code.starts_with(|c: char| c.is_ascii_uppercase()) => code.split_once('=')?.0.trim_end(),
            None => return None,
        };
        Some((code.len() == line.len(), name.trim_start_matches("::")))
    })
}

/// The namespaces above an app's `module Store::Keys` that none of its files declares: Zeitwerk makes one of a directory,
/// a gem defines another. Under an undeclared one, Rubydex follows no `include`, so a constant read through it is lost.
fn implicit_namespaces(sources: &[SourceFile]) -> String {
    static RUNTIME: std::sync::LazyLock<HashSet<&'static str>> = std::sync::LazyLock::new(|| {
        std::iter::once(core_rbs())
            .chain(crate::runtime_files::ruby_sources().map(|(_, text)| text))
            .flat_map(header_names)
            .filter(|(margin, _)| *margin)
            .map(|(_, name)| name.split("::").next().unwrap_or(name))
            .collect()
    });
    let mut defined: HashSet<&str> = HashSet::default();
    let mut indented: HashSet<&str> = HashSet::default();
    let mut nested: std::collections::BTreeSet<&str> = Default::default();
    for (margin, name) in sources.iter().filter(|source| is_indexed(source)).flat_map(|source| header_names(&source.text)) {
        if margin {
            defined.insert(name);
            if name.contains("::") {
                nested.insert(name);
            }
        } else {
            indented.insert(name.rsplit("::").next().unwrap_or(name));
        }
    }
    let mut out = String::new();
    let mut made: HashSet<&str> = HashSet::default();
    for name in nested {
        if name.split("::").next().is_some_and(|root| RUNTIME.contains(root)) {
            continue;
        }
        for (at, _) in name.match_indices("::") {
            let namespace = &name[..at];
            let last = namespace.rsplit("::").next().unwrap_or(namespace);
            if !defined.contains(namespace) && !indented.contains(last) && made.insert(namespace) {
                out.push_str(&format!("module {namespace}\nend\n"));
            }
        }
    }
    out
}

/// Rubydex resolves names, ownership, and lexical scope. Keep only its
/// immutable answers for positions Roundhouse will type; the full graph
/// leaves memory before the inference fixpoint starts. The answers for
/// each file are independent, so workers collect them in parallel.
#[cfg(not(target_arch = "wasm32"))]
fn collect_answers(graph: &Graph, sources: &[SourceFile], order: &load_order::LoadOrder) -> Vec<Option<FileAnswers>> {
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(MAX_WORKERS);
    let chunk = sources.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        let chunks: Vec<_> = sources
            .chunks(chunk)
            .map(|chunk| scope.spawn(move || answer_files(graph, chunk, order)))
            .collect();
        chunks
            .into_iter()
            .flat_map(|chunk| {
                chunk
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

/// The browser build has no threads.
#[cfg(target_arch = "wasm32")]
fn collect_answers(graph: &Graph, sources: &[SourceFile], order: &load_order::LoadOrder) -> Vec<Option<FileAnswers>> {
    answer_files(graph, sources, order)
}

fn answer_files(graph: &Graph, sources: &[SourceFile], order: &load_order::LoadOrder) -> Vec<Option<FileAnswers>> {
    let mut class_cache = IdentityHashMap::default();
    sources
        .iter()
        .map(|source| is_indexed(source).then(|| answer_file(graph, source, order, &mut class_cache)))
        .collect()
}

fn has_unindexed_call_const_syntax(text: &str) -> bool {
    if text.contains("url_helpers") {
        return true;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'.' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'(' {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Same alias-rebind guard as the normal reference path: follow a
/// `Declaration::ConstantAlias` only when it has a single definition in an
/// app file that declares no class or module (elsewhere a later
/// `Core &&= Other` can rebind it dynamically).
fn can_follow_constant_alias(graph: &Graph, declaration: &Declaration) -> bool {
    declaration.definitions().len() == 1
        && declaration.definitions().iter().all(|definition| {
            graph.definitions().get(definition).is_some_and(|definition| {
                matches!(definition, Definition::ConstantAlias(_))
                    && graph.documents().get(definition.uri_id()).is_some_and(|document| {
                        !document.uri().starts_with(RUNTIME_URI_PREFIX)
                            && document.definitions().iter().all(|other| {
                                !matches!(
                                    graph.definitions().get(other),
                                    Some(Definition::Class(_) | Definition::Module(_))
                                )
                            })
                    })
            })
        })
}

fn resolve_constant_alias<'g>(
    graph: &'g Graph,
    id: DeclarationId,
    declaration: &'g Declaration,
) -> (DeclarationId, &'g Declaration) {
    match declaration {
        Declaration::ConstantAlias(_) if can_follow_constant_alias(graph, declaration) => graph
            .resolve_alias(&id)
            .and_then(|target| graph.declarations().get(&target).map(|decl| (target, decl)))
            .filter(|(_, target)| target.as_namespace().is_some() && !is_assigned_value(graph, target))
            .unwrap_or((id, declaration)),
        _ => (id, declaration),
    }
}

/// Look up `segment` directly on `owner_id` and then across its Rubydex
/// ancestors in MRO order. `include_object` is false for qualified paths
/// (`A::B` when `A != Object`) and for ancestor checks ahead of the explicit
/// top-level fallback, matching Ruby 2.5+ semantics.
fn lookup_in_namespace_and_ancestors<'g>(
    graph: &'g Graph,
    owner_id: DeclarationId,
    segment: &str,
    include_object: bool,
) -> Option<(DeclarationId, &'g Declaration)> {
    let raw_owner = graph.declarations().get(&owner_id)?;
    let (resolved_owner_id, owner_decl) = resolve_constant_alias(graph, owner_id, raw_owner);
    let owner_ns = owner_decl.as_namespace()?;
    let owner_is_object = owner_decl.name() == "Object";

    let own_lookup = if owner_is_object {
        segment.to_string()
    } else {
        format!("{}::{segment}", hoisted_name(owner_decl.name()))
    };
    let own_id = rubydex::model::ids::declaration_id_from_lookup_name(&own_lookup);
    if let Some(decl) = graph.declarations().get(&own_id) {
        return Some((own_id, decl));
    }

    for ancestor in owner_ns.ancestors() {
        let Ancestor::Complete(anc_id) = ancestor else { continue };
        if *anc_id == resolved_owner_id {
            continue;
        }
        let Some(anc_decl) = graph.declarations().get(anc_id) else { continue };
        let anc_name = anc_decl.name();
        if anc_name == "Object" && !include_object && !owner_is_object {
            continue;
        }
        let lookup_name = if anc_name == "Object" {
            segment.to_string()
        } else {
            format!("{}::{segment}", hoisted_name(anc_name))
        };
        let cand_id = rubydex::model::ids::declaration_id_from_lookup_name(&lookup_name);
        if let Some(decl) = graph.declarations().get(&cand_id) {
            return Some((cand_id, decl));
        }
    }
    None
}

// Rubydex skips parenthesized receivers; retain only literal constant `.define` mutations.
/// Workaround for Rubydex v0.4.2 (`ruby_indexer.rs:visit_call_node`):
/// shorthand calls (`fn.(arg)` / `fn&.(arg)`) have `name() == "call"` and
/// `message_loc() == None`, so Rubydex returns before visiting the call's
/// receiver, arguments, or block and drops every constant reference inside
/// them. Collect those constant references directly from Prism so `answer_file`
/// can supply their resolution against `graph`.
fn shorthand_call_const_refs(text: &str) -> Vec<(u32, Vec<String>, bool, bool)> {
    fn static_const_path(node: &ruby_prism::Node<'_>) -> Option<(Vec<String>, bool)> {
        if let Some(read) = node.as_constant_read_node() {
            let name = std::str::from_utf8(read.name().as_slice()).ok()?.to_string();
            return Some((vec![name], false));
        }
        if let Some(path) = node.as_constant_path_node() {
            let name = std::str::from_utf8(path.name()?.as_slice()).ok()?.to_string();
            match path.parent() {
                None => return Some((vec![name], true)),
                Some(parent) => {
                    let (mut parts, rooted) = static_const_path(&parent)?;
                    parts.push(name);
                    return Some((parts, rooted));
                }
            }
        }
        None
    }

    struct Collector {
        inside: usize,
        scope_is_singleton: Vec<bool>,
        refs: Vec<(u32, Vec<String>, bool, bool)>,
    }

    impl Collector {
        fn in_singleton(&self) -> bool {
            self.scope_is_singleton.last().copied().unwrap_or(false)
        }
    }

    impl<'pr> ruby_prism::Visit<'pr> for Collector {
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            ruby_prism::Visit::visit(self, &node.constant_path());
            if let Some(superclass) = node.superclass() {
                ruby_prism::Visit::visit(self, &superclass);
            }
            self.scope_is_singleton.push(false);
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            self.scope_is_singleton.pop();
        }

        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            ruby_prism::Visit::visit(self, &node.constant_path());
            self.scope_is_singleton.push(false);
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            self.scope_is_singleton.pop();
        }

        fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
            ruby_prism::Visit::visit(self, &node.expression());
            self.scope_is_singleton.push(true);
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
            self.scope_is_singleton.pop();
        }

        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let shorthand = node.message_loc().is_none() && node.call_operator_loc().is_some();
            // Rubydex v0.4.2 treats `include`/`extend`/`prepend` as mixin sites
            // and skips constant references inside non-constant call arguments
            // such as `include Rails.application.routes.url_helpers`. Limit
            // recovery to `url_helpers` mixin arguments so dynamic
            // `extend(Object.class_eval(...))` keeps its diagnostic on unmodeled
            // core classes.
            let mixin_call = node.receiver().is_none()
                && matches!(node.name().as_slice(), b"include" | b"extend" | b"prepend")
                && node.arguments().is_some_and(|args| {
                    args.arguments().iter().any(|arg| {
                        arg.as_call_node()
                            .is_some_and(|c| c.name().as_slice() == b"url_helpers")
                    })
                });
            if shorthand || mixin_call {
                self.inside += 1;
            }
            ruby_prism::visit_call_node(self, node);
            if shorthand || mixin_call {
                self.inside -= 1;
            }
        }

        fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
            if self.inside > 0
                && let Ok(name) = std::str::from_utf8(node.name().as_slice())
            {
                self.refs.push((
                    node.location().start_offset() as u32,
                    vec![name.to_string()],
                    false,
                    self.in_singleton(),
                ));
            }
        }

        fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
            if self.inside > 0 {
                if let Some((parts, rooted)) = static_const_path(&node.as_node()) {
                    self.refs.push((
                        node.name_loc().start_offset() as u32,
                        parts,
                        rooted,
                        self.in_singleton(),
                    ));
                    return;
                }
            }
            ruby_prism::visit_constant_path_node(self, node);
        }
    }

    let parsed = ruby_prism::parse(text.as_bytes());
    let mut collector = Collector {
        inside: 0,
        scope_is_singleton: Vec::new(),
        refs: Vec::new(),
    };
    if parsed.errors().next().is_none() {
        ruby_prism::Visit::visit(&mut collector, &parsed.node());
    }
    collector.refs
}

fn parenthesized_factory_receivers(text: &str) -> HashSet<u32> {
    struct Receivers(HashSet<u32>);
    impl<'pr> ruby_prism::Visit<'pr> for Receivers {
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            if node.name_loc().as_slice() == b"define"
                && let Some(receiver) = node.receiver()
                && let Some(parentheses) = receiver.as_parentheses_node()
                && let Some(receiver) = parentheses.body()
            {
                let location = if let Some(path) = receiver.as_constant_path_node() {
                    Some(path.name_loc())
                } else {
                    receiver.as_constant_read_node().map(|_| receiver.location())
                };
                if let Some(location) = location {
                    self.0.insert(location.start_offset() as u32);
                }
            }
            if let Some(body) = node.body() {
                ruby_prism::Visit::visit(self, &body);
            }
        }
    }
    let parsed = ruby_prism::parse(text.as_bytes());
    let mut receivers = Receivers(HashSet::default());
    if parsed.errors().next().is_none() {
        ruby_prism::Visit::visit(&mut receivers, &parsed.node());
    }
    receivers.0
}

/// Each `A, B = x, y` value's start, to the end of its own target's
/// name: the parsed assignment, so a target written across lines, or a
/// constant defined inside another value, does not shift the pairing.
fn multi_write_values(text: &str) -> HashMap<u32, u32> {
    struct Values(HashMap<u32, u32>);
    impl<'pr> ruby_prism::Visit<'pr> for Values {
        fn visit_multi_write_node(&mut self, node: &ruby_prism::MultiWriteNode<'pr>) {
            if node.rest().is_none()
                && node.rights().iter().next().is_none()
                && let Some(array) = node.value().as_array_node()
                && array.elements().iter().count() == node.lefts().iter().count()
            {
                for (target, value) in node.lefts().iter().zip(array.elements().iter()) {
                    if target.as_constant_target_node().is_some() || target.as_constant_path_target_node().is_some() {
                        let target = target.location().end_offset() as u32;
                        self.0.insert(value.location().start_offset() as u32, target);
                        // `A, B = (3..5), 6`: the value read out of its parentheses starts inside them.
                        let mut value = value;
                        while let Some(inner) = crate::ingest::model::single_parenthesized(&value) {
                            self.0.insert(inner.location().start_offset() as u32, target);
                            value = inner;
                        }
                    }
                }
            }
            for (value, target) in crate::ingest::multi_constants::element_targets(node) {
                self.0.insert(value, target);
            }
            ruby_prism::visit_multi_write_node(self, node);
        }
    }
    let parsed = ruby_prism::parse(text.as_bytes());
    let mut values = Values(HashMap::default());
    if parsed.errors().next().is_none() {
        ruby_prism::Visit::visit(&mut values, &parsed.node());
    }
    values.0
}

/// What a bare reference evaluated while the file loads names: Ruby's lexical lookup sees only what is defined by
/// then, so a namespace this same file defines further down (`module Probe; class Config; FORCE = Rails.env…; end;
/// module Rails; end; end`) does not shadow the outer name yet, and the reference is the next enclosing scope's, along
/// the namespaces around it (`crefs`, innermost first), else the top level's.
fn defined_by_then<'g>(
    graph: &'g Graph,
    order: &load_order::LoadOrder,
    path: &str,
    at: u32,
    lexical: &dyn Fn() -> &'g load_order::Lexical,
    id: DeclarationId,
    declaration: &'g Declaration,
) -> (DeclarationId, &'g Declaration) {
    let later = |declaration: &Declaration| {
        !declaration.definitions().is_empty()
            && declaration.definitions().iter().all(|definition| {
                graph.definitions().get(definition).is_some_and(|definition| {
                    graph.documents().get(definition.uri_id()).is_some_and(|document| order.later(document.uri(), definition.offset().start(), path, at))
                })
            })
    };
    // Not parsed for the lookup chain before this: most references name what is defined by then.
    if !later(declaration) || lexical().deferred(at) {
        return (id, declaration);
    }
    let crefs = lexical().crefs(at);
    let name = hoisted_name(declaration.name());
    let Some(last) = name.rsplit("::").next() else { return (id, declaration) };
    // Not a scope the name's own prefix spells: inside `module Outer::Inner`, `Outer` is no scope of the lookup.
    let Some(found) = crefs.iter().position(|cref| format!("{cref}::{last}") == name) else { return (id, declaration) };
    // Then, as Ruby looks, the innermost namespace's ancestors (`Child < Base` reads `Base::Marker`), then the top
    // level. A mixed-in module that holds the name stops the search with the graph's own answer: the graph's chain does
    // not say whether its `include` had run by then.
    let ancestors: Vec<(String, bool)> = crefs
        .first()
        .and_then(|inner| graph.declarations().get(&rubydex::model::ids::declaration_id_from_lookup_name(inner)))
        .and_then(|inner| inner.as_namespace())
        .map(|inner| {
            inner
                .ancestors()
                .iter()
                .filter_map(|ancestor| match ancestor {
                    Ancestor::Complete(id) => graph.declarations().get(id),
                    _ => None,
                })
                .map(|ancestor| {
                    let class = matches!(ancestor, Declaration::Namespace(rubydex::model::declaration::Namespace::Class(_)));
                    (hoisted_name(ancestor.name()).to_string(), class)
                })
                .filter(|(ancestor, _)| ancestor.as_str() != crefs[0] && ancestor.as_str() != "Object")
                .collect()
        })
        .unwrap_or_default();
    let outer: Vec<(String, bool)> = crefs[found + 1..]
        .iter()
        .map(|cref| (format!("{cref}::{last}"), true))
        .chain(ancestors.into_iter().map(|(ancestor, class)| (format!("{ancestor}::{last}"), class)))
        .chain(std::iter::once((last.to_string(), true)))
        .collect();
    // Not a gem's declaration the reference's own walk may not have loaded: only one some definition surely precedes.
    let defined_by_now = |declaration: &Declaration| {
        declaration.definitions().iter().any(|definition| {
            graph.definitions().get(definition).is_some_and(|definition| {
                graph.documents().get(definition.uri_id()).is_some_and(|document| {
                    order.earlier(document.uri(), definition.offset().start(), path, at).unwrap_or(true)
                })
            })
        })
    };
    // A candidate surely defined later is passed over, as Ruby's lookup does; one surely defined by now answers; one
    // this cannot tell about (an autoload's, another walk's) stops the search with the graph's own answer.
    for (candidate, certain) in outer {
        // Not past a namespace the chain cannot name: it may hold the name.
        if candidate.starts_with(load_order::UNKNOWN) {
            return (id, declaration);
        }
        let candidate_id = rubydex::model::ids::declaration_id_from_lookup_name(&candidate);
        let Some(outer) = graph.declarations().get(&candidate_id) else { continue };
        if !certain {
            return (id, declaration);
        }
        if later(outer) {
            continue;
        }
        if defined_by_now(outer) {
            return (candidate_id, outer);
        }
        return (id, declaration);
    }
    (id, declaration)
}

fn answer_file(
    graph: &Graph,
    source: &SourceFile,
    order: &load_order::LoadOrder,
    class_cache: &mut IdentityHashMap<DeclarationId, (Arc<ClassId>, bool)>,
) -> FileAnswers {
    let mut answers = FileAnswers::default();
    let Some(document) = graph.documents().get(&UriId::from(source.path.as_str())) else {
        return answers;
    };
    // A constant definition followed by `,` is a multiple assignment's
    // target; only then is the file parsed for `multi_values`.
    let mut has_multi_write = false;
    let parenthesized_receivers = if document.diagnostics().iter()
        .any(|diagnostic| *diagnostic.rule() == Rule::DynamicSingletonDefinition)
    {
        parenthesized_factory_receivers(&source.text)
    } else {
        HashSet::default()
    };
    // Positions a whole-path reference filled, which an exact one replaces.
    let mut path_keys = HashSet::default();
    // Not from the graph's method definitions: it keeps only those with a receiver, and an instance method's body runs
    // when called, not as the file loads.
    let lexical: std::cell::OnceCell<load_order::Lexical> = std::cell::OnceCell::new();
    for reference_id in document.constant_references() {
        let Some(reference) = graph.constant_references().get(reference_id) else {
            continue;
        };
        let offset = reference.offset();
        // A superclass or mixin reference spans its whole `A::B` path,
        // so it starts at the same offset as the `A` reference. Its
        // answer belongs to where its final name starts, which is where
        // `reference` looks for an IR span covering the whole path; a
        // reference whose span is exactly its written name keeps its
        // own start.
        let written = source
            .text
            .get(offset.start() as usize..offset.end() as usize);
        let name = graph
            .names()
            .get(reference.name_id())
            .and_then(|name| graph.strings().get(name.str()));
        let Some((key, exact)) = name.and_then(|name| {
            let (name, written) = (name.as_str(), written?);
            if written == name {
                Some((offset.start(), true))
            } else {
                let prefix = written.strip_suffix(name)?;
                prefix.ends_with("::").then(|| (offset.end() - name.len() as u32, false))
            }
        }) else {
            continue;
        };
        // A path reference only fills its final name's position; the
        // reference that Rubydex recorded there itself, if any, wins.
        if !exact && answers.references.contains_key(&key) {
            continue;
        }
        if exact && parenthesized_receivers.contains(&offset.start())
            && let Some(target) = resolved_namespace(graph, *reference.name_id())
                .filter(|target| is_runtime_declaration(graph, target))
        {
            answers.namespace_definitions.insert(hoisted_name(target.name()).into());
        }
        // Not a qualified one (`::Probe::Rails`, `Probe::Rails`): it names that scope's constant or raises.
        let bare = offset.start() < 2 || source.text.get(offset.start() as usize - 2..offset.start() as usize) != Some("::");
        let target = graph
            .name_id_to_declaration_id(*reference.name_id())
            .and_then(|id| graph.declarations().get(id).map(|decl| (*id, decl)))
            .map(|(id, declaration)| {
                if !bare {
                    return (id, declaration);
                }
                let (outer, outer_declaration) =
                    defined_by_then(graph, order, &source.path, offset.start(), &|| lexical.get_or_init(|| load_order::Lexical::of(&source.text)), id, declaration);
                if outer != id {
                    answers.rooted.insert(key);
                }
                (outer, outer_declaration)
            })
            // An app's own alias of a class or module in a file of
            // constants alone (`RemoteThing = Thing`, which the autoloader
            // maps by name): Ruby binds the name to the very class, so
            // `RemoteThing.find` is `Thing.find`. Only a name defined once,
            // in a file that declares no class or module: elsewhere a later
            // `Core &&= Class`, which the index records as no definition,
            // can rebind it.
            .map(|(id, declaration)| resolve_constant_alias(graph, id, declaration))
            .map(|(id, declaration)| {
                if declaration.kind() == "Class" {
                    answers.class_references.insert(key);
                }
                if declaration.as_namespace().is_some() && !is_assigned_value(graph, declaration) {
                    let (class, runtime) = class_cache.entry(id).or_insert_with(|| {
                        (
                            Arc::new(ClassId(Symbol::from(hoisted_name(declaration.name()).as_ref()))),
                            is_runtime_declaration(graph, declaration),
                        )
                    });
                    ResolvedConstant::Namespace {
                        class: Arc::clone(class),
                        runtime: *runtime,
                    }
                } else {
                    // An app write to the same declaration must never
                    // borrow the runtime's previous literal type.
                    let app_write = declaration.definitions().iter().any(|id| {
                        graph.definitions().get(id).is_some_and(|definition| {
                            matches!(definition, Definition::Constant(_) | Definition::ConstantAlias(_))
                                && graph.documents().get(definition.uri_id()).is_some_and(|document| {
                                    !document.uri().starts_with(RUNTIME_URI_PREFIX)
                                })
                        })
                    });
                    let name = declaration.name();
                    let builtin = core_value_type(name).filter(|_| {
                        declaration.definitions().iter().all(|id| {
                            graph
                                .definitions()
                                .get(id)
                                .and_then(|definition| graph.documents().get(definition.uri_id()))
                                .is_some_and(|document| document.uri() == CORE_URI)
                        })
                    });
                    let runtime_decl = !app_write && is_runtime_declaration(graph, declaration);
                    let runtime = if let Some(ty) = builtin {
                        Some(Arc::new(ty))
                    } else if runtime_decl {
                        runtime_value_types().get(declaration.name()).cloned()
                    } else {
                        None
                    };
                    ResolvedConstant::Value { declaration: id, name: Arc::new(ClassId(Symbol::from(hoisted_name(name).as_ref()))), runtime, runtime_decl, singleton: name.contains("::<") }
                }
            });
        // Workaround for Rubydex (Shopify/rubydex#1110): remove this check and `scoped_elsewhere`/`looked_up_top_level` once the
        // pinned rubydex includes that fix and `a_scoped_reference_does_not_reach_a_top_level_constant` passes without it.
        // Not a top-level declaration for `A::B`: Ruby 2.5+ looks `B` up in `A` and its ancestors short of Object, and
        // raises NameError rather than answer `::B` (Rubydex v0.4.2 searches Object too, so `Net::HTTP::Post` became `::Post`).
        // Not the written qualifier: `Root::Post` with `Root = Object` is Object's own lookup, so the scope Rubydex
        // resolved the qualifier to decides, alias followed.
        let scoped_elsewhere = graph.names().get(reference.name_id()).is_some_and(|name| match name.parent_scope() {
            ParentScope::Some(scope) => graph.name_id_to_declaration_id(*scope)
                .map(|id| graph.resolve_alias(id).unwrap_or(*id))
                .and_then(|id| graph.declarations().get(&id))
                .is_some_and(|scope| scope.name() != "Object"),
            _ => false,
        });
        // Not the answer after alias normalization: `Comment::Mirror = Post` binds a scoped name to a top-level class.
        let looked_up_top_level = graph.name_id_to_declaration_id(*reference.name_id())
            .and_then(|id| graph.declarations().get(id))
            .is_some_and(|declaration| !declaration.name().contains("::"));
        let target = target.filter(|_| !(scoped_elsewhere && looked_up_top_level));
        match answers.references.entry(key) {
            Entry::Vacant(slot) => {
                if !exact {
                    path_keys.insert(key);
                }
                slot.insert(target);
            }
            Entry::Occupied(mut slot) => {
                if (exact && path_keys.remove(&key)) || (slot.get().is_none() && target.is_some()) {
                    slot.insert(target);
                }
            }
        }
    }
    // `extend Plugs::Basic` in a file-level block (`Version.class_eval do … end`): the index records a mixin only in
    // a namespace's body, so it keeps the path's `Plugs` and drops `Basic`. A name after a resolved namespace is that
    // namespace's own, as `Plugs::Basic` is anywhere; only a class or module there is taken.
    let namespaces: Vec<(u32, Arc<ClassId>)> = answers.references.iter()
        .filter_map(|(key, answer)| match answer {
            Some(ResolvedConstant::Namespace { class, .. }) => Some((*key, Arc::clone(class))),
            _ => None,
        })
        .collect();
    let ident_len = |at: usize| source.text.get(at..).map_or(0, |rest| rest.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count());
    for (start, class) in namespaces {
        let mut owner = class.0.to_string();
        let mut end = start as usize + ident_len(start as usize);
        while source.text.get(end..end + 2) == Some("::") {
            let at = end + 2;
            let len = ident_len(at);
            let Some(name) = source.text.get(at..at + len).filter(|n| n.starts_with(|c: char| c.is_ascii_uppercase())) else { break };
            let Ok(key) = u32::try_from(at) else { break };
            if answers.references.contains_key(&key) {
                break;
            }
            let full = format!("{owner}::{name}");
            let Some(declaration) = graph.declarations().get(&DeclarationId::from(full.as_str())) else { break };
            if declaration.as_namespace().is_none() || is_assigned_value(graph, declaration) {
                break;
            }
            if declaration.kind() == "Class" {
                answers.class_references.insert(key);
            }
            answers.references.insert(key, Some(ResolvedConstant::Namespace {
                class: Arc::new(ClassId(Symbol::from(hoisted_name(declaration.name()).as_ref()))),
                runtime: is_runtime_declaration(graph, declaration),
            }));
            owner = full;
            end = at + len;
        }
    }
    // Workaround for Rubydex v0.4.2 skipping arguments/receivers/blocks of
    // shorthand `.()` calls (`fn.(JSON.generate(...))` / `fn. (...)`) and
    // non-constant arguments of `include`/`extend`/`prepend`
    // (`include Rails.application.routes.url_helpers`): recover any constant
    // references omitted by Rubydex so both app declarations and modeled
    // stdlib classes resolve normally.
    if has_unindexed_call_const_syntax(&source.text) {
        for (key, parts, rooted, in_singleton) in shorthand_call_const_refs(&source.text) {
            if answers.references.contains_key(&key) {
                continue;
            }
            let Some(first) = parts.first() else {
                continue;
            };
            let is_bare = !rooted && parts.len() == 1;
            let mut head: Option<(DeclarationId, &Declaration)> = None;
            if rooted {
                let id = rubydex::model::ids::declaration_id_from_lookup_name(first);
                if let Some(decl) = graph.declarations().get(&id) {
                    head = Some((id, decl));
                }
            } else {
                let lex = lexical.get_or_init(|| load_order::Lexical::of(&source.text));
                let crefs = lex.crefs(key);
                for cref in &crefs {
                    if cref.starts_with(load_order::UNKNOWN) {
                        continue;
                    }
                    let candidate = format!("{cref}::{first}");
                    let id = rubydex::model::ids::declaration_id_from_lookup_name(&candidate);
                    if let Some(decl) = graph.declarations().get(&id) {
                        // Not only a bare name: `Marker::TOKEN` read before an inner `Marker` opens names the outer one too.
                        let (outer_id, outer_decl) = defined_by_then(
                            graph,
                            order,
                            &source.path,
                            key,
                            &|| lexical.get_or_init(|| load_order::Lexical::of(&source.text)),
                            id,
                            decl,
                        );
                        if is_bare && outer_id != id {
                            answers.rooted.insert(key);
                        }
                        head = Some((outer_id, outer_decl));
                        break;
                    }
                }
                // Check the innermost enclosing namespace's ancestors before
                // falling back to a top-level namesake (`Child < Base` reading
                // `Base::MARK` instead of `::MARK`), unless we are inside a
                // `class << self` singleton scope whose ancestors are `Class`,
                // not the ordinary class hierarchy.
                if head.is_none()
                    && !in_singleton
                    && let Some(inner) = crefs.first()
                    && !inner.starts_with(load_order::UNKNOWN)
                {
                    let inner_id = rubydex::model::ids::declaration_id_from_lookup_name(inner);
                    head = lookup_in_namespace_and_ancestors(graph, inner_id, first, false);
                }
                if head.is_none() {
                    let id = rubydex::model::ids::declaration_id_from_lookup_name(first);
                    if let Some(decl) = graph.declarations().get(&id) {
                        head = Some((id, decl));
                    }
                }
            }

            // Resolve remaining qualified segments strictly through the resolved
            // owner and its ancestors; once the head resolves, never retry the
            // whole path in an outer scope.
            let mut found = head;
            for seg in &parts[1..] {
                let Some((owner_id, owner_decl)) = found else {
                    break;
                };
                let include_object = owner_decl.name() == "Object";
                found = lookup_in_namespace_and_ancestors(graph, owner_id, seg, include_object);
            }

            let resolved = found.map(|(id, declaration)| {
                let (id, declaration) = resolve_constant_alias(graph, id, declaration);
                if declaration.kind() == "Class" {
                    answers.class_references.insert(key);
                }
                if declaration.as_namespace().is_some() && !is_assigned_value(graph, declaration) {
                    let (class, runtime) = class_cache.entry(id).or_insert_with(|| {
                        (
                            Arc::new(ClassId(Symbol::from(
                                hoisted_name(declaration.name()).as_ref(),
                            ))),
                            is_runtime_declaration(graph, declaration),
                        )
                    });
                    ResolvedConstant::Namespace {
                        class: Arc::clone(class),
                        runtime: *runtime,
                    }
                } else {
                    let app_write = declaration.definitions().iter().any(|def_id| {
                        graph.definitions().get(def_id).is_some_and(|def| {
                            matches!(
                                def,
                                Definition::Constant(_) | Definition::ConstantAlias(_)
                            ) && graph.documents().get(def.uri_id()).is_some_and(|doc| {
                                !doc.uri().starts_with(RUNTIME_URI_PREFIX)
                            })
                        })
                    });
                    let name = declaration.name();
                    let builtin = core_value_type(name).filter(|_| {
                        declaration.definitions().iter().all(|def_id| {
                            graph
                                .definitions()
                                .get(def_id)
                                .and_then(|def| graph.documents().get(def.uri_id()))
                                .is_some_and(|doc| doc.uri() == CORE_URI)
                        })
                    });
                    let runtime_decl = !app_write && is_runtime_declaration(graph, declaration);
                    let runtime = if let Some(ty) = builtin {
                        Some(Arc::new(ty))
                    } else if runtime_decl {
                        runtime_value_types().get(declaration.name()).cloned()
                    } else {
                        None
                    };
                    ResolvedConstant::Value {
                        declaration: id,
                        name: Arc::new(ClassId(Symbol::from(hoisted_name(name).as_ref()))),
                        runtime,
                        runtime_decl,
                        singleton: name.contains("::<"),
                    }
                }
            });
            answers.references.insert(key, resolved);
        }
    }
    for definition_id in document.definitions() {
        let definition = graph.definitions().get(definition_id);
        if let Some(definition @ (Definition::Class(_) | Definition::Module(_))) = definition
            && let Some(offset) = definition.name_offset()
            && let Some(id) = graph.definition_to_declaration_id(definition)
            && let Some(declaration) = graph.declarations().get(&graph.resolve_alias(id).unwrap_or(*id))
        {
            answers.namespace_bodies.insert(
                offset.end(),
                ClassId(Symbol::from(hoisted_name(declaration.name()).as_ref())),
            );
        }
        if let Some(name) = definition
            .filter(|definition| matches!(definition,
                Definition::Class(_) | Definition::Module(_) | Definition::Constant(_) | Definition::ConstantAlias(_)))
            .and_then(Definition::name_id)
            .and_then(|id| graph.names().get(id))
        {
            let parent = match name.parent_scope() {
                ParentScope::TopLevel => None,
                ParentScope::None => name.nesting().as_ref(),
                ParentScope::Some(id) | ParentScope::Attached(id) => Some(id),
            };
            if let Some(written) = graph.strings().get(name.str()) {
                let owner = parent.and_then(|id| graph.name_id_to_declaration_id(*id))
                    .and_then(|id| graph.declarations().get(id));
                let full = owner.map_or_else(|| written.to_string(), |owner| format!("{}::{}", hoisted_name(owner.name()), written.as_str()));
                if let Some(class @ (Definition::Class(_) | Definition::Module(_))) = definition {
                    answers.class_definitions.insert(full.clone().into());
                    let offset = class.offset();
                    answers.class_bodies.push((full.clone().into(), offset.start(), offset.end()));
                }
                if let Some(Definition::ConstantAlias(alias)) = definition {
                    answers.alias_definitions.insert(full.clone().into());
                    if let Some(target) = resolved_namespace(graph, *alias.target_name_id())
                        .filter(|target| is_runtime_declaration(graph, target))
                    {
                        answers.runtime_namespace_aliases.insert(full.clone().into(), hoisted_name(target.name()).into());
                    }
                }
                answers.namespace_definitions.insert(full.into());
            }
            if let Some(declaration) = definition
                .and_then(|definition| graph.definition_to_declaration_id(definition))
                .and_then(|id| graph.declarations().get(id))
                && declaration.definitions().len() == 1
                && declaration.kind() == "Class"
                && !is_runtime_declaration(graph, declaration)
            {
                answers.sole_namespaces.insert(hoisted_name(declaration.name()).into());
            }
        }
        if let Some(Definition::SingletonClass(singleton)) = definition
            && let Some(ParentScope::Attached(receiver)) = graph.names().get(singleton.name_id())
                .map(|name| name.parent_scope())
            && let Some(target) = resolved_namespace(graph, *receiver)
        {
            answers.singleton_owners.insert(hoisted_name(target.name()).into());
            if is_runtime_declaration(graph, target) {
                answers.namespace_definitions.insert(hoisted_name(target.name()).into());
            }
        }
        if let Some(Definition::Method(method)) = definition {
            let owner = match method.receiver() {
                Some(Receiver::ConstantReceiver(receiver)) => resolved_namespace(graph, *receiver),
                Some(Receiver::SelfReceiver(receiver)) => graph.definitions().get(receiver)
                    .and_then(|definition| graph.definition_to_declaration_id(definition))
                    .and_then(|id| graph.declarations().get(id)),
                None => None,
            };
            if let Some(owner) = owner
                && let Some(name) = graph.strings().get(method.str_id())
            {
                answers.singleton_methods.entry(hoisted_name(owner.name()).into()).or_default()
                    .insert(name.as_str().trim_end_matches("()").into());
            }
            if let Some(Receiver::ConstantReceiver(receiver)) = method.receiver()
                && graph.strings().get(method.str_id()).is_some_and(|name| name.as_str() == "define()")
                && let Some(target) = resolved_namespace(graph, *receiver)
                    .filter(|target| is_runtime_declaration(graph, target))
            {
                // A named singleton definition can override a core factory without a class reopen.
                answers.namespace_definitions.insert(hoisted_name(target.name()).into());
            }
        }
        let (name_id, offset) = match definition {
            Some(Definition::Constant(it)) => (it.name_id(), it.offset()),
            Some(Definition::ConstantAlias(it)) => (it.name_id(), it.offset()),
            _ => continue,
        };
        let name = graph
            .names()
            .get(name_id)
            .and_then(|name| graph.strings().get(name.str()));
        let id = definition.and_then(|definition| graph.definition_to_declaration_id(definition));
        if let (Some(name), Some(id)) = (name, id) {
            if source.text.get(offset.end() as usize..).is_some_and(|after| after.trim_start_matches([' ', '\t']).starts_with(',')) {
                has_multi_write = true;
            }
            answers.constants.push((offset.end(), name.as_str().into(), *id));
            if let Some(declaration) = graph.declarations().get(id) {
                answers.constant_classes.insert(*id, ClassId(Symbol::from(hoisted_name(declaration.name()).as_ref())));
            }
        }
    }
    answers.constants.sort_unstable_by_key(|(end, ..)| *end);
    if has_multi_write {
        answers.multi_values = multi_write_values(&source.text);
    }
    answers
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every declaration of the runtime, with its kind, definitions and ancestors.
    fn runtime_declarations(sources: impl Iterator<Item = (&'static str, &'static str)>) -> Vec<String> {
        let mut documents = vec![Document { uri_prefix: CORE_URI, path: "", text: core_rbs(), language: LanguageId::Rbs }];
        documents.extend(sources.map(|(path, text)| Document { uri_prefix: RUNTIME_URI_PREFIX, path, text, language: LanguageId::Ruby }));
        let mut graph = index_documents(&documents);
        Resolver::new(&mut graph).resolve();
        let name = |id| graph.declarations().get(id).map_or("?", |declaration| declaration.name());
        let mut out: Vec<String> = graph.declarations().values().filter(|declaration| declaration.kind() != "Method").map(|declaration| {
            let mut kinds: Vec<_> = declaration.definitions().iter()
                .filter_map(|id| graph.definitions().get(id))
                .map(|definition| format!("{} {}", definition.kind(), graph.documents().get(definition.uri_id()).map_or("?", |d| d.uri())))
                .collect();
            kinds.sort();
            let ancestors: Vec<_> = declaration.as_namespace().into_iter()
                .flat_map(|namespace| namespace.ancestors().iter())
                .map(|ancestor| if let Ancestor::Complete(id) = ancestor { name(id) } else { "?" })
                .collect();
            format!("{} {} {kinds:?} {ancestors:?}", declaration.kind(), declaration.name())
        }).collect();
        out.sort();
        out
    }

    #[test]
    fn method_bodies_declare_no_constant() {
        for (path, text) in crate::runtime_files::ruby_sources() {
            let errors: Vec<_> = ruby_prism::parse(text.as_bytes()).errors().map(|e| String::from_utf8_lossy(e.message()).into_owned()).collect();
            assert!(errors.is_empty(), "{path}: {errors:?}");
        }
        let whole = runtime_declarations(crate::runtime_files::whole_ruby_sources());
        let kept = runtime_declarations(crate::runtime_files::ruby_sources());
        let differ: Vec<_> = whole.iter().filter(|d| !kept.contains(d)).chain(kept.iter().filter(|d| !whole.contains(d))).take(20).collect();
        assert!(differ.is_empty(), "{differ:#?}");
        assert!(whole.len() > 500, "{}", whole.len());
        assert!(hoist::value_types(crate::runtime_files::whole_ruby_sources()) == *runtime_value_types());
        let size = |sources: &mut dyn Iterator<Item = (&'static str, &'static str)>| sources.map(|(_, text)| text.len()).sum::<usize>();
        assert!(size(&mut crate::runtime_files::ruby_sources()) * 4 < size(&mut crate::runtime_files::whole_ruby_sources()));
    }

    /// Pins the Rubydex workaround in `answer_file` (Shopify/rubydex#1110); keep it after the workaround is removed.
    /// `A::B` names `A`'s own `B` (or an ancestor's short of Object), as Ruby 2.5+ looks it up: a top-level `B` alone
    /// answers NameError there. `::B`, `Object::B`, a bare `B` and a scoped alias of it (`A::M = B`) still name it.
    #[test]
    fn a_scoped_reference_does_not_reach_a_top_level_constant() {
        let sources = vec![
            SourceFile {
                path: "app/models/probe.rb".into(),
                text: "\
class Post; end
class Post2; end
class Comment
  class Note; end
end
class Reply < Comment; end
module Café; end
Root = Object
class Probe
  def run
    [Comment::Post, ::Post, Object::Post, Post, Comment::Note, Reply::Note, Café::Post, Comment::Mirror, Root::Post, Comment:: Post2]
  end
end
".into(),
            },
            SourceFile { path: "app/models/mirror.rb".into(), text: "Comment::Mirror = Post\n".into() },
        ];
        let resolver = ConstResolver::from_app_sources(&sources);
        let text = &sources[0].text;
        // The reference sits where its final name starts, inside a needle that occurs once.
        let at = |needle: &str, name: &str| {
            let start = (text.find(needle).unwrap() + needle.rfind(name).unwrap()) as u32;
            let span = Span { file: FileId(1), start, end: start + name.len() as u32 };
            match resolver.reference(span, &[Symbol::from(name)]) {
                Some(Some(ResolvedConstant::Namespace { class, .. })) => Some(class.0.to_string()),
                _ => None,
            }
        };
        let post = Some("Post".to_string());
        assert_eq!(at("[Comment::Post", "Post"), None);
        assert_eq!(at(", ::Post", "Post"), post);
        assert_eq!(at(", Object::Post", "Post"), post);
        assert_eq!(at(", Post,", "Post"), post);
        assert_eq!(at("Comment::Note", "Note"), Some("Comment::Note".to_string()));
        assert_eq!(at("Reply::Note", "Note"), Some("Comment::Note".to_string()));
        assert_eq!(at("Café::Post", "Post"), None);
        assert_eq!(at("Comment::Mirror", "Mirror"), post);
        assert_eq!(at("Root::Post", "Post"), post);
        assert_eq!(at("Comment:: Post2", "Post2"), None);
    }

    #[test]
    fn singleton_namespace_answers_use_hoisted_names() {
        let sources = vec![SourceFile {
            path: "app/services/outer.rb".into(),
            text: "\
class Outer
  class << self
    class << self
      module M; end
      class Base; end
      class Parent < Base
        include M
        def self.inherited(child); end
      end
      class BodyOwner; end
      class << BodyOwner; end
      Factory = Class.new
      Parent
    end
  end
end
".into(),
        }];
        let resolver = ConstResolver::from_app_sources(&sources);
        assert_eq!(resolved_name(&resolver, &sources, 0, "Parent"), "Outer::Parent");
        let ancestry = resolver.class_ancestry(&ClassId(Symbol::from("Outer::Parent"))).unwrap();
        for name in ["Outer::Parent", "Outer::Base", "Outer::M"] {
            assert!(ancestry.contains(&ClassId(Symbol::from(name))), "{name}: {ancestry:?}");
        }
        for (header, owner) in [("class Parent", "Outer::Parent"), ("module M", "Outer::M")] {
            let end = (sources[0].text.find(header).unwrap() + header.len()) as u32;
            assert_eq!(resolver.namespace_body(Span { file: FileId(1), start: 0, end }),
                Some(&ClassId(Symbol::from(owner))));
        }
        assert!(resolver.sole_namespace(FileId(1), "Outer::Factory"));
        assert!(resolver.has_source_singleton_body("Outer::BodyOwner"));
        assert!(resolver.source_singleton_method("Outer::Parent", "inherited"));
    }

    #[test]
    fn source_namespace_index_matches_original_file_and_runtime_alias_scan() {
        for reopen in [false, true] {
            let mut sources = vec![
                SourceFile { path: "nested.rb".into(), text: "module Catalog\n class Reader; end\nend\n".into() },
                SourceFile { path: "alias.rb".into(), text: "DataAlias = Data\nValue = 3\n".into() },
            ];
            if reopen {
                sources.push(SourceFile { path: "reopen.rb".into(), text: "class DataAlias\n def marker; 1; end\nend\n".into() });
            }
            let resolver = ConstResolver::from_app_sources(&sources);
            let mut queries = vec!["Catalog", "Catalog::Reader", "DataAlias", "Data", "Value", "Missing"];
            queries.extend(resolver.files.iter().flatten().flat_map(|file|
                file.namespace_definitions.iter().map(|name| name.as_ref())));
            queries.extend(resolver.files.iter().flatten().flat_map(|file|
                file.runtime_namespace_aliases.values().map(|name| name.as_ref())));
            for name in queries {
                let scanned = resolver.files.iter().flatten().any(|file| file.namespace_definitions.contains(name))
                    || resolver.files.iter().flatten().any(|file| {
                        file.runtime_namespace_aliases.iter().any(|(alias, target)| {
                            target.as_ref() == name && resolver.files.iter().flatten()
                                .any(|source| source.class_definitions.contains(alias.as_ref()))
                        })
                    });
                assert_eq!(resolver.has_source_namespace(name), scanned, "{name}, reopen={reopen}");
            }
        }
    }

    #[test]
    fn prepared_answers_require_the_same_paths_text_and_file_order() {
        let mut sources = vec![
            SourceFile {
                path: "first.rb".into(),
                text: "module Alpha\n  class Widget; end\n  def self.value; Widget; end\nend\n".into(),
            },
            SourceFile {
                path: "other.rb".into(),
                text: "module Other\n  class Widget; end\n  def self.value; Widget; end\nend\n".into(),
            },
        ];
        let snapshot = sources.clone();
        let prepared = ConstResolverTask::start(Arc::new(snapshot.clone())).finish();
        let original = prepared.for_sources(&sources);
        assert!(Arc::ptr_eq(&original, &prepared.clone().for_sources(&sources)));
        let resolved = |resolver: &ConstResolver, source: &SourceFile| {
            let start = source.text.rfind("Widget").unwrap() as u32;
            let span = Span { file: FileId(1), start, end: start + 6 };
            match resolver.reference(span, &[Symbol::new("Widget")]) {
                Some(Some(ResolvedConstant::Namespace { class, .. })) => class.0.as_str().to_owned(),
                _ => panic!("expected a resolved Widget"),
            }
        };
        assert_eq!(resolved(&original, &sources[0]), "Alpha::Widget");

        // Same source count, byte length and reference offset, different binding.
        sources[0].text = sources[0].text.replace("Alpha", "Bravo");
        let changed = prepared.clone().for_sources(&sources);
        assert_eq!(resolved(&changed, &sources[0]), "Bravo::Widget");
        assert!(!Arc::ptr_eq(&original, &changed));

        // FileId(1) must follow input order, not the cached first file.
        sources = snapshot.clone();
        sources.swap(0, 1);
        assert_eq!(resolved(&prepared.for_sources(&sources), &sources[0]), "Other::Widget");

        // A path-only change can make the same text non-indexed.
        sources = snapshot;
        sources[0].path = "first.md".into();
        assert!(!prepared.for_sources(&sources).has_source_file(FileId(1)));
    }

    fn source(path: &str, name: &str) -> SourceFile {
        SourceFile {
            path: path.into(),
            text: format!("class {name}; end; {name}"),
        }
    }
    fn resolved_name(
        resolver: &ConstResolver,
        sources: &[SourceFile],
        index: usize,
        name: &str,
    ) -> String {
        let text = &sources[index].text;
        let start = text.rfind(name).unwrap() as u32;
        let span = Span {
            file: FileId(index as u32 + 1),
            start,
            end: start + name.len() as u32,
        };
        match resolver.reference(span, &[Symbol::from(name)]) {
            Some(Some(ResolvedConstant::Namespace { class, .. })) => class.0.to_string(),
            _ => panic!("source reference must be indexed at its original FileId"),
        }
    }

    #[test]
    fn missing_documents_and_missing_source_answers_are_not_generated_ir() {
        use super::super::{BodyTyper, ClassInfo, Ctx};
        use crate::{Expr, ExprNode};
        let sources = vec![source("app/services/first.rb", "First")];
        let resolver = Arc::new(ConstResolver::from_app_sources(&sources));
        let classes = HashMap::from_iter([(ClassId(Symbol::from("Object")), ClassInfo::default())]);
        let typer = BodyTyper::new(&classes).with_const_resolver(resolver);
        let make = |file| {
            Expr::new(
                Span {
                    file: FileId(file),
                    start: 0,
                    end: 6,
                },
                ExprNode::Const {
                    path: vec![Symbol::from("Object")],
                },
            )
        };
        for file in [1, 99] {
            let mut expr = make(file);
            typer.analyze_expr(&mut expr, &Ctx::default());
            assert!(
                expr.diagnostic().is_some(),
                "source FileId({file}) cannot use a generated fallback"
            );
        }
        let mut generated = make(99);
        generated.decisions |= crate::expr::GENERATED_CONST_REF;
        typer.analyze_expr(&mut generated, &Ctx::default());
        assert!(generated.diagnostic().is_none());
        assert!(matches!(generated.ty, Some(crate::ty::Ty::Class { .. })));
    }

    #[test]
    fn prepared_answers_reject_same_count_source_changes_and_reordering() {
        let mut sources = vec![
            source("app/services/first.rb", "First"),
            source("components/payments/lib/second.rb", "Second"),
        ];
        let prepared = ConstResolverTask::start(Arc::new(sources.clone())).finish();
        sources[0] = source("app/services/first.rb", "Third");
        let changed = prepared.for_sources(&sources);
        assert_eq!(resolved_name(&changed, &sources, 0, "Third"), "Third");
        sources.swap(0, 1);
        let reordered = prepared.for_sources(&sources);
        assert_eq!(resolved_name(&reordered, &sources, 0, "Second"), "Second");
        assert_eq!(resolved_name(&reordered, &sources, 1, "Third"), "Third");
    }

    /// An app that reads a scalar constant of a runtime module
    /// (`ActiveRecord::SignedId::SALT = "active_record/signed_id"`, nested
    /// two modules deep) must get the constant's literal type, or the
    /// read is refused as an unsupported constant.
    #[test]
    fn a_runtime_module_scalar_constant_resolves_with_its_literal_type() {
        let text = "module SaltProbe\n  R = \"#{ActiveRecord::SignedId::SALT}\".freeze\nend\n";
        let sources = vec![SourceFile { path: "lib/salt_probe.rb".into(), text: text.into() }];
        let resolver = ConstResolver::from_app_sources(&sources);
        let end = (text.find("SALT}").unwrap() + "SALT".len()) as u32;
        let span = Span { file: FileId(1), start: end - 40, end };
        let path: Vec<Symbol> = ["ActiveRecord", "SignedId", "SALT"].into_iter().map(Symbol::from).collect();
        match resolver.reference(span, &path) {
            Some(Some(ResolvedConstant::Value { name, runtime, .. })) => {
                assert_eq!(name.0.as_str(), "ActiveRecord::SignedId::SALT");
                assert_eq!(runtime.as_deref(), Some(&crate::ty::Ty::Str));
            }
            _ => panic!("ActiveRecord::SignedId::SALT must resolve to the runtime value"),
        }
    }

    #[test]
    fn class_ancestry_keeps_prepended_modules_ahead_of_the_class() {
        let sources = vec![SourceFile {
            path: "app/models/wrapped.rb".into(),
            text: "\
module Loud; end
module Quiet; end
class Speaker; end
class Wrapped < Speaker
  prepend Loud
  include Quiet
end
".into(),
        }];
        let resolver = ConstResolver::from_app_sources(&sources);
        let ancestry = resolver.class_ancestry(&ClassId(Symbol::from("Wrapped"))).unwrap();
        let names: Vec<&str> = ancestry.iter().map(|class| class.0.as_str()).take(4).collect();
        assert_eq!(names, ["Loud", "Wrapped", "Quiet", "Speaker"]);
    }

    /// A superclass or mixin path is one Rubydex reference spanning the
    /// whole `A::B`. Its answer is where an IR span covering that path
    /// looks, the final name, while the `A` reference keeps its own.
    #[test]
    fn superclass_and_mixin_paths_answer_at_their_final_name() {
        let text = "module A\n  class B; end\n  module H; end\nend\nclass X < A::B\n  include A::H\nend\nclass Y < ::A::B; end\n";
        let sources = vec![SourceFile { path: "x.rb".into(), text: text.into() }];
        let resolver = ConstResolver::from_app_sources(&sources);
        let path = |written: &str| -> Vec<Symbol> { written.split("::").filter(|s| !s.is_empty()).map(Symbol::from).collect() };
        let at = |needle: &str, written: &str| {
            let start = text.find(needle).unwrap() + needle.len() - written.len();
            let span = Span { file: FileId(1), start: start as u32, end: (start + written.len()) as u32 };
            resolver.namespace(span, &path(written)).map(|class| class.0.to_string())
        };
        assert_eq!(at("X < A::B", "A::B").as_deref(), Some("A::B"));
        assert_eq!(at("include A::H", "A::H").as_deref(), Some("A::H"));
        assert_eq!(at("Y < ::A::B", "::A::B").as_deref(), Some("A::B"));
        assert_eq!(at("X < A", "A").as_deref(), Some("A"));
    }
}
