//! 极简 gitignore 实现（覆盖日常所需的语法子集）。
//!
//! 支持：注释、空行、`!` 反选、行尾 `/` 仅匹配目录、`/` 开头锚定、
//! `*` / `?` / `**` 通配符。不支持：字符类 `[...]` 中的复杂范围、`\` 转义细节。
//!
//! 规则按声明顺序求值，**最后一条命中的规则生效**（与 git 行为一致）。

use std::fs;
use std::path::{Path, PathBuf};

/// 单条 ignore 规则。
#[derive(Debug, Clone)]
pub struct IgnoreRule {
    /// 原始模式文本。
    pub pattern: String,
    /// `!` 开头的反选规则。
    pub negated: bool,
    /// 以 `/` 结尾，仅匹配目录。
    pub directory_only: bool,
    /// 含 `/`（非结尾）或以 `/` 开头，表示相对 gitignore 所在目录锚定。
    pub anchored: bool,
    /// 编译后的匹配正则。
    matcher: regex::Regex,
}

/// 一个目录的 gitignore 规则集合。
#[derive(Debug, Clone, Default)]
pub struct Gitignore {
    /// gitignore 所在目录。
    pub base: PathBuf,
    /// 规则列表（保持声明顺序）。
    pub rules: Vec<IgnoreRule>,
}

impl Gitignore {
    /// 解析 gitignore 文本；`base` 为其所在目录。
    pub fn parse(content: &str, base: impl Into<PathBuf>) -> Self {
        let base = base.into();
        let mut rules = Vec::new();
        let content = content.strip_prefix('\u{feff}').unwrap_or(content);

        for line in content.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            let (pattern, negated) = match line.strip_prefix('!') {
                Some(rest) => (rest.to_string(), true),
                None => (line.to_string(), false),
            };
            if pattern.is_empty() {
                continue;
            }

            let directory_only = pattern.ends_with('/');
            let pattern = pattern.trim_end_matches('/').to_string();

            let anchored = pattern.contains('/');
            let relative = pattern.trim_start_matches('/');

            let Some(matcher) = compile(relative) else {
                continue;
            };
            rules.push(IgnoreRule {
                pattern,
                negated,
                directory_only,
                anchored,
                matcher,
            });
        }

        Self { base, rules }
    }

    /// 读取目录下的 `.gitignore` 与 `.ignore`（不存在则返回空规则集）。
    pub fn load(dir: &Path) -> Self {
        let mut merged = Self {
            base: dir.to_path_buf(),
            rules: Vec::new(),
        };
        for name in [".gitignore", ".ignore"] {
            let path = dir.join(name);
            if let Ok(text) = fs::read_to_string(&path) {
                for rule in Gitignore::parse(&text, dir).rules {
                    merged.rules.push(rule);
                }
            }
        }
        merged
    }

    /// 判断相对路径是否被忽略。
    ///
    /// `rel_path` 是相对于**搜索根目录**的路径；规则会先换算到自身 base 下再匹配。
    pub fn is_ignored(&self, root: &Path, rel_path: &Path, is_dir: bool) -> bool {
        self.match_decision(root, rel_path, is_dir).unwrap_or(false)
    }

    /// 返回最后一条命中规则的决定：Some(true) 忽略，Some(false) 反选，
    /// None 表示这个文件没有命中任何规则。
    pub fn match_decision(&self, root: &Path, rel_path: &Path, is_dir: bool) -> Option<bool> {
        if self.rules.is_empty() {
            return None;
        }

        // 规则所在目录相对于根目录的前缀
        let Ok(base_rel) = self.base.strip_prefix(root) else {
            return None;
        };
        let Ok(sub) = rel_path.strip_prefix(base_rel) else {
            return None;
        };

        let sub_str = sub.to_string_lossy().replace('\\', "/");
        let mut decision = None;

        for rule in &self.rules {
            if rule.directory_only && !is_dir {
                continue;
            }

            let matched = if rule.anchored {
                rule.matcher.is_match(&sub_str)
            } else {
                // 未锚定的规则匹配任意层级的文件名
                sub_str
                    .split('/')
                    .any(|segment| rule.matcher.is_match(segment))
            };

            if matched {
                decision = Some(!rule.negated);
            }
        }

        decision
    }
}

/// 把 gitignore 模式编译为正则。
fn compile(pattern: &str) -> Option<regex::Regex> {
    let mut out = String::from("^");
    let mut chars = pattern.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '*' => {
                if chars.peek() == Some(&'*') {
                    chars.next();
                    if chars.peek() == Some(&'/') {
                        chars.next();
                        out.push_str("(?:.*/)?");
                    } else {
                        out.push_str(".*");
                    }
                } else {
                    out.push_str("[^/]*");
                }
            }
            '?' => out.push_str("[^/]"),
            '.' | '+' | '(' | ')' | '|' | '^' | '$' | '[' | ']' | '{' | '}' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }

    out.push('$');
    regex::Regex::new(&out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        PathBuf::from("/repo")
    }

    fn rel(p: &str) -> PathBuf {
        PathBuf::from(p)
    }

    #[test]
    fn strips_utf8_bom_before_first_rule() {
        let gi = Gitignore::parse("\u{feff}/target\n", root());
        assert!(gi.is_ignored(&root(), &rel("target"), true));
    }

    #[test]
    fn simple_file_pattern_matches_any_level() {
        let gi = Gitignore::parse("*.log\n", root());
        assert!(gi.is_ignored(&root(), &rel("a/b/c.log"), false));
        assert!(!gi.is_ignored(&root(), &rel("a.log.txt"), false));
    }

    #[test]
    fn negation_re_includes() {
        let gi = Gitignore::parse("build/\n!build/keep.txt\n", root());
        assert!(gi.is_ignored(&root(), &rel("build"), true));
        assert!(!gi.is_ignored(&root(), &rel("build/keep.txt"), false));
    }

    #[test]
    fn directory_only_rule_ignores_dirs_only() {
        let gi = Gitignore::parse("target/\n", root());
        assert!(gi.is_ignored(&root(), &rel("target"), true));
        assert!(!gi.is_ignored(&root(), &rel("target"), false));
    }

    #[test]
    fn anchored_rule_matches_from_base() {
        let gi = Gitignore::parse("/generated\n", root());
        assert!(gi.is_ignored(&root(), &rel("generated"), true));
        assert!(!gi.is_ignored(&root(), &rel("src/generated"), true));
    }

    #[test]
    fn double_star_matches_multiple_levels() {
        let gi = Gitignore::parse("**/node_modules/**\n", root());
        assert!(gi.is_ignored(&root(), &rel("a/b/node_modules/x/index.js"), false));
        assert!(gi.is_ignored(&root(), &rel("node_modules/index.js"), false));
    }

    #[test]
    fn comments_and_blank_lines_are_skipped() {
        let gi = Gitignore::parse("# comment\n\n   \n*.tmp\n", root());
        assert_eq!(gi.rules.len(), 1);
    }

    #[test]
    fn rules_in_subdirectory_apply_to_that_subtree() {
        let dir = root().join("crates");
        let gi = Gitignore::parse("*.rs\n", &dir);
        assert!(gi.is_ignored(&root(), &rel("crates/lib.rs"), false));
        assert!(!gi.is_ignored(&root(), &rel("lib.rs"), false));
    }
}
