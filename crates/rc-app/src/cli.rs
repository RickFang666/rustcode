//! 命令行解析与分发。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rc_core::TextBuffer;
use rc_search::{search, SearchOptions};
use rc_syntax::{engine_for, language_for_path, PlainEngine, SyntaxEngine};
use rc_ui::EditorView;
use rc_workspace::toolchain::{
    RustAnalyzerSource, RustAnalyzerStatus, ToolStatus, ToolchainReport,
};
use rc_workspace::{Keymap, Settings};

const USAGE: &str = "\
RustCode ? a native, Rust-built code editor with a VS Code-style workflow

USAGE:
    rustcode <COMMAND> [OPTIONS]

COMMANDS:
    cat <file>              Render syntax-highlighted source with line numbers
    check <file>            Parse a source file and print statistics
    search <pattern> [path] Search a directory while honoring .gitignore
    bench [--json]          Run built-in edit, file, syntax, search and terminal benchmarks
    info                    Show settings, keybindings and extension directories
    doctor [--json]         Check the Rust toolchain and rust-analyzer status
    setup rust-analyzer     Install rust-analyzer via rustup (explicit, never automatic)
    demo                    Demonstrate core editing, undo, comment and search operations
    import-vscode [source]  Import a VS Code User profile into RustCode
    gui [path]              Open a file or folder in the GUI (default for GUI builds)
    help                    Show this help
    version                 Show the version

OPTIONS:
    --no-color              Disable ANSI colors
    --ignore-case, -i       Search without case sensitivity
    --word, -w              Match whole words only
    --max <n>               Limit the number of search results
    --from <dir>            VS Code User directory, or its parent containing User/
    --force                 Back up and replace existing imported files
    --dry-run               Show the import plan without writing files
    --no-snippets           Skip the VS Code snippets directory
";

/// 解析并执行命令，返回进程退出码。
pub fn run<I: Iterator<Item = String>>(args: I) -> i32 {
    let args: Vec<String> = args.collect();
    let mut opts = Options::default();

    let mut positional: Vec<String> = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--no-color" => opts.color = false,
            "--json" => opts.json = true,
            "-i" | "--ignore-case" => opts.ignore_case = true,
            "-w" | "--word" => opts.whole_word = true,
            "--max" => {
                if let Some(v) = iter.next() {
                    opts.max_results = v.parse().ok();
                }
            }
            "--from" => match iter.next() {
                Some(value) => opts.from = Some(PathBuf::from(value)),
                None => {
                    eprintln!("error: `--from` requires a directory");
                    return 2;
                }
            },
            "--force" => opts.force = true,
            "--dry-run" => opts.dry_run = true,
            "--no-snippets" => opts.no_snippets = true,
            "-h" | "--help" | "help" => {
                print!("{USAGE}");
                return 0;
            }
            "-V" | "--version" | "version" => {
                println!("rustcode {}", env!("CARGO_PKG_VERSION"));
                return 0;
            }
            _ => positional.push(arg),
        }
    }

    if std::env::var_os("NO_COLOR").is_some() {
        opts.color = false;
    }

    let Some(command) = positional.first().cloned() else {
        #[cfg(feature = "gui")]
        {
            return cmd_gui(Some(Path::new(".")));
        }
        #[cfg(not(feature = "gui"))]
        {
            print!("{USAGE}");
            return 2;
        }
    };

    match command.as_str() {
        "cat" => match positional.get(1) {
            Some(file) => cmd_cat(Path::new(file), &opts),
            None => {
                eprintln!("error: `cat` requires a file path");
                2
            }
        },
        "check" => match positional.get(1) {
            Some(file) => cmd_check(Path::new(file), &opts),
            None => {
                eprintln!("error: `check` requires a file path");
                2
            }
        },
        "search" => match positional.get(1) {
            Some(pattern) => {
                let path = positional.get(2).cloned().unwrap_or_else(|| ".".into());
                cmd_search(pattern, Path::new(&path), &opts)
            }
            None => {
                eprintln!("error: `search` requires a pattern");
                2
            }
        },
        "bench" => cmd_bench(opts.json),
        "info" => cmd_info(),
        "doctor" => cmd_doctor(opts.json),
        "setup" => cmd_setup(positional.get(1).map(String::as_str)),
        "demo" => cmd_demo(),
        "import-vscode" => cmd_import_vscode(positional.get(1).map(Path::new), &opts),
        #[cfg(feature = "gui")]
        "extension-host" => cmd_extension_host(),
        "gui" => cmd_gui(positional.get(1).map(Path::new)),
        other => {
            eprintln!("error: unknown command `{other}`\n\n{USAGE}");
            2
        }
    }
}

