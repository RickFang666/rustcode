//! High-level DAP debug session: handshake, breakpoints, stepping, stack/variables,
//! debug console, watches, and adapter reverse requests.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::launch::LaunchConfiguration;
use crate::{DapEvent, DapService};

/// Maximum bytes retained in the debug console.
pub const DEBUG_OUTPUT_LIMIT_BYTES: usize = 1_000_000;
const DEBUG_OUTPUT_LIMIT_LINES: usize = 2_000;
const DEFAULT_STACK_LEVELS: u64 = 50;

/// A source breakpoint tracked by the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breakpoint {
    pub line: u32,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    pub log_message: Option<String>,
    pub verified: Option<bool>,
    pub message: Option<String>,
    /// Adapter-assigned breakpoint id, used by `breakpoint` events.
    pub id: Option<u64>,
}

impl Breakpoint {
    pub fn new(line: u32) -> Self {
        Self {
            line,
            condition: None,
            hit_condition: None,
            log_message: None,
            verified: None,
            message: None,
            id: None,
        }
    }
}

/// Source path to line-sorted breakpoint list.
pub type BreakpointMap = BTreeMap<PathBuf, Vec<Breakpoint>>;

/// Toggle one line in a breakpoint map. Empty vectors are retained so an
/// active adapter can receive `setBreakpoints` with an empty list on removal.
pub fn toggle_breakpoint(breakpoints: &mut BreakpointMap, path: &Path, line: u32) -> bool {
    if line == 0 {
        return false;
    }
    let entries = breakpoints.entry(path.to_path_buf()).or_default();
    if let Some(index) = entries.iter().position(|entry| entry.line == line) {
        entries.remove(index);
        false
    } else {
        entries.push(Breakpoint::new(line));
        entries.sort_by_key(|entry| entry.line);
        true
    }
}

pub fn has_breakpoint(breakpoints: &BreakpointMap, path: &Path, line: u32) -> bool {
    breakpoints
        .get(path)
        .is_some_and(|entries| entries.iter().any(|entry| entry.line == line))
}

/// Observable lifecycle state of a debug session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugState {
    Starting,
    Configuring,
    Running,
    Stopped {
        thread_id: u64,
        reason: String,
        description: Option<String>,
    },
    Terminated {
        exit_code: Option<i64>,
    },
    Failed(String),
}

