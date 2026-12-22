//! 快捷键映射（兼容 VSCode `keybindings.json` 的结构）。
//!
//! 键位比较会做归一化：大小写、修饰键顺序、`Cmd`/`Ctrl` 别名。
//! `when` 表达式当前只支持常用子集（见 [`Condition::eval`]）。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 单条快捷键绑定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keybinding {
    /// 键位描述，如 `ctrl+shift+p`、`ctrl+k ctrl+s`。
    pub key: String,
    /// 绑定的命令 id，如 `workbench.action.showCommands`。
    pub command: String,
    /// 生效条件表达式。
    #[serde(default, rename = "when", skip_serializing_if = "Option::is_none")]
    pub when_expr: Option<String>,
    /// 传给命令的参数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

/// 一组快捷键绑定。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Keymap {
    #[serde(default)]
    pub bindings: Vec<Keybinding>,
}

impl Keybinding {
    /// Parsed chord sequence: one entry for ordinary bindings and several for
    /// chords such as `ctrl+k ctrl+s`.
    pub fn chord_sequence(&self) -> Vec<Chord> {
        Chord::parse_sequence(&self.key)
    }
}

/// 键位解析结果。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Chord {
    /// 修饰键集合（已归一化为小写）。
    pub modifiers: BTreeSet<String>,
    /// 主键（小写）。
    pub key: String,
}

impl Chord {
    /// 解析 `ctrl+shift+p` 形式的键位。
    pub fn parse(spec: &str) -> Self {
        let mut modifiers = BTreeSet::new();
        let mut key = String::new();

        for part in spec.split('+') {
            let part = part.trim().to_ascii_lowercase();
            if part.is_empty() {
                continue;
            }
            match part.as_str() {
                "ctrl" | "control" => {
                    modifiers.insert("ctrl".into());
                }
                "shift" => {
                    modifiers.insert("shift".into());
                }
                "alt" | "option" | "opt" => {
                    modifiers.insert("alt".into());
                }
                "meta" | "cmd" | "command" | "super" | "win" => {
                    modifiers.insert("meta".into());
                }
                other => key = other.to_string(),
            }
        }

        Self { modifiers, key }
    }

    /// Parse a whitespace-separated chord sequence such as `ctrl+k ctrl+s`.
    pub fn parse_sequence(spec: &str) -> Vec<Self> {
        spec.split_whitespace()
            .map(Self::parse)
            .filter(|chord| !chord.key.is_empty() || !chord.modifiers.is_empty())
            .collect()
    }

    /// Canonical chord string, e.g. `ctrl+shift+p`.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        for modifier in ["ctrl", "shift", "alt", "meta"] {
            if self.modifiers.contains(modifier) {
                parts.push(modifier.to_string());
            }
        }
        parts.push(self.key.clone());
        parts.join("+")
    }
}

