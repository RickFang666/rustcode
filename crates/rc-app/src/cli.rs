//! 命令行解析与分发。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rc_core::TextBuffer;
use rc_search::{search, SearchOptions};
use rc_syntax::{engine_for, language_for_path, PlainEngine, SyntaxEngine};
use rc_ui::EditorView;
use rc_workspace::{Keymap, Settings};

const USAGE: &str = "\
RustCode — a VSCode-like editor written in Rust

USAGE:
    rustcode <COMMAND> [OPTIONS]

COMMANDS:
    cat <file>              语法高亮输出到终端（带行号与光标行标记）
    check <file>            解析文件并打印统计信息
    search <pattern> [path] 在目录中递归搜索（尊重 .gitignore）
    bench [--json]          运行内置微基准（编辑 / 大文件 / 语法 / 搜索 / 终端）
    info                    打印设置、快捷键与扩展目录信息
    demo                    演示编辑/撤销/注释切换/查找等核心能力
    gui <file>              用图形界面打开文件（需 --features gui）
    help                    显示本帮助
    version                 显示版本号

OPTIONS:
    --no-color              关闭 ANSI 颜色
    --ignore-case, -i       搜索时忽略大小写
    --word, -w              全词匹配
    --max <n>               限制搜索结果条数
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
        print!("{USAGE}");
        return 2;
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
        "demo" => cmd_demo(),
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
}

impl Default for Options {
    fn default() -> Self {
        Self {
            color: true,
            ignore_case: false,
            whole_word: false,
            max_results: None,
            json: false,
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
}
