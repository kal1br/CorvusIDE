//! Name/type resolution, class hierarchy member lookup and variable inference.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use lsp_types::Position;

use crate::php::builtins;
use crate::php::index::ProjectIndex;
use crate::php::line::pos_cmp;
use crate::php::model::*;

pub type Substitution = HashMap<String, ResolvedType>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedType {
    pub expr: TypeExpr,
    pub display: String,
    pub class_fqn: Option<String>,
    pub alternatives: Vec<String>,
}

impl ResolvedType {
    pub fn class(fqn: &str) -> Self {
        Self {
            expr: TypeExpr::Named {
                name: fqn.to_string(),
                args: Vec::new(),
            },
            display: fqn.to_string(),
            class_fqn: Some(fqn.to_string()),
            alternatives: vec![fqn.to_string()],
        }
    }
}

fn is_primitive(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "int"
            | "integer"
            | "float"
            | "double"
            | "string"
            | "bool"
            | "boolean"
            | "array"
            | "object"
            | "mixed"
            | "void"
            | "never"
            | "null"
            | "false"
            | "true"
            | "callable"
            | "iterable"
            | "resource"
            | "scalar"
            | "numeric"
            | "list"
            | "class-string"
            | "non-empty-string"
            | "non-empty-array"
            | "positive-int"
            | "negative-int"
            | "int-mask"
            | "key-of"
            | "value-of"
            | "callable-string"
            | "numeric-string"
            | "literal-string"
            | "self"
            | "static"
            | "parent"
            | "$this"
    )
}

pub fn resolve_class_name_in_file(
    file: &FileAnalysis,
    namespace_block: usize,
    raw: &str,
) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('\\') {
        return rest.to_string();
    }
    if raw.len() >= 10
        && raw
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("namespace\\"))
    {
        let rest = raw[10..].trim_start_matches('\\');
        let ns = file
            .namespaces
            .get(namespace_block)
            .and_then(|b| b.name.clone());
        return match ns {
            Some(ns) if !ns.is_empty() => {
                if rest.is_empty() {
                    ns
                } else {
                    format!("{}\\{}", ns, rest)
                }
            }
            _ => rest.to_string(),
        };
    }
    let first = raw.split('\\').next().unwrap_or(raw);
    let lower = first.to_ascii_lowercase();
    if let Some(fqn) = file
        .namespaces
        .get(namespace_block)
        .and_then(|block| block.imports.class.get(&lower))
    {
        let rest = raw[first.len()..].trim_start_matches('\\');
        return if rest.is_empty() {
            fqn.clone()
        } else {
            format!("{}\\{}", fqn, rest)
        };
    }
    match file
        .namespaces
        .get(namespace_block)
        .and_then(|block| block.name.clone())
    {
        Some(ns) if !ns.is_empty() => format!("{}\\{}", ns, raw),
        _ => raw.to_string(),
    }
}

pub fn resolve_type_string(
    index: &ProjectIndex,
    file: &FileAnalysis,
    raw: &str,
    namespace_block: usize,
    class_fqn: Option<&str>,
    parent_fqn: Option<&str>,
) -> ResolvedType {
    let expr = TypeExpr::parse(raw);
    resolve_type_expr(
        index,
        file,
        &expr,
        namespace_block,
        class_fqn,
        parent_fqn,
        &HashMap::new(),
    )
}

