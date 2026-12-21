//! 语法解析与高亮。
//!
//! - 默认特性 `tree-sitter`：增量解析 + 基于 tree-sitter 节点类型的高亮。
//! - 关闭该特性时使用 [`plain::PlainEngine`]，一个零依赖的简易词法高亮器，
//!   保证在无 C 编译器的环境里也能构建和跑测试。
//!
//! 高亮结果用 [`Highlight`] 表示，坐标为字符列（见 [`rc_core::Point`]）。

pub mod highlight;
pub mod plain;
pub mod symbols;

#[cfg(feature = "tree-sitter")]
pub mod tree_sitter_engine;

pub use highlight::{Highlight, HighlightKind, ParsedDocument};
pub use plain::PlainEngine;
pub use symbols::{document_symbols, DocumentSymbol, SymbolKind};

#[cfg(feature = "tree-sitter")]
pub use tree_sitter_engine::{TreeSitterEngine, TS_RUST};

/// 语法引擎统一接口，UI 层只依赖这个 trait。
pub trait SyntaxEngine {
    /// 语言标识，例如 `rust`。
    fn language(&self) -> &'static str;

    /// 解析并返回高亮片段与诊断信息。
    fn parse(&mut self, source: &str) -> ParsedDocument;

    /// 基于旧语法树的增量解析（未实现时退化为全量解析）。
    fn reparse(&mut self, source: &str) -> ParsedDocument {
        self.parse(source)
    }
}

/// 高亮引擎工厂：按语言名返回引擎。
pub fn engine_for(language: &str) -> Option<Box<dyn SyntaxEngine>> {
    match language {
        #[cfg(feature = "tree-sitter")]
        "rust" | "rs" => Some(Box::new(TreeSitterEngine::rust())),
        _ => None,
    }
}

/// 从文件扩展名推断语言。
pub fn language_for_path(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => "rust",
        "md" => "markdown",
        "json" => "json",
        "toml" => "toml",
        "py" => "python",
        "js" => "javascript",
        "ts" => "typescript",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        "go" => "go",
        "java" => "java",
        "css" => "css",
        "html" => "html",
        "yaml" | "yml" => "yaml",
        "sh" => "shell",
        _ => return None,
    })
}
