//! 用户设置（兼容 VSCode `settings.json` 的 JSONC 格式）。

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::jsonc;

/// 编辑器设置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct EditorSettings {
    pub font_family: Option<String>,
    pub font_size: Option<f32>,
    pub tab_size: Option<u32>,
    pub insert_spaces: Option<bool>,
    /// VS Code `editor.wordSeparators`: characters that separate words during
    /// word navigation, word deletion and whole-word search.
    pub word_separators: Option<String>,
    pub render_whitespace: Option<String>,
    pub word_wrap: Option<String>,
    pub minimap_enabled: Option<bool>,
    pub line_height: Option<f32>,
    pub format_on_save: Option<bool>,
    pub auto_indent: Option<String>,
    pub line_numbers: Option<bool>,
}

/// 工作台设置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct WorkbenchSettings {
    pub color_theme: Option<String>,
    pub icon_theme: Option<String>,
    pub startup_editor: Option<String>,
    pub enable_experiments: Option<bool>,
}

/// 全部设置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub editor: EditorSettings,
    pub workbench: WorkbenchSettings,
    /// 无法识别的键，保留下来避免保存时丢失。
    #[serde(flatten)]
    pub extra: Value,
}

impl Settings {
    /// 内置默认值。
    pub fn default_settings() -> Self {
        Self {
            editor: EditorSettings {
                font_family: Some("Cascadia Code, Consolas, monospace".into()),
                font_size: Some(14.0),
                tab_size: Some(4),
                insert_spaces: Some(true),
                word_separators: Some("`~!@#$%^&*()-=+[{]}\\|;:'\",.<>/?".into()),
                render_whitespace: Some("selection".into()),
                word_wrap: Some("off".into()),
                minimap_enabled: Some(true),
                line_height: Some(1.5),
                format_on_save: Some(false),
                auto_indent: Some("advanced".into()),
                line_numbers: Some(true),
            },
            workbench: WorkbenchSettings {
                color_theme: Some("RustCode Dark".into()),
                icon_theme: Some("default".into()),
                startup_editor: Some("welcome".into()),
                enable_experiments: Some(false),
            },
            extra: Value::Null,
        }
    }

    /// 从 JSONC 文本解析。
    pub fn from_jsonc(input: &str) -> Result<Self, serde_json::Error> {
        let value = jsonc::parse(input)?;
        // `extra` 用 flatten，直接反序列化会把所有键都塞进去，这里手动剥离已知段落。
        let mut settings: Settings = serde_json::from_value(value.clone())?;
        if let Value::Object(map) = &mut settings.extra {
            map.remove("editor");
            map.remove("workbench");
        }
        settings.apply_flat_aliases();
        Ok(settings)
    }

    /// 把 VS Code 常用的扁平点号键（如 `editor.fontSize`）映射到结构化字段；
    /// 同一层里显式嵌套对象优先。扁平键仍保留在 `extra` 中，供只读取 extra 的
    /// 设置（`scm.diffDecorations`、`editor.minimap.enabled` 等）使用。
    fn apply_flat_aliases(&mut self) {
        let Some(map) = self.extra.as_object() else {
            return;
        };
        let bool_at = |key: &str| map.get(key).and_then(Value::as_bool);
        let string_at = |key: &str| map.get(key).and_then(Value::as_str).map(str::to_string);
        let u32_at = |key: &str| {
            map.get(key)
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
        };
        let f32_at = |key: &str| {
            map.get(key)
                .and_then(Value::as_f64)
                .map(|value| value as f32)
        };
        macro_rules! fill {
            ($field:expr, $value:expr) => {
                if $field.is_none() {
                    $field = $value;
                }
            };
        }
        fill!(self.editor.font_family, string_at("editor.fontFamily"));
        fill!(self.editor.font_size, f32_at("editor.fontSize"));
        fill!(self.editor.tab_size, u32_at("editor.tabSize"));
        fill!(self.editor.insert_spaces, bool_at("editor.insertSpaces"));
        fill!(
            self.editor.word_separators,
            string_at("editor.wordSeparators")
        );
        fill!(
            self.editor.render_whitespace,
            string_at("editor.renderWhitespace")
        );
        fill!(self.editor.word_wrap, string_at("editor.wordWrap"));
        fill!(
            self.editor.minimap_enabled,
            bool_at("editor.minimap.enabled")
        );
        fill!(self.editor.line_height, f32_at("editor.lineHeight"));
        fill!(self.editor.format_on_save, bool_at("editor.formatOnSave"));
        fill!(self.editor.auto_indent, string_at("editor.autoIndent"));
        fill!(self.editor.line_numbers, bool_at("editor.lineNumbers"));
        fill!(
            self.workbench.color_theme,
            string_at("workbench.colorTheme")
        );
        fill!(self.workbench.icon_theme, string_at("workbench.iconTheme"));
        fill!(
            self.workbench.startup_editor,
            string_at("workbench.startupEditor")
        );
        fill!(
            self.workbench.enable_experiments,
            bool_at("workbench.enableExperiments")
        );
    }