pub fn resolve_type_expr(
    index: &ProjectIndex,
    file: &FileAnalysis,
    expr: &TypeExpr,
    namespace_block: usize,
    class_fqn: Option<&str>,
    parent_fqn: Option<&str>,
    subst: &Substitution,
) -> ResolvedType {
    match expr {
        TypeExpr::Named { name, args } => {
            if args.is_empty() {
                if let Some(replacement) = subst.get(name) {
                    return replacement.clone();
                }
            }
            let resolved_args: Vec<TypeExpr> = args
                .iter()
                .map(|arg| {
                    resolve_type_expr(
                        index,
                        file,
                        arg,
                        namespace_block,
                        class_fqn,
                        parent_fqn,
                        subst,
                    )
                    .expr
                })
                .collect();
            let lower = name.to_ascii_lowercase();
            let (resolved_name, cls) = if lower == "self" || lower == "static" || lower == "$this" {
                match class_fqn {
                    Some(class) => (class.to_string(), Some(class.to_string())),
                    None => (name.clone(), None),
                }
            } else if lower == "parent" {
                match parent_fqn {
                    Some(parent) => (parent.to_string(), Some(parent.to_string())),
                    None => (name.clone(), None),
                }
            } else if is_primitive(name) {
                (name.clone(), None)
            } else {
                let fqn = resolve_class_name_in_file(file, namespace_block, name);
                let class = if index.find_type(&fqn).is_some()
                    || builtins::lookup_class(last_segment(&fqn)).is_some()
                {
                    Some(fqn.clone())
                } else {
                    Some(fqn.clone())
                };
                (fqn, class)
            };
            let resolved_expr = TypeExpr::Named {
                name: resolved_name.clone(),
                args: resolved_args,
            };
            let display = resolved_expr.render();
            ResolvedType {
                expr: resolved_expr,
                display,
                alternatives: cls.iter().cloned().collect(),
                class_fqn: cls,
            }
        }
        TypeExpr::Union(parts) => {
            let resolved: Vec<ResolvedType> = parts
                .iter()
                .map(|part| {
                    resolve_type_expr(
                        index,
                        file,
                        part,
                        namespace_block,
                        class_fqn,
                        parent_fqn,
                        subst,
                    )
                })
                .collect();
            let mut alternatives = Vec::new();
            for item in &resolved {
                for alt in &item.alternatives {
                    if !alternatives
                        .iter()
                        .any(|a: &String| a.eq_ignore_ascii_case(alt))
                    {
                        alternatives.push(alt.clone());
                    }
                }
            }
            let class = resolved.iter().find_map(|item| item.class_fqn.clone());
            let expr = TypeExpr::Union(resolved.iter().map(|i| i.expr.clone()).collect());
            ResolvedType {
                display: expr.render(),
                expr,
                class_fqn: class,
                alternatives,
            }
        }
        TypeExpr::Intersection(parts) => {
            let resolved: Vec<ResolvedType> = parts
                .iter()
                .map(|part| {
                    resolve_type_expr(
                        index,
                        file,
                        part,
                        namespace_block,
                        class_fqn,
                        parent_fqn,
                        subst,
                    )
                })
                .collect();
            let mut alternatives = Vec::new();
            for item in &resolved {
                for alt in &item.alternatives {
                    if !alternatives
                        .iter()
                        .any(|a: &String| a.eq_ignore_ascii_case(alt))
                    {
                        alternatives.push(alt.clone());
                    }
                }
            }
            let class = resolved.iter().find_map(|item| item.class_fqn.clone());
            let expr = TypeExpr::Intersection(resolved.iter().map(|i| i.expr.clone()).collect());
            ResolvedType {
                display: expr.render(),
                expr,
                class_fqn: class,
                alternatives,
            }
        }
        TypeExpr::Nullable(inner) => {
            let inner_resolved = resolve_type_expr(
                index,
                file,
                inner,
                namespace_block,
                class_fqn,
                parent_fqn,
                subst,
            );
            let expr = TypeExpr::Nullable(Box::new(inner_resolved.expr.clone()));
            ResolvedType {
                display: format!("?{}", inner_resolved.display),
                expr,
                class_fqn: inner_resolved.class_fqn,
                alternatives: inner_resolved.alternatives,
            }
        }
        TypeExpr::Raw(text) => ResolvedType {
            expr: TypeExpr::Raw(text.clone()),
            display: text.clone(),
            class_fqn: None,
            alternatives: Vec::new(),
        },
    }
}

