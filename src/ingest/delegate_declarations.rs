//! Parse and validate `delegate` declarations before forwarder synthesis.

use super::*;
use crate::dialect::MethodVisibility;
use crate::expr::{ExprNode, Literal};
use crate::ident::Symbol;
use crate::det::{HashMap, HashSet};

/// One expanded `delegate` entry: `<name>` forwards to `<target>.<method>`.
pub(super) struct Delegation {
    pub(super) method: Symbol,
    pub(super) target: Symbol,
    pub(super) name: String,
    /// The real app file the `delegate` call was declared in, when the
    /// source registry can still resolve it. Empty when it can't.
    pub(super) file: String,
    pub(super) declaration_span: crate::span::Span,
    pub(super) visibility: MethodVisibility,
    /// The visibility at the declaration, before any later marker: what an alias of it copies as of its own line.
    pub(super) base_visibility: MethodVisibility,
    /// `allow_nil: true`: the forwarder answers nil for a nil target
    /// (`delegate::synthesized_source`).
    pub(super) allow_nil: bool,
    /// Called only with a block and no arguments: the forwarder hands the block on, as Rails' `...` does.
    pub(super) block: bool,
    /// Every call passes this many arguments and no block: the forwarder hands them on, as Rails' `...` does.
    pub(super) arity: usize,
    /// True when the `delegate` declaration lived inside `class << self`
    /// (`expr::SINGLETON_BODY`), so its forwarders belong on the class
    /// (`def self.<name>`) rather than instances (`def <name>`).
    pub(super) class_side: bool,
    /// Hands on whatever it is given, as Rails' `...` does.
    pub(super) all: bool,
}

#[derive(Default)]
pub(super) struct CallShapes {
    pub(super) positional_arities: HashSet<usize>,
    pub(super) has_block: bool,
    /// A call passed keywords, which a positional forwarder would hand on as a Hash.
    pub(super) keywords: bool,
}

pub(super) type CallsWithArguments = HashMap<String, CallShapes>;

struct ParsedDeclaration {
    names: Vec<Symbol>,
    target: Symbol,
    prefix: DelegatePrefix,
    allow_nil: bool,
    private: Option<bool>,
    has_unsupported_option: bool,
}

enum DelegatePrefix {
    None,
    Target,
    Explicit(String),
}

pub(super) struct DelegateEligibility<'a> {
    methods: &'a [&'a MethodDef],
    called_with_args: &'a CallsWithArguments,
    class_called_with_args: Option<&'a CallsWithArguments>,
    blocked_names: &'a HashSet<String>,
    supported_target_methods: Option<&'a HashSet<(String, String, usize)>>,
    /// Targets the forwarder calls as a method of the declaring class
    /// itself, whose answer only analysis can type: exempt from
    /// `supported_target_methods`, which knows association targets only.
    method_targets: &'a HashSet<String>,
    sources: &'a [crate::span::SourceFile],
    class_shapes: Option<&'a HashMap<String, Option<usize>>>,
    visibility_cache: HashMap<crate::span::FileId, HashMap<usize, MethodVisibility>>,
}

