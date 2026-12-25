//! Model for the interactive Settings window: declared specs, effective
//! values and safe read/modify/write helpers for the user `settings.json`.

use rc_workspace::Settings;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SettingKind {
    Bool,
    Integer { min: i64, max: i64 },
    Float { min: f64, max: f64, step: f64 },
    Text,
    Choices(&'static [&'static str]),
}

#[derive(Debug, Clone, Copy)]
pub struct SettingSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub category: &'static str,
    pub kind: SettingKind,
}

pub const DIFF_DECORATION_CHOICES: &[&str] = &["all", "gutter", "overview", "none"];
pub const MATCH_BRACKETS_CHOICES: &[&str] = &["always", "near", "never"];

/// Every entry here maps to a setting that the workbench actually consumes.
pub const SETTINGS_SPECS: &[SettingSpec] = &[
    SettingSpec {
        key: "editor.fontSize",
        label: "Font Size",
        description: "Editor font size (8–48 px)",
        category: "Editor",
        kind: SettingKind::Float {
            min: 8.0,
            max: 48.0,
            step: 0.5,
        },
    },
    SettingSpec {
        key: "editor.lineHeight",
        label: "Line Height",
        description: "Line-height multiplier (1.0–3.0)",
        category: "Editor",
        kind: SettingKind::Float {
            min: 1.0,
            max: 3.0,
            step: 0.05,
        },
    },
    SettingSpec {
        key: "editor.tabSize",
        label: "Tab Size",
        description: "Number of spaces represented by a tab (1–16)",
        category: "Editor",
        kind: SettingKind::Integer { min: 1, max: 16 },
    },
    SettingSpec {
        key: "editor.insertSpaces",
        label: "Insert Spaces",
        description: "Insert spaces instead of a tab character when pressing Tab",
        category: "Editor",
        kind: SettingKind::Bool,
    },
    SettingSpec {
        key: "editor.wordSeparators",
        label: "Word Separators",
        description: "Characters treated as word separators for word navigation, deletion and whole-word search",
        category: "Editor",
        kind: SettingKind::Text,
    },
    SettingSpec {
        key: "editor.lineNumbers",
        label: "Show Line Numbers",
        description: "Show line numbers in the editor gutter",
        category: "Editor",
        kind: SettingKind::Bool,
    },
    SettingSpec {
        key: "editor.minimap.enabled",
        label: "Show Minimap",
        description: "Show the editor minimap overview",
        category: "Editor",
        kind: SettingKind::Bool,
    },
    SettingSpec {
        key: "editor.matchBrackets",
        label: "Bracket Pair Highlighting",
        description: "Always highlight the pair at the cursor, highlight only when near a bracket, or disable highlighting",
        category: "Editor",
        kind: SettingKind::Choices(MATCH_BRACKETS_CHOICES),
    },
    SettingSpec {
        key: "editor.folding",
        label: "Code Folding",
        description: "Show folding controls and compute fold ranges from indentation",
        category: "Editor",
        kind: SettingKind::Bool,
    },
    SettingSpec {
        key: "editor.columnSelection",
        label: "Column Selection Mode",
        description: "Enable column (box) selection for normal mouse drags and Shift+Arrow keys",
        category: "Editor",
        kind: SettingKind::Bool,
    },
    SettingSpec {
        key: "editor.formatOnSave",
        label: "Format on Save",
        description: "Request formatting from the language server before saving",
        category: "Editor",
        kind: SettingKind::Bool,
    },
    SettingSpec {
        key: "explorer.autoReveal",
        label: "Auto Reveal in Explorer",
        description:
            "Automatically expand and reveal opened files in Explorer; when off, use Reveal Active File in Explorer manually",
        category: "Explorer",
        kind: SettingKind::Bool,
    },
    SettingSpec {
        key: "scm.diffDecorations",
        label: "Source Control Diff Decorations",
        description: "Where Git Quick Diff appears: gutter, inline preview and overview ruler",
        category: "Git & Diff",
        kind: SettingKind::Choices(DIFF_DECORATION_CHOICES),
    },
    SettingSpec {
        key: "diffEditor.renderSideBySide",
        label: "Side-by-Side Diff Editor",
        description: "Use the side-by-side layout by default in the full diff editor",
        category: "Git & Diff",
        kind: SettingKind::Bool,
    },
    SettingSpec {
        key: "merge-conflict.autoNavigateNextConflict.enabled",
        label: "Automatically Go to Next Conflict",
        description: "Move to the next conflict hunk after resolving the current one",
        category: "Git & Diff",
        kind: SettingKind::Bool,
    },
];

