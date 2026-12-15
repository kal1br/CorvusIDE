//! AST extraction: declarations, namespaces/use, PHPDoc, references,
//! variable scopes and simple expression references.

use std::collections::HashMap;
use std::path::PathBuf;

use lsp_types::{Position, Range};
use tree_sitter::{Node, Tree};

use crate::php::line::LineIndex;
use crate::php::model::*;
use crate::php::syntax::{last_name_node, node_text, parse_diagnostics};

const PRIMITIVE_TYPES: &[&str] = &[
    "int",
    "integer",
    "float",
    "double",
    "string",
    "bool",
    "boolean",
    "array",
    "object",
    "mixed",
    "void",
    "never",
    "null",
    "false",
    "true",
    "callable",
    "iterable",
    "resource",
    "scalar",
    "numeric",
    "self",
    "static",
    "parent",
    "$this",
    "list",
    "class-string",
    "non-empty-string",
    "non-empty-array",
    "positive-int",
    "negative-int",
    "int-mask",
    "key-of",
    "value-of",
    "callable-string",
    "numeric-string",
    "literal-string",
];

pub fn extract(path: PathBuf, text: &str, tree: &Tree, line: &LineIndex) -> FileAnalysis {
    let diagnostics = parse_diagnostics(tree, text, line);
    let full_range = line.full_range(text);
    let mut extractor = Extractor {
        text,
        line,
        result: FileAnalysis {
            path,
            namespaces: vec![NamespaceBlock {
                range: full_range,
                ..Default::default()
            }],
            imports: Vec::new(),
            types: Vec::new(),
            functions: Vec::new(),
            constants: Vec::new(),
            refs: Vec::new(),
            scopes: vec![Scope {
                id: 0,
                range: full_range,
                class_fqn: None,
                parent_fqn: None,
                namespace_block: 0,
                params: Vec::new(),
            }],
            assignments: Vec::new(),
            diagnostics,
        },
        current_block: 0,
        current_scope: 0,
        next_scope: 1,
        class_stack: Vec::new(),
        ns_class_imports: vec![HashMap::new()],
        ns_function_imports: vec![HashMap::new()],
        ns_constant_imports: vec![HashMap::new()],
        ns_class_explicit: vec![HashMap::new()],
        ns_header_starts: vec![None],
        ns_braced: vec![false],
        block_used: vec![false],
    };
    extractor.walk_statements(tree.root_node());
    extractor.mark_doc_import_usage();
    extractor.finalize_namespaces();
    extractor.result
}

#[derive(Clone)]
struct ClassContext {
    fqn: String,
    parent: Option<String>,
    namespace_block: usize,
    type_index: usize,
}

struct Extractor<'a> {
    text: &'a str,
    line: &'a LineIndex,
    result: FileAnalysis,
    current_block: usize,
    current_scope: u32,
    next_scope: u32,
    class_stack: Vec<ClassContext>,
    ns_class_imports: Vec<HashMap<String, usize>>,
    ns_function_imports: Vec<HashMap<String, usize>>,
    ns_constant_imports: Vec<HashMap<String, usize>>,
    ns_class_explicit: Vec<HashMap<String, bool>>,
    ns_header_starts: Vec<Option<usize>>,
    ns_braced: Vec<bool>,
    block_used: Vec<bool>,
}

impl<'a> Extractor<'a> {
    fn range(&self, node: Node<'_>) -> Range {
        self.line
            .range(self.text, node.start_byte(), node.end_byte())
    }