impl<'a> DelegateEligibility<'a> {
    pub(super) fn new(
        methods: &'a [&'a MethodDef],
        called_with_args: &'a CallsWithArguments,
        blocked_names: &'a HashSet<String>,
        supported_target_methods: Option<&'a HashSet<(String, String, usize)>>,
        method_targets: &'a HashSet<String>,
        sources: &'a [crate::span::SourceFile],
    ) -> Self {
        Self {
            methods,
            called_with_args,
            class_called_with_args: None,
            blocked_names,
            supported_target_methods,
            method_targets,
            sources,
            class_shapes: None,
            visibility_cache: HashMap::default(),
        }
    }

    pub(super) fn with_class_called_with_args(mut self, calls: &'a CallsWithArguments) -> Self {
        self.class_called_with_args = Some(calls);
        self
    }

    pub(super) fn with_class_shapes(mut self, class_shapes: Option<&'a HashMap<String, Option<usize>>>) -> Self {
        self.class_shapes = class_shapes;
        self
    }

    /// Whether the class defines a method `name` for `receiver` between `after` and `before` in the same file.
    fn defines_between(
        &self,
        name: &str,
        receiver: MethodReceiver,
        after: crate::span::Span,
        before: crate::span::Span,
    ) -> bool {
        self.methods.iter().any(|m| {
            m.receiver == receiver
                && m.name.as_str() == name
                && m.name_span.file == before.file
                && m.name_span.start > after.start
                && m.name_span.start < before.start
        })
    }

    /// Whether the class defines a method `name` for `receiver` above `at` in the same file.
    fn defines_before(&self, name: &str, receiver: MethodReceiver, at: crate::span::Span) -> bool {
        self.methods.iter().any(|m| {
            m.receiver == receiver && m.name.as_str() == name && m.name_span.file == at.file && m.name_span.start < at.start
        })
    }

    /// How a forwarder named `name` for `method` is called: `(block, arity)`, from the calls of `name` the class
    /// makes on the matching receiver side (`class_side`), or `None` where those calls take no one shape a forwarder hands on.
    fn call_shape(&self, name: &str, method: &str, class_side: bool) -> Option<(bool, usize)> {
        let mut block = false;
        let mut arity = 0;
        let calls_for_side = if class_side {
            self.class_called_with_args.and_then(|map| map.get(name))
        } else {
            self.called_with_args.get(name)
        };
        if !method.ends_with('=') {
            if let Some(calls) = calls_for_side {
                let block_only = calls.has_block
                    && calls.positional_arities.iter().all(|arity| *arity == 0)
                    && super::operator_forwarder("", method).is_none();
                let forwardable_operator = super::operator_forwarder("", method)
                    .map(|(params, _)| params.split(", ").count())
                    .is_some_and(|arity| {
                        !calls.has_block
                            && calls
                                .positional_arities
                                .iter()
                                .all(|call_arity| *call_arity == arity)
                    });
                let fixed = (!calls.has_block && !calls.keywords && super::operator_forwarder("", method).is_none() && calls.positional_arities.len() == 1)
                    .then(|| calls.positional_arities.iter().copied().next())
                    .flatten();
                if block_only {
                    block = true;
                } else if let Some(n) = fixed {
                    arity = n;
                } else if !forwardable_operator {
                    return None;
                }
            }
        }
        Some((block, arity))
    }

    fn eligible_entries(
        &mut self,
        call: &Expr,
        declaration: &ParsedDeclaration,
    ) -> Option<Vec<Delegation>> {
        if declaration.has_unsupported_option {
            return None;
        }
        let file = super::super::sources::path_of(call.span.file).unwrap_or_default();
        let visibility_defaults =
            self.visibility_cache
                .entry(call.span.file)
                .or_insert_with(|| {
                    // Clone text first — `declaration_defaults` re-parses via
                    // `prism::parse_silent`, which mutates the sources
                    // registry. `with_text` would hold an immutable borrow
                    // across that call and panic (`RefCell already borrowed`).
                    super::super::sources::text_of(&file)
                        .map(|source| {
                            super::super::visibility::Visibility::declaration_defaults(
                                &source, &file,
                            )
                        })
                        .or_else(|| {
                            call.span
                                .file
                                .0
                                .checked_sub(1)
                                .and_then(|index| self.sources.get(index as usize))
                                .map(|source| {
                                    super::super::visibility::Visibility::declaration_defaults(
                                        &source.text,
                                        &source.path,
                                    )
                                })
                        })
                        .unwrap_or_default()
                });
        if !visibility_defaults.contains_key(&(call.span.start as usize)) {
            super::super::survey::record(&crate::ingest::IngestError::Unsupported {
                file,
                message: "delegate visibility could not be resolved from its source".into(),
            });
            return None;
        }

        let class_side = call.decisions & crate::expr::SINGLETON_BODY != 0;
        let expected_receiver = if class_side {
            MethodReceiver::Class
        } else {
            MethodReceiver::Instance
        };
        let mut entries = Vec::new();
        for method in &declaration.names {
            // Rails' allow_nil forwarder is `_ = target; _.m if !_.nil? ||
            // nil.respond_to?(:m)` (activesupport 8.1.4): a nil guard
            // exactly, unless nil answers `m` itself (`to_s`, `blank?`, …),
            // which Rails calls on nil. A setter or an operator is not
            // reproduced with allow_nil either.
            if declaration.allow_nil
                && (NIL_PUBLIC_METHODS.contains(&method.as_str())
                    || method.as_str().ends_with('=')
                    || super::operator_forwarder("", method.as_str()).is_some())
            {
                return None;
            }
            if matches!(declaration.prefix, DelegatePrefix::Target) && is_constant_target(declaration.target.as_str()) {
                return None;
            }
            let name = generated_name(
                method.as_str(),
                &declaration.prefix,
                declaration.target.as_str(),
            );
            let earlier_local_definition = self.methods.iter().any(|definition| {
                definition.receiver == expected_receiver
                    && definition.name.as_str() == name
                    && definition.name_span.file == call.span.file
                    && definition.name_span.start < call.span.start
            });
            let later_local_definition = self.methods.iter().any(|definition| {
                definition.receiver == expected_receiver
                    && definition.name.as_str() == name
                    && definition.name_span.file == call.span.file
                    && definition.name_span.start > call.span.start
            });
            if self.blocked_names.contains(&name)
                && (!earlier_local_definition || later_local_definition)
            {
                return None;
            }
            if matches!(method.as_str(), "[]" | "[]=") && !self.hash_backed(declaration.target.as_str()) {
                return None;
            }
            // Not the declaring class's call sites: a class method called only from outside would read as zero-arg.
            let class_shape = (!class_side && matches!(declaration.target.as_str(), "class" | "self.class"))
                .then(|| self.class_shapes.and_then(|shapes| shapes.get(method.as_str())))
                .flatten();
            // Not a shape read from the class's own calls: `Flags.on(:x)` is written anywhere in the app.
            let all = class_side
                && is_constant_target(declaration.target.as_str())
                && super::operator_forwarder("", method.as_str()).is_none()
                && !matches!(method.as_str(), "!" | "~" | "+@" | "-@")
                && !method.as_str().ends_with('=');
            let Some((block, arity)) = (match class_shape {
                _ if all => Some((false, 0)),
                // Not the class method's own arity for an operator or a setter: their forwarder's signature is fixed.
                Some(shape) if super::operator_forwarder("", method.as_str()).is_some() || method.as_str().ends_with('=') => {
                    (*shape == Some(synthesized_arity(method.as_str()))).then_some((false, 0))
                }
                Some(shape) => shape.map(|arity| (false, arity)),
                None => self.call_shape(&name, method.as_str(), class_side),
            }) else { return None };
            entries.push(Delegation {
                method: method.clone(),
                target: declaration.target.clone(),
                name,
                file: file.clone(),
                declaration_span: call.span,
                // Not the body's `private` in effect: Rails defines the forwarders through `module_eval`, which starts public.
                visibility: if declaration.private == Some(true) { MethodVisibility::Private } else { MethodVisibility::Public },
                base_visibility: if declaration.private == Some(true) { MethodVisibility::Private } else { MethodVisibility::Public },
                allow_nil: declaration.allow_nil,
                block,
                arity,
                class_side,
                all,
            });
        }
        if self.supported_target_methods.is_some_and(|supported| {
            entries.iter().any(|entry| {
                !self.method_targets.contains(entry.target.as_str())
                    && !supported.contains(&(
                    entry.target.as_str().to_string(),
                    entry.method.as_str().to_string(),
                    synthesized_arity(entry.method.as_str()).max(entry.arity),
                ))
            })
        }) {
            return None;
        }
        Some(entries)
    }
}

