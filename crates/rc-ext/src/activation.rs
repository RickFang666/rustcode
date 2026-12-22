//! VS Code 风格扩展激活事件匹配（`activationEvents` 子集）。
//!
//! 支持 `*`、`onStartupFinished`、`onCommand:<id>`（含 `onCommand:*`）、
//! `onLanguage:<id>` 与 `workspaceContains:<glob>`；未知事件永不触发。

/// 触发激活检查的事件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationTrigger<'a> {
    StartupFinished,
    Command(&'a str),
    Language(&'a str),
    /// 相对工作区根的路径，使用 `/` 或 `\` 分隔。
    WorkspaceFile(&'a str),
    /// 工作台视图 ID（例如 `workbench.view.scm`）。
    View(&'a str),
    /// 调试类型（例如 `debugpy`、`lldb` 或配置中的自定义类型）。
    Debug(&'a str),
}

/// 清单中的 `activationEvents` 是否匹配给定触发事件。
pub fn manifest_matches(events: &[String], trigger: ActivationTrigger<'_>) -> bool {
    events.iter().any(|raw| event_matches(raw.trim(), trigger))
}

fn event_matches(event: &str, trigger: ActivationTrigger<'_>) -> bool {
    if event == "*" {
        return true;
    }
    match trigger {
        ActivationTrigger::StartupFinished => event == "onStartupFinished",
        ActivationTrigger::Command(command_id) => {
            event == "onCommand:*"
                || event
                    .strip_prefix("onCommand:")
                    .is_some_and(|value| value.trim() == command_id)
        }
        ActivationTrigger::Language(language_id) => event
            .strip_prefix("onLanguage:")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case(language_id)),
        ActivationTrigger::WorkspaceFile(relative_path) => event
            .strip_prefix("workspaceContains:")
            .is_some_and(|pattern| workspace_contains_matches(pattern.trim(), relative_path)),
        ActivationTrigger::View(view_id) => event
            .strip_prefix("onView:")
            .is_some_and(|value| value.trim() == view_id),
        ActivationTrigger::Debug(debug_type) => {
            event == "onDebug"
                || event
                    .strip_prefix("onDebug:")
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case(debug_type))
                || event
                    .strip_prefix("onDebugResolve:")
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case(debug_type))
        }
    }
}

/// `workspaceContains:` 的 glob 匹配：`**` 跨目录，`*`/`?` 不跨 `/`；
/// 不含 `/` 的模式匹配任意路径分量（文件名或目录名）。
pub fn workspace_contains_matches(pattern: &str, relative_path: &str) -> bool {
    let pattern = pattern.trim().trim_start_matches("./").replace('\\', "/");
    let path = relative_path.replace('\\', "/");
    let path = path.trim_start_matches("./");
    if pattern.is_empty() || path.is_empty() {
        return false;
    }
    if !pattern.contains('/') {
        return path
            .split('/')
            .any(|segment| wildcard_matches(&pattern, segment));
    }
    wildcard_matches(&pattern, path)
}

fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut dp = vec![vec![false; t.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    let mut i = 0usize;
    while i < p.len() {
        match p[i] {
            '*' => {
                let mut end = i;
                while end < p.len() && p[end] == '*' {
                    end += 1;
                }
                let double = end - i >= 2;
                if double && end < p.len() && p[end] == '/' {
                    // `**/` 匹配零个或多个目录层级。
                    for j in 0..=t.len() {
                        if dp[i][j] {
                            dp[end + 1][j] = true;
                            for (k, &ch) in t.iter().enumerate().skip(j) {
                                if ch == '/' {
                                    dp[end + 1][k + 1] = true;
                                }
                            }
                        }
                    }
                    i = end + 1;
                } else if double {
                    for j in 0..=t.len() {
                        if dp[i][j] {
                            dp[end][j..].fill(true);
                        }
                    }
                    i = end;
                } else {
                    for j in 0..=t.len() {
                        if dp[i][j] {
                            dp[end][j] = true;
                            let mut k = j;
                            while k < t.len() && t[k] != '/' {
                                k += 1;
                                dp[end][k] = true;
                            }
                        }
                    }
                    i = end;
                }
            }
            '?' => {
                for j in 0..t.len() {
                    if dp[i][j] && t[j] != '/' {
                        dp[i + 1][j + 1] = true;
                    }
                }
                i += 1;
            }
            ch => {
                for j in 0..t.len() {
                    if dp[i][j] && t[j] == ch {
                        dp[i + 1][j + 1] = true;
                    }
                }
                i += 1;
            }
        }
    }
    dp[p.len()][t.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn command_startup_language_and_wildcard_events_match_expected_triggers() {
        let command = events(&["onCommand:demo.run"]);
        assert!(manifest_matches(
            &command,
            ActivationTrigger::Command("demo.run")
        ));
        assert!(!manifest_matches(
            &command,
            ActivationTrigger::Command("demo.other")
        ));
        assert!(!manifest_matches(
            &command,
            ActivationTrigger::StartupFinished
        ));
        assert!(manifest_matches(
            &events(&["onCommand:*"]),
            ActivationTrigger::Command("anything")
        ));

        let startup = events(&["onStartupFinished"]);
        assert!(manifest_matches(
            &startup,
            ActivationTrigger::StartupFinished
        ));
        assert!(!manifest_matches(&startup, ActivationTrigger::Command("x")));

        let language = events(&["onLanguage:rust"]);
        assert!(manifest_matches(
            &language,
            ActivationTrigger::Language("rust")
        ));
        assert!(manifest_matches(
            &language,
            ActivationTrigger::Language("RUST")
        ));
        assert!(!manifest_matches(
            &language,
            ActivationTrigger::Language("python")
        ));

        let wildcard = events(&["*"]);
        for trigger in [
            ActivationTrigger::StartupFinished,
            ActivationTrigger::Command("x"),
            ActivationTrigger::Language("python"),
            ActivationTrigger::WorkspaceFile("src/main.rs"),
            ActivationTrigger::View("workbench.view.scm"),
            ActivationTrigger::Debug("debugpy"),
        ] {
            assert!(manifest_matches(&wildcard, trigger));
        }
        assert!(!manifest_matches(
            &events(&["onView:demo.view"]),
            ActivationTrigger::Command("demo.run")
        ));
    }

    #[test]
    fn view_and_debug_events_match_exact_ids_and_typed_debuggers() {
        let view = events(&["onView:workbench.view.scm"]);
        assert!(manifest_matches(
            &view,
            ActivationTrigger::View("workbench.view.scm")
        ));
        assert!(!manifest_matches(
            &view,
            ActivationTrigger::View("workbench.view.search")
        ));
        assert!(!manifest_matches(
            &view,
            ActivationTrigger::Debug("debugpy")
        ));

        let generic_debug = events(&["onDebug"]);
        assert!(manifest_matches(
            &generic_debug,
            ActivationTrigger::Debug("debugpy")
        ));
        assert!(manifest_matches(
            &generic_debug,
            ActivationTrigger::Debug("custom-adapter")
        ));
        assert!(!manifest_matches(
            &generic_debug,
            ActivationTrigger::View("workbench.view.debug")
        ));

        let typed = events(&["onDebug:debugpy", "onDebugResolve:lldb"]);
        assert!(manifest_matches(
            &typed,
            ActivationTrigger::Debug("debugpy")
        ));
        assert!(manifest_matches(&typed, ActivationTrigger::Debug("LLDB")));
        assert!(!manifest_matches(
            &typed,
            ActivationTrigger::Debug("cppdbg")
        ));
        assert!(!manifest_matches(
            &typed,
            ActivationTrigger::Command("debugpy")
        ));
    }

    #[test]
    fn workspace_contains_matches_globs_across_segments() {
        assert!(workspace_contains_matches("Cargo.toml", "Cargo.toml"));
        assert!(workspace_contains_matches(
            "Cargo.toml",
            "crates/a/Cargo.toml"
        ));
        assert!(!workspace_contains_matches("Cargo.toml", "Cargo.toml.bak"));
        assert!(workspace_contains_matches("**/Cargo.toml", "Cargo.toml"));
        assert!(workspace_contains_matches(
            "**/Cargo.toml",
            "crates/a/Cargo.toml"
        ));
        assert!(!workspace_contains_matches(
            "**/Cargo.toml",
            "Cargo.toml.bak"
        ));
        assert!(workspace_contains_matches("**/*.rs", "src/main.rs"));
        assert!(workspace_contains_matches("src/**", "src/a/b/main.rs"));
        assert!(!workspace_contains_matches("src/*.rs", "src/a/main.rs"));
        assert!(workspace_contains_matches("src/*.rs", "src/main.rs"));
        assert!(workspace_contains_matches("./src/*.rs", "src/main.rs"));
        assert!(!workspace_contains_matches("src//*.rs", "src/main.rs"));
        assert!(!workspace_contains_matches("", "src/main.rs"));
        let direct = events(&["workspaceContains:**/Cargo.toml"]);
        assert!(manifest_matches(
            &direct,
            ActivationTrigger::WorkspaceFile("crates/a/Cargo.toml")
        ));
        assert!(!manifest_matches(
            &direct,
            ActivationTrigger::WorkspaceFile("README.md")
        ));
    }
}
