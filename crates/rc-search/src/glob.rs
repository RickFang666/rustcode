//! VS Code 风格的搜索包含/排除 glob（轻量自研，不引入外部依赖）。
//!
//! 支持 `*`、`?`、`**`、`{a,b}`、`[abc]`/`[!abc]` 以及 `!` 反选前缀。
//! 不含 `/` 的模式按路径分量匹配（如 `*.rs` 匹配任意层级的 Rust 文件，
//! `node_modules` 匹配任意层级的同名目录及其子树）；含 `/` 的模式相对搜索根
//! 匹配（如 `src/**/*.rs`、`**/generated/**`）。反斜杠按路径分隔符处理。

use regex::Regex;

#[derive(Debug, Clone)]
struct CompiledGlob {
    negated: bool,
    full: Regex,
    component: Option<Regex>,
    subtree: Option<Regex>,
}

fn normalize_relative(relative: &str) -> String {
    let normalized = relative.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    trimmed.trim_end_matches('/').to_string()
}

/// 把 glob 片段翻译为不带锚点的正则片段。
fn glob_fragment(glob: &str) -> Result<String, String> {
    let chars: Vec<char> = glob.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        match chars[index] {
            '*' => {
                let start = index;
                while index < chars.len() && chars[index] == '*' {
                    index += 1;
                }
                if index - start >= 2 {
                    if index < chars.len() && chars[index] == '/' {
                        // `**/` 匹配零个或多个目录层级。
                        out.push_str("(?:.*/)?");
                        index += 1;
                    } else {
                        out.push_str(".*");
                    }
                } else {
                    out.push_str("[^/]*");
                }
            }
            '?' => {
                out.push_str("[^/]");
                index += 1;
            }
            '{' => {
                let start = index + 1;
                let Some(end_offset) = chars[start..].iter().position(|&c| c == '}') else {
                    return Err("glob 缺少配对的 '}'".into());
                };
                let end = start + end_offset;
                let inner: String = chars[start..end].iter().collect();
                let alternatives: Vec<&str> = inner.split(',').collect();
                if alternatives.len() < 2 || alternatives.iter().any(|alt| alt.is_empty()) {
                    return Err("glob 花括号需要至少两个非空选项".into());
                }
                out.push_str("(?:");
                for (position, alternative) in alternatives.iter().enumerate() {
                    if position > 0 {
                        out.push('|');
                    }
                    out.push_str(&glob_fragment(alternative)?);
                }
                out.push(')');
                index = end + 1;
            }
            '[' => {
                let start = index + 1;
                let Some(end_offset) = chars[start..].iter().position(|&c| c == ']') else {
                    return Err("glob 缺少配对的 ']'".into());
                };
                let end = start + end_offset;
                let mut content: Vec<char> = chars[start..end].to_vec();
                let negated_class = matches!(content.first(), Some('!') | Some('^'));
                if negated_class {
                    content.remove(0);
                }
                if content.is_empty() {
                    return Err("glob 字符类不能为空".into());
                }
                let mut class = String::from(if negated_class { "[^" } else { "[" });
                for &c in &content {
                    match c {
                        '\\' | ']' | '[' | '^' => {
                            class.push('\\');
                            class.push(c);
                        }
                        _ => class.push(c),
                    }
                }
                class.push(']');
                out.push_str(&class);
                index = end + 1;
            }
            c => {
                out.push_str(&regex::escape(&c.to_string()));
                index += 1;
            }
        }
    }
    Ok(out)
}

