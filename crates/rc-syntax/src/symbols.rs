//! 文档符号（Outline）提取。
//!
//! 使用轻量词法扫描而非完整语法分析，保证即使未启用 tree-sitter 特性
//! 也能获得稳定的 Rust 符号树。范围均为字符偏移。

use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Enum,
    Trait,
    Interface,
    Class,
    Module,
    Constant,
    Variable,
    Field,
    Impl,
    Other,
}

impl SymbolKind {
    pub fn codicon(self) -> &'static str {
        match self {
            Self::Function | Self::Method => "symbol-method",
            Self::Struct => "symbol-struct",
            Self::Enum => "symbol-enum",
            Self::Trait | Self::Interface => "symbol-interface",
            Self::Class => "symbol-class",
            Self::Module => "symbol-namespace",
            Self::Constant => "symbol-constant",
            Self::Variable => "symbol-variable",
            Self::Field => "symbol-field",
            Self::Impl => "symbol-class",
            Self::Other => "symbol-misc",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub range: Range<usize>,
    pub selection_range: Range<usize>,
    pub children: Vec<DocumentSymbol>,
}

impl DocumentSymbol {
    /// 先序遍历，用于 Outline / 转到符号。
    pub fn flatten(&self) -> Vec<&DocumentSymbol> {
        let mut out = vec![self];
        for child in &self.children {
            out.extend(child.flatten());
        }
        out
    }
}

#[derive(Debug)]
struct Token {
    text: String,
    start: usize,
    end: usize,
    depth: usize,
    line_start: usize,
    line_end: usize,
}

struct Node {
    symbol: DocumentSymbol,
    depth: usize,
    parent: Option<usize>,
    children: Vec<usize>,
}

/// 提取语言的文件符号。当前支持 Rust，其它语言返回空列表。
pub fn document_symbols(source: &str, language: &str) -> Vec<DocumentSymbol> {
    if language != "rust" && language != "rs" {
        return Vec::new();
    }
    let tokens = scan_rust_tokens(source);
    let mut nodes: Vec<Node> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();

    for index in 0..tokens.len() {
        let token = &tokens[index];
        let Some((kind, name_index)) = symbol_at(&tokens, index) else {
            continue;
        };
        let name_token = &tokens[name_index];
        if name_token.text.is_empty() {
            continue;
        }
        while let Some(&last) = stack.last() {
            let parent = &nodes[last];
            if token.depth <= parent.depth {
                stack.pop();
            } else {
                break;
            }
        }
        let parent = stack.last().copied();
        let node_index = nodes.len();
        let symbol = DocumentSymbol {
            name: name_token.text.clone(),
            kind,
            range: token.line_start..token.line_end,
            selection_range: name_token.start..name_token.end,
            children: Vec::new(),
        };
        nodes.push(Node {
            symbol,
            depth: token.depth,
            parent,
            children: Vec::new(),
        });
        if let Some(parent) = parent {
            nodes[parent].children.push(node_index);
        }
        if matches!(
            kind,
            SymbolKind::Function
                | SymbolKind::Method
                | SymbolKind::Struct
                | SymbolKind::Enum
                | SymbolKind::Trait
                | SymbolKind::Module
                | SymbolKind::Impl
                | SymbolKind::Interface
                | SymbolKind::Class
        ) {
            stack.push(node_index);
        }
    }

    fn build(nodes: &[Node], index: usize) -> DocumentSymbol {
        let mut symbol = nodes[index].symbol.clone();
        symbol.children = nodes[index]
            .children
            .iter()
            .map(|&child| build(nodes, child))
            .collect();
        symbol
    }
    nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| node.parent.is_none())
        .map(|(index, _)| build(&nodes, index))
        .collect()
}