#[derive(Debug, Clone)]
struct Options {
    color: bool,
    ignore_case: bool,
    whole_word: bool,
    max_results: Option<usize>,
    json: bool,
    from: Option<PathBuf>,
    force: bool,
    dry_run: bool,
    no_snippets: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            color: true,
            ignore_case: false,
            whole_word: false,
            max_results: None,
            json: false,
            from: None,
            force: false,
            dry_run: false,
            no_snippets: false,
        }
    }
}

fn cmd_cat(path: &Path, opts: &Options) -> i32 {
    let buffer = match TextBuffer::load(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", path.display());
            return 1;
        }
    };

    let started = Instant::now();
    let text = buffer.to_string();
    let language = language_for_path(path).unwrap_or("plain");
    let mut engine: Box<dyn SyntaxEngine> =
        engine_for(language).unwrap_or_else(|| Box::new(PlainEngine::new(language, &[])));
    let parsed = engine.parse(&text);
    let elapsed = started.elapsed();

    let mut view = EditorView::new(buffer.snapshot(), parsed);
    view.set_show_line_numbers(true);
    let stats = view.document_stats();
    let out = view.render_ansi();

    let mut stdout = std::io::stdout();
    let _ = writeln!(stdout, "{}", paint(&out, opts.color));
    let _ = writeln!(
        stdout,
        "{}",
        paint(
            &format!(
                "\n{} {}  ·  {} lines  ·  {} chars  ·  {} nodes  ·  {} errors  ·  parse {:?}",
                language,
                path.display(),
                buffer.len_lines(),
                buffer.len_chars(),
                stats.0,
                stats.1,
                elapsed
            ),
            opts.color
        )
    );
    let _ = writeln!(stdout, "(GUI 将在 M1 通过 GPUI 接入，当前为 headless 渲染)");
    0
}

fn cmd_check(path: &Path, opts: &Options) -> i32 {
    let buffer = match TextBuffer::load(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("error: cannot read {}: {e}", path.display());
            return 1;
        }
    };

    let text = buffer.to_string();
    let language = language_for_path(path).unwrap_or("plain");
    let mut engine: Box<dyn SyntaxEngine> =
        engine_for(language).unwrap_or_else(|| Box::new(PlainEngine::new(language, &[])));

    let started = Instant::now();
    let parsed = engine.parse(&text);
    let elapsed = started.elapsed();

    let (nodes, errors) = (parsed.node_count, parsed.error_count);
    println!(
        "{}",
        paint(&format!("file:    {}", path.display()), opts.color)
    );
    println!("{}", paint(&format!("language: {language}"), opts.color));
    println!(
        "{}",
        paint(
            &format!(
                "size:    {} chars / {} lines",
                buffer.len_chars(),
                buffer.len_lines()
            ),
            opts.color
        )
    );
    println!(
        "{}",
        paint(&format!("root:    {}", parsed.root_kind), opts.color)
    );
    println!("{}", paint(&format!("nodes:   {nodes}"), opts.color));
    println!(
        "{}",
        paint(
            &format!("highlights: {}", parsed.highlights.len()),
            opts.color
        )
    );
    println!("{}", paint(&format!("errors:  {errors}"), opts.color));
    println!("{}", paint(&format!("parse:   {elapsed:?}"), opts.color));

    if errors > 0 {
        1
    } else {
        0
    }
}

