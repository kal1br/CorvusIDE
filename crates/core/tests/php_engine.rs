use corvus_core::php::{
    FileFingerprint, LineIndex, LocalSource, MAX_FILE_BYTES, PhpDoc, PhpEngine, TypeExpr,
    WorkspaceSource, path_to_uri,
};
use lsp_types::{CompletionItemKind, Diagnostic, Position, Range, TextEdit, WorkspaceEdit};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn engine_with(files: &[(&str, &str)]) -> PhpEngine {
    let root = PathBuf::from("/project");
    let (engine, source) = PhpEngine::in_memory(&root);
    for (path, text) in files {
        source.insert(root.join(path), *text);
    }
    engine
}

fn pos_of(text: &str, needle: &str, nth: usize) -> Position {
    let idx = text
        .match_indices(needle)
        .nth(nth)
        .unwrap_or_else(|| panic!("missing {needle:?} #{nth}"))
        .0;
    LineIndex::new(text).offset_to_position(text, idx)
}

fn pos_after(text: &str, needle: &str, nth: usize) -> Position {
    let idx = text
        .match_indices(needle)
        .nth(nth)
        .unwrap_or_else(|| panic!("missing {needle:?} #{nth}"))
        .0
        + needle.len();
    LineIndex::new(text).offset_to_position(text, idx)
}

fn adv(text: &str, needle: &str, nth: usize, extra: usize) -> Position {
    let p = pos_of(text, needle, nth);
    Position::new(p.line, p.character + extra as u32)
}

fn apply_edits(text: &str, edits: &[TextEdit]) -> String {
    let index = LineIndex::new(text);
    let mut offsets: Vec<(usize, usize, String)> = edits
        .iter()
        .map(|edit| {
            (
                index.position_to_offset(text, edit.range.start),
                index.position_to_offset(text, edit.range.end),
                edit.new_text.clone(),
            )
        })
        .collect();
    offsets.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = text.to_string();
    for (start, end, new_text) in offsets {
        out.replace_range(start..end, &new_text);
    }
    out
}

fn hover_text(hover: &lsp_types::Hover) -> String {
    match &hover.contents {
        lsp_types::HoverContents::Markup(markup) => markup.value.clone(),
        other => format!("{other:?}"),
    }
}

fn apply_workspace_edit(text: &str, path: &Path, edit: &WorkspaceEdit) -> String {
    let uri = path_to_uri(path);
    let edits = edit
        .changes
        .as_ref()
        .and_then(|changes| changes.get(&uri))
        .cloned()
        .unwrap_or_default();
    apply_edits(text, &edits)
}

#[test]
fn parses_diagnostics_with_utf16_positions() {
    let valid = "<?php\nfunction ok(int $a): int { return $a + 1; }\n";
    let engine = engine_with(&[("valid.php", valid)]);
    assert!(engine.diagnostics(Path::new("valid.php")).is_empty());

    let broken = "<?php\n// привет 😀\nfunction broken( {\n    return 1;\n}\n";
    let engine = engine_with(&[("broken.php", broken)]);
    let diagnostics = engine.diagnostics(Path::new("broken.php"));
    assert!(!diagnostics.is_empty());
    assert!(
        diagnostics
            .iter()
            .all(|d| d.severity == Some(lsp_types::DiagnosticSeverity::ERROR))
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("Syntax error"))
    );
    assert!(diagnostics.iter().all(|d| d.range.start.line >= 2));

    // Open + change refresh diagnostics for the same document.
    let path = Path::new("broken.php");
    let diagnostics = engine.did_change(path, valid);
    assert!(diagnostics.is_empty());
    assert!(engine.diagnostics(path).is_empty());
}

#[test]
fn phpdoc_and_type_expression_api() {
    let doc = PhpDoc::parse(
        "/**\n * User entity.\n * @param array<int, User> $users\n * @return ?User\n */",
    );
    assert_eq!(doc.description, "User entity.");
    assert_eq!(doc.param_type("users"), Some("array<int, User>"));
    assert_eq!(doc.returns.as_deref(), Some("?User"));
    assert_eq!(TypeExpr::parse("?User").render(), "?User");
}