impl Keymap {
    /// 内置默认快捷键（与 VSCode 的常用默认值保持一致）。
    pub fn default_keymap() -> Self {
        let bindings = [
            ("ctrl+shift+p", "workbench.action.showCommands", None),
            ("ctrl+p", "workbench.action.quickOpen", None),
            ("ctrl+,", "workbench.action.openSettings", None),
            ("ctrl+shift+[", "editor.fold", Some("editorTextFocus")),
            ("ctrl+shift+]", "editor.unfold", Some("editorTextFocus")),
            (
                "ctrl+k ctrl+l",
                "editor.toggleFold",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+k ctrl+[",
                "editor.foldRecursively",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+k ctrl+]",
                "editor.unfoldRecursively",
                Some("editorTextFocus"),
            ),
            ("ctrl+k ctrl+0", "editor.foldAll", Some("editorTextFocus")),
            ("ctrl+k ctrl+j", "editor.unfoldAll", Some("editorTextFocus")),
            (
                "ctrl+k ctrl+s",
                "workbench.action.openGlobalKeybindings",
                None,
            ),
            ("ctrl+t", "workbench.action.showAllSymbols", None),
            ("ctrl+g", "workbench.action.gotoLine", None),
            ("ctrl+shift+f", "workbench.action.search", None),
            ("ctrl+shift+h", "workbench.action.globalReplace", None),
            ("ctrl+shift+e", "workbench.action.showExplorer", None),
            (
                "shift+alt+r",
                "workbench.files.action.showActiveFileInExplorer",
                None,
            ),
            ("ctrl+shift+o", "workbench.action.gotoSymbol", None),
            (
                "shift+alt+f",
                "editor.action.formatDocument",
                Some("editorTextFocus"),
            ),
            (
                "shift+f12",
                "editor.action.goToReferences",
                Some("editorTextFocus"),
            ),
            (
                "shift+alt+h",
                "editor.showCallHierarchy",
                Some("editorTextFocus"),
            ),
            ("f2", "editor.action.rename", Some("editorTextFocus")),
            ("ctrl+.", "editor.action.quickFix", Some("editorTextFocus")),
            (
                "ctrl+shift+space",
                "editor.action.triggerParameterHints",
                Some("editorTextFocus"),
            ),
            ("ctrl+shift+b", "workbench.action.tasks.build", None),
            (
                "ctrl+shift+d",
                "workbench.action.debug.showRunAndDebug",
                None,
            ),
            ("ctrl+shift+u", "workbench.action.output.toggleOutput", None),
            ("ctrl+shift+m", "workbench.action.problems.focus", None),
            ("ctrl+b", "workbench.action.toggleSidebar", None),
            (
                "ctrl+\\",
                "workbench.action.splitEditor",
                Some("editorTextFocus"),
            ),
            ("ctrl+1", "workbench.action.focusFirstEditorGroup", None),
            ("ctrl+2", "workbench.action.focusSecondEditorGroup", None),
            ("ctrl+`", "workbench.action.terminal.toggle", None),
            ("ctrl+s", "workbench.action.files.save", None),
            ("ctrl+z", "edit.undo", Some("editorTextFocus")),
            ("ctrl+shift+z", "edit.redo", Some("editorTextFocus")),
            ("ctrl+/", "edit.toggleComment", Some("editorTextFocus")),
            (
                "shift+alt+a",
                "editor.action.blockComment",
                Some("editorTextFocus"),
            ),
            (
                "alt+up",
                "editor.action.moveLinesUpAction",
                Some("editorTextFocus"),
            ),
            (
                "alt+down",
                "editor.action.moveLinesDownAction",
                Some("editorTextFocus"),
            ),
            (
                "shift+alt+up",
                "editor.action.copyLinesUpAction",
                Some("editorTextFocus"),
            ),
            (
                "shift+alt+down",
                "editor.action.copyLinesDownAction",
                Some("editorTextFocus"),
            ),
            (
                "shift+alt+right",
                "editor.action.smartSelect.expand",
                Some("editorTextFocus"),
            ),
            (
                "shift+alt+left",
                "editor.action.smartSelect.shrink",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+shift+\\",
                "editor.action.jumpToBracket",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+alt+backspace",
                "editor.action.removeBrackets",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+alt+up",
                "editor.action.insertCursorAbove",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+alt+down",
                "editor.action.insertCursorBelow",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+shift+alt+up",
                "cursorColumnSelectUp",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+shift+alt+down",
                "cursorColumnSelectDown",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+shift+alt+left",
                "cursorColumnSelectLeft",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+shift+alt+right",
                "cursorColumnSelectRight",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+shift+alt+pageup",
                "cursorColumnSelectPageUp",
                Some("editorTextFocus"),
            ),
            (
                "ctrl+shift+alt+pagedown",
                "cursorColumnSelectPageDown",
                Some("editorTextFocus"),
            ),
            ("ctrl+left", "cursorWordLeft", Some("editorTextFocus")),
            (
                "ctrl+shift+left",
                "cursorWordLeftSelect",
                Some("editorTextFocus"),
            ),
            ("ctrl+right", "cursorWordRight", Some("editorTextFocus")),
            (
                "ctrl+shift+right",
                "cursorWordRightSelect",
                Some("editorTextFocus"),
            ),
            ("ctrl+backspace", "deleteWordLeft", Some("editorTextFocus")),
            ("ctrl+delete", "deleteWordRight", Some("editorTextFocus")),
            (
                "ctrl+d",
                "edit.addSelectionToNextFindMatch",
                Some("editorTextFocus"),
            ),
            (
                "alt+f3",
                "editor.action.dirtydiff.next",
                Some("editorTextFocus"),
            ),
            (
                "shift+alt+f3",
                "editor.action.dirtydiff.previous",
                Some("editorTextFocus"),
            ),
            (
                "alt+f5",
                "workbench.action.editor.nextChange",
                Some("editorTextFocus"),
            ),
            (
                "shift+alt+f5",
                "workbench.action.editor.previousChange",
                Some("editorTextFocus"),
            ),
            ("f5", "workbench.action.debug.start", None),
            ("shift+f5", "workbench.action.debug.stop", None),
            ("f6", "workbench.action.debug.pause", None),
            ("ctrl+shift+f5", "workbench.action.debug.restart", None),
            (
                "f9",
                "workbench.action.debug.toggleBreakpoint",
                Some("editorTextFocus"),
            ),
            (
                "f10",
                "workbench.action.debug.stepOver",
                Some("editorTextFocus"),
            ),
            (
                "f11",
                "workbench.action.debug.stepInto",
                Some("editorTextFocus"),
            ),
            (
                "shift+f11",
                "workbench.action.debug.stepOut",
                Some("editorTextFocus"),
            ),
            ("ctrl+shift+y", "workbench.action.debug.showConsole", None),
            ("ctrl+shift+`", "workbench.action.terminal.new", None),
        ];

        let mut map = Self::default();
        for (key, command, when_expr) in bindings {
            map.add(Keybinding {
                key: key.into(),
                command: command.into(),
                when_expr: when_expr.map(Into::into),
                args: None,
            });
        }
        map
    }

