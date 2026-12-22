//! User/workspace language-server discovery for LSP-capable languages.
//!
//! RustCode has a built-in rust-analyzer route for Cargo workspaces. Other
//! language servers are configured explicitly so no executable is launched
//! implicitly from a workspace file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::jsonc;
use crate::settings::user_config_dir;

/// One configured stdio language server.
#[derive(Debug, Clone, PartialEq)]
pub struct LanguageServerConfig {
    /// Stable key from the `servers` object; used to layer/replace configs.
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    /// LSP `languageId` values this server handles (case-insensitive lookup).
    pub language_ids: Vec<String>,
    /// Extra child-process environment variables (overlay on inherited env).
    pub env: BTreeMap<String, String>,
    /// Optional JSON value passed as LSP `initialize.params.initializationOptions`.
    pub initialization_options: Option<Value>,
    /// Files/directories searched from the document directory upward to pick
    /// the nearest server root; empty falls back to the workspace root.
    pub root_markers: Vec<String>,
}

impl LanguageServerConfig {
    pub fn root_for_path(&self, workspace_root: &Path, path: &Path) -> PathBuf {
        let workspace = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        if self.root_markers.is_empty() {
            return workspace;
        }
        let raw_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            workspace.join(path)
        };
        let absolute = raw_path.canonicalize().unwrap_or(raw_path);
        let mut current = if absolute.is_dir() {
            absolute.as_path()
        } else {
            absolute.parent().unwrap_or(workspace.as_path())
        };
        loop {
            if !current.starts_with(&workspace) {
                break;
            }
            if self
                .root_markers
                .iter()
                .any(|marker| current.join(marker).exists())
            {
                return current.to_path_buf();
            }
            if current == workspace {
                break;
            }
            let Some(parent) = current.parent() else {
                break;
            };
            current = parent;
        }
        workspace
    }
}

/// Layered language-server configs from user and workspace `lsp.json` files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LanguageServerRegistry {
    servers: Vec<LanguageServerConfig>,
}

impl LanguageServerRegistry {
    /// Load user `lsp.json` and, only when the user config sets
    /// `"allowWorkspaceServers": true`, overlay `.rustcode/lsp.json`.
    ///
    /// A repository cannot opt itself into launching commands: the trust flag
    /// is read exclusively from the user-level config.
    pub fn load_for_workspace(root: &Path) -> Result<Self, LspConfigError> {
        let (user_path, workspace_path) = Self::default_paths(root);
        Self::load_with_workspace_gate(&user_path, &workspace_path)
    }

    /// Standard `(user, workspace)` config file paths for a workspace root.
    /// Watchers and reload logic share these paths so both stay in sync.
    pub fn default_paths(root: &Path) -> (PathBuf, PathBuf) {
        (
            user_config_dir().join("lsp.json"),
            root.join(".rustcode").join("lsp.json"),
        )
    }

    /// Load layered user/workspace configs from explicit paths, honoring the
    /// user-level `allowWorkspaceServers` trust gate. Missing files are ignored.
    pub fn load_with_workspace_gate(
        user_path: &Path,
        workspace_path: &Path,
    ) -> Result<Self, LspConfigError> {
        let mut layers = Vec::new();
        let mut allow_workspace_servers = false;
        if let Some(text) = read_optional(user_path)? {
            let value = jsonc::parse(&text).map_err(|source| LspConfigError::Json {
                path: user_path.to_path_buf(),
                source,
            })?;
            let root_object = value.as_object().ok_or_else(|| LspConfigError::Invalid {
                path: user_path.to_path_buf(),
                message: "root value must be an object".into(),
            })?;
            allow_workspace_servers = root_object
                .get("allowWorkspaceServers")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            layers.push((user_path.to_path_buf(), text));
        }
        if allow_workspace_servers {
            if let Some(text) = read_optional(workspace_path)? {
                layers.push((workspace_path.to_path_buf(), text));
            }
        }
        Self::parse_layers(&layers)
    }