#[test]
fn index_local_source_filters_excluded_and_big_files() {
    let dir = std::env::temp_dir().join(format!(
        "corvus-php-index-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("vendor/lib")).unwrap();
    std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::create_dir_all(dir.join(".hidden")).unwrap();
    std::fs::write(dir.join("src/Good.php"), "<?php class Good {}").unwrap();
    std::fs::write(dir.join("vendor/lib/Vendor.php"), "<?php class Vendor {}").unwrap();
    std::fs::write(dir.join("node_modules/pkg/Node.php"), "<?php class Node {}").unwrap();
    std::fs::write(dir.join(".git/Git.php"), "<?php class Git {}").unwrap();
    std::fs::write(dir.join(".hidden/Hidden.php"), "<?php class Hidden {}").unwrap();
    std::fs::write(dir.join("src/.env.php"), "<?php class Secret {}").unwrap();
    std::fs::write(
        dir.join("src/Big.php"),
        format!("<?php\n{}", "x".repeat(MAX_FILE_BYTES as usize + 10)),
    )
    .unwrap();
    std::fs::write(dir.join("src/Binary.php"), b"<?php\0class Binary {}").unwrap();

    let engine = PhpEngine::new(&dir, Arc::new(LocalSource::new()));
    assert_eq!(engine.index(), 1);
    assert_eq!(engine.indexed_file_count(), 1);
    assert!(
        !engine
            .workspace_symbols("Vendor")
            .iter()
            .any(|s| s.name == "Vendor")
    );
    assert!(
        engine
            .workspace_symbols("Good")
            .iter()
            .any(|s| s.name == "Good")
    );

    std::fs::write(dir.join("src/Second.php"), "<?php class Second {}").unwrap();
    assert_eq!(engine.index(), 2);
    std::fs::remove_file(dir.join("src/Second.php")).unwrap();
    assert_eq!(engine.index(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn index_memory_incremental_add_remove_update() {
    let engine = engine_with(&[
        (
            "src/A.php",
            "<?php\nnamespace App;\nclass Alpha { public function one(): void {} }\n",
        ),
        ("src/B.php", "<?php\nnamespace App;\nclass Beta {}\n"),
    ]);
    assert_eq!(engine.index(), 2);
    assert!(
        engine
            .workspace_symbols("Alpha")
            .iter()
            .any(|s| s.name == "Alpha")
    );

    engine.upsert_file(
        Path::new("src/C.php"),
        "<?php\nnamespace App;\nclass Gamma { public function two(): void {} }\n",
    );
    assert_eq!(engine.indexed_file_count(), 3);
    assert!(
        engine
            .workspace_symbols("Gamma")
            .iter()
            .any(|s| s.name == "Gamma")
    );

    engine.upsert_file(
        Path::new("src/B.php"),
        "<?php\nnamespace App;\nclass BetaRenamed {}\n",
    );
    assert_eq!(engine.indexed_file_count(), 3);
    assert!(
        !engine
            .workspace_symbols("Beta")
            .iter()
            .any(|s| s.name == "Beta")
    );
    assert!(
        engine
            .workspace_symbols("BetaRenamed")
            .iter()
            .any(|s| s.name == "BetaRenamed")
    );

    engine.remove_file(Path::new("src/A.php"));
    assert_eq!(engine.indexed_file_count(), 2);
    assert!(
        !engine
            .workspace_symbols("Alpha")
            .iter()
            .any(|s| s.name == "Alpha")
    );
}

#[test]
fn extracts_namespace_use_symbols_and_document_hierarchy() {
    let source = r#"<?php
namespace App\Http;

use App\Models\User;
use App\Models\Post as BlogPost;
use function App\Helpers\format;
use const App\Helpers\VERSION;

/**
 * Controller docs
 */
class Controller extends Base implements Runnable {
    use LogsTrait;

    public const int MAX = 10;
    public string $title = 'x';
    private ?User $user = null;

    /** Runs the controller */
    public function run(BlogPost $post, int $count = 0): ?User {
        $local = new User();
        format('x');
        return $this->user;
    }
}

interface Runnable {}
trait LogsTrait {}
enum Suit: string { case Hearts = 'H'; }
function helper(int $x): void {}
const TOP_LEVEL = 42;
"#;
    let engine = engine_with(&[("src/Controller.php", source)]);
    engine.did_open(Path::new("src/Controller.php"), source);
    let symbols = engine.document_symbols(Path::new("src/Controller.php"));
    let ns = symbols
        .iter()
        .find(|s| s.name == "App\\Http")
        .expect("namespace symbol");
    assert_eq!(ns.kind, lsp_types::SymbolKind::NAMESPACE);
    let children = ns.children.as_ref().unwrap();
    let class = children.iter().find(|s| s.name == "Controller").unwrap();
    assert_eq!(class.kind, lsp_types::SymbolKind::CLASS);
    let members = class.children.as_ref().unwrap();
    assert!(
        members
            .iter()
            .any(|m| m.name == "MAX" && m.kind == lsp_types::SymbolKind::CONSTANT)
    );
    assert!(
        members
            .iter()
            .any(|m| m.name == "title" && m.kind == lsp_types::SymbolKind::PROPERTY)
    );
    assert!(
        members
            .iter()
            .any(|m| m.name == "run" && m.kind == lsp_types::SymbolKind::METHOD)
    );
    assert!(
        children
            .iter()
            .any(|s| s.name == "Runnable" && s.kind == lsp_types::SymbolKind::INTERFACE)
    );
    assert!(
        children
            .iter()
            .any(|s| s.name == "LogsTrait" && s.kind == lsp_types::SymbolKind::OBJECT)
    );
    assert!(
        children
            .iter()
            .any(|s| s.name == "Suit" && s.kind == lsp_types::SymbolKind::ENUM)
    );
    assert!(
        children
            .iter()
            .any(|s| s.name == "helper" && s.kind == lsp_types::SymbolKind::FUNCTION)
    );
    assert!(
        children
            .iter()
            .any(|s| s.name == "TOP_LEVEL" && s.kind == lsp_types::SymbolKind::CONSTANT)
    );

    // Workspace symbols are fuzzy.
    let found = engine.workspace_symbols("ctrl");
    assert!(found.iter().any(|s| s.name == "Controller"));
    let found = engine.workspace_symbols("run");
    assert!(found.iter().any(|s| s.name == "run"));
    let found = engine.workspace_symbols("su");
    assert!(found.iter().any(|s| s.name == "Suit"));
}

const USER_PHP: &str = r#"<?php
namespace App\Models;

/**
 * User model.
 * @property string $nickname Nick name
 */
class User extends BaseModel implements \JsonSerializable {
    use HasTimestamps;

    /** Default status */
    public const STATUS_ACTIVE = 1;

    /** Full name */
    public string $name = 'anon';

    /** @var int Age in years */
    private int $age = 0;

    public function __construct(string $name = '') {
        $this->name = $name;
    }

    /**
     * Greets a user.
     * @param string $prefix Greeting prefix
     * @return string
     */
    public function greet(string $prefix = 'Hello'): string {
        return $prefix . $this->name;
    }

    /** @return self */
    public static function create(string $name): self {
        $u = new self();
        $u->name = $name;
        return $u;
    }

    /** Persists the user */
    public function save(): bool {
        return true;
    }

    public function jsonSerialize(): mixed {
        return [];
    }
}
"#;

const BASEMODEL_PHP: &str = r#"<?php
namespace App\Models;

class BaseModel {
    public const BASE_CONST = 'base';

    public function touch(): void {}
    public function baseMethod(): void {}
}
"#;

const TRAIT_PHP: &str = r#"<?php
namespace App\Models;

trait HasTimestamps {
    public function updatedAt(): int { return 0; }
}
"#;

const HELPERS_PHP: &str = r#"<?php
namespace App\Helpers;

/**
 * Format a value.
 * @param string $value Text to format
 * @param int $times Repeat count
 * @return string
 */
function format(string $value, int $times = 1): string {
    return $value;
}

const VERSION = '1.0';
"#;

const SERVICE_PHP: &str = r#"<?php
namespace App;

use App\Models\User;
use function App\Helpers\format;
use const App\Helpers\VERSION;

/**
 * Service class.
 */
class Service {
    /** @var User */
    private User $user;

    /**
     * Runs service.
     * @param User $u User argument
     * @return list<User>
     */
    public function run(User $u): array {
        $local = new User();
        /** @var User $documented */
        $documented = make_user();
        $local->save();
        $u->greet('Hi');
        User::create('bob');
        User::STATUS_ACTIVE;
        $x = \App\Models\User::BASE_CONST;
        $this->user->touch();
        $local->name = 'new';
        format('x');
        $v = VERSION;
        // User save User
        $s = "User save";
        return [$local];
    }

    public function other(): void {
        $local = 42;
        echo $local;
    }
}
"#;

fn service_engine() -> PhpEngine {
    let engine = engine_with(&[
        ("App/Models/User.php", USER_PHP),
        ("App/Models/BaseModel.php", BASEMODEL_PHP),
        ("App/Models/HasTimestamps.php", TRAIT_PHP),
        ("App/Helpers/functions.php", HELPERS_PHP),
        ("App/Service.php", SERVICE_PHP),
    ]);
    engine.index();
    engine
}

#[test]
fn completion_in_all_contexts() {
    let engine = service_engine();
    let scratch = r#"<?php
namespace App;

use App\Models\User;

function helper(): void {}

function demo(User $arg): void {
    $local = new User();
    $local->greet();
    $arg->greet('x');
    User::create('bob');
    $local;
    helper();
    echo "x";
}
"#;
    engine.did_open(Path::new("src/scratch.php"), scratch);
    let path = Path::new("src/scratch.php");

    // Member completion after `->` on a local variable inferred from `= new User()`.
    let pos = pos_after(scratch, "$local->gr", 0);
    let items = engine.completion(path, pos, None);
    let greet = items
        .iter()
        .find(|item| item.label == "greet")
        .expect("greet completion");
    assert_eq!(greet.kind, Some(CompletionItemKind::METHOD));
    let detail = greet.detail.clone().unwrap_or_default();
    assert!(detail.contains("function greet"), "{detail}");
    assert!(detail.contains("string $prefix"), "{detail}");
    assert!(detail.contains("string"), "return type in {detail}");
    assert!(
        greet
            .documentation
            .as_ref()
            .map(|d| format!("{d:?}").contains("Greets a user."))
            .unwrap_or(false)
    );

    // Prefix filters members.
    let items = engine.completion(path, pos_after(scratch, "$local->gr", 0), None);
    assert!(items.iter().any(|i| i.label == "greet"));
    assert!(!items.iter().any(|i| i.label == "touch"));
    // Inherited parent/trait members and virtual @property members.
    let pos_all = pos_after(scratch, "$arg->", 0);
    let items = engine.completion(path, pos_all, None);
    assert!(items.iter().any(|i| i.label == "save"));
    assert!(items.iter().any(|i| i.label == "baseMethod"));
    assert!(items.iter().any(|i| i.label == "updatedAt"));
    assert!(items.iter().any(|i| i.label == "nickname")); // @property virtual member
    assert!(items.iter().any(|i| i.label == "name"));

    // Static members.
    let pos = pos_after(scratch, "User::cr", 0);
    let items = engine.completion(path, pos, None);
    assert!(
        items
            .iter()
            .any(|i| i.label == "create" && i.kind == Some(CompletionItemKind::METHOD))
    );
    let pos = pos_after(scratch, "User::", 0);
    let items = engine.completion(path, pos, None);
    assert!(items.iter().any(|i| i.label == "STATUS_ACTIVE"));
    assert!(items.iter().any(|i| i.label == "create"));
    assert!(
        !items.iter().any(|i| i.label == "greet"),
        "non-static method excluded on ::"
    );

    // Local variable completion after `$`.
    let pos = pos_after(scratch, "    $", 0);
    let items = engine.completion(path, pos, None);
    assert!(items.iter().any(|i| i.label == "$local"));
    assert!(items.iter().any(|i| i.label == "$arg"));
    let local = items.iter().find(|i| i.label == "$local").unwrap();
    assert_eq!(local.kind, Some(CompletionItemKind::VARIABLE));
    assert!(
        local
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("App\\Models\\User")
    );

    // General project/imported symbols.
    // `helper()` is in the same namespace.
    let pos = pos_after(scratch, "hel", 0);
    let items = engine.completion(path, pos, None);
    assert!(
        items
            .iter()
            .any(|i| i.label == "helper" && i.kind == Some(CompletionItemKind::FUNCTION))
    );
    let pos = pos_of(scratch, "User $arg", 0);
    let items = engine.completion(path, pos, None);
    assert!(
        items
            .iter()
            .any(|i| i.label == "User" && i.kind == Some(CompletionItemKind::CLASS))
    );

    // Builtins and keywords.
    let builtin_src = "<?php\nstrl;\nfo;\n";
    engine.did_change(Path::new("src/builtin.php"), builtin_src);
    let pos = pos_of(builtin_src, "strl", 0);
    let items = engine.completion(Path::new("src/builtin.php"), pos, None);
    assert!(
        items
            .iter()
            .any(|i| i.label == "strlen" && i.kind == Some(CompletionItemKind::FUNCTION))
    );
    let pos = pos_of(builtin_src, "fo", 0);
    let items = engine.completion(Path::new("src/builtin.php"), pos, None);
    assert!(
        items
            .iter()
            .any(|i| i.label == "foreach" && i.kind == Some(CompletionItemKind::KEYWORD))
    );

    // `$this->` members of the current class.
    let pos = pos_after(SERVICE_PHP, "$this->", 0);
    let items = engine.completion(Path::new("App/Service.php"), pos, None);
    assert!(
        items
            .iter()
            .any(|i| i.label == "user" && i.kind == Some(CompletionItemKind::PROPERTY))
    );
    assert!(items.iter().any(|i| i.label == "run"));
    assert!(items.iter().any(|i| i.label == "other"));
}

#[test]
fn hover_shows_signature_types_docs_and_source() {
    let engine = service_engine();
    let path = Path::new("App/Service.php");

    // Class reference.
    let h = engine
        .hover(path, adv(SERVICE_PHP, "new User", 0, 4))
        .expect("hover class");
    let value = hover_text(&h);
    assert!(value.contains("class User"), "{value}");
    assert!(value.contains("User model."), "{value}");
    assert!(value.contains("User.php"), "{value}");

    // Variable inferred from assignment.
    let h = engine
        .hover(path, pos_of(SERVICE_PHP, "$local = new", 0))
        .expect("hover variable");
    let value = hover_text(&h);
    assert!(value.contains("$local: App\\Models\\User"), "{value}");

    // Inline @var overrides the assignment.
    let h = engine
        .hover(path, pos_of(SERVICE_PHP, "$documented =", 0))
        .expect("hover @var variable");
    let value = hover_text(&h);
    assert!(value.contains("$documented: App\\Models\\User"), "{value}");

    // Method call.
    let h = engine
        .hover(path, pos_of(SERVICE_PHP, "greet", 0))
        .expect("hover method");
    let value = hover_text(&h);
    assert!(value.contains("function greet"), "{value}");
    assert!(value.contains("string $prefix"), "{value}");
    assert!(value.contains("Greets a user."), "{value}");
    assert!(value.contains("User.php"), "{value}");

    // Static method.
    let h = engine
        .hover(path, pos_of(SERVICE_PHP, "create", 0))
        .expect("hover static method");
    let value = hover_text(&h);
    assert!(value.contains("function create"), "{value}");
    assert!(value.contains("App\\Models\\User"), "{value}");

    // Property access through $this.
    let h = engine
        .hover(path, pos_of(SERVICE_PHP, "user->touch", 0))
        .expect("hover property");
    let value = hover_text(&h);
    assert!(value.contains("private"), "{value}");
    assert!(value.contains("$user"), "{value}");
    assert!(value.contains("App\\Models\\User"), "{value}");

    // Inherited method from parent.
    let h = engine
        .hover(path, pos_of(SERVICE_PHP, "touch", 0))
        .expect("hover inherited");
    let value = hover_text(&h);
    assert!(value.contains("function touch"), "{value}");
    assert!(value.contains("BaseModel.php"), "{value}");

    // Project function with PHPDoc.
    let h = engine
        .hover(path, pos_of(SERVICE_PHP, "format", 1))
        .expect("hover function");
    let value = hover_text(&h);
    assert!(value.contains("function format"), "{value}");
    assert!(value.contains("int $times"), "{value}");
    assert!(value.contains("Format a value."), "{value}");

    // Builtin function.
    let builtin_src = "<?php\nstrlen('abc');\n";
    engine.did_change(Path::new("src/builtin.php"), builtin_src);
    let h = engine
        .hover(
            Path::new("src/builtin.php"),
            pos_of(builtin_src, "strlen", 0),
        )
        .expect("hover builtin");
    let value = hover_text(&h);
    assert!(value.contains("strlen"), "{value}");
    assert!(value.contains("string $string"), "{value}");
    assert!(value.contains("Built-in PHP"), "{value}");

    // Virtual @property member from class PHPDoc.
    let h = engine
        .hover(path, pos_of(SERVICE_PHP, "name = 'new'", 0))
        .expect("hover property");
    let value = hover_text(&h);
    assert!(value.contains("$name"), "{value}");
}

#[test]
fn definition_cross_file_aliases_inheritance_and_variables() {
    let engine = service_engine();
    let service = Path::new("App/Service.php");
    let user_path = Path::new("App/Models/User.php");
    let base_path = Path::new("App/Models/BaseModel.php");
    let helpers = Path::new("App/Helpers/functions.php");

    // Class usage -> declaration.
    let loc = engine
        .definition(service, adv(SERVICE_PHP, "new User", 0, 4))
        .expect("definition class usage");
    assert!(
        loc.uri.as_str().ends_with("/App/Models/User.php"),
        "{}",
        loc.uri.as_str()
    );
    assert_eq!(loc.range.start.line, pos_of(USER_PHP, "class User", 0).line);
    // Imported name in `use` -> declaration.
    let loc = engine
        .definition(service, pos_of(SERVICE_PHP, "User;", 0))
        .expect("definition import");
    assert!(loc.uri.as_str().ends_with("/App/Models/User.php"));

    // Method call -> declaration.
    let loc = engine
        .definition(service, pos_of(SERVICE_PHP, "save", 0))
        .expect("definition method");
    assert!(loc.uri.as_str().ends_with("/App/Models/User.php"));
    assert_eq!(
        loc.range.start.line,
        pos_of(USER_PHP, "function save", 0).line
    );
    assert_eq!(
        loc.range.start.character,
        pos_of(USER_PHP, "function save", 0).character + 9
    );

    // Inherited method through property chain.
    let loc = engine
        .definition(service, pos_of(SERVICE_PHP, "touch", 0))
        .expect("definition inherited method");
    assert!(loc.uri.as_str().ends_with("/App/Models/BaseModel.php"));
    assert_eq!(
        loc.range.start.line,
        pos_of(BASEMODEL_PHP, "function touch", 0).line
    );

    // Static method and class constant.
    let loc = engine
        .definition(service, pos_of(SERVICE_PHP, "create", 0))
        .expect("definition static method");
    assert!(loc.uri.as_str().ends_with("/App/Models/User.php"));
    let loc = engine
        .definition(service, pos_of(SERVICE_PHP, "BASE_CONST", 0))
        .expect("definition parent class const");
    assert!(loc.uri.as_str().ends_with("/App/Models/BaseModel.php"));

    // Function with `use function` alias and const with `use const`.
    let loc = engine
        .definition(service, pos_of(SERVICE_PHP, "format('x')", 0))
        .expect("definition function");
    assert!(loc.uri.as_str().ends_with("/App/Helpers/functions.php"));
    let loc = engine
        .definition(service, adv(SERVICE_PHP, "$v = VERSION", 0, 5))
        .expect("definition const");
    assert!(loc.uri.as_str().ends_with("/App/Helpers/functions.php"));

    // Local variable usage -> parameter declaration.
    let loc = engine
        .definition(service, pos_of(SERVICE_PHP, "$u->greet", 0))
        .expect("definition variable");
    assert_eq!(
        loc.range.start.line,
        pos_of(SERVICE_PHP, "public function run(User $u)", 0).line
    );

    // Property declaration via `$this->user`.
    let loc = engine
        .definition(service, pos_of(SERVICE_PHP, "user->touch", 0))
        .expect("definition property");
    assert_eq!(
        loc.range.start.line,
        pos_of(SERVICE_PHP, "private User $user", 0).line
    );

    let _ = (user_path, base_path, helpers);
}

#[test]
fn references_and_rename_class_method_property_variable() {
    let engine = service_engine();
    let service = Path::new("App/Service.php");
    let user_path = Path::new("App/Models/User.php");

    // References to class include declaration and cross-file usages, never strings/comments.
    let refs = engine.references(service, adv(SERVICE_PHP, "new User", 0, 4), true);
    assert!(
        refs.iter()
            .any(|l| l.uri.as_str().ends_with("/App/Models/User.php"))
    );
    assert!(
        refs.iter()
            .any(|l| l.uri.as_str().ends_with("/App/Service.php"))
    );
    let comment_line = pos_of(SERVICE_PHP, "// User", 0).line;
    let string_line = pos_of(SERVICE_PHP, "\"User save\"", 0).line;
    for loc in &refs {
        if loc.uri.as_str().ends_with("/App/Service.php") {
            assert_ne!(loc.range.start.line, comment_line);
            assert_ne!(loc.range.start.line, string_line);
        }
    }
    let refs_without_decl = engine.references(service, adv(SERVICE_PHP, "new User", 0, 4), false);
    assert!(
        !refs_without_decl
            .iter()
            .any(|l| l.uri.as_str().ends_with("/App/Models/User.php"))
    );
    assert!(refs_without_decl.len() + 1 <= refs.len());

    // Method references.
    let method_refs = engine.references(user_path, adv(USER_PHP, "function save", 0, 9), true);
    assert!(
        method_refs
            .iter()
            .any(|l| l.uri.as_str().ends_with("/App/Service.php"))
    );
    let method_refs_no_decl =
        engine.references(user_path, adv(USER_PHP, "function save", 0, 9), false);
    assert_eq!(method_refs_no_decl.len() + 1, method_refs.len());

    // Rename class across files, keeping strings/comments intact.
    let edit = engine
        .rename(user_path, adv(USER_PHP, "class User", 0, 6), "Account")
        .expect("rename class");
    let new_user =
        apply_workspace_edit(USER_PHP, &Path::new("/project/App/Models/User.php"), &edit);
    assert!(new_user.contains("class Account extends BaseModel"));
    assert!(new_user.contains("new self()"));
    let new_service =
        apply_workspace_edit(SERVICE_PHP, &Path::new("/project/App/Service.php"), &edit);
    assert!(new_service.contains("use App\\Models\\Account;"));
    assert!(new_service.contains("new Account()"));
    assert!(new_service.contains("\\App\\Models\\Account::BASE_CONST"));
    assert!(new_service.contains("// User save User"));
    assert!(new_service.contains("\"User save\""));
    assert!(new_service.contains("public function run(Account $u)"));
    // Every previous User token reference changed (comments/docs keep the old name).
    assert!(!new_service.contains("new User"));
    assert!(!new_service.contains("User::create"));
    assert!(!new_service.contains("run(User $u)"));

    // Rename method.
    let edit = engine
        .rename(user_path, adv(USER_PHP, "function save", 0, 9), "persist")
        .expect("rename method");
    let new_user =
        apply_workspace_edit(USER_PHP, &Path::new("/project/App/Models/User.php"), &edit);
    assert!(new_user.contains("function persist"));
    let new_service =
        apply_workspace_edit(SERVICE_PHP, &Path::new("/project/App/Service.php"), &edit);
    assert!(new_service.contains("$local->persist()"));
    assert!(new_service.contains("// User save User"));

    // Rename property.
    let edit = engine
        .rename(user_path, adv(USER_PHP, "$name = 'anon'", 0, 1), "$title")
        .expect("rename property");
    let new_user =
        apply_workspace_edit(USER_PHP, &Path::new("/project/App/Models/User.php"), &edit);
    assert!(new_user.contains("public string $title = 'anon'"));
    assert!(new_user.contains("$this->title = $name;"));
    let new_service =
        apply_workspace_edit(SERVICE_PHP, &Path::new("/project/App/Service.php"), &edit);
    assert!(new_service.contains("$local->title = 'new'"));

    // Rename local variable only inside its function scope.
    let edit = engine
        .rename(service, pos_of(SERVICE_PHP, "$local = new", 0), "$item")
        .expect("rename variable");
    let new_service =
        apply_workspace_edit(SERVICE_PHP, &Path::new("/project/App/Service.php"), &edit);
    assert!(new_service.contains("$item = new User()"));
    assert!(new_service.contains("$item->save()"));
    assert!(new_service.contains("return [$item]"));
    // `other()` has its own $local and must stay untouched.
    assert!(new_service.contains("public function other(): void {\n        $local = 42;"));
    assert!(new_service.contains("echo $local;"));
}

#[test]
fn rename_rejects_invalid_names_strings_comments_and_ambiguity() {
    let engine = service_engine();
    let user_path = Path::new("App/Models/User.php");
    let service = Path::new("App/Service.php");

    // Position inside a string/comment is not a symbol.
    assert!(
        engine
            .rename(service, adv(SERVICE_PHP, "\"User save\"", 0, 2), "X")
            .is_err()
    );
    assert!(
        engine
            .rename(service, adv(SERVICE_PHP, "// User", 0, 4), "X")
            .is_err()
    );

    for bad in ["", "1Bad", "bad-name", "foo bar", "class", "$Wrong"] {
        assert!(
            engine
                .rename(user_path, adv(USER_PHP, "class User", 0, 6), bad)
                .is_err(),
            "should reject {bad:?}"
        );
    }
    // Builtin symbols are not renameable.
    let builtin_src = "<?php\nstrlen('abc');\n";
    engine.did_change(Path::new("src/builtin.php"), builtin_src);
    assert!(
        engine
            .rename(
                Path::new("src/builtin.php"),
                pos_of(builtin_src, "strlen", 0),
                "size"
            )
            .is_err()
    );

    // Ambiguous duplicate class declarations.
    engine.did_open(
        Path::new("src/Dup1.php"),
        "<?php namespace App; class Dup {}",
    );
    engine.did_open(
        Path::new("src/Dup2.php"),
        "<?php namespace App; class Dup {}",
    );
    assert!(
        engine
            .rename(Path::new("src/Dup1.php"), Position::new(0, 24), "Other")
            .is_err()
    );
}

#[test]
fn rename_handles_explicit_alias_and_utf16_ranges() {
    let alias_src = r#"<?php
namespace App;

use App\Models\User as U;

class UsesAlias {
    public function run(U $u): void {
        $u->save();
    }
}
"#;
    let engine = service_engine();
    engine.did_open(Path::new("App/UsesAlias.php"), alias_src);
    let edit = engine
        .rename(
            Path::new("App/Models/User.php"),
            adv(USER_PHP, "class User", 0, 6),
            "Account",
        )
        .expect("rename with alias");
    let updated = apply_workspace_edit(alias_src, &Path::new("/project/App/UsesAlias.php"), &edit);
    assert!(updated.contains("use App\\Models\\Account as U;"));
    assert!(updated.contains("public function run(U $u)"));
    assert!(updated.contains("$u->save()"));

    // Multi-byte text before the rename location: edit positions are UTF-16.
    let utf16_src = "<?php\n// привет 😀\nclass Widget {}\n$w = new Widget();\n";
    engine.did_open(Path::new("src/Utf16.php"), utf16_src);
    let edit = engine
        .rename(
            Path::new("src/Utf16.php"),
            adv(utf16_src, "class Widget", 0, 6),
            "Gadget",
        )
        .expect("rename utf16");
    let updated = apply_workspace_edit(utf16_src, &Path::new("/project/src/Utf16.php"), &edit);
    assert!(updated.contains("// привет 😀\nclass Gadget {}"));
    assert!(updated.contains("$w = new Gadget();"));
    let edits = edit.changes.as_ref().unwrap().values().next().unwrap();
    assert!(edits.iter().all(|e| e.range.start.line >= 2));
}

#[test]
fn signature_help_for_function_method_static_constructor_builtin_and_nesting() {
    let engine = service_engine();
    let src = r#"<?php
namespace App;

use App\Models\User;
use function App\Helpers\format;

function demo(User $u): void {
    format('a', );
    $u->greet();
    User::create('x');
    $u = new User();
    strlen('x');
    format(format('a', 'b'), );
}
"#;
    engine.did_open(Path::new("src/sig.php"), src);
    let path = Path::new("src/sig.php");

    let pos = pos_after(src, "format('a', ", 0);
    let help = engine
        .signature_help(path, pos)
        .expect("function signature help");
    assert_eq!(help.active_parameter, Some(1));
    let sig = &help.signatures[0];
    assert!(sig.label.contains("function format"), "{}", sig.label);
    assert!(sig.label.contains("string $value"), "{}", sig.label);
    assert!(sig.label.contains("int $times"), "{}", sig.label);
    assert!(sig.documentation.is_some());
    let params = sig.parameters.as_ref().unwrap();
    assert_eq!(params.len(), 2);
    assert!(format!("{:?}", params[1].documentation).contains("Repeat count"));

    let help = engine
        .signature_help(path, pos_after(src, "$u->greet(", 0))
        .expect("method signature help");
    assert_eq!(help.active_parameter, Some(0));
    assert!(help.signatures[0].label.contains("greet"));
    assert!(help.signatures[0].label.contains("string $prefix"));

    let help = engine
        .signature_help(path, pos_after(src, "User::create(", 0))
        .expect("static signature help");
    assert!(help.signatures[0].label.contains("create"));
    assert!(help.signatures[0].label.contains("string $name"));

    let help = engine
        .signature_help(path, pos_after(src, "new User(", 0))
        .expect("constructor signature help");
    assert!(help.signatures[0].label.contains("new User"));
    assert!(help.signatures[0].label.contains("string $name"));

    let help = engine
        .signature_help(path, pos_after(src, "strlen(", 0))
        .expect("builtin signature help");
    assert!(help.signatures[0].label.contains("strlen"));
    assert!(help.signatures[0].label.contains("string $string"));

    // Nested call: active parameter belongs to the outer call.
    let pos = pos_after(src, "format(format('a', 'b'), ", 0);
    let help = engine
        .signature_help(path, pos)
        .expect("nested signature help");
    assert_eq!(help.active_parameter, Some(1));
}

#[test]
fn code_actions_import_unresolved_remove_and_sort_imports() {
    let service_src = r#"<?php
namespace App;

use App\Zeta;
use App\Other\Unused;
use App\Alpha;

class Service {
    public function run(): void {
        $user = new User();
    }
}
"#;
    let engine = engine_with(&[
        (
            "App/Models/User.php",
            "<?php\nnamespace App\\Models;\nclass User {}\n",
        ),
        ("App/Alpha.php", "<?php\nnamespace App;\nclass Alpha {}\n"),
        ("App/Zeta.php", "<?php\nnamespace App;\nclass Zeta {}\n"),
        ("src/Service.php", service_src),
    ]);
    engine.index();
    let path = Path::new("src/Service.php");
    let range = Range::new(
        pos_of(service_src, "User()", 0),
        adv(service_src, "User()", 0, 4),
    );
    let actions = engine.code_actions(path, range, &[]);
    let titles: Vec<&str> = actions.iter().map(|a| a.title.as_str()).collect();
    assert!(
        titles.iter().any(|t| *t == "Import App\\Models\\User"),
        "{titles:?}"
    );
    assert!(
        titles
            .iter()
            .any(|t| t.contains("Use fully qualified name")),
        "{titles:?}"
    );
    assert!(
        titles.iter().any(|t| *t == "Remove unused imports"),
        "{titles:?}"
    );
    assert!(titles.iter().any(|t| *t == "Sort imports"), "{titles:?}");

    let import_action = actions
        .iter()
        .find(|a| a.title == "Import App\\Models\\User")
        .unwrap();
    let edited = apply_workspace_edit(
        service_src,
        &Path::new("/project/src/Service.php"),
        import_action.edit.as_ref().unwrap(),
    );
    assert!(edited.contains("use App\\Models\\User;"));
    assert!(edited.contains("new User()"));

    let fq_action = actions
        .iter()
        .find(|a| a.title == "Use fully qualified name \\App\\Models\\User")
        .unwrap();
    let edited = apply_workspace_edit(
        service_src,
        &Path::new("/project/src/Service.php"),
        fq_action.edit.as_ref().unwrap(),
    );
    assert!(edited.contains("new \\App\\Models\\User()"));

    let remove_action = actions
        .iter()
        .find(|a| a.title == "Remove unused imports")
        .unwrap();
    let edited = apply_workspace_edit(
        service_src,
        &Path::new("/project/src/Service.php"),
        remove_action.edit.as_ref().unwrap(),
    );
    assert!(!edited.contains("use App\\Zeta;"));
    assert!(!edited.contains("use App\\Other\\Unused;"));
    assert!(!edited.contains("use App\\Alpha;"));

    let sort_action = actions.iter().find(|a| a.title == "Sort imports").unwrap();
    let edited = apply_workspace_edit(
        service_src,
        &Path::new("/project/src/Service.php"),
        sort_action.edit.as_ref().unwrap(),
    );
    let alpha = edited.find("use App\\Alpha;").unwrap();
    let unused = edited.find("use App\\Other\\Unused;").unwrap();
    let zeta = edited.find("use App\\Zeta;").unwrap();
    assert!(alpha < unused && unused < zeta, "{edited}");

    // Diagnostic-range fallback finds the same unresolved class.
    let user_pos = pos_of(service_src, "User()", 0);
    let diagnostic = Diagnostic {
        range: Range::new(user_pos, adv(service_src, "User()", 0, 4)),
        severity: Some(lsp_types::DiagnosticSeverity::ERROR),
        source: Some("php".into()),
        message: "Undefined class User".into(),
        ..Default::default()
    };
    let actions = engine.code_actions(
        path,
        Range::new(Position::new(0, 0), Position::new(0, 0)),
        &[diagnostic],
    );
    assert!(
        actions
            .iter()
            .any(|a| a.title == "Import App\\Models\\User")
    );
}

#[test]
fn multiple_namespaces_phpdoc_generics_and_inline_var_completion() {
    let generic_files = [
        (
            "App/Collection.php",
            r#"<?php
namespace App;

/** @template T */
class Collection {
    /** @var array<int, T> */
    private array $items = [];
    /** @return T */
    public function first() {}
    /** @param T $item */
    public function add($item): void {}
}
"#,
        ),
        (
            "App/User.php",
            r#"<?php
namespace App;

class User {
    public function label(): string { return 'u'; }
}
"#,
        ),
        (
            "App/Repo.php",
            r#"<?php
namespace App;

class Repo {
    /** @return Collection<User> */
    public function users(): Collection {}
}

function demo(Repo $repo): void {
    $users = $repo->users();
    $users->first();
    /** @var User $extra */
    $extra = unknown();
    $extra->label();
}
"#,
        ),
    ];
    let engine = engine_with(&generic_files);
    engine.index();
    let repo_src = generic_files[2].1;
    let repo_path = Path::new("App/Repo.php");

    // Hover shows the substituted generic type for the variable.
    let h = engine
        .hover(repo_path, pos_of(repo_src, "$users =", 0))
        .expect("hover generic variable");
    let value = hover_text(&h);
    assert!(value.contains("Collection<App\\User>"), "{value}");

    // Completion on generic receiver substitutes @return T -> User.
    let pos = pos_after(repo_src, "$users->", 0);
    let items = engine.completion(repo_path, pos, None);
    let first = items
        .iter()
        .find(|i| i.label == "first")
        .expect("first member");
    let detail = first.detail.clone().unwrap_or_default();
    assert!(
        detail.contains("App\\User"),
        "generic return substitution in {detail}"
    );
    let add = items.iter().find(|i| i.label == "add").expect("add member");
    let add_detail = add.detail.clone().unwrap_or_default();
    assert!(
        add_detail.contains("App\\User $item"),
        "generic param substitution in {add_detail}"
    );

    // Inline @var completion.
    let pos = pos_after(repo_src, "$extra->", 0);
    let items = engine.completion(repo_path, pos, None);
    assert!(items.iter().any(|i| i.label == "label"));

    // Multiple namespaces in one file.
    let multi = r#"<?php
namespace A {
    use X\Y;
    /** Class A\C */
    class C extends Y {
        public function make(): Y { return new Y(); }
    }
}
namespace B {
    class D {}
}
"#;
    let engine = engine_with(&[
        ("lib/Y.php", "<?php\nnamespace X;\nclass Y {}\n"),
        ("src/Multi.php", multi),
    ]);
    engine.index();
    let symbols = engine.document_symbols(Path::new("src/Multi.php"));
    assert!(
        symbols
            .iter()
            .any(|s| s.name == "A" && s.kind == lsp_types::SymbolKind::NAMESPACE)
    );
    assert!(
        symbols
            .iter()
            .any(|s| s.name == "B" && s.kind == lsp_types::SymbolKind::NAMESPACE)
    );
    let loc = engine
        .definition(Path::new("src/Multi.php"), adv(multi, "new Y", 0, 4))
        .expect("definition across namespace");
    assert!(loc.uri.as_str().ends_with("/lib/Y.php"));
}

#[test]
fn rename_function_and_constant_with_imports() {
    let use_src = r#"<?php
namespace App;

use function App\Helpers\format as fmt;
use const App\Helpers\VERSION;

function caller(): void {
    fmt('x');
    echo VERSION;
}
"#;
    let engine = service_engine();
    engine.did_open(Path::new("App/UseFns.php"), use_src);
    let helpers = Path::new("App/Helpers/functions.php");

    let edit = engine
        .rename(helpers, adv(HELPERS_PHP, "function format", 0, 9), "render")
        .expect("rename function");
    let updated = apply_workspace_edit(use_src, &Path::new("/project/App/UseFns.php"), &edit);
    assert!(updated.contains("use function App\\Helpers\\render as fmt;"));
    assert!(updated.contains("fmt('x')"));
    let updated_helpers = apply_workspace_edit(
        HELPERS_PHP,
        &Path::new("/project/App/Helpers/functions.php"),
        &edit,
    );
    assert!(updated_helpers.contains("function render("));

    let const_pos = pos_of(HELPERS_PHP, "const VERSION", 0);
    let edit = engine
        .rename(
            helpers,
            Position::new(const_pos.line, const_pos.character + 6),
            "APP_VERSION",
        )
        .expect("rename constant");
    let updated = apply_workspace_edit(use_src, &Path::new("/project/App/UseFns.php"), &edit);
    assert!(updated.contains("use const App\\Helpers\\APP_VERSION;"));
    assert!(updated.contains("echo APP_VERSION;"));
}

#[test]
fn group_use_aliases_and_relative_names() {
    let engine = engine_with(&[
        ("lib/Alpha.php", "<?php\nnamespace Lib;\nclass Alpha {}\n"),
        ("lib/Beta.php", "<?php\nnamespace Lib;\nclass Beta {}\n"),
        (
            "src/Grouped.php",
            r#"<?php
namespace App;
use Lib\{Alpha, Beta as B};
class Grouped {
    public function f(Alpha $a, B $b): void {}
}
"#,
        ),
        (
            "src/Sub/Rel.php",
            r#"<?php
namespace App\Sub;
const MY_CONST = 1;
class LocalThing {}
function make(): namespace\LocalThing {
    echo namespace\MY_CONST;
    return new namespace\LocalThing();
}
"#,
        ),
    ]);
    engine.index();
    let grouped = "<?php\nnamespace App;\nuse Lib\\{Alpha, Beta as B};\nclass Grouped {\n    public function f(Alpha $a, B $b): void {}\n}\n";
    let grouped_path = Path::new("src/Grouped.php");
    let loc = engine
        .definition(grouped_path, pos_of(grouped, "Alpha $a", 0))
        .expect("group imported class Alpha");
    assert!(loc.uri.as_str().ends_with("/lib/Alpha.php"));
    let loc = engine
        .definition(grouped_path, pos_of(grouped, "B $b", 0))
        .expect("group alias class B");
    assert!(loc.uri.as_str().ends_with("/lib/Beta.php"));

    // Rename class Beta through group alias keeps the alias token.
    let beta_src = "<?php\nnamespace Lib;\nclass Beta {}\n";
    let edit = engine
        .rename(
            Path::new("lib/Beta.php"),
            adv(beta_src, "class Beta", 0, 6),
            "Gamma",
        )
        .expect("rename grouped alias class");
    let updated = apply_workspace_edit(grouped, &Path::new("/project/src/Grouped.php"), &edit);
    assert!(updated.contains("use Lib\\{Alpha, Gamma as B};"));
    assert!(updated.contains("B $b"));

    let rel_src = r#"<?php
namespace App\Sub;
const MY_CONST = 1;
class LocalThing {}
function make(): namespace\LocalThing {
    echo namespace\MY_CONST;
    return new namespace\LocalThing();
}
"#;
    let rel = Path::new("src/Sub/Rel.php");
    let loc = engine
        .definition(rel, adv(rel_src, "new namespace\\LocalThing", 0, 16))
        .expect("relative class definition");
    assert!(loc.uri.as_str().ends_with("/src/Sub/Rel.php"));
    assert_eq!(
        loc.range.start.line,
        pos_of(rel_src, "class LocalThing", 0).line
    );
    let loc = engine
        .definition(rel, adv(rel_src, "namespace\\MY_CONST", 0, 10))
        .expect("relative constant definition");
    assert_eq!(
        loc.range.start.line,
        pos_of(rel_src, "const MY_CONST", 0).line
    );

    // Trait use and parent class definitions.
    let engine = service_engine();
    let user = Path::new("App/Models/User.php");
    let loc = engine
        .definition(user, adv(USER_PHP, "extends BaseModel", 0, 8))
        .expect("extends definition");
    assert!(loc.uri.as_str().ends_with("/App/Models/BaseModel.php"));
    let loc = engine
        .definition(user, adv(USER_PHP, "use HasTimestamps", 0, 4))
        .expect("trait use definition");
    assert!(loc.uri.as_str().ends_with("/App/Models/HasTimestamps.php"));
}

#[test]
fn chained_and_property_chain_completion_and_virtual_property_hover() {
    let engine = service_engine();
    let src = r#"<?php
namespace App;
use App\Models\User;
function demo(): void {
    $u = new User();
    $u->nickname;
    $u->touch();
    (new User())->greet('x');
}
"#;
    engine.did_open(Path::new("src/chain.php"), src);
    let path = Path::new("src/chain.php");
    let h = engine
        .hover(path, pos_of(src, "nickname", 0))
        .expect("hover virtual @property");
    let value = hover_text(&h);
    assert!(value.contains("$nickname"), "{value}");
    assert!(value.contains("string"), "{value}");
    assert!(value.contains("Nick name"), "{value}");

    // Property chain completion: $u->todo? Use service $this->user->.
    let pos = pos_after(SERVICE_PHP, "$this->user->", 0);
    let items = engine.completion(Path::new("App/Service.php"), pos, None);
    assert!(items.iter().any(|i| i.label == "greet"));
    assert!(items.iter().any(|i| i.label == "baseMethod"));

    // Method call chain completion: $users->first()->.
    let repo_src = r#"<?php
namespace App;
class Repo {
    /** @return Collection<User> */
    public function users(): Collection {}
}
function demo(Repo $repo): void {
    $users = $repo->users();
    $users->first()->label();
}
"#;
    let engine2 = engine_with(&[
        (
            "App/Collection.php",
            "<?php\nnamespace App;\n/** @template T */\nclass Collection {\n    /** @return T */\n    public function first() {}\n}\n",
        ),
        (
            "App/User.php",
            "<?php\nnamespace App;\nclass User { public function label(): string {} }\n",
        ),
        ("App/Repo.php", repo_src),
    ]);
    engine2.index();
    let pos = pos_after(repo_src, "$users->first()->", 0);
    let items = engine2.completion(Path::new("App/Repo.php"), pos, None);
    assert!(items.iter().any(|i| i.label == "label"), "{items:?}");

    // Constructor chain completion.
    let pos = pos_after(src, "(new User())->", 0);
    let items = engine.completion(path, pos, None);
    assert!(items.iter().any(|i| i.label == "greet"));
}

#[test]
fn code_action_import_inserts_after_namespace_without_existing_uses() {
    let src = "<?php\nnamespace App;\n\nclass Service {\n    public function run(): void {\n        new User();\n    }\n}\n";
    let engine = engine_with(&[
        (
            "App/Models/User.php",
            "<?php\nnamespace App\\Models;\nclass User {}\n",
        ),
        ("src/Service.php", src),
    ]);
    engine.index();
    let range = Range::new(pos_of(src, "User()", 0), adv(src, "User()", 0, 4));
    let actions = engine.code_actions(Path::new("src/Service.php"), range, &[]);
    let action = actions
        .iter()
        .find(|a| a.title == "Import App\\Models\\User")
        .expect("import action");
    let edited = apply_workspace_edit(
        src,
        &Path::new("/project/src/Service.php"),
        action.edit.as_ref().unwrap(),
    );
    assert!(
        edited.contains("namespace App;\nuse App\\Models\\User;"),
        "{edited}"
    );
}

#[test]
fn engine_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PhpEngine>();
}

struct Gate {
    state: std::sync::Mutex<GateState>,
    cv: std::sync::Condvar,
}

struct GateState {
    entered: bool,
    released: bool,
}

impl Gate {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(GateState {
                entered: false,
                released: false,
            }),
            cv: std::sync::Condvar::new(),
        }
    }

    fn wait_release(&self) {
        let mut state = self.state.lock().unwrap();
        state.entered = true;
        self.cv.notify_all();
        while !state.released {
            state = self.cv.wait(state).unwrap();
        }
    }

    fn wait_entered(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        while !state.entered {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = self.cv.wait_timeout(state, deadline - now).unwrap();
            state = next;
        }
        true
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.released = true;
        self.cv.notify_all();
    }
}

struct GateSource {
    gate: Arc<Gate>,
    files: Vec<(PathBuf, String)>,
    blocked: PathBuf,
}

impl corvus_core::php::WorkspaceSource for GateSource {
    fn list_files(&self, _root: &Path) -> Vec<PathBuf> {
        self.files.iter().map(|(path, _)| path.clone()).collect()
    }

    fn read(&self, path: &Path) -> Option<String> {
        if path == self.blocked {
            self.gate.wait_release();
        }
        self.files
            .iter()
            .find(|(candidate, _)| candidate == path)
            .map(|(_, text)| text.clone())
    }
}

fn timed_operation<T: Send + 'static>(
    gate: &Arc<Gate>,
    operation: impl FnOnce() -> T + Send + 'static,
) -> (T, std::time::Duration) {
    let (tx, rx) = std::sync::mpsc::channel();
    let started = std::time::Instant::now();
    std::thread::spawn(move || {
        let _ = tx.send(operation());
    });
    match rx.recv_timeout(std::time::Duration::from_millis(800)) {
        Ok(value) => (value, started.elapsed()),
        Err(_) => {
            gate.release();
            panic!("engine operation blocked while index() was waiting in the source");
        }
    }
}

#[test]
fn index_does_not_block_document_requests() {
    let root = PathBuf::from("/project");
    let gate = Arc::new(Gate::new());
    let blocked = root.join("a_blocked.php");
    let indexed = root.join("indexed.php");
    let source = Arc::new(GateSource {
        gate: gate.clone(),
        blocked: blocked.clone(),
        files: vec![
            (blocked.clone(), "<?php class Blocked {}".to_string()),
            (indexed.clone(), "<?php class Indexed {}".to_string()),
        ],
    });
    let engine = Arc::new(PhpEngine::new(
        &root,
        source as Arc<dyn corvus_core::php::WorkspaceSource>,
    ));
    assert!(engine.index_file(&indexed));

    let index_engine = engine.clone();
    let index_thread = std::thread::spawn(move || index_engine.index());
    assert!(
        gate.wait_entered(std::time::Duration::from_secs(2)),
        "index() never reached the blocked read"
    );

    let open = root.join("open.php");
    let engine_open = engine.clone();
    let open_path = open.clone();
    let (_, elapsed) = timed_operation(&gate, move || {
        engine_open.did_open(&open_path, "<?php\nfunction broken( {\n")
    });
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "did_open waited for indexing: {elapsed:?}"
    );

    let engine_diag = engine.clone();
    let open_path = open.clone();
    let (diagnostics, elapsed) =
        timed_operation(&gate, move || engine_diag.diagnostics(&open_path));
    assert!(
        !diagnostics.is_empty(),
        "open document must keep its in-memory diagnostics"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "diagnostics(open) waited for indexing: {elapsed:?}"
    );

    let engine_indexed = engine.clone();
    let indexed_path = indexed.clone();
    let (_, elapsed) = timed_operation(&gate, move || engine_indexed.diagnostics(&indexed_path));
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "diagnostics(indexed) waited for indexing: {elapsed:?}"
    );

    let engine_missing = engine.clone();
    let missing = root.join("missing.php");
    let (missing_diagnostics, elapsed) =
        timed_operation(&gate, move || engine_missing.diagnostics(&missing));
    assert!(missing_diagnostics.is_empty());
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "diagnostics(missing) waited for indexing: {elapsed:?}"
    );

    let engine_change = engine.clone();
    let open_path = open.clone();
    let (_, elapsed) = timed_operation(&gate, move || {
        engine_change.did_change(&open_path, "<?php echo 1;")
    });
    assert!(
        elapsed < std::time::Duration::from_millis(200),
        "did_change waited for indexing: {elapsed:?}"
    );

    gate.release();
    let count = index_thread.join().expect("index thread panicked");
    assert_eq!(count, 3);
}