    /// 从文件加载；文件不存在时返回默认值。
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default_settings())
            }
            Err(e) => return Err(SettingsError::Io(e)),
        };
        Self::from_jsonc(&text).map_err(SettingsError::Json)
    }

    /// Settings layers in precedence order: user → `.vscode` → `.rustcode`.
    /// Shared by startup loading and the background hot-reload watcher.
    pub fn workspace_paths(root: &Path) -> Vec<std::path::PathBuf> {
        vec![
            user_config_dir().join("settings.json"),
            root.join(".vscode").join("settings.json"),
            root.join(".rustcode").join("settings.json"),
        ]
    }

    /// 加载默认值 < 用户配置 < .vscode/settings.json < .rustcode/settings.json。
    /// Invalid layers are skipped; hot reload uses [`Self::load_strict`] so a
    /// broken edit keeps the previous effective settings instead.
    pub fn load_for_workspace(root: &Path) -> Self {
        let mut settings = Self::default_settings();
        for path in Self::workspace_paths(root) {
            if !path.is_file() {
                continue;
            }
            if let Ok(layer) = Self::load(&path) {
                settings.merge(&layer);
            }
        }
        settings
    }

    /// Strict layer loader for hot reload: missing files are skipped, but any
    /// existing layer that cannot be read or parsed aborts with its path so the
    /// caller can keep the last known-good settings.
    pub fn load_strict(paths: &[std::path::PathBuf]) -> Result<Self, String> {
        let mut settings = Self::default_settings();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let layer = Self::load(path).map_err(|error| format!("{}: {error}", path.display()))?;
            settings.merge(&layer);
        }
        Ok(settings)
    }

    /// 用 `overrides` 覆盖自身（`None` 不覆盖）。
    pub fn merge(&mut self, overrides: &Self) {
        macro_rules! merge_field {
            ($target:expr, $value:expr) => {
                if $value.is_some() {
                    $target = $value.clone();
                }
            };
        }
        merge_field!(self.editor.font_family, overrides.editor.font_family);
        merge_field!(self.editor.font_size, overrides.editor.font_size);
        merge_field!(self.editor.tab_size, overrides.editor.tab_size);
        merge_field!(self.editor.insert_spaces, overrides.editor.insert_spaces);
        merge_field!(
            self.editor.word_separators,
            overrides.editor.word_separators
        );
        merge_field!(
            self.editor.render_whitespace,
            overrides.editor.render_whitespace
        );
        merge_field!(self.editor.word_wrap, overrides.editor.word_wrap);
        merge_field!(
            self.editor.minimap_enabled,
            overrides.editor.minimap_enabled
        );
        merge_field!(self.editor.line_height, overrides.editor.line_height);
        merge_field!(self.editor.format_on_save, overrides.editor.format_on_save);
        merge_field!(self.editor.auto_indent, overrides.editor.auto_indent);
        merge_field!(self.editor.line_numbers, overrides.editor.line_numbers);
        merge_field!(self.workbench.color_theme, overrides.workbench.color_theme);
        merge_field!(self.workbench.icon_theme, overrides.workbench.icon_theme);
        merge_field!(
            self.workbench.startup_editor,
            overrides.workbench.startup_editor
        );
        merge_field!(
            self.workbench.enable_experiments,
            overrides.workbench.enable_experiments
        );

        if let Value::Object(add) = &overrides.extra {
            if !self.extra.is_object() {
                self.extra = Value::Object(Default::default());
            }
            if let Value::Object(base) = &mut self.extra {
                for (k, v) in add {
                    base.insert(k.clone(), v.clone());
                }
            }
        }
    }

    /// 序列化为格式化的 JSON。
    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// 用户级配置目录，可用 RUSTCODE_CONFIG_DIR 覆盖。
pub fn user_config_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("RUSTCODE_CONFIG_DIR") {
        return std::path::PathBuf::from(dir);
    }
    #[cfg(windows)]
    {
        if let Some(app_data) = std::env::var_os("APPDATA") {
            return std::path::PathBuf::from(app_data).join("rustcode");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return std::path::PathBuf::from(xdg).join("rustcode");
    }
    std::env::var_os("HOME")
        .map(|home| {
            std::path::PathBuf::from(home)
                .join(".config")
                .join("rustcode")
        })
        .unwrap_or_else(|| std::path::PathBuf::from(".rustcode"))
}