/// Consume declarations this pass can reproduce exactly, leaving other
/// shapes in `LibraryClass::calls` rather than half-expanding them.
pub(super) fn take_delegate_decls_from_calls<C: std::borrow::Borrow<Expr>>(
    unknown_calls: &mut Vec<C>,
    eligibility: &mut DelegateEligibility<'_>,
) -> Vec<Delegation> {
    let mut out: Vec<Delegation> = Vec::new();
    // The visibility a body-level `private :x` / `protected :x` / `public :x` marker of these calls gives a name, with
    // where it stands: an `alias_method` forwarder above it takes it, as Ruby's marker changes the alias.
    let markers: Vec<(String, MethodVisibility, u32)> = unknown_calls
        .iter()
        .map(std::borrow::Borrow::borrow)
        .filter_map(|call: &Expr| match &*call.node {
            ExprNode::Send { recv: None, method, args, block: None, .. } => {
                let visibility = match method.as_str() {
                    "private" => MethodVisibility::Private,
                    "protected" => MethodVisibility::Protected,
                    "public" => MethodVisibility::Public,
                    _ => return None,
                };
                Some(args.iter().filter_map(move |arg| match &*arg.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => Some((value.as_str().to_string(), visibility, call.span.start)),
                    ExprNode::Lit { value: Literal::Str { value } } => Some((value.clone(), visibility, call.span.start)),
                    _ => None,
                }))
            }
            _ => None,
        })
        .flatten()
        .collect();
    unknown_calls.retain(|call| {
        let call: &Expr = call.borrow();
        // `alias find_each each` after `delegate :each, to: :records`: Ruby's alias copies the forwarder in force at
        // its line (`library_class` keeps such an alias as this `alias_method`), so the alias forwards too.
        if let Some((to, from)) = alias_of_forwarder(call) {
            let call_class_side = call.decisions & crate::expr::SINGLETON_BODY != 0;
            let expected_receiver = if call_class_side {
                MethodReceiver::Class
            } else {
                MethodReceiver::Instance
            };
            let Some(source) = out
                .iter()
                .find(|d| d.name == from.as_str() && d.class_side == call_class_side)
            else {
                return true;
            };
            // Not a name no `def` can spell (`alias_method :"foo-bar", :size`): the synthesized source would not parse,
            // and every forwarder of the class would go with it.
            if !valid_delegate_method(to.as_str()) {
                return true;
            }
            // Not over a definition of the name above it (`library_class` refuses that alias, whose marker lands on
            // the definition), nor where a `def` after the `delegate` replaced the forwarder (the alias copies it).
            if eligibility.defines_before(to.as_str(), expected_receiver, call.span)
                || eligibility.defines_between(from.as_str(), expected_receiver, source.declaration_span, call.span)
            {
                return true;
            }
            // In source order, as Ruby applies them: the source's visibility as it stands at this line, then the
            // markers on the alias's own name below it.
            let marked = |name: &str, after: u32, before: u32| {
                markers
                    .iter()
                    .filter(|(n, _, at)| n == name && *at > after && *at < before)
                    .map(|(_, visibility, _)| *visibility)
                    .last()
            };
            let source_now = marked(from.as_str(), source.declaration_span.start, call.span.start).unwrap_or(source.base_visibility);
            let visibility = marked(to.as_str(), call.span.start, u32::MAX).unwrap_or(source_now);
            // Not the source's call shape where the alias is called itself: its own calls decide its parameters.
            let has_own_call = if source.class_side {
                eligibility.class_called_with_args.is_some_and(|m| m.contains_key(to.as_str()))
            } else {
                eligibility.called_with_args.contains_key(to.as_str())
            };
            let shape = if has_own_call {
                eligibility.call_shape(to.as_str(), source.method.as_str(), source.class_side)
            } else {
                Some((source.block, source.arity))
            };
            let Some((block, arity)) = shape else { return true };
            let aliased = Delegation {
                method: source.method.clone(),
                target: source.target.clone(),
                name: to.as_str().to_string(),
                file: source.file.clone(),
                declaration_span: call.span,
                visibility,
                base_visibility: source_now,
                allow_nil: source.allow_nil,
                block,
                arity,
                class_side: source.class_side,
                all: source.all,
            };
            out.retain(|d| !(d.name == aliased.name && d.class_side == aliased.class_side));
            out.push(aliased);
            return false;
        }
        let Some(parsed) = parse_declaration(call) else {
            return true;
        };
        if parsed
            .names
            .iter()
            .any(|name| !valid_delegate_method(name.as_str()))
        {
            let file = super::super::sources::path_of(call.span.file).unwrap_or_default();
            let names = parsed
                .names
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            super::super::survey::record(&crate::ingest::IngestError::Unsupported {
                file,
                message: format!(
                    "delegate forwarder for `{names}` could not be synthesized: invalid method name"
                ),
            });
            return true;
        }
        let generated_names: Vec<_> = parsed
            .names
            .iter()
            .map(|method| generated_name(method.as_str(), &parsed.prefix, parsed.target.as_str()))
            .collect();
        if !matches!(&parsed.prefix, DelegatePrefix::None)
            && generated_names
                .iter()
                .any(|name| !valid_prefixed_method_name(name))
        {
            return true;
        }
        // An unsupported later declaration still replaces an earlier method
        // with the same generated name in Ruby's source order.
        out.retain(|existing| !generated_names.contains(&existing.name));
        let Some(entries) = eligibility.eligible_entries(call, &parsed) else {
            return true;
        };
        out.extend(entries);
        false
    });
    out
}