#[test]
fn mutations_during_index_are_preserved_after_swap() {
    let root = PathBuf::from("/project");
    let gate = Arc::new(Gate::new());
    let blocked = root.join("blocked.php");
    let removed = root.join("a_removed.php");
    let disk = root.join("disk.php");
    let source = Arc::new(GateSource {
        gate: gate.clone(),
        blocked: blocked.clone(),
        files: vec![
            (removed.clone(), "<?php class Removed {}".to_string()),
            (blocked.clone(), "<?php class Blocked {}".to_string()),
            (disk.clone(), "<?php class Disk {}".to_string()),
        ],
    });
    let engine = Arc::new(PhpEngine::new(
        &root,
        source as Arc<dyn corvus_core::php::WorkspaceSource>,
    ));
    let index_engine = engine.clone();
    let index_thread = std::thread::spawn(move || index_engine.index());
    assert!(
        gate.wait_entered(std::time::Duration::from_secs(2)),
        "index() never reached the blocked read"
    );

    let open = root.join("open.php");
    let upsert = root.join("upsert.php");
    engine.did_open(&open, "<?php class Opened {}");
    engine.did_change(&open, "<?php class RenamedOpened {}");
    engine.upsert_file(&upsert, "<?php class UpsertClass {}");
    engine.remove_file(&removed);

    gate.release();
    let _ = index_thread.join().expect("index thread panicked");

    let names: Vec<String> = engine
        .workspace_symbols("")
        .into_iter()
        .map(|symbol| symbol.name)
        .collect();
    assert!(
        names.iter().any(|name| name == "RenamedOpened"),
        "{names:?}"
    );
    assert!(!names.iter().any(|name| name == "Opened"), "{names:?}");
    assert!(names.iter().any(|name| name == "UpsertClass"), "{names:?}");
    assert!(names.iter().any(|name| name == "Disk"), "{names:?}");
    assert!(names.iter().any(|name| name == "Blocked"), "{names:?}");
    assert!(!names.iter().any(|name| name == "Removed"), "{names:?}");
}