pub fn resolved_from_expr(index: &ProjectIndex, expr: &TypeExpr) -> ResolvedType {
    match expr {
        TypeExpr::Named { name, args } => {
            let is_class = !is_primitive(name)
                && (index.find_type(name).is_some()
                    || builtins::lookup_class(last_segment(name)).is_some()
                    || name.contains('\\')
                    || name.chars().next().is_some_and(|c| c.is_uppercase()));
            let resolved_args: Vec<TypeExpr> = args
                .iter()
                .map(|arg| resolved_from_expr(index, arg).expr)
                .collect();
            let resolved_expr = TypeExpr::Named {
                name: name.clone(),
                args: resolved_args,
            };
            ResolvedType {
                display: resolved_expr.render(),
                expr: resolved_expr,
                class_fqn: if is_class { Some(name.clone()) } else { None },
                alternatives: if is_class {
                    vec![name.clone()]
                } else {
                    Vec::new()
                },
            }
        }
        TypeExpr::Union(parts) => {
            let resolved: Vec<ResolvedType> = parts
                .iter()
                .map(|part| resolved_from_expr(index, part))
                .collect();
            let alternatives: Vec<String> = resolved
                .iter()
                .flat_map(|item| item.alternatives.clone())
                .collect();
            let class = resolved.iter().find_map(|item| item.class_fqn.clone());
            let expr = TypeExpr::Union(resolved.iter().map(|i| i.expr.clone()).collect());
            ResolvedType {
                display: expr.render(),
                expr,
                class_fqn: class,
                alternatives,
            }
        }
        TypeExpr::Intersection(parts) => {
            let resolved: Vec<ResolvedType> = parts
                .iter()
                .map(|part| resolved_from_expr(index, part))
                .collect();
            let alternatives: Vec<String> = resolved
                .iter()
                .flat_map(|item| item.alternatives.clone())
                .collect();
            let class = resolved.iter().find_map(|item| item.class_fqn.clone());
            let expr = TypeExpr::Intersection(resolved.iter().map(|i| i.expr.clone()).collect());
            ResolvedType {
                display: expr.render(),
                expr,
                class_fqn: class,
                alternatives,
            }
        }
        TypeExpr::Nullable(inner) => {
            let inner = resolved_from_expr(index, inner);
            let expr = TypeExpr::Nullable(Box::new(inner.expr.clone()));
            ResolvedType {
                display: format!("?{}", inner.display),
                expr,
                class_fqn: inner.class_fqn,
                alternatives: inner.alternatives,
            }
        }
        TypeExpr::Raw(text) => ResolvedType {
            expr: TypeExpr::Raw(text.clone()),
            display: text.clone(),
            class_fqn: None,
            alternatives: Vec::new(),
        },
    }
}

pub fn last_segment(fqn: &str) -> &str {
    fqn.rsplit('\\').next().unwrap_or(fqn)
}

pub fn substitution_for_receiver(
    index: &ProjectIndex,
    receiver: &ResolvedType,
    decl: &TypeDecl,
) -> Substitution {
    let mut subst = HashMap::new();
    if decl.doc.templates.is_empty() {
        return subst;
    }
    if let Some((name, args)) = receiver.expr.named_args() {
        if decl.fqn.eq_ignore_ascii_case(name) && args.len() == decl.doc.templates.len() {
            for (template, arg) in decl.doc.templates.iter().zip(args.iter()) {
                subst.insert(template.clone(), resolved_from_expr(index, arg));
            }
        }
    }
    subst
}

#[derive(Clone, Debug)]
pub struct FoundMember {
    pub member: MemberDecl,
    pub owner_fqn: String,
    pub owner_path: PathBuf,
    pub owner_type: TypeDecl,
    pub subst: Substitution,
}

fn member_name_matches(kind: &MemberKind, candidate: &str, query: &str) -> bool {
    match kind {
        MemberKind::Method => candidate.eq_ignore_ascii_case(query),
        _ => candidate == query,
    }
}

fn member_kind_allowed(member: &MemberDecl, expected: &[MemberKind], static_only: bool) -> bool {
    if !expected.iter().any(|kind| kind == &member.kind) {
        return false;
    }
    if static_only
        && !matches!(member.kind, MemberKind::Constant | MemberKind::EnumCase)
        && !member.static_modifier
    {
        return false;
    }
    true
}

fn subst_for_parent(
    index: &ProjectIndex,
    owner_file: &FileAnalysis,
    owner: &TypeDecl,
    parent_fqn: &str,
    current_subst: &Substitution,
) -> Substitution {
    let Some((_, parent)) = index.find_type(parent_fqn) else {
        return HashMap::new();
    };
    if parent.doc.templates.is_empty() {
        return HashMap::new();
    }
    for tag in &owner.doc.extends {
        let expr = TypeExpr::parse(tag);
        let resolved = resolve_type_expr(
            index,
            owner_file,
            &expr,
            owner.namespace_block,
            Some(&owner.fqn),
            owner.parents.first().map(|s| s.as_str()),
            current_subst,
        );
        if let Some((name, args)) = resolved.expr.named_args() {
            if name.eq_ignore_ascii_case(parent_fqn) && args.len() == parent.doc.templates.len() {
                let mut subst = HashMap::new();
                for (template, arg) in parent.doc.templates.iter().zip(args.iter()) {
                    subst.insert(template.clone(), resolved_from_expr(index, arg));
                }
                return subst;
            }
        }
    }
    let mut subst = HashMap::new();
    for template in &parent.doc.templates {
        if let Some(value) = current_subst.get(template) {
            subst.insert(template.clone(), value.clone());
        }
    }
    subst
}