/// `alias_method :to, :from` of two literal symbols: `(to, from)`.
fn alias_of_forwarder(call: &Expr) -> Option<(Symbol, Symbol)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else { return None };
    let sym = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    };
    match args.as_slice() {
        [to, from] if method.as_str() == "alias_method" => Some((sym(to)?, sym(from)?)),
        _ => None,
    }
}

/// Whether `call` is a `delegate` whose forwarders include one named `name`.
pub(crate) fn declares_forwarder(call: &Expr, name: &str) -> bool {
    parse_declaration(call).is_some_and(|d| d.names.iter().any(|m| generated_name(m.as_str(), &d.prefix, d.target.as_str()) == name))
}

/// Take the forwarder `name` out of `call`, a `delegate` that declares it by a literal name. False when
/// that leaves it nothing to declare.
pub(crate) fn drop_forwarder(call: &mut Expr, name: &Symbol) -> bool {
    let Some(declared) = parse_declaration(call).filter(|_| declares_forwarder(call, name.as_str())) else { return true };
    let ExprNode::Send { args, .. } = &mut *call.node else { return true };
    let literal = |arg: &Expr| match &*arg.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.to_string()),
        _ => None,
    };
    args.retain(|arg| literal(arg).is_none_or(|n| generated_name(&n, &declared.prefix, declared.target.as_str()) != name.as_str()));
    args.iter().any(|arg| !matches!(&*arg.node, ExprNode::Hash { .. }))
}