struct CountingSource {
    inner: corvus_core::php::MemorySource,
    reads: std::sync::atomic::AtomicUsize,
    php_reads: std::sync::atomic::AtomicUsize,
    fingerprints: std::sync::Mutex<HashMap<PathBuf, FileFingerprint>>,
}

impl CountingSource {
    fn new() -> Self {
        Self {
            inner: corvus_core::php::MemorySource::new(),
            reads: std::sync::atomic::AtomicUsize::new(0),
            php_reads: std::sync::atomic::AtomicUsize::new(0),
            fingerprints: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn php_reads(&self) -> usize {
        self.php_reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn insert(&self, path: impl AsRef<Path>, text: impl Into<String>) {
        let path = path.as_ref().to_path_buf();
        let text = text.into();
        self.fingerprints
            .lock()
            .unwrap()
            .insert(path.clone(), content_fingerprint(&text));
        self.inner.insert(path, text);
    }

    fn remove(&self, path: impl AsRef<Path>) {
        let path = path.as_ref();
        self.fingerprints.lock().unwrap().remove(path);
        self.inner.remove(path);
    }
}

fn content_fingerprint(text: &str) -> FileFingerprint {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    FileFingerprint {
        len: text.len() as u64,
        mtime_ns: hash,
    }
}

impl WorkspaceSource for CountingSource {
    fn list_files(&self, root: &Path) -> Vec<PathBuf> {
        self.inner.list_files(root)
    }

    fn read(&self, path: &Path) -> Option<String> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("php"))
        {
            self.php_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.inner.read(path)
    }

    fn fingerprint(&self, path: &Path) -> Option<FileFingerprint> {
        self.fingerprints.lock().unwrap().get(path).copied()
    }

    fn vendor_composer_files(&self, root: &Path) -> Vec<PathBuf> {
        self.inner.vendor_composer_files(root)
    }
}

#[test]
fn open_document_diagnostics_and_features_do_not_read_source() {
    let root = PathBuf::from("/project");
    let source = Arc::new(CountingSource::new());
    source.inner.insert(
        root.join("same.php"),
        "<?php\nfunction ok(): int { return 1; }\n",
    );
    let engine = PhpEngine::new(
        &root,
        source.clone() as Arc<dyn corvus_core::php::WorkspaceSource>,
    );
    let path = root.join("same.php");
    let broken = "<?php\nfunction broken( {\n";

    let diagnostics = engine.did_open(&path, broken);
    assert!(!diagnostics.is_empty());
    assert_eq!(source.reads(), 0);

    let diagnostics = engine.diagnostics(&path);
    assert!(!diagnostics.is_empty());
    assert_eq!(source.reads(), 0);

    let diagnostics = engine.did_change(&path, "<?php\nfunction ok(): int { return 1; }\n");
    assert!(diagnostics.is_empty());
    assert!(engine.diagnostics(&path).is_empty());
    assert!(!engine.document_symbols(&path).is_empty());
    assert_eq!(source.reads(), 0);
}

fn unique_temp_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "corvus-php-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn symbol_names(engine: &PhpEngine, query: &str) -> Vec<String> {
    engine
        .workspace_symbols(query)
        .into_iter()
        .map(|symbol| symbol.name)
        .collect()
}

#[test]
fn persistent_cache_reuses_unchanged_and_reparses_changed_files() {
    let root = PathBuf::from("/project");
    let cache_dir = unique_temp_dir("cache");
    let source = Arc::new(CountingSource::new());
    source.insert(
        root.join("src/A.php"),
        "<?php\nnamespace App;\nclass Alpha {}\n",
    );
    source.insert(
        root.join("src/B.php"),
        "<?php\nnamespace App;\nclass Beta {}\n",
    );
    let engine = PhpEngine::with_cache_dir(
        &root,
        source.clone() as Arc<dyn WorkspaceSource>,
        &cache_dir,
    );
    assert_eq!(engine.index(), 2);
    assert_eq!(source.reads(), 2);
    assert_eq!(source.php_reads(), 2);
    let cache_path = engine.cache_path().expect("cache path");
    assert!(cache_path.exists());

    // Second engine on the same files reuses the cache without reading PHP files.
    let source2 = Arc::new(CountingSource::new());
    source2.insert(
        root.join("src/A.php"),
        "<?php\nnamespace App;\nclass Alpha {}\n",
    );
    source2.insert(
        root.join("src/B.php"),
        "<?php\nnamespace App;\nclass Beta {}\n",
    );
    let engine2 = PhpEngine::with_cache_dir(
        &root,
        source2.clone() as Arc<dyn WorkspaceSource>,
        &cache_dir,
    );
    assert_eq!(engine2.index(), 2);
    assert_eq!(source2.php_reads(), 0);
    assert!(
        symbol_names(&engine2, "")
            .iter()
            .any(|name| name == "Alpha")
    );

    // One changed file is read/parsed again, the unchanged one is cached.
    source2.insert(
        root.join("src/B.php"),
        "<?php\nnamespace App;\nclass BetaChanged { public function work(): void {} }\n",
    );
    assert_eq!(engine2.index(), 2);
    assert_eq!(source2.reads(), 1);
    assert_eq!(source2.php_reads(), 1);
    let names = symbol_names(&engine2, "");
    assert!(names.iter().any(|name| name == "BetaChanged"), "{names:?}");

    // Removed files disappear from the index and cache; new files are parsed.
    source2.remove(root.join("src/A.php"));
    source2.insert(
        root.join("src/C.php"),
        "<?php\nnamespace App;\nclass Gamma {}\n",
    );
    assert_eq!(engine2.index(), 2);
    assert_eq!(source2.reads(), 2);
    assert_eq!(source2.php_reads(), 2);
    let names = symbol_names(&engine2, "");
    assert!(!names.iter().any(|name| name == "Alpha"), "{names:?}");
    assert!(names.iter().any(|name| name == "Gamma"), "{names:?}");
    assert!(names.iter().any(|name| name == "BetaChanged"), "{names:?}");

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn persistent_cache_ignores_corrupt_or_wrong_version_files_and_separates_roots() {
    let root_a = PathBuf::from("/project-a");
    let root_b = PathBuf::from("/project-b");
    let cache_dir = unique_temp_dir("cache-invalid");
    let source_a = Arc::new(CountingSource::new());
    source_a.insert(
        root_a.join("src/A.php"),
        "<?php\nnamespace App;\nclass AlphaCache {}\n",
    );
    let engine_a = PhpEngine::with_cache_dir(
        &root_a,
        source_a.clone() as Arc<dyn WorkspaceSource>,
        &cache_dir,
    );
    assert_eq!(engine_a.index(), 1);
    let path_a = engine_a.cache_path().unwrap();

    // Different root gets a different cache file and does not see root_a data.
    let source_b = Arc::new(CountingSource::new());
    source_b.insert(
        root_b.join("src/B.php"),
        "<?php\nnamespace App;\nclass BetaCache {}\n",
    );
    let engine_b = PhpEngine::with_cache_dir(
        &root_b,
        source_b.clone() as Arc<dyn WorkspaceSource>,
        &cache_dir,
    );
    assert_eq!(engine_b.index(), 1);
    let path_b = engine_b.cache_path().unwrap();
    assert_ne!(path_a, path_b);
    let names_b = symbol_names(&engine_b, "");
    assert!(
        names_b.iter().any(|name| name == "BetaCache"),
        "{names_b:?}"
    );
    assert!(!names_b.iter().any(|name| name == "AlphaCache"));

    // Corrupt cache file is ignored and rebuilt.
    std::fs::write(&path_a, b"{not valid json").unwrap();
    let source_a2 = Arc::new(CountingSource::new());
    source_a2.insert(
        root_a.join("src/A.php"),
        "<?php\nnamespace App;\nclass AlphaCache {}\n",
    );
    let engine_a2 = PhpEngine::with_cache_dir(
        &root_a,
        source_a2.clone() as Arc<dyn WorkspaceSource>,
        &cache_dir,
    );
    assert_eq!(engine_a2.index(), 1);
    assert_eq!(source_a2.php_reads(), 1);
    assert!(
        symbol_names(&engine_a2, "")
            .iter()
            .any(|name| name == "AlphaCache")
    );

    // Unknown cache version is ignored as well.
    let mut value: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path_a).unwrap()).unwrap();
    value["version"] = serde_json::json!(999);
    std::fs::write(&path_a, serde_json::to_string(&value).unwrap()).unwrap();
    let source_a3 = Arc::new(CountingSource::new());
    source_a3.insert(
        root_a.join("src/A.php"),
        "<?php\nnamespace App;\nclass AlphaCache {}\n",
    );
    let engine_a3 = PhpEngine::with_cache_dir(
        &root_a,
        source_a3.clone() as Arc<dyn WorkspaceSource>,
        &cache_dir,
    );
    assert_eq!(engine_a3.index(), 1);
    assert_eq!(source_a3.php_reads(), 1);
    assert!(
        symbol_names(&engine_a3, "")
            .iter()
            .any(|name| name == "AlphaCache")
    );

    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn persistent_cache_with_local_source_reparses_changed_file_and_drops_deleted() {
    let root = unique_temp_dir("local-cache-root");
    let cache_dir = unique_temp_dir("local-cache-store");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let file = root.join("src/Entity.php");
    std::fs::write(&file, "<?php\nclass EntityOne {}\n").unwrap();

    let engine = PhpEngine::with_cache_dir(&root, Arc::new(LocalSource::new()), &cache_dir);
    assert_eq!(engine.index(), 1);
    assert!(
        symbol_names(&engine, "")
            .iter()
            .any(|name| name == "EntityOne")
    );

    std::fs::write(
        &file,
        "<?php\nclass EntityTwo { public function extra(): void {} }\n",
    )
    .unwrap();
    let engine2 = PhpEngine::with_cache_dir(&root, Arc::new(LocalSource::new()), &cache_dir);
    assert_eq!(engine2.index(), 1);
    let names = symbol_names(&engine2, "");
    assert!(names.iter().any(|name| name == "EntityTwo"), "{names:?}");
    assert!(!names.iter().any(|name| name == "EntityOne"));

    std::fs::remove_file(&file).unwrap();
    let engine3 = PhpEngine::with_cache_dir(&root, Arc::new(LocalSource::new()), &cache_dir);
    assert_eq!(engine3.index(), 0);
    assert!(symbol_names(&engine3, "").is_empty());

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&cache_dir);
}