#[derive(Debug, Clone, PartialEq)]
pub enum DynamicSettingKind {
    Bool,
    Integer { min: i64, max: i64 },
    Float { min: f64, max: f64, step: f64 },
    Text,
    Choices(Vec<String>),
}

/// Settings-window spec derived from an extension `contributes.configuration`
/// property. Owned strings allow contributions to be reloaded at runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct DynamicSettingSpec {
    pub key: String,
    pub label: String,
    pub description: String,
    pub category: String,
    pub default: Value,
    pub kind: DynamicSettingKind,
}

impl DynamicSettingSpec {
    pub fn effective_value(&self, settings: &Settings) -> Value {
        lookup_effective_setting(&settings.extra, &self.key)
            .cloned()
            .unwrap_or_else(|| self.default.clone())
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        query.split_whitespace().all(|term| {
            self.key.to_lowercase().contains(term)
                || self.label.to_lowercase().contains(term)
                || self.description.to_lowercase().contains(term)
                || self.category.to_lowercase().contains(term)
                || match &self.kind {
                    DynamicSettingKind::Choices(choices) => choices
                        .iter()
                        .any(|choice| choice.to_lowercase().contains(term)),
                    _ => false,
                }
        })
    }
}

fn lookup_effective_setting<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    if let Some(value) = root.get(key) {
        return Some(value);
    }
    let mut current = root;
    for segment in key.split('.') {
        current = current.get(segment)?;
    }
    Some(current)
}

/// Convert extension configuration contributions into UI specs, keeping the
/// first declaration position while later duplicate keys win.
pub fn dynamic_setting_specs(
    contributions: &[rc_ext::ConfigurationPropertyContribution],
) -> Vec<DynamicSettingSpec> {
    let mut specs: Vec<DynamicSettingSpec> = Vec::new();
    for contribution in contributions {
        let kind = match &contribution.kind {
            rc_ext::ConfigurationValueKind::Bool => DynamicSettingKind::Bool,
            rc_ext::ConfigurationValueKind::Integer { min, max } => DynamicSettingKind::Integer {
                min: *min,
                max: (*max).max(*min),
            },
            rc_ext::ConfigurationValueKind::Number { min, max, step } => {
                DynamicSettingKind::Float {
                    min: *min,
                    max: (*max).max(*min),
                    step: if *step > 0.0 { *step } else { 1.0 },
                }
            }
            rc_ext::ConfigurationValueKind::String => DynamicSettingKind::Text,
            rc_ext::ConfigurationValueKind::Choice(choices) => {
                DynamicSettingKind::Choices(choices.clone())
            }
        };
        let spec = DynamicSettingSpec {
            key: contribution.key.clone(),
            label: contribution.label.clone(),
            description: contribution.description.clone(),
            category: contribution.category.clone(),
            default: contribution.default.clone(),
            kind,
        };
        if let Some(index) = specs.iter().position(|existing| existing.key == spec.key) {
            specs[index] = spec;
        } else {
            specs.push(spec);
        }
    }
    specs
}