    /// Keybinding layers in precedence order: user → `.vscode` → `.rustcode`.
    /// Shared by startup loading and the background hot-reload watcher.
    pub fn workspace_paths(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        vec![
            crate::settings::user_config_dir().join("keybindings.json"),
            root.join(".vscode").join("keybindings.json"),
            root.join(".rustcode").join("keybindings.json"),
        ]
    }

    /// 默认快捷键 + 用户配置 + 工作区覆盖（后者优先）。
    /// Invalid layers are skipped; hot reload uses [`Self::load_from_paths`].
    pub fn load_for_workspace(root: &std::path::Path) -> Self {
        Self::load_for_workspace_with_extension_bindings(root, Vec::new())
    }

    /// Defaults → extension defaults → user → workspace layers (later entries
    /// win). Extension bindings carry no file path, so they are inserted before
    /// user/workspace overrides and can still be overridden by either layer.
    pub fn load_for_workspace_with_extension_bindings(
        root: &std::path::Path,
        extension_bindings: Vec<Keybinding>,
    ) -> Self {
        let mut map = Self::default_keymap();
        map.bindings.extend(extension_bindings);
        for path in Self::workspace_paths(root) {
            if !path.is_file() {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(custom) = Self::from_jsonc(&text) {
                    map.bindings.extend(custom.bindings);
                }
            }
        }
        map
    }

    /// Strict layer loader for hot reload: missing files are skipped, but an
    /// unreadable or malformed existing layer returns an error with its path.
    pub fn load_from_paths(paths: &[std::path::PathBuf]) -> Result<Self, String> {
        Self::load_from_paths_with_extension_bindings(paths, Vec::new())
    }