fn cmd_search(pattern: &str, root: &Path, opts: &Options) -> i32 {
    let search_opts = SearchOptions {
        case_insensitive: opts.ignore_case,
        whole_word: opts.whole_word,
        max_results: opts.max_results,
        ..Default::default()
    };

    let started = Instant::now();
    match search(root, pattern, &search_opts) {
        Ok(hits) => {
            let elapsed = started.elapsed();
            for hit in &hits {
                println!(
                    "{}:{}:{}: {}",
                    hit.path.display(),
                    hit.line,
                    hit.column,
                    hit.text.trim()
                );
            }
            eprintln!("{} matches in {:?}", hits.len(), elapsed);
            if hits.is_empty() {
                1
            } else {
                0
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            2
        }
    }
}

#[cfg(feature = "gui")]
fn cmd_extension_host() -> i32 {
    match rc_ext::run_extension_host_stdio() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("extension host error: {error}");
            1
        }
    }
}

fn cmd_gui(path: Option<&Path>) -> i32 {
    #[cfg(feature = "gui")]
    {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => {
                eprintln!("error: `gui` requires a file path");
                return 2;
            }
        };
        detach_gui_console();
        match rc_ui_egui::run(path) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("gui error: {e}");
                1
            }
        }
    }

    #[cfg(not(feature = "gui"))]
    {
        let _ = path;
        eprintln!("error: this build has no gui support; rebuild with `--features rc-app/gui` (MSVC toolchain on Windows)");
        2
    }
}

#[cfg(all(windows, feature = "gui"))]
fn detach_gui_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn FreeConsole() -> i32;
    }
    // The GUI subcommand does not use stdio. Detaching lets the console host
    // exit instead of remaining as a child process for the lifetime of the app.
    unsafe {
        let _ = FreeConsole();
    }
}

#[cfg(all(not(windows), feature = "gui"))]
fn detach_gui_console() {}

fn cmd_demo() -> i32 {
    use rc_core::{matching_bracket, word_range, BufferSearchOptions, History, Merge, TextBuffer};

    let mut buf = TextBuffer::from_str("fn main() {\n    let x = 1;\n}\n");
    let mut history = History::new();

    println!("=== 1. 编辑 + 撤销 ===");
    let hits = buf.find_all("let x", &BufferSearchOptions::default());
    let range = hits[0].clone();
    let tx = buf.replace_range(range, "let y");
    history.push(tx, Merge::None);
    println!("{}", buf);
    history.undo(&mut buf);
    println!("--- 撤销后 ---");
    println!("{}", buf);

    println!("=== 2. 注释切换（单事务，可整体撤销） ===");
    let tx = buf.toggle_line_comments(0..buf.len_chars(), "//");
    println!("{}", buf);
    buf.revert(&tx);
    println!("--- 撤销后 ---");
    println!("{}", buf);

    println!("=== 3. 词边界与括号配对 ===");
    let rope = buf.rope();
    let word = word_range(rope, 5);
    println!(
        "offset 5 的词区间: {}..{} -> {:?}",
        word.start,
        word.end,
        buf.text_range(word.clone())
    );
    let open = buf.to_string().find('{').unwrap();
    match matching_bracket(rope, open) {
        Some(close) => println!("'{{' at {open} 与 '}}' at {close} 配对"),
        None => println!("未找到配对括号"),
    }

    println!("=== 4. 缓冲内查找 ===");
    for hit in buf.find_all("let", &BufferSearchOptions::default()) {
        println!(
            "  命中 {}..{}: {}",
            hit.start,
            hit.end,
            buf.text_range(hit.clone())
        );
    }

    println!("=== 5. 行尾风格 ===");
    println!(
        "当前文档: {:?}，插入新行使用 {:?}",
        buf.line_ending(),
        buf.newline()
    );
    0
}

fn cmd_info() -> i32 {
    let settings = Settings::default_settings();
    println!("settings");
    println!("  font size      {:?}", settings.editor.font_size);
    println!("  tab size       {:?}", settings.editor.tab_size);
    println!("  theme          {:?}", settings.workbench.color_theme);
    println!("  minimap        {:?}", settings.editor.minimap_enabled);

    let keymap = Keymap::default_keymap();
    println!("keybindings");
    for binding in keymap.bindings.iter().take(6) {
        let when = binding.when_expr.as_deref().unwrap_or("-");
        println!(
            "  {:<16} {}   [when: {}]",
            binding.key, binding.command, when
        );
    }
    println!("  ... {} bindings in total", keymap.bindings.len());

    let ext_dir = std::env::var("RUSTCODE_EXTENSIONS").unwrap_or_else(|_| "extensions".into());
    let mut host = rc_ext::ExtensionHost::new();
    let loaded = match std::fs::read_dir(&ext_dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .fold(0, |acc, entry| {
                if host
                    .load_dir(&entry.path(), env!("CARGO_PKG_VERSION"))
                    .is_ok()
                {
                    acc + 1
                } else {
                    acc
                }
            }),
        Err(_) => 0,
    };
    println!("extensions");
    println!("  directory      {ext_dir} ({loaded} loaded)");

    0
}