impl CompiledGlob {
    fn compile(raw: &str) -> Result<Self, String> {
        let original = raw.trim();
        if original.is_empty() {
            return Err("glob 模式不能为空".into());
        }
        let (negated, body) = match original.strip_prefix('!') {
            Some(rest) if !rest.trim().is_empty() => (true, rest.trim()),
            _ => (false, original),
        };
        let normalized = body.replace('\\', "/");
        let normalized = normalized.trim_start_matches("./");
        let trimmed = normalized.trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(format!("无效的 glob 模式 `{original}`"));
        }
        let fragment = glob_fragment(trimmed).map_err(|error| format!("{error}: `{original}`"))?;
        let basename_only = !trimmed.contains('/');
        let prefix = if basename_only { "(?:.*/)?" } else { "" };
        let compile_regex = |pattern: &str| {
            Regex::new(pattern).map_err(|error| format!("无效的 glob 模式 `{original}`: {error}"))
        };
        let full = compile_regex(&format!("^{prefix}{fragment}$"))?;
        let component = if basename_only {
            Some(compile_regex(&format!("^{fragment}$"))?)
        } else {
            None
        };
        // `dir/**` 也匹配 dir 目录本身，便于遍历时整目录剪枝。
        let subtree = match trimmed.strip_suffix("/**") {
            Some(prefix) if !prefix.is_empty() => {
                let prefix_body = prefix.trim_end_matches('/');
                let prefix_pattern = if prefix_body.contains('/') {
                    ""
                } else {
                    "(?:.*/)?"
                };
                let prefix_fragment =
                    glob_fragment(prefix_body).map_err(|error| format!("{error}: `{original}`"))?;
                Some(compile_regex(&format!(
                    "^{prefix_pattern}{prefix_fragment}$"
                ))?)
            }
            _ => None,
        };
        Ok(Self {
            negated,
            full,
            component,
            subtree,
        })
    }

    fn matches(&self, relative: &str) -> bool {
        if self.full.is_match(relative)
            || self
                .subtree
                .as_ref()
                .is_some_and(|regex| regex.is_match(relative))
        {
            return true;
        }
        if let Some(component) = &self.component {
            if relative
                .split('/')
                .any(|segment| component.is_match(segment))
            {
                return true;
            }
        }
        // 命中祖先目录的规则同样作用于其子树，例如排除 `src/generated`。
        let mut boundary = 0usize;
        while let Some(offset) = relative[boundary..].find('/') {
            let slash = boundary + offset;
            let prefix = &relative[..slash];
            if self.full.is_match(prefix)
                || self
                    .subtree
                    .as_ref()
                    .is_some_and(|regex| regex.is_match(prefix))
            {
                return true;
            }
            boundary = slash + 1;
        }
        false
    }
}

/// 已编译的包含/排除规则集合；规则按声明顺序求值，最后一条命中生效。
#[derive(Debug, Clone, Default)]
pub struct GlobFilter {
    includes: Vec<CompiledGlob>,
    excludes: Vec<CompiledGlob>,
}