    /// Strict layer loader with extension default bindings between built-ins
    /// and user/workspace files.
    pub fn load_from_paths_with_extension_bindings(
        paths: &[std::path::PathBuf],
        extension_bindings: Vec<Keybinding>,
    ) -> Result<Self, String> {
        let mut map = Self::default_keymap();
        map.bindings.extend(extension_bindings);
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let custom =
                Self::from_jsonc(&text).map_err(|error| format!("{}: {error}", path.display()))?;
            map.bindings.extend(custom.bindings);
        }
        Ok(map)
    }

    /// 从 JSONC 文本解析。
    pub fn from_jsonc(input: &str) -> Result<Self, serde_json::Error> {
        let value = crate::jsonc::parse(input)?;
        let bindings: Vec<Keybinding> = if value.is_array() {
            serde_json::from_value(value)?
        } else {
            Vec::new()
        };
        Ok(Self { bindings })
    }

    /// 查找匹配某个单段按键的绑定（多段 chord 不参与单键匹配）。
    pub fn resolve(&self, pressed: &str) -> Vec<&Keybinding> {
        let chord = Chord::parse(pressed);
        self.bindings
            .iter()
            .filter(|b| {
                let sequence = b.chord_sequence();
                sequence.len() == 1 && sequence[0] == chord
            })
            .collect()
    }

    /// Bindings whose complete chord sequence equals `pressed`.
    pub fn resolve_sequence(&self, pressed: &[Chord]) -> Vec<&Keybinding> {
        self.bindings
            .iter()
            .filter(|binding| binding.chord_sequence() == pressed)
            .collect()
    }

    /// Best binding for a completed chord sequence, honoring `when` and the
    /// later-declaration override order.
    pub fn resolve_sequence_best<'a>(
        &'a self,
        pressed: &[Chord],
        ctx: &ConditionContext,
    ) -> Option<&'a Keybinding> {
        self.resolve_sequence(pressed)
            .into_iter()
            .rev()
            .find(|binding| binding_enabled(binding, ctx))
    }

    /// Whether `pressed` is a strict prefix of at least one enabled binding,
    /// meaning the caller should wait for another chord.
    pub fn is_chord_prefix(&self, pressed: &[Chord], ctx: &ConditionContext) -> bool {
        if pressed.is_empty() {
            return false;
        }
        self.bindings.iter().any(|binding| {
            let sequence = binding.chord_sequence();
            sequence.len() > pressed.len()
                && sequence[..pressed.len()] == *pressed
                && binding_enabled(binding, ctx)
        })
    }

    /// 追加绑定。
    pub fn add(&mut self, binding: Keybinding) {
        self.bindings.push(binding);
    }

    /// 按「声明顺序」覆盖语义：后出现的同名键位优先。
    pub fn resolve_best<'a>(
        &'a self,
        pressed: &str,
        ctx: &ConditionContext,
    ) -> Option<&'a Keybinding> {
        self.resolve(pressed)
            .into_iter()
            .rev()
            .find(|binding| binding_enabled(binding, ctx))
    }
}

fn binding_enabled(binding: &Keybinding, ctx: &ConditionContext) -> bool {
    binding
        .when_expr
        .as_deref()
        .map(|expr| eval_condition(expr, ctx))
        .unwrap_or(true)
}

/// `when` 表达式上下文。
#[derive(Debug, Clone, Default)]
pub struct ConditionContext {
    /// 上下文布尔量，例如 `editorTextFocus`、`config.editor.formatOnSave`。
    pub flags: std::collections::HashMap<String, bool>,
}

impl ConditionContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: impl Into<String>, value: bool) -> Self {
        self.flags.insert(key.into(), value);
        self
    }
}

/// 极简 `when` 求值：支持 `a`、`!a`、`a && b`、`a || b` 与括号。
pub mod condition {
    use super::ConditionContext;

    /// 求值；遇到不支持的语法时返回 `false`（宁可少触发，也不要误触发）。
    pub fn eval(expr: &str, ctx: &ConditionContext) -> bool {
        match parse(expr.trim()) {
            Some(value) => value.evaluate(ctx),
            None => false,
        }
    }

    #[derive(Debug, Clone)]
    enum Node {
        Flag(String),
        Not(Box<Node>),
        And(Box<Node>, Box<Node>),
        Or(Box<Node>, Box<Node>),
    }

    impl Node {
        fn evaluate(&self, ctx: &ConditionContext) -> bool {
            match self {
                Node::Flag(name) if name == "true" => true,
                Node::Flag(name) if name == "false" => false,
                Node::Flag(name) => {
                    // 支持 "config.editor.formatOnSave" 形式的键名
                    let name = name.replace('\\', ".");
                    ctx.flags.get(&name).copied().unwrap_or(false)
                }
                Node::Not(inner) => !inner.evaluate(ctx),
                Node::And(a, b) => a.evaluate(ctx) && b.evaluate(ctx),
                Node::Or(a, b) => a.evaluate(ctx) || b.evaluate(ctx),
            }
        }
    }

    fn parse(expr: &str) -> Option<Node> {
        let tokens = tokenize(expr)?;
        let mut pos = 0usize;
        let node = parse_or(&tokens, &mut pos)?;
        if pos != tokens.len() {
            return None;
        }
        Some(node)
    }

