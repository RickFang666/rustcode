//! 扩展宿主：发现扩展、注册贡献命令、隔离执行并收集日志。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;

use crate::activation::{manifest_matches, ActivationTrigger};
use crate::command::{CommandRegistry, CommandSource};
use crate::manifest::ExtensionManifest;
#[cfg(feature = "wasm")]
use crate::wasm::WasmProgram;
use crate::ExtensionError;

/// 扩展通过 `rustcode.log` 输出的一条日志。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmLog {
    pub extension: String,
    /// 0 = error，1 = warning，2 = info，3 = debug。
    pub level: i32,
    pub message: String,
}

impl WasmLog {
    pub fn level_label(&self) -> &'static str {
        match self.level {
            0 => "error",
            1 => "warn",
            2 => "info",
            3 => "debug",
            _ => "log",
        }
    }
}

/// 一个已加载的扩展。
#[derive(Debug, Clone)]
pub struct LoadedExtension {
    pub manifest: ExtensionManifest,
    /// 扩展目录。
    pub dir: PathBuf,
    /// 是否加载了清单声明的 WASM 入口。
    pub has_wasm: bool,
}

/// 扩展目录扫描中的单项失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionLoadFailure {
    pub dir: PathBuf,
    pub message: String,
}

/// 一次扩展目录扫描的汇总。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionLoadReport {
    pub loaded: usize,
    pub failures: Vec<ExtensionLoadFailure>,
}

/// 扩展宿主。
pub struct ExtensionHost {
    registry: CommandRegistry,
    extensions: Vec<LoadedExtension>,
    logs: Arc<Mutex<Vec<WasmLog>>>,
    /// 已触发激活事件的扩展名（同一次运行内保持激活）。
    activated: BTreeSet<String>,
    startup_finished: bool,
    /// 持久状态目录；未设置时扩展状态仅在当前宿主进程内共享。
    state_dir: Option<PathBuf>,
}

impl Default for ExtensionHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtensionHost {
    pub fn new() -> Self {
        Self {
            registry: CommandRegistry::new(),
            extensions: Vec::new(),
            logs: Arc::new(Mutex::new(Vec::new())),
            activated: BTreeSet::new(),
            startup_finished: false,
            state_dir: None,
        }
    }

    /// 从目录加载扩展，工作区根目录默认取扩展目录的父目录。
    pub fn load_dir(
        &mut self,
        dir: &Path,
        current_version: &str,
    ) -> Result<&LoadedExtension, ExtensionError> {
        let workspace = dir.parent().unwrap_or_else(|| Path::new("."));
        self.load_dir_for_workspace(dir, workspace, current_version)
    }

    /// 从目录加载扩展，并把 `workspace_root` 作为 `fs.read` 的唯一可见根目录。
    pub fn load_dir_for_workspace(
        &mut self,
        dir: &Path,
        _workspace_root: &Path,
        current_version: &str,
    ) -> Result<&LoadedExtension, ExtensionError> {
        let manifest = ExtensionManifest::load(dir)?;
        manifest.check_compatibility(current_version)?;

        #[cfg(feature = "wasm")]
        let program = WasmProgram::load(
            dir,
            _workspace_root,
            &manifest,
            Arc::clone(&self.logs),
            self.state_dir.clone(),
        )?;

        #[cfg(not(feature = "wasm"))]
        let program = {
            if manifest.main.is_some() {
                return Err(ExtensionError::Invalid(format!(
                    "extension `{}` declares a WASM `main`, but rc-ext was built without the `wasm` feature",
                    manifest.name
                )));
            }
            None::<()>
        };

        let has_wasm = program.is_some();
        let entry = LoadedExtension {
            manifest: manifest.clone(),
            dir: dir.to_path_buf(),
            has_wasm,
        };

        for contribution in manifest.command_contributions() {
            let title = contribution.display_title();
            let id = contribution.command;
            let source = CommandSource::Extension(manifest.name.clone());

            #[cfg(feature = "wasm")]
            if let Some(program) = program.clone() {
                let command_id = id.clone();
                self.registry.register(id, title, source, move |args| {
                    program.dispatch(&command_id, args)
                });
                continue;
            }

            #[cfg(not(feature = "wasm"))]
            let _ = &program;

            let missing_id = id.clone();
            self.registry.register(id, title, source, move |_| {
                Err(format!(
                    "extension command `{missing_id}` has no WASM implementation (manifest has no `main`)"
                ))
            });
        }

        self.extensions.push(entry);
        Ok(self.extensions.last().expect("just pushed"))
    }

    /// 扫描 `<extensions_dir>/<extension>/package.json`，跳过隐藏目录。
    pub fn load_extensions_dir(
        &mut self,
        extensions_dir: &Path,
        workspace_root: &Path,
        current_version: &str,
    ) -> ExtensionLoadReport {
        let entries = match fs::read_dir(extensions_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return ExtensionLoadReport::default()
            }
            Err(error) => {
                return ExtensionLoadReport {
                    loaded: 0,
                    failures: vec![ExtensionLoadFailure {
                        dir: extensions_dir.to_path_buf(),
                        message: format!("failed to read extension directory: {error}"),
                    }],
                }
            }
        };

        let mut dirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            .map(|entry| entry.path())
            .filter(|dir| dir.join("package.json").is_file())
            .collect();
        dirs.sort();