pub(super) fn declares_query_override(call: &Expr) -> bool {
    parse_declaration(call).is_some_and(|declaration| declaration.names.iter().any(|method| matches!(generated_name(method.as_str(), &declaration.prefix, declaration.target.as_str()).as_str(), "nil?" | "respond_to?")))
}

fn parse_declaration(call: &Expr) -> Option<ParsedDeclaration> {
    let ExprNode::Send {
        recv: None,
        method,
        args,
        ..
    } = &*call.node
    else {
        return None;
    };
    if call.diagnostic().is_some() || method.as_str() != "delegate" {
        return None;
    }

    let mut names = Vec::new();
    let mut target = None;
    let mut prefix = DelegatePrefix::None;
    let mut allow_nil = false;
    let mut private = None;
    let mut has_unsupported_option = false;
    for arg in args {
        match &*arg.node {
            ExprNode::Lit {
                value: Literal::Sym { value },
            } => names.push(value.clone()),
            ExprNode::Hash { entries, .. } => {
                for (key, value) in entries {
                    let ExprNode::Lit {
                        value: Literal::Sym { value: key },
                    } = &*key.node
                    else {
                        has_unsupported_option = true;
                        continue;
                    };
                    match key.as_str() {
                        "to" => match &*value.node {
                            ExprNode::Lit { value: Literal::Sym { value } } => target = Some(value.clone()),
                            // Rails writes `to.to_s` into the forwarder as code: a String is the expression it reads (Devise's `to: "self.class"`).
                            ExprNode::Lit { value: Literal::Str { value } } => target = Some(Symbol::from(value.as_str())),
                            // Rails writes `to.to_s` into the forwarder, so a constant is its own receiver.
                            ExprNode::Const { path } if !path.is_empty() => {
                                let rooted = path[0].as_str().is_empty();
                                let joined = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                                target = Some(Symbol::from(if rooted { format!("::{joined}") } else { joined }));
                            }
                            _ => has_unsupported_option = true,
                        },
                        "prefix" => match &*value.node {
                            ExprNode::Lit {
                                value: Literal::Bool { value: true },
                            } => prefix = DelegatePrefix::Target,
                            ExprNode::Lit {
                                value: Literal::Bool { value: false },
                            } => prefix = DelegatePrefix::None,
                            ExprNode::Lit {
                                value: Literal::Sym { value },
                            } => prefix = DelegatePrefix::Explicit(value.as_str().to_string()),
                            ExprNode::Lit {
                                value: Literal::Str { value },
                            } => prefix = DelegatePrefix::Explicit(value.clone()),
                            _ => has_unsupported_option = true,
                        },
                        // Rails tests respond_to? before returning nil for
                        // allow_nil, so a plain nil guard is equivalent only
                        // for a method nil does not answer
                        // (`eligible_entries`, `NIL_PUBLIC_METHODS`).
                        "allow_nil" => match &*value.node {
                            ExprNode::Lit {
                                value: Literal::Bool { value: false },
                            } => allow_nil = false,
                            ExprNode::Lit {
                                value: Literal::Bool { value: true },
                            } => allow_nil = true,
                            _ => has_unsupported_option = true,
                        },
                        "private" => match &*value.node {
                            ExprNode::Lit {
                                value: Literal::Bool { value },
                            } => private = Some(*value),
                            _ => has_unsupported_option = true,
                        },
                        _ => has_unsupported_option = true,
                    }
                }
            }
            _ => has_unsupported_option = true,
        }
    }
    let target = target?;
    if names.is_empty() || !valid_delegate_target(target.as_str()) {
        return None;
    }
    Some(ParsedDeclaration {
        names,
        target,
        prefix,
        allow_nil,
        private,
        has_unsupported_option,
    })
}