impl SettingSpec {
    /// Current effective value using the same defaults as the consumers.
    pub fn effective_value(&self, settings: &Settings) -> Value {
        let extra = &settings.extra;
        match self.key {
            "editor.fontSize" => json_f64(settings.editor.font_size.unwrap_or(14.0) as f64),
            "editor.lineHeight" => json_f64(settings.editor.line_height.unwrap_or(1.5) as f64),
            "editor.tabSize" => Value::from(settings.editor.tab_size.unwrap_or(4)),
            "editor.insertSpaces" => Value::Bool(settings.editor.insert_spaces.unwrap_or(true)),
            "editor.wordSeparators" => Value::String(
                settings
                    .editor
                    .word_separators
                    .clone()
                    .unwrap_or_else(|| rc_core::USUAL_WORD_SEPARATORS.to_string()),
            ),
            "editor.lineNumbers" => Value::Bool(settings.editor.line_numbers.unwrap_or(true)),
            "editor.minimap.enabled" => Value::Bool(
                extra
                    .get("editor.minimap.enabled")
                    .and_then(Value::as_bool)
                    .or(settings.editor.minimap_enabled)
                    .unwrap_or(true),
            ),
            "editor.matchBrackets" => {
                let value = extra.get("editor.matchBrackets");
                match value {
                    Some(Value::Bool(false)) => Value::String("never".into()),
                    Some(Value::String(mode))
                        if matches!(
                            mode.to_ascii_lowercase().as_str(),
                            "always" | "near" | "never"
                        ) =>
                    {
                        Value::String(mode.to_ascii_lowercase())
                    }
                    _ => Value::String("always".into()),
                }
            }
            "editor.folding" => Value::Bool(
                extra
                    .get("editor.folding")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            ),
            "editor.columnSelection" => Value::Bool(
                extra
                    .get("editor.columnSelection")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
            "editor.formatOnSave" => Value::Bool(settings.editor.format_on_save.unwrap_or(false)),
            "explorer.autoReveal" => Value::Bool(
                extra
                    .get("explorer.autoReveal")
                    .and_then(Value::as_bool)
                    .or_else(|| {
                        extra
                            .pointer("/explorer/autoReveal")
                            .and_then(Value::as_bool)
                    })
                    .unwrap_or(true),
            ),
            "scm.diffDecorations" => Value::String(
                extra
                    .get("scm.diffDecorations")
                    .and_then(Value::as_str)
                    .unwrap_or("all")
                    .to_string(),
            ),
            "diffEditor.renderSideBySide" => Value::Bool(
                extra
                    .get("diffEditor.renderSideBySide")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            ),
            "merge-conflict.autoNavigateNextConflict.enabled" => Value::Bool(
                extra
                    .get("merge-conflict.autoNavigateNextConflict.enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
            _ => Value::Null,
        }
    }
}

fn json_f64(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// Case-insensitive multi-term search across key, label, description, category.
pub fn setting_matches_query(spec: &SettingSpec, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    query.split_whitespace().all(|term| {
        spec.key.to_lowercase().contains(term)
            || spec.label.to_lowercase().contains(term)
            || spec.description.to_lowercase().contains(term)
            || spec.category.to_lowercase().contains(term)
    })
}

/// Categories in declaration order.
pub fn setting_categories() -> Vec<&'static str> {
    let mut categories: Vec<&'static str> = Vec::new();
    for spec in SETTINGS_SPECS {
        if !categories.contains(&spec.category) {
            categories.push(spec.category);
        }
    }
    categories
}

/// Parse a user settings file for editing. Empty/missing text yields an empty
/// object; invalid JSONC or a non-object root is reported so callers never
/// overwrite a file they cannot understand.
pub fn parse_editable_settings(text: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let value = rc_workspace::jsonc::parse(text).map_err(|error| error.to_string())?;
    if value.is_object() {
        Ok(value)
    } else {
        Err("The settings file root must be a JSON object".into())
    }
}

/// Set a top-level VS Code-style dotted key in the user settings object.
pub fn set_setting_value(root: &mut Value, key: &str, value: Value) {
    if !root.is_object() {
        *root = Value::Object(Map::new());
    }
    if let Some(map) = root.as_object_mut() {
        map.insert(key.to_string(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(key: &str) -> &'static SettingSpec {
        SETTINGS_SPECS
            .iter()
            .find(|spec| spec.key == key)
            .expect("declared setting spec")
    }

    #[test]
    fn specs_expose_effective_values_and_consumer_defaults() {
        let defaults = Settings::default_settings();
        assert_eq!(spec("editor.fontSize").effective_value(&defaults), 14.0);
        assert_eq!(spec("editor.lineHeight").effective_value(&defaults), 1.5);
        assert_eq!(spec("editor.tabSize").effective_value(&defaults), 4);
        assert_eq!(
            spec("editor.insertSpaces").effective_value(&defaults),
            Value::Bool(true)
        );
        assert_eq!(
            spec("editor.wordSeparators").effective_value(&defaults),
            Value::String(rc_core::USUAL_WORD_SEPARATORS.to_string())
        );
        assert_eq!(
            spec("editor.lineNumbers").effective_value(&defaults),
            Value::Bool(true)
        );
        assert_eq!(
            spec("editor.minimap.enabled").effective_value(&defaults),
            Value::Bool(true)
        );
        assert_eq!(
            spec("editor.formatOnSave").effective_value(&defaults),
            Value::Bool(false)
        );
        assert_eq!(
            spec("explorer.autoReveal").effective_value(&defaults),
            Value::Bool(true)
        );
        assert_eq!(
            spec("editor.folding").effective_value(&defaults),
            Value::Bool(true)
        );
        assert_eq!(
            spec("editor.columnSelection").effective_value(&defaults),
            Value::Bool(false)
        );
        assert_eq!(
            spec("editor.matchBrackets").effective_value(&defaults),
            Value::String("always".into())
        );
        assert_eq!(
            spec("scm.diffDecorations").effective_value(&defaults),
            Value::String("all".into())
        );
        assert_eq!(
            spec("diffEditor.renderSideBySide").effective_value(&defaults),
            Value::Bool(true)
        );
        assert_eq!(
            spec("merge-conflict.autoNavigateNextConflict.enabled").effective_value(&defaults),
            Value::Bool(false)
        );

        let custom = Settings::from_jsonc(
            r#"{
                "editor.fontSize": 20,
                "editor.lineNumbers": false,
                "editor.minimap.enabled": false,
                "editor.folding": false,
                "editor.columnSelection": true,
                "editor.matchBrackets": "near",
                "explorer.autoReveal": false,
                "scm.diffDecorations": "none",
                "diffEditor.renderSideBySide": false,
                "merge-conflict.autoNavigateNextConflict.enabled": true
            }"#,
        )
        .unwrap();
        assert_eq!(spec("editor.fontSize").effective_value(&custom), 20.0);
        assert_eq!(
            spec("editor.lineNumbers").effective_value(&custom),
            Value::Bool(false)
        );
        assert_eq!(
            spec("editor.minimap.enabled").effective_value(&custom),
            Value::Bool(false)
        );
        assert_eq!(
            spec("editor.matchBrackets").effective_value(&custom),
            Value::String("near".into())
        );
        assert_eq!(
            spec("editor.folding").effective_value(&custom),
            Value::Bool(false)
        );
        assert_eq!(
            spec("editor.columnSelection").effective_value(&custom),
            Value::Bool(true)
        );
        assert_eq!(
            spec("explorer.autoReveal").effective_value(&custom),
            Value::Bool(false)
        );
        let nested = Settings::from_jsonc(r#"{"explorer":{"autoReveal":false}}"#).unwrap();
        assert_eq!(
            spec("explorer.autoReveal").effective_value(&nested),
            Value::Bool(false)
        );
        assert_eq!(
            spec("scm.diffDecorations").effective_value(&custom),
            Value::String("none".into())
        );
        assert_eq!(
            spec("diffEditor.renderSideBySide").effective_value(&custom),
            Value::Bool(false)
        );
        assert_eq!(
            spec("merge-conflict.autoNavigateNextConflict.enabled").effective_value(&custom),
            Value::Bool(true)
        );
    }

    #[test]
    fn query_matches_keys_labels_descriptions_and_categories() {
        let font = spec("editor.fontSize");
        assert!(setting_matches_query(font, ""));
        assert!(setting_matches_query(font, "Font Size"));
        assert!(setting_matches_query(font, "FONTSIZE"));
        assert!(setting_matches_query(font, "Editor Font Size"));
        assert!(!setting_matches_query(font, "git"));

        let decorations = spec("scm.diffDecorations");
        assert!(setting_matches_query(decorations, "git"));
        assert!(setting_matches_query(decorations, "diff"));
        assert!(setting_matches_query(decorations, "gutter"));
        let explorer = spec("explorer.autoReveal");
        assert!(setting_matches_query(explorer, "Explorer"));
        assert!(setting_matches_query(explorer, "auto"));
        assert_eq!(
            setting_categories(),
            vec!["Editor", "Explorer", "Git & Diff"]
        );
    }

    #[test]
    fn extension_configuration_specs_use_merged_flat_and_nested_values() {
        let manifest = rc_ext::ExtensionManifest::from_json(
            r#"{
              "name": "demo-config", "displayName": "Demo Config", "version": "0.1.0",
              "contributes": {
                "configuration": {
                  "title": "Demo Settings",
                  "properties": {
                    "demo.enabled": {"type": "boolean", "default": true, "description": "Enable demo"},
                    "demo.level": {"type": "integer", "minimum": 0, "maximum": 8, "default": 2},
                    "demo.mode": {"type": "string", "enum": ["fast", "slow"], "default": "fast"},
                    "demo.greeting": {"type": "string", "default": "hi"}
                  }
                }
              }
            }"#,
        )
        .unwrap();
        let specs = dynamic_setting_specs(&manifest.configuration_contributions());
        assert_eq!(specs.len(), 4);
        let spec = |key: &str| {
            specs
                .iter()
                .find(|spec| spec.key == key)
                .unwrap_or_else(|| panic!("missing spec {key}"))
        };
        let enabled = spec("demo.enabled");
        let level = spec("demo.level");
        let mode = spec("demo.mode");
        let greeting = spec("demo.greeting");
        assert_eq!(enabled.kind, DynamicSettingKind::Bool);
        assert_eq!(level.kind, DynamicSettingKind::Integer { min: 0, max: 8 });
        assert_eq!(
            mode.kind,
            DynamicSettingKind::Choices(vec!["fast".into(), "slow".into()])
        );
        assert!(enabled.matches_query("DEMO enabled"));
        assert!(mode.matches_query("slow"));
        assert!(!enabled.matches_query("greeting"));

        let defaults = Settings::default_settings();
        assert_eq!(enabled.effective_value(&defaults), Value::Bool(true));
        let merged = Settings::from_jsonc(
            r#"{
                "demo.enabled": false,
                "demo": {"level": 6, "mode": "slow"},
                "demo.greeting": "hello"
            }"#,
        )
        .unwrap();
        assert_eq!(enabled.effective_value(&merged), Value::Bool(false));
        assert_eq!(level.effective_value(&merged), Value::from(6));
        assert_eq!(mode.effective_value(&merged), Value::String("slow".into()));
        assert_eq!(
            greeting.effective_value(&merged),
            Value::String("hello".into())
        );

        // Later contributions for the same key replace the earlier spec in place.
        let mut duplicate = manifest.configuration_contributions();
        let mut replacement = duplicate
            .iter()
            .find(|property| property.key == "demo.greeting")
            .unwrap()
            .clone();
        replacement.default = Value::String("later".into());
        replacement.description = "Replacement".into();
        duplicate.push(replacement);
        let specs = dynamic_setting_specs(&duplicate);
        assert_eq!(specs.len(), 4);
        let replaced = specs
            .iter()
            .find(|spec| spec.key == "demo.greeting")
            .unwrap();
        assert_eq!(replaced.default, Value::String("later".into()));
        assert_eq!(replaced.description, "Replacement");
    }

    #[test]
    fn editable_settings_preserve_unknown_keys_and_reject_invalid_json() {
        let mut root = parse_editable_settings(
            r#"{
                // keep comments-tolerant parsing but preserve unknown keys
                "editor.fontSize": 12,
                "custom.flag": true,
            }"#,
        )
        .unwrap();
        set_setting_value(&mut root, "editor.tabSize", Value::from(2));
        set_setting_value(&mut root, "editor.fontSize", Value::from(18));
        assert_eq!(root["custom.flag"], Value::Bool(true));
        assert_eq!(root["editor.fontSize"], 18);
        assert_eq!(root["editor.tabSize"], 2);

        assert_eq!(
            parse_editable_settings("").unwrap(),
            Value::Object(Map::new())
        );
        assert!(parse_editable_settings("[1, 2]").is_err());
        assert!(parse_editable_settings("{ broken").is_err());
    }
}