fn cmd_doctor(json_output: bool) -> i32 {
    let report = rc_workspace::toolchain::detect_toolchain();
    if json_output {
        match serde_json::to_string_pretty(&report) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("error: failed to serialize the toolchain report: {error}");
                return 1;
            }
        }
        return doctor_exit_code(&report);
    }
    print!("{}", render_doctor_report(&report));
    doctor_exit_code(&report)
}

/// `doctor` exits non-zero when a required tool is missing; the JSON report is
/// still printed on stdout so GUI integrations can ignore the exit code.
fn doctor_exit_code(report: &ToolchainReport) -> i32 {
    if report.is_healthy() {
        0
    } else {
        1
    }
}

fn render_doctor_report(report: &ToolchainReport) -> String {
    let mut out = String::from("RustCode toolchain doctor\n\n");
    push_tool_status(&mut out, "rustup", &report.rustup);
    push_tool_status(&mut out, "cargo", &report.cargo);
    push_tool_status(&mut out, "rustc", &report.rustc);
    push_rust_analyzer_status(&mut out, &report.rust_analyzer);

    out.push_str("\nenvironment\n");
    push_env_path(
        &mut out,
        "RUSTUP_HOME",
        report.environment.rustup_home.as_deref(),
    );
    push_env_path(
        &mut out,
        "CARGO_HOME",
        report.environment.cargo_home.as_deref(),
    );
    out.push('\n');

    if report.is_healthy() {
        out.push_str("Toolchain is ready for Rust editing.\n");
    } else {
        out.push_str("Problems found:\n");
        if !report.cargo.available {
            out.push_str("  - cargo is not available; install Rust from https://rustup.rs.\n");
        }
        if !report.rustc.available {
            out.push_str("  - rustc is not available; install Rust from https://rustup.rs.\n");
        }
        if !report.rust_analyzer.available {
            out.push_str(
                "  - rust-analyzer is not installed. Install it explicitly with:\n      rustcode setup rust-analyzer\n",
            );
            out.push_str(
                "    This runs `rustup component add rust-analyzer`; RustCode never installs it during startup.\n",
            );
        }
    }
    out
}

fn push_tool_status(out: &mut String, label: &str, status: &ToolStatus) {
    let state = if status.available { "found" } else { "missing" };
    out.push_str(&format!("  {label:<15} {state}"));
    if let Some(version) = &status.version {
        out.push_str(&format!("    {version}"));
    }
    out.push('\n');
    if let Some(path) = &status.path {
        out.push_str(&format!("  {:<15} {}\n", "path", path.display()));
    }
    if let Some(error) = &status.error {
        out.push_str(&format!("  {:<15} {error}\n", "error"));
    }
}

fn push_rust_analyzer_status(out: &mut String, status: &RustAnalyzerStatus) {
    let state = if status.available { "found" } else { "missing" };
    out.push_str(&format!("  {:<15} {state}", "rust-analyzer"));
    if let Some(version) = &status.version {
        out.push_str(&format!("    {version}"));
    }
    out.push('\n');
    if let Some(path) = &status.path {
        out.push_str(&format!("  {:<15} {}\n", "path", path.display()));
    }
    if let Some(source) = status.source {
        let label = match source {
            RustAnalyzerSource::Rustup => "rustup toolchain",
            RustAnalyzerSource::CargoHome => "CARGO_HOME/bin rustup proxy",
            RustAnalyzerSource::Path => "PATH",
        };
        out.push_str(&format!("  {:<15} {label}\n", "source"));
    }
    if let Some(error) = &status.error {
        out.push_str(&format!("  {:<15} {error}\n", "error"));
    }
}