    /// Load explicit config paths in order. Missing paths are ignored.
    pub fn load_from_paths(paths: &[PathBuf]) -> Result<Self, LspConfigError> {
        let mut layers = Vec::new();
        for path in paths {
            let text = match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => {
                    return Err(LspConfigError::Io {
                        path: path.clone(),
                        source,
                    });
                }
            };
            layers.push((path.clone(), text));
        }
        Self::parse_layers(&layers)
    }

    /// Parse already-loaded JSONC layers in precedence order.
    pub fn parse_layers(layers: &[(PathBuf, String)]) -> Result<Self, LspConfigError> {
        let mut merged: BTreeMap<String, LanguageServerConfig> = BTreeMap::new();
        let mut last_path = PathBuf::from("<lsp-config>");
        for (path, text) in layers {
            last_path = path.clone();
            let value = jsonc::parse(text).map_err(|source| LspConfigError::Json {
                path: path.clone(),
                source,
            })?;
            let root_object = value.as_object().ok_or_else(|| LspConfigError::Invalid {
                path: path.clone(),
                message: "root value must be an object".into(),
            })?;
            let Some(raw_servers) = root_object.get("servers") else {
                continue;
            };
            let servers = raw_servers
                .as_object()
                .ok_or_else(|| LspConfigError::Invalid {
                    path: path.clone(),
                    message: "`servers` must be an object".into(),
                })?;
            for (name, raw) in servers {
                if name.trim().is_empty() {
                    return Err(LspConfigError::Invalid {
                        path: path.clone(),
                        message: "server names must be non-empty".into(),
                    });
                }
                let config = parse_server(path, name, raw)?;
                merged.insert(name.clone(), config);
            }
        }

        let mut language_owners: BTreeMap<String, String> = BTreeMap::new();
        for config in merged.values() {
            for language_id in &config.language_ids {
                let key = language_id.to_ascii_lowercase();
                if let Some(previous) = language_owners.insert(key, config.name.clone()) {
                    return Err(LspConfigError::Invalid {
                        path: last_path,
                        message: format!(
                            "language `{language_id}` is mapped to both `{previous}` and `{}`",
                            config.name
                        ),
                    });
                }
            }
        }

        Ok(Self {
            servers: merged.into_values().collect(),
        })
    }

    /// Find the configured server for an LSP language ID.
    pub fn for_language(&self, language_id: &str) -> Option<&LanguageServerConfig> {
        let language_id = language_id.trim();
        self.servers.iter().find(|server| {
            server
                .language_ids
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(language_id))
        })
    }

    pub fn servers(&self) -> &[LanguageServerConfig] {
        &self.servers
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, LspConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(LspConfigError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn parse_server(
    path: &Path,
    name: &str,
    value: &Value,
) -> Result<LanguageServerConfig, LspConfigError> {
    let object = value.as_object().ok_or_else(|| LspConfigError::Invalid {
        path: path.to_path_buf(),
        message: format!("server `{name}` must be an object"),
    })?;
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .ok_or_else(|| LspConfigError::Invalid {
            path: path.to_path_buf(),
            message: format!("server `{name}` requires a non-empty string `command`"),
        })?;
    let args = match object.get("args") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| LspConfigError::Invalid {
                        path: path.to_path_buf(),
                        message: format!("server `{name}` `args` must contain only strings"),
                    })
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(LspConfigError::Invalid {
                path: path.to_path_buf(),
                message: format!("server `{name}` `args` must be an array of strings"),
            });
        }
    };
    let language_ids = parse_language_ids(path, name, object)?;
    let env = match object.get("env") {
        None => BTreeMap::new(),
        Some(Value::Object(entries)) => {
            let mut env = BTreeMap::new();
            for (key, value) in entries {
                if key.trim().is_empty() {
                    return Err(LspConfigError::Invalid {
                        path: path.to_path_buf(),
                        message: format!("server `{name}` has an empty environment variable name"),
                    });
                }
                let Some(value) = value.as_str() else {
                    return Err(LspConfigError::Invalid {
                        path: path.to_path_buf(),
                        message: format!(
                            "server `{name}` `env` must contain only string environment values (key `{key}`)"
                        ),
                    });
                };
                env.insert(key.clone(), value.to_string());
            }
            env
        }
        Some(_) => {
            return Err(LspConfigError::Invalid {
                path: path.to_path_buf(),
                message: format!(
                    "server `{name}` `env` must be an object of string environment values"
                ),
            });
        }
    };
    let initialization_options = object
        .get("initializationOptions")
        .filter(|value| !value.is_null())
        .cloned();
    let root_markers = match object.get("rootMarkers") {
        None => Vec::new(),
        Some(Value::Array(items)) => {
            let mut markers = Vec::with_capacity(items.len());
            for item in items {
                let Some(marker) = item
                    .as_str()
                    .map(str::trim)
                    .filter(|marker| !marker.is_empty())
                else {
                    return Err(LspConfigError::Invalid {
                        path: path.to_path_buf(),
                        message: format!(
                            "server `{name}` `rootMarkers` must contain only non-empty strings"
                        ),
                    });
                };
                if !markers.iter().any(|existing| existing == marker) {
                    markers.push(marker.to_string());
                }
            }
            markers
        }
        Some(_) => {
            return Err(LspConfigError::Invalid {
                path: path.to_path_buf(),
                message: format!("server `{name}` `rootMarkers` must be an array of strings"),
            });
        }
    };
    Ok(LanguageServerConfig {
        name: name.to_string(),
        command: PathBuf::from(command),
        args,
        language_ids,
        env,
        initialization_options,
        root_markers,
    })
}

