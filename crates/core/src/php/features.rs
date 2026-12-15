//! LSP-like feature implementations on top of the PHP index.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use lsp_types::{
    CodeAction, CodeActionKind, CompletionItem, CompletionItemKind, Diagnostic, DocumentSymbol,
    Documentation, Hover, HoverContents, Location, MarkupContent, MarkupKind, ParameterInformation,
    ParameterLabel, Position, Range, SignatureHelp, SignatureInformation, SymbolInformation,
    SymbolKind, TextEdit, WorkspaceEdit,
};

use crate::php::builtins;
use crate::php::index::{OccItem, ProjectIndex};
use crate::php::line::{
    LineIndex, pos_cmp, position_in_range, position_in_range_strict, ranges_overlap,
};
use crate::php::model::*;
use crate::php::resolve::{
    FoundMember, ResolvedType, Substitution, collect_members, infer_variable, last_segment,
    lookup_member, resolve_expr_type, resolve_member_type, resolve_type_expr,
};
use crate::php::{EngineState, Target, path_to_uri};

// ----------------------------------------------------------------------
// Generic helpers
// ----------------------------------------------------------------------

fn uri_for(path: &Path) -> lsp_types::Uri {
    path_to_uri(path)
}

fn location(path: &Path, range: Range) -> Location {
    Location {
        uri: uri_for(path),
        range,
    }
}

fn doc_string(doc: &PhpDoc) -> String {
    doc.hover_markdown()
}

fn type_display(
    index: &ProjectIndex,
    path: &Path,
    ns_block: usize,
    class_fqn: Option<&str>,
    parent_fqn: Option<&str>,
    subst: &Substitution,
    raw: &str,
) -> String {
    let Some(file) = index.get(path) else {
        return raw.to_string();
    };
    resolve_type_expr(
        index,
        file,
        &TypeExpr::parse(raw),
        ns_block,
        class_fqn,
        parent_fqn,
        subst,
    )
    .display
}

fn render_params(
    index: &ProjectIndex,
    path: &Path,
    ns_block: usize,
    class_fqn: Option<&str>,
    parent_fqn: Option<&str>,
    subst: &Substitution,
    params: &[Param],
    doc: &PhpDoc,
) -> (Vec<String>, Vec<Option<String>>) {
    let mut labels = Vec::new();
    let mut docs = Vec::new();
    for param in params {
        let mut label = String::new();
        if let Some(raw) = param.display_type() {
            let display = type_display(index, path, ns_block, class_fqn, parent_fqn, subst, raw);
            if !display.is_empty() {
                label.push_str(&display);
                label.push(' ');
            }
        }
        if param.by_ref {
            label.push('&');
        }
        if param.variadic {
            label.push_str("...");
        }
        label.push('$');
        label.push_str(&param.name);
        if let Some(default) = &param.default {
            label.push_str(" = ");
            label.push_str(default);
        }
        let description = param.doc_description.clone().or_else(|| {
            doc.param_doc(&param.name)
                .map(|p| p.description.clone())
                .filter(|d| !d.is_empty())
        });
        labels.push(label);
        docs.push(description);
    }
    (labels, docs)
}

fn function_signature(index: &ProjectIndex, path: &Path, function: &FunctionDecl) -> String {
    let (params, _) = render_params(
        index,
        path,
        function.namespace_block,
        None,
        None,
        &HashMap::new(),
        &function.params,
        &function.doc,
    );
    let mut sig = format!("function {}({})", function.name, params.join(", "));
    if let Some(raw) = function.return_type_raw() {
        let display = type_display(
            index,
            path,
            function.namespace_block,
            None,
            None,
            &HashMap::new(),
            raw,
        );
        if !display.is_empty() {
            sig.push_str(": ");
            sig.push_str(&display);
        }
    }
    sig
}

fn member_signature(index: &ProjectIndex, found: &FoundMember) -> String {
    let member = &found.member;
    let parent = found.owner_type.parents.first().map(|s| s.as_str());
    match member.kind {
        MemberKind::Method => {
            let (params, _) = render_params(
                index,
                &found.owner_path,
                member.namespace_block,
                Some(&member.class_fqn),
                parent,
                &found.subst,
                &member.params,
                &member.doc,
            );
            let mut sig = String::new();
            if let Some(vis) = &member.visibility {
                sig.push_str(vis);
                sig.push(' ');
            }
            if member.static_modifier {
                sig.push_str("static ");
            }
            if member.abstract_modifier {
                sig.push_str("abstract ");
            }
            sig.push_str("function ");
            sig.push_str(&member.name);
            sig.push('(');
            sig.push_str(&params.join(", "));
            sig.push(')');
            if let Some(raw) = member.return_type_raw() {
                let display = type_display(
                    index,
                    &found.owner_path,
                    member.namespace_block,
                    Some(&member.class_fqn),
                    parent,
                    &found.subst,
                    raw,
                );
                if !display.is_empty() {
                    sig.push_str(": ");
                    sig.push_str(&display);
                }
            }
            sig
        }
        MemberKind::Property => {
            let mut sig = String::new();
            if let Some(vis) = &member.visibility {
                sig.push_str(vis);
                sig.push(' ');
            }
            if member.static_modifier {
                sig.push_str("static ");
            }
            if let Some(raw) = member.type_doc.as_deref().or(member.type_native.as_deref()) {
                let display = type_display(
                    index,
                    &found.owner_path,
                    member.namespace_block,
                    Some(&member.class_fqn),
                    parent,
                    &found.subst,
                    raw,
                );
                if !display.is_empty() {
                    sig.push_str(&display);
                    sig.push(' ');
                }
            }
            sig.push('$');
            sig.push_str(&member.name);
            sig
        }
        MemberKind::Constant => {
            let mut sig = String::new();
            if let Some(vis) = &member.visibility {
                sig.push_str(vis);
                sig.push(' ');
            }
            sig.push_str("const ");
            sig.push_str(&member.name);
            if let Some(raw) = member.type_doc.as_deref().or(member.type_native.as_deref()) {
                let display = type_display(
                    index,
                    &found.owner_path,
                    member.namespace_block,
                    Some(&member.class_fqn),
                    parent,
                    &found.subst,
                    raw,
                );
                if !display.is_empty() {
                    sig.push_str(": ");
                    sig.push_str(&display);
                }
            }
            if let Some(value) = &member.value {
                sig.push_str(" = ");
                sig.push_str(value);
            }
            sig
        }
        MemberKind::EnumCase => {
            let mut sig = format!("case {}", member.name);
            if let Some(value) = &member.value {
                sig.push_str(" = ");
                sig.push_str(value);
            }
            sig
        }
    }
}

fn make_hover(signature: &str, description: &str, source: Option<String>) -> Hover {
    let mut value = format!("```php\n{}\n```", signature);
    if !description.trim().is_empty() {
        value.push_str("\n\n");
        value.push_str(description.trim());
    }
    if let Some(source) = source {
        value.push_str("\n\nSource: `");
        value.push_str(&source);
        value.push('`');
    }
    Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: None,
    }
}

fn source_of(path: &Path, range: Range) -> String {
    format!("{}:{}", path.display(), range.start.line + 1)
}

fn completion_item(
    label: String,
    kind: CompletionItemKind,
    detail: Option<String>,
    documentation: Option<String>,
    sort_text: String,
) -> CompletionItem {
    CompletionItem {
        label,
        kind: Some(kind),
        detail,
        documentation: documentation
            .filter(|text| !text.is_empty())
            .map(Documentation::String),
        sort_text: Some(sort_text),
        filter_text: None,
        insert_text: None,
        ..CompletionItem::default()
    }
}

fn matches_prefix(name: &str, prefix: &str, case_sensitive: bool) -> bool {
    if prefix.is_empty() {
        return true;
    }
    if case_sensitive {
        name.starts_with(prefix)
    } else {
        name.to_ascii_lowercase()
            .starts_with(&prefix.to_ascii_lowercase())
    }
}

fn membership_kind(kind: &MemberKind) -> CompletionItemKind {
    match kind {
        MemberKind::Method => CompletionItemKind::METHOD,
        MemberKind::Property => CompletionItemKind::PROPERTY,
        MemberKind::Constant => CompletionItemKind::CONSTANT,
        MemberKind::EnumCase => CompletionItemKind::ENUM_MEMBER,
    }
}

fn symbol_kind_for_type(kind: &TypeKind) -> SymbolKind {
    match kind {
        TypeKind::Class => SymbolKind::CLASS,
        TypeKind::Interface => SymbolKind::INTERFACE,
        TypeKind::Trait => SymbolKind::OBJECT,
        TypeKind::Enum => SymbolKind::ENUM,
    }
}

fn member_symbol_kind(kind: &MemberKind, name: &str) -> SymbolKind {
    match kind {
        MemberKind::Method => {
            if name.eq_ignore_ascii_case("__construct") {
                SymbolKind::CONSTRUCTOR
            } else {
                SymbolKind::METHOD
            }
        }
        MemberKind::Property => SymbolKind::PROPERTY,
        MemberKind::Constant => SymbolKind::CONSTANT,
        MemberKind::EnumCase => SymbolKind::ENUM_MEMBER,
    }
}

// ----------------------------------------------------------------------
// Symbol at position
// ----------------------------------------------------------------------

#[allow(dead_code)]
enum TargetSymbol {
    Type {
        fqn: String,
        name: String,
        decl: Option<(PathBuf, TypeDecl)>,
        range: Range,
    },
    Member {
        kind: MemberKind,
        name: String,
        class_fqn: String,
        found: Option<FoundMember>,
        range: Range,
    },
    Function {
        fqn: String,
        name: String,
        decl: Option<(PathBuf, FunctionDecl)>,
        range: Range,
    },
    Constant {
        fqn: String,
        name: String,
        decl: Option<(PathBuf, ConstDecl)>,
        range: Range,
    },
    Variable {
        name: String,
        scope_id: u32,
        declaration: bool,
        range: Range,
    },
    This {
        class_fqn: Option<String>,
        range: Range,
    },
    BuiltinType {
        class: &'static builtins::BuiltinClass,
        range: Range,
    },
    BuiltinFunction {
        function: &'static builtins::BuiltinFunction,
        range: Range,
    },
    BuiltinConstant {
        name: String,
        ty: String,
        doc: String,
        range: Range,
    },
    BuiltinMethod {
        class: String,
        function: &'static builtins::BuiltinFunction,
        range: Range,
    },
}

impl TargetSymbol {
    fn range(&self) -> Range {
        match self {
            TargetSymbol::Type { range, .. }
            | TargetSymbol::Member { range, .. }
            | TargetSymbol::Function { range, .. }
            | TargetSymbol::Constant { range, .. }
            | TargetSymbol::Variable { range, .. }
            | TargetSymbol::This { range, .. }
            | TargetSymbol::BuiltinType { range, .. }
            | TargetSymbol::BuiltinFunction { range, .. }
            | TargetSymbol::BuiltinConstant { range, .. }
            | TargetSymbol::BuiltinMethod { range, .. } => *range,
        }
    }
}

fn ref_hit(r: &Ref, position: Position) -> bool {
    if position_in_range(position, r.range) {
        return true;
    }
    if matches!(r.kind, RefKind::Variable { .. } | RefKind::This { .. }) {
        return position.line == r.range.start.line
            && r.range.start.character > 0
            && position.character.saturating_add(1) == r.range.start.character;
    }
    false
}

fn resolve_function_candidates(
    index: &ProjectIndex,
    candidates: &[String],
) -> Option<(String, PathBuf, FunctionDecl)> {
    for candidate in candidates {
        if let Some((path, function)) = index.find_function(candidate) {
            return Some((function.fqn.clone(), path, function));
        }
    }
    None
}

fn resolve_constant_candidates(
    index: &ProjectIndex,
    candidates: &[String],
) -> Option<(String, PathBuf, ConstDecl)> {
    for candidate in candidates {
        if let Some((path, constant)) = index.find_constant(candidate) {
            return Some((constant.fqn.clone(), path, constant));
        }
    }
    None
}

fn member_found_for_receiver(
    index: &ProjectIndex,
    file: &FileAnalysis,
    receiver: &ExprRef,
    name: &str,
    expected: &[MemberKind],
    static_only: bool,
    at: Position,
) -> Option<(String, Option<FoundMember>)> {
    let receiver_type = resolve_expr_type(index, file, receiver, at, 0)?;
    let class = receiver_type.class_fqn.clone()?;
    let subst = index
        .find_type(&class)
        .map(|(_, ty)| crate::php::resolve::substitution_for_receiver(index, &receiver_type, &ty))
        .unwrap_or_default();
    let found = lookup_member(index, &class, name, expected, static_only, subst);
    Some((class, found))
}