    fn parse_or(tokens: &[String], pos: &mut usize) -> Option<Node> {
        let mut left = parse_and(tokens, pos)?;
        while *pos < tokens.len() && tokens[*pos] == "||" {
            *pos += 1;
            let right = parse_and(tokens, pos)?;
            left = Node::Or(Box::new(left), Box::new(right));
        }
        Some(left)
    }

    fn parse_and(tokens: &[String], pos: &mut usize) -> Option<Node> {
        let mut left = parse_unary(tokens, pos)?;
        while *pos < tokens.len() && tokens[*pos] == "&&" {
            *pos += 1;
            let right = parse_unary(tokens, pos)?;
            left = Node::And(Box::new(left), Box::new(right));
        }
        Some(left)
    }

    fn parse_unary(tokens: &[String], pos: &mut usize) -> Option<Node> {
        if *pos >= tokens.len() {
            return None;
        }
        let tok = &tokens[*pos];
        if tok == "!" {
            *pos += 1;
            return Some(Node::Not(Box::new(parse_unary(tokens, pos)?)));
        }
        if tok == "(" {
            *pos += 1;
            let inner = parse_or(tokens, pos)?;
            if tokens.get(*pos).map(String::as_str) != Some(")") {
                return None;
            }
            *pos += 1;
            return Some(inner);
        }
        if tok == "true" || tok == "false" {
            let name = tok.clone();
            *pos += 1;
            return Some(Node::Flag(name));
        }
        if tok
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '\\')
        {
            let name = tok.clone();
            *pos += 1;
            return Some(Node::Flag(name));
        }
        None
    }

    fn tokenize(expr: &str) -> Option<Vec<String>> {
        let mut tokens = Vec::new();
        let mut chars = expr.chars().peekable();
        while let Some(&c) = chars.peek() {
            match c {
                ' ' | '\t' => {
                    chars.next();
                }
                '(' | ')' | '!' => {
                    tokens.push(c.to_string());
                    chars.next();
                }
                '&' | '|' => {
                    chars.next();
                    if chars.next() != Some(c) {
                        return None; // 必须是 && 或 ||
                    }
                    tokens.push(format!("{c}{c}"));
                }
                _ => {
                    let mut word = String::new();
                    while let Some(&c) = chars.peek() {
                        if c.is_whitespace() || matches!(c, '(' | ')' | '!' | '&' | '|') {
                            break;
                        }
                        word.push(c);
                        chars.next();
                    }
                    if word.is_empty() {
                        return None;
                    }
                    tokens.push(word);
                }
            }
        }
        Some(tokens)
    }
}