/// `nil.public_methods` in a Rails 8.1.4 process on Ruby 4.0.5
/// (ActiveSupport's core extensions included: `blank?`, `presence`,
/// `try`, …; oracle `nil_public_methods.out`). Re-verify on a Rails or
/// Ruby upgrade.
pub(crate) const NIL_PUBLIC_METHODS: &[&str] = &["!", "!=", "!~", "&", "<=>", "==", "===", "=~", "^", "__id__", "__send__", "acts_like?", "as_json", "blank?", "class", "clone", "deep_dup", "define_singleton_method", "display", "dup", "duplicable?", "enum_for", "eql?", "equal?", "extend", "freeze", "frozen?", "hash", "html_safe?", "in?", "inspect", "instance_eval", "instance_exec", "instance_of?", "instance_values", "instance_variable_defined?", "instance_variable_get", "instance_variable_names", "instance_variable_set", "instance_variables", "is_a?", "itself", "kind_of?", "method", "methods", "nil?", "object_id", "presence", "presence_in", "present?", "private_methods", "protected_methods", "public_method", "public_methods", "public_send", "rationalize", "remove_instance_variable", "respond_to?", "send", "singleton_class", "singleton_method", "singleton_methods", "tap", "then", "to_a", "to_c", "to_d", "to_enum", "to_f", "to_h", "to_i", "to_json", "to_param", "to_query", "to_r", "to_s", "to_yaml", "try", "try!", "with_options", "yield_self", "|"];

fn generated_name(method: &str, prefix: &DelegatePrefix, target: &str) -> String {
    match prefix {
        DelegatePrefix::None => method.to_string(),
        DelegatePrefix::Target => format!("{target}_{method}"),
        DelegatePrefix::Explicit(prefix) => format!("{prefix}_{method}"),
    }
}

pub(super) fn names_called_with_arguments<'a>(
    methods: impl Iterator<Item = &'a MethodDef>,
    additional_method_bodies: &[Expr],
) -> CallsWithArguments {
    names_called_with_arguments_for(methods, MethodReceiver::Instance, additional_method_bodies)
}

pub(super) fn names_called_with_arguments_for<'a>(
    methods: impl Iterator<Item = &'a MethodDef>,
    receiver: MethodReceiver,
    additional_method_bodies: &[Expr],
) -> CallsWithArguments {
    let mut out = CallsWithArguments::default();
    for method in methods.filter(|method| method.receiver == receiver) {
        collect_calls_with_args(&method.body, &mut out);
    }
    for expr in additional_method_bodies {
        collect_calls_with_args(expr, &mut out);
    }
    out
}