#[test]
fn occurrences_stay_consistent_after_incremental_updates_and_reindex() {
    const A: &str = "<?php\nfunction helper(): void {}\n";
    const B: &str = "<?php\nhelper();\n";
    const B_CHANGED: &str = "<?php\necho 1;\n";
    const B_TWO: &str = "<?php\nhelper(); helper();\n";
    const C: &str = "<?php\nhelper();\n";

    let root = PathBuf::from("/project");
    let (engine, source) = PhpEngine::in_memory(&root);
    source.insert(root.join("src/A.php"), A);
    source.insert(root.join("src/B.php"), B);
    assert_eq!(engine.index(), 2);
    let a_path = Path::new("src/A.php");
    let b_path = Path::new("src/B.php");
    let decl = adv(A, "helper", 0, 2);
    let b_call = pos_of(B, "helper", 0);

    let refs = engine.references(b_path, b_call, true);
    assert!(
        refs.iter()
            .any(|loc| loc.uri.as_str().ends_with("/src/A.php"))
    );
    assert!(
        refs.iter()
            .any(|loc| loc.uri.as_str().ends_with("/src/B.php"))
    );

    // Upsert B without the call: stale occurrence must disappear.
    engine.upsert_file(b_path, B_CHANGED);
    let refs = engine.references(a_path, decl, true);
    assert!(
        refs.iter()
            .all(|loc| !loc.uri.as_str().ends_with("/src/B.php")),
        "{refs:?}"
    );
    assert_eq!(refs.len(), 1);
    let edit = engine.rename(a_path, decl, "assist").expect("rename");
    let changes = edit.changes.unwrap();
    assert!(changes.contains_key(&path_to_uri(&root.join("src/A.php"))));
    assert!(!changes.contains_key(&path_to_uri(&root.join("src/B.php"))));

    // Upsert B with two calls: occurrences are tracked again.
    engine.upsert_file(b_path, B_TWO);
    let refs = engine.references(a_path, decl, false);
    assert_eq!(
        refs.iter()
            .filter(|loc| loc.uri.as_str().ends_with("/src/B.php"))
            .count(),
        2
    );

    // Removed file leaves no stale occurrences; reindex picks up new files.
    engine.remove_file(b_path);
    source.remove(root.join("src/B.php"));
    let refs = engine.references(a_path, decl, true);
    assert_eq!(refs.len(), 1);
    assert!(
        refs.iter()
            .all(|loc| !loc.uri.as_str().ends_with("/src/B.php"))
    );
    source.insert(root.join("src/C.php"), C);
    assert_eq!(engine.index(), 2);
    let refs = engine.references(a_path, decl, false);
    assert_eq!(refs.len(), 1);
    assert!(refs[0].uri.as_str().ends_with("/src/C.php"));
    let edit = engine.rename(a_path, decl, "assist").expect("rename");
    let changes = edit.changes.unwrap();
    assert!(changes.contains_key(&path_to_uri(&root.join("src/C.php"))));
    assert!(!changes.contains_key(&path_to_uri(&root.join("src/B.php"))));
}