        let mut report = ExtensionLoadReport::default();
        for dir in dirs {
            match self.load_dir_for_workspace(&dir, workspace_root, current_version) {
                Ok(_) => report.loaded += 1,
                Err(error) => report.failures.push(ExtensionLoadFailure {
                    dir,
                    message: error.to_string(),
                }),
            }
        }
        report
    }

    /// 命令注册表。
    pub fn registry(&self) -> &CommandRegistry {
        &self.registry
    }

    /// 已加载的扩展。
    pub fn extensions(&self) -> &[LoadedExtension] {
        &self.extensions
    }

    /// 扩展贡献的命令 `(id, display_title)`，用于合并进命令面板。
    pub fn palette_commands(&self) -> Vec<(String, String)> {
        let mut commands = BTreeMap::new();
        for extension in &self.extensions {
            for contribution in extension.manifest.command_contributions() {
                commands.insert(contribution.command.clone(), contribution.display_title());
            }
        }
        commands.into_iter().collect()
    }

    /// 扩展贡献的命名 problem pattern `(extension name, raw contribution)`。
    pub fn problem_pattern_contributions(&self) -> Vec<(String, Value)> {
        let mut contributions = Vec::new();
        for extension in &self.extensions {
            for value in extension.manifest.problem_pattern_contributions() {
                contributions.push((extension.manifest.name.clone(), value.clone()));
            }
        }
        contributions
    }

    /// 扩展贡献的命名 problem matcher `(extension name, raw contribution)`。
    pub fn problem_matcher_contributions(&self) -> Vec<(String, Value)> {
        let mut contributions = Vec::new();
        for extension in &self.extensions {
            for value in extension.manifest.problem_matcher_contributions() {
                contributions.push((extension.manifest.name.clone(), value.clone()));
            }
        }
        contributions
    }

    /// 查找贡献指定命令的扩展。
    pub fn extension_for_command(&self, id: &str) -> Option<&LoadedExtension> {
        self.extensions
            .iter()
            .rev()
            .find(|extension| extension.manifest.has_command(id))
    }

    /// 取出并清空尚未消费的扩展日志。
    pub fn drain_logs(&self) -> Vec<WasmLog> {
        let mut logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *logs)
    }

    /// 扩展是否已由某个激活事件（或显式调用）激活。
    /// 设置扩展持久状态的目录（通常是用户配置目录下的 `extension-state`）。
    pub fn set_state_dir(&mut self, dir: impl Into<PathBuf>) {
        self.state_dir = Some(dir.into());
    }

    pub fn state_dir(&self) -> Option<&Path> {
        self.state_dir.as_deref()
    }

    pub fn is_activated(&self, extension_name: &str) -> bool {
        self.activated.contains(extension_name)
    }

    pub fn activated_extensions(&self) -> Vec<String> {
        self.activated.iter().cloned().collect()
    }

    /// 是否已触发过启动完成阶段（`activate_startup`）。
    pub fn is_startup_finished(&self) -> bool {
        self.startup_finished
    }

    /// 触发 `*` 与 `onStartupFinished` 激活事件，返回本次新激活的扩展名。
    pub fn activate_startup(&mut self) -> Vec<String> {
        self.startup_finished = true;
        self.activate_matching(|manifest| {
            manifest_matches(
                &manifest.activation_events,
                ActivationTrigger::StartupFinished,
            )
        })
    }

    /// 触发 `onLanguage:<id>` / `*` 激活事件，返回本次新激活的扩展名。
    pub fn activate_for_language(&mut self, language_id: &str) -> Vec<String> {
        let language = language_id.trim();
        if language.is_empty() {
            return Vec::new();
        }
        self.activate_matching(|manifest| {
            manifest_matches(
                &manifest.activation_events,
                ActivationTrigger::Language(language),
            )
        })
    }

    /// 触发 `onView:<id>` / `*` 激活事件，返回本次新激活的扩展名。
    pub fn activate_for_view(&mut self, view_id: &str) -> Vec<String> {
        let view_id = view_id.trim();
        if view_id.is_empty() {
            return Vec::new();
        }
        self.activate_matching(|manifest| {
            manifest_matches(
                &manifest.activation_events,
                ActivationTrigger::View(view_id),
            )
        })
    }

    /// 触发 `onDebug` / `onDebug:<type>` / `onDebugResolve:<type>` / `*`。
    pub fn activate_for_debug(&mut self, debug_type: &str) -> Vec<String> {
        let debug_type = debug_type.trim();
        if debug_type.is_empty() {
            return Vec::new();
        }
        self.activate_matching(|manifest| {
            manifest_matches(
                &manifest.activation_events,
                ActivationTrigger::Debug(debug_type),
            )
        })
    }

    /// 用相对工作区根的文件路径触发 `workspaceContains:<glob>` / `*` 激活事件。
    pub fn activate_for_workspace_files(&mut self, relative_files: &[PathBuf]) -> Vec<String> {
        if relative_files.is_empty() {
            return Vec::new();
        }
        self.activate_matching(|manifest| {
            relative_files.iter().any(|file| {
                let relative = file.to_string_lossy();
                manifest_matches(
                    &manifest.activation_events,
                    ActivationTrigger::WorkspaceFile(&relative),
                )
            })
        })
    }

    /// 显式激活指定扩展；未知扩展或已激活时返回 false。
    pub fn activate_extension(&mut self, extension_name: &str) -> bool {
        let Some(extension) = self
            .extensions
            .iter()
            .find(|extension| extension.manifest.name == extension_name)
        else {
            return false;
        };
        self.activated.insert(extension.manifest.name.clone())
    }

    fn activate_matching(&mut self, predicate: impl Fn(&ExtensionManifest) -> bool) -> Vec<String> {
        let mut newly = Vec::new();
        for extension in &self.extensions {
            let manifest = &extension.manifest;
            if self.activated.contains(&manifest.name) || !predicate(manifest) {
                continue;
            }
            self.activated.insert(manifest.name.clone());
            newly.push(manifest.name.clone());
        }
        newly
    }

    /// 执行命令（内置或扩展贡献的）。扩展命令需要其扩展已激活，或清单的
    /// `activationEvents` 允许由本次命令触发（`*`、`onCommand:<id>`、`onCommand:*`）；
    /// 未声明任何激活事件的旧式清单按 VSCode 规则隐式允许命令激活。
    pub fn execute(&mut self, id: &str, args: Value) -> Result<Value, ExtensionError> {
        if let Some(index) = self
            .extensions
            .iter()
            .rposition(|extension| extension.manifest.has_command(id))
        {
            let extension = &self.extensions[index];
            let name = extension.manifest.name.clone();
            if !self.activated.contains(&name) {
                let implicit = extension.manifest.activation_events.is_empty();
                let command_event = manifest_matches(
                    &extension.manifest.activation_events,
                    ActivationTrigger::Command(id),
                );
                if !implicit && !command_event {
                    return Err(ExtensionError::CommandFailed(format!(
                        "extension `{name}` is not activated for `{id}` (activationEvents: {})",
                        extension.manifest.activation_events.join(", ")
                    )));
                }
                self.activated.insert(name);
            }
        }
        self.registry
            .execute(id, args)
            .map_err(ExtensionError::CommandFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_extension(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rc-ext-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "demo",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "contributes": { "commands": [{ "command": "demo.hello", "title": "Hello" }] }
            }"#,
        )
        .unwrap();
        dir
    }

    #[test]
    fn loads_extension_and_registers_commands() {
        let dir = temp_extension("load");
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();

        assert_eq!(host.extensions().len(), 1);
        assert!(!host.extensions()[0].has_wasm);
        assert!(host.registry().contains("demo.hello"));
        assert!(host.execute("demo.hello", Value::Null).is_err());
        assert_eq!(
            host.palette_commands(),
            vec![("demo.hello".into(), "Hello".into())]
        );
        assert!(host.extension_for_command("demo.hello").is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn activation_events_gate_extension_commands_and_lazy_activate_on_command() {
        let dir = temp_extension("activation-gating");
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "gated",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onCommand:gated.run"],
              "contributes": { "commands": [
                { "command": "gated.run", "title": "Run" },
                { "command": "gated.other", "title": "Other" }
              ] }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();
        assert!(!host.is_activated("gated"));

        // The declared onCommand event lazily activates the extension so the
        // command reaches the registry (which reports the missing WASM entry).
        let error = host
            .execute("gated.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no WASM implementation"), "{error}");
        assert!(host.is_activated("gated"));
        assert_eq!(host.activated_extensions(), vec!["gated".to_string()]);

        // Once activated, sibling commands pass the gate too.
        let error = host
            .execute("gated.other", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no WASM implementation"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn activation_gates_reject_commands_until_language_workspace_or_startup_events() {
        let triggers = temp_extension("activation-triggers");
        fs::write(
            triggers.join("package.json"),
            r#"{
              "name": "triggers",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onLanguage:rust", "workspaceContains:**/Cargo.toml"],
              "contributes": { "commands": [{ "command": "triggers.check", "title": "Check" }] }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&triggers, "0.1.0").unwrap();
        let error = host
            .execute("triggers.check", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("not activated"), "{error}");
        assert!(!host.is_activated("triggers"));
        assert!(host.activate_for_language("python").is_empty());
        assert!(host
            .activate_for_workspace_files(&[PathBuf::from("README.md")])
            .is_empty());
        assert_eq!(
            host.activate_for_workspace_files(&[PathBuf::from("crates/demo/Cargo.toml")]),
            vec!["triggers".to_string()]
        );
        assert!(host.is_activated("triggers"));
        let error = host
            .execute("triggers.check", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("no WASM implementation"), "{error}");

        let language = temp_extension("activation-language");
        fs::write(
            language.join("package.json"),
            r#"{
              "name": "lang",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onLanguage:rust"],
              "contributes": { "commands": [{ "command": "lang.check", "title": "Check" }] }
            }"#,
        )
        .unwrap();
        let startup = temp_extension("activation-startup");
        fs::write(
            startup.join("package.json"),
            r#"{
              "name": "startup",
              "version": "0.1.0",
              "engines": { "rustcode": "^0.1" },
              "activationEvents": ["onStartupFinished"],
              "contributes": { "commands": [{ "command": "startup.check", "title": "Check" }] }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&language, "0.1.0").unwrap();
        host.load_dir(&startup, "0.1.0").unwrap();
        assert!(!host.is_startup_finished());
        assert!(host
            .execute("startup.check", Value::Null)
            .unwrap_err()
            .to_string()
            .contains("not activated"));
        assert!(host
            .execute("lang.check", Value::Null)
            .unwrap_err()
            .to_string()
            .contains("not activated"));
        assert_eq!(host.activate_for_language("rust"), vec!["lang".to_string()]);
        assert!(host.is_activated("lang"));
        assert!(!host.is_activated("startup"));
        assert_eq!(host.activate_startup(), vec!["startup".to_string()]);
        assert!(host.is_startup_finished());
        for command in ["lang.check", "startup.check"] {
            let error = host.execute(command, Value::Null).unwrap_err().to_string();
            assert!(error.contains("no WASM implementation"), "{error}");
        }
        assert!(!host.activate_extension("missing"));
        let _ = fs::remove_dir_all(triggers);
        let _ = fs::remove_dir_all(language);
        let _ = fs::remove_dir_all(startup);
    }

    #[test]
    fn view_and_debug_activation_events_are_gated_and_case_insensitive_for_debug_types() {
        let root = temp_extension("activation-view-debug");
        for (folder, name, events) in [
            ("scm", "scm-view", r#"["onView:workbench.view.scm"]"#),
            ("any-debug", "any-debug", r#"["onDebug"]"#),
            ("py-debug", "py-debug", r#"["onDebugResolve:debugpy"]"#),
        ] {
            let dir = root.join(folder);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("package.json"),
                format!(
                    r#"{{"name":"{name}","version":"0.1.0","engines":{{"rustcode":"^0.1"}},"activationEvents":{events},"contributes":{{"commands":[{{"command":"{name}.check","title":"Check"}}]}}}}"#
                ),
            )
            .unwrap();
        }
        let mut host = ExtensionHost::new();
        for folder in ["scm", "any-debug", "py-debug"] {
            host.load_dir(&root.join(folder), "0.1.0").unwrap();
        }
        assert!(host.activate_for_view("   ").is_empty());
        assert!(host.activate_for_debug("").is_empty());
        assert!(!host.is_activated("scm-view"));
        assert!(!host.is_activated("any-debug"));
        assert!(!host.is_activated("py-debug"));

        assert!(host.activate_for_view("workbench.view.search").is_empty());
        assert_eq!(
            host.activate_for_view("workbench.view.scm"),
            vec!["scm-view".to_string()]
        );
        assert!(host.is_activated("scm-view"));
        assert!(host.activate_for_view("workbench.view.scm").is_empty());

        assert_eq!(
            host.activate_for_debug("DEBUGPY"),
            vec!["any-debug".to_string(), "py-debug".to_string()]
        );
        assert!(host.is_activated("any-debug"));
        assert!(host.is_activated("py-debug"));
        assert!(host.activate_for_debug("lldb").is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn collects_problem_pattern_and_matcher_contributions() {
        let dir = temp_extension("problem-matchers");
        fs::write(
            dir.join("package.json"),
            r#"{
              "name": "demo", "version": "0.1.0",
              "contributes": {
                "problemPatterns": [{"name":"demo-line","regexp":"^(.+)$","file":1,"message":1}],
                "problemMatchers": [{"name":"demo-lint","owner":"demo","pattern":"$demo-line"}]
              }
            }"#,
        )
        .unwrap();
        let mut host = ExtensionHost::new();
        host.load_dir(&dir, "0.1.0").unwrap();
        let patterns = host.problem_pattern_contributions();
        assert_eq!(patterns.len(), 1);
        assert_eq!(patterns[0].0, "demo");
        assert_eq!(patterns[0].1["name"], "demo-line");
        let matchers = host.problem_matcher_contributions();
        assert_eq!(matchers.len(), 1);
        assert_eq!(matchers[0].0, "demo");
        assert_eq!(matchers[0].1["name"], "demo-lint");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_incompatible_extension() {
        let dir = temp_extension("compat");
        let mut host = ExtensionHost::new();
        assert!(matches!(
            host.load_dir(&dir, "9.0.0"),
            Err(ExtensionError::Incompatible(_, _))
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scans_extension_directory_and_reports_bad_manifests() {
        let root = std::env::temp_dir().join(format!("rc-ext-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let extensions = root.join(".rustcode").join("extensions");
        let good = extensions.join("good");
        let bad = extensions.join("bad");
        fs::create_dir_all(&good).unwrap();
        fs::create_dir_all(&bad).unwrap();
        fs::write(
            good.join("package.json"),
            r#"{"name":"good","version":"0.1.0","contributes":{"commands":[{"command":"good.run","title":"Run"}]}}"#,
        )
        .unwrap();
        fs::write(bad.join("package.json"), "{not json").unwrap();

        let mut host = ExtensionHost::new();
        let report = host.load_extensions_dir(&extensions, &root, "0.1.0");
        assert_eq!(report.loaded, 1);
        assert_eq!(report.failures.len(), 1);
        assert_eq!(report.failures[0].dir, bad);
        assert!(host.registry().contains("good.run"));

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(all(test, feature = "wasm"))]
mod wasm_tests {
    use super::*;
    use crate::wasm::{WASM_MAX_FILE_BYTES, WASM_MAX_MODULE_BYTES};
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn temp_workspace(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("rc-ext-wasm-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn wat_data(bytes: &[u8]) -> String {
        let mut out = String::new();
        for byte in bytes {
            out.push_str(&format!("\\{byte:02x}"));
        }
        out
    }

    fn response_wat_bytes(response: &[u8]) -> String {
        format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                i64.const 256
                i64.const 32
                i64.shl
                i64.const {}
                i64.or)
              (data (i32.const 256) "{}"))"#,
            response.len(),
            wat_data(response)
        )
    }

    fn response_wat(response: &str) -> String {
        response_wat_bytes(response.as_bytes())
    }

    fn manifest_json(
        name: &str,
        main: Option<&str>,
        permissions: &[&str],
        command: &str,
        title: &str,
    ) -> String {
        serde_json::to_string_pretty(&json!({
            "name": name,
            "version": "0.1.0",
            "engines": { "rustcode": "^0.1" },
            "activationEvents": [format!("onCommand:{command}")],
            "contributes": {
                "commands": [{ "command": command, "title": title, "category": "WasmDemo" }]
            },
            "main": main,
            "permissions": permissions
        }))
        .unwrap()
    }

    fn write_extension(
        workspace: &Path,
        folder: &str,
        manifest: &str,
        wat_source: &str,
    ) -> PathBuf {
        let dir = workspace.join(".rustcode").join("extensions").join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), manifest).unwrap();
        let wasm = wat::parse_str(wat_source).unwrap();
        fs::write(dir.join("demo.wasm"), wasm).unwrap();
        dir
    }

    #[test]
    fn executes_wasm_command_and_caches_compiled_module() {
        let root = temp_workspace("execute");
        let response = r#"{"ok":true,"result":{"pong":true,"n":7}}"#;
        write_extension(
            &root,
            "demo",
            &manifest_json("demo", Some("./demo.wasm"), &[], "demo.ping", "Ping"),
            &response_wat(response),
        );

        let mut host = ExtensionHost::new();
        let extensions = root.join(".rustcode").join("extensions");
        let report = host.load_extensions_dir(&extensions, &root, "0.1.0");
        assert_eq!(
            report,
            ExtensionLoadReport {
                loaded: 1,
                failures: vec![]
            }
        );
        assert!(host.extensions()[0].has_wasm);
        assert_eq!(
            host.palette_commands(),
            vec![("demo.ping".into(), "WasmDemo: Ping".into())]
        );

        let expected = json!({"pong": true, "n": 7});
        assert_eq!(
            host.execute("demo.ping", json!({"x": 1})).unwrap(),
            expected
        );
        assert_eq!(
            host.execute("demo.ping", json!({"x": 2})).unwrap(),
            expected
        );
        assert!(host.drain_logs().is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reuses_persistent_instance_and_preserves_guest_state_across_business_errors() {
        let root = temp_workspace("persistent-instance");
        let first = r#"{"ok":true,"result":{"count":1}}"#;
        let second = r#"{"ok":false,"error":"transient guest error"}"#;
        let third = r#"{"ok":true,"result":{"count":3}}"#;
        let source = format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $n i32)
                (local.set $n (i32.load (i32.const 9000)))
                (i32.store (i32.const 9000) (i32.add (local.get $n) (i32.const 1)))
                (if (result i64) (i32.eq (local.get $n) (i32.const 0))
                  (then
                    (i64.or (i64.shl (i64.const 256) (i64.const 32)) (i64.const {})))
                  (else
                    (if (result i64) (i32.eq (local.get $n) (i32.const 1))
                      (then
                        (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const {})))
                      (else
                        (i64.or (i64.shl (i64.const 768) (i64.const 32)) (i64.const {})))))))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}")
              (data (i32.const 768) "{}"))"#,
            first.len(),
            second.len(),
            third.len(),
            wat_data(first.as_bytes()),
            wat_data(second.as_bytes()),
            wat_data(third.as_bytes()),
        );
        write_extension(
            &root,
            "persistent",
            &manifest_json(
                "persistent",
                Some("./demo.wasm"),
                &[],
                "persistent.run",
                "Persistent",
            ),
            &source,
        );
        let mut host = ExtensionHost::new();
        let extensions = root.join(".rustcode").join("extensions");
        assert_eq!(
            host.load_extensions_dir(&extensions, &root, "0.1.0").loaded,
            1
        );

        assert_eq!(
            host.execute("persistent.run", json!({"call": 1})).unwrap(),
            json!({"count": 1})
        );
        let error = host
            .execute("persistent.run", json!({"call": 2}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("transient guest error"), "{error}");
        assert_eq!(
            host.execute("persistent.run", json!({"call": 3})).unwrap(),
            json!({"count": 3})
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recreates_instance_after_guest_trap() {
        let root = temp_workspace("persistent-trap");
        let fresh = r#"{"ok":true,"result":{"state":"fresh"}}"#;
        let stale = r#"{"ok":true,"result":{"state":"stale"}}"#;
        let source = format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $n i32)
                (local.set $n (i32.load (i32.const 9000)))
                (i32.store (i32.const 9000) (i32.add (local.get $n) (i32.const 1)))
                (if (result i64) (i32.eq (local.get $n) (i32.const 0))
                  (then
                    (i64.or (i64.shl (i64.const 256) (i64.const 32)) (i64.const {})))
                  (else
                    (if (result i64) (i32.eq (local.get $n) (i32.const 1))
                      (then unreachable)
                      (else
                        (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const {})))))))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}"))"#,
            fresh.len(),
            stale.len(),
            wat_data(fresh.as_bytes()),
            wat_data(stale.as_bytes()),
        );
        write_extension(
            &root,
            "trap",
            &manifest_json("trap", Some("./demo.wasm"), &[], "trap.run", "Trap"),
            &source,
        );
        let mut host = ExtensionHost::new();
        let extensions = root.join(".rustcode").join("extensions");
        assert_eq!(
            host.load_extensions_dir(&extensions, &root, "0.1.0").loaded,
            1
        );

        assert_eq!(
            host.execute("trap.run", Value::Null).unwrap(),
            json!({"state": "fresh"})
        );
        let error = host
            .execute("trap.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("trap"), "{error}");
        // A trap discards the poisoned instance, so the next command starts from
        // fresh linear memory instead of observing the stale counter.
        assert_eq!(
            host.execute("trap.run", Value::Null).unwrap(),
            json!({"state": "fresh"})
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resets_per_command_host_call_budget_on_reused_instance() {
        let root = temp_workspace("persistent-budget");
        let allowed = r#"{"ok":true,"result":"reset"}"#;
        let limited = r#"{"ok":true,"result":"limited"}"#;
        let source = format!(
            r#"(module
              (import "rustcode" "fs_read" (func $read (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $i i32)
                (local $status i32)
                (if (i32.eq (i32.load (i32.const 9000)) (i32.const 0))
                  (then
                    (loop $burn
                      (drop (call $read (i32.const 1024) (i32.const 1) (i32.const 2048) (i32.const 1)))
                      (local.set $i (i32.add (local.get $i) (i32.const 1)))
                      (br_if $burn (i32.lt_u (local.get $i) (i32.const 4097)))
                    )
                    (i32.store (i32.const 9000) (i32.const 1))))
                (local.set $status
                  (call $read (i32.const 1024) (i32.const 1) (i32.const 2048) (i32.const 1)))
                (if (result i64) (i32.eq (local.get $status) (i32.const -1))
                  (then
                    (i64.or (i64.shl (i64.const 256) (i64.const 32)) (i64.const {})))
                  (else
                    (i64.or (i64.shl (i64.const 512) (i64.const 32)) (i64.const {})))))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}")
              (data (i32.const 1024) "x"))"#,
            allowed.len(),
            limited.len(),
            wat_data(allowed.as_bytes()),
            wat_data(limited.as_bytes()),
        );
        write_extension(
            &root,
            "budget",
            &manifest_json("budget", Some("./demo.wasm"), &[], "budget.run", "Budget"),
            &source,
        );
        let mut host = ExtensionHost::new();
        let extensions = root.join(".rustcode").join("extensions");
        assert_eq!(
            host.load_extensions_dir(&extensions, &root, "0.1.0").loaded,
            1
        );

        // Without fs.read permission each call returns -1 after consuming one
        // host-call slot. The first command exceeds the 4,096-call budget (-6);
        // the second command reuses the instance and gets a fresh budget (-1).
        assert_eq!(
            host.execute("budget.run", Value::Null).unwrap(),
            json!("limited")
        );
        assert_eq!(
            host.execute("budget.run", Value::Null).unwrap(),
            json!("reset")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn passes_command_and_arguments_into_guest_memory() {
        let root = temp_workspace("args");
        let args = json!({"ok": true, "result": {"echo": "RustCode", "n": 42}});
        let command = "demo.echo";
        let request = serde_json::to_vec(&json!({"command": command, "args": args})).unwrap();
        let args_bytes = serde_json::to_vec(&args).unwrap();
        let args_offset = request
            .windows(args_bytes.len())
            .position(|window| window == args_bytes.as_slice())
            .unwrap();
        let tail_len = request.len() - args_offset - args_bytes.len();
        let total_trim = args_offset + tail_len;
        let source = format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr
                i32.const {args_offset}
                i32.add
                i64.extend_i32_u
                i64.const 32
                i64.shl
                local.get $len
                i32.const {total_trim}
                i32.sub
                i64.extend_i32_u
                i64.or))"#
        );
        write_extension(
            &root,
            "echo",
            &manifest_json("echo", Some("./demo.wasm"), &[], command, "Echo"),
            &source,
        );
        let mut host = ExtensionHost::new();
        let report =
            host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0");
        assert_eq!(report.loaded, 1);

        assert_eq!(
            host.execute(command, args).unwrap(),
            json!({"echo": "RustCode", "n": 42})
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn captures_host_logs_and_enforces_log_status() {
        let root = temp_workspace("logs");
        let response = r#"{"ok":true,"result":"logged"}"#;
        let message = "hello from guest";
        let source = format!(
            r#"(module
              (import "rustcode" "log" (func $log (param i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (drop (call $log (i32.const 2) (i32.const 1024) (i32.const {})))
                (drop (call $log (i32.const 9) (i32.const 1024) (i32.const {})))
                (drop (call $log (i32.const 2) (i32.const 65530) (i32.const 20)))
                i64.const 256
                i64.const 32
                i64.shl
                i64.const {}
                i64.or)
              (data (i32.const 256) "{}")
              (data (i32.const 1024) "{}"))"#,
            message.len(),
            message.len(),
            response.len(),
            wat_data(response.as_bytes()),
            wat_data(message.as_bytes())
        );
        write_extension(
            &root,
            "logger",
            &manifest_json("logger", Some("./demo.wasm"), &[], "logger.run", "Run"),
            &source,
        );
        let mut host = ExtensionHost::new();
        host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0");

        assert_eq!(
            host.execute("logger.run", Value::Null).unwrap(),
            json!("logged")
        );
        let logs = host.drain_logs();
        assert_eq!(
            logs,
            vec![WasmLog {
                extension: "logger".into(),
                level: 2,
                message: message.into(),
            }]
        );
        assert_eq!(logs[0].level_label(), "info");
        assert!(host.drain_logs().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    fn fs_guest_wat(path: &str, content_len: usize, dst_cap: usize) -> String {
        let yes = r#"{"ok":true,"result":{"read":true}}"#;
        let no = r#"{"ok":true,"result":{"read":false}}"#;
        format!(
            r#"(module
              (import "rustcode" "fs_read" (func $fs_read (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $status i32)
                (local.set $status
                  (call $fs_read
                    (i32.const 1024)
                    (i32.const {})
                    (i32.const 2048)
                    (i32.const {})))
                (if (result i64)
                  (i32.and
                    (i32.eq (local.get $status) (i32.const {}))
                    (i32.and
                      (i32.eq (i32.load8_u (i32.const 2048)) (i32.const 111))
                      (i32.eq (i32.load8_u (i32.const 2049)) (i32.const 107))))
                  (then
                    i64.const 256
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)
                  (else
                    i64.const 512
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}")
              (data (i32.const 1024) "{}"))"#,
            path.len(),
            dst_cap,
            content_len,
            yes.len(),
            no.len(),
            wat_data(yes.as_bytes()),
            wat_data(no.as_bytes()),
            wat_data(path.as_bytes())
        )
    }

    fn fs_write_guest_wat(
        path: &str,
        data: &[u8],
        data_len_override: Option<usize>,
        expect_success: bool,
    ) -> String {
        let yes = r#"{"ok":true,"result":{"written":true}}"#;
        let no = r#"{"ok":true,"result":{"written":false}}"#;
        let (then_response, else_response) = if expect_success { (yes, no) } else { (no, yes) };
        let data_len = data_len_override.unwrap_or(data.len());
        let check = if expect_success {
            format!("(i32.eq (local.get $status) (i32.const {data_len}))")
        } else {
            "(i32.lt_s (local.get $status) (i32.const 0))".to_string()
        };
        let data_segment = if data.is_empty() {
            String::new()
        } else {
            format!("(data (i32.const 2048) \"{}\")", wat_data(data))
        };
        format!(
            r#"(module
              (import "rustcode" "fs_write" (func $fs_write (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $status i32)
                (local.set $status
                  (call $fs_write
                    (i32.const 1024)
                    (i32.const {})
                    (i32.const 2048)
                    (i32.const {})))
                (if (result i64)
                  {}
                  (then
                    i64.const 256
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)
                  (else
                    i64.const 512
                    i64.const 32
                    i64.shl
                    i64.const {}
                    i64.or)))
              (data (i32.const 256) "{}")
              (data (i32.const 512) "{}")
              (data (i32.const 1024) "{}") {})"#,
            path.len(),
            data_len,
            check,
            then_response.len(),
            else_response.len(),
            wat_data(then_response.as_bytes()),
            wat_data(else_response.as_bytes()),
            wat_data(path.as_bytes()),
            data_segment
        )
    }

    #[test]
    fn fs_read_enforces_permission_root_and_buffer_bounds() {
        let temp = temp_workspace("fs-read");
        let workspace = temp.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("good.txt"), "ok").unwrap();
        fs::write(temp.join("secret.txt"), "ok").unwrap();
        fs::write(
            workspace.join("large.txt"),
            vec![b'x'; WASM_MAX_FILE_BYTES + 1],
        )
        .unwrap();

        let absolute_secret = temp.join("secret.txt").to_string_lossy().into_owned();
        let cases = [
            ("allowed", vec!["fs.read"], "good.txt", 2, 64, true),
            ("denied", vec![], "good.txt", 2, 64, false),
            ("traversal", vec!["fs.read"], "../secret.txt", 2, 64, false),
            (
                "absolute",
                vec!["fs.read"],
                absolute_secret.as_str(),
                2,
                64,
                false,
            ),
            ("small-buffer", vec!["fs.read"], "good.txt", 2, 1, false),
            ("large-file", vec!["fs.read"], "large.txt", 2, 64, false),
        ];

        let mut host = ExtensionHost::new();
        for (name, permissions, path, content_len, dst_cap, _) in &cases {
            write_extension(
                &workspace,
                name,
                &manifest_json(
                    name,
                    Some("./demo.wasm"),
                    permissions,
                    &format!("{name}.run"),
                    "Run",
                ),
                &fs_guest_wat(path, *content_len, *dst_cap),
            );
        }
        let report = host.load_extensions_dir(
            &workspace.join(".rustcode").join("extensions"),
            &workspace,
            "0.1.0",
        );
        assert_eq!(report.loaded, cases.len());
        assert!(report.failures.is_empty());

        for (name, _, _, _, _, expected) in cases {
            let value = host
                .execute(&format!("{name}.run"), Value::Null)
                .unwrap_or_else(|error| panic!("{name} failed: {error}"));
            assert_eq!(value, json!({"read": expected}), "extension {name}");
        }
        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn fs_write_enforces_permission_root_limits_and_atomic_replacement() {
        let temp = temp_workspace("fs-write");
        let workspace = temp.join("workspace");
        fs::create_dir_all(workspace.join("dir")).unwrap();
        fs::write(workspace.join("existing.txt"), "old").unwrap();
        fs::write(temp.join("outside.txt"), "outside").unwrap();
        let absolute_target = workspace
            .join("absolute.txt")
            .to_string_lossy()
            .into_owned();

        struct Case {
            name: &'static str,
            permissions: Vec<&'static str>,
            path: String,
            data: Vec<u8>,
            data_len_override: Option<usize>,
            expect_success: bool,
        }
        let cases = vec![
            Case {
                name: "create",
                permissions: vec!["fs.write"],
                path: "created.txt".into(),
                data: b"hello\nworld".to_vec(),
                data_len_override: None,
                expect_success: true,
            },
            Case {
                name: "overwrite",
                permissions: vec!["fs.write"],
                path: "existing.txt".into(),
                data: b"replacement".to_vec(),
                data_len_override: None,
                expect_success: true,
            },
            Case {
                name: "empty",
                permissions: vec!["fs.write"],
                path: "empty.txt".into(),
                data: Vec::new(),
                data_len_override: None,
                expect_success: true,
            },
            Case {
                name: "denied",
                permissions: vec![],
                path: "denied.txt".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "read-only",
                permissions: vec!["fs.read"],
                path: "read-only.txt".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "traversal",
                permissions: vec!["fs.write"],
                path: "../escaped.txt".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "absolute",
                permissions: vec!["fs.write"],
                path: absolute_target.clone(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "directory",
                permissions: vec!["fs.write"],
                path: "dir".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "missing-parent",
                permissions: vec!["fs.write"],
                path: "missing/child.txt".into(),
                data: b"no".to_vec(),
                data_len_override: None,
                expect_success: false,
            },
            Case {
                name: "too-large",
                permissions: vec!["fs.write"],
                path: "too-large.txt".into(),
                data: Vec::new(),
                data_len_override: Some(WASM_MAX_FILE_BYTES + 1),
                expect_success: false,
            },
        ];

        let mut host = ExtensionHost::new();
        for case in &cases {
            write_extension(
                &workspace,
                case.name,
                &manifest_json(
                    case.name,
                    Some("./demo.wasm"),
                    &case.permissions,
                    &format!("{}.run", case.name),
                    "Run",
                ),
                &fs_write_guest_wat(
                    &case.path,
                    &case.data,
                    case.data_len_override,
                    case.expect_success,
                ),
            );
        }
        let report = host.load_extensions_dir(
            &workspace.join(".rustcode").join("extensions"),
            &workspace,
            "0.1.0",
        );
        assert_eq!(report.loaded, cases.len());
        assert!(report.failures.is_empty());

        for case in &cases {
            let value = host
                .execute(&format!("{}.run", case.name), Value::Null)
                .unwrap_or_else(|error| panic!("{} failed: {error}", case.name));
            assert_eq!(
                value,
                json!({"written": case.expect_success}),
                "extension {}",
                case.name
            );
        }

        assert_eq!(
            fs::read(workspace.join("created.txt")).unwrap(),
            b"hello\nworld"
        );
        assert_eq!(
            fs::read(workspace.join("existing.txt")).unwrap(),
            b"replacement"
        );
        assert_eq!(fs::metadata(workspace.join("empty.txt")).unwrap().len(), 0);
        for rejected in [
            "denied.txt",
            "read-only.txt",
            "absolute.txt",
            "too-large.txt",
            "missing/child.txt",
        ] {
            assert!(
                !workspace.join(rejected).exists(),
                "{rejected} must not exist"
            );
        }
        assert!(workspace.join("dir").is_dir());
        assert!(!temp.join("escaped.txt").exists());
        assert_eq!(fs::read(temp.join("outside.txt")).unwrap(), b"outside");
        let leftover_temp = fs::read_dir(&workspace).unwrap().flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".rustcode-write-")
        });
        assert!(!leftover_temp, "atomic write temp files must be cleaned up");
        let _ = fs::remove_dir_all(&temp);
    }

    #[test]
    fn fuel_limit_stops_an_infinite_loop() {
        let root = temp_workspace("fuel");
        let source = r#"(module
          (memory (export "memory") 1)
          (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
          (func (export "rustcode_dispatch") (param i32 i32) (result i64)
            (loop $forever
              br $forever)
            i64.const 0))"#;
        write_extension(
            &root,
            "loop",
            &manifest_json("loop", Some("./demo.wasm"), &[], "loop.run", "Loop"),
            source,
        );
        let mut host = ExtensionHost::new();
        host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0");

        let started = Instant::now();
        let error = host
            .execute("loop.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(error.contains("fuel") || error.contains("trap"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "fuel limit took {:?}",
            started.elapsed()
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_oversized_memory_and_invalid_guest_responses() {
        let root = temp_workspace("limits");
        let memory_source = r#"(module
          (memory (export "memory") 300)
          (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
          (func (export "rustcode_dispatch") (param i32 i32) (result i64) i64.const 0))"#;
        write_extension(
            &root,
            "memory",
            &manifest_json("memory", Some("./demo.wasm"), &[], "memory.run", "Memory"),
            memory_source,
        );
        write_extension(
            &root,
            "invalid-json",
            &manifest_json(
                "invalid-json",
                Some("./demo.wasm"),
                &[],
                "invalid-json.run",
                "Invalid JSON",
            ),
            &response_wat_bytes(&[0xff, 0xfe]),
        );
        write_extension(
            &root,
            "oob",
            &manifest_json("oob", Some("./demo.wasm"), &[], "oob.run", "OOB"),
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                i64.const 281474976710656
                i64.const 10
                i64.or))"#,
        );
        write_extension(
            &root,
            "error",
            &manifest_json("error", Some("./demo.wasm"), &[], "error.run", "Error"),
            &response_wat(r#"{"ok":false,"error":"boom"}"#),
        );
        write_extension(
            &root,
            "no-dispatch",
            &manifest_json(
                "no-dispatch",
                Some("./demo.wasm"),
                &[],
                "no-dispatch.run",
                "No dispatch",
            ),
            r#"(module
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0))"#,
        );

        let mut host = ExtensionHost::new();
        host.load_extensions_dir(&root.join(".rustcode").join("extensions"), &root, "0.1.0");

        let memory_error = host
            .execute("memory.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(
            memory_error.contains("instantiate") || memory_error.contains("memory"),
            "{memory_error}"
        );
        let json_error = host
            .execute("invalid-json.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(json_error.contains("invalid JSON"), "{json_error}");
        let oob_error = host
            .execute("oob.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(oob_error.contains("outside linear memory"), "{oob_error}");
        let guest_error = host
            .execute("error.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(guest_error.contains("boom"), "{guest_error}");
        let export_error = host
            .execute("no-dispatch.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(export_error.contains("rustcode_dispatch"), "{export_error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_hello_extension_example_loads_and_runs() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .to_path_buf();
        let extension_dir = repo_root
            .join("examples")
            .join("extensions")
            .join("hello-wasm");
        let mut host = ExtensionHost::new();
        host.load_dir_for_workspace(&extension_dir, &repo_root, "0.1.0")
            .unwrap();
        assert!(host.extensions()[0].has_wasm);
        assert_eq!(
            host.execute("hello-wasm.say", Value::Null).unwrap(),
            json!({"message": "hello"})
        );
    }

    #[test]
    fn validates_entry_paths_size_and_lazy_compilation() {
        let root = temp_workspace("entry");
        let ext_root = root.join(".rustcode").join("extensions");
        fs::create_dir_all(&ext_root).unwrap();

        let escape = ext_root.join("escape");
        fs::create_dir_all(&escape).unwrap();
        fs::write(
            root.join("outside.wasm"),
            wat::parse_str(response_wat(r#"{"ok":true}"#)).unwrap(),
        )
        .unwrap();
        fs::write(
            escape.join("package.json"),
            manifest_json(
                "escape",
                Some("../outside.wasm"),
                &[],
                "escape.run",
                "Escape",
            ),
        )
        .unwrap();

        let missing = ext_root.join("missing");
        fs::create_dir_all(&missing).unwrap();
        fs::write(
            missing.join("package.json"),
            manifest_json(
                "missing",
                Some("./missing.wasm"),
                &[],
                "missing.run",
                "Missing",
            ),
        )
        .unwrap();

        let oversized = ext_root.join("oversized");
        fs::create_dir_all(&oversized).unwrap();
        fs::write(
            oversized.join("package.json"),
            manifest_json(
                "oversized",
                Some("./demo.wasm"),
                &[],
                "oversized.run",
                "Oversized",
            ),
        )
        .unwrap();
        fs::write(
            oversized.join("demo.wasm"),
            vec![0_u8; WASM_MAX_MODULE_BYTES + 1],
        )
        .unwrap();

        let invalid = ext_root.join("invalid");
        fs::create_dir_all(&invalid).unwrap();
        fs::write(
            invalid.join("package.json"),
            manifest_json(
                "invalid",
                Some("./demo.wasm"),
                &[],
                "invalid.run",
                "Invalid",
            ),
        )
        .unwrap();
        fs::write(invalid.join("demo.wasm"), b"not a wasm module").unwrap();

        let mut host = ExtensionHost::new();
        let report = host.load_extensions_dir(&ext_root, &root, "0.1.0");
        assert_eq!(report.loaded, 1);
        assert_eq!(report.failures.len(), 3);
        let failures = report
            .failures
            .iter()
            .map(|failure| failure.message.as_str())
            .collect::<Vec<_>>();
        assert!(failures
            .iter()
            .any(|message| message.contains("relative path")));
        assert!(failures
            .iter()
            .any(|message| message.contains("cannot resolve WASM entry")));
        assert!(failures.iter().any(|message| message.contains("limit")));
        assert!(host.extensions()[0].has_wasm);
        let compile_error = host
            .execute("invalid.run", Value::Null)
            .unwrap_err()
            .to_string();
        assert!(
            compile_error.contains("failed to compile WASM extension"),
            "{compile_error}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wasm_state_persists_across_commands_and_host_instances() {
        let root = temp_workspace("state");
        let state_dir = temp_workspace("state-dir");
        let first = r#"{"ok":true,"result":{"value":"first"}}"#;
        let second = r#"{"ok":true,"result":{"value":"second"}}"#;
        let wat_source = format!(
            r#"(module
              (import "rustcode" "state_get" (func $get (param i32 i32 i32 i32) (result i32)))
              (import "rustcode" "state_set" (func $set (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $n i32)
                (local.set $n (call $get (i32.const 1024) (i32.const 7) (i32.const 1200) (i32.const 128)))
                (if (result i64) (i32.gt_s (local.get $n) (i32.const 0))
                  (then
                    (i64.or
                      (i64.shl (i64.const 1200) (i64.const 32))
                      (i64.extend_i32_u (local.get $n))))
                  (else
                    (drop (call $set (i32.const 1024) (i32.const 7) (i32.const 1500) (i32.const {})))
                    (i64.or
                      (i64.shl (i64.const 1800) (i64.const 32))
                      (i64.const {})))))
              (data (i32.const 1024) "counter")
              (data (i32.const 1500) "{}")
              (data (i32.const 1800) "{}"))"#,
            second.len(),
            first.len(),
            wat_data(second.as_bytes()),
            wat_data(first.as_bytes()),
        );
        write_extension(
            &root,
            "state-demo",
            &manifest_json(
                "state-demo",
                Some("./demo.wasm"),
                &[],
                "state.demo",
                "State Demo",
            ),
            &wat_source,
        );
        let ext_root = root.join(".rustcode").join("extensions");

        let mut host = ExtensionHost::new();
        host.set_state_dir(state_dir.clone());
        assert_eq!(host.state_dir(), Some(state_dir.as_path()));
        assert_eq!(
            host.load_extensions_dir(&ext_root, &root, "0.1.0").loaded,
            1
        );
        // First call misses, stores the "second" response, and returns "first".
        assert_eq!(
            host.execute("state.demo", Value::Null).unwrap(),
            json!({"value": "first"})
        );
        // Second call reads the stored "second" response from the in-memory state.
        assert_eq!(
            host.execute("state.demo", Value::Null).unwrap(),
            json!({"value": "second"})
        );
        let state_file = state_dir.join(crate::state::STATE_FILE_NAME);
        let persisted = fs::read_to_string(&state_file).unwrap();
        assert!(persisted.contains("counter"), "{persisted}");
        assert!(persisted.contains("second"), "{persisted}");

        // A fresh host sharing the state directory loads the persisted value.
        let mut fresh = ExtensionHost::new();
        fresh.set_state_dir(state_dir.clone());
        assert_eq!(
            fresh.load_extensions_dir(&ext_root, &root, "0.1.0").loaded,
            1
        );
        assert_eq!(
            fresh.execute("state.demo", Value::Null).unwrap(),
            json!({"value": "second"})
        );

        // Without a state directory, a fresh host has no persisted state.
        let mut ephemeral = ExtensionHost::new();
        assert!(ephemeral.state_dir().is_none());
        assert_eq!(
            ephemeral
                .load_extensions_dir(&ext_root, &root, "0.1.0")
                .loaded,
            1
        );
        assert_eq!(
            ephemeral.execute("state.demo", Value::Null).unwrap(),
            json!({"value": "first"})
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn wasm_workspace_state_is_scoped_to_the_workspace_root() {
        let global_dir = temp_workspace("wsstate-global");
        let root_a = temp_workspace("wsstate-a");
        let root_b = temp_workspace("wsstate-b");
        let first = r#"{"ok":true,"result":{"scope":"first"}}"#;
        let second = r#"{"ok":true,"result":{"scope":"second"}}"#;
        let wat_source = format!(
            r#"(module
              (import "rustcode" "workspace_state_get" (func $get (param i32 i32 i32 i32) (result i32)))
              (import "rustcode" "workspace_state_set" (func $set (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "rustcode_alloc") (param i32) (result i32) i32.const 0)
              (func (export "rustcode_dispatch") (param i32 i32) (result i64)
                (local $n i32)
                (local.set $n (call $get (i32.const 1024) (i32.const 7) (i32.const 1200) (i32.const 128)))
                (if (result i64) (i32.gt_s (local.get $n) (i32.const 0))
                  (then
                    (i64.or
                      (i64.shl (i64.const 1200) (i64.const 32))
                      (i64.extend_i32_u (local.get $n))))
                  (else
                    (drop (call $set (i32.const 1024) (i32.const 7) (i32.const 1500) (i32.const {})))
                    (i64.or
                      (i64.shl (i64.const 1800) (i64.const 32))
                      (i64.const {})))))
              (data (i32.const 1024) "counter")
              (data (i32.const 1500) "{}")
              (data (i32.const 1800) "{}"))"#,
            second.len(),
            first.len(),
            wat_data(second.as_bytes()),
            wat_data(first.as_bytes()),
        );
        for root in [&root_a, &root_b] {
            write_extension(
                root,
                "ws-state",
                &manifest_json(
                    "ws-state",
                    Some("./demo.wasm"),
                    &[],
                    "wsstate.demo",
                    "Workspace State Demo",
                ),
                &wat_source,
            );
        }
        let ext_a = root_a.join(".rustcode").join("extensions");
        let ext_b = root_b.join(".rustcode").join("extensions");

        let mut host_a = ExtensionHost::new();
        host_a.set_state_dir(global_dir.clone());
        assert_eq!(
            host_a.load_extensions_dir(&ext_a, &root_a, "0.1.0").loaded,
            1
        );
        assert_eq!(
            host_a.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "first"})
        );
        assert_eq!(
            host_a.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "second"})
        );
        let file_a = root_a
            .join(".rustcode")
            .join("extension-state")
            .join("extension-state.json");
        assert!(file_a.is_file(), "workspace state file was not created");
        assert!(fs::read_to_string(&file_a).unwrap().contains("second"));
        assert!(
            !global_dir.join("extension-state.json").exists(),
            "workspace_state_set must not touch the global state file"
        );

        // A fresh host for the same workspace root loads the persisted value.
        let mut host_a_fresh = ExtensionHost::new();
        host_a_fresh.set_state_dir(global_dir.clone());
        assert_eq!(
            host_a_fresh
                .load_extensions_dir(&ext_a, &root_a, "0.1.0")
                .loaded,
            1
        );
        assert_eq!(
            host_a_fresh.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "second"})
        );

        // Another workspace root sharing the same global state dir starts clean.
        let mut host_b = ExtensionHost::new();
        host_b.set_state_dir(global_dir.clone());
        assert_eq!(
            host_b.load_extensions_dir(&ext_b, &root_b, "0.1.0").loaded,
            1
        );
        assert_eq!(
            host_b.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "first"})
        );
        assert_eq!(
            host_b.execute("wsstate.demo", Value::Null).unwrap(),
            json!({"scope": "second"})
        );
        assert!(root_b
            .join(".rustcode")
            .join("extension-state")
            .join("extension-state.json")
            .is_file());

        for dir in [global_dir, root_a, root_b] {
            let _ = fs::remove_dir_all(dir);
        }
    }
}