fn symbol_at(tokens: &[Token], index: usize) -> Option<(SymbolKind, usize)> {
    let text = tokens[index].text.as_str();
    let next_ident = |skip: usize| -> Option<usize> {
        let target = tokens[index + skip..]
            .iter()
            .position(|token| is_identifier(&token.text))?;
        Some(index + skip + target)
    };
    match text {
        "fn" => Some((SymbolKind::Function, next_ident(1)?)),
        "struct" => Some((SymbolKind::Struct, next_ident(1)?)),
        "enum" => Some((SymbolKind::Enum, next_ident(1)?)),
        "trait" => Some((SymbolKind::Trait, next_ident(1)?)),
        "mod" => Some((SymbolKind::Module, next_ident(1)?)),
        "union" => Some((SymbolKind::Struct, next_ident(1)?)),
        "impl" => Some((SymbolKind::Impl, next_ident(1)?)),
        "const" | "static" => {
            let first = next_ident(1)?;
            if tokens[first].text == "mut" {
                Some((SymbolKind::Constant, next_ident(first - index + 1)?))
            } else {
                Some((SymbolKind::Constant, first))
            }
        }
        "type" => Some((SymbolKind::Other, next_ident(1)?)),
        _ => None,
    }
}

fn is_identifier(text: &str) -> bool {
    !text.is_empty()
        && !matches!(
            text,
            "fn" | "let"
                | "pub"
                | "async"
                | "unsafe"
                | "extern"
                | "mut"
                | "const"
                | "static"
                | "struct"
                | "enum"
                | "trait"
                | "impl"
                | "mod"
                | "where"
                | "for"
                | "if"
                | "match"
                | "return"
        )
        && text.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
}

fn scan_rust_tokens(source: &str) -> Vec<Token> {
    let chars: Vec<char> = source.chars().collect();
    let len = chars.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut line_start = 0usize;

    while i < len {
        let ch = chars[i];
        if ch == '\n' {
            i += 1;
            line_start = i;
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            let mut nested = 1usize;
            while i < len && nested > 0 {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    nested += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    nested -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if ch == '"' {
            i += 1;
            while i < len {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if ch == '\'' {
            // char literal only when closed within two chars; lifetimes remain tokens
            if chars.get(i + 2) == Some(&'\'') {
                i += 3;
                continue;
            }
            if chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\'') {
                i += 4;
                continue;
            }
            i += 1;
            while i < len && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            continue;
        }
        if ch == '{' {
            depth += 1;
            i += 1;
            continue;
        }
        if ch == '}' {
            depth = depth.saturating_sub(1);
            i += 1;
            continue;
        }
        if ch.is_alphanumeric() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let mut line_end = i;
            while line_end < len && chars[line_end] != '\n' {
                line_end += 1;
            }
            tokens.push(Token {
                text: chars[start..i].iter().collect(),
                start,
                end: i,
                depth,
                line_start,
                line_end,
            });
            continue;
        }
        i += 1;
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"
// fn ignored_comment() {}
mod outer {
    pub async fn alpha() {}
    struct Data { field: i32 }
}
impl Data {
    const LIMIT: usize = 1;
    fn beta(&self) {}
}
fn top() {}
const 中文常量: usize = 2;
"#;

    #[test]
    fn extracts_nested_rust_symbols() {
        let symbols = document_symbols(SOURCE, "rust");
        let names: Vec<_> = symbols
            .iter()
            .map(|symbol| (symbol.name.as_str(), symbol.kind))
            .collect();
        assert_eq!(
            names,
            vec![
                ("outer", SymbolKind::Module),
                ("Data", SymbolKind::Impl),
                ("top", SymbolKind::Function),
                ("中文常量", SymbolKind::Constant)
            ]
        );
        assert_eq!(
            symbols[0]
                .children
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "Data"]
        );
        assert_eq!(
            symbols[1]
                .children
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["LIMIT", "beta"]
        );
        assert_eq!(symbols[0].children[0].kind, SymbolKind::Function);
    }

    #[test]
    fn ranges_point_at_names() {
        let symbols = document_symbols(SOURCE, "rust");
        let flat: Vec<_> = symbols.iter().flat_map(DocumentSymbol::flatten).collect();
        let top = flat.iter().find(|symbol| symbol.name == "top").unwrap();
        assert_eq!(
            SOURCE
                .chars()
                .skip(top.selection_range.start)
                .take(3)
                .collect::<String>(),
            "top"
        );
        assert!(top.range.start < top.selection_range.start);
    }

    #[test]
    fn non_rust_language_returns_empty() {
        assert!(document_symbols("def x(): pass", "python").is_empty());
    }
}