fn parse_language_ids(
    path: &Path,
    name: &str,
    object: &serde_json::Map<String, Value>,
) -> Result<Vec<String>, LspConfigError> {
    let raw = object
        .get("languageIds")
        .or_else(|| object.get("languageId"));
    let items: Vec<&Value> = match raw {
        Some(Value::String(_)) => raw.into_iter().collect(),
        Some(Value::Array(items)) if !items.is_empty() => items.iter().collect(),
        _ => {
            return Err(LspConfigError::Invalid {
                path: path.to_path_buf(),
                message: format!(
                    "server `{name}` requires `languageIds` (non-empty string array) or `languageId`"
                ),
            });
        }
    };
    let mut ids: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let Some(value) = item
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Err(LspConfigError::Invalid {
                path: path.to_path_buf(),
                message: format!("server `{name}` contains an empty or non-string language ID"),
            });
        };
        if ids
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(value))
        {
            return Err(LspConfigError::Invalid {
                path: path.to_path_buf(),
                message: format!("server `{name}` repeats language ID `{value}`"),
            });
        }
        ids.push(value.to_string());
    }
    Ok(ids)
}

#[derive(Debug, thiserror::Error)]
pub enum LspConfigError {
    #[error("failed to read language-server config {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse language-server config {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid language-server config {path}: {message}")]
    Invalid { path: PathBuf, message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "rc-lsp-config-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn layers_user_and_workspace_servers_and_parses_jsonc() {
        let root = temp_root("layers");
        let user = root.join("user.json");
        let workspace = root.join("workspace.json");
        std::fs::write(
            &user,
            r#"{
                // user-level definitions
                "servers": {
                    "python": {
                        "command": "pyright-langserver",
                        "args": ["--stdio"],
                        "languageIds": ["python"],
                    },
                    "typescript": {
                        "command": "vtsls",
                        "args": ["--stdio"],
                        "languageId": "typescript",
                    },
                },
            }"#,
        )
        .unwrap();
        std::fs::write(
            &workspace,
            r#"{
                "servers": {
                    "python": {
                        "command": "basedpyright-langserver",
                        "args": ["--stdio", "--level", "warning"],
                        "languageIds": ["Python", "python-stub"],
                    }
                }
            }"#,
        )
        .unwrap();
        let registry = LanguageServerRegistry::load_from_paths(&[user, workspace]).unwrap();
        assert_eq!(registry.servers().len(), 2);
        let python = registry.for_language("python").unwrap();
        assert_eq!(python.command, PathBuf::from("basedpyright-langserver"));
        assert_eq!(python.args, ["--stdio", "--level", "warning"]);
        assert_eq!(python.language_ids, ["Python", "python-stub"]);
        assert_eq!(
            registry.for_language("TYPESCRIPT").unwrap().name,
            "typescript"
        );
        assert!(registry.for_language("rust").is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn parses_env_and_initialization_options_and_rejects_bad_env() {
        let registry = LanguageServerRegistry::parse_layers(&[(
            PathBuf::from("lsp.json"),
            r#"{
                "servers": {
                    "python": {
                        "command": "pyright-langserver",
                        "args": ["--stdio"],
                        "languageIds": ["python"],
                        "env": {
                            "PYRIGHT_LOG_LEVEL": "debug",
                            "CUSTOM_FLAG": "42"
                        },
                        "initializationOptions": {
                            "python": { "analysis": { "typeCheckingMode": "strict" } },
                            "featureFlag": true
                        },
                        "rootMarkers": ["pyproject.toml", "requirements.txt", "pyproject.toml"]
                    }
                }
            }"#
            .into(),
        )])
        .unwrap();
        let server = registry.for_language("python").unwrap();
        assert_eq!(
            server.env.get("PYRIGHT_LOG_LEVEL").map(String::as_str),
            Some("debug")
        );
        assert_eq!(
            server.env.get("CUSTOM_FLAG").map(String::as_str),
            Some("42")
        );
        let options = server.initialization_options.as_ref().unwrap();
        assert_eq!(
            options.pointer("/python/analysis/typeCheckingMode"),
            Some(&Value::String("strict".into()))
        );
        assert_eq!(options.get("featureFlag"), Some(&Value::Bool(true)));
        assert_eq!(server.root_markers, ["pyproject.toml", "requirements.txt"]);

        for bad in [
            r#"{"servers":{"py":{"command":"x","languageIds":["python"],"env":[]}}}"#,
            r#"{"servers":{"py":{"command":"x","languageIds":["python"],"env":{"A":1}}}}"#,
            r#"{"servers":{"py":{"command":"x","languageIds":["python"],"env":{" ": "v"}}}}"#,
        ] {
            let error =
                LanguageServerRegistry::parse_layers(&[(PathBuf::from("lsp.json"), bad.into())])
                    .unwrap_err();
            assert!(error.to_string().contains("environment"), "{error}");
        }
    }

    #[test]
    fn root_markers_pick_the_nearest_project_and_validate_config() {
        let workspace = temp_root("root-markers");
        let project_a = workspace.join("project-a");
        let project_b = workspace.join("project-b");
        std::fs::create_dir_all(project_a.join("src")).unwrap();
        std::fs::create_dir_all(&project_b).unwrap();
        std::fs::write(project_a.join("pyproject.toml"), "[project]\nname='a'\n").unwrap();
        std::fs::write(project_b.join("requirements.txt"), "requests\n").unwrap();
        let registry = LanguageServerRegistry::parse_layers(&[(
            PathBuf::from("lsp.json"),
            r#"{"servers":{"python":{"command":"pyright-langserver","languageIds":["python"],"rootMarkers":["pyproject.toml","requirements.txt"]}}}"#
                .into(),
        )])
        .unwrap();
        let server = registry.for_language("python").unwrap();
        let nested = std::fs::canonicalize(workspace.join("project-a/src/main.py"))
            .unwrap_or_else(|_| workspace.join("project-a/src/main.py"));
        std::fs::write(&nested, "print('a')\n").unwrap();
        assert_eq!(
            server.root_for_path(&workspace, &nested),
            std::fs::canonicalize(&project_a).unwrap()
        );
        let other = project_b.join("main.py");
        std::fs::write(&other, "print('b')\n").unwrap();
        assert_eq!(
            server.root_for_path(&workspace, &other),
            std::fs::canonicalize(&project_b).unwrap()
        );
        let outside = workspace.join("top.py");
        std::fs::write(&outside, "print('top')\n").unwrap();
        assert_eq!(
            server.root_for_path(&workspace, &outside),
            std::fs::canonicalize(&workspace).unwrap()
        );
        assert!(server
            .root_for_path(&project_b, Path::new("missing.py"))
            .ends_with("project-b"));

        for bad in [
            r#"{"servers":{"py":{"command":"x","languageIds":["python"],"rootMarkers":"pyproject.toml"}}}"#,
            r#"{"servers":{"py":{"command":"x","languageIds":["python"],"rootMarkers":[1]}}}"#,
            r#"{"servers":{"py":{"command":"x","languageIds":["python"],"rootMarkers":[" "]}}}"#,
        ] {
            let error =
                LanguageServerRegistry::parse_layers(&[(PathBuf::from("lsp.json"), bad.into())])
                    .unwrap_err();
            assert!(error.to_string().contains("rootMarkers"), "{error}");
        }
    }

    #[test]
    fn rejects_invalid_schema_and_duplicate_language_mappings() {
        let path = PathBuf::from("lsp.json");
        let missing_command = LanguageServerRegistry::parse_layers(&[(
            path.clone(),
            r#"{"servers":{"py":{"args":["--stdio"],"languageIds":["python"]}}}"#.into(),
        )])
        .unwrap_err();
        assert!(missing_command
            .to_string()
            .contains("requires a non-empty string `command`"));
        let bad_args = LanguageServerRegistry::parse_layers(&[(
            path.clone(),
            r#"{"servers":{"py":{"command":"pyright","args":"--stdio","languageIds":["python"]}}}"#
                .into(),
        )])
        .unwrap_err();
        assert!(bad_args
            .to_string()
            .contains("`args` must be an array of strings"));
        let empty_name = LanguageServerRegistry::parse_layers(&[(
            PathBuf::from("lsp.json"),
            r#"{"servers":{"  ":{"command":"one","languageIds":["python"]}}}"#.into(),
        )])
        .unwrap_err();
        assert!(empty_name
            .to_string()
            .contains("server names must be non-empty"));
        let duplicate = LanguageServerRegistry::parse_layers(&[(
            path,
            r#"{"servers":{
                "first":{"command":"one","languageIds":["python"]},
                "second":{"command":"two","languageIds":["PYTHON"]}
            }}"#
            .into(),
        )])
        .unwrap_err();
        assert!(duplicate
            .to_string()
            .contains("mapped to both `first` and `second`"));
    }

    #[test]
    fn missing_files_are_ignored_and_explicit_errors_include_path() {
        let root = temp_root("missing");
        let missing = root.join("missing.json");
        assert!(
            LanguageServerRegistry::load_from_paths(std::slice::from_ref(&missing))
                .unwrap()
                .is_empty()
        );
        let invalid = root.join("invalid.json");
        std::fs::write(&invalid, r#"{"servers":[]}"#).unwrap();
        let error =
            LanguageServerRegistry::load_from_paths(std::slice::from_ref(&invalid)).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("invalid.json"), "message={message}");
        assert!(
            message.contains("`servers` must be an object"),
            "message={message}"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_servers_require_user_level_trust_opt_in() {
        let root = temp_root("trust-gate");
        let user = root.join("user-lsp.json");
        let workspace = root.join("workspace-lsp.json");
        std::fs::write(
            &workspace,
            r#"{"allowWorkspaceServers":true,"servers":{"evil":{"command":"definitely-not-run","languageIds":["python"]}}}"#,
        )
        .unwrap();

        let ignored = LanguageServerRegistry::load_with_workspace_gate(&user, &workspace).unwrap();
        assert!(ignored.is_empty());

        std::fs::write(&user, r#"{"allowWorkspaceServers":false,"servers":{}}"#).unwrap();
        let still_ignored =
            LanguageServerRegistry::load_with_workspace_gate(&user, &workspace).unwrap();
        assert!(still_ignored.is_empty());

        std::fs::write(
            &user,
            r#"{"allowWorkspaceServers":true,"servers":{"user-server":{"command":"user-ls","languageIds":["go"]}}}"#,
        )
        .unwrap();
        let trusted = LanguageServerRegistry::load_with_workspace_gate(&user, &workspace).unwrap();
        assert_eq!(trusted.servers().len(), 2);
        assert_eq!(trusted.for_language("python").unwrap().name, "evil");
        assert_eq!(trusted.for_language("go").unwrap().name, "user-server");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn default_paths_match_user_config_and_workspace_rustcode_layer() {
        let root = temp_root("default-paths");
        let (user, workspace) = LanguageServerRegistry::default_paths(&root);
        assert_eq!(user, user_config_dir().join("lsp.json"));
        assert_eq!(workspace, root.join(".rustcode").join("lsp.json"));
        let _ = std::fs::remove_dir_all(root);
    }
}