fn search_member(
    index: &ProjectIndex,
    class_fqn: &str,
    name: &str,
    expected: &[MemberKind],
    static_only: bool,
    subst: Substitution,
    visited: &mut HashSet<String>,
) -> Option<FoundMember> {
    let lower = class_fqn.to_ascii_lowercase();
    if !visited.insert(lower) {
        return None;
    }
    let (path, ty) = index.find_type(class_fqn)?;
    let owner_file = index.get(&path)?;
    for member in &ty.members {
        if member_name_matches(&member.kind, &member.name, name)
            && member_kind_allowed(member, expected, static_only)
        {
            return Some(FoundMember {
                member: member.clone(),
                owner_fqn: ty.fqn.clone(),
                owner_path: path.clone(),
                owner_type: ty.clone(),
                subst,
            });
        }
    }
    for trait_fqn in &ty.traits {
        let trait_subst = subst_for_parent(index, owner_file, &ty, trait_fqn, &subst);
        if let Some(found) = search_member(
            index,
            trait_fqn,
            name,
            expected,
            static_only,
            trait_subst,
            visited,
        ) {
            return Some(found);
        }
    }
    for parent_fqn in &ty.parents {
        let parent_subst = subst_for_parent(index, owner_file, &ty, parent_fqn, &subst);
        if let Some(found) = search_member(
            index,
            parent_fqn,
            name,
            expected,
            static_only,
            parent_subst,
            visited,
        ) {
            return Some(found);
        }
    }
    for interface_fqn in &ty.implements {
        let interface_subst = subst_for_parent(index, owner_file, &ty, interface_fqn, &subst);
        if let Some(found) = search_member(
            index,
            interface_fqn,
            name,
            expected,
            static_only,
            interface_subst,
            visited,
        ) {
            return Some(found);
        }
    }
    None
}

pub fn lookup_member(
    index: &ProjectIndex,
    class_fqn: &str,
    name: &str,
    expected: &[MemberKind],
    static_only: bool,
    initial_subst: Substitution,
) -> Option<FoundMember> {
    let mut visited = HashSet::new();
    search_member(
        index,
        class_fqn,
        name,
        expected,
        static_only,
        initial_subst,
        &mut visited,
    )
}

pub fn collect_members(
    index: &ProjectIndex,
    class_fqn: &str,
    initial_subst: Substitution,
) -> Vec<FoundMember> {
    let mut out = Vec::new();
    let mut seen: HashSet<(u8, String)> = HashSet::new();
    let mut visited: HashSet<String> = HashSet::new();
    collect_members_inner(
        index,
        class_fqn,
        initial_subst,
        &mut visited,
        &mut seen,
        &mut out,
    );
    out
}

fn kind_rank(kind: &MemberKind) -> u8 {
    match kind {
        MemberKind::Method => 0,
        MemberKind::Property => 1,
        MemberKind::Constant => 2,
        MemberKind::EnumCase => 3,
    }
}