fn found_for_member_reference(
    index: &ProjectIndex,
    analysis: &FileAnalysis,
    reference: &Ref,
) -> Option<FoundMember> {
    match &reference.kind {
        RefKind::Method { name, receiver } => member_found_for_receiver(
            index,
            analysis,
            receiver,
            name,
            &[MemberKind::Method],
            false,
            reference.range.start,
        )
        .and_then(|(_, found)| found),
        RefKind::Property { name, receiver } => member_found_for_receiver(
            index,
            analysis,
            receiver,
            name,
            &[MemberKind::Property],
            false,
            reference.range.start,
        )
        .and_then(|(_, found)| found),
        RefKind::StaticMethod { name, class } => lookup_member(
            index,
            class,
            name,
            &[MemberKind::Method],
            true,
            HashMap::new(),
        )
        .or_else(|| {
            lookup_member(
                index,
                class,
                name,
                &[MemberKind::Method],
                false,
                HashMap::new(),
            )
        }),
        RefKind::StaticProperty { name, class } => lookup_member(
            index,
            class,
            name,
            &[MemberKind::Property],
            true,
            HashMap::new(),
        )
        .or_else(|| {
            lookup_member(
                index,
                class,
                name,
                &[MemberKind::Property],
                false,
                HashMap::new(),
            )
        }),
        RefKind::ClassConstant { name, class } => lookup_member(
            index,
            class,
            name,
            &[MemberKind::Constant, MemberKind::EnumCase],
            false,
            HashMap::new(),
        ),
        _ => None,
    }
}

fn member_ref_matches_kind_and_name(
    reference: &Ref,
    target_kind: &MemberKind,
    target_name: &str,
) -> bool {
    match (&reference.kind, target_kind) {
        (RefKind::Method { name, .. }, MemberKind::Method)
        | (RefKind::StaticMethod { name, .. }, MemberKind::Method) => {
            name.eq_ignore_ascii_case(target_name)
        }
        (RefKind::Property { name, .. }, MemberKind::Property)
        | (RefKind::StaticProperty { name, .. }, MemberKind::Property) => name == target_name,
        (RefKind::ClassConstant { name, .. }, MemberKind::Constant | MemberKind::EnumCase) => {
            name == target_name
        }
        _ => false,
    }
}

fn symbol_at(
    index: &ProjectIndex,
    path: &Path,
    file: &FileAnalysis,
    position: Position,
) -> Option<TargetSymbol> {
    // Declarations first.
    for ty in &file.types {
        if position_in_range(position, ty.name_range) {
            return Some(TargetSymbol::Type {
                fqn: ty.fqn.clone(),
                name: ty.name.clone(),
                decl: Some((path.to_path_buf(), ty.clone())),
                range: ty.name_range,
            });
        }
        for member in &ty.members {
            if !member.is_virtual && position_in_range(position, member.name_range) {
                let found = FoundMember {
                    member: member.clone(),
                    owner_fqn: ty.fqn.clone(),
                    owner_path: path.to_path_buf(),
                    owner_type: ty.clone(),
                    subst: HashMap::new(),
                };
                return Some(TargetSymbol::Member {
                    kind: member.kind.clone(),
                    name: member.name.clone(),
                    class_fqn: ty.fqn.clone(),
                    found: Some(found),
                    range: member.name_range,
                });
            }
        }
    }
    for function in &file.functions {
        if position_in_range(position, function.name_range) {
            return Some(TargetSymbol::Function {
                fqn: function.fqn.clone(),
                name: function.name.clone(),
                decl: Some((path.to_path_buf(), function.clone())),
                range: function.name_range,
            });
        }
    }
    for constant in &file.constants {
        if position_in_range(position, constant.name_range) {
            return Some(TargetSymbol::Constant {
                fqn: constant.fqn.clone(),
                name: constant.name.clone(),
                decl: Some((path.to_path_buf(), constant.clone())),
                range: constant.name_range,
            });
        }
    }
    // References.
    for reference in &file.refs {
        if !ref_hit(reference, position) {
            continue;
        }
        let range = reference.range;
        match &reference.kind {
            RefKind::Class { fqn, .. } => {
                if let Some((decl_path, decl)) = index
                    .find_types(fqn)
                    .into_iter()
                    .next()
                    .map(|(p, t)| (p, t))
                {
                    return Some(TargetSymbol::Type {
                        fqn: decl.fqn.clone(),
                        name: decl.name.clone(),
                        decl: Some((decl_path, decl)),
                        range,
                    });
                }
                if let Some(class) = builtins::lookup_class(last_segment(fqn)) {
                    return Some(TargetSymbol::BuiltinType { class, range });
                }
                return Some(TargetSymbol::Type {
                    fqn: fqn.clone(),
                    name: last_segment(fqn).to_string(),
                    decl: None,
                    range,
                });
            }
            RefKind::Function { name, candidates } => {
                if let Some((fqn, decl_path, decl)) = resolve_function_candidates(index, candidates)
                {
                    return Some(TargetSymbol::Function {
                        fqn,
                        name: decl.name.clone(),
                        decl: Some((decl_path, decl)),
                        range,
                    });
                }
                let lookup_name = candidates
                    .last()
                    .map(|candidate| last_segment(candidate))
                    .unwrap_or(name);
                if let Some(function) = builtins::lookup_function(lookup_name) {
                    return Some(TargetSymbol::BuiltinFunction { function, range });
                }
                return Some(TargetSymbol::Function {
                    fqn: candidates.first().cloned().unwrap_or_else(|| name.clone()),
                    name: name.clone(),
                    decl: None,
                    range,
                });
            }
            RefKind::Method { name, receiver } => {
                if let Some((class, found)) = member_found_for_receiver(
                    index,
                    file,
                    receiver,
                    name,
                    &[MemberKind::Method],
                    false,
                    reference.range.start,
                ) {
                    if found.is_some() {
                        return Some(TargetSymbol::Member {
                            kind: MemberKind::Method,
                            name: name.clone(),
                            class_fqn: class,
                            found,
                            range,
                        });
                    }
                    if let Some(function) = builtins::lookup_method(last_segment(&class), name) {
                        return Some(TargetSymbol::BuiltinMethod {
                            class,
                            function,
                            range,
                        });
                    }
                    return Some(TargetSymbol::Member {
                        kind: MemberKind::Method,
                        name: name.clone(),
                        class_fqn: class,
                        found: None,
                        range,
                    });
                }
                return Some(TargetSymbol::Member {
                    kind: MemberKind::Method,
                    name: name.clone(),
                    class_fqn: String::new(),
                    found: None,
                    range,
                });
            }
            RefKind::Property { name, receiver } => {
                if let Some((class, found)) = member_found_for_receiver(
                    index,
                    file,
                    receiver,
                    name,
                    &[MemberKind::Property],
                    false,
                    reference.range.start,
                ) {
                    return Some(TargetSymbol::Member {
                        kind: MemberKind::Property,
                        name: name.clone(),
                        class_fqn: class,
                        found,
                        range,
                    });
                }
                return Some(TargetSymbol::Member {
                    kind: MemberKind::Property,
                    name: name.clone(),
                    class_fqn: String::new(),
                    found: None,
                    range,
                });
            }
            RefKind::StaticMethod { name, class } => {
                let found = lookup_member(
                    index,
                    class,
                    name,
                    &[MemberKind::Method],
                    true,
                    HashMap::new(),
                )
                .or_else(|| {
                    lookup_member(
                        index,
                        class,
                        name,
                        &[MemberKind::Method],
                        false,
                        HashMap::new(),
                    )
                });
                if found.is_some() {
                    return Some(TargetSymbol::Member {
                        kind: MemberKind::Method,
                        name: name.clone(),
                        class_fqn: class.clone(),
                        found,
                        range,
                    });
                }
                if let Some(function) = builtins::lookup_method(last_segment(class), name) {
                    return Some(TargetSymbol::BuiltinMethod {
                        class: class.clone(),
                        function,
                        range,
                    });
                }
                return Some(TargetSymbol::Member {
                    kind: MemberKind::Method,
                    name: name.clone(),
                    class_fqn: class.clone(),
                    found: None,
                    range,
                });
            }
            RefKind::StaticProperty { name, class } => {
                let found = lookup_member(
                    index,
                    class,
                    name,
                    &[MemberKind::Property],
                    true,
                    HashMap::new(),
                )
                .or_else(|| {
                    lookup_member(
                        index,
                        class,
                        name,
                        &[MemberKind::Property],
                        false,
                        HashMap::new(),
                    )
                });
                return Some(TargetSymbol::Member {
                    kind: MemberKind::Property,
                    name: name.clone(),
                    class_fqn: class.clone(),
                    found,
                    range,
                });
            }
            RefKind::ClassConstant { name, class } => {
                let found = lookup_member(
                    index,
                    class,
                    name,
                    &[MemberKind::Constant, MemberKind::EnumCase],
                    false,
                    HashMap::new(),
                );
                if found.is_some() {
                    return Some(TargetSymbol::Member {
                        kind: MemberKind::Constant,
                        name: name.clone(),
                        class_fqn: class.clone(),
                        found,
                        range,
                    });
                }
                if let Some(builtin_class) = builtins::lookup_class(last_segment(class)) {
                    if let Some((const_name, ty)) = builtin_class
                        .constants
                        .iter()
                        .find(|(const_name, _)| *const_name == name)
                    {
                        return Some(TargetSymbol::BuiltinConstant {
                            name: format!("{}::{}", class, const_name),
                            ty: ty.to_string(),
                            doc: String::new(),
                            range,
                        });
                    }
                }
                return Some(TargetSymbol::Member {
                    kind: MemberKind::Constant,
                    name: name.clone(),
                    class_fqn: class.clone(),
                    found: None,
                    range,
                });
            }
            RefKind::Constant { name, candidates } => {
                if let Some((fqn, decl_path, decl)) = resolve_constant_candidates(index, candidates)
                {
                    return Some(TargetSymbol::Constant {
                        fqn,
                        name: decl.name.clone(),
                        decl: Some((decl_path, decl)),
                        range,
                    });
                }
                let lookup_name = candidates
                    .last()
                    .map(|candidate| last_segment(candidate))
                    .unwrap_or(name);
                if let Some((ty, doc)) = builtins::lookup_constant(lookup_name) {
                    return Some(TargetSymbol::BuiltinConstant {
                        name: name.clone(),
                        ty: ty.to_string(),
                        doc: doc.to_string(),
                        range,
                    });
                }
                return Some(TargetSymbol::Constant {
                    fqn: candidates.first().cloned().unwrap_or_else(|| name.clone()),
                    name: name.clone(),
                    decl: None,
                    range,
                });
            }
            RefKind::Variable {
                name,
                scope_id,
                declaration,
            } => {
                return Some(TargetSymbol::Variable {
                    name: name.clone(),
                    scope_id: *scope_id,
                    declaration: *declaration,
                    range,
                });
            }
            RefKind::This { scope_id } => {
                let class_fqn = file
                    .scope_by_id(*scope_id)
                    .and_then(|scope| scope.class_fqn.clone());
                return Some(TargetSymbol::This { class_fqn, range });
            }
        }
    }
    None
}

// ----------------------------------------------------------------------
// Completion
// ----------------------------------------------------------------------

enum CompletionContext {
    Variables { prefix: String },
    Member { receiver: ExprRef, prefix: String },
    Static { class_fqn: String, prefix: String },
    General { prefix: String, types_only: bool },
}

fn is_ident_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || (ch as u32) >= 0x80
}

fn is_valid_ident(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        None => false,
        Some(ch) if ch.is_alphabetic() || ch == '_' || (ch as u32) >= 0x80 => {
            chars.all(is_ident_char)
        }
        _ => false,
    }
}

fn receiver_text_before(text: &str) -> &str {
    let trimmed = text.trim_end();
    let mut idx = trimmed.len();
    let mut depth = 0i32;
    while idx > 0 {
        let ch = trimmed[..idx].chars().next_back().unwrap();
        let start = idx - ch.len_utf8();
        match ch {
            ')' | ']' | '}' => {
                depth += 1;
                idx = start;
            }
            '(' | '[' | '{' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                idx = start;
            }
            c if depth == 0
                && (c.is_whitespace()
                    || matches!(
                        c,
                        ';' | '=' | ',' | '|' | '&' | '+' | '*' | '/' | '%' | '!' | '<' | '?' | '.'
                    )) =>
            {
                break;
            }
            _ => idx = start,
        }
    }
    let mut start = idx;
    let before = trimmed[..start].trim_end();
    if before.ends_with("new") {
        let new_start = before.len() - 3;
        let boundary_ok = new_start == 0
            || !before[..new_start]
                .chars()
                .next_back()
                .is_some_and(is_ident_char);
        if boundary_ok {
            start = new_start;
        }
    }
    &trimmed[start..]
}