fn push_env_path(out: &mut String, label: &str, value: Option<&Path>) {
    match value {
        Some(path) => out.push_str(&format!("  {label:<15} {}\n", path.display())),
        None => out.push_str(&format!("  {label:<15} not set\n")),
    }
}

fn cmd_setup(component: Option<&str>) -> i32 {
    match component {
        Some("rust-analyzer") => cmd_setup_rust_analyzer(),
        Some(other) => {
            eprintln!("error: unknown setup component `{other}`; expected `rust-analyzer`");
            eprintln!("usage: rustcode setup rust-analyzer");
            2
        }
        None => {
            eprintln!("error: `setup` requires a component");
            eprintln!("usage: rustcode setup rust-analyzer");
            2
        }
    }
}

fn cmd_setup_rust_analyzer() -> i32 {
    println!("Installing rust-analyzer with rustup...");
    match rc_workspace::toolchain::install_rust_analyzer() {
        Ok(summary) => {
            if !summary.stdout.is_empty() {
                println!("{}", summary.stdout);
            }
            if !summary.stderr.is_empty() {
                eprintln!("{}", summary.stderr);
            }
            let report = rc_workspace::toolchain::detect_toolchain();
            if report.rust_analyzer.available {
                match report.rust_analyzer.version.as_deref() {
                    Some(version) => println!("{version} is ready."),
                    None => println!("rust-analyzer is ready."),
                }
                0
            } else {
                eprintln!(
                    "error: rustup reported success, but rust-analyzer is still not usable: {}",
                    report
                        .rust_analyzer
                        .error
                        .as_deref()
                        .unwrap_or("no diagnostic available")
                );
                eprintln!("Try running `rust-analyzer --version` in a terminal.");
                1
            }
        }
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

const IMPORT_FILE_LIMIT: u64 = 2 * 1024 * 1024;
const IMPORT_TOTAL_LIMIT: u64 = 32 * 1024 * 1024;
const IMPORT_SNIPPET_LIMIT: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportAction {
    Copied,
    Overwritten,
    Skipped,
}

#[derive(Debug, Default)]
struct ImportSummary {
    entries: Vec<(PathBuf, ImportAction)>,
    copied: usize,
    overwritten: usize,
    skipped: usize,
}

struct ImportPayload {
    relative: PathBuf,
    bytes: Vec<u8>,
}

fn cmd_import_vscode(positional_source: Option<&Path>, opts: &Options) -> i32 {
    let explicit_source = opts.from.as_deref().or(positional_source);
    if opts.from.is_some() && positional_source.is_some() {
        eprintln!(
            "error: provide the VS Code profile either as an argument or with `--from`, not both"
        );
        return 2;
    }
    let source = match explicit_source {
        Some(path) => path.to_path_buf(),
        None => match discover_vscode_user_dir() {
            Some(path) => path,
            None => {
                eprintln!("error: could not locate a VS Code User profile; pass its path or use `--from <dir>`");
                return 1;
            }
        },
    };
    let destination = rc_workspace::settings::user_config_dir();
    match import_vscode_profile(
        &source,
        &destination,
        opts.force,
        !opts.no_snippets,
        opts.dry_run,
    ) {
        Ok(summary) => {
            println!(
                "VS Code profile import{}",
                if opts.dry_run { " (dry run)" } else { "" }
            );
            println!("  source      {}", source.display());
            println!("  destination {}", destination.display());
            for (relative, action) in &summary.entries {
                let label = match (opts.dry_run, action) {
                    (true, ImportAction::Copied) => "would copy",
                    (true, ImportAction::Overwritten) => "would replace",
                    (true, ImportAction::Skipped) => "skip",
                    (false, ImportAction::Copied) => "copied",
                    (false, ImportAction::Overwritten) => "replaced",
                    (false, ImportAction::Skipped) => "skipped",
                };
                println!("  {label:<13} {}", relative.display());
            }
            println!(
                "Summary: {} {}, {} {}, {} skipped",
                summary.copied,
                if opts.dry_run {
                    "would be copied"
                } else {
                    "copied"
                },
                summary.overwritten,
                if opts.dry_run {
                    "would be replaced"
                } else {
                    "replaced"
                },
                summary.skipped
            );
            0
        }
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

fn discover_vscode_user_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    #[cfg(windows)]
    if let Some(app_data) = std::env::var_os("APPDATA") {
        let app_data = PathBuf::from(app_data);
        candidates.extend([
            app_data.join("Code").join("User"),
            app_data.join("Code - Insiders").join("User"),
            app_data.join("VSCodium").join("User"),
        ]);
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Code")
                .join("User"),
        );
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let config_root = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        if let Some(config_root) = config_root {
            candidates.push(config_root.join("Code").join("User"));
        }
    }
    candidates
        .iter()
        .find(|path| path.is_dir())
        .cloned()
        .or_else(|| candidates.into_iter().next())
}

fn normalize_vscode_user_dir(source: &Path) -> PathBuf {
    let nested = source.join("User");
    let already_user_dir = source.join("settings.json").is_file()
        || source.join("keybindings.json").is_file()
        || source.join("snippets").is_dir();
    if nested.is_dir() && !already_user_dir {
        nested
    } else {
        source.to_path_buf()
    }
}

fn import_vscode_profile(
    source: &Path,
    destination: &Path,
    force: bool,
    include_snippets: bool,
    dry_run: bool,
) -> Result<ImportSummary, String> {
    let source = normalize_vscode_user_dir(source);
    if !source.is_dir() {
        return Err(format!(
            "VS Code User directory does not exist: {}",
            source.display()
        ));
    }
    if destination.exists() {
        let source_canonical = std::fs::canonicalize(&source)
            .map_err(|error| format!("cannot resolve {}: {error}", source.display()))?;
        let destination_canonical = std::fs::canonicalize(destination)
            .map_err(|error| format!("cannot resolve {}: {error}", destination.display()))?;
        if source_canonical == destination_canonical {
            return Err("source and destination are the same directory".into());
        }
    }

    let mut payloads = Vec::new();
    let mut total_bytes = 0u64;
    for name in ["settings.json", "keybindings.json"] {
        let path = source.join(name);
        if path.exists() {
            let bytes = read_import_file(&path, IMPORT_FILE_LIMIT)?;
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
            if total_bytes > IMPORT_TOTAL_LIMIT {
                return Err(format!(
                    "profile exceeds the {} MiB import limit",
                    IMPORT_TOTAL_LIMIT / (1024 * 1024)
                ));
            }
            payloads.push(ImportPayload {
                relative: PathBuf::from(name),
                bytes,
            });
        }
    }
    if include_snippets {
        let snippets = source.join("snippets");
        if snippets.is_dir() {
            let mut snippet_payloads = Vec::new();
            let mut snippet_count = 0usize;
            collect_snippet_payloads(
                &snippets,
                &snippets,
                &mut snippet_payloads,
                &mut snippet_count,
                &mut total_bytes,
            )?;
            payloads.extend(snippet_payloads);
        }
    }
    if payloads.is_empty() {
        return Err(format!(
            "no settings.json, keybindings.json or snippets were found in {}",
            source.display()
        ));
    }

    let mut summary = ImportSummary::default();
    for payload in payloads {
        let target = destination.join(&payload.relative);
        let exists = target.exists();
        if exists && !force {
            summary.skipped += 1;
            summary
                .entries
                .push((payload.relative, ImportAction::Skipped));
            continue;
        }
        if !dry_run {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
            }
            if exists {
                backup_import_target(&target)?;
            }
            write_import_file(&target, &payload.bytes)?;
        }
        if exists {
            summary.overwritten += 1;
            summary
                .entries
                .push((payload.relative, ImportAction::Overwritten));
        } else {
            summary.copied += 1;
            summary
                .entries
                .push((payload.relative, ImportAction::Copied));
        }
    }
    Ok(summary)
}

fn collect_snippet_payloads(
    root: &Path,
    directory: &Path,
    out: &mut Vec<ImportPayload>,
    count: &mut usize,
    total_bytes: &mut u64,
) -> Result<(), String> {
    let mut entries = std::fs::read_dir(directory)
        .map_err(|error| format!("cannot read {}: {error}", directory.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("cannot read {}: {error}", directory.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            collect_snippet_payloads(root, &path, out, count, total_bytes)?;
            continue;
        }
        if !file_type.is_file() || !is_snippet_file(&path) {
            continue;
        }
        *count += 1;
        if *count > IMPORT_SNIPPET_LIMIT {
            return Err(format!(
                "profile contains more than {IMPORT_SNIPPET_LIMIT} snippet files"
            ));
        }
        let bytes = read_import_file(&path, IMPORT_FILE_LIMIT)?;
        *total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        if *total_bytes > IMPORT_TOTAL_LIMIT {
            return Err(format!(
                "profile exceeds the {} MiB import limit",
                IMPORT_TOTAL_LIMIT / (1024 * 1024)
            ));
        }
        let relative = path
            .strip_prefix(root)
            .map_err(|_| format!("cannot map snippet path {}", path.display()))?;
        out.push(ImportPayload {
            relative: PathBuf::from("snippets").join(relative),
            bytes,
        });
    }
    Ok(())
}

fn is_snippet_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    name.ends_with(".code-snippets")
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
}

fn read_import_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
    if !metadata.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if metadata.len() > limit {
        return Err(format!(
            "{} is {} bytes, above the {} byte import limit",
            path.display(),
            metadata.len(),
            limit
        ));
    }
    std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
}

