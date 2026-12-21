//! Run and Debug workbench controller: launch configuration lifecycle,
//! breakpoints, watches, console input, and editor navigation on stop.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rc_dap::{
    has_breakpoint, toggle_breakpoint, Breakpoint, BreakpointMap, DebugSession, DebugState,
    ExceptionBreakpointFilter, InlineValue, LaunchConfiguration, WatchEntry,
};

const DEBUG_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugStopLocation {
    pub path: PathBuf,
    /// 1-based DAP line.
    pub line: u32,
    /// 1-based DAP UTF-16 column.
    pub column: u32,
}

/// Editable attributes for an existing source breakpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakpointEditor {
    pub path: PathBuf,
    pub line: u32,
    pub condition: String,
    pub hit_condition: String,
    pub log_message: String,
    pub focus: bool,
}
/// Editable condition for an adapter-advertised exception filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionConditionEditor {
    pub filter: String,
    pub label: String,
    pub description: Option<String>,
    pub condition_description: Option<String>,
    pub condition: String,
    pub focus: bool,
}

/// UI-facing state for the Run and Debug view.
#[derive(Debug)]
pub struct DebugManager {
    workspace_root: PathBuf,
    pub configurations: Vec<LaunchConfiguration>,
    pub selected_config: usize,
    pub load_error: Option<String>,
    pub status: String,
    pub(super) session: Option<DebugSession>,
    pub breakpoints: BreakpointMap,
    pub watches: Vec<String>,
    pub watch_input: String,
    pub console_input: String,
    pub console_focus_requested: bool,
    pub variables_open: bool,
    pub watch_open: bool,
    pub call_stack_open: bool,
    pub breakpoints_open: bool,
    pub exception_filters_open: bool,
    pub expanded_variables: BTreeSet<u64>,
    pub breakpoint_editor: Option<BreakpointEditor>,
    pub exception_condition_editor: Option<ExceptionConditionEditor>,
    exception_filter_selection: Option<BTreeSet<String>>,
    exception_filter_conditions: BTreeMap<String, String>,
    pending_open: Option<DebugStopLocation>,
    last_opened_stop: Option<(PathBuf, u32, u64)>,
    post_debug_task_pending: Option<String>,
}

impl DebugManager {
    pub fn new(workspace_root: PathBuf) -> Self {
        let mut manager = Self {
            workspace_root,
            configurations: Vec::new(),
            selected_config: 0,
            load_error: None,
            status: String::new(),
            session: None,
            breakpoints: BreakpointMap::new(),
            watches: Vec::new(),
            watch_input: String::new(),
            console_input: String::new(),
            console_focus_requested: false,
            variables_open: true,
            watch_open: true,
            call_stack_open: true,
            breakpoints_open: true,
            exception_filters_open: true,
            expanded_variables: BTreeSet::new(),
            breakpoint_editor: None,
            exception_condition_editor: None,
            exception_filter_selection: None,
            exception_filter_conditions: BTreeMap::new(),
            pending_open: None,
            last_opened_stop: None,
            post_debug_task_pending: None,
        };
        manager.reload(None);
        manager
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Reload `.vscode/launch.json` and `.rustcode/launch.json`, preserving
    /// selection by configuration name when possible.
    pub fn reload(&mut self, active_file: Option<&Path>) {
        let selected_name = self
            .selected_configuration()
            .map(|config| config.name.clone());
        match rc_dap::load_launch_configurations(&self.workspace_root, active_file) {
            Ok(configurations) => {
                self.configurations = configurations;
                self.selected_config = selected_name
                    .and_then(|name| {
                        self.configurations
                            .iter()
                            .position(|config| config.name == name)
                    })
                    .unwrap_or(0);
                self.load_error = None;
            }
            Err(error) => {
                self.configurations.clear();
                self.selected_config = 0;
                self.load_error = Some(error.to_string());
            }
        }
    }

    pub fn selected_configuration(&self) -> Option<&LaunchConfiguration> {
        self.configurations.get(self.selected_config)
    }

    pub fn select_configuration(&mut self, index: usize) -> bool {
        if index < self.configurations.len() {
            self.selected_config = index;
            true
        } else {
            false
        }
    }

    pub fn session(&self) -> Option<&DebugSession> {
        self.session.as_ref()
    }

    pub fn state(&self) -> Option<&DebugState> {
        self.session.as_ref().map(DebugSession::state)
    }

    pub fn needs_poll(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.is_active() || session.has_service())
    }