    fn text_of(&self, node: Node<'_>) -> &'a str {
        node_text(node, self.text)
    }

    fn current_namespace(&self) -> Option<String> {
        self.result
            .namespaces
            .get(self.current_block)
            .and_then(|block| block.name.clone())
    }

    fn qualify(&self, name: &str) -> String {
        match self.current_namespace() {
            Some(ns) if !ns.is_empty() => format!("{}\\{}", ns, name),
            _ => name.to_string(),
        }
    }

    fn current_class(&self) -> Option<&ClassContext> {
        self.class_stack.last()
    }

    fn push_namespace_block(
        &mut self,
        name: Option<String>,
        name_range: Option<Range>,
        range: Range,
        header_start: Option<usize>,
        braced: bool,
    ) -> usize {
        let index = self.result.namespaces.len();
        self.result.namespaces.push(NamespaceBlock {
            name,
            name_range,
            range,
            imports: ImportMaps::default(),
        });
        self.ns_class_imports.push(HashMap::new());
        self.ns_function_imports.push(HashMap::new());
        self.ns_constant_imports.push(HashMap::new());
        self.ns_class_explicit.push(HashMap::new());
        self.ns_header_starts.push(header_start);
        self.ns_braced.push(braced);
        self.block_used.push(false);
        index
    }

    fn can_reuse_implicit_block(&self) -> bool {
        self.current_block == 0
            && self.ns_header_starts[0].is_none()
            && !self.block_used[0]
            && self.result.types.is_empty()
            && self.result.functions.is_empty()
            && self.result.constants.is_empty()
            && self.result.imports.is_empty()
    }

    fn mark_doc_import_usage(&mut self) {
        let mut docs: Vec<String> = Vec::new();
        for ty in &self.result.types {
            docs.push(ty.doc.raw.clone());
            for member in &ty.members {
                docs.push(member.doc.raw.clone());
            }
        }
        for function in &self.result.functions {
            docs.push(function.doc.raw.clone());
        }
        for constant in &self.result.constants {
            docs.push(constant.doc.raw.clone());
        }
        for import in &mut self.result.imports {
            if import.used || import.alias.is_empty() {
                continue;
            }
            if docs.iter().any(|doc| doc_contains_word(doc, &import.alias)) {
                import.used = true;
            }
        }
    }

    fn finalize_namespaces(&mut self) {
        let text = self.text;
        let end_pos = self.line.offset_to_position(text, text.len());
        let start_pos = Position::new(0, 0);
        let headers = self.ns_header_starts.clone();
        for idx in 0..self.result.namespaces.len() {
            if self.ns_braced[idx] {
                continue;
            }
            if let Some(start) = headers[idx] {
                let next = headers
                    .iter()
                    .enumerate()
                    .filter(|(other, header)| *other > idx && header.map_or(false, |h| h > start))
                    .filter_map(|(_, header)| *header)
                    .min()
                    .unwrap_or(text.len());
                self.result.namespaces[idx].range = self.line.range(text, start, next);
            } else {
                let first_header = headers.iter().flatten().copied().min();
                match first_header {
                    None => {
                        self.result.namespaces[idx].range = Range::new(start_pos, end_pos);
                    }
                    Some(first) => {
                        let start = headers
                            .iter()
                            .take(idx)
                            .flatten()
                            .copied()
                            .max()
                            .map(|_| first)
                            .unwrap_or(0);
                        if self.block_used[idx] {
                            self.result.namespaces[idx].range =
                                self.line.range(text, 0, first.max(start));
                        } else {
                            self.result.namespaces[idx].range = Range::new(start_pos, start_pos);
                        }
                    }
                }
            }
        }
    }

    fn mark_block_used(&mut self) {
        if let Some(flag) = self.block_used.get_mut(self.current_block) {
            *flag = true;
        }
    }

    // ------------------------------------------------------------------
    // Name resolution during extraction
    // ------------------------------------------------------------------

    fn resolve_class_text(&mut self, raw: &str) -> (String, ClassRole) {
        let raw = raw.trim();
        if let Some(rest) = raw.strip_prefix('\\') {
            return (rest.to_string(), ClassRole::Qualified);
        }
        if raw.len() >= 10 && raw[..10].eq_ignore_ascii_case("namespace\\") {
            let rest = raw[10..].trim_start_matches('\\');
            let fqn = match self.current_namespace() {
                Some(ns) if !ns.is_empty() => {
                    if rest.is_empty() {
                        ns
                    } else {
                        format!("{}\\{}", ns, rest)
                    }
                }
                _ => rest.to_string(),
            };
            return (fqn, ClassRole::Qualified);
        }
        let first = raw.split('\\').next().unwrap_or(raw);
        let lower = first.to_ascii_lowercase();
        if let Some(&import_idx) = self.ns_class_imports[self.current_block].get(&lower) {
            let fqn = self.result.imports[import_idx].fqn.clone();
            let explicit = self.ns_class_explicit[self.current_block]
                .get(&lower)
                .copied()
                .unwrap_or(false);
            if import_idx < self.result.imports.len() {
                self.result.imports[import_idx].used = true;
            }
            let rest = &raw[first.len()..];
            let rest = rest.trim_start_matches('\\');
            let full = if rest.is_empty() {
                fqn
            } else {
                format!("{}\\{}", fqn, rest)
            };
            let role = if explicit {
                ClassRole::ImportedAlias
            } else {
                ClassRole::ImportedImplicit
            };
            return (full, role);
        }
        let fqn = match self.current_namespace() {
            Some(ns) if !ns.is_empty() => format!("{}\\{}", ns, raw),
            _ => raw.to_string(),
        };
        (fqn, ClassRole::Qualified)
    }

    fn resolve_function_text(&mut self, raw: &str) -> (String, Vec<String>) {
        let raw = raw.trim();
        let last = raw.rsplit('\\').next().unwrap_or(raw).to_string();
        if let Some(rest) = raw.strip_prefix('\\') {
            return (last, vec![rest.to_string()]);
        }
        if raw.len() >= 10 && raw[..10].eq_ignore_ascii_case("namespace\\") {
            let rest = raw[10..].trim_start_matches('\\');
            let fqn = match self.current_namespace() {
                Some(ns) if !ns.is_empty() => {
                    if rest.is_empty() {
                        ns
                    } else {
                        format!("{}\\{}", ns, rest)
                    }
                }
                _ => rest.to_string(),
            };
            return (last, vec![fqn]);
        }
        if raw.contains('\\') {
            let first = raw.split('\\').next().unwrap_or(raw);
            let lower_first = first.to_ascii_lowercase();
            if let Some(&import_idx) =
                self.ns_function_imports[self.current_block].get(&lower_first)
            {
                let fqn = self.result.imports[import_idx].fqn.clone();
                let rest = raw[first.len()..].trim_start_matches('\\');
                let full = if rest.is_empty() {
                    fqn
                } else {
                    format!("{}\\{}", fqn, rest)
                };
                return (last, vec![full]);
            }
            let candidate = match self.current_namespace() {
                Some(ns) if !ns.is_empty() => format!("{}\\{}", ns, raw),
                _ => raw.to_string(),
            };
            return (last, vec![candidate]);
        }
        let lower = raw.to_ascii_lowercase();
        if let Some(&import_idx) = self.ns_function_imports[self.current_block].get(&lower) {
            let fqn = self.result.imports[import_idx].fqn.clone();
            self.result.imports[import_idx].used = true;
            return (last, vec![fqn]);
        }
        let mut candidates = Vec::new();
        if let Some(ns) = self.current_namespace() {
            if !ns.is_empty() {
                candidates.push(format!("{}\\{}", ns, raw));
            }
        }
        candidates.push(raw.to_string());
        (last, candidates)
    }

    fn resolve_constant_text(&mut self, raw: &str) -> (String, Vec<String>) {
        let raw = raw.trim();
        let last = raw.rsplit('\\').next().unwrap_or(raw).to_string();
        if let Some(rest) = raw.strip_prefix('\\') {
            return (last, vec![rest.to_string()]);
        }
        if raw.len() >= 10
            && raw
                .get(..10)
                .is_some_and(|p| p.eq_ignore_ascii_case("namespace\\"))
        {
            let rest = raw[10..].trim_start_matches('\\');
            let fqn = match self.current_namespace() {
                Some(ns) if !ns.is_empty() => {
                    if rest.is_empty() {
                        ns
                    } else {
                        format!("{}\\{}", ns, rest)
                    }
                }
                _ => rest.to_string(),
            };
            return (last, vec![fqn]);
        }
        if raw.contains('\\') {
            let candidate = match self.current_namespace() {
                Some(ns) if !ns.is_empty() => format!("{}\\{}", ns, raw),
                _ => raw.to_string(),
            };
            return (last, vec![candidate]);
        }
        let lower = raw.to_ascii_lowercase();
        if let Some(&import_idx) = self.ns_constant_imports[self.current_block].get(&lower) {
            let fqn = self.result.imports[import_idx].fqn.clone();
            self.result.imports[import_idx].used = true;
            return (last, vec![fqn]);
        }
        let mut candidates = Vec::new();
        if let Some(ns) = self.current_namespace() {
            if !ns.is_empty() {
                candidates.push(format!("{}\\{}", ns, raw));
            }
        }
        candidates.push(raw.to_string());
        (last, candidates)
    }

    fn add_class_ref(&mut self, node: Node<'_>) -> String {
        let raw = self.text_of(node).to_string();
        let (fqn, role) = self.resolve_class_text(&raw);
        let last = last_name_node(node);
        let range = self.range(last);
        let full_range = self.range(node);
        self.result.refs.push(Ref {
            kind: RefKind::Class {
                fqn: fqn.clone(),
                role,
            },
            range,
            full_range,
        });
        fqn
    }

    fn add_new_class_ref(&mut self, node: Node<'_>) -> String {
        let raw = self.text_of(node).trim();
        let lower = raw.to_ascii_lowercase();
        if lower == "self" || lower == "static" {
            if let Some(class) = self.current_class() {
                return class.fqn.clone();
            }
        }
        if lower == "parent" {
            if let Some(parent) = self.current_class().and_then(|class| class.parent.clone()) {
                return parent;
            }
        }
        self.add_class_ref(node)
    }

    fn expr_new_class(&mut self, node: Node<'_>) -> String {
        let raw = self.text_of(node).trim();
        let lower = raw.to_ascii_lowercase();
        if lower == "self" || lower == "static" {
            if let Some(class) = self.current_class() {
                return class.fqn.clone();
            }
        }
        if lower == "parent" {
            if let Some(parent) = self.current_class().and_then(|class| class.parent.clone()) {
                return parent;
            }
        }
        self.resolve_class_text(raw).0
    }

    fn add_class_scope(&mut self, node: Node<'_>) -> Option<String> {
        match node.kind() {
            "name" | "qualified_name" | "relative_name" => {
                let raw = self.text_of(node).trim();
                if raw.eq_ignore_ascii_case("self") || raw.eq_ignore_ascii_case("static") {
                    return self.current_class().map(|class| class.fqn.clone());
                }
                if raw.eq_ignore_ascii_case("parent") {
                    return self.current_class().and_then(|class| class.parent.clone());
                }
                Some(self.add_class_ref(node))
            }
            "relative_scope" => {
                let raw = self.text_of(node).trim();
                if raw.eq_ignore_ascii_case("parent") {
                    self.current_class().and_then(|class| class.parent.clone())
                } else {
                    self.current_class().map(|class| class.fqn.clone())
                }
            }
            _ => None,
        }
    }

    fn class_scope_fqn(&self, node: Node<'_>) -> Option<String> {
        match node.kind() {
            "name" | "qualified_name" | "relative_name" => {
                let raw = self.text_of(node).trim();
                if raw.eq_ignore_ascii_case("self") || raw.eq_ignore_ascii_case("static") {
                    return self.current_class().map(|class| class.fqn.clone());
                }
                if raw.eq_ignore_ascii_case("parent") {
                    return self.current_class().and_then(|class| class.parent.clone());
                }
                let mut clone = self.clone_resolution(node);
                clone.pop()
            }
            "relative_scope" => {
                let raw = self.text_of(node).trim();
                if raw.eq_ignore_ascii_case("parent") {
                    self.current_class().and_then(|class| class.parent.clone())
                } else {
                    self.current_class().map(|class| class.fqn.clone())
                }
            }
            _ => None,
        }
    }

    fn clone_resolution(&self, node: Node<'_>) -> Vec<String> {
        let raw = self.text_of(node).trim();
        if let Some(rest) = raw.strip_prefix('\\') {
            return vec![rest.to_string()];
        }
        if raw.len() >= 10 && raw[..10].eq_ignore_ascii_case("namespace\\") {
            let rest = raw[10..].trim_start_matches('\\');
            let fqn = match self
                .result
                .namespaces
                .get(self.current_block)
                .and_then(|b| b.name.clone())
            {
                Some(ns) if !ns.is_empty() => format!("{}\\{}", ns, rest),
                _ => rest.to_string(),
            };
            return vec![fqn];
        }
        let first = raw.split('\\').next().unwrap_or(raw);
        let lower = first.to_ascii_lowercase();
        if let Some(fqn) = self.ns_class_imports[self.current_block]
            .get(&lower)
            .and_then(|idx| self.result.imports.get(*idx))
            .map(|import| import.fqn.clone())
        {
            let rest = raw[first.len()..].trim_start_matches('\\');
            let full = if rest.is_empty() {
                fqn
            } else {
                format!("{}\\{}", fqn, rest)
            };
            return vec![full];
        }
        let fqn = match self
            .result
            .namespaces
            .get(self.current_block)
            .and_then(|b| b.name.clone())
        {
            Some(ns) if !ns.is_empty() => format!("{}\\{}", ns, raw),
            _ => raw.to_string(),
        };
        vec![fqn]
    }

    // ------------------------------------------------------------------
    // Statement / expression walking
    // ------------------------------------------------------------------

    fn walk_statements(&mut self, node: Node<'_>) {
        let mut pending_doc: Option<PhpDoc> = None;
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            if child.kind() == "comment" {
                let raw = self.text_of(child);
                if raw.trim_start().starts_with("/**") {
                    pending_doc = Some(PhpDoc::parse(raw));
                }
                continue;
            }
            let doc = pending_doc.take();
            self.walk_node(child, doc);
        }
    }