/// 设置加载错误。
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("failed to read settings: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse settings: {0}")]
    Json(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_user_settings() {
        let settings = Settings::from_jsonc(
            r#"{
            "editor": { "fontSize": 16, "tabSize": 2 },
            "workbench": { "colorTheme": "Light" },
            "unknown.key": true
        }"#,
        )
        .unwrap();

        assert_eq!(settings.editor.font_size, Some(16.0));
        assert_eq!(settings.editor.tab_size, Some(2));
        assert_eq!(settings.workbench.color_theme.as_deref(), Some("Light"));
        assert_eq!(settings.extra["unknown.key"], Value::Bool(true));
    }

    #[test]
    fn parses_flat_vscode_dotted_settings_into_structured_fields() {
        let settings = Settings::from_jsonc(
            r#"{
            "editor.fontSize": 18,
            "editor.lineHeight": 1.8,
            "editor.tabSize": 2,
            "editor.insertSpaces": false,
            "editor.wordSeparators": "- ",
            "editor.lineNumbers": false,
            "editor.minimap.enabled": false,
            "editor.formatOnSave": true,
            "workbench.colorTheme": "Light",
            "scm.diffDecorations": "all"
        }"#,
        )
        .unwrap();
        assert_eq!(settings.editor.font_size, Some(18.0));
        assert_eq!(settings.editor.line_height, Some(1.8));
        assert_eq!(settings.editor.tab_size, Some(2));
        assert_eq!(settings.editor.insert_spaces, Some(false));
        assert_eq!(settings.editor.word_separators.as_deref(), Some("- "));
        assert_eq!(settings.editor.line_numbers, Some(false));
        assert_eq!(settings.editor.minimap_enabled, Some(false));
        assert_eq!(settings.editor.format_on_save, Some(true));
        assert_eq!(settings.workbench.color_theme.as_deref(), Some("Light"));
        // Flat keys stay available to consumers that only read `extra`.
        assert_eq!(settings.extra["scm.diffDecorations"], "all");
        assert_eq!(settings.extra["editor.minimap.enabled"], false);
        assert_eq!(settings.extra["editor.fontSize"], 18);

        // An explicit nested object wins over a conflicting flat alias.
        let both =
            Settings::from_jsonc(r#"{"editor":{"fontSize":16},"editor.fontSize":20}"#).unwrap();
        assert_eq!(both.editor.font_size, Some(16.0));
    }

    #[test]
    fn flat_settings_layers_override_in_order() {
        let root = std::env::temp_dir().join(format!(
            "rc-settings-flat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let user = root.join("user.json");
        let workspace = root.join("workspace.json");
        std::fs::write(&user, r#"{"editor.tabSize": 2, "editor.fontSize": 15}"#).unwrap();
        std::fs::write(&workspace, r#"{"editor.tabSize": 8}"#).unwrap();
        let merged = Settings::load_strict(&[user, workspace]).unwrap();
        assert_eq!(merged.editor.tab_size, Some(8));
        assert_eq!(merged.editor.font_size, Some(15.0));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn merge_overrides_only_present_fields() {
        let mut base = Settings::default_settings();
        let overrides = Settings::from_jsonc(r#"{"editor": {"fontSize": 20}}"#).unwrap();
        base.merge(&overrides);
        assert_eq!(base.editor.font_size, Some(20.0));
        assert_eq!(base.editor.tab_size, Some(4), "unset fields keep defaults");
    }

    #[test]
    fn merge_preserves_unknown_keys_from_user_settings() {
        let mut base = Settings::default_settings();
        let overrides = Settings::from_jsonc(r#"{"custom.lint": true}"#).unwrap();
        base.merge(&overrides);
        assert_eq!(base.extra["custom.lint"], Value::Bool(true));
    }

    #[test]
    fn workspace_settings_layer_order() {
        let root = std::env::temp_dir().join(format!("rc-settings-ws-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::create_dir_all(root.join(".rustcode")).unwrap();
        std::fs::write(
            root.join(".vscode/settings.json"),
            r#"{"editor":{"fontSize":16,"tabSize":2}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".rustcode/settings.json"),
            r#"{"editor":{"tabSize":8}}"#,
        )
        .unwrap();

        let settings = Settings::load_for_workspace(&root);
        assert_eq!(settings.editor.font_size, Some(16.0));
        assert_eq!(
            settings.editor.tab_size,
            Some(8),
            ".rustcode wins over .vscode"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn strict_loader_merges_layers_reports_invalid_and_skips_missing() {
        let root = std::env::temp_dir().join(format!(
            "rc-settings-strict-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let user = root.join("user-settings.json");
        let workspace = root.join("workspace-settings.json");
        let missing = root.join("missing-settings.json");
        std::fs::write(
            &user,
            r#"{"editor":{"fontSize":15,"lineNumbers":false},"scm.diffDecorations":"gutter"}"#,
        )
        .unwrap();
        std::fs::write(
            &workspace,
            r#"{"editor":{"fontSize":18},"scm.diffDecorations":"all"}"#,
        )
        .unwrap();
        let paths = vec![user.clone(), missing, workspace.clone()];
        let merged = Settings::load_strict(&paths).unwrap();
        assert_eq!(merged.editor.font_size, Some(18.0));
        assert_eq!(merged.editor.line_numbers, Some(false));
        assert_eq!(
            merged.extra["scm.diffDecorations"],
            Value::String("all".into())
        );

        // An invalid existing layer must abort instead of silently falling back
        // to defaults, so the editor can keep its previous known-good settings.
        std::fs::write(&workspace, r#"{"editor":{"fontSize":"#).unwrap();
        let error = Settings::load_strict(&paths).unwrap_err();
        assert!(error.contains("workspace-settings.json"), "error={error}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_file_falls_back_to_defaults() {
        let settings = Settings::load(Path::new("definitely/not/here/settings.json")).unwrap();
        assert_eq!(settings.editor.font_size, Some(14.0));
    }
}