fn receiver_from_text(
    file: &FileAnalysis,
    receiver_text: &str,
    position: Position,
    scope_id: u32,
    ns_block: usize,
) -> Option<ExprRef> {
    let text = receiver_text.trim();
    if text.is_empty() {
        return None;
    }
    if text.starts_with('(') && text.ends_with(')') {
        let bytes = text.as_bytes();
        let mut depth = 0i32;
        let mut closes_at_end = false;
        for (idx, byte) in bytes.iter().enumerate() {
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        closes_at_end = idx == bytes.len() - 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        if closes_at_end {
            return receiver_from_text(
                file,
                &text[1..text.len() - 1],
                position,
                scope_id,
                ns_block,
            );
        }
    }
    if text == "$this" {
        return Some(ExprRef::This { scope_id });
    }
    if let Some(rest) = text.strip_prefix('$') {
        if is_valid_ident(rest) {
            return Some(ExprRef::Variable {
                name: rest.to_string(),
                scope_id,
            });
        }
    }
    if let Some(rest) = text.strip_prefix("new ") {
        let class_name = rest
            .trim_start()
            .split(|c: char| c == '(' || c.is_whitespace())
            .next()?;
        if !class_name.is_empty() {
            let class = resolve_class_text_for_completion(file, ns_block, class_name);
            return Some(ExprRef::New { class });
        }
    }
    if text.ends_with(')') {
        let bytes = text.as_bytes();
        let mut depth = 0i32;
        let mut open = None;
        let mut idx = bytes.len();
        while idx > 0 {
            idx -= 1;
            match bytes[idx] {
                b')' => depth += 1,
                b'(' => {
                    depth -= 1;
                    if depth == 0 {
                        open = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(open) = open {
            let callee = text[..open].trim_end();
            if let Some((prefix, method)) = split_last_member(callee) {
                if is_valid_ident(method) {
                    let receiver = receiver_from_text(file, prefix, position, scope_id, ns_block)?;
                    return Some(ExprRef::MethodCall {
                        receiver: Box::new(receiver),
                        method: method.to_string(),
                    });
                }
            }
            if let Some(pos) = callee.rfind("::") {
                let class_text = callee[..pos].trim();
                let method = callee[pos + 2..].trim();
                if is_valid_ident(method) && !class_text.is_empty() {
                    let class = class_scope_fqn_at(file, ns_block, position, scope_id, class_text)?;
                    return Some(ExprRef::StaticMethodCall {
                        class,
                        method: method.to_string(),
                    });
                }
            }
            if is_valid_ident(callee)
                || (callee.contains('\\')
                    && callee.chars().all(|ch| is_ident_char(ch) || ch == '\\'))
            {
                let candidates = resolve_function_candidates_for_file(file, ns_block, callee);
                return Some(ExprRef::FunctionCall {
                    name: last_segment(callee).to_string(),
                    candidates,
                });
            }
        }
    }
    if let Some((prefix, member)) = split_last_member(text) {
        if is_valid_ident(member) {
            let receiver = receiver_from_text(file, prefix, position, scope_id, ns_block)?;
            return Some(ExprRef::PropertyAccess {
                receiver: Box::new(receiver),
                property: member.to_string(),
            });
        }
    }
    None
}

fn split_last_member(text: &str) -> Option<(&str, &str)> {
    let mut depth = 0i32;
    let bytes = text.as_bytes();
    let mut idx = bytes.len();
    while idx > 0 {
        idx -= 1;
        match bytes[idx] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' => depth -= 1,
            b'>' if depth == 0 && idx > 0 && bytes[idx - 1] == b'-' => {
                return Some((&text[..idx - 1], &text[idx + 1..]));
            }
            _ => {}
        }
    }
    None
}

fn resolve_class_text_for_completion(file: &FileAnalysis, ns_block: usize, raw: &str) -> String {
    crate::php::resolve::resolve_class_name_in_file(file, ns_block, raw.trim())
}

fn class_scope_fqn_at(
    file: &FileAnalysis,
    ns_block: usize,
    position: Position,
    scope_id: u32,
    text: &str,
) -> Option<String> {
    let raw = text.trim();
    if raw.eq_ignore_ascii_case("self") || raw.eq_ignore_ascii_case("static") {
        return file
            .scope_by_id(scope_id)
            .and_then(|scope| scope.class_fqn.clone())
            .or_else(|| file.class_at(position).map(|ty| ty.fqn.clone()));
    }
    if raw.eq_ignore_ascii_case("parent") {
        return file
            .scope_by_id(scope_id)
            .and_then(|scope| scope.parent_fqn.clone())
            .or_else(|| {
                file.class_at(position)
                    .and_then(|ty| ty.parents.first().cloned())
            });
    }
    Some(resolve_class_text_for_completion(file, ns_block, raw))
}

fn detect_completion_context(
    file: &FileAnalysis,
    text: &str,
    line_index: &LineIndex,
    position: Position,
) -> CompletionContext {
    let offset = line_index.position_to_offset(text, position);
    let mut start = offset;
    while start > 0 {
        let ch = text[..start].chars().next_back();
        match ch {
            Some(ch) if is_ident_char(ch) => {
                start -= ch.len_utf8();
            }
            _ => break,
        }
    }
    let prefix = text[start..offset].to_string();
    let before = &text[..start];
    let trimmed_before = before.trim_end();
    let scope_id = file.scope_at(position);
    let ns_block = file.namespace_block_at(position);
    if let Some(stripped) = trimmed_before
        .strip_suffix("?->")
        .or_else(|| trimmed_before.strip_suffix("->"))
    {
        let receiver_text = receiver_text_before(stripped);
        if let Some(receiver) =
            receiver_from_text(file, receiver_text, position, scope_id, ns_block)
        {
            return CompletionContext::Member { receiver, prefix };
        }
    }
    if let Some(stripped) = trimmed_before.strip_suffix("::") {
        let class_text = receiver_text_before(stripped);
        if let Some(class_fqn) = class_scope_fqn_at(file, ns_block, position, scope_id, class_text)
        {
            return CompletionContext::Static { class_fqn, prefix };
        }
    }
    if before.ends_with('$') {
        return CompletionContext::Variables { prefix };
    }
    let lower_before = trimmed_before.to_ascii_lowercase();
    let types_only = ["new", "extends", "implements", "instanceof"]
        .iter()
        .any(|keyword| {
            lower_before.ends_with(keyword)
                && (lower_before.len() == keyword.len()
                    || !is_ident_char(
                        lower_before[..lower_before.len() - keyword.len()]
                            .chars()
                            .next_back()
                            .unwrap_or(' '),
                    ))
        });
    CompletionContext::General { prefix, types_only }
}

pub(crate) fn completion(
    state: &mut EngineState,
    target: Target,
    _path: &Path,
    position: Position,
    _trigger: Option<&str>,
) -> Vec<CompletionItem> {
    state.index.ensure_lookup();
    state.preload_file_symbols(&target.analysis);
    let file = &target.analysis;
    let context = detect_completion_context(file, &target.text, &target.line, position);
    let mut items = Vec::new();
    match context {
        CompletionContext::Variables { prefix } => {
            let scope_id = file.scope_at(position);
            let Some(scope) = file.scope_by_id(scope_id).cloned() else {
                return Vec::new();
            };
            let mut names: BTreeMap<String, Option<ResolvedType>> = BTreeMap::new();
            for param in &scope.params {
                names.entry(param.name.clone()).or_insert(None);
            }
            for assignment in &file.assignments {
                if assignment.scope_id == scope_id
                    && pos_cmp(assignment.position, position) != std::cmp::Ordering::Greater
                {
                    names.entry(assignment.name.clone()).or_insert(None);
                }
            }
            if scope.class_fqn.is_some() {
                names.insert("this".to_string(), None);
            }
            for superglobal in [
                "_GET", "_POST", "_SERVER", "_SESSION", "_COOKIE", "_FILES", "_ENV", "_REQUEST",
                "GLOBALS",
            ] {
                names.entry(superglobal.to_string()).or_insert(None);
            }
            for (name, _) in names {
                if !matches_prefix(&name, &prefix, true) {
                    continue;
                }
                let inferred = infer_variable(&state.index, file, scope_id, &name, position);
                let detail = if name == "this" {
                    scope.class_fqn.clone()
                } else {
                    inferred.map(|ty| ty.display)
                };
                items.push(completion_item(
                    format!("${name}"),
                    CompletionItemKind::VARIABLE,
                    detail,
                    None,
                    format!("0_{}", name.to_ascii_lowercase()),
                ));
            }
        }
        CompletionContext::Member { receiver, prefix } => {
            if let Some(receiver_type) =
                resolve_expr_type(&state.index, file, &receiver, position, 0)
            {
                let mut classes = Vec::new();
                if let Some(class) = receiver_type.class_fqn.clone() {
                    classes.push(class);
                }
                for alt in &receiver_type.alternatives {
                    if !classes.iter().any(|c| c.eq_ignore_ascii_case(alt)) {
                        classes.push(alt.clone());
                    }
                }
                let mut seen: HashSet<String> = HashSet::new();
                for class in classes {
                    let subst = state
                        .index
                        .find_type(&class)
                        .map(|(_, ty)| {
                            crate::php::resolve::substitution_for_receiver(
                                &state.index,
                                &receiver_type,
                                &ty,
                            )
                        })
                        .unwrap_or_default();
                    let members = collect_members(&state.index, &class, subst);
                    for found in members {
                        if !matches!(found.member.kind, MemberKind::Method | MemberKind::Property) {
                            continue;
                        }
                        if found.member.kind == MemberKind::Method
                            && found.member.name.eq_ignore_ascii_case("__construct")
                        {
                            continue;
                        }
                        if !matches_prefix(&found.member.name, &prefix, false) {
                            continue;
                        }
                        let key = format!(
                            "{:?}:{}",
                            found.member.kind,
                            found.member.name.to_ascii_lowercase()
                        );
                        if !seen.insert(key) {
                            continue;
                        }
                        let detail = match found.member.kind {
                            MemberKind::Method => Some(member_signature(&state.index, &found)),
                            MemberKind::Property => resolve_member_type(&state.index, &found)
                                .map(|ty| ty.display)
                                .or_else(|| found.member.type_native.clone()),
                            _ => None,
                        };
                        let kind = membership_kind(&found.member.kind);
                        let doc = doc_string(&found.member.doc);
                        items.push(completion_item(
                            found.member.name.clone(),
                            kind,
                            detail,
                            Some(doc),
                            format!("1_{}", found.member.name.to_ascii_lowercase()),
                        ));
                    }
                    if let Some(builtin_class) = builtins::lookup_class(last_segment(&class)) {
                        for method in builtin_class.methods {
                            if method.name == "__construct"
                                || !matches_prefix(method.name, &prefix, false)
                            {
                                continue;
                            }
                            let key = format!("method:{}", method.name.to_ascii_lowercase());
                            if !seen.insert(key) {
                                continue;
                            }
                            items.push(completion_item(
                                method.name.to_string(),
                                CompletionItemKind::METHOD,
                                Some(method.signature()),
                                Some(method.doc.to_string()),
                                format!("2_{}", method.name.to_ascii_lowercase()),
                            ));
                        }
                    }
                }
            }
        }
        CompletionContext::Static { class_fqn, prefix } => {
            let mut classes = vec![class_fqn.clone()];
            if let Some((_, ty)) = state.index.find_type(&class_fqn) {
                for parent in ty.parents.iter().chain(ty.traits.iter()) {
                    if !classes.iter().any(|c| c.eq_ignore_ascii_case(parent)) {
                        classes.push(parent.clone());
                    }
                }
            }
            let mut seen: HashSet<String> = HashSet::new();
            for class in classes {
                for found in collect_members(&state.index, &class, HashMap::new()) {
                    let allowed = match found.member.kind {
                        MemberKind::Method => found.member.static_modifier,
                        MemberKind::Property => found.member.static_modifier,
                        MemberKind::Constant | MemberKind::EnumCase => true,
                    };
                    if !allowed || !matches_prefix(&found.member.name, &prefix, false) {
                        continue;
                    }
                    if found.member.kind == MemberKind::Method
                        && found.member.name.eq_ignore_ascii_case("__construct")
                    {
                        continue;
                    }
                    let key = format!(
                        "{:?}:{}",
                        found.member.kind,
                        found.member.name.to_ascii_lowercase()
                    );
                    if !seen.insert(key) {
                        continue;
                    }
                    let detail = match found.member.kind {
                        MemberKind::Method => Some(member_signature(&state.index, &found)),
                        MemberKind::Property => resolve_member_type(&state.index, &found)
                            .map(|ty| ty.display)
                            .or_else(|| found.member.type_native.clone()),
                        MemberKind::Constant => found.member.value.clone(),
                        MemberKind::EnumCase => found.member.value.clone(),
                    };
                    items.push(completion_item(
                        found.member.name.clone(),
                        membership_kind(&found.member.kind),
                        detail,
                        Some(doc_string(&found.member.doc)),
                        format!("1_{}", found.member.name.to_ascii_lowercase()),
                    ));
                }
                if let Some(builtin_class) = builtins::lookup_class(last_segment(&class)) {
                    for method in builtin_class.methods {
                        if method.name == "__construct"
                            || !matches_prefix(method.name, &prefix, false)
                        {
                            continue;
                        }
                        let key = format!("method:{}", method.name.to_ascii_lowercase());
                        if !seen.insert(key) {
                            continue;
                        }
                        items.push(completion_item(
                            method.name.to_string(),
                            CompletionItemKind::METHOD,
                            Some(method.signature()),
                            Some(method.doc.to_string()),
                            format!("2_{}", method.name.to_ascii_lowercase()),
                        ));
                    }
                    for (name, ty) in builtin_class.constants {
                        if !matches_prefix(name, &prefix, false) {
                            continue;
                        }
                        let key = format!("const:{}", name);
                        if !seen.insert(key) {
                            continue;
                        }
                        items.push(completion_item(
                            name.to_string(),
                            CompletionItemKind::CONSTANT,
                            Some(ty.to_string()),
                            None,
                            format!("2_{}", name.to_ascii_lowercase()),
                        ));
                    }
                }
            }
        }
        CompletionContext::General { prefix, types_only } => {
            let ns_block = file.namespace_block_at(position);
            let mut by_label: BTreeMap<(u8, String), CompletionItem> = BTreeMap::new();
            let mut add = |rank: u8,
                           label: String,
                           kind: CompletionItemKind,
                           detail: Option<String>,
                           doc: Option<String>,
                           sort_key: String| {
                if !matches_prefix(&label, &prefix, false) {
                    return;
                }
                let key = (rank, label.to_ascii_lowercase());
                by_label.entry(key).or_insert_with(|| {
                    completion_item(label, kind, detail, doc, format!("{rank}_{sort_key}"))
                });
            };
            // Imported aliases have priority.
            if let Some(block) = file.namespaces.get(ns_block) {
                for (alias, fqn) in &block.imports.class {
                    let (kind, doc) = state
                        .index
                        .find_type(fqn)
                        .map(|(_, ty)| {
                            (
                                match ty.kind {
                                    TypeKind::Class => CompletionItemKind::CLASS,
                                    TypeKind::Interface => CompletionItemKind::INTERFACE,
                                    TypeKind::Trait => CompletionItemKind::CLASS,
                                    TypeKind::Enum => CompletionItemKind::ENUM,
                                },
                                doc_string(&ty.doc),
                            )
                        })
                        .unwrap_or((CompletionItemKind::CLASS, String::new()));
                    add(
                        0,
                        alias.clone(),
                        kind,
                        Some(fqn.clone()),
                        Some(doc),
                        format!("import_{alias}"),
                    );
                }
            }
            let current_ns = file
                .namespaces
                .get(ns_block)
                .and_then(|block| block.name.clone());
            for (_, analysis) in state.index.files_iter() {
                for ty in &analysis.types {
                    if types_only || true {
                        let rank = if ty.namespace == current_ns { 1 } else { 2 };
                        add(
                            rank,
                            ty.name.clone(),
                            match ty.kind {
                                TypeKind::Class => CompletionItemKind::CLASS,
                                TypeKind::Interface => CompletionItemKind::INTERFACE,
                                TypeKind::Trait => CompletionItemKind::CLASS,
                                TypeKind::Enum => CompletionItemKind::ENUM,
                            },
                            Some(ty.fqn.clone()),
                            Some(doc_string(&ty.doc)).filter(|d| !d.is_empty()),
                            format!("type_{}", ty.name.to_ascii_lowercase()),
                        );
                    }
                }
                if !types_only {
                    for function in &analysis.functions {
                        let rank = if function.namespace == current_ns {
                            1
                        } else {
                            2
                        };
                        add(
                            rank,
                            function.name.clone(),
                            CompletionItemKind::FUNCTION,
                            Some(function.fqn.clone()),
                            Some(doc_string(&function.doc)),
                            format!("fn_{}", function.name.to_ascii_lowercase()),
                        );
                    }
                    for constant in &analysis.constants {
                        let rank = if constant.namespace == current_ns {
                            1
                        } else {
                            2
                        };
                        add(
                            rank,
                            constant.name.clone(),
                            CompletionItemKind::CONSTANT,
                            Some(constant.fqn.clone()),
                            Some(doc_string(&constant.doc)),
                            format!("const_{}", constant.name.to_ascii_lowercase()),
                        );
                    }
                }
            }
            for builtin in builtins::FUNCTIONS {
                if types_only {
                    continue;
                }
                add(
                    4,
                    builtin.name.to_string(),
                    CompletionItemKind::FUNCTION,
                    Some(builtin.signature()),
                    Some(builtin.doc.to_string()),
                    format!("builtin_{}", builtin.name),
                );
            }
            for class in builtins::CLASSES {
                add(
                    4,
                    class.name.to_string(),
                    if matches!(
                        class.name,
                        "Iterator"
                            | "Traversable"
                            | "IteratorAggregate"
                            | "ArrayAccess"
                            | "Countable"
                            | "JsonSerializable"
                            | "Stringable"
                            | "Throwable"
                    ) {
                        CompletionItemKind::INTERFACE
                    } else {
                        CompletionItemKind::CLASS
                    },
                    Some(class.name.to_string()),
                    Some(class.doc.to_string()),
                    format!("builtin_class_{}", class.name.to_ascii_lowercase()),
                );
            }
            if !types_only {
                for (name, ty, doc) in builtins::CONSTANTS {
                    add(
                        4,
                        name.to_string(),
                        CompletionItemKind::CONSTANT,
                        Some(ty.to_string()),
                        Some(doc.to_string()),
                        format!("builtin_const_{}", name.to_ascii_lowercase()),
                    );
                }
                for keyword in PHP_KEYWORDS {
                    add(
                        8,
                        keyword.to_string(),
                        CompletionItemKind::KEYWORD,
                        None,
                        None,
                        format!("kw_{keyword}"),
                    );
                }
            }
            items.extend(by_label.into_values());
        }
    }
    items.truncate(500);
    items
}

const PHP_KEYWORDS: &[&str] = &[
    "abstract",
    "and",
    "array",
    "as",
    "break",
    "callable",
    "case",
    "catch",
    "class",
    "clone",
    "const",
    "continue",
    "declare",
    "default",
    "do",
    "echo",
    "else",
    "elseif",
    "empty",
    "enum",
    "extends",
    "final",
    "finally",
    "fn",
    "for",
    "foreach",
    "function",
    "global",
    "goto",
    "if",
    "implements",
    "include",
    "include_once",
    "instanceof",
    "insteadof",
    "interface",
    "isset",
    "list",
    "match",
    "namespace",
    "new",
    "or",
    "print",
    "private",
    "protected",
    "public",
    "readonly",
    "require",
    "require_once",
    "return",
    "static",
    "switch",
    "throw",
    "trait",
    "try",
    "unset",
    "use",
    "var",
    "while",
    "xor",
    "yield",
];

// ----------------------------------------------------------------------
// Hover
// ----------------------------------------------------------------------

pub(crate) fn hover(
    state: &mut EngineState,
    target: Target,
    path: &Path,
    position: Position,
) -> Option<Hover> {
    state.index.ensure_lookup();
    state.preload_file_symbols(&target.analysis);
    let file = &target.analysis;
    let symbol = symbol_at(&state.index, path, file, position)?;
    let range = symbol.range();
    let mut hover = match symbol {
        TargetSymbol::Type {
            fqn,
            name,
            decl,
            range: _,
        } => {
            let (signature, description, source_text) = if let Some((decl_path, decl)) = decl {
                let mut sig = format!("{} {}", decl.kind.keyword(), decl.name);
                if !decl.parents.is_empty() {
                    if decl.kind == TypeKind::Interface {
                        sig.push_str(" extends ");
                    } else {
                        sig.push_str(" extends ");
                    }
                    sig.push_str(&decl.parents.join(", "));
                }
                if !decl.implements.is_empty() {
                    sig.push_str(" implements ");
                    sig.push_str(&decl.implements.join(", "));
                }
                if !decl.traits.is_empty() {
                    sig.push_str(&format!(" // uses {}", decl.traits.join(", ")));
                }
                (
                    sig,
                    doc_string(&decl.doc),
                    Some(source_of(&decl_path, decl.name_range)),
                )
            } else {
                (format!("class {}", fqn), String::new(), None)
            };
            let _ = name;
            make_hover(&signature, &description, source_text)
        }
        TargetSymbol::Member {
            found: Some(found), ..
        } => {
            let signature = member_signature(&state.index, &found);
            make_hover(
                &signature,
                &doc_string(&found.member.doc),
                Some(source_of(&found.owner_path, found.member.name_range)),
            )
        }
        TargetSymbol::Member { name, .. } => make_hover(&format!("member {}", name), "", None),
        TargetSymbol::Function {
            decl, fqn, name, ..
        } => if let Some((decl_path, decl)) = decl {
            let signature = function_signature(&state.index, &decl_path, &decl);
            make_hover(
                &signature,
                &doc_string(&decl.doc),
                Some(source_of(&decl_path, decl.name_range)),
            )
        } else {
            make_hover(&format!("function {}()", name), "", None)
        }
        .tap_unused(&fqn),
        TargetSymbol::Constant {
            fqn, name, decl, ..
        } => {
            if let Some((decl_path, decl)) = decl {
                let mut sig = format!("const {}", decl.fqn);
                if let Some(raw) = decl.type_doc.as_deref().or(decl.type_native.as_deref()) {
                    let display = type_display(
                        &state.index,
                        &decl_path,
                        decl.namespace_block,
                        None,
                        None,
                        &HashMap::new(),
                        raw,
                    );
                    if !display.is_empty() {
                        sig.push_str(": ");
                        sig.push_str(&display);
                    }
                }
                if let Some(value) = &decl.value {
                    sig.push_str(" = ");
                    sig.push_str(value);
                }
                make_hover(
                    &sig,
                    &doc_string(&decl.doc),
                    Some(source_of(&decl_path, decl.name_range)),
                )
            } else {
                make_hover(
                    &format!("const {}", if fqn.is_empty() { &name } else { &fqn }),
                    "",
                    None,
                )
            }
        }
        TargetSymbol::Variable {
            name,
            scope_id,
            range,
            ..
        } => {
            let at = if pos_cmp(position, range.start) == std::cmp::Ordering::Less {
                range.start
            } else {
                position
            };
            let inferred = infer_variable(&state.index, file, scope_id, &name, at);
            let mut signature = format!("${name}");
            if let Some(ty) = &inferred {
                if !ty.display.is_empty() {
                    signature.push_str(": ");
                    signature.push_str(&ty.display);
                }
            }
            let mut description = String::new();
            if let Some(scope) = file.scope_by_id(scope_id) {
                if let Some(param) = scope.params.iter().find(|p| p.name == name) {
                    if let Some(doc) = &param.doc_description {
                        description = doc.clone();
                    }
                }
            }
            make_hover(&signature, &description, None)
        }
        TargetSymbol::This { class_fqn, .. } => {
            let signature = match class_fqn {
                Some(class) => format!("$this: {class}"),
                None => "$this".to_string(),
            };
            make_hover(&signature, "", None)
        }
        TargetSymbol::BuiltinType { class, .. } => make_hover(
            &format!("class {}", class.name),
            class.doc,
            Some("Built-in PHP".to_string()),
        ),
        TargetSymbol::BuiltinFunction { function, .. } => make_hover(
            &function.signature(),
            function.doc,
            Some("Built-in PHP".to_string()),
        ),
        TargetSymbol::BuiltinConstant { name, ty, doc, .. } => make_hover(
            &format!("const {}: {}", name, ty),
            &doc,
            Some("Built-in PHP".to_string()),
        ),
        TargetSymbol::BuiltinMethod {
            class, function, ..
        } => make_hover(
            &format!("{}::{}", class, function.signature()),
            function.doc,
            Some("Built-in PHP".to_string()),
        ),
    };
    hover.range = Some(range);
    Some(hover)
}

trait TapUnused {
    fn tap_unused(self, _value: &str) -> Self;
}

impl TapUnused for Hover {
    fn tap_unused(self, _value: &str) -> Self {
        self
    }
}

// ----------------------------------------------------------------------
// Definition
// ----------------------------------------------------------------------

pub(crate) fn definition(
    state: &mut EngineState,
    target: Target,
    path: &Path,
    position: Position,
) -> Option<Location> {
    state.index.ensure_lookup();
    state.preload_file_symbols(&target.analysis);
    let file = &target.analysis;
    let symbol = symbol_at(&state.index, path, file, position)?;
    match symbol {
        TargetSymbol::Type { decl, .. } => {
            decl.map(|(decl_path, decl)| location(&decl_path, decl.name_range))
        }
        TargetSymbol::Member {
            found: Some(found), ..
        } => {
            if found.member.is_virtual {
                None
            } else {
                Some(location(&found.owner_path, found.member.name_range))
            }
        }
        TargetSymbol::Function { decl, .. } => {
            decl.map(|(decl_path, decl)| location(&decl_path, decl.name_range))
        }
        TargetSymbol::Constant { decl, .. } => {
            decl.map(|(decl_path, decl)| location(&decl_path, decl.name_range))
        }
        TargetSymbol::Variable {
            name,
            scope_id,
            range,
            ..
        } => {
            let definition = file
                .refs
                .iter()
                .filter(|reference| match &reference.kind {
                    RefKind::Variable {
                        name: ref_name,
                        scope_id: ref_scope,
                        declaration: true,
                    } => *ref_scope == scope_id && *ref_name == name,
                    _ => false,
                })
                .min_by(|a, b| {
                    let a_before =
                        pos_cmp(a.range.start, range.start) != std::cmp::Ordering::Greater;
                    let b_before =
                        pos_cmp(b.range.start, range.start) != std::cmp::Ordering::Greater;
                    match (a_before, b_before) {
                        (true, false) => std::cmp::Ordering::Less,
                        (false, true) => std::cmp::Ordering::Greater,
                        _ => pos_cmp(b.range.start, a.range.start),
                    }
                })
                .or_else(|| {
                    file.refs.iter().find(|reference| match &reference.kind {
                        RefKind::Variable {
                            name: ref_name,
                            scope_id: ref_scope,
                            ..
                        } => *ref_scope == scope_id && *ref_name == name,
                        _ => false,
                    })
                });
            definition.map(|reference| location(path, reference.full_range))
        }
        TargetSymbol::This { class_fqn, .. } => {
            let class = class_fqn?;
            state
                .index
                .find_type(&class)
                .map(|(decl_path, decl)| location(&decl_path, decl.name_range))
        }
        _ => None,
    }
}

// ----------------------------------------------------------------------
// References
// ----------------------------------------------------------------------

fn collect_type_locations(
    state: &EngineState,
    target_fqn: &str,
    include_declaration: bool,
    _path: &Path,
) -> Vec<Location> {
    let mut out = Vec::new();
    for occurrence in state.index.class_occurrences(target_fqn) {
        let Some(analysis) = state.index.get(&occurrence.path) else {
            continue;
        };
        match occurrence.item {
            OccItem::Type { index } => {
                if !include_declaration {
                    continue;
                }
                let Some(ty) = analysis.types.get(index) else {
                    continue;
                };
                if ty.fqn.eq_ignore_ascii_case(target_fqn) {
                    out.push(location(&occurrence.path, ty.name_range));
                }
            }
            OccItem::Ref { index } => {
                let Some(reference) = analysis.refs.get(index) else {
                    continue;
                };
                if let RefKind::Class { fqn, .. } = &reference.kind {
                    if fqn.eq_ignore_ascii_case(target_fqn) {
                        out.push(location(&occurrence.path, reference.range));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn collect_function_locations(
    state: &EngineState,
    target_fqn: &str,
    include_declaration: bool,
) -> Vec<Location> {
    let mut out = Vec::new();
    for occurrence in state.index.function_occurrences(target_fqn) {
        let Some(analysis) = state.index.get(&occurrence.path) else {
            continue;
        };
        match occurrence.item {
            OccItem::Function { index } => {
                if !include_declaration {
                    continue;
                }
                let Some(function) = analysis.functions.get(index) else {
                    continue;
                };
                if function.fqn.eq_ignore_ascii_case(target_fqn) {
                    out.push(location(&occurrence.path, function.name_range));
                }
            }
            OccItem::Ref { index } => {
                let Some(reference) = analysis.refs.get(index) else {
                    continue;
                };
                if let RefKind::Function { candidates, .. } = &reference.kind {
                    if let Some((fqn, _, _)) = resolve_function_candidates(&state.index, candidates)
                    {
                        if fqn.eq_ignore_ascii_case(target_fqn) {
                            out.push(location(&occurrence.path, reference.range));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn collect_constant_locations(
    state: &EngineState,
    target_fqn: &str,
    include_declaration: bool,
) -> Vec<Location> {
    let mut out = Vec::new();
    for occurrence in state.index.constant_occurrences(target_fqn) {
        let Some(analysis) = state.index.get(&occurrence.path) else {
            continue;
        };
        match occurrence.item {
            OccItem::Constant { index } => {
                if !include_declaration {
                    continue;
                }
                let Some(constant) = analysis.constants.get(index) else {
                    continue;
                };
                if constant.fqn == target_fqn {
                    out.push(location(&occurrence.path, constant.name_range));
                }
            }
            OccItem::Ref { index } => {
                let Some(reference) = analysis.refs.get(index) else {
                    continue;
                };
                if let RefKind::Constant { candidates, .. } = &reference.kind {
                    if let Some((fqn, _, _)) = resolve_constant_candidates(&state.index, candidates)
                    {
                        if fqn == target_fqn {
                            out.push(location(&occurrence.path, reference.range));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn collect_member_locations(
    state: &EngineState,
    target: &FoundMember,
    include_declaration: bool,
) -> Vec<Location> {
    let mut out = Vec::new();
    let target_path = &target.owner_path;
    let target_range = target.member.name_range;
    if include_declaration {
        out.push(location(target_path, target_range));
    }
    let target_kind = &target.member.kind;
    for occurrence in state.index.member_occurrences(&target.member.name) {
        let OccItem::Ref { index } = occurrence.item else {
            continue;
        };
        let Some(analysis) = state.index.get(&occurrence.path) else {
            continue;
        };
        let Some(reference) = analysis.refs.get(index) else {
            continue;
        };
        if !member_ref_matches_kind_and_name(reference, target_kind, &target.member.name) {
            continue;
        }
        let Some(found) = found_for_member_reference(&state.index, analysis, reference) else {
            continue;
        };
        if found.owner_path == *target_path
            && found.member.name_range == target_range
            && found
                .member
                .class_fqn
                .eq_ignore_ascii_case(&target.member.class_fqn)
        {
            out.push(location(&occurrence.path, reference.range));
        }
    }
    out
}

fn collect_variable_locations(
    path: &Path,
    file: &FileAnalysis,
    name: &str,
    scope_id: u32,
    include_declaration: bool,
) -> Vec<Location> {
    let mut out = Vec::new();
    for reference in &file.refs {
        if let RefKind::Variable {
            name: ref_name,
            scope_id: ref_scope,
            declaration,
        } = &reference.kind
        {
            if *ref_scope == scope_id && *ref_name == name && (include_declaration || !*declaration)
            {
                out.push(location(path, reference.full_range));
            }
        }
    }
    out
}

pub(crate) fn references(
    state: &mut EngineState,
    target: Target,
    path: &Path,
    position: Position,
    include_declaration: bool,
) -> Vec<Location> {
    state.index.ensure_lookup();
    let file = &target.analysis;
    let Some(symbol) = symbol_at(&state.index, path, file, position) else {
        return Vec::new();
    };
    let mut locations = match symbol {
        TargetSymbol::Type { fqn, .. } => {
            collect_type_locations(state, &fqn, include_declaration, path)
        }
        TargetSymbol::Member {
            found: Some(found), ..
        } => collect_member_locations(state, &found, include_declaration),
        TargetSymbol::Function { fqn, .. } => {
            collect_function_locations(state, &fqn, include_declaration)
        }
        TargetSymbol::Constant { fqn, .. } => {
            collect_constant_locations(state, &fqn, include_declaration)
        }
        TargetSymbol::Variable { name, scope_id, .. } => {
            collect_variable_locations(path, file, &name, scope_id, include_declaration)
        }
        TargetSymbol::This { .. } => file
            .refs
            .iter()
            .filter(|reference| matches!(reference.kind, RefKind::This { .. }))
            .map(|reference| location(path, reference.full_range))
            .collect(),
        _ => Vec::new(),
    };
    dedup_locations(&mut locations);
    locations
}

fn dedup_locations(locations: &mut Vec<Location>) {
    let mut seen = HashSet::new();
    locations.retain(|location| {
        seen.insert((
            location.uri.as_str().to_string(),
            location.range.start.line,
            location.range.start.character,
            location.range.end.line,
            location.range.end.character,
        ))
    });
    locations.sort_by(|a, b| {
        a.uri
            .as_str()
            .cmp(b.uri.as_str())
            .then_with(|| pos_cmp(a.range.start, b.range.start))
    });
}

pub(crate) fn callers(
    state: &mut EngineState,
    target: Target,
    path: &Path,
    position: Position,
) -> Vec<Location> {
    state.index.ensure_lookup();
    let file = &target.analysis;
    let Some(symbol) = symbol_at(&state.index, path, file, position) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match symbol {
        TargetSymbol::Function {
            fqn,
            decl: Some((decl_path, decl)),
            ..
        } => {
            if decl_path.as_path() == path && position_in_range(position, decl.name_range) {
                for occurrence in state.index.function_occurrences(&fqn) {
                    let OccItem::Ref { index } = occurrence.item else {
                        continue;
                    };
                    let Some(analysis) = state.index.get(&occurrence.path) else {
                        continue;
                    };
                    let Some(reference) = analysis.refs.get(index) else {
                        continue;
                    };
                    if let RefKind::Function { candidates, .. } = &reference.kind {
                        if let Some((resolved_fqn, _, _)) =
                            resolve_function_candidates(&state.index, candidates)
                        {
                            if resolved_fqn.eq_ignore_ascii_case(&fqn) {
                                out.push(location(&occurrence.path, reference.range));
                            }
                        }
                    }
                }
            }
        }
        TargetSymbol::Member {
            kind: MemberKind::Method,
            found: Some(found),
            ..
        } => {
            if found.owner_path == path
                && !found.member.is_virtual
                && position_in_range(position, found.member.name_range)
            {
                for occurrence in state.index.member_occurrences(&found.member.name) {
                    let OccItem::Ref { index } = occurrence.item else {
                        continue;
                    };
                    let Some(analysis) = state.index.get(&occurrence.path) else {
                        continue;
                    };
                    let Some(reference) = analysis.refs.get(index) else {
                        continue;
                    };
                    if !matches!(
                        reference.kind,
                        RefKind::Method { .. } | RefKind::StaticMethod { .. }
                    ) {
                        continue;
                    }
                    if !member_ref_matches_kind_and_name(
                        reference,
                        &MemberKind::Method,
                        &found.member.name,
                    ) {
                        continue;
                    }
                    let Some(resolved) =
                        found_for_member_reference(&state.index, analysis, reference)
                    else {
                        continue;
                    };
                    if resolved.owner_path == found.owner_path
                        && resolved.member.name_range == found.member.name_range
                        && resolved
                            .member
                            .class_fqn
                            .eq_ignore_ascii_case(&found.member.class_fqn)
                    {
                        out.push(location(&occurrence.path, reference.range));
                    }
                }
            }
        }
        _ => {}
    }
    dedup_locations(&mut out);
    out
}

// ----------------------------------------------------------------------
// Rename
// ----------------------------------------------------------------------

const RESERVED_WORDS: &[&str] = &[
    "abstract",
    "and",
    "as",
    "break",
    "callable",
    "case",
    "catch",
    "class",
    "clone",
    "const",
    "continue",
    "declare",
    "default",
    "do",
    "echo",
    "else",
    "elseif",
    "empty",
    "enddeclare",
    "endfor",
    "endforeach",
    "endif",
    "endswitch",
    "endwhile",
    "eval",
    "exit",
    "extends",
    "final",
    "finally",
    "fn",
    "for",
    "foreach",
    "function",
    "global",
    "goto",
    "if",
    "implements",
    "include",
    "include_once",
    "instanceof",
    "insteadof",
    "interface",
    "isset",
    "list",
    "match",
    "namespace",
    "new",
    "or",
    "print",
    "private",
    "protected",
    "public",
    "readonly",
    "require",
    "require_once",
    "return",
    "static",
    "switch",
    "throw",
    "trait",
    "try",
    "unset",
    "use",
    "var",
    "while",
    "xor",
    "yield",
    "true",
    "false",
    "null",
];

fn validate_new_name(
    target_is_variable_like: bool,
    new_name: &str,
) -> Result<String, crate::Error> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err(crate::Error::Other("new name is empty".to_string()));
    }
    let bare = if let Some(rest) = trimmed.strip_prefix('$') {
        if !target_is_variable_like {
            return Err(crate::Error::Other(
                "new name must not start with '$' for this symbol".to_string(),
            ));
        }
        rest
    } else {
        trimmed
    };
    if !is_valid_ident(bare) {
        return Err(crate::Error::Other(format!(
            "invalid PHP identifier: {}",
            new_name
        )));
    }
    if RESERVED_WORDS
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(bare))
    {
        return Err(crate::Error::Other(format!(
            "reserved PHP keyword cannot be used as a name: {}",
            new_name
        )));
    }
    Ok(bare.to_string())
}

fn push_edit(
    edits: &mut HashMap<PathBuf, Vec<TextEdit>>,
    path: &Path,
    range: Range,
    new_text: String,
) {
    edits
        .entry(path.to_path_buf())
        .or_default()
        .push(TextEdit { range, new_text });
}

pub(crate) fn rename(
    state: &mut EngineState,
    target: Target,
    path: &Path,
    position: Position,
    new_name: &str,
) -> crate::Result<WorkspaceEdit> {
    state.index.ensure_lookup();
    let file = target.analysis.clone();
    let symbol = symbol_at(&state.index, path, &file, position)
        .ok_or_else(|| crate::Error::Other("no renameable symbol at position".to_string()))?;
    let mut edits: HashMap<PathBuf, Vec<TextEdit>> = HashMap::new();
    match symbol {
        TargetSymbol::Variable { name, scope_id, .. } => {
            if name == "this" {
                return Err(crate::Error::Other("cannot rename $this".to_string()));
            }
            let bare = validate_new_name(true, new_name)?;
            for reference in &file.refs {
                if let RefKind::Variable {
                    name: ref_name,
                    scope_id: ref_scope,
                    ..
                } = &reference.kind
                {
                    if *ref_scope == scope_id && *ref_name == name {
                        push_edit(&mut edits, path, reference.range, bare.clone());
                    }
                }
            }
        }
        TargetSymbol::This { .. } => {
            return Err(crate::Error::Other("cannot rename $this".to_string()));
        }
        TargetSymbol::Type { fqn, decl: _, .. } => {
            let declarations = state.index.find_types(&fqn);
            if declarations.is_empty() {
                return Err(crate::Error::Other(format!(
                    "cannot resolve class declaration for {}",
                    fqn
                )));
            }
            if declarations.len() > 1 {
                return Err(crate::Error::Other(format!(
                    "ambiguous class declaration for {}",
                    fqn
                )));
            }
            let (decl_path, decl) = declarations[0].clone();
            let _ = decl.clone();
            let _ = decl_path;
            let bare = validate_new_name(false, new_name)?;
            for occurrence in state.index.class_occurrences(&fqn) {
                let Some(analysis) = state.index.get(&occurrence.path) else {
                    continue;
                };
                match occurrence.item {
                    OccItem::Type { index } => {
                        let Some(ty) = analysis.types.get(index) else {
                            continue;
                        };
                        if ty.fqn.eq_ignore_ascii_case(&fqn) {
                            push_edit(&mut edits, &occurrence.path, ty.name_range, bare.clone());
                        }
                    }
                    OccItem::Ref { index } => {
                        let Some(reference) = analysis.refs.get(index) else {
                            continue;
                        };
                        if let RefKind::Class { fqn: ref_fqn, role } = &reference.kind {
                            if ref_fqn.eq_ignore_ascii_case(&fqn)
                                && !matches!(role, ClassRole::ImportedAlias)
                            {
                                push_edit(
                                    &mut edits,
                                    &occurrence.path,
                                    reference.range,
                                    bare.clone(),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            let _ = decl;
        }
        TargetSymbol::Member {
            kind, name, found, ..
        } => {
            let Some(found) = found else {
                return Err(crate::Error::Other(format!(
                    "cannot resolve member declaration for {}",
                    name
                )));
            };
            if found.member.is_virtual {
                return Err(crate::Error::Other(
                    "cannot rename a virtual PHPDoc member".to_string(),
                ));
            }
            let variable_like = matches!(kind, MemberKind::Property);
            let bare = validate_new_name(variable_like, new_name)?;
            let target_path = found.owner_path.clone();
            let target_range = found.member.name_range;
            let target_owner = found.owner_fqn.clone();
            let target_class = found.member.class_fqn.clone();
            // Rename declaration itself.
            push_edit(&mut edits, &target_path, target_range, bare.clone());
            for occurrence in state.index.member_occurrences(&found.member.name) {
                let OccItem::Ref { index } = occurrence.item else {
                    continue;
                };
                let Some(analysis) = state.index.get(&occurrence.path) else {
                    continue;
                };
                let Some(reference) = analysis.refs.get(index) else {
                    continue;
                };
                if !member_ref_matches_kind_and_name(reference, &kind, &name) {
                    continue;
                }
                let resolved_is_target =
                    found_for_member_reference(&state.index, analysis, reference).is_some_and(
                        |found| {
                            found.owner_path == target_path
                                && found.member.name_range == target_range
                        },
                    );
                if resolved_is_target {
                    push_edit(&mut edits, &occurrence.path, reference.range, bare.clone());
                }
            }
            let _ = (target_owner, target_class);
        }
        TargetSymbol::Function {
            fqn, name, decl, ..
        } => {
            let declarations = state.index.find_functions(&fqn);
            if declarations.is_empty() {
                return Err(crate::Error::Other(format!(
                    "cannot resolve function declaration for {}",
                    name
                )));
            }
            if declarations.len() > 1 {
                return Err(crate::Error::Other(format!(
                    "ambiguous function declaration for {}",
                    fqn
                )));
            }
            let _ = decl;
            let bare = validate_new_name(false, new_name)?;
            let old_name = declarations[0].1.name.clone();
            for occurrence in state.index.function_occurrences(&fqn) {
                let Some(analysis) = state.index.get(&occurrence.path) else {
                    continue;
                };
                match occurrence.item {
                    OccItem::Function { index } => {
                        let Some(function) = analysis.functions.get(index) else {
                            continue;
                        };
                        if function.fqn.eq_ignore_ascii_case(&fqn) {
                            push_edit(
                                &mut edits,
                                &occurrence.path,
                                function.name_range,
                                bare.clone(),
                            );
                        }
                    }
                    OccItem::Import { index } => {
                        let Some(import) = analysis.imports.get(index) else {
                            continue;
                        };
                        if import.kind == ImportKind::Function
                            && import.fqn.eq_ignore_ascii_case(&fqn)
                        {
                            push_edit(
                                &mut edits,
                                &occurrence.path,
                                import.imported_range,
                                bare.clone(),
                            );
                        }
                    }
                    OccItem::Ref { index } => {
                        let Some(reference) = analysis.refs.get(index) else {
                            continue;
                        };
                        if let RefKind::Function {
                            name: ref_name,
                            candidates,
                        } = &reference.kind
                        {
                            if let Some((ref_fqn, _, _)) =
                                resolve_function_candidates(&state.index, candidates)
                            {
                                if ref_fqn.eq_ignore_ascii_case(&fqn)
                                    && ref_name.eq_ignore_ascii_case(&old_name)
                                {
                                    push_edit(
                                        &mut edits,
                                        &occurrence.path,
                                        reference.range,
                                        bare.clone(),
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        TargetSymbol::Constant {
            fqn, name, decl, ..
        } => {
            let declarations = state.index.find_constants(&fqn);
            if declarations.is_empty() {
                return Err(crate::Error::Other(format!(
                    "cannot resolve constant declaration for {}",
                    name
                )));
            }
            if declarations.len() > 1 {
                return Err(crate::Error::Other(format!(
                    "ambiguous constant declaration for {}",
                    fqn
                )));
            }
            let _ = decl;
            let bare = validate_new_name(false, new_name)?;
            let old_name = declarations[0].1.name.clone();
            for occurrence in state.index.constant_occurrences(&fqn) {
                let Some(analysis) = state.index.get(&occurrence.path) else {
                    continue;
                };
                match occurrence.item {
                    OccItem::Constant { index } => {
                        let Some(constant) = analysis.constants.get(index) else {
                            continue;
                        };
                        if constant.fqn == fqn {
                            push_edit(
                                &mut edits,
                                &occurrence.path,
                                constant.name_range,
                                bare.clone(),
                            );
                        }
                    }
                    OccItem::Import { index } => {
                        let Some(import) = analysis.imports.get(index) else {
                            continue;
                        };
                        if import.kind == ImportKind::Const && import.fqn == fqn {
                            push_edit(
                                &mut edits,
                                &occurrence.path,
                                import.imported_range,
                                bare.clone(),
                            );
                        }
                    }
                    OccItem::Ref { index } => {
                        let Some(reference) = analysis.refs.get(index) else {
                            continue;
                        };
                        if let RefKind::Constant {
                            name: ref_name,
                            candidates,
                        } = &reference.kind
                        {
                            if let Some((ref_fqn, _, _)) =
                                resolve_constant_candidates(&state.index, candidates)
                            {
                                if ref_fqn == fqn && *ref_name == old_name {
                                    push_edit(
                                        &mut edits,
                                        &occurrence.path,
                                        reference.range,
                                        bare.clone(),
                                    );
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {
            return Err(crate::Error::Other("symbol cannot be renamed".to_string()));
        }
    }
    if edits.is_empty() {
        return Err(crate::Error::Other(
            "no references found to rename".to_string(),
        ));
    }
    let mut changes: HashMap<lsp_types::Uri, Vec<TextEdit>> = HashMap::new();
    for (edit_path, mut list) in edits {
        list.sort_by(|a, b| pos_cmp(a.range.start, b.range.start));
        list.dedup_by(|a, b| a.range == b.range);
        if list.is_empty() {
            continue;
        }
        changes.entry(uri_for(&edit_path)).or_default().extend(list);
    }
    Ok(WorkspaceEdit {
        changes: Some(changes),
        document_changes: None,
        change_annotations: None,
    })
}

// ----------------------------------------------------------------------
// Document / workspace symbols
// ----------------------------------------------------------------------

fn make_document_symbol(
    name: String,
    detail: Option<String>,
    kind: SymbolKind,
    range: Range,
    selection_range: Range,
    children: Option<Vec<DocumentSymbol>>,
) -> DocumentSymbol {
    #[allow(deprecated)]
    DocumentSymbol {
        name,
        detail,
        kind,
        tags: None,
        deprecated: None,
        range,
        selection_range,
        children,
    }
}

pub(crate) fn document_symbols(
    state: &mut EngineState,
    target: Target,
    path: &Path,
) -> Vec<DocumentSymbol> {
    let file = &target.analysis;
    let mut namespaced: BTreeMap<usize, Vec<DocumentSymbol>> = BTreeMap::new();
    let mut roots: Vec<DocumentSymbol> = Vec::new();
    for (block_idx, block) in file.namespaces.iter().enumerate() {
        namespaced.entry(block_idx).or_default();
        let _ = block;
    }
    for ty in &file.types {
        let mut children = Vec::new();
        for member in &ty.members {
            if member.is_virtual {
                continue;
            }
            children.push(make_document_symbol(
                member.name.clone(),
                match member.kind {
                    MemberKind::Method => Some(member_signature(
                        &state.index,
                        &FoundMember {
                            member: member.clone(),
                            owner_fqn: ty.fqn.clone(),
                            owner_path: path.to_path_buf(),
                            owner_type: ty.clone(),
                            subst: HashMap::new(),
                        },
                    )),
                    MemberKind::Property | MemberKind::Constant | MemberKind::EnumCase => {
                        member.type_native.clone().or_else(|| member.value.clone())
                    }
                },
                member_symbol_kind(&member.kind, &member.name),
                member.full_range,
                member.name_range,
                None,
            ));
        }
        let symbol = make_document_symbol(
            ty.name.clone(),
            Some(ty.fqn.clone()),
            symbol_kind_for_type(&ty.kind),
            ty.full_range,
            ty.name_range,
            if children.is_empty() {
                None
            } else {
                Some(children)
            },
        );
        if file
            .namespaces
            .get(ty.namespace_block)
            .and_then(|b| b.name.clone())
            .is_some()
        {
            namespaced
                .entry(ty.namespace_block)
                .or_default()
                .push(symbol);
        } else {
            roots.push(symbol);
        }
    }
    for function in &file.functions {
        let symbol = make_document_symbol(
            function.name.clone(),
            Some(function_signature(&state.index, path, function)),
            SymbolKind::FUNCTION,
            function.full_range,
            function.name_range,
            None,
        );
        if file
            .namespaces
            .get(function.namespace_block)
            .and_then(|b| b.name.clone())
            .is_some()
        {
            namespaced
                .entry(function.namespace_block)
                .or_default()
                .push(symbol);
        } else {
            roots.push(symbol);
        }
    }
    for constant in &file.constants {
        let symbol = make_document_symbol(
            constant.name.clone(),
            Some(constant.fqn.clone()),
            SymbolKind::CONSTANT,
            constant.full_range,
            constant.name_range,
            None,
        );
        if file
            .namespaces
            .get(constant.namespace_block)
            .and_then(|b| b.name.clone())
            .is_some()
        {
            namespaced
                .entry(constant.namespace_block)
                .or_default()
                .push(symbol);
        } else {
            roots.push(symbol);
        }
    }
    for (block_idx, children) in namespaced {
        if children.is_empty() {
            continue;
        }
        let Some(block) = file.namespaces.get(block_idx) else {
            continue;
        };
        if let Some(name) = &block.name {
            let mut range = block.range;
            for child in &children {
                if pos_cmp(child.range.start, range.start) == std::cmp::Ordering::Less {
                    range.start = child.range.start;
                }
                if pos_cmp(child.range.end, range.end) == std::cmp::Ordering::Greater {
                    range.end = child.range.end;
                }
            }
            let selection = block
                .name_range
                .unwrap_or(Range::new(range.start, range.start));
            roots.push(make_document_symbol(
                name.clone(),
                Some("namespace".to_string()),
                SymbolKind::NAMESPACE,
                range,
                selection,
                Some(children),
            ));
        } else {
            roots.extend(children);
        }
    }
    roots.sort_by(|a, b| pos_cmp(a.range.start, b.range.start));
    roots
}

fn fuzzy_score(haystack: &str, query: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let hay = haystack.to_ascii_lowercase();
    let q = query.to_ascii_lowercase();
    if hay == q {
        return Some(0);
    }
    if hay.starts_with(&q) {
        return Some(1);
    }
    if let Some(pos) = hay.find(&q) {
        return Some(2 + pos as i32);
    }
    let mut chars = hay.chars();
    let mut gaps = 0i32;
    for expected in q.chars() {
        let mut found = false;
        for ch in chars.by_ref() {
            if ch == expected {
                found = true;
                break;
            }
            gaps += 1;
        }
        if !found {
            return None;
        }
    }
    Some(100 + gaps)
}

pub(crate) fn workspace_symbols(state: &mut EngineState, query: &str) -> Vec<SymbolInformation> {
    state.index.ensure_lookup();
    let mut scored: Vec<(i32, SymbolInformation)> = Vec::new();
    let mut push = |name: &str, container: Option<&str>, fqn: &str, kind, range, path: &Path| {
        let score = fuzzy_score(name, query)
            .or_else(|| fuzzy_score(fqn, query))
            .or_else(|| container.and_then(|c| fuzzy_score(c, query)));
        if let Some(score) = score {
            #[allow(deprecated)]
            let info = SymbolInformation {
                name: name.to_string(),
                kind,
                tags: None,
                deprecated: None,
                location: location(path, range),
                container_name: container.map(str::to_string),
            };
            scored.push((score, info));
        }
    };
    for (file_path, analysis) in state.index.files_iter() {
        for ty in &analysis.types {
            push(
                &ty.name,
                ty.namespace.as_deref(),
                &ty.fqn,
                symbol_kind_for_type(&ty.kind),
                ty.name_range,
                file_path,
            );
            for member in &ty.members {
                if member.is_virtual {
                    continue;
                }
                push(
                    &member.name,
                    Some(&ty.fqn),
                    &format!("{}::{}", ty.fqn, member.name),
                    member_symbol_kind(&member.kind, &member.name),
                    member.name_range,
                    file_path,
                );
            }
        }
        for function in &analysis.functions {
            push(
                &function.name,
                function.namespace.as_deref(),
                &function.fqn,
                SymbolKind::FUNCTION,
                function.name_range,
                file_path,
            );
        }
        for constant in &analysis.constants {
            push(
                &constant.name,
                constant.namespace.as_deref(),
                &constant.fqn,
                SymbolKind::CONSTANT,
                constant.name_range,
                file_path,
            );
        }
    }
    scored.sort_by(|(a_score, a), (b_score, b)| {
        a_score
            .cmp(b_score)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.location.uri.as_str().cmp(b.location.uri.as_str()))
    });
    scored.into_iter().map(|(_, info)| info).take(200).collect()
}

// ----------------------------------------------------------------------
// Signature help
// ----------------------------------------------------------------------

fn find_call_open(text: &str, offset: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut idx = offset.min(bytes.len());
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    while idx > 0 {
        idx -= 1;
        let byte = bytes[idx];
        if let Some(q) = quote {
            if byte == q && (idx == 0 || bytes[idx - 1] != b'\\') {
                quote = None;
            }
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b')' | b']' | b'}' => depth += 1,
            b'(' => {
                if depth == 0 {
                    return Some(idx);
                }
                depth -= 1;
            }
            b'[' | b'{' => depth -= 1,
            b';' if depth == 0 => return None,
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    None
}

fn active_parameter_index(text: &str, open: usize, offset: usize) -> u32 {
    let end = offset.min(text.len());
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut commas = 0u32;
    let slice = &text[open + 1..end];
    let bytes = slice.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if let Some(q) = quote {
            if byte == b'\\' {
                idx += 2;
                continue;
            }
            if byte == q {
                quote = None;
            }
            idx += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => commas += 1,
            _ => {}
        }
        idx += 1;
    }
    commas
}

fn read_ident_back(text: &str, end: usize) -> (String, usize) {
    let bytes = text.as_bytes();
    let mut start = end.min(bytes.len());
    while start > 0 {
        let ch = text[..start].chars().next_back();
        match ch {
            Some(ch) if is_ident_char(ch) || ch == '\\' => start -= ch.len_utf8(),
            _ => break,
        }
    }
    (text[start..end.min(text.len())].to_string(), start)
}

fn signature_from_params(
    label_prefix: &str,
    label_suffix: Option<&str>,
    param_labels: &[String],
    param_docs: &[Option<String>],
    documentation: Option<String>,
    active: u32,
) -> SignatureInformation {
    let mut label = format!("{label_prefix}({})", param_labels.join(", "));
    if let Some(suffix) = label_suffix {
        if !suffix.is_empty() {
            label.push_str(": ");
            label.push_str(suffix);
        }
    }
    let parameters: Vec<ParameterInformation> = param_labels
        .iter()
        .enumerate()
        .map(|(idx, param_label)| ParameterInformation {
            label: ParameterLabel::Simple(param_label.clone()),
            documentation: param_docs
                .get(idx)
                .cloned()
                .flatten()
                .filter(|d| !d.is_empty())
                .map(Documentation::String),
        })
        .collect();
    SignatureInformation {
        label,
        documentation: documentation
            .filter(|d| !d.trim().is_empty())
            .map(Documentation::String),
        parameters: Some(parameters),
        active_parameter: Some(active),
    }
}

fn resolve_function_candidates_for_file(
    file: &FileAnalysis,
    ns_block: usize,
    raw: &str,
) -> Vec<String> {
    let raw = raw.trim();
    let mut candidates = Vec::new();
    if let Some(rest) = raw.strip_prefix('\\') {
        return vec![rest.to_string()];
    }
    if raw.len() >= 10
        && raw
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("namespace\\"))
    {
        let rest = raw[10..].trim_start_matches('\\');
        let ns = file.namespaces.get(ns_block).and_then(|b| b.name.clone());
        if let Some(ns) = ns.filter(|ns| !ns.is_empty()) {
            let fqn = if rest.is_empty() {
                ns
            } else {
                format!("{}\\{}", ns, rest)
            };
            return vec![fqn];
        }
        return vec![rest.to_string()];
    }
    if !raw.contains('\\') {
        if let Some(block) = file.namespaces.get(ns_block) {
            if let Some(fqn) = block.imports.function.get(&raw.to_ascii_lowercase()) {
                return vec![fqn.clone()];
            }
            if let Some(ns) = block.name.clone().filter(|ns| !ns.is_empty()) {
                candidates.push(format!("{}\\{}", ns, raw));
            }
        }
        candidates.push(raw.to_string());
        return candidates;
    }
    if let Some(ns) = file
        .namespaces
        .get(ns_block)
        .and_then(|b| b.name.clone())
        .filter(|ns| !ns.is_empty())
    {
        candidates.push(format!("{}\\{}", ns, raw));
    } else {
        candidates.push(raw.to_string());
    }
    candidates
}

pub(crate) fn signature_help(
    state: &mut EngineState,
    target: Target,
    _path: &Path,
    position: Position,
) -> Option<SignatureHelp> {
    state.index.ensure_lookup();
    state.preload_file_symbols(&target.analysis);
    let file = &target.analysis;
    let offset = target.line.position_to_offset(&target.text, position);
    let open = find_call_open(&target.text, offset)?;
    let before = target.text[..open].trim_end();
    let active = active_parameter_index(&target.text, open, offset);
    let ns_block = file.namespace_block_at(position);
    let scope_id = file.scope_at(position);

    let mut callee_end = before.len();
    // Skip `new` expression's class name: `new Foo(`.
    let (callee_text, callee_start) = read_ident_back(before, callee_end);
    if callee_text.is_empty() {
        return None;
    }
    callee_end = callee_start;

    // Method call `$x->method(` / `Foo::method(`.
    if let Some(rest) = before[..callee_end]
        .trim_end()
        .strip_suffix("->")
        .or_else(|| before[..callee_end].trim_end().strip_suffix("?->"))
    {
        let receiver_text = receiver_text_before(rest);
        let receiver = receiver_from_text(file, receiver_text, position, scope_id, ns_block)?;
        let receiver_type = resolve_expr_type(&state.index, file, &receiver, position, 0)?;
        let class = receiver_type.class_fqn.clone()?;
        let subst = state
            .index
            .find_type(&class)
            .map(|(_, ty)| {
                crate::php::resolve::substitution_for_receiver(&state.index, &receiver_type, &ty)
            })
            .unwrap_or_default();
        let found = lookup_member(
            &state.index,
            &class,
            &callee_text,
            &[MemberKind::Method],
            false,
            subst,
        );
        if let Some(found) = found {
            let (param_labels, param_docs) = render_params(
                &state.index,
                &found.owner_path,
                found.member.namespace_block,
                Some(&found.member.class_fqn),
                found.owner_type.parents.first().map(|s| s.as_str()),
                &found.subst,
                &found.member.params,
                &found.member.doc,
            );
            let return_display = found.member.return_type_raw().map(|raw| {
                type_display(
                    &state.index,
                    &found.owner_path,
                    found.member.namespace_block,
                    Some(&found.member.class_fqn),
                    found.owner_type.parents.first().map(|s| s.as_str()),
                    &found.subst,
                    raw,
                )
            });
            let sig = signature_from_params(
                &format!("{}->{}", last_segment(&class), found.member.name),
                return_display.as_deref(),
                &param_labels,
                &param_docs,
                Some(doc_string(&found.member.doc)),
                active,
            );
            return Some(SignatureHelp {
                signatures: vec![sig],
                active_signature: Some(0),
                active_parameter: Some(active),
            });
        }
        if let Some(builtin) = builtins::lookup_method(last_segment(&class), &callee_text) {
            let labels: Vec<String> = builtin.params.iter().map(|p| p.to_string()).collect();
            let sig = signature_from_params(
                &format!("{}::{}", last_segment(&class), builtin.name),
                Some(builtin.ret),
                &labels,
                &vec![None; labels.len()],
                Some(builtin.doc.to_string()),
                active,
            );
            return Some(SignatureHelp {
                signatures: vec![sig],
                active_signature: Some(0),
                active_parameter: Some(active),
            });
        }
        return None;
    }
    if let Some(rest) = before[..callee_end].trim_end().strip_suffix("::") {
        let class_text = receiver_text_before(rest);
        let class = class_scope_fqn_at(file, ns_block, position, scope_id, class_text)?;
        let found = lookup_member(
            &state.index,
            &class,
            &callee_text,
            &[MemberKind::Method],
            true,
            HashMap::new(),
        )
        .or_else(|| {
            lookup_member(
                &state.index,
                &class,
                &callee_text,
                &[MemberKind::Method],
                false,
                HashMap::new(),
            )
        });
        if let Some(found) = found {
            let (param_labels, param_docs) = render_params(
                &state.index,
                &found.owner_path,
                found.member.namespace_block,
                Some(&found.member.class_fqn),
                found.owner_type.parents.first().map(|s| s.as_str()),
                &found.subst,
                &found.member.params,
                &found.member.doc,
            );
            let return_display = found.member.return_type_raw().map(|raw| {
                type_display(
                    &state.index,
                    &found.owner_path,
                    found.member.namespace_block,
                    Some(&found.member.class_fqn),
                    found.owner_type.parents.first().map(|s| s.as_str()),
                    &found.subst,
                    raw,
                )
            });
            let sig = signature_from_params(
                &format!("{}::{}", last_segment(&class), found.member.name),
                return_display.as_deref(),
                &param_labels,
                &param_docs,
                Some(doc_string(&found.member.doc)),
                active,
            );
            return Some(SignatureHelp {
                signatures: vec![sig],
                active_signature: Some(0),
                active_parameter: Some(active),
            });
        }
        if let Some(builtin) = builtins::lookup_method(last_segment(&class), &callee_text) {
            let labels: Vec<String> = builtin.params.iter().map(|p| p.to_string()).collect();
            let sig = signature_from_params(
                &format!("{}::{}", last_segment(&class), builtin.name),
                Some(builtin.ret),
                &labels,
                &vec![None; labels.len()],
                Some(builtin.doc.to_string()),
                active,
            );
            return Some(SignatureHelp {
                signatures: vec![sig],
                active_signature: Some(0),
                active_parameter: Some(active),
            });
        }
        return None;
    }

    // `new ClassName(`
    let prefix_before = before[..callee_start].trim_end();
    if prefix_before == "new" || prefix_before.ends_with("new") {
        let class = resolve_class_text_for_completion(file, ns_block, &callee_text);
        if let Some(found) = lookup_member(
            &state.index,
            &class,
            "__construct",
            &[MemberKind::Method],
            false,
            HashMap::new(),
        ) {
            let (param_labels, param_docs) = render_params(
                &state.index,
                &found.owner_path,
                found.member.namespace_block,
                Some(&found.member.class_fqn),
                found.owner_type.parents.first().map(|s| s.as_str()),
                &found.subst,
                &found.member.params,
                &found.member.doc,
            );
            let sig = signature_from_params(
                &format!("new {}", last_segment(&class)),
                Some(""),
                &param_labels,
                &param_docs,
                Some(doc_string(&found.member.doc)),
                active,
            );
            return Some(SignatureHelp {
                signatures: vec![sig],
                active_signature: Some(0),
                active_parameter: Some(active),
            });
        }
        if let Some(builtin) = builtins::lookup_method(last_segment(&class), "__construct") {
            let labels: Vec<String> = builtin.params.iter().map(|p| p.to_string()).collect();
            let sig = signature_from_params(
                &format!("new {}", last_segment(&class)),
                Some(""),
                &labels,
                &vec![None; labels.len()],
                Some(builtin.doc.to_string()),
                active,
            );
            return Some(SignatureHelp {
                signatures: vec![sig],
                active_signature: Some(0),
                active_parameter: Some(active),
            });
        }
    }

    let candidates = resolve_function_candidates_for_file(file, ns_block, &callee_text);
    for candidate in &candidates {
        if let Some((decl_path, function)) = state.index.find_function(candidate) {
            let (param_labels, param_docs) = render_params(
                &state.index,
                &decl_path,
                function.namespace_block,
                None,
                None,
                &HashMap::new(),
                &function.params,
                &function.doc,
            );
            let return_display = function.return_type_raw().map(|raw| {
                type_display(
                    &state.index,
                    &decl_path,
                    function.namespace_block,
                    None,
                    None,
                    &HashMap::new(),
                    raw,
                )
            });
            let sig = signature_from_params(
                &format!("function {}", function.name),
                return_display.as_deref(),
                &param_labels,
                &param_docs,
                Some(doc_string(&function.doc)),
                active,
            );
            return Some(SignatureHelp {
                signatures: vec![sig],
                active_signature: Some(0),
                active_parameter: Some(active),
            });
        }
    }
    let lookup_name = candidates
        .last()
        .map(|candidate| last_segment(candidate))
        .unwrap_or(&callee_text);
    if let Some(builtin) = builtins::lookup_function(lookup_name) {
        let labels: Vec<String> = builtin.params.iter().map(|p| p.to_string()).collect();
        let sig = signature_from_params(
            &format!("function {}", builtin.name),
            Some(builtin.ret),
            &labels,
            &vec![None; labels.len()],
            Some(builtin.doc.to_string()),
            active,
        );
        return Some(SignatureHelp {
            signatures: vec![sig],
            active_signature: Some(0),
            active_parameter: Some(active),
        });
    }
    None
}

// ----------------------------------------------------------------------
// Code actions
// ----------------------------------------------------------------------

fn make_action(
    title: String,
    kind: CodeActionKind,
    path: &Path,
    edits: Vec<TextEdit>,
    diagnostics: Option<Vec<Diagnostic>>,
) -> CodeAction {
    let mut changes = HashMap::new();
    changes.insert(uri_for(path), edits);
    CodeAction {
        title,
        kind: Some(kind),
        diagnostics,
        edit: Some(WorkspaceEdit {
            changes: Some(changes),
            document_changes: None,
            change_annotations: None,
        }),
        command: None,
        is_preferred: None,
        disabled: None,
        data: None,
    }
}

fn extract_range_text<'a>(text: &'a str, line: &LineIndex, range: Range) -> &'a str {
    let start = line.position_to_offset(text, range.start);
    let end = line.position_to_offset(text, range.end);
    if start <= end
        && end <= text.len()
        && text.is_char_boundary(start)
        && text.is_char_boundary(end)
    {
        &text[start..end]
    } else {
        ""
    }
}

fn import_insert_position(
    file: &FileAnalysis,
    text: &str,
    line_index: &LineIndex,
    ns_block: usize,
) -> (Position, String) {
    let mut last_import: Option<&Import> = None;
    for import in &file.imports {
        if import.namespace_block == ns_block {
            if last_import.map_or(true, |last| {
                pos_cmp(import.line_range.start, last.line_range.start) != std::cmp::Ordering::Less
            }) {
                last_import = Some(import);
            }
        }
    }
    let (anchor_line, indent) = if let Some(import) = last_import {
        let end_offset = line_index.position_to_offset(text, import.line_range.end);
        let end_line = line_index.line_of_offset(end_offset.saturating_sub(1).max(0));
        let line_start = line_index.line_start_offset(end_line);
        let line_end = line_index.line_end_offset(text, end_line);
        let content = &text[line_start..line_end];
        let indent: String = content
            .chars()
            .take_while(|ch| *ch == ' ' || *ch == '\t')
            .collect();
        (end_line, indent)
    } else if let Some(block) = file.namespaces.get(ns_block) {
        if let Some(name_range) = block.name_range {
            let line_no = name_range.start.line as usize;
            let line_start = line_index.line_start_offset(line_no);
            let line_end = line_index.line_end_offset(text, line_no);
            let content = &text[line_start..line_end];
            let indent: String = content
                .chars()
                .take_while(|ch| *ch == ' ' || *ch == '\t')
                .collect();
            (line_no, indent)
        } else {
            (0, String::new())
        }
    } else {
        (0, String::new())
    };
    let end_of_line = line_index.line_end_offset(text, anchor_line);
    (line_index.offset_to_position(text, end_of_line), indent)
}

pub(crate) fn code_actions(
    state: &mut EngineState,
    target: Target,
    path: &Path,
    range: Range,
    diagnostics: &[Diagnostic],
) -> Vec<CodeAction> {
    state.index.ensure_lookup();
    let file = target.analysis.clone();
    let text = &target.text;
    let line_index = &target.line;
    let mut actions = Vec::new();

    // 1. Import unresolved class(es).
    let mut class_refs: Vec<&Ref> = Vec::new();
    for reference in &file.refs {
        if let RefKind::Class { role, .. } = &reference.kind {
            if matches!(role, ClassRole::ImportName | ClassRole::ImportedAlias) {
                continue;
            }
        } else {
            continue;
        }
        let in_range = ranges_overlap(reference.range, range);
        let in_diagnostic = diagnostics.iter().any(|diag| {
            ranges_overlap(reference.range, diag.range)
                || (diag.range.start == diag.range.end
                    && (position_in_range(diag.range.start, reference.range)
                        || position_in_range_strict(diag.range.start, reference.range)))
        });
        if in_range || in_diagnostic {
            class_refs.push(reference);
        }
    }
    let mut seen_actions: HashSet<String> = HashSet::new();
    for reference in class_refs {
        let RefKind::Class { fqn, .. } = &reference.kind else {
            continue;
        };
        if state.index.find_type(fqn).is_some()
            || builtins::lookup_class(last_segment(fqn)).is_some()
        {
            continue;
        }
        let full_text = extract_range_text(text, line_index, reference.full_range);
        let short = full_text
            .trim()
            .trim_start_matches('\\')
            .rsplit('\\')
            .next()
            .unwrap_or("")
            .trim();
        if short.is_empty() || !is_valid_ident(short) {
            continue;
        }
        let candidates = state.index.find_by_short(short);
        let mut seen_fqn = HashSet::new();
        for (_, candidate) in candidates {
            if !seen_fqn.insert(candidate.fqn.to_ascii_lowercase()) {
                continue;
            }
            if candidate.fqn.eq_ignore_ascii_case(fqn) {
                continue;
            }
            let ns_block = file.namespace_block_at(reference.range.start);
            // Import action.
            let action_key = format!("import:{}:{}", reference.range.start.line, candidate.fqn);
            if seen_actions.insert(action_key) {
                let (position, indent) = import_insert_position(&file, text, line_index, ns_block);
                let alias_part =
                    if candidate.name != short && candidate.name != last_segment(&candidate.fqn) {
                        String::new()
                    } else if used_alias_conflict(&file, ns_block, short, &candidate.fqn) {
                        format!(" as {}", candidate.name)
                    } else {
                        String::new()
                    };
                let _ = alias_part;
                let edit = TextEdit {
                    range: Range::new(position, position),
                    new_text: format!("\n{}use {};", indent, candidate.fqn),
                };
                actions.push(make_action(
                    format!("Import {}", candidate.fqn),
                    CodeActionKind::QUICKFIX,
                    path,
                    vec![edit],
                    None,
                ));
            }
            // Fully qualified name action.
            let fq_key = format!(
                "fqcn:{}:{}:{}",
                reference.range.start.line, reference.range.start.character, candidate.fqn
            );
            if seen_actions.insert(fq_key) {
                let edit = TextEdit {
                    range: reference.full_range,
                    new_text: format!("\\{}", candidate.fqn),
                };
                actions.push(make_action(
                    format!("Use fully qualified name \\{}", candidate.fqn),
                    CodeActionKind::QUICKFIX,
                    path,
                    vec![edit],
                    None,
                ));
            }
        }
    }

    // 2. Remove unused imports.
    let unused: Vec<&Import> = file.imports.iter().filter(|import| !import.used).collect();
    if !unused.is_empty() {
        let mut edits = Vec::new();
        let mut handled_declarations: HashSet<(u32, u32)> = HashSet::new();
        let mut grouped_counts: HashMap<(u32, u32), (usize, usize)> = HashMap::new();
        for import in &file.imports {
            let key = (
                import.full_range.start.line,
                import.full_range.start.character,
            );
            let entry = grouped_counts.entry(key).or_insert((0, 0));
            entry.0 += 1;
            if !import.used {
                entry.1 += 1;
            }
        }
        for import in &unused {
            let key = (
                import.full_range.start.line,
                import.full_range.start.character,
            );
            let (total, unused_count) = grouped_counts.get(&key).copied().unwrap_or((1, 1));
            if !import.grouped && total == 1 {
                if handled_declarations.insert(key) {
                    edits.push(TextEdit {
                        range: import.line_range,
                        new_text: String::new(),
                    });
                }
            } else if import.grouped && total == unused_count {
                if handled_declarations.insert(key) {
                    edits.push(TextEdit {
                        range: import.line_range,
                        new_text: String::new(),
                    });
                }
            } else {
                // Multiple clauses on one declaration: remove the clause text.
                let mut range = import.clause_range;
                // Extend to the following comma if present in source.
                let end_offset = line_index.position_to_offset(text, range.end);
                let rest = &text[end_offset.min(text.len())..];
                if rest.trim_start().starts_with(',') {
                    let trimmed = rest.trim_start();
                    let commas = rest.len() - trimmed.len();
                    let extra = commas + 1;
                    let new_end = end_offset + extra;
                    if text.is_char_boundary(new_end) {
                        range.end = line_index.offset_to_position(text, new_end);
                    }
                }
                edits.push(TextEdit {
                    range,
                    new_text: String::new(),
                });
            }
        }
        if !edits.is_empty() {
            actions.push(make_action(
                "Remove unused imports".to_string(),
                CodeActionKind::QUICKFIX,
                path,
                edits,
                None,
            ));
        }
    }

    // 3. Sort imports (simple single-line use statements).
    let mut by_block: BTreeMap<usize, Vec<&Import>> = BTreeMap::new();
    for import in &file.imports {
        if import.grouped {
            continue;
        }
        if import.full_range.start.line != import.full_range.end.line
            && import.full_range.end.character > import.full_range.start.character
        {
            // Multi-line declaration; skip.
            if import.full_range.start.line != import.full_range.end.line {
                continue;
            }
        }
        by_block
            .entry(import.namespace_block)
            .or_default()
            .push(import);
    }
    for (_, imports) in by_block {
        let mut unique_lines: BTreeMap<u32, (&Import, String)> = BTreeMap::new();
        for import in imports {
            let line_no = import.line_range.start.line;
            let start = line_index.line_start_offset(line_no as usize);
            let end = line_index.line_end_offset(text, line_no as usize);
            let line_text = text.get(start..end).unwrap_or("").to_string();
            unique_lines.entry(line_no).or_insert((import, line_text));
        }
        if unique_lines.len() < 2 {
            continue;
        }
        let entries: Vec<(&Import, String, u32)> = unique_lines
            .into_iter()
            .map(|(line_no, (import, text_line))| (import, text_line, line_no))
            .collect();
        let mut sorted = entries.clone();
        sorted.sort_by(|a, b| {
            a.0.fqn
                .to_ascii_lowercase()
                .cmp(&b.0.fqn.to_ascii_lowercase())
                .then_with(|| a.1.cmp(&b.1))
        });
        let original_lines: Vec<String> = entries.iter().map(|(_, line, _)| line.clone()).collect();
        let sorted_lines: Vec<String> = sorted.iter().map(|(_, line, _)| line.clone()).collect();
        if original_lines == sorted_lines {
            continue;
        }
        let first_line = entries.iter().map(|(_, _, line)| *line).min().unwrap();
        let last_line = entries.iter().map(|(_, _, line)| *line).max().unwrap();
        let start_offset = line_index.line_start_offset(first_line as usize);
        let end_offset = line_index.line_start_offset((last_line + 1) as usize);
        let end_offset = end_offset.min(text.len());
        let range = line_index.range(text, start_offset, end_offset);
        let new_text = sorted_lines.join("\n")
            + if text[start_offset..end_offset].ends_with('\n') || end_offset == text.len() {
                if end_offset == text.len() && !text.ends_with('\n') {
                    ""
                } else if text[start_offset..end_offset].ends_with('\n') {
                    "\n"
                } else {
                    ""
                }
            } else {
                ""
            };
        let new_text = if new_text.is_empty() && !sorted_lines.is_empty() {
            sorted_lines.join("\n")
        } else {
            new_text
        };
        actions.push(make_action(
            "Sort imports".to_string(),
            CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
            path,
            vec![TextEdit { range, new_text }],
            None,
        ));
    }

    actions
}

fn used_alias_conflict(file: &FileAnalysis, ns_block: usize, alias: &str, fqn: &str) -> bool {
    file.namespaces
        .get(ns_block)
        .and_then(|block| block.imports.class.get(&alias.to_ascii_lowercase()))
        .map(|existing| !existing.eq_ignore_ascii_case(fqn))
        .unwrap_or(false)
}