fn collect_members_inner(
    index: &ProjectIndex,
    class_fqn: &str,
    subst: Substitution,
    visited: &mut HashSet<String>,
    seen: &mut HashSet<(u8, String)>,
    out: &mut Vec<FoundMember>,
) {
    if !visited.insert(class_fqn.to_ascii_lowercase()) {
        return;
    }
    let Some((path, ty)) = index.find_type(class_fqn) else {
        return;
    };
    let Some(owner_file) = index.get(&path) else {
        return;
    };
    for member in &ty.members {
        let key_name = match member.kind {
            MemberKind::Method => member.name.to_ascii_lowercase(),
            _ => member.name.clone(),
        };
        let key = (kind_rank(&member.kind), key_name);
        if seen.insert(key) {
            out.push(FoundMember {
                member: member.clone(),
                owner_fqn: ty.fqn.clone(),
                owner_path: path.clone(),
                owner_type: ty.clone(),
                subst: subst.clone(),
            });
        }
    }
    for trait_fqn in &ty.traits {
        let trait_subst = subst_for_parent(index, owner_file, &ty, trait_fqn, &subst);
        collect_members_inner(index, trait_fqn, trait_subst, visited, seen, out);
    }
    for parent_fqn in &ty.parents {
        let parent_subst = subst_for_parent(index, owner_file, &ty, parent_fqn, &subst);
        collect_members_inner(index, parent_fqn, parent_subst, visited, seen, out);
    }
    for interface_fqn in &ty.implements {
        let interface_subst = subst_for_parent(index, owner_file, &ty, interface_fqn, &subst);
        collect_members_inner(index, interface_fqn, interface_subst, visited, seen, out);
    }
}

pub fn resolve_member_type(index: &ProjectIndex, found: &FoundMember) -> Option<ResolvedType> {
    if found.member.kind == MemberKind::EnumCase {
        return Some(ResolvedType::class(&found.owner_fqn));
    }
    let raw = found.member.return_type_raw()?;
    let owner_file = index.get(&found.owner_path)?;
    let parent_fqn = found.owner_type.parents.first().map(|s| s.as_str());
    Some(resolve_type_expr(
        index,
        owner_file,
        &TypeExpr::parse(raw),
        found.member.namespace_block,
        Some(&found.member.class_fqn),
        parent_fqn,
        &found.subst,
    ))
}

pub fn resolve_function_return_type(
    index: &ProjectIndex,
    path: &std::path::Path,
    function: &FunctionDecl,
) -> Option<ResolvedType> {
    let raw = function.return_type_raw()?;
    let file = index.get(path)?;
    Some(resolve_type_expr(
        index,
        file,
        &TypeExpr::parse(raw),
        function.namespace_block,
        None,
        None,
        &HashMap::new(),
    ))
}

pub fn resolve_constant_type(
    index: &ProjectIndex,
    path: &std::path::Path,
    constant: &ConstDecl,
) -> Option<ResolvedType> {
    let raw = constant
        .type_doc
        .as_deref()
        .or(constant.type_native.as_deref())?;
    let file = index.get(path)?;
    Some(resolve_type_expr(
        index,
        file,
        &TypeExpr::parse(raw),
        constant.namespace_block,
        None,
        None,
        &HashMap::new(),
    ))
}

pub fn resolve_builtin_return(raw: &str) -> Option<ResolvedType> {
    let expr = TypeExpr::parse(raw);
    Some(builtin_expr(&expr))
}

fn builtin_expr(expr: &TypeExpr) -> ResolvedType {
    match expr {
        TypeExpr::Named { name, args } => {
            let resolved_args: Vec<TypeExpr> =
                args.iter().map(builtin_expr).map(|r| r.expr).collect();
            let lower = name.to_ascii_lowercase();
            let is_class =
                !is_primitive(name) && builtins::lookup_class(last_segment(name)).is_some();
            let resolved = TypeExpr::Named {
                name: name.clone(),
                args: resolved_args,
            };
            ResolvedType {
                display: resolved.render(),
                expr: resolved,
                class_fqn: if is_class || lower == "closure" {
                    Some(name.clone())
                } else {
                    None
                },
                alternatives: if is_class {
                    vec![name.clone()]
                } else {
                    Vec::new()
                },
            }
        }
        TypeExpr::Union(parts) => {
            let resolved: Vec<ResolvedType> = parts.iter().map(builtin_expr).collect();
            let alternatives = resolved
                .iter()
                .flat_map(|r| r.alternatives.clone())
                .collect();
            let cls = resolved.iter().find_map(|r| r.class_fqn.clone());
            let expr = TypeExpr::Union(resolved.iter().map(|r| r.expr.clone()).collect());
            ResolvedType {
                display: expr.render(),
                expr,
                class_fqn: cls,
                alternatives,
            }
        }
        TypeExpr::Intersection(parts) => {
            let resolved: Vec<ResolvedType> = parts.iter().map(builtin_expr).collect();
            let alternatives = resolved
                .iter()
                .flat_map(|r| r.alternatives.clone())
                .collect();
            let cls = resolved.iter().find_map(|r| r.class_fqn.clone());
            let expr = TypeExpr::Intersection(resolved.iter().map(|r| r.expr.clone()).collect());
            ResolvedType {
                display: expr.render(),
                expr,
                class_fqn: cls,
                alternatives,
            }
        }
        TypeExpr::Nullable(inner) => {
            let inner = builtin_expr(inner);
            let expr = TypeExpr::Nullable(Box::new(inner.expr.clone()));
            ResolvedType {
                display: format!("?{}", inner.display),
                expr,
                class_fqn: inner.class_fqn,
                alternatives: inner.alternatives,
            }
        }
        TypeExpr::Raw(text) => ResolvedType {
            expr: TypeExpr::Raw(text.clone()),
            display: text.clone(),
            class_fqn: None,
            alternatives: Vec::new(),
        },
    }
}

