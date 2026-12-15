//! Symbol model, PHPDoc parsing and a small PHP type expression parser.

use std::collections::HashMap;
use std::path::PathBuf;

use lsp_types::{Diagnostic, Position, Range};
use serde::{Deserialize, Serialize};

use crate::php::line::{pos_cmp, position_in_range};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeExpr {
    Named { name: String, args: Vec<TypeExpr> },
    Union(Vec<TypeExpr>),
    Intersection(Vec<TypeExpr>),
    Nullable(Box<TypeExpr>),
    Raw(String),
}

impl TypeExpr {
    pub fn parse(raw: &str) -> Self {
        let text = raw.trim();
        if text.is_empty() {
            return TypeExpr::Raw(String::new());
        }
        let text = strip_outer_parens(text);
        let parts = split_top_level(text, '|');
        if parts.len() > 1 {
            return TypeExpr::Union(parts.into_iter().map(TypeExpr::parse).collect());
        }
        let parts = split_top_level(text, '&');
        if parts.len() > 1 {
            return TypeExpr::Intersection(parts.into_iter().map(TypeExpr::parse).collect());
        }
        if let Some(rest) = text.strip_prefix('?') {
            let rest = rest.trim();
            if !rest.is_empty() {
                return TypeExpr::Nullable(Box::new(TypeExpr::parse(rest)));
            }
        }
        if let Some(inner) = text.strip_suffix("[]") {
            let inner = inner.trim();
            if !inner.is_empty() {
                return TypeExpr::Named {
                    name: "array".to_string(),
                    args: vec![TypeExpr::parse(inner)],
                };
            }
        }
        if let Some(lt) = find_top_level(text, '<') {
            if text.ends_with('>') {
                let name = text[..lt].trim();
                let inner = &text[lt + 1..text.len() - 1];
                if !name.is_empty() && balanced(text[lt..].as_bytes()) {
                    let args = split_top_level(inner, ',')
                        .into_iter()
                        .map(TypeExpr::parse)
                        .collect();
                    return TypeExpr::Named {
                        name: name.to_string(),
                        args,
                    };
                }
            }
        }
        if text.contains('{') {
            return TypeExpr::Raw(text.to_string());
        }
        TypeExpr::Named {
            name: text.to_string(),
            args: Vec::new(),
        }
    }

    pub fn render(&self) -> String {
        match self {
            TypeExpr::Named { name, args } => {
                if args.is_empty() {
                    name.clone()
                } else {
                    let rendered: Vec<String> = args.iter().map(TypeExpr::render).collect();
                    format!("{name}<{}>", rendered.join(", "))
                }
            }
            TypeExpr::Union(parts) => parts
                .iter()
                .map(TypeExpr::render)
                .collect::<Vec<_>>()
                .join("|"),
            TypeExpr::Intersection(parts) => parts
                .iter()
                .map(TypeExpr::render)
                .collect::<Vec<_>>()
                .join("&"),
            TypeExpr::Nullable(inner) => format!("?{}", inner.render()),
            TypeExpr::Raw(text) => text.clone(),
        }
    }

    pub fn substitute(&self, subst: &HashMap<String, TypeExpr>) -> TypeExpr {
        match self {
            TypeExpr::Named { name, args } => {
                if args.is_empty() {
                    if let Some(replacement) = subst.get(name) {
                        return replacement.clone();
                    }
                }
                TypeExpr::Named {
                    name: name.clone(),
                    args: args.iter().map(|arg| arg.substitute(subst)).collect(),
                }
            }
            TypeExpr::Union(parts) => {
                TypeExpr::Union(parts.iter().map(|part| part.substitute(subst)).collect())
            }
            TypeExpr::Intersection(parts) => {
                TypeExpr::Intersection(parts.iter().map(|part| part.substitute(subst)).collect())
            }
            TypeExpr::Nullable(inner) => TypeExpr::Nullable(Box::new(inner.substitute(subst))),
            TypeExpr::Raw(text) => TypeExpr::Raw(text.clone()),
        }
    }

    pub fn named_args(&self) -> Option<(&str, &[TypeExpr])> {
        match self {
            TypeExpr::Named { name, args } => Some((name, args)),
            TypeExpr::Nullable(inner) => inner.named_args(),
            _ => None,
        }
    }
}

fn strip_outer_parens(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim();
        if trimmed.starts_with('(') && trimmed.ends_with(')') {
            let inner = &trimmed[1..trimmed.len() - 1];
            if balanced_pair(trimmed.as_bytes(), b'(', b')') {
                text = inner;
                continue;
            }
        }
        return trimmed;
    }
}