#[test]
fn callers_returns_cross_file_call_sites_and_excludes_declaration() {
    const LIB: &str = r#"<?php
namespace App;

function helper(int $x): int { return $x; }

class Service {
    public function run(): void {}
    public static function make(): self { return new self(); }
}
"#;
    const USE_A: &str = r#"<?php
namespace App;

function a(): void {
    helper(1);
    $s = new Service();
    $s->run();
    Service::make();
}
"#;
    const USE_B: &str = r#"<?php
namespace App;

function b(): void {
    echo helper(2);
}
"#;
    let engine = engine_with(&[
        ("src/Lib.php", LIB),
        ("src/UseA.php", USE_A),
        ("src/UseB.php", USE_B),
    ]);
    engine.index();
    let lib = Path::new("src/Lib.php");
    let use_a = Path::new("src/UseA.php");
    let use_b = Path::new("src/UseB.php");

    let helper_callers = engine.callers(lib, adv(LIB, "function helper", 0, 9));
    assert_eq!(helper_callers.len(), 2, "{helper_callers:?}");
    assert!(
        helper_callers
            .iter()
            .any(|loc| loc.uri.as_str().ends_with("/src/UseA.php"))
    );
    assert!(
        helper_callers
            .iter()
            .all(|loc| !loc.uri.as_str().ends_with("/src/Lib.php"))
    );
    assert!(helper_callers[0].uri.as_str() <= helper_callers[1].uri.as_str());

    let run_callers = engine.callers(lib, adv(LIB, "function run", 0, 9));
    assert_eq!(run_callers.len(), 1);
    assert!(run_callers[0].uri.as_str().ends_with("/src/UseA.php"));

    let make_callers = engine.callers(lib, adv(LIB, "function make", 0, 9));
    assert_eq!(make_callers.len(), 1);
    assert!(make_callers[0].uri.as_str().ends_with("/src/UseA.php"));

    // A call site is not a declaration, so callers returns no list for it.
    assert!(
        engine
            .callers(use_a, pos_of(USE_A, "helper(1)", 0))
            .is_empty()
    );
    assert!(
        engine
            .callers(use_b, pos_of(USE_B, "helper(2)", 0))
            .is_empty()
    );
}