pub fn infer_variable(
    index: &ProjectIndex,
    file: &FileAnalysis,
    scope_id: u32,
    name: &str,
    at: Position,
) -> Option<ResolvedType> {
    infer_variable_depth(index, file, scope_id, name, at, 0)
}

fn infer_variable_depth(
    index: &ProjectIndex,
    file: &FileAnalysis,
    scope_id: u32,
    name: &str,
    at: Position,
    depth: usize,
) -> Option<ResolvedType> {
    if depth > 16 {
        return None;
    }
    let scope = file.scope_by_id(scope_id)?;
    if name == "this" {
        return scope.class_fqn.as_deref().map(ResolvedType::class);
    }
    if let Some(param) = scope.params.iter().find(|param| param.name == name) {
        if let Some(raw) = param.display_type() {
            return Some(resolve_type_expr(
                index,
                file,
                &TypeExpr::parse(raw),
                scope.namespace_block,
                scope.class_fqn.as_deref(),
                scope.parent_fqn.as_deref(),
                &HashMap::new(),
            ));
        }
    }
    let mut assignments: Vec<&VarAssignment> = file
        .assignments
        .iter()
        .filter(|assign| {
            assign.scope_id == scope_id
                && assign.name == name
                && pos_cmp(assign.position, at) != std::cmp::Ordering::Greater
        })
        .collect();
    assignments.sort_by(|a, b| pos_cmp(b.position, a.position));
    for assignment in assignments {
        if let Some(raw) = &assignment.explicit_type {
            return Some(resolve_type_expr(
                index,
                file,
                &TypeExpr::parse(raw),
                scope.namespace_block,
                scope.class_fqn.as_deref(),
                scope.parent_fqn.as_deref(),
                &HashMap::new(),
            ));
        }
        if let Some(resolved) =
            resolve_expr_type(index, file, &assignment.rhs, assignment.position, depth + 1)
        {
            return Some(resolved);
        }
    }
    None
}