fn backup_import_target(path: &Path) -> Result<PathBuf, String> {
    let mut suffix = 0usize;
    let backup = loop {
        let mut name = path.as_os_str().to_os_string();
        name.push(".rustcode-backup");
        if suffix > 0 {
            name.push(format!(".{suffix}"));
        }
        let candidate = PathBuf::from(name);
        if !candidate.exists() {
            break candidate;
        }
        suffix += 1;
    };
    std::fs::rename(path, &backup).map_err(|error| {
        format!(
            "cannot back up {} to {}: {error}",
            path.display(),
            backup.display()
        )
    })?;
    Ok(backup)
}

fn write_import_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("import");
    let temporary = parent.join(format!(
        ".{file_name}.rustcode-import-{}",
        std::process::id()
    ));
    std::fs::write(&temporary, bytes)
        .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
    if let Err(error) = std::fs::rename(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("cannot finish {}: {error}", path.display()));
    }
    Ok(())
}

fn cmd_bench(json_output: bool) -> i32 {
    let workspace = workspace_root();
    let results = rc_bench::run_all(&workspace);
    if json_output {
        let suite = rc_bench::suite_json(&workspace, &results);
        match serde_json::to_string_pretty(&suite) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("error: failed to serialize benchmark report: {error}");
                return 1;
            }
        }
        return 0;
    }
    println!("RustCode micro benchmarks\n");
    for result in &results {
        println!("{}", result.report());
    }
    0
}