    pub fn is_active(&self) -> bool {
        self.session.as_ref().is_some_and(DebugSession::is_active)
    }

    pub fn is_stopped(&self) -> bool {
        self.session.as_ref().is_some_and(DebugSession::is_stopped)
    }

    pub fn is_running(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| matches!(session.state(), DebugState::Running))
    }

    pub fn state_label(&self) -> &'static str {
        match self.state() {
            None => "未调试",
            Some(DebugState::Starting | DebugState::Configuring) => "正在启动",
            Some(DebugState::Running) => "正在运行",
            Some(DebugState::Stopped { reason, .. }) if reason == "exception" => "异常暂停",
            Some(DebugState::Stopped { .. }) => "已暂停",
            Some(DebugState::Terminated { .. }) => "已终止",
            Some(DebugState::Failed(_)) => "启动失败",
        }
    }

    /// Reload launch configurations and return the selected config without
    /// spawning it. The workbench uses this to run `preLaunchTask` first.
    pub fn prepare_start(
        &mut self,
        active_file: Option<&Path>,
    ) -> Result<LaunchConfiguration, String> {
        if self.is_active() {
            return Err("调试会话正在运行".into());
        }
        self.reload(active_file);
        if let Some(error) = &self.load_error {
            let message = error.clone();
            self.status = message.clone();
            return Err(message);
        }
        if let Some(config) = self.selected_configuration().cloned() {
            return Ok(config);
        }
        let message = "未找到 launch 配置，请先在 .vscode/launch.json 中配置调试适配器".to_string();
        self.status = message.clone();
        Err(message)
    }

    /// Spawn a configuration previously returned by [`Self::prepare_start`].
    pub fn start_prepared(&mut self, config: LaunchConfiguration) -> Result<String, String> {
        if self.is_active() {
            return Err("调试会话正在运行".into());
        }
        let post_task = config.post_debug_task.clone();
        match DebugSession::spawn(
            config.clone(),
            self.breakpoints.clone(),
            DEBUG_REQUEST_TIMEOUT,
        ) {
            Ok(mut session) => {
                for watch in &self.watches {
                    session.add_watch(watch);
                }
                if let Some(filters) = &self.exception_filter_selection {
                    session.set_exception_filters(filters.clone());
                }
                for (filter, condition) in &self.exception_filter_conditions {
                    session.set_exception_filter_condition(filter, Some(condition.clone()));
                }
                self.session = Some(session);
                self.post_debug_task_pending = post_task;
                self.expanded_variables.clear();
                self.last_opened_stop = None;
                self.pending_open = None;
                self.status = format!("正在启动调试: {}", config.name);
                Ok(config.name)
            }
            Err(error) => {
                self.post_debug_task_pending = None;
                self.status = format!("启动调试失败: {error}");
                Err(error)
            }
        }
    }

    /// Start the selected configuration. Existing terminated sessions are replaced.
    pub fn start(&mut self, active_file: Option<&Path>) -> Result<String, String> {
        let config = self.prepare_start(active_file)?;
        self.start_prepared(config)
    }

    /// Stop and discard the current session without starting another one.
    pub fn reset_session(&mut self) {
        if let Some(session) = self.session.as_mut() {
            if session.is_active() {
                session.stop();
            }
        }
        // Dropping the old service sends Stop to its worker, which terminates
        // the isolated adapter process before a fresh session starts.
        self.session = None;
        self.post_debug_task_pending = None;
        self.breakpoint_editor = None;
        self.exception_condition_editor = None;
        self.expanded_variables.clear();
        self.pending_open = None;
        self.last_opened_stop = None;
    }

    /// Return the configured `postDebugTask` once the session has ended.
    pub fn take_post_debug_task(&mut self) -> Option<String> {
        let ended = self
            .session
            .as_ref()
            .is_some_and(|session| !session.is_active());
        ended.then(|| self.post_debug_task_pending.take()).flatten()
    }

    /// F5 behavior: continue a stopped session or start the selected config.
    pub fn continue_or_start(&mut self, active_file: Option<&Path>) -> Result<String, String> {
        if self.is_stopped() {
            if let Some(session) = self.session.as_mut() {
                if session.continue_debug() {
                    self.status = "继续调试".into();
                    return Ok(self.status.clone());
                }
            }
            return Err("无法继续调试：缺少线程信息".into());
        }
        if self.is_active() {
            return Err("调试会话正在运行".into());
        }
        self.start(active_file)
    }

    pub fn pause(&mut self) -> bool {
        let sent = self.session.as_mut().is_some_and(DebugSession::pause);
        if sent {
            self.status = "已请求暂停调试".into();
        }
        sent
    }

    pub fn stop(&mut self) {
        if let Some(session) = self.session.as_mut() {
            if session.is_active() {
                session.stop();
                self.status = "正在停止调试".into();
            }
        }
    }

    pub fn step_over(&mut self) -> bool {
        let sent = self.session.as_mut().is_some_and(DebugSession::step_over);
        if sent {
            self.status = "单步跳过".into();
        }
        sent
    }

    pub fn step_into(&mut self) -> bool {
        let sent = self.session.as_mut().is_some_and(DebugSession::step_into);
        if sent {
            self.status = "单步进入".into();
        }
        sent
    }

    pub fn step_out(&mut self) -> bool {
        let sent = self.session.as_mut().is_some_and(DebugSession::step_out);
        if sent {
            self.status = "单步跳出".into();
        }
        sent
    }

    /// Poll the background adapter and mirror verified breakpoint state.
    pub fn poll(&mut self) -> bool {
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        let changed = session.poll();
        if changed {
            self.breakpoints = session.breakpoints().clone();
            for scope in session.scopes() {
                if scope.variables_reference > 0
                    && session.variables().contains_key(&scope.variables_reference)
                {
                    self.expanded_variables.insert(scope.variables_reference);
                }
            }
        }
        if session.is_stopped() {
            if let Some(frame) = session.stack_frames().first() {
                if let Some(path) = &frame.source_path {
                    let key = (path.clone(), frame.line, frame.id);
                    if self.last_opened_stop.as_ref() != Some(&key) {
                        self.last_opened_stop = Some(key);
                        self.pending_open = Some(DebugStopLocation {
                            path: path.clone(),
                            line: frame.line,
                            column: frame.column,
                        });
                    }
                }
            }
        } else if matches!(session.state(), DebugState::Running) {
            self.last_opened_stop = None;
        }
        changed
    }

    pub fn take_terminal_requests(&mut self) -> Vec<rc_dap::TerminalLaunchRequest> {
        self.session
            .as_mut()
            .map(DebugSession::take_terminal_requests)
            .unwrap_or_default()
    }

    pub fn take_open_location(&mut self) -> Option<DebugStopLocation> {
        self.pending_open.take()
    }

    pub fn has_breakpoint(&self, path: &Path, line: u32) -> bool {
        has_breakpoint(&self.breakpoints, path, line)
    }

    pub fn breakpoint(&self, path: &Path, line: u32) -> Option<&Breakpoint> {
        self.breakpoints
            .get(path)
            .and_then(|entries| entries.iter().find(|entry| entry.line == line))
    }

    pub fn breakpoint_count(&self) -> usize {
        self.breakpoints.values().map(Vec::len).sum::<usize>()
    }

    pub fn exception_breakpoint_filters(&self) -> &[ExceptionBreakpointFilter] {
        self.session
            .as_ref()
            .map(DebugSession::exception_breakpoint_filters)
            .unwrap_or(&[])
    }

    pub fn exception_filter_enabled(&self, filter: &str) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.exception_filters().contains(filter))
    }

    /// Toggle an adapter-provided exception filter and persist the selection for restarts.
    pub fn toggle_exception_filter(&mut self, filter: &str) -> Option<bool> {
        let session = self.session.as_mut()?;
        if !session
            .exception_breakpoint_filters()
            .iter()
            .any(|entry| entry.filter == filter)
        {
            return None;
        }
        let enabled = session.toggle_exception_filter(filter);
        self.exception_filter_selection = Some(session.exception_filters().clone());
        Some(enabled)
    }

    pub fn exception_filter_condition(&self, filter: &str) -> Option<&str> {
        self.session
            .as_ref()
            .and_then(|session| session.exception_filter_condition(filter))
            .or_else(|| {
                self.exception_filter_conditions
                    .get(filter)
                    .map(String::as_str)
            })
    }

    pub fn supports_exception_filter_options(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.capabilities().supports_exception_filter_options)
    }

    pub fn open_exception_condition_editor(&mut self, filter: &str) -> bool {
        let Some(spec) = self
            .exception_breakpoint_filters()
            .iter()
            .find(|entry| entry.filter == filter && entry.supports_condition)
            .cloned()
        else {
            self.status = "当前适配器不支持该异常断点条件".into();
            return false;
        };
        self.exception_condition_editor = Some(ExceptionConditionEditor {
            filter: spec.filter.clone(),
            label: spec.label,
            description: spec.description,
            condition_description: spec.condition_description,
            condition: self
                .exception_filter_condition(&spec.filter)
                .unwrap_or_default()
                .to_string(),
            focus: true,
        });
        true
    }

    pub fn cancel_exception_condition_editor(&mut self) {
        self.exception_condition_editor = None;
    }

    /// Persist an exception-filter condition and resend exception breakpoints.
    pub fn save_exception_condition_editor(&mut self) -> bool {
        let Some(editor) = self.exception_condition_editor.take() else {
            return false;
        };
        let condition = (!editor.condition.is_empty()).then(|| editor.condition.clone());
        let mut live_session = false;
        let mut options_supported = true;
        if let Some(session) = self.session.as_mut() {
            live_session = true;
            options_supported = session.capabilities().supports_exception_filter_options;
            if !session.set_exception_filter_condition(&editor.filter, condition.clone()) {
                self.exception_condition_editor = Some(editor);
                self.status = "当前适配器不支持该异常断点条件".into();
                return false;
            }
            self.exception_filter_selection = Some(session.exception_filters().clone());
        }
        match &condition {
            Some(condition) => {
                self.exception_filter_conditions
                    .insert(editor.filter.clone(), condition.clone());
            }
            None => {
                self.exception_filter_conditions.remove(&editor.filter);
            }
        }
        let mut status = if condition.is_some() {
            format!("已更新异常断点条件：{}", editor.label)
        } else {
            format!("已清除异常断点条件：{}", editor.label)
        };
        if live_session && !options_supported {
            status
                .push_str("（适配器未声明 supportsExceptionFilterOptions，当前会话不会发送条件）");
        }
        self.status = status;
        true
    }

    /// Return adapter-provided inline values for one line of the active stop source.
    pub fn inline_values_for_line(&self, path: &Path, line: u32) -> Vec<InlineValue> {
        let Some(session) = self.session.as_ref() else {
            return Vec::new();
        };
        if !session.is_stopped() || session.inline_values().is_empty() {
            return Vec::new();
        }
        let frame = session
            .selected_frame()
            .and_then(|frame_id| {
                session
                    .stack_frames()
                    .iter()
                    .find(|frame| frame.id == frame_id)
            })
            .or_else(|| session.stack_frames().first());
        let Some(frame) = frame else {
            return Vec::new();
        };
        let Some(source_path) = frame.source_path.as_deref() else {
            return Vec::new();
        };
        if !same_debug_path(source_path, path) {
            return Vec::new();
        }
        session
            .inline_values()
            .iter()
            .filter(|value| value.line == line)
            .cloned()
            .collect()
    }

    pub fn exception_summary(&self) -> Option<String> {
        let session = self.session.as_ref()?;
        let DebugState::Stopped {
            reason,
            description,
            ..
        } = session.state()
        else {
            return None;
        };
        if reason != "exception" {
            return None;
        }
        Some(
            session
                .exception_info()
                .map(|info| info.summary())
                .or_else(|| description.clone())
                .unwrap_or_else(|| "调试器在异常处暂停".into()),
        )
    }

    /// Toggle a line breakpoint and keep a live DAP session synchronized.
    pub fn toggle_breakpoint(&mut self, path: &Path, line: u32) -> bool {
        if let Some(session) = self.session.as_mut() {
            let enabled = session.toggle_breakpoint(path, line);
            self.breakpoints = session.breakpoints().clone();
            enabled
        } else {
            toggle_breakpoint(&mut self.breakpoints, path, line)
        }
    }

    pub fn remove_breakpoint(&mut self, path: &Path, line: u32) -> bool {
        if self.has_breakpoint(path, line) {
            self.toggle_breakpoint(path, line);
            true
        } else {
            false
        }
    }

    pub fn clear_breakpoints(&mut self) {
        let paths: Vec<PathBuf> = self.breakpoints.keys().cloned().collect();
        if let Some(session) = self.session.as_mut() {
            for path in paths {
                session.set_breakpoints(&path, Vec::new());
            }
            self.breakpoints = session.breakpoints().clone();
        } else {
            for entries in self.breakpoints.values_mut() {
                entries.clear();
            }
        }
    }

    pub fn active_breakpoints(&self) -> Vec<(PathBuf, Breakpoint)> {
        let mut entries = Vec::new();
        for (path, breakpoints) in &self.breakpoints {
            for breakpoint in breakpoints {
                entries.push((path.clone(), breakpoint.clone()));
            }
        }
        entries.sort_by(|a, b| {
            a.0.to_string_lossy()
                .to_lowercase()
                .cmp(&b.0.to_string_lossy().to_lowercase())
                .then_with(|| a.1.line.cmp(&b.1.line))
        });
        entries
    }

    pub fn add_watch(&mut self, expression: &str) -> bool {
        let expression = expression.trim();
        if expression.is_empty() || self.watches.iter().any(|watch| watch == expression) {
            return false;
        }
        self.watches.push(expression.to_string());
        if let Some(session) = self.session.as_mut() {
            session.add_watch(expression);
        }
        true
    }

    pub fn add_watch_input(&mut self) -> bool {
        let input = std::mem::take(&mut self.watch_input);
        if self.add_watch(&input) {
            true
        } else {
            self.watch_input = input;
            false
        }
    }

    pub fn remove_watch(&mut self, index: usize) -> bool {
        if index >= self.watches.len() {
            return false;
        }
        let expression = self.watches.remove(index);
        if let Some(session) = self.session.as_mut() {
            if let Some(entry) = session
                .watches()
                .iter()
                .find(|entry| entry.expression == expression)
            {
                session.remove_watch(entry.id);
            }
        }
        true
    }

    pub fn watch_result(&self, expression: &str) -> Option<&WatchEntry> {
        self.session.as_ref().and_then(|session| {
            session
                .watches()
                .iter()
                .find(|watch| watch.expression == expression)
        })
    }

    pub fn submit_console_input(&mut self) -> bool {
        let expression = self.console_input.trim().to_string();
        if expression.is_empty() {
            return false;
        }
        let Some(session) = self.session.as_mut() else {
            self.status = "当前没有活动的调试会话".into();
            return false;
        };
        if !session.is_active() {
            self.status = "调试会话已结束，无法求值".into();
            return false;
        }
        if session.evaluate_repl(&expression) {
            self.console_input.clear();
            true
        } else {
            false
        }
    }

    pub fn clear_console(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.clear_console();
        }
    }

    pub fn toggle_variable(&mut self, reference: u64) {
        if reference == 0 {
            return;
        }
        if !self.expanded_variables.remove(&reference) {
            self.expanded_variables.insert(reference);
            if let Some(session) = self.session.as_mut() {
                if !session.variables().contains_key(&reference) {
                    session.request_variables(reference);
                }
            }
        }
    }

    pub fn request_variables_if_needed(&mut self, reference: u64) {
        if reference == 0 {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            if !session.variables().contains_key(&reference) {
                session.request_variables(reference);
            }
        }
    }

    pub fn select_frame(&mut self, frame_id: u64) -> bool {
        let selected = self
            .session
            .as_mut()
            .is_some_and(|session| session.select_frame(frame_id));
        if selected {
            self.expanded_variables.clear();
        }
        selected
    }

    pub fn select_thread(&mut self, thread_id: u64) -> bool {
        let selected = self
            .session
            .as_mut()
            .is_some_and(|session| session.select_thread(thread_id));
        if selected {
            self.expanded_variables.clear();
        }
        selected
    }

    /// Open the breakpoint editor for an existing line breakpoint.
    pub fn open_breakpoint_editor(&mut self, path: &Path, line: u32) -> bool {
        let Some(breakpoint) = self.breakpoint(path, line).cloned() else {
            self.status = format!("当前行没有断点：{}:{line}", path.display());
            return false;
        };
        self.breakpoint_editor = Some(BreakpointEditor {
            path: path.to_path_buf(),
            line,
            condition: breakpoint.condition.unwrap_or_default(),
            hit_condition: breakpoint.hit_condition.unwrap_or_default(),
            log_message: breakpoint.log_message.unwrap_or_default(),
            focus: true,
        });
        true
    }

    pub fn cancel_breakpoint_editor(&mut self) {
        self.breakpoint_editor = None;
    }

    /// Persist condition/hit/log attributes and resend the source breakpoint list.
    pub fn save_breakpoint_editor(&mut self) -> bool {
        let Some(editor) = self.breakpoint_editor.take() else {
            return false;
        };
        let optional = |value: &str| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let condition = optional(&editor.condition);
        let hit_condition = optional(&editor.hit_condition);
        let log_message = optional(&editor.log_message);
        let Some(entries) = self.breakpoints.get_mut(&editor.path) else {
            return false;
        };
        let Some(breakpoint) = entries.iter_mut().find(|entry| entry.line == editor.line) else {
            return false;
        };
        breakpoint.condition = condition;
        breakpoint.hit_condition = hit_condition;
        breakpoint.log_message = log_message.clone();
        breakpoint.verified = None;
        breakpoint.message = None;
        breakpoint.id = None;
        let entries = entries.clone();
        let path = editor.path;
        let line = editor.line;
        if let Some(session) = self.session.as_mut() {
            session.set_breakpoints(&path, entries.clone());
            self.breakpoints = session.breakpoints().clone();
        }
        self.status = if log_message.is_some() {
            format!("已更新日志断点：{}:{line}", path.display())
        } else {
            format!("已更新断点条件：{}:{line}", path.display())
        };
        true
    }

    /// Stop the current adapter and launch the same configuration again.
    pub fn restart(&mut self, active_file: Option<&Path>) -> Result<String, String> {
        self.reset_session();
        self.start(active_file)
    }
    pub fn launch_file_path(&self) -> PathBuf {
        for relative in [".vscode/launch.json", ".rustcode/launch.json"] {
            let path = self.workspace_root.join(relative);
            if path.is_file() {
                return path;
            }
        }
        self.workspace_root.join(".vscode").join("launch.json")
    }

    pub fn has_launch_file(&self) -> bool {
        self.launch_file_path().is_file()
    }

    /// Open or create a commented JSONC template (never overwrites a user file).
    pub fn ensure_launch_file(&self) -> Result<PathBuf, String> {
        let path = self.launch_file_path();
        if path.is_file() {
            return Ok(path);
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let template = r#"{
  "version": "0.2.0",
  // RustCode reads VSCode launch.json files directly.
  // RustCode 直接兼容 VSCode launch.json。
  //
  // Without an extension host, map adapter types to executables explicitly:
  // 没有扩展宿主时，可以用 debugAdapters 把 type 映射到适配器程序：
  // "debugAdapters": {
  //   "my-debugger": { "command": "path/to/debug-adapter", "args": [] }
  // },
  "configurations": [
    // {
    //   "name": "调试当前项目",
    //   "type": "lldb",
    //   "request": "launch",
    //   "program": "${workspaceFolder}/target/debug/your-binary",
    //   "args": [],
    //   "cwd": "${workspaceFolder}"
    // }
  ]
}
"#;
        std::fs::write(&path, template).map_err(|error| error.to_string())?;
        Ok(path)
    }
}