impl DebugState {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Configuring | Self::Running | Self::Stopped { .. }
        )
    }

    pub fn is_stopped(&self) -> bool {
        matches!(self, Self::Stopped { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleCategory {
    Console,
    Stdout,
    Stderr,
    Important,
    Telemetry,
    System,
}

impl ConsoleCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::Important => "important",
            Self::Telemetry => "telemetry",
            Self::System => "system",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleLine {
    pub category: ConsoleCategory,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    pub id: u64,
    pub name: String,
    pub source_path: Option<PathBuf>,
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub name: String,
    pub variables_reference: u64,
    pub expensive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub type_name: Option<String>,
    pub evaluate_name: Option<String>,
    pub variables_reference: u64,
    pub named_variables: Option<u64>,
    pub indexed_variables: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineValue {
    /// One-based source line.
    pub line: u32,
    pub column: Option<u32>,
    pub value: String,
    pub type_name: Option<String>,
    pub variable_name: Option<String>,
    pub expression: Option<String>,
}

impl InlineValue {
    pub fn display_text(&self) -> String {
        let label = self
            .variable_name
            .as_deref()
            .or(self.expression.as_deref())
            .filter(|value| !value.trim().is_empty());
        match label {
            Some(label) if !self.value.trim_start().starts_with(label) => {
                format!("{label} = {}", self.value)
            }
            _ => self.value.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchEntry {
    pub id: u64,
    pub expression: String,
    pub value: Option<String>,
    pub type_name: Option<String>,
    pub error: Option<String>,
    pub pending: bool,
    pub variables_reference: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLaunchRequest {
    pub kind: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<PathBuf>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionBreakpointFilter {
    pub filter: String,
    pub label: String,
    pub description: Option<String>,
    pub condition_description: Option<String>,
    pub default: bool,
    pub supports_condition: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExceptionInfo {
    pub exception_id: String,
    pub description: Option<String>,
    pub break_mode: Option<String>,
    pub message: Option<String>,
    pub type_name: Option<String>,
    pub full_type_name: Option<String>,
    pub stack_trace: Option<String>,
}

impl ExceptionInfo {
    /// Compact label used by the sidebar exception banner.
    pub fn summary(&self) -> String {
        let primary = self
            .description
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                self.message
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
            })
            .unwrap_or(self.exception_id.as_str());
        let type_name = self
            .type_name
            .as_deref()
            .or(self.full_type_name.as_deref())
            .filter(|value| !value.trim().is_empty());
        match type_name {
            Some(type_name) if !primary.contains(type_name) => format!("{type_name}: {primary}"),
            _ => primary.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugCapabilities {
    pub supports_configuration_done_request: bool,
    pub supports_terminate_request: bool,
    pub supports_restart_request: bool,
    pub supports_step_back: bool,
    pub supports_set_variable: bool,
    pub supports_conditional_breakpoints: bool,
    pub supports_hit_conditional_breakpoints: bool,
    pub supports_log_points: bool,
    pub supports_evaluate_for_hovers: bool,
    pub supports_exception_filter_options: bool,
    pub supports_pause_request: bool,
    pub exception_breakpoint_filters: Vec<ExceptionBreakpointFilter>,
}

impl Default for DebugCapabilities {
    fn default() -> Self {
        Self {
            supports_configuration_done_request: false,
            supports_terminate_request: false,
            supports_restart_request: false,
            supports_step_back: false,
            supports_set_variable: false,
            supports_conditional_breakpoints: false,
            supports_hit_conditional_breakpoints: false,
            supports_log_points: false,
            supports_evaluate_for_hovers: false,
            supports_exception_filter_options: false,
            supports_pause_request: true,
            exception_breakpoint_filters: Vec::new(),
        }
    }
}

impl DebugCapabilities {
    fn update(&mut self, body: &Value) {
        fn set(body: &Value, key: &str, target: &mut bool) {
            if let Some(value) = body.get(key).and_then(Value::as_bool) {
                *target = value;
            }
        }
        set(
            body,
            "supportsConfigurationDoneRequest",
            &mut self.supports_configuration_done_request,
        );
        set(
            body,
            "supportsTerminateRequest",
            &mut self.supports_terminate_request,
        );
        set(
            body,
            "supportsRestartRequest",
            &mut self.supports_restart_request,
        );
        set(body, "supportsStepBack", &mut self.supports_step_back);
        set(body, "supportsSetVariable", &mut self.supports_set_variable);
        set(
            body,
            "supportsConditionalBreakpoints",
            &mut self.supports_conditional_breakpoints,
        );
        set(
            body,
            "supportsHitConditionalBreakpoints",
            &mut self.supports_hit_conditional_breakpoints,
        );
        set(body, "supportsLogPoints", &mut self.supports_log_points);
        set(
            body,
            "supportsEvaluateForHovers",
            &mut self.supports_evaluate_for_hovers,
        );
        set(
            body,
            "supportsExceptionFilterOptions",
            &mut self.supports_exception_filter_options,
        );
        let pause = body
            .get("supportsPauseRequest")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        self.supports_pause_request = pause;
        if let Some(filters) = body
            .get("exceptionBreakpointFilters")
            .and_then(Value::as_array)
        {
            self.exception_breakpoint_filters = filters
                .iter()
                .filter_map(|entry| {
                    let filter = entry.get("filter").and_then(Value::as_str)?;
                    if filter.trim().is_empty() {
                        return None;
                    }
                    Some(ExceptionBreakpointFilter {
                        filter: filter.to_string(),
                        label: entry
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or(filter)
                            .to_string(),
                        description: non_empty_string(entry.get("description")),
                        condition_description: non_empty_string(entry.get("conditionDescription")),
                        default: entry
                            .get("default")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        supports_condition: entry
                            .get("supportsCondition")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect();
        }
    }
}

#[derive(Debug)]
enum Pending {
    Initialize,
    Launch,
    ConfigurationDone,
    SetBreakpoints { path: PathBuf, revision: u64 },
    SetExceptionBreakpoints,
    ExceptionInfo { thread_id: u64 },
    InlineValues { frame_id: u64, generation: u64 },
    Threads,
    StackTrace { thread_id: u64, generation: u64 },
    Scopes { frame_id: u64, generation: u64 },
    Variables { reference: u64, generation: u64 },
    Continue,
    Pause,
    Next,
    StepIn,
    StepOut,
    Terminate,
    Disconnect,
    Evaluate { watch_id: Option<u64>, repl: bool },
}

/// A complete debug session over a [`DapService`].
#[derive(Debug)]
pub struct DebugSession {
    service: Option<DapService>,
    config: LaunchConfiguration,
    state: DebugState,
    capabilities: DebugCapabilities,
    last_error: Option<String>,
    next_request_id: u64,
    pending: HashMap<u64, Pending>,
    initialize_responded: bool,
    initialized_event: bool,
    launch_sent: bool,
    launch_responded: bool,
    configuration_sync_started: bool,
    configuration_done_sent: bool,
    configuration_done_responded: bool,
    stopping: bool,
    disconnect_sent: bool,
    terminated_event: bool,
    exit_code: Option<i64>,
    breakpoints: BreakpointMap,
    breakpoint_revisions: HashMap<PathBuf, u64>,
    exception_filters: BTreeSet<String>,
    exception_conditions: BTreeMap<String, String>,
    exception_filters_customized: bool,
    exception_info: Option<ExceptionInfo>,
    inline_values: Vec<InlineValue>,
    inline_values_unavailable: bool,
    stop_generation: u64,
    stopped_thread: Option<u64>,
    selected_thread: Option<u64>,
    selected_frame: Option<u64>,
    stack_generation: u64,
    scope_generation: u64,
    threads: Vec<Thread>,
    stack_frames: Vec<StackFrame>,
    scopes: Vec<Scope>,
    variables: BTreeMap<u64, Vec<Variable>>,
    console: Vec<ConsoleLine>,
    console_bytes: usize,
    watches: Vec<WatchEntry>,
    next_watch_id: u64,
    terminal_requests: Vec<TerminalLaunchRequest>,
}

impl DebugSession {
    /// Spawn the configured debug adapter and begin initialization.
    pub fn spawn(
        config: LaunchConfiguration,
        breakpoints: BreakpointMap,
        request_timeout: Duration,
    ) -> Result<Self, String> {
        let service = DapService::spawn_with_timeout_and_env(
            &config.adapter.command,
            &config.adapter.args,
            config.adapter.cwd.as_deref(),
            &config.adapter.env,
            request_timeout,
        )?;
        Ok(Self::from_service(service, config, breakpoints))
    }

    /// Create a session over an existing service (also used by embedding/tests).
    pub fn from_service(
        service: DapService,
        config: LaunchConfiguration,
        breakpoints: BreakpointMap,
    ) -> Self {
        let mut session = Self {
            service: Some(service),
            config,
            state: DebugState::Starting,
            capabilities: DebugCapabilities::default(),
            last_error: None,
            next_request_id: 1,
            pending: HashMap::new(),
            initialize_responded: false,
            initialized_event: false,
            launch_sent: false,
            launch_responded: false,
            configuration_sync_started: false,
            configuration_done_sent: false,
            configuration_done_responded: false,
            stopping: false,
            disconnect_sent: false,
            terminated_event: false,
            exit_code: None,
            breakpoints,
            breakpoint_revisions: HashMap::new(),
            exception_filters: BTreeSet::new(),
            exception_conditions: BTreeMap::new(),
            exception_filters_customized: false,
            exception_info: None,
            inline_values: Vec::new(),
            inline_values_unavailable: false,
            stop_generation: 0,
            stopped_thread: None,
            selected_thread: None,
            selected_frame: None,
            stack_generation: 0,
            scope_generation: 0,
            threads: Vec::new(),
            stack_frames: Vec::new(),
            scopes: Vec::new(),
            variables: BTreeMap::new(),
            console: Vec::new(),
            console_bytes: 0,
            watches: Vec::new(),
            next_watch_id: 1,
            terminal_requests: Vec::new(),
        };
        let kind = session.config.kind.clone();
        let args = json!({
            "clientID": "rustcode",
            "clientName": "RustCode",
            "adapterID": kind,
            "pathFormat": "path",
            "linesStartAt1": true,
            "columnsStartAt1": true,
            "supportsVariableType": true,
            "supportsVariablePaging": false,
            "supportsRunInTerminalRequest": true,
            "supportsMemoryReferences": false,
            "supportsProgressReporting": false,
            "supportsInvalidatedEvent": true,
            "supportsInlineValues": true,
        });
        if !session.send_request("initialize", args, Pending::Initialize) {
            session.fail("failed to send DAP initialize request");
        }
        session
    }

    pub fn config(&self) -> &LaunchConfiguration {
        &self.config
    }

    pub fn state(&self) -> &DebugState {
        &self.state
    }

    pub fn capabilities(&self) -> &DebugCapabilities {
        &self.capabilities
    }

    pub fn exception_breakpoint_filters(&self) -> &[ExceptionBreakpointFilter] {
        &self.capabilities.exception_breakpoint_filters
    }

    pub fn exception_filters(&self) -> &BTreeSet<String> {
        &self.exception_filters
    }

    pub fn exception_filter_condition(&self, filter: &str) -> Option<&str> {
        self.exception_conditions.get(filter).map(String::as_str)
    }

    /// Update a condition for an adapter filter that advertises `supportsCondition`.
    pub fn set_exception_filter_condition(
        &mut self,
        filter: &str,
        condition: Option<String>,
    ) -> bool {
        let filters_known = !self.capabilities.exception_breakpoint_filters.is_empty();
        if filters_known
            && !self
                .capabilities
                .exception_breakpoint_filters
                .iter()
                .any(|entry| entry.filter == filter && entry.supports_condition)
        {
            return false;
        }
        let condition = condition.filter(|value| !value.is_empty());
        match condition {
            Some(condition) => {
                self.exception_conditions
                    .insert(filter.to_string(), condition);
            }
            None => {
                self.exception_conditions.remove(filter);
            }
        }
        if self.live_exception_sync_ready() {
            let _ = self.send_set_exception_breakpoints();
        }
        true
    }

    pub fn exception_info(&self) -> Option<&ExceptionInfo> {
        self.exception_info.as_ref()
    }

    pub fn inline_values(&self) -> &[InlineValue] {
        &self.inline_values
    }

    /// Enable or disable one adapter-advertised exception filter.
    pub fn toggle_exception_filter(&mut self, filter: &str) -> bool {
        if !self
            .capabilities
            .exception_breakpoint_filters
            .iter()
            .any(|entry| entry.filter == filter)
        {
            return false;
        }
        let enabled = if self.exception_filters.remove(filter) {
            false
        } else {
            self.exception_filters.insert(filter.to_string());
            true
        };
        self.exception_filters_customized = true;
        if self.live_exception_sync_ready() {
            let _ = self.send_set_exception_breakpoints();
        }
        enabled
    }

    /// Replace the selected exception filter set before or during a session.
    pub fn set_exception_filters(&mut self, filters: BTreeSet<String>) {
        self.exception_filters = filters;
        self.exception_filters_customized = true;
        if self.live_exception_sync_ready() {
            let _ = self.send_set_exception_breakpoints();
        }
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// Whether the adapter transport is still open (including disconnect cleanup).
    pub fn has_service(&self) -> bool {
        self.service.is_some()
    }

    pub fn is_stopped(&self) -> bool {
        self.state.is_stopped()
    }

    /// Monotonic counter incremented on every adapter `stopped` event.
    pub fn stop_generation(&self) -> u64 {
        self.stop_generation
    }

    pub fn breakpoints(&self) -> &BreakpointMap {
        &self.breakpoints
    }

    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    pub fn stack_frames(&self) -> &[StackFrame] {
        &self.stack_frames
    }

    pub fn selected_thread(&self) -> Option<u64> {
        self.selected_thread
    }

    pub fn selected_frame(&self) -> Option<u64> {
        self.selected_frame
    }

    pub fn scopes(&self) -> &[Scope] {
        &self.scopes
    }

    pub fn variables(&self) -> &BTreeMap<u64, Vec<Variable>> {
        &self.variables
    }

    pub fn console(&self) -> &[ConsoleLine] {
        &self.console
    }

    /// Clear the bounded debug console buffer.
    pub fn clear_console(&mut self) {
        self.console.clear();
        self.console_bytes = 0;
    }

    pub fn watches(&self) -> &[WatchEntry] {
        &self.watches
    }

    /// Drain adapter `runInTerminal` requests so the UI can create real tabs.
    pub fn take_terminal_requests(&mut self) -> Vec<TerminalLaunchRequest> {
        std::mem::take(&mut self.terminal_requests)
    }

    /// Drain all pending service events. Returns true when at least one was handled.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            let event = self.service.as_ref().and_then(DapService::try_recv);
            let Some(event) = event else {
                break;
            };
            changed = true;
            self.handle_event(event);
        }
        changed
    }

    /// Update one source's breakpoint list; sends `setBreakpoints` when live.
    pub fn set_breakpoints(&mut self, path: &Path, mut breakpoints: Vec<Breakpoint>) -> bool {
        breakpoints.retain(|entry| entry.line > 0);
        breakpoints.sort_by_key(|entry| entry.line);
        let revision = self
            .breakpoint_revisions
            .entry(path.to_path_buf())
            .or_default();
        *revision = revision.wrapping_add(1);
        let revision = *revision;
        self.breakpoints.insert(path.to_path_buf(), breakpoints);
        if self.live_breakpoint_sync_ready() {
            self.send_set_breakpoints(path, revision)
        } else {
            true
        }
    }

    /// Toggle a line breakpoint and synchronize it with a live adapter.
    pub fn toggle_breakpoint(&mut self, path: &Path, line: u32) -> bool {
        let enabled = toggle_breakpoint(&mut self.breakpoints, path, line);
        if self.live_breakpoint_sync_ready() {
            let revision = self
                .breakpoint_revisions
                .entry(path.to_path_buf())
                .or_default();
            *revision = revision.wrapping_add(1);
            let revision = *revision;
            let _ = self.send_set_breakpoints(path, revision);
        }
        enabled
    }

    pub fn continue_debug(&mut self) -> bool {
        let Some(thread_id) = self.current_thread_id() else {
            self.push_console(ConsoleCategory::System, "无法继续：当前没有可用的线程 ID\n");
            return false;
        };
        self.send_request(
            "continue",
            json!({ "threadId": thread_id }),
            Pending::Continue,
        )
    }

    pub fn pause(&mut self) -> bool {
        if !self.capabilities.supports_pause_request || !self.is_active() {
            return false;
        }
        let Some(thread_id) = self.current_thread_id() else {
            return false;
        };
        self.send_request("pause", json!({ "threadId": thread_id }), Pending::Pause)
    }

    pub fn step_over(&mut self) -> bool {
        let Some(thread_id) = self.current_thread_id() else {
            return false;
        };
        self.send_request("next", json!({ "threadId": thread_id }), Pending::Next)
    }

    pub fn step_into(&mut self) -> bool {
        let Some(thread_id) = self.current_thread_id() else {
            return false;
        };
        self.send_request("stepIn", json!({ "threadId": thread_id }), Pending::StepIn)
    }

    pub fn step_out(&mut self) -> bool {
        let Some(thread_id) = self.current_thread_id() else {
            return false;
        };
        self.send_request(
            "stepOut",
            json!({ "threadId": thread_id }),
            Pending::StepOut,
        )
    }

    /// Request termination or disconnection. Repeated calls are idempotent.
    pub fn stop(&mut self) {
        if matches!(
            self.state,
            DebugState::Terminated { .. } | DebugState::Failed(_)
        ) {
            return;
        }
        self.stopping = true;
        if self.capabilities.supports_terminate_request
            && (self.initialized_event || self.launch_sent)
            && self.send_request("terminate", json!({}), Pending::Terminate)
        {
            self.state = DebugState::Terminated {
                exit_code: self.exit_code,
            };
            return;
        }
        let _ = self.send_disconnect(true);
        self.state = DebugState::Terminated {
            exit_code: self.exit_code,
        };
    }

    pub fn select_thread(&mut self, thread_id: u64) -> bool {
        if !self.state.is_stopped() {
            return false;
        }
        self.request_stack_trace(thread_id);
        true
    }

    pub fn select_frame(&mut self, frame_id: u64) -> bool {
        if !self.state.is_stopped() || !self.stack_frames.iter().any(|frame| frame.id == frame_id) {
            return false;
        }
        self.selected_frame = Some(frame_id);
        self.request_scopes(frame_id);
        let _ = self.request_inline_values(frame_id);
        true
    }

    /// Request a variablesReference (used to expand scopes and nested variables).
    pub fn request_variables(&mut self, reference: u64) -> bool {
        if reference == 0 || !self.is_active() {
            return false;
        }
        let generation = self.scope_generation;
        self.request_variables_in_generation(reference, generation)
    }

    pub fn add_watch(&mut self, expression: &str) -> bool {
        let expression = expression.trim();
        if expression.is_empty()
            || self
                .watches
                .iter()
                .any(|entry| entry.expression == expression)
        {
            return false;
        }
        let id = self.next_watch_id;
        self.next_watch_id = self.next_watch_id.saturating_add(1);
        self.watches.push(WatchEntry {
            id,
            expression: expression.to_string(),
            value: None,
            type_name: None,
            error: None,
            pending: true,
            variables_reference: 0,
        });
        if self.state.is_stopped() {
            self.evaluate_watch(id, expression);
        }
        true
    }

    pub fn remove_watch(&mut self, id: u64) -> bool {
        let before = self.watches.len();
        self.watches.retain(|entry| entry.id != id);
        self.watches.len() != before
    }

    /// Re-evaluate all watches against the selected stack frame.
    pub fn refresh_watches(&mut self) {
        if !self.is_active() {
            return;
        }
        let watches: Vec<(u64, String)> = self
            .watches
            .iter()
            .map(|entry| (entry.id, entry.expression.clone()))
            .collect();
        for (id, expression) in watches {
            self.evaluate_watch(id, &expression);
        }
    }

    /// Evaluate a Debug Console REPL expression.
    pub fn evaluate_repl(&mut self, expression: &str) -> bool {
        let expression = expression.trim();
        if expression.is_empty() || !self.is_active() {
            return false;
        }
        self.push_console(ConsoleCategory::System, &format!("> {expression}\n"));
        let mut arguments = json!({ "expression": expression, "context": "repl" });
        if self.state.is_stopped() {
            if let Some(frame_id) = self.selected_frame {
                arguments["frameId"] = json!(frame_id);
            }
        }
        self.send_request(
            "evaluate",
            arguments,
            Pending::Evaluate {
                watch_id: None,
                repl: true,
            },
        )
    }

    fn current_thread_id(&self) -> Option<u64> {
        self.stopped_thread
            .or(self.selected_thread)
            .or_else(|| self.threads.first().map(|thread| thread.id))
    }

    fn live_breakpoint_sync_ready(&self) -> bool {
        self.is_active()
            && self.launch_sent
            && (self.initialized_event || self.launch_responded)
            && !self.stopping
            && self.service.is_some()
    }

    fn live_exception_sync_ready(&self) -> bool {
        self.is_active() && self.initialized_event && !self.stopping && self.service.is_some()
    }

    fn send_set_exception_breakpoints(&mut self) -> bool {
        let arguments = if self.capabilities.supports_exception_filter_options {
            let filter_options = self
                .exception_filters
                .iter()
                .map(|filter| {
                    let mut option = json!({ "filterId": filter });
                    if let Some(condition) = self.exception_conditions.get(filter) {
                        option["condition"] = json!(condition);
                    }
                    option
                })
                .collect::<Vec<_>>();
            json!({ "filters": [], "filterOptions": filter_options })
        } else {
            let filters: Vec<&str> = self.exception_filters.iter().map(String::as_str).collect();
            json!({ "filters": filters })
        };
        self.send_request(
            "setExceptionBreakpoints",
            arguments,
            Pending::SetExceptionBreakpoints,
        )
    }

    fn send_set_breakpoints(&mut self, path: &Path, revision: u64) -> bool {
        let entries = self.breakpoints.get(path).cloned().unwrap_or_default();
        let request_breakpoints: Vec<Value> = entries
            .iter()
            .map(|entry| {
                let mut item = json!({ "line": entry.line });
                if let Some(condition) = &entry.condition {
                    item["condition"] = json!(condition);
                }
                if let Some(hit_condition) = &entry.hit_condition {
                    item["hitCondition"] = json!(hit_condition);
                }
                if let Some(log_message) = &entry.log_message {
                    item["logMessage"] = json!(log_message);
                }
                item
            })
            .collect();
        let lines: Vec<u32> = entries.iter().map(|entry| entry.line).collect();
        let mut source = json!({ "path": path.to_string_lossy() });
        if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            source["name"] = json!(name);
        }
        let arguments = json!({
            "source": source,
            "breakpoints": request_breakpoints,
            "lines": lines,
        });
        self.send_request(
            "setBreakpoints",
            arguments,
            Pending::SetBreakpoints {
                path: path.to_path_buf(),
                revision,
            },
        )
    }

    fn send_request(&mut self, command: &str, arguments: Value, pending: Pending) -> bool {
        let Some(service) = self.service.as_ref() else {
            return false;
        };
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1);
        if std::env::var_os("RUSTCODE_DAP_TRACE").is_some() {
            eprintln!("[DAP ->] request id={id} command={command} args={arguments}");
        }
        if service.request(id, command, arguments) {
            self.pending.insert(id, pending);
            true
        } else {
            false
        }
    }

    fn send_disconnect(&mut self, terminate_debuggee: bool) -> bool {
        if self.disconnect_sent || self.service.is_none() {
            return false;
        }
        self.disconnect_sent = true;
        let sent = self.send_request(
            "disconnect",
            json!({
                "restart": false,
                "terminateDebuggee": terminate_debuggee,
            }),
            Pending::Disconnect,
        );
        if !sent {
            self.disconnect_sent = false;
        }
        sent
    }

    fn request_threads(&mut self) -> bool {
        self.send_request("threads", json!({}), Pending::Threads)
    }

    fn request_stack_trace(&mut self, thread_id: u64) -> bool {
        self.stack_generation = self.stack_generation.wrapping_add(1);
        self.scope_generation = self.scope_generation.wrapping_add(1);
        let generation = self.stack_generation;
        self.selected_thread = Some(thread_id);
        self.selected_frame = None;
        self.stack_frames.clear();
        self.scopes.clear();
        self.variables.clear();
        self.send_request(
            "stackTrace",
            json!({
                "threadId": thread_id,
                "startFrame": 0,
                "levels": DEFAULT_STACK_LEVELS,
            }),
            Pending::StackTrace {
                thread_id,
                generation,
            },
        )
    }

    fn request_scopes(&mut self, frame_id: u64) -> bool {
        self.scope_generation = self.scope_generation.wrapping_add(1);
        let generation = self.scope_generation;
        self.scopes.clear();
        self.variables.clear();
        self.send_request(
            "scopes",
            json!({ "frameId": frame_id }),
            Pending::Scopes {
                frame_id,
                generation,
            },
        )
    }

    fn request_inline_values(&mut self, frame_id: u64) -> bool {
        if self.inline_values_unavailable || !self.state.is_stopped() {
            return false;
        }
        let generation = self.stack_generation;
        self.send_request(
            "inlineValues",
            json!({
                "frameId": frame_id,
                "stoppedLocation": {
                    "start": { "line": 1, "character": 0 },
                    "end": { "line": 2147483647, "character": 2147483647 }
                }
            }),
            Pending::InlineValues {
                frame_id,
                generation,
            },
        )
    }

    fn request_variables_in_generation(&mut self, reference: u64, generation: u64) -> bool {
        self.send_request(
            "variables",
            json!({ "variablesReference": reference }),
            Pending::Variables {
                reference,
                generation,
            },
        )
    }

    fn evaluate_watch(&mut self, watch_id: u64, expression: &str) -> bool {
        let mut arguments = json!({ "expression": expression, "context": "watch" });
        if let Some(frame_id) = self.selected_frame {
            arguments["frameId"] = json!(frame_id);
        }
        self.send_request(
            "evaluate",
            arguments,
            Pending::Evaluate {
                watch_id: Some(watch_id),
                repl: false,
            },
        )
    }

    fn handle_event(&mut self, event: DapEvent) {
        if std::env::var_os("RUSTCODE_DAP_TRACE").is_some() {
            match &event {
                DapEvent::Response {
                    id,
                    command,
                    result,
                    ..
                } => eprintln!(
                    "[DAP <-] response id={id} command={command} success={}",
                    result.is_ok()
                ),
                DapEvent::Event { event, body } => {
                    eprintln!("[DAP <-] event={event} body={body}")
                }
                DapEvent::ReverseRequest { command, .. } => {
                    eprintln!("[DAP <-] reverse={command}")
                }
                DapEvent::Error(error) => eprintln!("[DAP <-] error={error}"),
                DapEvent::Closed => eprintln!("[DAP <-] closed"),
            }
        }
        match event {
            DapEvent::Response {
                id,
                command,
                result,
                ..
            } => self.handle_response(id, command, result),
            DapEvent::Event { event, body } => self.handle_adapter_event(&event, &body),
            DapEvent::ReverseRequest {
                seq,
                command,
                arguments,
            } => self.handle_reverse_request(seq, command, arguments),
            DapEvent::Error(error) => {
                self.last_error = Some(error.clone());
                self.push_console(
                    ConsoleCategory::Stderr,
                    &format!("Debug adapter error: {error}\n"),
                );
            }
            DapEvent::Closed => self.handle_closed(),
        }
    }

    fn handle_response(&mut self, id: u64, command: String, result: Result<Value, String>) {
        let Some(pending) = self.pending.remove(&id) else {
            return;
        };
        match result {
            Ok(body) => self.handle_response_success(pending, body),
            Err(error) => self.handle_response_error(pending, &command, error),
        }
    }

    fn handle_response_success(&mut self, pending: Pending, body: Value) {
        match pending {
            Pending::Initialize => {
                self.initialize_responded = true;
                self.capabilities.update(&body);
                if !self.exception_filters_customized {
                    self.exception_filters = self
                        .capabilities
                        .exception_breakpoint_filters
                        .iter()
                        .filter(|filter| filter.default)
                        .map(|filter| filter.filter.clone())
                        .collect();
                }
                let arguments = self.config.arguments.clone();
                let command = self.config.request.clone();
                if self.send_request(&command, arguments, Pending::Launch) {
                    self.launch_sent = true;
                    if matches!(self.state, DebugState::Starting) {
                        self.state = DebugState::Configuring;
                    }
                    self.maybe_sync_configuration();
                } else {
                    self.fail("failed to send DAP launch/attach request");
                }
            }
            Pending::Launch => {
                self.launch_responded = true;
                self.maybe_sync_configuration();
                self.maybe_mark_running();
            }
            Pending::ConfigurationDone => {
                self.configuration_done_responded = true;
                self.maybe_mark_running();
            }
            Pending::SetBreakpoints { path, revision } => {
                if self.breakpoint_revisions.get(&path).copied().unwrap_or(0) != revision {
                    return;
                }
                let response_breakpoints = body
                    .get("breakpoints")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if let Some(entries) = self.breakpoints.get_mut(&path) {
                    for (index, entry) in entries.iter_mut().enumerate() {
                        if let Some(item) = response_breakpoints.get(index) {
                            entry.verified = item.get("verified").and_then(Value::as_bool);
                            entry.id = item.get("id").and_then(Value::as_u64);
                            entry.message = item
                                .get("message")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                        } else {
                            entry.verified = Some(false);
                        }
                    }
                }
            }
            Pending::SetExceptionBreakpoints => {}
            Pending::ExceptionInfo { thread_id } => {
                if self.state.is_stopped() && self.stopped_thread == Some(thread_id) {
                    self.exception_info = Some(parse_exception_info(&body));
                }
            }
            Pending::InlineValues {
                frame_id,
                generation,
            } => {
                if generation == self.stack_generation
                    && self.selected_frame == Some(frame_id)
                    && self.state.is_stopped()
                {
                    self.inline_values = parse_inline_values(&body);
                }
            }
            Pending::Threads => {
                self.threads = parse_threads(&body);
                if self.state.is_stopped()
                    && self.stack_frames.is_empty()
                    && self.selected_thread.is_none()
                {
                    if let Some(thread_id) = self
                        .stopped_thread
                        .or_else(|| self.threads.first().map(|thread| thread.id))
                    {
                        self.request_stack_trace(thread_id);
                    }
                }
            }
            Pending::StackTrace {
                thread_id,
                generation,
            } => {
                if generation != self.stack_generation {
                    return;
                }
                self.stack_frames = parse_stack_frames(&body);
                self.selected_thread = Some(thread_id);
                if let Some(frame) = self.stack_frames.first() {
                    let frame_id = frame.id;
                    self.selected_frame = Some(frame_id);
                    self.request_scopes(frame_id);
                    let _ = self.request_inline_values(frame_id);
                } else {
                    self.selected_frame = None;
                    self.scopes.clear();
                    self.variables.clear();
                }
                self.refresh_watches();
            }
            Pending::Scopes {
                frame_id,
                generation,
            } => {
                if generation != self.scope_generation || self.selected_frame != Some(frame_id) {
                    return;
                }
                self.scopes = parse_scopes(&body);
                self.variables.clear();
                let references: Vec<u64> = self
                    .scopes
                    .iter()
                    .map(|scope| scope.variables_reference)
                    .filter(|reference| *reference > 0)
                    .collect();
                for reference in references {
                    self.request_variables_in_generation(reference, generation);
                }
            }
            Pending::Variables {
                reference,
                generation,
            } => {
                if generation != self.scope_generation {
                    return;
                }
                self.variables.insert(reference, parse_variables(&body));
            }
            Pending::Continue | Pending::Next | Pending::StepIn | Pending::StepOut => {
                if !matches!(
                    self.state,
                    DebugState::Failed(_) | DebugState::Terminated { .. }
                ) {
                    self.mark_running();
                }
            }
            Pending::Pause => {}
            Pending::Terminate => {
                let _ = self.send_disconnect(false);
            }
            Pending::Disconnect => {
                if !matches!(self.state, DebugState::Failed(_)) {
                    self.state = DebugState::Terminated {
                        exit_code: self.exit_code,
                    };
                }
                self.service.take();
            }
            Pending::Evaluate { watch_id, repl } => {
                let result = body
                    .get("result")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let type_name = body.get("type").and_then(Value::as_str).map(str::to_string);
                let variables_reference = body
                    .get("variablesReference")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if let Some(watch_id) = watch_id {
                    if let Some(entry) = self.watches.iter_mut().find(|entry| entry.id == watch_id)
                    {
                        entry.pending = false;
                        entry.value = Some(result.clone());
                        entry.type_name = type_name;
                        entry.error = None;
                        entry.variables_reference = variables_reference;
                    }
                }
                if repl {
                    self.push_console(ConsoleCategory::Console, &ensure_newline(&result));
                }
            }
        }
    }

    fn handle_response_error(&mut self, pending: Pending, command: &str, error: String) {
        match pending {
            Pending::Initialize | Pending::Launch | Pending::ConfigurationDone => {
                self.fail(&format!("DAP `{command}` failed: {error}"));
                self.stopping = true;
                let _ = self.send_disconnect(true);
            }
            Pending::SetExceptionBreakpoints => {
                self.push_console(
                    ConsoleCategory::Stderr,
                    &format!("setExceptionBreakpoints failed: {error}\n"),
                );
            }
            Pending::SetBreakpoints { path, revision } => {
                if self.breakpoint_revisions.get(&path).copied().unwrap_or(0) == revision {
                    if let Some(entries) = self.breakpoints.get_mut(&path) {
                        for entry in entries {
                            entry.verified = Some(false);
                            entry.message = Some(error.clone());
                        }
                    }
                }
                self.push_console(
                    ConsoleCategory::Stderr,
                    &format!("setBreakpoints failed: {error}\n"),
                );
            }
            Pending::InlineValues { .. } => {
                self.inline_values_unavailable = true;
                self.inline_values.clear();
            }
            Pending::Evaluate { watch_id, repl } => {
                if let Some(watch_id) = watch_id {
                    if let Some(entry) = self.watches.iter_mut().find(|entry| entry.id == watch_id)
                    {
                        entry.pending = false;
                        entry.value = None;
                        entry.error = Some(error.clone());
                    }
                } else if repl {
                    self.push_console(
                        ConsoleCategory::Stderr,
                        &format!("evaluate failed: {error}\n"),
                    );
                }
            }
            Pending::Terminate => {
                self.push_console(
                    ConsoleCategory::Stderr,
                    &format!("terminate failed: {error}\n"),
                );
                let _ = self.send_disconnect(true);
            }
            Pending::Disconnect => {
                self.last_error = Some(error.clone());
                self.service.take();
            }
            Pending::Threads
            | Pending::ExceptionInfo { .. }
            | Pending::StackTrace { .. }
            | Pending::Scopes { .. }
            | Pending::Variables { .. }
            | Pending::Continue
            | Pending::Pause
            | Pending::Next
            | Pending::StepIn
            | Pending::StepOut => {
                if !matches!(
                    self.state,
                    DebugState::Terminated { .. } | DebugState::Failed(_)
                ) {
                    self.push_console(
                        ConsoleCategory::Stderr,
                        &format!("{command} failed: {error}\n"),
                    );
                }
            }
        }
    }

    fn maybe_sync_configuration(&mut self) {
        if self.configuration_sync_started
            || !self.launch_sent
            || !(self.initialized_event || self.launch_responded)
            || self.stopping
        {
            return;
        }
        self.configuration_sync_started = true;
        let paths: Vec<PathBuf> = self
            .breakpoints
            .iter()
            .filter(|(_, entries)| !entries.is_empty())
            .map(|(path, _)| path.clone())
            .collect();
        for path in paths {
            let revision = {
                let revision = self.breakpoint_revisions.entry(path.clone()).or_default();
                *revision = revision.wrapping_add(1);
                *revision
            };
            let _ = self.send_set_breakpoints(&path, revision);
        }
        if !self.capabilities.exception_breakpoint_filters.is_empty()
            || !self.exception_filters.is_empty()
        {
            let _ = self.send_set_exception_breakpoints();
        }
        if self.capabilities.supports_configuration_done_request {
            if self.send_request("configurationDone", Value::Null, Pending::ConfigurationDone) {
                self.configuration_done_sent = true;
            } else {
                self.fail("failed to send DAP configurationDone request");
            }
        } else {
            self.configuration_done_responded = true;
        }
    }

    fn maybe_mark_running(&mut self) {
        if self.launch_responded
            && self.configuration_sync_started
            && (!self.capabilities.supports_configuration_done_request
                || self.configuration_done_responded)
            && matches!(self.state, DebugState::Starting | DebugState::Configuring)
        {
            self.state = DebugState::Running;
        }
    }

    fn mark_running(&mut self) {
        if !matches!(
            self.state,
            DebugState::Failed(_) | DebugState::Terminated { .. }
        ) {
            self.state = DebugState::Running;
        }
        self.stopped_thread = None;
        self.clear_inspection();
    }

    fn clear_inspection(&mut self) {
        self.exception_info = None;
        self.inline_values.clear();
        self.stack_generation = self.stack_generation.wrapping_add(1);
        self.scope_generation = self.scope_generation.wrapping_add(1);
        self.stack_frames.clear();
        self.scopes.clear();
        self.variables.clear();
        self.selected_frame = None;
    }

    fn handle_adapter_event(&mut self, event: &str, body: &Value) {
        match event {
            "initialized" => {
                self.initialized_event = true;
                self.maybe_sync_configuration();
            }
            "stopped" => {
                if self.stopping
                    || self.terminated_event
                    || matches!(
                        self.state,
                        DebugState::Terminated { .. } | DebugState::Failed(_)
                    )
                {
                    return;
                }
                let thread_id = body.get("threadId").and_then(Value::as_u64).unwrap_or(0);
                let reason = body
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("paused")
                    .to_string();
                let description = body
                    .get("description")
                    .or_else(|| body.get("text"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let is_exception = reason == "exception";
                self.state = DebugState::Stopped {
                    thread_id,
                    reason,
                    description,
                };
                self.stop_generation = self.stop_generation.wrapping_add(1);
                self.stopped_thread = Some(thread_id);
                self.selected_thread = Some(thread_id);
                self.exception_info = None;
                let _ = self.request_threads();
                let _ = self.request_stack_trace(thread_id);
                if is_exception {
                    let _ = self.send_request(
                        "exceptionInfo",
                        json!({ "threadId": thread_id }),
                        Pending::ExceptionInfo { thread_id },
                    );
                }
            }
            "continued" => self.mark_running(),
            "output" => {
                let text = body
                    .get("output")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !text.is_empty() {
                    let category = match body.get("category").and_then(Value::as_str) {
                        Some("stdout") => ConsoleCategory::Stdout,
                        Some("stderr") => ConsoleCategory::Stderr,
                        Some("important") => ConsoleCategory::Important,
                        Some("telemetry") => ConsoleCategory::Telemetry,
                        _ => ConsoleCategory::Console,
                    };
                    self.push_console(category, text);
                }
            }
            "exited" => {
                self.exit_code = body.get("exitCode").and_then(Value::as_i64);
                if !matches!(self.state, DebugState::Failed(_)) {
                    self.state = DebugState::Terminated {
                        exit_code: self.exit_code,
                    };
                }
            }
            "terminated" => {
                self.terminated_event = true;
                if !matches!(self.state, DebugState::Failed(_)) {
                    self.state = DebugState::Terminated {
                        exit_code: self.exit_code,
                    };
                }
                self.stopping = true;
                let _ = self.send_disconnect(false);
            }
            "breakpoint" => self.update_breakpoint_event(body),
            "thread" => self.update_thread_event(body),
            "capabilities" => self.capabilities.update(body),
            "invalidated" => self.handle_invalidated_event(body),
            _ => {}
        }
    }

    fn update_breakpoint_event(&mut self, body: &Value) {
        let Some(breakpoint) = body.get("breakpoint") else {
            return;
        };
        let event_id = breakpoint.get("id").and_then(Value::as_u64);
        let verified = breakpoint.get("verified").and_then(Value::as_bool);
        let message = breakpoint
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string);
        let source_path = breakpoint
            .get("source")
            .and_then(|source| source.get("path"))
            .and_then(Value::as_str)
            .map(PathBuf::from);
        let line = breakpoint
            .get("line")
            .and_then(Value::as_u64)
            .map(|line| line as u32);
        for (path, entries) in &mut self.breakpoints {
            for entry in entries {
                let matched_by_id = event_id.is_some() && entry.id == event_id;
                let matched_by_location = event_id.is_none()
                    && source_path
                        .as_deref()
                        .is_some_and(|source| paths_equal(source, path))
                    && line == Some(entry.line);
                if matched_by_id || matched_by_location {
                    if let Some(id) = event_id {
                        entry.id = Some(id);
                    }
                    if let Some(verified) = verified {
                        entry.verified = Some(verified);
                    }
                    if message.is_some() {
                        entry.message = message.clone();
                    }
                }
            }
        }
    }

    fn update_thread_event(&mut self, body: &Value) {
        let Some(thread_id) = body.get("threadId").and_then(Value::as_u64) else {
            return;
        };
        match body.get("reason").and_then(Value::as_str) {
            Some("started") => {
                if !self.threads.iter().any(|thread| thread.id == thread_id) {
                    self.threads.push(Thread {
                        id: thread_id,
                        name: format!("Thread {thread_id}"),
                    });
                }
            }
            Some("exited") => self.threads.retain(|thread| thread.id != thread_id),
            _ => {}
        }
    }

    fn handle_invalidated_event(&mut self, body: &Value) {
        if !self.state.is_stopped() {
            return;
        }
        let areas: Vec<&str> = body
            .get("areas")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let refresh_stacks = areas.is_empty() || areas.contains(&"stacks");
        if refresh_stacks {
            let pending_stack = self
                .pending
                .values()
                .any(|pending| matches!(pending, Pending::StackTrace { .. }));
            if !pending_stack {
                if let Some(thread_id) = self.stopped_thread.or(self.selected_thread) {
                    let _ = self.request_stack_trace(thread_id);
                }
            }
            return;
        }
        if areas.contains(&"variables") {
            let pending_inspection = self.pending.values().any(|pending| {
                matches!(pending, Pending::Scopes { .. } | Pending::Variables { .. })
            });
            if !pending_inspection {
                if let Some(frame_id) = self.selected_frame {
                    let _ = self.request_scopes(frame_id);
                }
            }
        }
    }

    fn handle_reverse_request(&mut self, seq: u64, command: String, arguments: Value) {
        match command.as_str() {
            "runInTerminal" => {
                let args: Vec<String> = arguments
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let cwd = arguments
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(PathBuf::from);
                let env = arguments
                    .get("env")
                    .and_then(Value::as_object)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(|(key, value)| {
                                value.as_str().map(|value| (key.clone(), value.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let kind = arguments
                    .get("kind")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let title = arguments
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let summary = if args.is_empty() {
                    "runInTerminal".to_string()
                } else {
                    args.join(" ")
                };
                self.terminal_requests.push(TerminalLaunchRequest {
                    kind,
                    title,
                    cwd,
                    args,
                    env,
                });
                self.push_console(
                    ConsoleCategory::System,
                    &format!("Debug adapter requested terminal: {summary}\n"),
                );
                if let Some(service) = &self.service {
                    service.respond(seq, command, true, Some(json!({})), None);
                }
            }
            _ => {
                self.push_console(
                    ConsoleCategory::Stderr,
                    &format!("Unsupported reverse request from debug adapter: {command}\n"),
                );
                if let Some(service) = &self.service {
                    service.respond(
                        seq,
                        command,
                        false,
                        None,
                        Some("request is not supported by RustCode yet".into()),
                    );
                }
            }
        }
    }

    fn handle_closed(&mut self) {
        self.pending.clear();
        let failed = matches!(self.state, DebugState::Failed(_));
        let clean = self.stopping
            || self.terminated_event
            || matches!(self.state, DebugState::Terminated { .. });
        if !failed {
            if clean {
                self.state = DebugState::Terminated {
                    exit_code: self.exit_code,
                };
            } else {
                self.state = DebugState::Failed("debug adapter disconnected unexpectedly".into());
                self.last_error = Some("debug adapter disconnected unexpectedly".into());
                self.push_console(
                    ConsoleCategory::Stderr,
                    "Debug adapter disconnected unexpectedly\n",
                );
            }
        }
        self.service.take();
    }

    fn fail(&mut self, message: &str) {
        self.state = DebugState::Failed(message.to_string());
        self.last_error = Some(message.to_string());
        self.push_console(ConsoleCategory::Stderr, &format!("{message}\n"));
    }

    fn push_console(&mut self, category: ConsoleCategory, text: &str) {
        if text.is_empty() {
            return;
        }
        let text = if text.len() > DEBUG_OUTPUT_LIMIT_BYTES {
            let mut start = text.len() - DEBUG_OUTPUT_LIMIT_BYTES;
            while start < text.len() && !text.is_char_boundary(start) {
                start += 1;
            }
            text[start..].to_string()
        } else {
            text.to_string()
        };
        self.console_bytes = self.console_bytes.saturating_add(text.len());
        self.console.push(ConsoleLine { category, text });
        while self.console_bytes > DEBUG_OUTPUT_LIMIT_BYTES
            || self.console.len() > DEBUG_OUTPUT_LIMIT_LINES
        {
            let removed = self.console.remove(0);
            self.console_bytes = self.console_bytes.saturating_sub(removed.text.len());
        }
    }
}

fn ensure_newline(text: &str) -> String {
    if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    }
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .replace('/', "\\")
            .eq_ignore_ascii_case(&b.to_string_lossy().replace('/', "\\"))
    } else {
        a == b
    }
}

fn parse_inline_values(body: &Value) -> Vec<InlineValue> {
    body.get("inlineValues")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|item| {
                    let value = item.get("value").and_then(Value::as_str)?.to_string();
                    let line = item
                        .get("line")
                        .and_then(Value::as_u64)
                        .or_else(|| {
                            item.get("range")
                                .and_then(|range| range.get("start"))
                                .and_then(|start| start.get("line"))
                                .and_then(Value::as_u64)
                        })
                        .unwrap_or(0) as u32;
                    if line == 0 {
                        return None;
                    }
                    Some(InlineValue {
                        line,
                        column: item
                            .get("column")
                            .and_then(Value::as_u64)
                            .map(|value| value as u32),
                        value,
                        type_name: item.get("type").and_then(Value::as_str).map(str::to_string),
                        variable_name: item
                            .get("variableName")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        expression: item
                            .get("expression")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn non_empty_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_string)
}

fn parse_exception_info(body: &Value) -> ExceptionInfo {
    let details = body.get("details");
    let detail_text = |key: &str| {
        details
            .and_then(|details| details.get(key))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    ExceptionInfo {
        exception_id: body
            .get("exceptionId")
            .and_then(Value::as_str)
            .unwrap_or("Exception")
            .to_string(),
        description: body
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        break_mode: body
            .get("breakMode")
            .and_then(Value::as_str)
            .map(str::to_string),
        message: detail_text("message").or_else(|| {
            body.get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        }),
        type_name: detail_text("typeName"),
        full_type_name: detail_text("fullTypeName"),
        stack_trace: detail_text("stackTrace"),
    }
}

fn parse_threads(body: &Value) -> Vec<Thread> {
    body.get("threads")
        .and_then(Value::as_array)
        .map(|threads| {
            threads
                .iter()
                .filter_map(|thread| {
                    Some(Thread {
                        id: thread.get("id").and_then(Value::as_u64)?,
                        name: thread
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("Thread")
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_stack_frames(body: &Value) -> Vec<StackFrame> {
    body.get("stackFrames")
        .and_then(Value::as_array)
        .map(|frames| {
            frames
                .iter()
                .filter_map(|frame| {
                    Some(StackFrame {
                        id: frame.get("id").and_then(Value::as_u64)?,
                        name: frame
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("frame")
                            .to_string(),
                        source_path: frame
                            .get("source")
                            .and_then(|source| source.get("path"))
                            .and_then(Value::as_str)
                            .map(PathBuf::from),
                        line: frame.get("line").and_then(Value::as_u64).unwrap_or(1) as u32,
                        column: frame.get("column").and_then(Value::as_u64).unwrap_or(1) as u32,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_scopes(body: &Value) -> Vec<Scope> {
    body.get("scopes")
        .and_then(Value::as_array)
        .map(|scopes| {
            scopes
                .iter()
                .map(|scope| Scope {
                    name: scope
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("Scope")
                        .to_string(),
                    variables_reference: scope
                        .get("variablesReference")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    expensive: scope
                        .get("expensive")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_variables(body: &Value) -> Vec<Variable> {
    body.get("variables")
        .and_then(Value::as_array)
        .map(|variables| {
            variables
                .iter()
                .map(|variable| Variable {
                    name: variable
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    value: variable
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    type_name: variable
                        .get("type")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    evaluate_name: variable
                        .get("evaluateName")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    variables_reference: variable
                        .get("variablesReference")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    named_variables: variable.get("namedVariables").and_then(Value::as_u64),
                    indexed_variables: variable.get("indexedVariables").and_then(Value::as_u64),
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoint_toggle_is_sorted_and_removable() {
        let path = Path::new("/repo/src/main.rs");
        let mut map = BreakpointMap::new();
        assert!(toggle_breakpoint(&mut map, path, 20));
        assert!(toggle_breakpoint(&mut map, path, 10));
        assert!(has_breakpoint(&map, path, 20));
        assert_eq!(
            map[path].iter().map(|bp| bp.line).collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert!(!toggle_breakpoint(&mut map, path, 10));
        assert_eq!(
            map[path].iter().map(|bp| bp.line).collect::<Vec<_>>(),
            vec![20]
        );
        assert!(!toggle_breakpoint(&mut map, path, 0));
    }

    #[test]
    fn console_buffer_is_bounded_on_utf8_boundaries() {
        let config = LaunchConfiguration {
            name: "test".into(),
            kind: "fake".into(),
            request: "launch".into(),
            adapter: crate::DebugAdapterSpec::new("fake"),
            arguments: json!({}),
            stop_on_entry: false,
            pre_launch_task: None,
            post_debug_task: None,
            source: PathBuf::from("launch.json"),
            compound_members: Vec::new(),
            stop_all: false,
        };
        let service = DapService::from_streams(
            std::io::empty(),
            std::io::sink(),
            "fake",
            Duration::from_millis(50),
        );
        let mut session = DebugSession::from_service(service, config, BreakpointMap::new());
        session.push_console(
            ConsoleCategory::Stdout,
            &"中".repeat(DEBUG_OUTPUT_LIMIT_BYTES),
        );
        assert!(session.console_bytes <= DEBUG_OUTPUT_LIMIT_BYTES);
        assert!(session.console().last().unwrap().text.is_char_boundary(0));
        assert!(session.console().len() <= DEBUG_OUTPUT_LIMIT_LINES);
    }
}