fn valid_prefixed_method_name(name: &str) -> bool {
    let base = name
        .strip_suffix('?')
        .or_else(|| name.strip_suffix('!'))
        .or_else(|| name.strip_suffix('='))
        .unwrap_or(name);
    let mut chars = base.chars();
    matches!(chars.next(), Some('_' | 'a'..='z' | 'A'..='Z'))
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

impl DelegateEligibility<'_> {
    /// Whether `target` reads an ivar `initialize` sets to a Hash: its `[]`
    /// takes one key and its `[]=` a key and a value, the arities the
    /// forwarders take. Any other receiver's `[]` may take more.
    fn hash_backed(&self, target: &str) -> bool {
        let ivar = match target.strip_prefix('@') {
            Some(name) => name.to_string(),
            None => {
                let reads_ivar = self.methods.iter().any(|m| {
                    m.receiver == MethodReceiver::Instance
                        && m.name.as_str() == target
                        && matches!(&*m.body.node, ExprNode::Ivar { name } if name.as_str().trim_start_matches('@') == target)
                });
                if !reads_ivar {
                    return false;
                }
                target.to_string()
            }
        };
        fn assigns_hash(e: &Expr, ivar: &str) -> bool {
            if let ExprNode::Assign { target: crate::expr::LValue::Ivar { name }, value } = &*e.node
                && name.as_str().trim_start_matches('@') == ivar
            {
                let path_is = |path: &[Symbol]| {
                    let p: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                    matches!(p.as_slice(), ["Hash"] | ["HashWithIndifferentAccess"] | ["ActiveSupport", "HashWithIndifferentAccess"])
                };
                return match &*value.node {
                    ExprNode::Hash { entries, .. } => entries.is_empty(),
                    ExprNode::Send { recv: Some(r), method, args, block: None, .. } => {
                        method.as_str() == "new" && args.is_empty() && matches!(&*r.node, ExprNode::Const { path } if path_is(path))
                    }
                    _ => false,
                };
            }
            let mut found = false;
            e.node.for_each_child(&mut |c| found = found || assigns_hash(c, ivar));
            found
        }
        self.methods.iter().any(|m| {
            m.receiver == MethodReceiver::Instance && m.name.as_str() == "initialize" && assigns_hash(&m.body, &ivar)
        })
    }
}

fn valid_delegate_target(target: &str) -> bool {
    if is_constant_target(target) {
        return true;
    }
    // Not any expression a String may hold: a chain of reads, which the forwarder's text spells as written.
    if let Some((head, rest)) = target.split_once('.') {
        let head_ok = head == "self" || valid_identifier(head.strip_prefix('@').unwrap_or(head));
        return head_ok && rest.split('.').all(valid_identifier);
    }
    let name = target.strip_prefix('@').unwrap_or(target);
    valid_identifier(name)
}

pub(super) fn is_constant_target(target: &str) -> bool {
    let path = target.strip_prefix("::").unwrap_or(target);
    !path.is_empty()
        && path.split("::").all(|seg| seg.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && valid_identifier(seg))
}

fn valid_delegate_method(name: &str) -> bool {
    matches!(name, "!" | "~" | "+@" | "-@")
        || super::operator_forwarder("", name).is_some()
        || valid_identifier(
            name.strip_suffix('?')
                .or_else(|| name.strip_suffix('!'))
                .or_else(|| name.strip_suffix('='))
                .unwrap_or(name),
        )
}

fn synthesized_arity(method: &str) -> usize {
    if let Some((params, _)) = super::operator_forwarder("", method) {
        return params.split(", ").count();
    }
    usize::from(method.ends_with('='))
}

fn valid_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('_' | 'a'..='z' | 'A'..='Z'))
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn collect_calls_with_args(expr: &Expr, out: &mut CallsWithArguments) {
    expr.node
        .for_each_child(&mut |child| collect_calls_with_args(child, out));
    let ExprNode::Send {
        recv,
        method,
        args,
        block,
        ..
    } = &*expr.node
    else {
        return;
    };
    let instance_call = recv
        .as_ref()
        .is_none_or(|recv| matches!(&*recv.node, ExprNode::SelfRef));
    if instance_call && (!args.is_empty() || block.is_some()) {
        let calls = out.entry(method.as_str().to_string()).or_default();
        calls.positional_arities.insert(args.len());
        calls.has_block |= block.is_some();
        // Nor a splat of either kind, whose count the call does not show.
        calls.keywords |= args.iter().any(|a| matches!(&*a.node, ExprNode::Hash { kwargs: true, .. } | ExprNode::KeywordSplat { .. } | ExprNode::Splat { .. }));
    } else if instance_call {
        // A call without arguments too, so one name called both ways is no fixed arity.
        out.entry(method.as_str().to_string()).or_default().positional_arities.insert(0);
    }
}