#[test]
fn composer_psr4_root_and_autoload_dev_resolve_lazily() {
    const ROOT_COMPOSER: &str = r#"{
  "autoload": {
    "psr-4": {"App\\": "src/", "Bad\\": "../../outside/"},
    "psr-0": {"Legacy_": "legacy/"}
  },
  "autoload-dev": {
    "psr-4": {"Tests\\": ["tests/"]}
  }
}"#;
    const CONSUMER: &str = r#"<?php
namespace App;

use Tests\TestCase;

class Consumer {
    public function run(): void {
        new Foo();
        new TestCase();
        new \Legacy_Helper();
    }
}
"#;
    const FOO: &str = "<?php\nnamespace App;\nclass Foo {}\n";
    const TEST_CASE: &str = "<?php\nnamespace Tests;\nclass TestCase {}\n";
    const LEGACY: &str = "<?php\nclass Legacy_Helper { public function help(): void {} }\n";
    let root = PathBuf::from("/project");
    let (engine, source) = PhpEngine::in_memory(&root);
    source.insert(root.join("composer.json"), ROOT_COMPOSER);
    source.insert(root.join("app/Consumer.php"), CONSUMER);
    source.insert(root.join("src/Foo.php"), FOO);
    source.insert(root.join("tests/TestCase.php"), TEST_CASE);
    source.insert(root.join("legacy/Legacy/Helper.php"), LEGACY);

    // No index() call: root PSR-4 and autoload-dev resolve lazily from composer.
    let app = Path::new("app/Consumer.php");
    let loc = engine
        .definition(app, pos_of(CONSUMER, "Foo()", 0))
        .expect("root psr-4 class");
    assert!(
        loc.uri.as_str().ends_with("/src/Foo.php"),
        "{}",
        loc.uri.as_str()
    );
    let loc = engine
        .definition(app, pos_of(CONSUMER, "TestCase()", 0))
        .expect("autoload-dev class");
    assert!(
        loc.uri.as_str().ends_with("/tests/TestCase.php"),
        "{}",
        loc.uri.as_str()
    );
    let loc = engine
        .definition(app, adv(CONSUMER, "\\Legacy_Helper", 0, 1))
        .expect("psr-0 class");
    assert!(
        loc.uri.as_str().ends_with("/legacy/Legacy/Helper.php"),
        "{}",
        loc.uri.as_str()
    );
    assert!(symbol_names(&engine, "").iter().any(|name| name == "Foo"));
}