/// 定位仓库根目录（用于搜索基准），找不到时退回当前目录。
fn workspace_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 关闭颜色时剥离 ANSI 转义序列。
fn paint(text: &str, enabled: bool) -> String {
    if enabled {
        text.to_string()
    } else {
        strip_ansi(text)
    }
}

/// 删除 ANSI CSI 序列。
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // 跳过 `[` 后直到遇到字母结束符
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi() {
        assert_eq!(strip_ansi("\x1b[38;2;1;2;3mhi\x1b[0m"), "hi");
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[test]
    fn usage_is_shown_without_args() {
        let code = run(std::iter::empty());
        assert_eq!(code, 2);
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("rustcode-{label}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn imports_vscode_profile_without_overwriting_by_default() {
        let root = unique_temp_dir("import-default");
        let source = root.join("Code");
        let user = source.join("User");
        let snippets = user.join("snippets");
        let destination = root.join("rustcode");
        std::fs::create_dir_all(&snippets).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(user.join("settings.json"), r#"{"editor.tabSize":4}"#).unwrap();
        std::fs::write(user.join("keybindings.json"), "[]").unwrap();
        std::fs::write(snippets.join("rust.json"), r#"{"Print":{"prefix":"pr"}}"#).unwrap();
        std::fs::write(snippets.join("ignored.txt"), "not a snippet").unwrap();
        std::fs::write(destination.join("settings.json"), r#"{"editor.tabSize":2}"#).unwrap();

        let summary = import_vscode_profile(&source, &destination, false, true, false).unwrap();
        assert_eq!(summary.copied, 2);
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.overwritten, 0);
        assert_eq!(
            std::fs::read_to_string(destination.join("settings.json")).unwrap(),
            r#"{"editor.tabSize":2}"#
        );
        assert_eq!(
            std::fs::read_to_string(destination.join("keybindings.json")).unwrap(),
            "[]"
        );
        assert_eq!(
            std::fs::read_to_string(destination.join("snippets/rust.json")).unwrap(),
            r#"{"Print":{"prefix":"pr"}}"#
        );
        assert!(!destination.join("snippets/ignored.txt").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn forced_import_backs_up_existing_files_and_replaces_them() {
        let root = unique_temp_dir("import-force");
        let source = root.join("User");
        let destination = root.join("rustcode");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(source.join("settings.json"), r#"{"editor.tabSize":4}"#).unwrap();
        std::fs::write(source.join("snippets.json"), "ignored").unwrap();
        std::fs::write(destination.join("settings.json"), r#"{"editor.tabSize":2}"#).unwrap();

        let first = import_vscode_profile(&source, &destination, true, true, false).unwrap();
        assert_eq!(first.copied, 0);
        assert_eq!(first.overwritten, 1);
        assert_eq!(
            std::fs::read_to_string(destination.join("settings.json")).unwrap(),
            r#"{"editor.tabSize":4}"#
        );
        assert_eq!(
            std::fs::read_to_string(destination.join("settings.json.rustcode-backup")).unwrap(),
            r#"{"editor.tabSize":2}"#
        );

        let second = import_vscode_profile(&source, &destination, true, true, false).unwrap();
        assert_eq!(second.overwritten, 1);
        assert!(destination.join("settings.json.rustcode-backup.1").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dry_run_reports_without_creating_destination_files() {
        let root = unique_temp_dir("import-dry-run");
        let source = root.join("User");
        let destination = root.join("rustcode");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("settings.json"), "{}").unwrap();

        let summary = import_vscode_profile(&source, &destination, false, false, true).unwrap();
        assert_eq!(summary.copied, 1);
        assert_eq!(summary.entries.len(), 1);
        assert!(!destination.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn sample_report(healthy: bool) -> ToolchainReport {
        ToolchainReport {
            schema_version: 1,
            rustup: ToolStatus {
                available: true,
                path: Some(PathBuf::from("/usr/bin/rustup")),
                version: Some("rustup 1.28.1".to_string()),
                error: None,
            },
            cargo: ToolStatus {
                available: true,
                path: Some(PathBuf::from("/usr/bin/cargo")),
                version: Some("cargo 1.75.0".to_string()),
                error: None,
            },
            rustc: ToolStatus {
                available: true,
                path: Some(PathBuf::from("/usr/bin/rustc")),
                version: Some("rustc 1.75.0".to_string()),
                error: None,
            },
            rust_analyzer: RustAnalyzerStatus {
                available: healthy,
                path: None,
                version: None,
                source: None,
                managed_by_rustup: false,
                error: None,
                install_command: (!healthy).then(|| "rustcode setup rust-analyzer".to_string()),
            },
            environment: rc_workspace::toolchain::ToolchainEnvironment {
                rustup_home: None,
                cargo_home: Some(PathBuf::from("/home/user/.cargo")),
            },
        }
    }

    #[test]
    fn doctor_report_prompts_for_explicit_rust_analyzer_setup() {
        let text = render_doctor_report(&sample_report(false));
        assert!(text.contains("rust-analyzer   missing"));
        assert!(text.contains("rustcode setup rust-analyzer"));
        assert!(text.contains("never installs it during startup"));
        assert_eq!(doctor_exit_code(&sample_report(false)), 1);
    }

    #[test]
    fn doctor_report_is_clean_when_toolchain_is_ready() {
        let report = sample_report(true);
        let text = render_doctor_report(&report);
        assert!(text.contains("Toolchain is ready for Rust editing."));
        assert!(!text.contains("Problems found"));
        assert_eq!(doctor_exit_code(&report), 0);
    }

    #[test]
    fn setup_requires_a_known_component() {
        assert_eq!(run(["setup".to_string()].into_iter()), 2);
        assert_eq!(
            run(["setup".to_string(), "cargo-hack".to_string()].into_iter()),
            2
        );
    }
}