fn balanced_pair(bytes: &[u8], open: u8, close: u8) -> bool {
    let mut depth = 0i32;
    for &byte in bytes {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth < 0 {
                return false;
            }
        }
    }
    depth == 0
}

fn balanced(bytes: &[u8]) -> bool {
    let mut angle = 0i32;
    let mut paren = 0i32;
    let mut brace = 0i32;
    let mut bracket = 0i32;
    for &byte in bytes {
        match byte {
            b'<' => angle += 1,
            b'>' => angle -= 1,
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'{' => brace += 1,
            b'}' => brace -= 1,
            b'[' => bracket += 1,
            b']' => bracket -= 1,
            _ => {}
        }
        if angle < 0 || paren < 0 || brace < 0 || bracket < 0 {
            return false;
        }
    }
    angle == 0 && paren == 0 && brace == 0 && bracket == 0
}

fn split_top_level(text: &str, delimiter: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth_angle = 0i32;
    let mut depth_paren = 0i32;
    let mut depth_brace = 0i32;
    let mut depth_bracket = 0i32;
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        match ch {
            '<' => depth_angle += 1,
            '>' => depth_angle -= 1,
            '(' => depth_paren += 1,
            ')' => depth_paren -= 1,
            '{' => depth_brace += 1,
            '}' => depth_brace -= 1,
            '[' => depth_bracket += 1,
            ']' => depth_bracket -= 1,
            c if c == delimiter
                && depth_angle == 0
                && depth_paren == 0
                && depth_brace == 0
                && depth_bracket == 0 =>
            {
                let part = text[start..idx].trim();
                if !part.is_empty() {
                    parts.push(part);
                }
                start = idx + c.len_utf8();
            }
            _ => {}
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn find_top_level(text: &str, needle: char) -> Option<usize> {
    let mut depth_paren = 0i32;
    let mut depth_brace = 0i32;
    let mut depth_bracket = 0i32;
    for (idx, ch) in text.char_indices() {
        match ch {
            '(' => depth_paren += 1,
            ')' => depth_paren -= 1,
            '{' => depth_brace += 1,
            '}' => depth_brace -= 1,
            '[' => depth_bracket += 1,
            ']' => depth_bracket -= 1,
            c if c == needle && depth_paren == 0 && depth_brace == 0 && depth_bracket == 0 => {
                return Some(idx);
            }
            _ => {}
        }
    }
    None
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocParam {
    pub name: String,
    pub ty: Option<String>,
    pub description: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocProperty {
    pub name: String,
    pub ty: Option<String>,
    pub description: String,
    pub readonly: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocMethod {
    pub name: String,
    pub return_type: Option<String>,
    pub params: Vec<DocParam>,
    pub description: String,
    pub is_static: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhpDoc {
    pub description: String,
    pub params: Vec<DocParam>,
    pub returns: Option<String>,
    pub vars: Vec<(Option<String>, String)>,
    pub properties: Vec<DocProperty>,
    pub methods: Vec<DocMethod>,
    pub deprecated: bool,
    pub templates: Vec<String>,
    pub extends: Vec<String>,
    pub raw: String,
}

impl PhpDoc {
    pub fn parse(comment: &str) -> Self {
        let raw = comment.to_string();
        let mut body = comment.trim();
        if let Some(rest) = body.strip_prefix("/**") {
            body = rest;
        } else if let Some(rest) = body.strip_prefix("/*") {
            body = rest;
        }
        if let Some(rest) = body.strip_suffix("*/") {
            body = rest;
        }
        let mut description_lines: Vec<String> = Vec::new();
        let mut tags: Vec<(String, String)> = Vec::new();
        let mut current_tag: Option<usize> = None;
        for line in body.lines() {
            let line = line.trim();
            let line = line.strip_prefix('*').unwrap_or(line).trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix('@') {
                let mut words = rest.splitn(2, char::is_whitespace);
                let tag = words.next().unwrap_or_default().trim().to_string();
                let value = words.next().unwrap_or_default().trim().to_string();
                tags.push((tag, value));
                current_tag = Some(tags.len() - 1);
            } else if let Some(idx) = current_tag {
                let entry = &mut tags[idx].1;
                if !entry.is_empty() {
                    entry.push(' ');
                }
                entry.push_str(line);
            } else {
                description_lines.push(line.to_string());
            }
        }
        let mut doc = PhpDoc {
            description: description_lines.join("\n").trim().to_string(),
            raw,
            ..Self::default()
        };
        for (tag, value) in tags {
            match tag.as_str() {
                "param" | "psalm-param" | "phpstan-param" => {
                    if let Some(param) = parse_doc_param(&value) {
                        doc.params.push(param);
                    }
                }
                "return" | "psalm-return" | "phpstan-return" => {
                    let (ty, _desc) = leading_type(&value);
                    doc.returns = ty;
                }
                "var" | "psalm-var" | "phpstan-var" => {
                    let (ty, name) = parse_var_tag(&value);
                    if let Some(ty) = ty {
                        doc.vars.push((name, ty));
                    }
                }
                "property" | "property-read" | "property-write" | "psalm-property"
                | "phpstan-property" => {
                    if let Some(prop) = parse_doc_property(&value, tag == "property-read") {
                        doc.properties.push(prop);
                    }
                }
                "method" | "psalm-method" | "phpstan-method" => {
                    if let Some(method) = parse_doc_method(&value) {
                        doc.methods.push(method);
                    }
                }
                "deprecated" => doc.deprecated = true,
                "template" | "template-covariant" | "template-contravariant" => {
                    if let Some(name) = value.split_whitespace().next() {
                        doc.templates.push(name.to_string());
                    }
                }
                "extends" | "implements" | "use" => {
                    if let Some(ty) = leading_type(&value).0 {
                        doc.extends.push(ty);
                    }
                }
                _ => {}
            }
        }
        doc
    }

    pub fn param_type(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|param| param.name == name)
            .and_then(|param| param.ty.as_deref())
    }

    pub fn param_doc(&self, name: &str) -> Option<&DocParam> {
        self.params.iter().find(|param| param.name == name)
    }

    pub fn var_type(&self, name: Option<&str>) -> Option<&str> {
        if let Some(name) = name {
            if let Some((_, ty)) = self
                .vars
                .iter()
                .find(|(var, _)| var.as_deref() == Some(name))
            {
                return Some(ty.as_str());
            }
        }
        self.vars
            .iter()
            .find(|(var, _)| var.is_none())
            .map(|(_, ty)| ty.as_str())
            .or_else(|| self.vars.first().map(|(_, ty)| ty.as_str()))
    }

    pub fn hover_markdown(&self) -> String {
        let mut out = String::new();
        if !self.description.is_empty() {
            out.push_str(&self.description);
        }
        if self.deprecated {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str("*@deprecated*");
        }
        out
    }
}

fn parse_doc_param(value: &str) -> Option<DocParam> {
    let text = value.trim();
    let dollar = find_dollar_identifier(text)?;
    let name = ident_at(&text[dollar + 1..]);
    if name.is_empty() {
        return None;
    }
    let ty = text[..dollar].trim();
    let description = text[dollar + 1 + name.len()..]
        .trim()
        .trim_start_matches('-')
        .trim()
        .to_string();
    Some(DocParam {
        name: name.to_string(),
        ty: if ty.is_empty() {
            None
        } else {
            Some(ty.to_string())
        },
        description,
    })
}

fn parse_var_tag(value: &str) -> (Option<String>, Option<String>) {
    let text = value.trim();
    if let Some(dollar) = find_dollar_identifier(text) {
        let name = ident_at(&text[dollar + 1..]);
        if !name.is_empty() {
            let ty = text[..dollar].trim();
            return (
                if ty.is_empty() {
                    None
                } else {
                    Some(ty.to_string())
                },
                Some(name.to_string()),
            );
        }
    }
    let (ty, _) = leading_type(text);
    (ty, None)
}

fn parse_doc_property(value: &str, readonly: bool) -> Option<DocProperty> {
    let text = value.trim();
    let dollar = find_dollar_identifier(text)?;
    let name = ident_at(&text[dollar + 1..]);
    if name.is_empty() {
        return None;
    }
    let ty = text[..dollar].trim();
    let description = text[dollar + 1 + name.len()..].trim().to_string();
    Some(DocProperty {
        name: name.to_string(),
        ty: if ty.is_empty() {
            None
        } else {
            Some(ty.to_string())
        },
        description,
        readonly,
    })
}

fn parse_doc_method(value: &str) -> Option<DocMethod> {
    let mut text = value.trim();
    let mut is_static = false;
    if let Some(rest) = text.strip_prefix("static ") {
        is_static = true;
        text = rest.trim();
    }
    let (before, params_part, after) = if let Some(open) = text.find('(') {
        let mut depth = 0i32;
        let mut close = None;
        for (offset, ch) in text[open..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close?;
        (
            text[..open].trim(),
            &text[open + 1..close],
            text[close + 1..].trim(),
        )
    } else {
        (text, "", "")
    };
    let mut words: Vec<&str> = before.split_whitespace().collect();
    let method_name = words.pop()?;
    let method_name = method_name.trim_start_matches('&');
    if method_name.is_empty() {
        return None;
    }
    let return_type = if words.is_empty() {
        None
    } else {
        Some(words.join(" "))
    };
    let mut params = Vec::new();
    for part in split_top_level(params_part, ',') {
        if let Some(param) = parse_doc_param(part) {
            params.push(param);
        } else {
            let name = param_name_without_dollar(part);
            if !name.is_empty() {
                let (ty, _) = leading_type(part);
                params.push(DocParam {
                    name,
                    ty,
                    description: String::new(),
                });
            }
        }
    }
    Some(DocMethod {
        name: method_name.to_string(),
        return_type,
        params,
        description: after.to_string(),
        is_static,
    })
}

fn param_name_without_dollar(part: &str) -> String {
    let trimmed = part.trim();
    if let Some(rest) = trimmed.strip_prefix('$') {
        return ident_at(rest).to_string();
    }
    let text = trimmed.trim_start_matches("...").trim();
    let (_, rest) = leading_type(text);
    if let Some(rest) = rest
        .trim_start_matches(|c: char| c == '&' || c == '.')
        .trim()
        .strip_prefix('$')
    {
        ident_at(rest).to_string()
    } else {
        String::new()
    }
}

fn find_dollar_identifier(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] == b'$' {
            let next = idx + 1;
            if next < bytes.len() && is_ident_start_byte(bytes[next]) {
                // Must be a token boundary before `$`.
                if idx == 0 || !is_ident_continue_byte(bytes[idx - 1]) {
                    return Some(idx);
                }
            }
        }
        idx += 1;
    }
    None
}

fn is_ident_start_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphabetic() || byte >= 0x80
}

fn is_ident_continue_byte(byte: u8) -> bool {
    is_ident_start_byte(byte) || byte.is_ascii_digit()
}

fn ident_at(text: &str) -> &str {
    let end = text
        .char_indices()
        .find(|(_, ch)| !(ch.is_alphanumeric() || *ch == '_' || (*ch as u32) >= 0x80))
        .map(|(idx, _)| idx)
        .unwrap_or(text.len());
    &text[..end]
}

fn leading_type(text: &str) -> (Option<String>, &str) {
    let trimmed = text.trim_start();
    if trimmed.is_empty() {
        return (None, "");
    }
    let mut angle = 0i32;
    let mut paren = 0i32;
    let mut brace = 0i32;
    let mut bracket = 0i32;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '<' => angle += 1,
            '>' => angle -= 1,
            '(' => paren += 1,
            ')' => paren -= 1,
            '{' => brace += 1,
            '}' => brace -= 1,
            '[' => bracket += 1,
            ']' => bracket -= 1,
            c if c.is_whitespace() && angle == 0 && paren == 0 && brace == 0 && bracket == 0 => {
                let ty = trimmed[..idx].trim();
                return (
                    if ty.is_empty() {
                        None
                    } else {
                        Some(ty.to_string())
                    },
                    trimmed[idx..].trim(),
                );
            }
            _ => {}
        }
    }
    let ty = trimmed.trim();
    (
        if ty.is_empty() {
            None
        } else {
            Some(ty.to_string())
        },
        "",
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeKind {
    Class,
    Interface,
    Trait,
    Enum,
}

impl TypeKind {
    pub fn keyword(&self) -> &'static str {
        match self {
            TypeKind::Class => "class",
            TypeKind::Interface => "interface",
            TypeKind::Trait => "trait",
            TypeKind::Enum => "enum",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub name_range: Range,
    pub type_native: Option<String>,
    pub doc_type: Option<String>,
    pub doc_description: Option<String>,
    pub default: Option<String>,
    pub variadic: bool,
    pub by_ref: bool,
    pub promoted: bool,
    pub visibility: Option<String>,
}

impl Param {
    pub fn display_type(&self) -> Option<&str> {
        self.doc_type.as_deref().or(self.type_native.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemberKind {
    Method,
    Property,
    Constant,
    EnumCase,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberDecl {
    pub kind: MemberKind,
    pub name: String,
    pub name_range: Range,
    pub full_range: Range,
    pub doc: PhpDoc,
    pub type_native: Option<String>,
    pub type_doc: Option<String>,
    pub params: Vec<Param>,
    pub static_modifier: bool,
    pub visibility: Option<String>,
    pub abstract_modifier: bool,
    pub is_virtual: bool,
    pub value: Option<String>,
    pub class_fqn: String,
    pub namespace_block: usize,
}

impl MemberDecl {
    pub fn return_type_raw(&self) -> Option<&str> {
        self.type_doc.as_deref().or(self.type_native.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeDecl {
    pub kind: TypeKind,
    pub name: String,
    pub fqn: String,
    pub name_range: Range,
    pub full_range: Range,
    pub namespace: Option<String>,
    pub namespace_block: usize,
    pub doc: PhpDoc,
    pub parents: Vec<String>,
    pub implements: Vec<String>,
    pub traits: Vec<String>,
    pub members: Vec<MemberDecl>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionDecl {
    pub name: String,
    pub fqn: String,
    pub namespace: Option<String>,
    pub namespace_block: usize,
    pub name_range: Range,
    pub full_range: Range,
    pub params: Vec<Param>,
    pub return_type_native: Option<String>,
    pub doc: PhpDoc,
}

impl FunctionDecl {
    pub fn return_type_raw(&self) -> Option<&str> {
        self.doc
            .returns
            .as_deref()
            .or(self.return_type_native.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstDecl {
    pub name: String,
    pub fqn: String,
    pub namespace: Option<String>,
    pub namespace_block: usize,
    pub name_range: Range,
    pub full_range: Range,
    pub type_native: Option<String>,
    pub type_doc: Option<String>,
    pub doc: PhpDoc,
    pub value: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportKind {
    Class,
    Function,
    Const,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    pub kind: ImportKind,
    pub fqn: String,
    pub alias: String,
    pub imported_name: String,
    pub explicit_alias: bool,
    pub namespace_block: usize,
    pub imported_range: Range,
    pub alias_range: Option<Range>,
    pub full_range: Range,
    pub clause_range: Range,
    pub line_range: Range,
    pub used: bool,
    pub grouped: bool,
    pub group_prefix: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportMaps {
    pub class: HashMap<String, String>,
    pub function: HashMap<String, String>,
    pub constant: HashMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespaceBlock {
    pub name: Option<String>,
    pub name_range: Option<Range>,
    pub range: Range,
    pub imports: ImportMaps,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClassRole {
    /// Explicit FQN, namespace-prefixed or same-namespace short name.
    Qualified,
    /// Resolved through an implicit import (`use Foo\Bar;`).
    ImportedImplicit,
    /// Resolved through an explicit alias (`use Foo\Bar as Baz;`).
    ImportedAlias,
    /// The imported name token inside a `use` clause.
    ImportName,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefKind {
    Class {
        fqn: String,
        role: ClassRole,
    },
    Function {
        name: String,
        candidates: Vec<String>,
    },
    Method {
        name: String,
        receiver: ExprRef,
    },
    Property {
        name: String,
        receiver: ExprRef,
    },
    StaticMethod {
        name: String,
        class: String,
    },
    StaticProperty {
        name: String,
        class: String,
    },
    ClassConstant {
        name: String,
        class: String,
    },
    Constant {
        name: String,
        candidates: Vec<String>,
    },
    Variable {
        name: String,
        scope_id: u32,
        declaration: bool,
    },
    This {
        scope_id: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ref {
    pub kind: RefKind,
    pub range: Range,
    pub full_range: Range,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExprRef {
    This {
        scope_id: u32,
    },
    Variable {
        name: String,
        scope_id: u32,
    },
    New {
        class: String,
    },
    StaticClass {
        class: String,
    },
    FunctionCall {
        name: String,
        candidates: Vec<String>,
    },
    StaticMethodCall {
        class: String,
        method: String,
    },
    MethodCall {
        receiver: Box<ExprRef>,
        method: String,
    },
    PropertyAccess {
        receiver: Box<ExprRef>,
        property: String,
    },
    ClassConst {
        class: String,
        name: String,
    },
    ElementOf(Box<ExprRef>),
    Literal(String),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub id: u32,
    pub range: Range,
    pub class_fqn: Option<String>,
    pub parent_fqn: Option<String>,
    pub namespace_block: usize,
    pub params: Vec<Param>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VarAssignment {
    pub scope_id: u32,
    pub name: String,
    pub position: Position,
    pub rhs: ExprRef,
    pub explicit_type: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileAnalysis {
    pub path: PathBuf,
    pub namespaces: Vec<NamespaceBlock>,
    pub imports: Vec<Import>,
    pub types: Vec<TypeDecl>,
    pub functions: Vec<FunctionDecl>,
    pub constants: Vec<ConstDecl>,
    pub refs: Vec<Ref>,
    pub scopes: Vec<Scope>,
    pub assignments: Vec<VarAssignment>,
    pub diagnostics: Vec<Diagnostic>,
}

impl FileAnalysis {
    pub fn namespace_block_at(&self, position: Position) -> usize {
        let mut best: Option<(usize, Position)> = None;
        for (idx, block) in self.namespaces.iter().enumerate() {
            if position_in_range(position, block.range) {
                let score = block.range.start;
                if best.map_or(true, |(_, best_start)| {
                    pos_cmp(score, best_start) != std::cmp::Ordering::Less
                }) {
                    best = Some((idx, score));
                }
            }
        }
        best.map(|(idx, _)| idx).unwrap_or(0)
    }

    pub fn namespace_name_at(&self, position: Position) -> Option<String> {
        let idx = self.namespace_block_at(position);
        self.namespaces
            .get(idx)
            .and_then(|block| block.name.clone())
    }

    pub fn scope_at(&self, position: Position) -> u32 {
        let mut best: Option<(u32, Position)> = None;
        for scope in &self.scopes {
            if position_in_range(position, scope.range) {
                if best.map_or(true, |(_, start)| {
                    pos_cmp(scope.range.start, start) != std::cmp::Ordering::Less
                }) {
                    best = Some((scope.id, scope.range.start));
                }
            }
        }
        best.map(|(id, _)| id).unwrap_or(0)
    }

    pub fn scope_by_id(&self, id: u32) -> Option<&Scope> {
        self.scopes.iter().find(|scope| scope.id == id)
    }

    pub fn class_at(&self, position: Position) -> Option<&TypeDecl> {
        let mut best: Option<&TypeDecl> = None;
        for ty in &self.types {
            if position_in_range(position, ty.full_range) {
                if best.map_or(true, |current| {
                    pos_cmp(ty.full_range.start, current.full_range.start)
                        != std::cmp::Ordering::Less
                }) {
                    best = Some(ty);
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_phpdoc_tags_and_types() {
        let doc = PhpDoc::parse(
            r#"/**
             * Summary line.
             *
             * @param array<int, User> $users The users
             * @param ?string $name
             * @return list<User>|null
             * @var Collection<User> $items
             * @property string $title Title
             * @property-read int $id
             * @method static Foo make(int $x)
             * @deprecated use other
             * @template T
             */"#,
        );
        assert_eq!(doc.description, "Summary line.");
        assert_eq!(doc.param_type("users"), Some("array<int, User>"));
        assert_eq!(
            doc.param_doc("name").and_then(|p| p.ty.as_deref()),
            Some("?string")
        );
        assert_eq!(doc.returns.as_deref(), Some("list<User>|null"));
        assert_eq!(doc.var_type(Some("items")), Some("Collection<User>"));
        assert_eq!(doc.properties.len(), 2);
        assert_eq!(doc.properties[0].name, "title");
        assert!(doc.properties[1].readonly);
        assert_eq!(doc.methods[0].name, "make");
        assert!(doc.methods[0].is_static);
        assert_eq!(doc.methods[0].params[0].name, "x");
        assert!(doc.deprecated);
        assert_eq!(doc.templates, vec!["T"]);
    }

    #[test]
    fn parses_and_renders_type_expressions() {
        let ty = TypeExpr::parse("?array<string, list<User>>|null");
        match &ty {
            TypeExpr::Union(parts) => {
                assert!(matches!(parts[0], TypeExpr::Nullable(_)));
                assert_eq!(
                    parts[1],
                    TypeExpr::Named {
                        name: "null".into(),
                        args: vec![]
                    }
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        let raw = TypeExpr::parse("array<string, int>");
        match raw {
            TypeExpr::Named { name, args } => {
                assert_eq!(name, "array");
                assert_eq!(args.len(), 2);
            }
            other => panic!("unexpected {other:?}"),
        }
        let mut subst = HashMap::new();
        subst.insert("T".to_string(), TypeExpr::parse("User"));
        assert_eq!(
            TypeExpr::parse("list<T>").substitute(&subst).render(),
            "list<User>"
        );
        assert_eq!(TypeExpr::parse("int|string").render(), "int|string");
    }
}
