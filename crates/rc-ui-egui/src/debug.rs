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
    /// Active session shown in Variables, Call Stack and Debug Console.
    pub(super) session: Option<DebugSession>,
    /// Sibling sessions launched by a compound configuration.
    inactive_sessions: Vec<DebugSession>,
    compound_name: Option<String>,
    compound_stop_all: bool,
    compound_stop_requested: bool,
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
            inactive_sessions: Vec::new(),
            compound_name: None,
            compound_stop_all: false,
            compound_stop_requested: false,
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

    /// Rebind launch configurations to a new primary workspace folder while
    /// keeping breakpoints, watches, exception filters and UI state.
    pub fn set_workspace_root(&mut self, workspace_root: PathBuf, active_file: Option<&Path>) {
        self.workspace_root = workspace_root;
        self.reload(active_file);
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

    pub fn session_count(&self) -> usize {
        usize::from(self.session.is_some()) + self.inactive_sessions.len()
    }

    /// Active session first, then sibling sessions in declaration order.
    pub fn session_names(&self) -> Vec<String> {
        self.session
            .iter()
            .chain(self.inactive_sessions.iter())
            .map(|session| session.config().name.clone())
            .collect()
    }

    pub fn active_session_name(&self) -> Option<&str> {
        self.session
            .as_ref()
            .map(|session| session.config().name.as_str())
    }

    pub fn is_compound(&self) -> bool {
        self.compound_name.is_some()
    }

    pub fn compound_name(&self) -> Option<&str> {
        self.compound_name.as_deref()
    }

    pub fn stops_all_on_stop(&self) -> bool {
        self.compound_stop_all
    }

    /// Switch the active session; index 0 is the current session.
    pub fn select_session(&mut self, index: usize) -> bool {
        if index == 0 {
            return self.session.is_some();
        }
        let Some(inactive_index) = index.checked_sub(1) else {
            return false;
        };
        if inactive_index >= self.inactive_sessions.len() {
            return false;
        }
        self.swap_active_session(inactive_index);
        if let Some(name) = self.active_session_name() {
            self.status = format!("Active debug session: {name}");
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn set_secondary_sessions_for_test(
        &mut self,
        sessions: Vec<DebugSession>,
        compound_name: Option<&str>,
        stop_all: bool,
    ) {
        self.inactive_sessions = sessions;
        self.compound_name = compound_name.map(str::to_string);
        self.compound_stop_all = stop_all;
        self.compound_stop_requested = false;
    }

    fn swap_active_session(&mut self, inactive_index: usize) {
        let incoming = self.inactive_sessions.remove(inactive_index);
        if let Some(previous) = self.session.replace(incoming) {
            self.inactive_sessions.insert(inactive_index, previous);
        }
        self.expanded_variables.clear();
        self.last_opened_stop = None;
        self.pending_open = None;
    }

    pub fn state(&self) -> Option<&DebugState> {
        self.session.as_ref().map(DebugSession::state)
    }

    pub fn needs_poll(&self) -> bool {
        self.session
            .iter()
            .chain(self.inactive_sessions.iter())
            .any(|session| session.is_active() || session.has_service())
    }

    pub fn is_active(&self) -> bool {
        self.session.as_ref().is_some_and(DebugSession::is_active)
            || self.inactive_sessions.iter().any(DebugSession::is_active)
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
            None => "Not Debugging",
            Some(DebugState::Starting | DebugState::Configuring) => "Starting",
            Some(DebugState::Running) => "Running",
            Some(DebugState::Stopped { reason, .. }) if reason == "exception" => {
                "Paused on Exception"
            }
            Some(DebugState::Stopped { .. }) => "Paused",
            Some(DebugState::Terminated { .. }) => "Terminated",
            Some(DebugState::Failed(_)) => "Launch Failed",
        }
    }

    /// Reload launch configurations and return the selected config without
    /// spawning it. The workbench uses this to run `preLaunchTask` first.
    pub fn prepare_start(
        &mut self,
        active_file: Option<&Path>,
    ) -> Result<LaunchConfiguration, String> {
        if self.is_active() {
            return Err("A debug session is running".into());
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
        let message = "No launch configuration was found. Configure a debug adapter in .vscode/launch.json first.".to_string();
        self.status = message.clone();
        Err(message)
    }

    /// Spawn a configuration previously returned by [`Self::prepare_start`].
    /// Compound configurations launch every member into one managed session set.
    pub fn start_prepared(&mut self, config: LaunchConfiguration) -> Result<String, String> {
        if self.is_active() {
            return Err("A debug session is running".into());
        }
        if config.is_compound() {
            return self.start_compound(config);
        }
        let post_task = config.post_debug_task.clone();
        let name = config.name.clone();
        match self.spawn_configured_session(config) {
            Ok(session) => {
                self.install_sessions(vec![session], None, false, post_task);
                self.status = format!("Starting debugging: {name}");
                Ok(name)
            }
            Err(error) => {
                self.post_debug_task_pending = None;
                self.status = format!("Failed to start debugging: {error}");
                Err(error)
            }
        }
    }

    fn spawn_configured_session(
        &self,
        config: LaunchConfiguration,
    ) -> Result<DebugSession, String> {
        let mut session =
            DebugSession::spawn(config, self.breakpoints.clone(), DEBUG_REQUEST_TIMEOUT)?;
        for watch in &self.watches {
            session.add_watch(watch);
        }
        if let Some(filters) = &self.exception_filter_selection {
            session.set_exception_filters(filters.clone());
        }
        for (filter, condition) in &self.exception_filter_conditions {
            session.set_exception_filter_condition(filter, Some(condition.clone()));
        }
        Ok(session)
    }

    fn start_compound(&mut self, compound: LaunchConfiguration) -> Result<String, String> {
        let mut member_configs = Vec::with_capacity(compound.compound_members.len());
        for member in &compound.compound_members {
            let Some(config) = self
                .configurations
                .iter()
                .find(|config| config.name == *member && !config.is_compound())
                .cloned()
            else {
                let error = format!(
                    "Compound configuration `{}` references unknown configuration `{member}`",
                    compound.name
                );
                self.status = error.clone();
                return Err(error);
            };
            member_configs.push(config);
        }
        let mut sessions = Vec::with_capacity(member_configs.len());
        for config in member_configs {
            match self.spawn_configured_session(config.clone()) {
                Ok(session) => sessions.push(session),
                Err(error) => {
                    for session in &mut sessions {
                        if session.is_active() {
                            session.stop();
                        }
                    }
                    let message = format!(
                        "Failed to start `{}` from compound configuration `{}`: {error}",
                        compound.name, config.name
                    );
                    self.status = message.clone();
                    return Err(message);
                }
            }
        }
        let count = sessions.len();
        let post_task = compound.post_debug_task.clone();
        self.install_sessions(
            sessions,
            Some(compound.name.clone()),
            compound.stop_all,
            post_task,
        );
        self.status = format!(
            "Starting compound debugging: {} ({count} sessions)",
            compound.name
        );
        Ok(compound.name)
    }

    fn install_sessions(
        &mut self,
        sessions: Vec<DebugSession>,
        compound_name: Option<String>,
        stop_all: bool,
        post_task: Option<String>,
    ) {
        let mut sessions = sessions.into_iter();
        let Some(first) = sessions.next() else {
            return;
        };
        self.session = Some(first);
        self.inactive_sessions = sessions.collect();
        self.compound_name = compound_name;
        self.compound_stop_all = stop_all;
        self.compound_stop_requested = false;
        self.post_debug_task_pending = post_task;
        self.expanded_variables.clear();
        self.last_opened_stop = None;
        self.pending_open = None;
    }

    /// Start the selected configuration. Existing terminated sessions are replaced.
    pub fn start(&mut self, active_file: Option<&Path>) -> Result<String, String> {
        let config = self.prepare_start(active_file)?;
        self.start_prepared(config)
    }

    fn stop_all_session_requests(&mut self) {
        if let Some(session) = self.session.as_mut() {
            if session.is_active() {
                session.stop();
            }
        }
        for session in &mut self.inactive_sessions {
            if session.is_active() {
                session.stop();
            }
        }
    }

    /// Stop and discard all active/sibling sessions without starting another one.
    pub fn reset_session(&mut self) {
        self.stop_all_session_requests();
        // Dropping old services sends Stop to each worker, which terminates
        // isolated adapter processes before a fresh session set starts.
        self.session = None;
        self.inactive_sessions.clear();
        self.compound_name = None;
        self.compound_stop_all = false;
        self.compound_stop_requested = false;
        self.post_debug_task_pending = None;
        self.breakpoint_editor = None;
        self.exception_condition_editor = None;
        self.expanded_variables.clear();
        self.pending_open = None;
        self.last_opened_stop = None;
    }

    /// Return the configured `postDebugTask` once every session has ended.
    pub fn take_post_debug_task(&mut self) -> Option<String> {
        let ended = self.session.is_some() && !self.is_active();
        ended.then(|| self.post_debug_task_pending.take()).flatten()
    }

    /// F5 behavior: continue a stopped session or start the selected config.
    pub fn continue_or_start(&mut self, active_file: Option<&Path>) -> Result<String, String> {
        if self.is_stopped() {
            if let Some(session) = self.session.as_mut() {
                if session.continue_debug() {
                    self.status = "Continue Debugging".into();
                    return Ok(self.status.clone());
                }
            }
            return Err("Cannot continue debugging: thread information is unavailable".into());
        }
        if self.is_active() {
            return Err("A debug session is running".into());
        }
        self.start(active_file)
    }

    pub fn pause(&mut self) -> bool {
        let sent = self.session.as_mut().is_some_and(DebugSession::pause);
        if sent {
            self.status = "Pause requested".into();
        }
        sent
    }

    pub fn stop(&mut self) {
        if self.compound_stop_all {
            self.compound_stop_requested = true;
            self.stop_all_session_requests();
            self.status = "Stopping all debug sessions".into();
            return;
        }
        if let Some(session) = self.session.as_mut() {
            if session.is_active() {
                session.stop();
                self.status = if self.inactive_sessions.is_empty() {
                    "Stopping debugging".into()
                } else {
                    "Stopping the current debug session".into()
                };
            }
        }
    }

    /// Stop every active sibling session regardless of the compound `stopAll` flag.
    pub fn stop_all(&mut self) {
        self.compound_stop_requested = true;
        self.stop_all_session_requests();
        if self.session.is_some() {
            self.status = "Stopping all debug sessions".into();
        }
    }

    pub fn step_over(&mut self) -> bool {
        let sent = self.session.as_mut().is_some_and(DebugSession::step_over);
        if sent {
            self.status = "Step Over".into();
        }
        sent
    }

    pub fn step_into(&mut self) -> bool {
        let sent = self.session.as_mut().is_some_and(DebugSession::step_into);
        if sent {
            self.status = "Step Into".into();
        }
        sent
    }

    pub fn step_out(&mut self) -> bool {
        let sent = self.session.as_mut().is_some_and(DebugSession::step_out);
        if sent {
            self.status = "Step Out".into();
        }
        sent
    }

    /// Poll every adapter in the session set, switch to newly stopped siblings
    /// and mirror verified breakpoint state from the active session.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(session) = self.session.as_mut() {
            changed |= session.poll();
        }
        let stop_generations: Vec<u64> = self
            .inactive_sessions
            .iter()
            .map(DebugSession::stop_generation)
            .collect();
        for session in &mut self.inactive_sessions {
            changed |= session.poll();
        }
        let newly_stopped = self
            .inactive_sessions
            .iter()
            .zip(&stop_generations)
            .position(|(session, before)| {
                session.stop_generation() != *before && session.is_stopped()
            });
        if changed {
            if let Some(session) = self.session.as_ref() {
                self.breakpoints = session.breakpoints().clone();
                for scope in session.scopes() {
                    if scope.variables_reference > 0
                        && session.variables().contains_key(&scope.variables_reference)
                    {
                        self.expanded_variables.insert(scope.variables_reference);
                    }
                }
            }
        }

        // `stopAll` tears down sibling processes as soon as any member ends.
        if self.compound_stop_all && !self.compound_stop_requested {
            let any_active = self.is_active();
            let any_ended = self
                .session
                .iter()
                .chain(self.inactive_sessions.iter())
                .any(|session| !session.is_active());
            if any_active && any_ended {
                self.compound_stop_requested = true;
                self.stop_all_session_requests();
                self.status =
                    "A compound debug session ended; stopping the remaining sessions".into();
                changed = true;
            }
        }

        // Prefer a sibling that just reported a new stop so Variables/Call
        // Stack/Console point at that stop. A sibling that was already stopped
        // must not steal focus from an explicit user selection.
        if let Some(index) = newly_stopped {
            if !self.session.as_ref().is_some_and(DebugSession::is_stopped) {
                self.swap_active_session(index);
                changed = true;
            }
        }
        if !self.session.as_ref().is_some_and(DebugSession::is_active) {
            if let Some(index) = self
                .inactive_sessions
                .iter()
                .position(DebugSession::is_active)
            {
                self.swap_active_session(index);
                changed = true;
            }
        }

        if let Some(session) = self.session.as_ref() {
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
        }
        changed
    }

    pub fn take_terminal_requests(&mut self) -> Vec<rc_dap::TerminalLaunchRequest> {
        let mut requests = Vec::new();
        if let Some(session) = self.session.as_mut() {
            requests.extend(session.take_terminal_requests());
        }
        for session in &mut self.inactive_sessions {
            requests.extend(session.take_terminal_requests());
        }
        requests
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
        let selection = session.exception_filters().clone();
        self.exception_filter_selection = Some(selection.clone());
        for sibling in &mut self.inactive_sessions {
            sibling.set_exception_filters(selection.clone());
        }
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
            self.status =
                "The current adapter does not support this exception breakpoint condition".into();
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
                self.status =
                    "The current adapter does not support this exception breakpoint condition"
                        .into();
                return false;
            }
            self.exception_filter_selection = Some(session.exception_filters().clone());
        }
        for sibling in &mut self.inactive_sessions {
            if sibling
                .exception_breakpoint_filters()
                .iter()
                .any(|entry| entry.filter == editor.filter && entry.supports_condition)
            {
                sibling.set_exception_filter_condition(&editor.filter, condition.clone());
            }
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
            format!("Updated exception breakpoint condition: {}", editor.label)
        } else {
            format!("Cleared exception breakpoint condition: {}", editor.label)
        };
        if live_session && !options_supported {
            status
                .push_str("(The adapter does not advertise supportsExceptionFilterOptions; the condition will not be sent in this session)");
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
                .unwrap_or_else(|| "Debugger paused on an exception".into()),
        )
    }

    /// Toggle a line breakpoint and keep every live DAP session synchronized.
    pub fn toggle_breakpoint(&mut self, path: &Path, line: u32) -> bool {
        if let Some(session) = self.session.as_mut() {
            let enabled = session.toggle_breakpoint(path, line);
            self.breakpoints = session.breakpoints().clone();
            let entries = self.breakpoints.get(path).cloned().unwrap_or_default();
            for sibling in &mut self.inactive_sessions {
                sibling.set_breakpoints(path, entries.clone());
            }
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
            for path in &paths {
                session.set_breakpoints(path, Vec::new());
            }
            for sibling in &mut self.inactive_sessions {
                for path in &paths {
                    sibling.set_breakpoints(path, Vec::new());
                }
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
        for sibling in &mut self.inactive_sessions {
            sibling.add_watch(expression);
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
        for session in self
            .session
            .iter_mut()
            .chain(self.inactive_sessions.iter_mut())
        {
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
            self.status = "There is no active debug session".into();
            return false;
        };
        if !session.is_active() {
            self.status = "The debug session has ended; evaluation is unavailable".into();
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
            self.status = format!(
                "No breakpoint on the current line: {}:{line}",
                path.display()
            );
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
        for sibling in &mut self.inactive_sessions {
            sibling.set_breakpoints(&path, entries.clone());
        }
        self.status = if log_message.is_some() {
            format!("Updated logpoint: {}:{line}", path.display())
        } else {
            format!("Updated breakpoint condition: {}:{line}", path.display())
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
        assert!(manager.status.contains("logpoint"));

        assert!(!manager.open_breakpoint_editor(&path, 99));
        let _ = std::fs::remove_dir_all(root);
    }
    #[test]
    fn exception_condition_editor_stores_and_clears_conditions() {
        let root = temp_workspace("exception-condition");
        let mut manager = DebugManager::new(root.clone());
        assert!(!manager.open_exception_condition_editor("uncaught"));
        assert!(manager.status.contains("does not support"));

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
        assert!(manager
            .status
            .contains("Updated exception breakpoint condition"));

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
        assert!(manager
            .status
            .contains("Cleared exception breakpoint condition"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn manager_reports_missing_configs_and_creates_template_without_overwriting() {
        let root = temp_workspace("template");
        let mut manager = DebugManager::new(root.clone());
        assert!(manager.configurations.is_empty());
        let error = manager.start(None).unwrap_err();
        assert!(error.contains("launch configuration"), "{error}");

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

    #[derive(Clone)]
    struct ReleaseGate {
        inner: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    }

    impl ReleaseGate {
        fn new() -> Self {
            Self {
                inner: std::sync::Arc::new((
                    std::sync::Mutex::new(false),
                    std::sync::Condvar::new(),
                )),
            }
        }

        fn release(&self) {
            let (lock, cvar) = &*self.inner;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
    }

    struct HeldReader {
        gate: ReleaseGate,
    }

    /// Serves pre-framed DAP messages only after the gate is released, then
    /// blocks at EOF so the backing service stays open for the test.
    struct ScriptedReader {
        pending: std::io::Cursor<Vec<u8>>,
        gate: ReleaseGate,
    }

    impl ScriptedReader {
        fn new(messages: &[serde_json::Value]) -> (Self, ReleaseGate) {
            let gate = ReleaseGate::new();
            let mut bytes = Vec::new();
            for message in messages {
                rc_dap::write_frame(&mut bytes, message).unwrap();
            }
            (
                Self {
                    pending: std::io::Cursor::new(bytes),
                    gate: gate.clone(),
                },
                gate,
            )
        }
    }

    impl std::io::Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let (lock, cvar) = &*self.gate.inner;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cvar.wait(released).unwrap();
            }
            let read = self.pending.read(buf)?;
            if read > 0 {
                return Ok(read);
            }
            // Hold the stream open after the scripted messages are consumed.
            loop {
                released = cvar.wait(released).unwrap();
            }
        }
    }

    impl std::io::Read for HeldReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            let (lock, cvar) = &*self.gate.inner;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cvar.wait(released).unwrap();
            }
            Ok(0)
        }
    }

    fn held_session(manager: &DebugManager, name: &str) -> (DebugSession, ReleaseGate) {
        let gate = ReleaseGate::new();
        let service = rc_dap::DapService::from_streams(
            HeldReader { gate: gate.clone() },
            std::io::sink(),
            format!("held-{name}"),
            Duration::from_secs(5),
        );
        let config = LaunchConfiguration {
            name: name.into(),
            kind: "fake".into(),
            request: "launch".into(),
            adapter: rc_dap::DebugAdapterSpec::new("held"),
            arguments: serde_json::json!({}),
            stop_on_entry: false,
            pre_launch_task: None,
            post_debug_task: None,
            source: PathBuf::from("launch.json"),
            compound_members: Vec::new(),
            stop_all: false,
        };
        let session = DebugSession::from_service(service, config, manager.breakpoints.clone());
        (session, gate)
    }

    fn scripted_session(
        manager: &DebugManager,
        name: &str,
        messages: &[serde_json::Value],
    ) -> (DebugSession, ReleaseGate) {
        let (reader, gate) = ScriptedReader::new(messages);
        let service = rc_dap::DapService::from_streams(
            reader,
            std::io::sink(),
            format!("scripted-{name}"),
            Duration::from_secs(5),
        );
        let config = LaunchConfiguration {
            name: name.into(),
            kind: "fake".into(),
            request: "launch".into(),
            adapter: rc_dap::DebugAdapterSpec::new("scripted"),
            arguments: serde_json::json!({}),
            stop_on_entry: false,
            pre_launch_task: None,
            post_debug_task: None,
            source: PathBuf::from("launch.json"),
            compound_members: Vec::new(),
            stop_all: false,
        };
        let session = DebugSession::from_service(service, config, manager.breakpoints.clone());
        (session, gate)
    }

    fn poll_until(
        manager: &mut DebugManager,
        label: &str,
        mut predicate: impl FnMut(&DebugManager) -> bool,
    ) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            manager.poll();
            if predicate(manager) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "timed out: {label}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn manager_explicit_session_selection_is_not_stolen_by_already_stopped_sibling() {
        let root = temp_workspace("compound-selection");
        let mut manager = DebugManager::new(root.clone());
        let stopped = serde_json::json!({
            "seq": 1,
            "type": "event",
            "event": "stopped",
            "body": { "reason": "breakpoint", "threadId": 1 }
        });

        // `alpha` stays running behind its gate while `beta` stops first.
        let (alpha, alpha_gate) =
            scripted_session(&manager, "alpha", std::slice::from_ref(&stopped));
        let (beta, beta_gate) = scripted_session(&manager, "beta", std::slice::from_ref(&stopped));
        manager.session = Some(alpha);
        manager.set_secondary_sessions_for_test(vec![beta], Some("Pair"), false);
        beta_gate.release();
        poll_until(&mut manager, "newly stopped beta takes focus", |manager| {
            manager.active_session_name() == Some("beta")
        });
        assert_eq!(manager.session_names(), vec!["beta", "alpha"]);

        // The user switches to the still-running sibling. Later polls with no
        // new stop events must leave that explicit selection alone.
        assert!(manager.select_session(1));
        assert_eq!(manager.active_session_name(), Some("alpha"));
        for _ in 0..5 {
            manager.poll();
            assert_eq!(manager.active_session_name(), Some("alpha"));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!manager.is_stopped());

        // When the selected session stops it remains active and is reported.
        alpha_gate.release();
        poll_until(&mut manager, "selected alpha stops", |manager| {
            manager.is_stopped() && manager.active_session_name() == Some("alpha")
        });
        assert_eq!(manager.session_names(), vec!["alpha", "beta"]);

        alpha_gate.release();
        beta_gate.release();
        manager.reset_session();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn manager_tracks_compound_sessions_selects_active_and_resets_all() {
        let root = temp_workspace("compound-manager");
        let mut manager = DebugManager::new(root.clone());
        let (server, server_gate) = held_session(&manager, "server");
        let (client, client_gate) = held_session(&manager, "client");
        manager.session = Some(server);
        manager.set_secondary_sessions_for_test(vec![client], Some("Full stack"), true);

        assert_eq!(manager.session_count(), 2);
        assert_eq!(manager.session_names(), vec!["server", "client"]);
        assert_eq!(manager.active_session_name(), Some("server"));
        assert!(manager.is_compound());
        assert_eq!(manager.compound_name(), Some("Full stack"));
        assert!(manager.stops_all_on_stop());
        assert!(manager.needs_poll());
        assert!(manager.is_active());

        assert!(manager.select_session(1));
        assert_eq!(manager.session_names(), vec!["client", "server"]);
        assert_eq!(manager.active_session_name(), Some("client"));
        assert!(manager.status.contains("client"));
        assert!(!manager.select_session(2));
        assert!(manager.select_session(0));

        manager.stop_all();
        assert!(manager.status.contains("Stopping all"));
        assert!(manager.compound_stop_requested);
        server_gate.release();
        client_gate.release();
        manager.reset_session();
        assert_eq!(manager.session_count(), 0);
        assert!(manager.inactive_sessions.is_empty());
        assert!(!manager.is_compound());
        assert!(!manager.is_active());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn manager_rejects_unknown_compound_member_before_spawning() {
        let root = temp_workspace("compound-missing");
        let mut manager = DebugManager::new(root.clone());
        let compound = LaunchConfiguration {
            name: "broken".into(),
            kind: "compound".into(),
            request: "launch".into(),
            adapter: rc_dap::DebugAdapterSpec::new(""),
            arguments: serde_json::Value::Null,
            stop_on_entry: false,
            pre_launch_task: None,
            post_debug_task: None,
            source: root.join(".vscode/launch.json"),
            compound_members: vec!["ghost".into()],
            stop_all: true,
        };
        let error = manager.start_prepared(compound).unwrap_err();
        assert!(error.contains("unknown configuration `ghost`"), "{error}");
        assert_eq!(manager.session_count(), 0);
        let _ = std::fs::remove_dir_all(root);
    }
}