fn same_debug_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .replace('/', "\\")
            .eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_workspace(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "rustcode-debug-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        root
    }

    #[test]
    fn manager_loads_configs_preserves_selection_and_manages_breakpoints_and_watches() {
        let root = temp_workspace("manager");
        std::fs::write(
            root.join(".vscode/launch.json"),
            r#"{
                "version": "0.2.0",
                "configurations": [
                    {"name":"first","type":"fake","request":"launch","debugAdapter":"fake-dap"},
                    {"name":"second","type":"fake","request":"attach","debugAdapter":"fake-dap","processId":42}
                ]
            }"#,
        )
        .unwrap();
        let active = root.join("src/main.rs");
        std::fs::create_dir_all(active.parent().unwrap()).unwrap();
        std::fs::write(&active, "fn main() {}\n").unwrap();

        let mut manager = DebugManager::new(root.clone());
        assert_eq!(manager.configurations.len(), 2);
        assert!(manager.load_error.is_none());
        assert!(manager.select_configuration(1));
        manager.reload(Some(&active));
        assert_eq!(manager.selected_configuration().unwrap().name, "second");

        assert!(manager.toggle_breakpoint(&active, 1));
        assert!(manager.has_breakpoint(&active, 1));
        assert_eq!(manager.breakpoint_count(), 1);
        assert!(!manager.toggle_breakpoint(&active, 1));
        assert_eq!(manager.breakpoint_count(), 0);

        assert!(manager.add_watch("answer + 1"));
        assert!(!manager.add_watch("answer + 1"));
        manager.watch_input = "frame_count".into();
        assert!(manager.add_watch_input());
        assert_eq!(manager.watches, vec!["answer + 1", "frame_count"]);
        assert!(manager.remove_watch(0));
        assert_eq!(manager.watches, vec!["frame_count"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn breakpoint_editor_updates_condition_hit_count_and_logpoint() {
        let root = temp_workspace("editor");
        let path = root.join("main.py");
        std::fs::write(&path, "x = 1\n").unwrap();
        let mut manager = DebugManager::new(root.clone());
        assert!(manager.toggle_breakpoint(&path, 1));
        assert!(manager.open_breakpoint_editor(&path, 1));
        let editor = manager.breakpoint_editor.as_mut().unwrap();
        editor.condition = "x > 0".into();
        editor.hit_condition = ">= 2".into();
        editor.log_message.clear();
        assert!(manager.save_breakpoint_editor());
        let breakpoint = manager.breakpoint(&path, 1).unwrap();
        assert_eq!(breakpoint.condition.as_deref(), Some("x > 0"));
        assert_eq!(breakpoint.hit_condition.as_deref(), Some(">= 2"));
        assert_eq!(breakpoint.log_message, None);
        assert_eq!(breakpoint.verified, None);

        assert!(manager.open_breakpoint_editor(&path, 1));
        let editor = manager.breakpoint_editor.as_mut().unwrap();
        editor.condition.clear();
        editor.hit_condition.clear();
        editor.log_message = "x = {x}".into();
        assert!(manager.save_breakpoint_editor());
        let breakpoint = manager.breakpoint(&path, 1).unwrap();
        assert_eq!(breakpoint.condition, None);
        assert_eq!(breakpoint.hit_condition, None);
        assert_eq!(breakpoint.log_message.as_deref(), Some("x = {x}"));
        assert!(manager.status.contains("日志断点"));

        assert!(!manager.open_breakpoint_editor(&path, 99));
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn exception_condition_editor_stores_and_clears_conditions() {
        let root = temp_workspace("exception-condition");
        let mut manager = DebugManager::new(root.clone());
        assert!(!manager.open_exception_condition_editor("uncaught"));
        assert!(manager.status.contains("不支持"));

        manager.exception_condition_editor = Some(ExceptionConditionEditor {
            filter: "uncaught".into(),
            label: "Uncaught Exceptions".into(),
            description: Some("Break on uncaught exceptions".into()),
            condition_description: Some("Python exception expression".into()),
            condition: "exc is not None".into(),
            focus: true,
        });
        assert!(manager.save_exception_condition_editor());
        assert!(manager.exception_condition_editor.is_none());
        assert_eq!(
            manager.exception_filter_condition("uncaught"),
            Some("exc is not None")
        );
        assert!(manager.status.contains("已更新异常断点条件"));

        manager.exception_condition_editor = Some(ExceptionConditionEditor {
            filter: "uncaught".into(),
            label: "Uncaught Exceptions".into(),
            description: None,
            condition_description: None,
            condition: String::new(),
            focus: false,
        });
        assert!(manager.save_exception_condition_editor());
        assert_eq!(manager.exception_filter_condition("uncaught"), None);
        assert!(manager.status.contains("已清除异常断点条件"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn manager_reports_missing_configs_and_creates_template_without_overwriting() {
        let root = temp_workspace("template");
        let mut manager = DebugManager::new(root.clone());
        assert!(manager.configurations.is_empty());
        let error = manager.start(None).unwrap_err();
        assert!(error.contains("launch 配置"), "{error}");

        let path = manager.ensure_launch_file().unwrap();
        assert_eq!(path, root.join(".vscode/launch.json"));
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("debugAdapters"));
        std::fs::write(&path, r#"{"configurations":[]}"#).unwrap();
        assert_eq!(manager.ensure_launch_file().unwrap(), path);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"configurations":[]}"#
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn variable_expansion_tracks_active_file_after_reload() {
        let root = temp_workspace("variables");
        std::fs::write(
            root.join(".vscode/launch.json"),
            r#"{
                "configurations": [{
                    "name": "current file",
                    "type": "fake",
                    "request": "launch",
                    "debugAdapter": "fake-dap",
                    "program": "${file}",
                    "args": ["${relativeFile}"]
                }]
            }"#,
        )
        .unwrap();
        let active = root.join("src/lib.rs");
        std::fs::create_dir_all(active.parent().unwrap()).unwrap();
        std::fs::write(&active, "").unwrap();
        let mut manager = DebugManager::new(root.clone());
        manager.reload(Some(&active));
        let args = &manager.selected_configuration().unwrap().arguments["args"];
        assert_eq!(args[0].as_str().unwrap().replace('\\', "/"), "src/lib.rs");
        let _ = std::fs::remove_dir_all(root);
    }
}