pub use condition::eval as eval_condition;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_normalization() {
        assert_eq!(Chord::parse("Ctrl+Shift+P"), Chord::parse("shift+ctrl+p"));
        assert_eq!(Chord::parse("Cmd+K"), Chord::parse("Meta+k"));
        assert_ne!(Chord::parse("ctrl+p"), Chord::parse("ctrl+shift+p"));
    }

    #[test]
    fn keymap_resolve_and_when() {
        let km = Keymap::from_jsonc(
            r#"[
              { "key": "ctrl+p", "command": "workbench.quickOpen" },
              { "key": "ctrl+p", "command": "print", "when": "editorTextFocus" }
            ]"#,
        )
        .unwrap();

        let ctx = ConditionContext::new();
        assert_eq!(
            km.resolve_best("ctrl+p", &ctx).unwrap().command,
            "workbench.quickOpen"
        );

        let ctx = ctx.with("editorTextFocus", true);
        assert_eq!(km.resolve_best("ctrl+p", &ctx).unwrap().command, "print");
    }

    #[test]
    fn condition_expressions() {
        let ctx = ConditionContext::new()
            .with("editorTextFocus", true)
            .with("config.editor.formatOnSave", true);

        assert!(eval_condition("editorTextFocus", &ctx));
        assert!(eval_condition("true", &ctx));
        assert!(!eval_condition("false", &ctx));
        assert!(eval_condition("true && editorTextFocus", &ctx));
        assert!(eval_condition(
            "!editorTextFocus || config.editor.formatOnSave",
            &ctx
        ));
        assert!(!eval_condition("!editorTextFocus", &ctx));
        assert!(
            !eval_condition("editorTextFocus &&", &ctx),
            "malformed expr must not fire"
        );
    }

    #[test]
    fn workspace_keybinding_overrides_default() {
        let root = std::env::temp_dir().join(format!("rc-keys-ws-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".rustcode/keybindings.json"),
            r#"[{"key":"ctrl+p","command":"custom.palette"}]"#,
        )
        .unwrap();
        let map = Keymap::load_for_workspace(&root);
        let ctx = ConditionContext::new();
        assert_eq!(
            map.resolve_best("ctrl+p", &ctx).unwrap().command,
            "custom.palette"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn strict_keymap_loader_merges_layers_and_reports_invalid_layers() {
        let root = std::env::temp_dir().join(format!(
            "rc-keys-strict-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let first = root.join("first.json");
        let second = root.join("second.json");
        let missing = root.join("missing.json");
        std::fs::write(
            &first,
            r#"[{"key":"ctrl+alt+t","command":"first.command"},{"key":"ctrl+alt+u","command":"first.second"}]"#,
        )
        .unwrap();
        std::fs::write(
            &second,
            r#"[{"key":"ctrl+alt+u","command":"second.command"}]"#,
        )
        .unwrap();
        let paths = vec![first.clone(), missing, second.clone()];
        let map = Keymap::load_from_paths(&paths).unwrap();
        let ctx = ConditionContext::new();
        assert_eq!(
            map.resolve_best("ctrl+alt+t", &ctx).unwrap().command,
            "first.command"
        );
        assert_eq!(
            map.resolve_best("ctrl+alt+u", &ctx).unwrap().command,
            "second.command",
            "later layers win for the same chord"
        );

        std::fs::write(&second, r#"[{"key":"ctrl+alt+u","command":"#).unwrap();
        let error = Keymap::load_from_paths(&paths).unwrap_err();
        assert!(error.contains("second.json"), "error={error}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn extension_bindings_apply_between_defaults_and_user_layers() {
        let root = std::env::temp_dir().join(format!(
            "rc-keys-extensions-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let user = root.join("user.json");
        std::fs::write(&user, r#"[{"key":"ctrl+alt+u","command":"user.override"}]"#).unwrap();
        let bindings = vec![
            Keybinding {
                key: "ctrl+p".into(),
                command: "ext.palette".into(),
                when_expr: None,
                args: None,
            },
            Keybinding {
                key: "ctrl+alt+u".into(),
                command: "ext.override".into(),
                when_expr: None,
                args: None,
            },
            Keybinding {
                key: "ctrl+alt+e".into(),
                command: "ext.only".into(),
                when_expr: None,
                args: None,
            },
        ];
        let map = Keymap::load_from_paths_with_extension_bindings(&[user], bindings).unwrap();
        let ctx = ConditionContext::new();
        assert_eq!(
            map.resolve_best("ctrl+p", &ctx).unwrap().command,
            "ext.palette",
            "extension defaults override built-in defaults"
        );
        assert_eq!(
            map.resolve_best("ctrl+alt+e", &ctx).unwrap().command,
            "ext.only"
        );
        assert_eq!(
            map.resolve_best("ctrl+alt+u", &ctx).unwrap().command,
            "user.override",
            "user layers override extension defaults"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn multi_chord_sequences_parse_prefix_and_resolve_with_when_context() {
        let keymap = Keymap::from_jsonc(
            r#"[
                {"key":"ctrl+k ctrl+s","command":"chord.saveAll","when":"editorTextFocus"},
                {"key":"ctrl+k ctrl+w","command":"chord.closeAll"},
                {"key":"ctrl+k","command":"single.k"},
                {"key":"ctrl+p","command":"single.p"}
            ]"#,
        )
        .unwrap();
        let context = ConditionContext::new().with("editorTextFocus", true);
        let other = ConditionContext::new();
        let sequence = |spec: &str| Chord::parse_sequence(spec);

        assert_eq!(
            sequence("ctrl+k ctrl+s")
                .iter()
                .map(Chord::label)
                .collect::<Vec<_>>(),
            vec!["ctrl+k".to_string(), "ctrl+s".to_string()]
        );
        assert_eq!(
            keymap
                .resolve_sequence_best(&sequence("ctrl+k ctrl+s"), &context)
                .unwrap()
                .command,
            "chord.saveAll"
        );
        assert!(
            keymap
                .resolve_sequence_best(&sequence("ctrl+k ctrl+s"), &other)
                .is_none(),
            "when is evaluated for the completed sequence"
        );
        assert_eq!(
            keymap
                .resolve_sequence_best(&sequence("ctrl+k ctrl+w"), &other)
                .unwrap()
                .command,
            "chord.closeAll"
        );
        assert_eq!(
            keymap
                .resolve_sequence_best(&sequence("ctrl+k"), &context)
                .unwrap()
                .command,
            "single.k"
        );
        assert!(
            keymap.resolve("ctrl+k ctrl+s").is_empty(),
            "multi-chord bindings must not match a single key"
        );
        assert_eq!(
            keymap.resolve_best("ctrl+p", &context).unwrap().command,
            "single.p"
        );
        assert_eq!(
            keymap
                .resolve_sequence_best(&sequence("ctrl+k ctrl+s"), &context)
                .map(|binding| binding.key.as_str()),
            Some("ctrl+k ctrl+s")
        );

        // Prefix detection requires an enabled longer binding.
        assert!(keymap.is_chord_prefix(&sequence("ctrl+k"), &context));
        assert!(!keymap.is_chord_prefix(&sequence("ctrl+k ctrl+w"), &context));
        assert!(!keymap.is_chord_prefix(&sequence("ctrl+shift+k"), &context));
        let only_editor = Keymap::from_jsonc(
            r#"[{"key":"ctrl+k ctrl+s","command":"x","when":"editorTextFocus"}]"#,
        )
        .unwrap();
        assert!(only_editor.is_chord_prefix(&sequence("ctrl+k"), &context));
        assert!(!only_editor.is_chord_prefix(&sequence("ctrl+k"), &other));

        // Built-in VS Code-compatible defaults: Ctrl+, opens settings and
        // Ctrl+K Ctrl+S opens the keyboard shortcuts file.
        let defaults = Keymap::default_keymap();
        assert_eq!(
            defaults.resolve_best("ctrl+,", &context).unwrap().command,
            "workbench.action.openSettings"
        );
        assert!(defaults.is_chord_prefix(&sequence("ctrl+k"), &context));
        assert_eq!(
            defaults
                .resolve_sequence_best(&sequence("ctrl+k ctrl+s"), &context)
                .unwrap()
                .command,
            "workbench.action.openGlobalKeybindings"
        );
        for (spec, command) in [
            ("ctrl+shift+[", "editor.fold"),
            ("ctrl+shift+]", "editor.unfold"),
            ("ctrl+k ctrl+l", "editor.toggleFold"),
            ("ctrl+k ctrl+[", "editor.foldRecursively"),
            ("ctrl+k ctrl+]", "editor.unfoldRecursively"),
            ("ctrl+k ctrl+0", "editor.foldAll"),
            ("ctrl+k ctrl+j", "editor.unfoldAll"),
        ] {
            assert_eq!(
                defaults
                    .resolve_sequence_best(&sequence(spec), &context)
                    .unwrap()
                    .command,
                command
            );
        }
    }

    #[test]
    fn default_keymap_includes_vscode_language_and_task_shortcuts() {
        let map = Keymap::default_keymap();
        let editor = ConditionContext::new().with("editorTextFocus", true);
        assert_eq!(
            map.resolve_best("shift+alt+a", &editor).unwrap().command,
            "editor.action.blockComment"
        );
        assert_eq!(
            map.resolve_best("shift+alt+r", &editor).unwrap().command,
            "workbench.files.action.showActiveFileInExplorer"
        );
        assert_eq!(
            map.resolve_best("shift+alt+f", &editor).unwrap().command,
            "editor.action.formatDocument"
        );
        assert_eq!(
            map.resolve_best("shift+f12", &editor).unwrap().command,
            "editor.action.goToReferences"
        );
        assert_eq!(
            map.resolve_best("f2", &editor).unwrap().command,
            "editor.action.rename"
        );
        assert_eq!(
            map.resolve_best("shift+alt+h", &editor).unwrap().command,
            "editor.showCallHierarchy"
        );
        assert_eq!(
            map.resolve_best("ctrl+.", &editor).unwrap().command,
            "editor.action.quickFix"
        );
        assert_eq!(
            map.resolve_best("ctrl+shift+space", &editor)
                .unwrap()
                .command,
            "editor.action.triggerParameterHints"
        );
        assert_eq!(
            map.resolve_best("alt+up", &editor).unwrap().command,
            "editor.action.moveLinesUpAction"
        );
        assert_eq!(
            map.resolve_best("alt+down", &editor).unwrap().command,
            "editor.action.moveLinesDownAction"
        );
        assert_eq!(
            map.resolve_best("shift+alt+up", &editor).unwrap().command,
            "editor.action.copyLinesUpAction"
        );
        assert_eq!(
            map.resolve_best("alt+shift+down", &editor).unwrap().command,
            "editor.action.copyLinesDownAction"
        );
        assert_eq!(
            map.resolve_best("shift+alt+right", &editor)
                .unwrap()
                .command,
            "editor.action.smartSelect.expand"
        );
        assert_eq!(
            map.resolve_best("shift+alt+left", &editor).unwrap().command,
            "editor.action.smartSelect.shrink"
        );
        assert_eq!(
            map.resolve_best("ctrl+shift+\\", &editor).unwrap().command,
            "editor.action.jumpToBracket"
        );
        assert_eq!(
            map.resolve_best("ctrl+alt+backspace", &editor)
                .unwrap()
                .command,
            "editor.action.removeBrackets"
        );
        for (key, command) in [
            ("ctrl+alt+up", "editor.action.insertCursorAbove"),
            ("ctrl+alt+down", "editor.action.insertCursorBelow"),
            ("ctrl+shift+alt+up", "cursorColumnSelectUp"),
            ("ctrl+shift+alt+down", "cursorColumnSelectDown"),
            ("ctrl+shift+alt+left", "cursorColumnSelectLeft"),
            ("ctrl+shift+alt+right", "cursorColumnSelectRight"),
            ("ctrl+shift+alt+pageup", "cursorColumnSelectPageUp"),
            ("ctrl+shift+alt+pagedown", "cursorColumnSelectPageDown"),
            ("ctrl+left", "cursorWordLeft"),
            ("ctrl+shift+left", "cursorWordLeftSelect"),
            ("ctrl+right", "cursorWordRight"),
            ("ctrl+shift+right", "cursorWordRightSelect"),
            ("ctrl+backspace", "deleteWordLeft"),
            ("ctrl+delete", "deleteWordRight"),
        ] {
            assert_eq!(map.resolve_best(key, &editor).unwrap().command, command);
        }
        assert_eq!(
            map.resolve_best("alt+f3", &editor).unwrap().command,
            "editor.action.dirtydiff.next"
        );
        assert_eq!(
            map.resolve_best("shift+alt+f3", &editor).unwrap().command,
            "editor.action.dirtydiff.previous"
        );
        assert_eq!(
            map.resolve_best("alt+f5", &editor).unwrap().command,
            "workbench.action.editor.nextChange"
        );
        assert_eq!(
            map.resolve_best("shift+alt+f5", &editor).unwrap().command,
            "workbench.action.editor.previousChange"
        );
        assert_eq!(
            map.resolve_best("ctrl+shift+b", &ConditionContext::new())
                .unwrap()
                .command,
            "workbench.action.tasks.build"
        );
        assert_eq!(
            map.resolve_best("ctrl+t", &ConditionContext::new())
                .unwrap()
                .command,
            "workbench.action.showAllSymbols"
        );
        assert_eq!(
            map.resolve_best("ctrl+\\", &editor).unwrap().command,
            "workbench.action.splitEditor"
        );
        assert_eq!(
            map.resolve_best("ctrl+1", &ConditionContext::new())
                .unwrap()
                .command,
            "workbench.action.focusFirstEditorGroup"
        );
        assert_eq!(
            map.resolve_best("ctrl+2", &ConditionContext::new())
                .unwrap()
                .command,
            "workbench.action.focusSecondEditorGroup"
        );
        assert_eq!(
            map.resolve_best("ctrl+g", &ConditionContext::new())
                .unwrap()
                .command,
            "workbench.action.gotoLine"
        );
    }

    #[test]
    fn empty_keymap_is_valid() {
        let km = Keymap::from_jsonc("[]").unwrap();
        assert!(km.resolve("ctrl+p").is_empty());
    }
}