#[test]
fn vendor_classes_are_lazy_loaded_through_composer_and_not_scanned() {
    const ROOT_COMPOSER: &str = r#"{
  "autoload": {
    "psr-4": {"App\\": "src/"}
  }
}"#;
    const VENDOR_COMPOSER: &str = r#"{"autoload":{"psr-4":{"Vendor\\Lib\\":"src/"}}}"#;
    const VENDOR_THING: &str = r#"<?php
namespace Vendor\Lib;

class Thing {
    public function greet(): string { return 'hi'; }
}
"#;
    const CONSUMER: &str = r#"<?php
namespace App;

use Vendor\Lib\Thing;

class Consumer {
    public function run(Thing $thing): void {
        $thing->greet();
        new Foo();
    }
}
"#;
    let engine = engine_with(&[
        ("composer.json", ROOT_COMPOSER),
        ("vendor/acme/lib/composer.json", VENDOR_COMPOSER),
        ("vendor/broken/pkg/composer.json", "{not json"),
        ("vendor/acme/lib/src/Thing.php", VENDOR_THING),
        ("src/Foo.php", "<?php\nnamespace App;\nclass Foo {}\n"),
        ("app/Consumer.php", CONSUMER),
    ]);
    assert_eq!(engine.index(), 2);
    let names_before = symbol_names(&engine, "");
    assert!(
        !names_before.iter().any(|name| name == "Thing"),
        "{names_before:?}"
    );

    let app = Path::new("app/Consumer.php");
    let loc = engine
        .definition(app, pos_of(CONSUMER, "Thing $thing", 0))
        .expect("lazy vendor class definition");
    assert!(
        loc.uri.as_str().ends_with("/vendor/acme/lib/src/Thing.php"),
        "{}",
        loc.uri.as_str()
    );
    let hover = engine
        .hover(app, pos_of(CONSUMER, "Thing $thing", 0))
        .expect("lazy vendor class hover");
    let text = hover_text(&hover);
    assert!(text.contains("class Thing"), "{text}");

    let hover = engine
        .hover(app, pos_of(CONSUMER, "greet", 0))
        .expect("lazy vendor method hover");
    let text = hover_text(&hover);
    assert!(text.contains("greet"), "{text}");
    assert!(text.contains("string"), "{text}");

    // After lazy loading the class is present in the index.
    assert!(
        symbol_names(&engine, "Thing")
            .iter()
            .any(|name| name == "Thing")
    );
}

#[test]
fn invalid_composer_json_does_not_break_indexing() {
    let engine = engine_with(&[
        ("composer.json", "{ definitely not json"),
        ("src/Good.php", "<?php\nclass Good {}\n"),
        ("app.php", "<?php\nnew Good();\n"),
    ]);
    assert_eq!(engine.index(), 2);
    let loc = engine
        .definition(
            Path::new("app.php"),
            pos_of("<?php\nnew Good();\n", "Good", 0),
        )
        .expect("indexed class still resolves");
    assert!(loc.uri.as_str().ends_with("/src/Good.php"));
}

#[test]
fn builtin_stubs_cover_exception_pdo_and_new_functions() {
    let engine = engine_with(&[]);
    let path = Path::new("src/builtins.php");
    const SRC: &str = r#"<?php
function demo(PDO $pdo, RuntimeException $e): void {
    try {
        $pdo->prepare('SELECT 1');
        $stmt = new PDOStatement();
        $pdo->exec('x');
        $len = str_pad('x', 4);
        $all = preg_match_all('/x/', 'x');
        $e->getMessage();
        throw new \RuntimeException('boom');
    } catch (Exception $ex) {
        $ex->getCode();
    }
}
"#;
    engine.did_open(path, SRC);

    let hover = engine
        .hover(path, pos_of(SRC, "PDO $pdo", 0))
        .expect("PDO class hover");
    let text = hover_text(&hover);
    assert!(text.contains("class PDO"), "{text}");
    assert!(text.contains("PHP Data Objects"), "{text}");
    assert!(text.contains("Built-in PHP"), "{text}");

    let hover = engine
        .hover(path, pos_of(SRC, "prepare", 0))
        .expect("PDO method hover");
    let text = hover_text(&hover);
    assert!(text.contains("PDO::prepare"), "{text}");
    assert!(text.contains("string $query"), "{text}");
    assert!(text.contains("PDOStatement|false"), "{text}");

    let hover = engine
        .hover(path, pos_of(SRC, "getMessage", 0))
        .expect("inherited exception method hover");
    let text = hover_text(&hover);
    assert!(text.contains("RuntimeException::getMessage"), "{text}");
    assert!(text.contains("Gets the Exception message"), "{text}");

    let hover = engine
        .hover(path, pos_of(SRC, "Exception $ex", 0))
        .expect("Exception class hover");
    let text = hover_text(&hover);
    assert!(text.contains("class Exception"), "{text}");
    assert!(text.contains("Base class for all exceptions"), "{text}");

    let hover = engine
        .hover(path, pos_of(SRC, "str_pad", 0))
        .expect("new builtin function hover");
    let text = hover_text(&hover);
    assert!(text.contains("str_pad"), "{text}");
    assert!(text.contains("int $length"), "{text}");
    assert!(text.contains("Pad a string"), "{text}");

    let hover = engine
        .hover(path, pos_of(SRC, "preg_match_all", 0))
        .expect("preg_match_all hover");
    assert!(hover_text(&hover).contains("Perform a global regular expression match"));

    // Signature help for the new function, a PDO method and Exception constructor.
    let sig_src = "<?php\nstr_pad('x', );\n";
    engine.did_change(path, sig_src);
    let help = engine
        .signature_help(path, pos_after(sig_src, "str_pad('x', ", 0))
        .expect("str_pad signature");
    assert!(help.signatures[0].label.contains("str_pad"));
    assert!(help.signatures[0].label.contains("int $length"));
    assert_eq!(help.active_parameter, Some(1));

    let pdo_src = "<?php\nfunction f(PDO $pdo): void {\n    $pdo->prepare();\n}\n";
    engine.did_change(path, pdo_src);
    let help = engine
        .signature_help(path, pos_after(pdo_src, "$pdo->prepare(", 0))
        .expect("PDO prepare signature");
    assert!(help.signatures[0].label.contains("prepare"));
    assert!(help.signatures[0].label.contains("string $query"));

    let exception_src = "<?php\nnew Exception('boom');\n";
    engine.did_change(path, exception_src);
    let help = engine
        .signature_help(path, pos_after(exception_src, "new Exception(", 0))
        .expect("Exception constructor signature");
    assert!(help.signatures[0].label.contains("new Exception"));
    assert!(help.signatures[0].label.contains("string $message"));
}