pub fn resolve_expr_type(
    index: &ProjectIndex,
    file: &FileAnalysis,
    expr: &ExprRef,
    at: Position,
    depth: usize,
) -> Option<ResolvedType> {
    if depth > 16 {
        return None;
    }
    match expr {
        ExprRef::This { scope_id } => file
            .scope_by_id(*scope_id)
            .and_then(|scope| scope.class_fqn.clone())
            .map(|fqn| ResolvedType::class(&fqn)),
        ExprRef::Variable { name, scope_id } => {
            infer_variable_depth(index, file, *scope_id, name, at, depth + 1)
        }
        ExprRef::New { class } | ExprRef::StaticClass { class } => Some(ResolvedType::class(class)),
        ExprRef::FunctionCall { candidates, .. } => {
            for candidate in candidates {
                if let Some((path, function)) = index.find_function(candidate) {
                    if let Some(resolved) = resolve_function_return_type(index, &path, &function) {
                        return Some(resolved);
                    }
                }
            }
            let last = candidates.last()?;
            let builtin = builtins::lookup_function(last_segment(last))?;
            resolve_builtin_return(builtin.ret)
        }
        ExprRef::StaticMethodCall { class, method } => {
            let subst = HashMap::new();
            if let Some(found) =
                lookup_member(index, class, method, &[MemberKind::Method], true, subst)
            {
                if let Some(resolved) = resolve_member_type(index, &found) {
                    return Some(resolved);
                }
            }
            let builtin = builtins::lookup_method(last_segment(class), method)?;
            resolve_builtin_return(builtin.ret)
        }
        ExprRef::MethodCall { receiver, method } => {
            let receiver_type = resolve_expr_type(index, file, receiver, at, depth + 1)?;
            let class = receiver_type.class_fqn.clone()?;
            let decl = index.find_type(&class).map(|(_, ty)| ty).or_else(|| {
                builtins::lookup_class(last_segment(&class))
                    .map(|class| synthetic_builtin_type(class.name))
            });
            let subst = decl
                .as_ref()
                .map(|ty| substitution_for_receiver(index, &receiver_type, ty))
                .unwrap_or_default();
            if let Some(found) =
                lookup_member(index, &class, method, &[MemberKind::Method], false, subst)
            {
                if let Some(resolved) = resolve_member_type(index, &found) {
                    return Some(resolved);
                }
            }
            let builtin = builtins::lookup_method(last_segment(&class), method)?;
            resolve_builtin_return(builtin.ret)
        }
        ExprRef::PropertyAccess { receiver, property } => {
            let receiver_type = resolve_expr_type(index, file, receiver, at, depth + 1)?;
            let class = receiver_type.class_fqn.clone()?;
            let subst = index
                .find_type(&class)
                .map(|(_, ty)| substitution_for_receiver(index, &receiver_type, &ty))
                .unwrap_or_default();
            if let Some(found) = lookup_member(
                index,
                &class,
                property,
                &[MemberKind::Property],
                false,
                subst,
            ) {
                return resolve_member_type(index, &found);
            }
            if let Some(class) = builtins::lookup_class(last_segment(&class)) {
                if let Some(member) = class
                    .methods
                    .iter()
                    .find(|m| m.name == "offsetGet" && property == "")
                {
                    return resolve_builtin_return(member.ret);
                }
            }
            None
        }
        ExprRef::ClassConst { class, name } => {
            if let Some(found) = lookup_member(
                index,
                class,
                name,
                &[MemberKind::Constant, MemberKind::EnumCase],
                false,
                HashMap::new(),
            ) {
                if let Some(resolved) = resolve_member_type(index, &found) {
                    return Some(resolved);
                }
            }
            None
        }
        ExprRef::ElementOf(inner) => {
            let inner_type = resolve_expr_type(index, file, inner, at, depth + 1)?;
            element_type(index, &inner_type)
        }
        ExprRef::Literal(kind) => {
            let expr = TypeExpr::parse(kind);
            Some(builtin_expr(&expr))
        }
        ExprRef::Unknown => None,
    }
}

fn synthetic_builtin_type(name: &str) -> TypeDecl {
    TypeDecl {
        kind: TypeKind::Class,
        name: name.to_string(),
        fqn: name.to_string(),
        name_range: Default::default(),
        full_range: Default::default(),
        namespace: None,
        namespace_block: 0,
        doc: PhpDoc::default(),
        parents: Vec::new(),
        implements: Vec::new(),
        traits: Vec::new(),
        members: Vec::new(),
    }
}

fn element_type(index: &ProjectIndex, container: &ResolvedType) -> Option<ResolvedType> {
    match &container.expr {
        TypeExpr::Named { name, args } => {
            if args.is_empty() {
                return None;
            }
            let lower = name.to_ascii_lowercase();
            let value_arg = if matches!(lower.as_str(), "array" | "iterable") && args.len() >= 2 {
                args.last()
            } else {
                args.first()
            };
            value_arg.map(|arg| resolved_from_expr(index, arg))
        }
        TypeExpr::Nullable(inner) => element_type(index, &resolved_from_expr(index, inner)),
        _ => None,
    }
}

pub fn resolve_name_at_scope(
    index: &ProjectIndex,
    file: &FileAnalysis,
    name: &str,
    at: Position,
) -> Option<ResolvedType> {
    let scope_id = file.scope_at(at);
    infer_variable(index, file, scope_id, name, at)
}

pub fn find_type_in_file(file: &FileAnalysis, position: Position) -> Option<&TypeDecl> {
    file.class_at(position)
}

pub fn file_by_path<'a>(
    index: &'a ProjectIndex,
    path: &std::path::Path,
) -> Option<&'a Arc<FileAnalysis>> {
    index.get(path)
}