    fn walk_children(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            if child.kind() == "comment" {
                continue;
            }
            self.walk_node(child, None);
        }
    }

    fn walk_node(&mut self, node: Node<'_>, doc: Option<PhpDoc>) {
        match node.kind() {
            "php_tag" | "text_interpolation" | "text" | "comment" => {}
            "string"
            | "encapsed_string"
            | "heredoc"
            | "nowdoc"
            | "heredoc_body"
            | "string_content"
            | "shell_command_expression" => {}
            "attribute_list" | "attribute_group" | "attribute" => {}
            "namespace_definition" => self.handle_namespace_definition(node),
            "namespace_use_declaration" => self.handle_namespace_use(node),
            "class_declaration"
            | "interface_declaration"
            | "trait_declaration"
            | "enum_declaration" => self.handle_type_declaration(node, doc),
            "function_definition" => self.handle_function_definition(node, doc),
            "const_declaration" => self.handle_global_const(node, doc),
            "method_declaration" => {
                // Method outside class context (e.g. anonymous class): skip name, walk body.
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk_node(body, None);
                }
            }
            "property_declaration" => self.walk_children(node),
            "expression_statement" => {
                let mut cursor = node.walk();
                let child = node.named_children(&mut cursor).next();
                if let Some(expr) = child {
                    self.walk_node(expr, doc);
                }
            }
            "compound_statement" => self.walk_statements(node),
            "assignment_expression" | "reference_assignment_expression" => {
                self.handle_assignment(node, doc)
            }
            "augmented_assignment_expression" => {
                let left = node.child_by_field_name("left");
                let right = node.child_by_field_name("right");
                if let Some(left) = left {
                    self.walk_node(left, None);
                }
                if let Some(right) = right {
                    self.walk_node(right, None);
                }
            }
            "variable_name" => self.add_variable_use(node),
            "name" => self.handle_bare_name(node),
            "qualified_name" | "relative_name" => self.handle_bare_qualified_name(node),
            "function_call_expression" => self.handle_function_call(node),
            "member_call_expression" | "nullsafe_member_call_expression" => {
                self.handle_member_call(node)
            }
            "member_access_expression" | "nullsafe_member_access_expression" => {
                self.handle_member_access(node)
            }
            "scoped_call_expression" => self.handle_scoped_call(node),
            "scoped_property_access_expression" => self.handle_scoped_property(node),
            "class_constant_access_expression" => self.handle_class_constant(node),
            "object_creation_expression" => self.handle_object_creation(node),
            "anonymous_class" => self.handle_anonymous_class(node),
            "arguments" => self.handle_arguments(node),
            "argument" => self.handle_argument(node),
            "binary_expression" => self.handle_binary(node),
            "anonymous_function" | "arrow_function" => self.handle_closure(node),
            "static_variable_declaration" => self.handle_static_variable(node),
            "global_declaration" => {
                let mut cursor = node.walk();
                let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
                for child in children {
                    if child.kind() == "variable_name" {
                        self.add_variable_declaration(child, None, None);
                    } else {
                        self.walk_node(child, None);
                    }
                }
            }
            "foreach_statement" => self.handle_foreach(node),
            "catch_clause" => self.handle_catch(node),
            "sequence_expression" | "parenthesized_expression" => self.walk_children(node),
            "cast_expression" => {
                if let Some(value) = node.child_by_field_name("value") {
                    self.walk_node(value, None);
                }
            }
            "clone_expression" => self.walk_children(node),
            "subscript_expression"
            | "array_creation_expression"
            | "array_element_initializer"
            | "pair"
            | "list_literal"
            | "expression_list" => self.walk_children(node),
            "echo_statement"
            | "return_statement"
            | "throw_expression"
            | "yield_expression"
            | "if_statement"
            | "else_if_clause"
            | "else_clause"
            | "while_statement"
            | "do_statement"
            | "for_statement"
            | "switch_statement"
            | "switch_block"
            | "case_statement"
            | "default_statement"
            | "try_statement"
            | "finally_clause"
            | "match_expression"
            | "match_conditional_expression"
            | "match_block"
            | "match_arm"
            | "include_expression"
            | "require_expression"
            | "include_once_expression"
            | "require_once_expression"
            | "unset_statement"
            | "isset_expression"
            | "empty_expression"
            | "exit_statement"
            | "eval_statement"
            | "list_expression"
            | "conditional_expression"
            | "unary_op_expression"
            | "update_expression"
            | "error_suppression_expression"
            | "print_expression"
            | "clone" => self.walk_children(node),
            _ => self.walk_children(node),
        }
    }

    fn handle_namespace_definition(&mut self, node: Node<'_>) {
        let name_node = node.child_by_field_name("name");
        let name = name_node
            .map(|n| self.text_of(n).trim().trim_matches('\\').to_string())
            .filter(|name| !name.is_empty());
        let name_range = name_node.map(|n| self.range(n));
        let body = node.child_by_field_name("body");
        let range = self.range(node);
        let block = if self.can_reuse_implicit_block() {
            self.result.namespaces[0].name = name.clone();
            self.result.namespaces[0].name_range = name_range;
            self.result.namespaces[0].range = range;
            self.ns_header_starts[0] = Some(node.start_byte());
            self.ns_braced[0] = body.is_some();
            0
        } else {
            self.push_namespace_block(
                name,
                name_range,
                range,
                Some(node.start_byte()),
                body.is_some(),
            )
        };
        let previous_block = self.current_block;
        self.current_block = block;
        self.block_used[block] = true;
        if let Some(body) = body {
            self.walk_statements(body);
            self.current_block = if previous_block == block {
                0
            } else {
                previous_block
            };
        }
    }

    fn handle_namespace_use(&mut self, node: Node<'_>) {
        self.mark_block_used();
        let decl_kind = match node.child_by_field_name("type") {
            Some(type_node) => match type_node.kind() {
                "function" => ImportKind::Function,
                "const" => ImportKind::Const,
                _ => ImportKind::Class,
            },
            None => ImportKind::Class,
        };
        let body = node.child_by_field_name("body");
        let full_range = self.range(node);
        let line_range = self.line_range(node);
        if let Some(group) = body {
            let prefix = {
                let mut cursor = node.walk();
                node.named_children(&mut cursor)
                    .find(|child| child.kind() == "namespace_name")
                    .map(|child| self.text_of(child).trim().trim_matches('\\').to_string())
                    .unwrap_or_default()
            };
            let mut cursor = group.walk();
            let clauses: Vec<Node<'_>> = group
                .named_children(&mut cursor)
                .filter(|child| child.kind() == "namespace_use_clause")
                .collect();
            for clause in clauses {
                self.handle_use_clause(
                    clause,
                    decl_kind.clone(),
                    if prefix.is_empty() {
                        None
                    } else {
                        Some(prefix.as_str())
                    },
                    full_range,
                    line_range,
                    true,
                );
            }
        } else {
            let mut cursor = node.walk();
            let clauses: Vec<Node<'_>> = node
                .named_children(&mut cursor)
                .filter(|child| child.kind() == "namespace_use_clause")
                .collect();
            for clause in clauses {
                self.handle_use_clause(
                    clause,
                    decl_kind.clone(),
                    None,
                    full_range,
                    line_range,
                    false,
                );
            }
        }
    }

    fn handle_use_clause(
        &mut self,
        clause: Node<'_>,
        default_kind: ImportKind,
        prefix: Option<&str>,
        full_range: Range,
        line_range: Range,
        grouped: bool,
    ) {
        let kind = match clause.child_by_field_name("type") {
            Some(type_node) => match type_node.kind() {
                "function" => ImportKind::Function,
                "const" => ImportKind::Const,
                _ => default_kind,
            },
            None => default_kind,
        };
        let path_node = {
            let mut cursor = clause.walk();
            clause
                .named_children(&mut cursor)
                .find(|child| matches!(child.kind(), "name" | "qualified_name" | "relative_name"))
        };
        let Some(path_node) = path_node else {
            return;
        };
        let path_text = self.text_of(path_node).trim().trim_start_matches('\\');
        let fqn = match prefix {
            Some(prefix) if !prefix.is_empty() => format!("{}\\{}", prefix, path_text),
            _ => path_text.to_string(),
        };
        let imported_name = fqn.rsplit('\\').next().unwrap_or(&fqn).to_string();
        let alias_node = clause.child_by_field_name("alias");
        let explicit_alias = alias_node.is_some();
        let alias = alias_node
            .map(|n| self.text_of(n).trim().to_string())
            .unwrap_or_else(|| imported_name.clone());
        let imported_range = self.range(last_name_node(path_node));
        let alias_range = alias_node.map(|n| self.range(n));
        let clause_range = self.range(clause);
        let alias_lower = alias.to_ascii_lowercase();
        let import_index = self.result.imports.len();
        self.result.imports.push(Import {
            kind: kind.clone(),
            fqn: fqn.clone(),
            alias: alias.clone(),
            imported_name: imported_name.clone(),
            explicit_alias,
            namespace_block: self.current_block,
            imported_range,
            alias_range,
            full_range,
            clause_range,
            line_range,
            used: false,
            grouped,
            group_prefix: prefix.map(str::to_string),
        });
        match kind {
            ImportKind::Class => {
                self.result.namespaces[self.current_block]
                    .imports
                    .class
                    .insert(alias_lower.clone(), fqn.clone());
                self.ns_class_imports[self.current_block].insert(alias_lower.clone(), import_index);
                self.ns_class_explicit[self.current_block].insert(alias_lower, explicit_alias);
                let full = self.range(path_node);
                self.result.refs.push(Ref {
                    kind: RefKind::Class {
                        fqn,
                        role: ClassRole::ImportName,
                    },
                    range: imported_range,
                    full_range: full,
                });
            }
            ImportKind::Function => {
                self.result.namespaces[self.current_block]
                    .imports
                    .function
                    .insert(alias_lower.clone(), fqn.clone());
                self.ns_function_imports[self.current_block].insert(alias_lower, import_index);
                let full = self.range(path_node);
                self.result.refs.push(Ref {
                    kind: RefKind::Function {
                        name: imported_name.clone(),
                        candidates: vec![fqn],
                    },
                    range: imported_range,
                    full_range: full,
                });
            }
            ImportKind::Const => {
                self.result.namespaces[self.current_block]
                    .imports
                    .constant
                    .insert(alias_lower.clone(), fqn.clone());
                self.ns_constant_imports[self.current_block].insert(alias_lower, import_index);
                let full = self.range(path_node);
                self.result.refs.push(Ref {
                    kind: RefKind::Constant {
                        name: imported_name.clone(),
                        candidates: vec![fqn],
                    },
                    range: imported_range,
                    full_range: full,
                });
            }
        }
    }

    fn line_range(&self, node: Node<'_>) -> Range {
        let start_line = self.line.line_of_offset(node.start_byte());
        let end_line = self.line.line_of_offset(node.end_byte());
        let start = self.line.line_start_offset(start_line);
        let end = if end_line + 1 < self.line.line_count() {
            self.line.line_start_offset(end_line + 1)
        } else {
            self.text.len()
        };
        self.line.range(self.text, start, end)
    }

    fn handle_type_declaration(&mut self, node: Node<'_>, doc: Option<PhpDoc>) {
        self.mark_block_used();
        let kind = match node.kind() {
            "interface_declaration" => TypeKind::Interface,
            "trait_declaration" => TypeKind::Trait,
            "enum_declaration" => TypeKind::Enum,
            _ => TypeKind::Class,
        };
        let Some(name_node) = node.child_by_field_name("name") else {
            return;
        };
        let name = self.text_of(name_node).trim().to_string();
        let ns_block = self.current_block;
        let ns = self.current_namespace();
        let fqn = self.qualify(&name);
        let doc = doc.unwrap_or_default();
        let name_range = self.range(name_node);
        let full_range = self.range(node);
        let mut parents = Vec::new();
        let mut implements = Vec::new();
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in &children {
            match child.kind() {
                "base_clause" => {
                    let mut inner = child.walk();
                    let bases: Vec<Node<'_>> = child
                        .named_children(&mut inner)
                        .filter(|n| matches!(n.kind(), "name" | "qualified_name" | "relative_name"))
                        .collect();
                    for base in bases {
                        let fqn = self.add_class_ref(base);
                        parents.push(fqn);
                    }
                }
                "class_interface_clause" => {
                    let mut inner = child.walk();
                    let interfaces: Vec<Node<'_>> = child
                        .named_children(&mut inner)
                        .filter(|n| matches!(n.kind(), "name" | "qualified_name" | "relative_name"))
                        .collect();
                    for interface in interfaces {
                        let fqn = self.add_class_ref(interface);
                        if kind == TypeKind::Interface {
                            parents.push(fqn);
                        } else {
                            implements.push(fqn);
                        }
                    }
                }
                _ => {}
            }
        }
        let type_index = self.result.types.len();
        self.result.types.push(TypeDecl {
            kind: kind.clone(),
            name,
            fqn: fqn.clone(),
            name_range,
            full_range,
            namespace: ns,
            namespace_block: ns_block,
            doc: doc.clone(),
            parents: parents.clone(),
            implements,
            traits: Vec::new(),
            members: Vec::new(),
        });
        self.class_stack.push(ClassContext {
            fqn: fqn.clone(),
            parent: parents.first().cloned(),
            namespace_block: ns_block,
            type_index,
        });
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_class_body(body);
        }
        self.add_virtual_doc_members(type_index, &doc);
        self.class_stack.pop();
    }

    fn walk_class_body(&mut self, body: Node<'_>) {
        let mut pending_doc: Option<PhpDoc> = None;
        let mut cursor = body.walk();
        let children: Vec<Node<'_>> = body.named_children(&mut cursor).collect();
        for child in children {
            if child.kind() == "comment" {
                let raw = self.text_of(child);
                if raw.trim_start().starts_with("/**") {
                    pending_doc = Some(PhpDoc::parse(raw));
                }
                continue;
            }
            let doc = pending_doc.take().unwrap_or_default();
            match child.kind() {
                "method_declaration" => self.handle_method(child, doc),
                "property_declaration" => self.handle_property(child, doc),
                "const_declaration" => self.handle_class_const(child, doc),
                "enum_case" => self.handle_enum_case(child, doc),
                "use_declaration" => self.handle_trait_use(child),
                _ => self.walk_node(child, None),
            }
        }
    }

    fn add_virtual_doc_members(&mut self, type_index: usize, doc: &PhpDoc) {
        let class_fqn = self.result.types[type_index].fqn.clone();
        let class_range = self.result.types[type_index].name_range;
        let ns_block = self.result.types[type_index].namespace_block;
        let mut virtuals = Vec::new();
        for prop in &doc.properties {
            virtuals.push(MemberDecl {
                kind: MemberKind::Property,
                name: prop.name.clone(),
                name_range: class_range,
                full_range: class_range,
                doc: PhpDoc {
                    description: prop.description.clone(),
                    ..Default::default()
                },
                type_native: None,
                type_doc: prop.ty.clone(),
                params: Vec::new(),
                static_modifier: false,
                visibility: Some(if prop.readonly {
                    "readonly".to_string()
                } else {
                    "public".to_string()
                }),
                abstract_modifier: false,
                is_virtual: true,
                value: None,
                class_fqn: class_fqn.clone(),
                namespace_block: ns_block,
            });
        }
        for method in &doc.methods {
            let params = method
                .params
                .iter()
                .map(|param| Param {
                    name: param.name.clone(),
                    name_range: class_range,
                    type_native: None,
                    doc_type: param.ty.clone(),
                    doc_description: if param.description.is_empty() {
                        None
                    } else {
                        Some(param.description.clone())
                    },
                    default: None,
                    variadic: false,
                    by_ref: false,
                    promoted: false,
                    visibility: None,
                })
                .collect();
            virtuals.push(MemberDecl {
                kind: MemberKind::Method,
                name: method.name.clone(),
                name_range: class_range,
                full_range: class_range,
                doc: PhpDoc {
                    description: method.description.clone(),
                    ..Default::default()
                },
                type_native: None,
                type_doc: method.return_type.clone(),
                params,
                static_modifier: method.is_static,
                visibility: Some("public".to_string()),
                abstract_modifier: false,
                is_virtual: true,
                value: None,
                class_fqn: class_fqn.clone(),
                namespace_block: ns_block,
            });
        }
        if !virtuals.is_empty() {
            self.result.types[type_index].members.extend(virtuals);
        }
    }

    fn parse_params(&mut self, params_node: Node<'_>, doc: &PhpDoc) -> Vec<Param> {
        let mut params = Vec::new();
        let mut cursor = params_node.walk();
        let children: Vec<Node<'_>> = params_node.named_children(&mut cursor).collect();
        for child in children {
            let kind = child.kind();
            if !matches!(
                kind,
                "simple_parameter" | "property_promotion_parameter" | "variadic_parameter"
            ) {
                continue;
            }
            let name_field = child.child_by_field_name("name");
            let var_node = name_field.and_then(|node| {
                if node.kind() == "variable_name" {
                    Some(node)
                } else {
                    let mut inner = node.walk();
                    node.named_children(&mut inner)
                        .find(|n| n.kind() == "variable_name")
                }
            });
            let Some(var_node) = var_node else {
                continue;
            };
            let Some((name, name_range, _)) = self.variable_parts(var_node) else {
                continue;
            };
            let type_node = child.child_by_field_name("type");
            if let Some(type_node) = type_node {
                self.add_type_refs(type_node);
            }
            let type_native = type_node
                .map(|n| self.text_of(n).trim().to_string())
                .filter(|s| !s.is_empty());
            let default_node = child.child_by_field_name("default_value");
            let default = default_node
                .map(|n| self.text_of(n).trim().to_string())
                .filter(|s| s.len() < 120);
            if let Some(default_node) = default_node {
                self.walk_node(default_node, None);
            }
            let mut by_ref = false;
            let mut visibility = None;
            let mut inner = child.walk();
            for part in child.named_children(&mut inner) {
                match part.kind() {
                    "reference_modifier" | "by_ref" => by_ref = true,
                    "visibility_modifier" => {
                        visibility = Some(self.text_of(part).trim().to_string());
                    }
                    _ => {}
                }
            }
            let promoted = kind == "property_promotion_parameter";
            let variadic = kind == "variadic_parameter" || self.text_of(child).contains("...");
            let doc_param = doc.param_doc(&name);
            params.push(Param {
                name,
                name_range,
                type_native,
                doc_type: doc_param.and_then(|p| p.ty.clone()),
                doc_description: doc_param
                    .filter(|p| !p.description.is_empty())
                    .map(|p| p.description.clone()),
                default,
                variadic,
                by_ref,
                promoted,
                visibility,
            });
        }
        params
    }

    fn variable_parts(&self, node: Node<'_>) -> Option<(String, Range, Range)> {
        let full = self.range(node);
        let mut cursor = node.walk();
        let name_node = node
            .named_children(&mut cursor)
            .find(|child| child.kind() == "name")?;
        let name = self.text_of(name_node).trim().to_string();
        if name.is_empty() {
            return None;
        }
        Some((name, self.range(name_node), full))
    }

    fn add_variable_use(&mut self, node: Node<'_>) {
        let Some((name, name_range, full_range)) = self.variable_parts(node) else {
            return;
        };
        if name == "this" {
            self.result.refs.push(Ref {
                kind: RefKind::This {
                    scope_id: self.current_scope,
                },
                range: name_range,
                full_range,
            });
            return;
        }
        self.result.refs.push(Ref {
            kind: RefKind::Variable {
                name,
                scope_id: self.current_scope,
                declaration: false,
            },
            range: name_range,
            full_range,
        });
    }

    fn add_variable_declaration(
        &mut self,
        node: Node<'_>,
        declaration_type: Option<&str>,
        rhs: Option<ExprRef>,
    ) -> Option<(String, Position)> {
        let (name, name_range, full_range) = self.variable_parts(node)?;
        if name == "this" {
            return None;
        }
        self.result.refs.push(Ref {
            kind: RefKind::Variable {
                name: name.clone(),
                scope_id: self.current_scope,
                declaration: true,
            },
            range: name_range,
            full_range,
        });
        let position = name_range.start;
        if declaration_type.is_some() || rhs.is_some() {
            self.result.assignments.push(VarAssignment {
                scope_id: self.current_scope,
                name: name.clone(),
                position,
                rhs: rhs.unwrap_or(ExprRef::Unknown),
                explicit_type: declaration_type.map(str::to_string),
            });
        }
        Some((name, position))
    }

    fn handle_function_definition(&mut self, node: Node<'_>, doc: Option<PhpDoc>) {
        self.mark_block_used();
        let Some(name_node) = node.child_by_field_name("name") else {
            return;
        };
        let name = self.text_of(name_node).trim().to_string();
        let ns_block = self.current_block;
        let ns = self.current_namespace();
        let fqn = self.qualify(&name);
        let doc = doc.unwrap_or_default();
        let name_range = self.range(name_node);
        let full_range = self.range(node);
        let params = node
            .child_by_field_name("parameters")
            .map(|params| self.parse_params(params, &doc))
            .unwrap_or_default();
        let return_node = node.child_by_field_name("return_type");
        if let Some(return_node) = return_node {
            self.add_type_refs(return_node);
        }
        let return_type_native = return_node
            .map(|n| self.text_of(n).trim().to_string())
            .filter(|s| !s.is_empty());
        let class = self.current_class().cloned();
        self.result.functions.push(FunctionDecl {
            name,
            fqn,
            namespace: ns,
            namespace_block: ns_block,
            name_range,
            full_range,
            params: params.clone(),
            return_type_native,
            doc,
        });
        let scope_id = self.new_scope(
            full_range,
            class.as_ref().map(|c| c.fqn.clone()),
            class.as_ref().and_then(|c| c.parent.clone()),
            ns_block,
            params.clone(),
        );
        let previous_scope = self.current_scope;
        self.current_scope = scope_id;
        for param in &params {
            self.result.refs.push(Ref {
                kind: RefKind::Variable {
                    name: param.name.clone(),
                    scope_id,
                    declaration: true,
                },
                range: param.name_range,
                full_range: param.name_range,
            });
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_node(body, None);
        }
        self.current_scope = previous_scope;
    }

    fn new_scope(
        &mut self,
        range: Range,
        class_fqn: Option<String>,
        parent_fqn: Option<String>,
        namespace_block: usize,
        params: Vec<Param>,
    ) -> u32 {
        let id = self.next_scope;
        self.next_scope += 1;
        self.result.scopes.push(Scope {
            id,
            range,
            class_fqn,
            parent_fqn,
            namespace_block,
            params,
        });
        id
    }

    fn handle_method(&mut self, node: Node<'_>, doc: PhpDoc) {
        let Some(name_node) = node.child_by_field_name("name") else {
            return;
        };
        let Some(class) = self.current_class().cloned() else {
            return;
        };
        let name = self.text_of(name_node).trim().to_string();
        let name_range = self.range(name_node);
        let full_range = self.range(node);
        let params = node
            .child_by_field_name("parameters")
            .map(|params| self.parse_params(params, &doc))
            .unwrap_or_default();
        let return_node = node.child_by_field_name("return_type");
        if let Some(return_node) = return_node {
            self.add_type_refs(return_node);
        }
        let return_type_native = return_node
            .map(|n| self.text_of(n).trim().to_string())
            .filter(|s| !s.is_empty());
        let mut visibility = None;
        let mut static_modifier = false;
        let mut abstract_modifier = false;
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in &children {
            match child.kind() {
                "visibility_modifier" => visibility = Some(self.text_of(*child).trim().to_string()),
                "static_modifier" => static_modifier = true,
                "abstract_modifier" => abstract_modifier = true,
                _ => {}
            }
        }
        let member = MemberDecl {
            kind: MemberKind::Method,
            name: name.clone(),
            name_range,
            full_range,
            doc: doc.clone(),
            type_native: return_type_native.clone(),
            type_doc: doc.returns.clone(),
            params: params.clone(),
            static_modifier,
            visibility: visibility.clone(),
            abstract_modifier,
            is_virtual: false,
            value: None,
            class_fqn: class.fqn.clone(),
            namespace_block: class.namespace_block,
        };
        self.result.types[class.type_index].members.push(member);
        for param in params.iter().filter(|param| param.promoted) {
            let type_doc = doc.param_type(&param.name).map(str::to_string);
            let property = MemberDecl {
                kind: MemberKind::Property,
                name: param.name.clone(),
                name_range: param.name_range,
                full_range: param.name_range,
                doc: PhpDoc::default(),
                type_native: param.type_native.clone(),
                type_doc,
                params: Vec::new(),
                static_modifier: false,
                visibility: param
                    .visibility
                    .clone()
                    .or_else(|| Some("public".to_string())),
                abstract_modifier: false,
                is_virtual: false,
                value: param.default.clone(),
                class_fqn: class.fqn.clone(),
                namespace_block: class.namespace_block,
            };
            self.result.types[class.type_index].members.push(property);
        }
        let scope_id = self.new_scope(
            full_range,
            Some(class.fqn.clone()),
            class.parent.clone(),
            class.namespace_block,
            params.clone(),
        );
        let previous_scope = self.current_scope;
        self.current_scope = scope_id;
        for param in &params {
            self.result.refs.push(Ref {
                kind: RefKind::Variable {
                    name: param.name.clone(),
                    scope_id,
                    declaration: true,
                },
                range: param.name_range,
                full_range: param.name_range,
            });
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_node(body, None);
        }
        self.current_scope = previous_scope;
    }

    fn handle_property(&mut self, node: Node<'_>, doc: PhpDoc) {
        let Some(class) = self.current_class().cloned() else {
            return;
        };
        let type_node = node.child_by_field_name("type");
        if let Some(type_node) = type_node {
            self.add_type_refs(type_node);
        }
        let type_native = type_node
            .map(|n| self.text_of(n).trim().to_string())
            .filter(|s| !s.is_empty());
        let mut visibility = None;
        let mut static_modifier = false;
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in &children {
            match child.kind() {
                "visibility_modifier" => visibility = Some(self.text_of(*child).trim().to_string()),
                "static_modifier" => static_modifier = true,
                _ => {}
            }
        }
        for child in children {
            if child.kind() != "property_element" {
                continue;
            }
            let Some(name_node) = child.child_by_field_name("name") else {
                continue;
            };
            let Some((name, name_range, _)) = self.variable_parts(name_node) else {
                continue;
            };
            let full_range = self.range(child);
            let default_node = child.child_by_field_name("default_value");
            let value = default_node
                .map(|n| self.text_of(n).trim().to_string())
                .filter(|s| s.len() < 120);
            if let Some(default_node) = default_node {
                self.walk_node(default_node, None);
            }
            let type_doc = doc
                .var_type(Some(&name))
                .or_else(|| doc.var_type(None))
                .map(str::to_string);
            let member = MemberDecl {
                kind: MemberKind::Property,
                name,
                name_range,
                full_range,
                doc: doc.clone(),
                type_native: type_native.clone(),
                type_doc,
                params: Vec::new(),
                static_modifier,
                visibility: visibility.clone(),
                abstract_modifier: false,
                is_virtual: false,
                value,
                class_fqn: class.fqn.clone(),
                namespace_block: class.namespace_block,
            };
            self.result.types[class.type_index].members.push(member);
        }
    }

    fn handle_class_const(&mut self, node: Node<'_>, doc: PhpDoc) {
        let Some(class) = self.current_class().cloned() else {
            return;
        };
        let type_node = node.child_by_field_name("type");
        if let Some(type_node) = type_node {
            self.add_type_refs(type_node);
        }
        let type_native = type_node
            .map(|n| self.text_of(n).trim().to_string())
            .filter(|s| !s.is_empty());
        let mut visibility = None;
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in &children {
            if child.kind() == "visibility_modifier" {
                visibility = Some(self.text_of(*child).trim().to_string());
            }
        }
        for child in children {
            if child.kind() != "const_element" {
                continue;
            }
            let mut inner = child.walk();
            let parts: Vec<Node<'_>> = child.named_children(&mut inner).collect();
            let Some(name_node) = parts.iter().copied().find(|n| n.kind() == "name") else {
                continue;
            };
            let name = self.text_of(name_node).trim().to_string();
            if name.is_empty() {
                continue;
            }
            let name_range = self.range(name_node);
            let full_range = self.range(child);
            let value = parts.last().filter(|n| n.kind() != "name").map(|n| {
                let text = self.text_of(*n).trim().to_string();
                text
            });
            for part in parts.iter().copied().filter(|n| n.kind() != "name") {
                self.walk_node(part, None);
            }
            let member = MemberDecl {
                kind: MemberKind::Constant,
                name: name.clone(),
                name_range,
                full_range,
                doc: doc.clone(),
                type_native: type_native.clone(),
                type_doc: doc.var_type(Some(&name)).map(str::to_string),
                params: Vec::new(),
                static_modifier: false,
                visibility: visibility.clone(),
                abstract_modifier: false,
                is_virtual: false,
                value: value.filter(|s| s.len() < 120),
                class_fqn: class.fqn.clone(),
                namespace_block: class.namespace_block,
            };
            self.result.types[class.type_index].members.push(member);
        }
    }

    fn handle_global_const(&mut self, node: Node<'_>, doc: Option<PhpDoc>) {
        self.mark_block_used();
        let doc = doc.unwrap_or_default();
        let type_node = node.child_by_field_name("type");
        if let Some(type_node) = type_node {
            self.add_type_refs(type_node);
        }
        let type_native = type_node
            .map(|n| self.text_of(n).trim().to_string())
            .filter(|s| !s.is_empty());
        let ns_block = self.current_block;
        let ns = self.current_namespace();
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            if child.kind() != "const_element" {
                continue;
            }
            let mut inner = child.walk();
            let parts: Vec<Node<'_>> = child.named_children(&mut inner).collect();
            let Some(name_node) = parts.iter().copied().find(|n| n.kind() == "name") else {
                continue;
            };
            let name = self.text_of(name_node).trim().to_string();
            if name.is_empty() {
                continue;
            }
            let fqn = self.qualify(&name);
            let value = parts
                .last()
                .filter(|n| n.kind() != "name")
                .map(|n| self.text_of(*n).trim().to_string());
            for part in parts.iter().copied().filter(|n| n.kind() != "name") {
                self.walk_node(part, None);
            }
            self.result.constants.push(ConstDecl {
                name: name.clone(),
                fqn,
                namespace: ns.clone(),
                namespace_block: ns_block,
                name_range: self.range(name_node),
                full_range: self.range(child),
                type_native: type_native.clone(),
                type_doc: doc.var_type(Some(&name)).map(str::to_string),
                doc: doc.clone(),
                value,
            });
        }
    }

    fn handle_enum_case(&mut self, node: Node<'_>, doc: PhpDoc) {
        let Some(class) = self.current_class().cloned() else {
            return;
        };
        let Some(name_node) = node.child_by_field_name("name") else {
            return;
        };
        let name = self.text_of(name_node).trim().to_string();
        let value_node = node.child_by_field_name("value");
        if let Some(value_node) = value_node {
            self.walk_node(value_node, None);
        }
        let member = MemberDecl {
            kind: MemberKind::EnumCase,
            name,
            name_range: self.range(name_node),
            full_range: self.range(node),
            doc,
            type_native: None,
            type_doc: None,
            params: Vec::new(),
            static_modifier: true,
            visibility: Some("public".to_string()),
            abstract_modifier: false,
            is_virtual: false,
            value: value_node
                .map(|n| self.text_of(n).trim().to_string())
                .filter(|s| s.len() < 120),
            class_fqn: class.fqn.clone(),
            namespace_block: class.namespace_block,
        };
        self.result.types[class.type_index].members.push(member);
    }

    fn handle_trait_use(&mut self, node: Node<'_>) {
        let Some(class) = self.current_class().cloned() else {
            return;
        };
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        let mut trait_fqns = Vec::new();
        for child in children {
            match child.kind() {
                "name" | "qualified_name" | "relative_name" => {
                    trait_fqns.push(self.add_class_ref(child));
                }
                "use_list" => {
                    let mut inner = child.walk();
                    let items: Vec<Node<'_>> = child.named_children(&mut inner).collect();
                    for item in items {
                        match item.kind() {
                            "name" | "qualified_name" | "relative_name" => {
                                trait_fqns.push(self.add_class_ref(item));
                            }
                            "use_instead_of_clause" | "use_as_clause" => {
                                let mut cursor2 = item.walk();
                                let names: Vec<Node<'_>> = item
                                    .named_children(&mut cursor2)
                                    .filter(|n| {
                                        matches!(
                                            n.kind(),
                                            "name" | "qualified_name" | "relative_name"
                                        )
                                    })
                                    .collect();
                                if let Some(first) = names.first().copied() {
                                    // Only the qualifier before `::` is a class reference.
                                    if item.kind() == "use_as_clause" {
                                        let text = self.text_of(item);
                                        if let Some(scope) = text.split("::").next() {
                                            if !scope.trim().is_empty()
                                                && !scope.trim().contains('$')
                                            {
                                                // best-effort: resolve the first name node
                                                let _ = self.add_class_ref(first);
                                            }
                                        }
                                    } else {
                                        for name in names {
                                            let _ = self.add_class_ref(name);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if !trait_fqns.is_empty() {
            let traits = &mut self.result.types[class.type_index].traits;
            for fqn in trait_fqns {
                if !traits
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&fqn))
                {
                    traits.push(fqn);
                }
            }
        }
    }

    fn add_type_refs(&mut self, node: Node<'_>) {
        match node.kind() {
            "name" | "qualified_name" | "relative_name" => {
                let raw = self.text_of(node).trim();
                let lower = raw.to_ascii_lowercase();
                if PRIMITIVE_TYPES.contains(&lower.as_str()) {
                    return;
                }
                if lower == "self" || lower == "static" || lower == "parent" {
                    return;
                }
                self.add_class_ref(node);
            }
            "primitive_type" | "bottom_type" => {}
            "optional_type" | "union_type" | "intersection_type" | "type_list" | "type"
            | "named_type" | "disjunctive_type" => {
                let mut cursor = node.walk();
                let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
                for child in children {
                    self.add_type_refs(child);
                }
            }
            _ => {
                let mut cursor = node.walk();
                let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
                for child in children {
                    if matches!(
                        child.kind(),
                        "name" | "qualified_name" | "relative_name" | "primitive_type"
                    ) {
                        self.add_type_refs(child);
                    }
                }
            }
        }
    }

    fn handle_bare_name(&mut self, node: Node<'_>) {
        let raw = self.text_of(node).trim();
        if raw.is_empty() {
            return;
        }
        let lower = raw.to_ascii_lowercase();
        if matches!(lower.as_str(), "true" | "false" | "null") {
            return;
        }
        let (name, candidates) = self.resolve_constant_text(raw);
        let range = self.range(node);
        self.result.refs.push(Ref {
            kind: RefKind::Constant { name, candidates },
            range,
            full_range: range,
        });
    }

    fn handle_bare_qualified_name(&mut self, node: Node<'_>) {
        // A qualified name in a value position is a constant reference; handled
        // parents (calls, `new`, scopes, types) never recurse here.
        let raw = self.text_of(node).trim();
        if raw.is_empty() {
            return;
        }
        let (name, candidates) = self.resolve_constant_text(raw);
        let short_node = last_name_node(node);
        let range = self.range(short_node);
        self.result.refs.push(Ref {
            kind: RefKind::Constant { name, candidates },
            range,
            full_range: self.range(node),
        });
    }

    fn handle_arguments(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            self.walk_node(child, None);
        }
    }

    fn handle_argument(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        let value = if children.len() >= 2 && children[0].kind() == "name" {
            children.last().copied()
        } else {
            children.first().copied()
        };
        if let Some(value) = value {
            self.walk_node(value, None);
        }
    }

    fn expr_ref(&mut self, node: Node<'_>) -> ExprRef {
        match node.kind() {
            "variable_name" => {
                let Some((name, _, _)) = self.variable_parts(node) else {
                    return ExprRef::Unknown;
                };
                if name == "this" {
                    ExprRef::This {
                        scope_id: self.current_scope,
                    }
                } else {
                    ExprRef::Variable {
                        name,
                        scope_id: self.current_scope,
                    }
                }
            }
            "name" | "qualified_name" | "relative_name" => {
                let raw = self.text_of(node).trim();
                let lower = raw.to_ascii_lowercase();
                if lower == "true" || lower == "false" {
                    return ExprRef::Literal("bool".to_string());
                }
                if lower == "null" {
                    return ExprRef::Literal("null".to_string());
                }
                let (fqn, _) = self.resolve_class_text(raw);
                ExprRef::StaticClass { class: fqn }
            }
            "relative_scope" => {
                let raw = self.text_of(node).trim();
                let class = if raw.eq_ignore_ascii_case("parent") {
                    self.current_class().and_then(|c| c.parent.clone())
                } else {
                    self.current_class().map(|c| c.fqn.clone())
                };
                match class {
                    Some(class) => ExprRef::StaticClass { class },
                    None => ExprRef::Unknown,
                }
            }
            "object_creation_expression" => {
                let mut cursor = node.walk();
                let class_node = node.named_children(&mut cursor).find(|child| {
                    matches!(child.kind(), "name" | "qualified_name" | "relative_name")
                });
                match class_node {
                    Some(class_node) => ExprRef::New {
                        class: self.expr_new_class(class_node),
                    },
                    None => ExprRef::Unknown,
                }
            }
            "function_call_expression" => {
                if let Some(function) = node.child_by_field_name("function") {
                    if matches!(function.kind(), "name" | "qualified_name" | "relative_name") {
                        let raw = self.text_of(function).trim();
                        let (name, candidates) = self.resolve_function_text(raw);
                        return ExprRef::FunctionCall { name, candidates };
                    }
                }
                ExprRef::Unknown
            }
            "member_call_expression" | "nullsafe_member_call_expression" => {
                let Some(object) = node.child_by_field_name("object") else {
                    return ExprRef::Unknown;
                };
                let Some(name_node) = node.child_by_field_name("name") else {
                    return ExprRef::Unknown;
                };
                if name_node.kind() != "name" {
                    return ExprRef::Unknown;
                }
                let method = self.text_of(name_node).trim().to_string();
                let receiver = self.expr_ref(object);
                ExprRef::MethodCall {
                    receiver: Box::new(receiver),
                    method,
                }
            }
            "member_access_expression" | "nullsafe_member_access_expression" => {
                let Some(object) = node.child_by_field_name("object") else {
                    return ExprRef::Unknown;
                };
                let Some(name_node) = node.child_by_field_name("name") else {
                    return ExprRef::Unknown;
                };
                if name_node.kind() != "name" {
                    return ExprRef::Unknown;
                }
                let property = self.text_of(name_node).trim().to_string();
                let receiver = self.expr_ref(object);
                ExprRef::PropertyAccess {
                    receiver: Box::new(receiver),
                    property,
                }
            }
            "scoped_call_expression" => {
                let Some(scope) = node.child_by_field_name("scope") else {
                    return ExprRef::Unknown;
                };
                let class = self.class_scope_fqn(scope);
                let Some(name_node) = node.child_by_field_name("name") else {
                    return ExprRef::Unknown;
                };
                match (class, name_node.kind() == "name") {
                    (Some(class), true) => ExprRef::StaticMethodCall {
                        class,
                        method: self.text_of(name_node).trim().to_string(),
                    },
                    _ => match self.expr_ref(scope) {
                        ExprRef::StaticClass { class } => ExprRef::StaticMethodCall {
                            class,
                            method: self.text_of(name_node).trim().to_string(),
                        },
                        _ => ExprRef::Unknown,
                    },
                }
            }
            "class_constant_access_expression" => {
                let mut cursor = node.walk();
                let named: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
                if named.len() >= 2 {
                    let scope = named[0];
                    let const_node = named[named.len() - 1];
                    if const_node.kind() == "name" {
                        let class =
                            self.class_scope_fqn(scope)
                                .or_else(|| match self.expr_ref(scope) {
                                    ExprRef::StaticClass { class } => Some(class),
                                    _ => None,
                                });
                        if let Some(class) = class {
                            return ExprRef::ClassConst {
                                class,
                                name: self.text_of(const_node).trim().to_string(),
                            };
                        }
                    }
                }
                ExprRef::Unknown
            }
            "scoped_property_access_expression" => {
                let Some(scope) = node.child_by_field_name("scope") else {
                    return ExprRef::Unknown;
                };
                let _ = scope;
                ExprRef::Unknown
            }
            "parenthesized_expression" => {
                let mut cursor = node.walk();
                if let Some(child) = node.named_children(&mut cursor).next() {
                    return self.expr_ref(child);
                }
                ExprRef::Unknown
            }
            "assignment_expression" | "reference_assignment_expression" => {
                if let Some(right) = node.child_by_field_name("right") {
                    return self.expr_ref(right);
                }
                ExprRef::Unknown
            }
            "cast_expression" => {
                if let Some(value) = node.child_by_field_name("value") {
                    return self.expr_ref(value);
                }
                ExprRef::Unknown
            }
            "clone_expression" => {
                let mut cursor = node.walk();
                if let Some(child) = node.named_children(&mut cursor).next() {
                    return self.expr_ref(child);
                }
                ExprRef::Unknown
            }
            "subscript_expression" => {
                let mut cursor = node.walk();
                if let Some(child) = node.named_children(&mut cursor).next() {
                    return ExprRef::ElementOf(Box::new(self.expr_ref(child)));
                }
                ExprRef::Unknown
            }
            "string" | "encapsed_string" | "heredoc" | "nowdoc" => {
                ExprRef::Literal("string".to_string())
            }
            "integer" => ExprRef::Literal("int".to_string()),
            "float" => ExprRef::Literal("float".to_string()),
            "array_creation_expression" => ExprRef::Literal("array".to_string()),
            _ => ExprRef::Unknown,
        }
    }

    fn handle_function_call(&mut self, node: Node<'_>) {
        if let Some(function) = node.child_by_field_name("function") {
            match function.kind() {
                "name" | "qualified_name" | "relative_name" => {
                    let raw = self.text_of(function).trim().to_string();
                    let (name, candidates) = self.resolve_function_text(&raw);
                    let short_node = last_name_node(function);
                    self.result.refs.push(Ref {
                        kind: RefKind::Function { name, candidates },
                        range: self.range(short_node),
                        full_range: self.range(function),
                    });
                }
                _ => self.walk_node(function, None),
            }
        }
        if let Some(arguments) = node.child_by_field_name("arguments") {
            self.handle_arguments(arguments);
        }
    }

    fn handle_member_call(&mut self, node: Node<'_>) {
        let object = node.child_by_field_name("object");
        let name_node = node.child_by_field_name("name");
        if let Some(object) = object {
            let receiver = self.expr_ref(object);
            self.walk_node(object, None);
            if let Some(name_node) = name_node {
                if name_node.kind() == "name" {
                    self.result.refs.push(Ref {
                        kind: RefKind::Method {
                            name: self.text_of(name_node).trim().to_string(),
                            receiver,
                        },
                        range: self.range(name_node),
                        full_range: self.range(node),
                    });
                } else {
                    self.walk_node(name_node, None);
                }
            }
        } else if let Some(name_node) = name_node {
            self.walk_node(name_node, None);
        }
        if let Some(arguments) = node.child_by_field_name("arguments") {
            self.handle_arguments(arguments);
        }
    }

    fn handle_member_access(&mut self, node: Node<'_>) {
        let object = node.child_by_field_name("object");
        let name_node = node.child_by_field_name("name");
        if let Some(object) = object {
            let receiver = self.expr_ref(object);
            self.walk_node(object, None);
            if let Some(name_node) = name_node {
                if name_node.kind() == "name" {
                    self.result.refs.push(Ref {
                        kind: RefKind::Property {
                            name: self.text_of(name_node).trim().to_string(),
                            receiver,
                        },
                        range: self.range(name_node),
                        full_range: self.range(node),
                    });
                } else {
                    self.walk_node(name_node, None);
                }
            }
        } else if let Some(name_node) = name_node {
            self.walk_node(name_node, None);
        }
    }

    fn handle_scoped_call(&mut self, node: Node<'_>) {
        let scope = node.child_by_field_name("scope");
        let class = scope.and_then(|scope| match scope.kind() {
            "name" | "qualified_name" | "relative_name" | "relative_scope" => {
                self.add_class_scope(scope)
            }
            _ => {
                self.walk_node(scope, None);
                match self.expr_ref(scope) {
                    ExprRef::StaticClass { class } => Some(class),
                    _ => None,
                }
            }
        });
        if let Some(name_node) = node.child_by_field_name("name") {
            if name_node.kind() == "name" {
                if let Some(class) = class {
                    self.result.refs.push(Ref {
                        kind: RefKind::StaticMethod {
                            name: self.text_of(name_node).trim().to_string(),
                            class,
                        },
                        range: self.range(name_node),
                        full_range: self.range(node),
                    });
                }
            } else {
                self.walk_node(name_node, None);
            }
        }
        if let Some(arguments) = node.child_by_field_name("arguments") {
            self.handle_arguments(arguments);
        }
    }

    fn handle_scoped_property(&mut self, node: Node<'_>) {
        let scope = node.child_by_field_name("scope");
        let class = scope.and_then(|scope| match scope.kind() {
            "name" | "qualified_name" | "relative_name" | "relative_scope" => {
                self.add_class_scope(scope)
            }
            _ => {
                self.walk_node(scope, None);
                None
            }
        });
        if let Some(name_node) = node.child_by_field_name("name") {
            if name_node.kind() == "variable_name" {
                if let Some((name, name_range, full_range)) = self.variable_parts(name_node) {
                    if let Some(class) = class {
                        self.result.refs.push(Ref {
                            kind: RefKind::StaticProperty { name, class },
                            range: name_range,
                            full_range,
                        });
                    }
                }
            } else {
                self.walk_node(name_node, None);
            }
        }
    }

    fn handle_class_constant(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let named: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        if named.len() < 2 {
            self.walk_children(node);
            return;
        }
        let scope = named[0];
        let const_node = named[named.len() - 1];
        let class = match scope.kind() {
            "name" | "qualified_name" | "relative_name" | "relative_scope" => {
                self.add_class_scope(scope)
            }
            _ => {
                self.walk_node(scope, None);
                match self.expr_ref(scope) {
                    ExprRef::StaticClass { class } => Some(class),
                    _ => None,
                }
            }
        };
        if const_node.kind() == "name" {
            let name = self.text_of(const_node).trim();
            if !name.eq_ignore_ascii_case("class") {
                if let Some(class) = class {
                    self.result.refs.push(Ref {
                        kind: RefKind::ClassConstant {
                            name: name.to_string(),
                            class,
                        },
                        range: self.range(const_node),
                        full_range: self.range(node),
                    });
                }
            }
        } else {
            self.walk_node(const_node, None);
        }
    }

    fn handle_object_creation(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                "name" | "qualified_name" | "relative_name" => {
                    self.add_new_class_ref(child);
                }
                "anonymous_class" => self.handle_anonymous_class(child),
                "arguments" => self.handle_arguments(child),
                _ => self.walk_node(child, None),
            }
        }
    }

    fn handle_anonymous_class(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                "base_clause" | "class_interface_clause" => {
                    let mut inner = child.walk();
                    let names: Vec<Node<'_>> = child
                        .named_children(&mut inner)
                        .filter(|n| matches!(n.kind(), "name" | "qualified_name" | "relative_name"))
                        .collect();
                    for name in names {
                        self.add_class_ref(name);
                    }
                }
                "arguments" => self.handle_arguments(child),
                "declaration_list" => self.walk_children(child),
                _ => {}
            }
        }
    }

    fn handle_binary(&mut self, node: Node<'_>) {
        let mut is_instanceof = false;
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if !child.is_named() && child.kind() == "instanceof" {
                is_instanceof = true;
                break;
            }
            let text = self.text_of(child);
            if !child.is_named() && text.trim() == "instanceof" {
                is_instanceof = true;
                break;
            }
        }
        if is_instanceof {
            let mut cursor = node.walk();
            let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
            if let Some(left) = children.first() {
                self.walk_node(*left, None);
            }
            if let Some(right) = children.get(1) {
                if matches!(right.kind(), "name" | "qualified_name" | "relative_name") {
                    self.add_class_ref(*right);
                } else {
                    self.walk_node(*right, None);
                }
            }
            return;
        }
        self.walk_children(node);
    }

    fn handle_closure(&mut self, node: Node<'_>) {
        // `use ($x)` references live in the outer scope.
        if node.kind() == "anonymous_function" {
            let mut cursor = node.walk();
            let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
            for child in &children {
                if child.kind() == "anonymous_function_use_clause" {
                    self.walk_node(*child, None);
                }
            }
        }
        let doc = PhpDoc::default();
        let params = node
            .child_by_field_name("parameters")
            .map(|params| self.parse_params(params, &doc))
            .unwrap_or_default();
        let return_node = node.child_by_field_name("return_type");
        if let Some(return_node) = return_node {
            self.add_type_refs(return_node);
        }
        let class = self.current_class().cloned();
        let ns_block = self.current_block;
        let range = self.range(node);
        let scope_id = self.new_scope(
            range,
            class.as_ref().map(|c| c.fqn.clone()),
            class.as_ref().and_then(|c| c.parent.clone()),
            ns_block,
            params.clone(),
        );
        let previous_scope = self.current_scope;
        self.current_scope = scope_id;
        for param in &params {
            self.result.refs.push(Ref {
                kind: RefKind::Variable {
                    name: param.name.clone(),
                    scope_id,
                    declaration: true,
                },
                range: param.name_range,
                full_range: param.name_range,
            });
        }
        if node.kind() == "arrow_function" {
            // Arrow function body is the last named child after `=>`.
            let mut cursor = node.walk();
            let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
            let body = children
                .iter()
                .rev()
                .find(|child| {
                    child.kind() != "formal_parameters" && child.kind() != "attribute_list"
                })
                .copied();
            if let Some(body) = body {
                self.walk_node(body, None);
            }
        } else if let Some(body) = node.child_by_field_name("body") {
            self.walk_node(body, None);
        }
        self.current_scope = previous_scope;
    }

    fn handle_static_variable(&mut self, node: Node<'_>) {
        let name_node = node.child_by_field_name("name");
        let value_node = node.child_by_field_name("value");
        let rhs = value_node
            .map(|n| self.expr_ref(n))
            .unwrap_or(ExprRef::Unknown);
        if let Some(name_node) = name_node {
            if name_node.kind() == "variable_name" {
                self.add_variable_declaration(
                    name_node,
                    None,
                    Some(if value_node.is_some() {
                        rhs
                    } else {
                        ExprRef::Unknown
                    }),
                );
            }
        }
        if let Some(value_node) = value_node {
            self.walk_node(value_node, None);
        }
    }

    fn handle_foreach(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        let mut iterable: Option<Node<'_>> = None;
        for child in &children {
            match child.kind() {
                "pair" | "compound_statement" => {}
                _ if iterable.is_none() => {
                    iterable = Some(*child);
                }
                _ => {}
            }
        }
        let iterable_ref = iterable
            .map(|n| self.expr_ref(n))
            .unwrap_or(ExprRef::Unknown);
        if let Some(iterable) = iterable {
            self.walk_node(iterable, None);
        }
        for child in children {
            match child.kind() {
                "pair" => {
                    let mut pair_cursor = child.walk();
                    let parts: Vec<Node<'_>> = child.named_children(&mut pair_cursor).collect();
                    for (idx, part) in parts.iter().enumerate() {
                        if part.kind() == "variable_name" {
                            let rhs = if idx == parts.len().saturating_sub(1) {
                                ExprRef::ElementOf(Box::new(iterable_ref.clone()))
                            } else {
                                ExprRef::Unknown
                            };
                            self.add_variable_declaration(*part, None, Some(rhs));
                        } else {
                            self.walk_node(*part, None);
                        }
                    }
                }
                "variable_name" => {
                    self.add_variable_declaration(
                        child,
                        None,
                        Some(ExprRef::ElementOf(Box::new(iterable_ref.clone()))),
                    );
                }
                "compound_statement" => self.walk_node(child, None),
                _ => {}
            }
        }
    }

    fn handle_catch(&mut self, node: Node<'_>) {
        let type_node = node.child_by_field_name("type");
        if let Some(type_node) = type_node {
            self.add_type_refs(type_node);
        }
        let name_node = node.child_by_field_name("name");
        if let Some(name_node) = name_node {
            if name_node.kind() == "variable_name" {
                self.add_variable_declaration(name_node, None, None);
            }
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_node(body, None);
        }
    }

    fn handle_assignment(&mut self, node: Node<'_>, doc: Option<PhpDoc>) {
        let left = node.child_by_field_name("left");
        let right = node.child_by_field_name("right");
        let rhs = right.map(|n| self.expr_ref(n)).unwrap_or(ExprRef::Unknown);
        let mut explicit_types: Vec<(Option<String>, Option<String>)> = Vec::new();
        if let Some(doc) = &doc {
            for (var_name, ty) in &doc.vars {
                explicit_types.push((var_name.clone(), Some(ty.clone())));
            }
            if doc.vars.is_empty() && doc.returns.is_some() {
                // not a type source for variables
            }
        }
        let mut assigned_names: Vec<String> = Vec::new();
        if let Some(left) = left {
            self.handle_assignment_left(left, &rhs, &explicit_types, &mut assigned_names);
        }
        if let Some(right) = right {
            self.walk_node(right, None);
        }
    }

    fn handle_assignment_left(
        &mut self,
        left: Node<'_>,
        rhs: &ExprRef,
        explicit: &[(Option<String>, Option<String>)],
        assigned_names: &mut Vec<String>,
    ) {
        match left.kind() {
            "variable_name" => {
                let name_opt = self.variable_parts(left).map(|(name, _, _)| name);
                let explicit_type = name_opt.as_ref().and_then(|name| {
                    explicit
                        .iter()
                        .find(|(var, _)| var.as_deref() == Some(name.as_str()))
                        .map(|(_, ty)| ty.clone())
                        .or_else(|| {
                            explicit
                                .iter()
                                .find(|(var, _)| var.is_none())
                                .map(|(_, ty)| ty.clone())
                        })
                        .flatten()
                });
                if let Some((name, _)) =
                    self.add_variable_declaration(left, explicit_type.as_deref(), Some(rhs.clone()))
                {
                    assigned_names.push(name);
                }
            }
            "list_literal" | "array_creation_expression" | "expression_list" => {
                let mut cursor = left.walk();
                let children: Vec<Node<'_>> = left.named_children(&mut cursor).collect();
                for child in children {
                    self.handle_assignment_left(child, rhs, explicit, assigned_names);
                }
            }
            "array_element_initializer" => {
                let mut cursor = left.walk();
                if let Some(child) = left.named_children(&mut cursor).next() {
                    self.handle_assignment_left(child, rhs, explicit, assigned_names);
                }
            }
            _ => self.walk_node(left, None),
        }
    }
}

fn doc_contains_word(text: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let mut offset = 0usize;
    while let Some(found) = text[offset..].find(word) {
        let start = offset + found;
        let end = start + word.len();
        let boundary_before = start == 0
            || !text[..start]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
        let boundary_after = end >= text.len()
            || !text[end..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
        if boundary_before && boundary_after {
            return true;
        }
        offset = end;
    }
    false
}