impl GlobFilter {
    pub fn new(include: &[String], exclude: &[String]) -> Result<Self, String> {
        let compile_all = |patterns: &[String]| -> Result<Vec<CompiledGlob>, String> {
            patterns
                .iter()
                .filter(|pattern| !pattern.trim().is_empty())
                .map(|pattern| CompiledGlob::compile(pattern))
                .collect()
        };
        Ok(Self {
            includes: compile_all(include)?,
            excludes: compile_all(exclude)?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.includes.is_empty() && self.excludes.is_empty()
    }

    /// 判断相对搜索根的路径是否应被搜索。
    pub fn allows(&self, relative: &str) -> bool {
        let relative = normalize_relative(relative);
        if self.includes.is_empty() && self.excludes.is_empty() {
            return true;
        }
        if !self.includes.is_empty() {
            let mut included = false;
            for pattern in &self.includes {
                if pattern.matches(&relative) {
                    included = !pattern.negated;
                }
            }
            if !included {
                return false;
            }
        }
        let mut excluded = false;
        for pattern in &self.excludes {
            if pattern.matches(&relative) {
                excluded = !pattern.negated;
            }
        }
        !excluded
    }

    /// 仅依据排除规则判断目录能否整体跳过；存在 `!` 反选时保守地不剪枝。
    pub fn excludes_directory(&self, relative: &str) -> bool {
        if self.excludes.is_empty() || self.excludes.iter().any(|pattern| pattern.negated) {
            return false;
        }
        let relative = normalize_relative(relative);
        self.excludes
            .iter()
            .any(|pattern| pattern.matches(&relative))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(include: &[&str], exclude: &[&str]) -> GlobFilter {
        let include: Vec<String> = include.iter().map(|s| s.to_string()).collect();
        let exclude: Vec<String> = exclude.iter().map(|s| s.to_string()).collect();
        GlobFilter::new(&include, &exclude).unwrap()
    }

    #[test]
    fn basename_patterns_match_any_depth_and_ancestor_directories() {
        let f = filter(&["*.rs"], &[]);
        assert!(f.allows("main.rs"));
        assert!(f.allows("src/main.rs"));
        assert!(f.allows("crates/core/src/lib.rs"));
        assert!(!f.allows("src/main.rs.bak"));
        assert!(!f.allows("README.md"));

        let ex = filter(&[], &["node_modules", "*.log"]);
        assert!(ex.allows("src/main.rs"));
        assert!(!ex.allows("packages/web/node_modules/react/index.js"));
        assert!(!ex.allows("logs/build.log"));
        assert!(!ex.allows("build.log"));
    }

    #[test]
    fn doublestar_braces_and_character_classes() {
        let f = filter(&["**/*.{rs,toml}"], &[]);
        assert!(f.allows("Cargo.toml"));
        assert!(f.allows("src/main.rs"));
        assert!(f.allows("crates/a/src/lib.rs"));
        assert!(!f.allows("src/main.py"));
        assert!(!f.allows("Cargo.toml.bak"));

        let f = filter(&["packages/*/src/**/*.ts"], &[]);
        assert!(f.allows("packages/web/src/index.ts"));
        assert!(f.allows("packages/web/src/a/b/c.ts"));
        assert!(!f.allows("packages/web/test/index.ts"));
        assert!(!f.allows("packages/web/src/index.tsx"));

        let f = filter(&["file[0-9].txt"], &[]);
        assert!(f.allows("dir/file3.txt"));
        assert!(!f.allows("dir/filex.txt"));

        let f = filter(&["[!a]*.md"], &[]);
        assert!(f.allows("notes.md"));
        assert!(!f.allows("abc.md"));
    }

    #[test]
    fn exclusions_prune_directories_and_negation_reincludes() {
        let ex = filter(&[], &["**/node_modules/**", "target/**", "*.log"]);
        assert!(ex.excludes_directory("packages/web/node_modules"));
        assert!(ex.excludes_directory("node_modules"));
        assert!(ex.excludes_directory("target"));
        assert!(!ex.excludes_directory("src"));
        assert!(!ex.allows("packages/web/node_modules/react/index.js"));
        assert!(!ex.allows("target/debug/rustcode.exe"));
        assert!(!ex.allows("logs/run.log"));
        assert!(ex.allows("src/main.rs"));

        let negated = filter(&[], &["**/node_modules/**", "!**/node_modules/keep/**"]);
        assert!(!negated.excludes_directory("packages/web/node_modules"));
        assert!(negated.allows("packages/web/node_modules/keep/index.js"));
        assert!(!negated.allows("packages/web/node_modules/drop/index.js"));

        let include_negated = filter(&["src/**/*.rs", "!src/generated/**"], &[]);
        assert!(include_negated.allows("src/main.rs"));
        assert!(include_negated.allows("src/deep/mod.rs"));
        assert!(!include_negated.allows("src/generated/schema.rs"));
        assert!(!include_negated.allows("tests/main.rs"));
    }

    #[test]
    fn directory_patterns_apply_to_descendants_and_backslashes_normalize() {
        let f = filter(&["src/api/"], &[]);
        assert!(f.allows("src/api/handler.rs"));
        assert!(f.allows("src/api/v2/handler.rs"));
        assert!(!f.allows("src/app/handler.rs"));

        let f = filter(&["src\\api\\*.rs"], &[]);
        assert!(f.allows("src/api/handler.rs"));
        assert!(!f.allows("src/api/handler.ts"));
    }

    #[test]
    fn invalid_patterns_are_reported() {
        for pattern in ["{a,b", "[abc", "{}", "[]", "{"] {
            let result = GlobFilter::new(&[pattern.to_string()], &[]);
            assert!(result.is_err(), "expected `{pattern}` to fail: {result:?}");
        }
        let empty = GlobFilter::new(&[], &[]).unwrap();
        assert!(empty.is_empty());
    }
}
