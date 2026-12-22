//! 沙箱化 WebAssembly 扩展执行器。
//!
//! 每个扩展首次执行命令时惰性编译并实例化，后续命令复用同一 Store/实例以保留
//! 扩展的内存状态；每次调用仍重新施加燃料、调用次数、日志与文件 I/O 预算，线性
//! 内存、表与实例上限贯穿整个实例生命周期。宿主导入暴露日志、受 `fs.read` /
//! `fs.write` 权限约束的工作区读写（同目录临时文件 + 原子重命名并拒绝符号链接
//! 目标），以及持久键值状态 `state_get` / `state_set`（全局）与
//! `workspace_state_get` / `workspace_state_set`（按工作区根隔离），以及只读
//! `config_get`（按点号键读取合并后的有效设置 JSON）。

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde_json::{json, Value};
use wasmi::{
    Caller, Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
    TypedFunc,
};

use crate::host::{lookup_configuration_value, StatusBarAlignment, StatusBarItem, WasmLog};
use crate::manifest::{ExtensionManifest, Permission};
use crate::state::{
    load_extension_state, persist_extension_state, upsert_state_entry, StateError,
    STATE_MAX_KEY_BYTES, STATE_MAX_VALUE_BYTES,
};
use crate::ExtensionError;

/// 单个扩展模块允许的最大字节数。
pub const WASM_MAX_MODULE_BYTES: usize = 4 * 1024 * 1024;
/// 每条命令的 JSON 请求上限。
pub const WASM_MAX_INPUT_BYTES: usize = 1024 * 1024;
/// 每条命令的 JSON 响应上限。
pub const WASM_MAX_OUTPUT_BYTES: usize = 1024 * 1024;
/// 单个扩展实例的线性内存上限。
pub const WASM_MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024;
/// 单次命令的指令燃料预算。
pub const WASM_FUEL_LIMIT: u64 = 20_000_000;
/// 单次命令最多处理的主机调用次数。
pub const WASM_MAX_HOST_CALLS: usize = 4096;
/// 单次命令最多读写的累计工作区数据总量（读取与写入共享）。
pub const WASM_MAX_TOTAL_IO_BYTES: usize = 4 * 1024 * 1024;
/// 单个 `fs_read` 文件或 `fs_write` 负载允许的最大字节数。
pub const WASM_MAX_FILE_BYTES: usize = 1024 * 1024;
/// 单条日志消息上限。
pub const WASM_MAX_LOG_MESSAGE_BYTES: usize = 8192;
/// 每条命令累计日志字节上限。
pub const WASM_MAX_LOG_TOTAL_BYTES: usize = 64 * 1024;

const MAX_PATH_BYTES: usize = 4096;
const MAX_TABLE_ELEMENTS: usize = 10_000;

const STATUS_INVALID_ARGUMENT: i32 = -1;
const LOG_STATUS_INVALID_LEVEL: i32 = -2;
const LOG_STATUS_INVALID_UTF8: i32 = -3;
const LOG_STATUS_LIMIT: i32 = -4;

const FS_STATUS_DENIED: i32 = -1;
const FS_STATUS_INVALID_PATH: i32 = -2;
const FS_STATUS_IO: i32 = -3;
const FS_STATUS_TOO_LARGE: i32 = -4;
const FS_STATUS_BUFFER_TOO_SMALL: i32 = -5;
const FS_STATUS_INVALID_ARGUMENT: i32 = -6;

const STATE_STATUS_NOT_FOUND: i32 = -1;
const STATE_STATUS_INVALID_ARGUMENT: i32 = -2;
const STATE_STATUS_TOO_LARGE: i32 = -3;
const STATE_STATUS_BUFFER_TOO_SMALL: i32 = -4;
const STATE_STATUS_IO: i32 = -5;
const STATE_STATUS_LIMIT: i32 = -6;

const CONFIG_MAX_KEY_BYTES: usize = 256;
const CONFIG_MAX_VALUE_BYTES: usize = 64 * 1024;
const CONFIG_STATUS_NOT_FOUND: i32 = -1;
const CONFIG_STATUS_INVALID_ARGUMENT: i32 = -2;
const CONFIG_STATUS_TOO_LARGE: i32 = -3;
const CONFIG_STATUS_BUFFER_TOO_SMALL: i32 = -4;
const CONFIG_STATUS_LIMIT: i32 = -6;

const STATUS_BAR_MAX_PAYLOAD_BYTES: usize = 8 * 1024;
const STATUS_BAR_MAX_ITEMS: usize = 64;
const STATUS_BAR_MAX_ID_BYTES: usize = 128;
const STATUS_BAR_MAX_TEXT_BYTES: usize = 256;
const STATUS_BAR_MAX_TOOLTIP_BYTES: usize = 1024;
const STATUS_BAR_MAX_COMMAND_BYTES: usize = 256;
const STATUS_BAR_STATUS_INVALID: i32 = -2;
const STATUS_BAR_STATUS_LIMIT: i32 = -3;
const STATUS_BAR_STATUS_HOST_CALLS: i32 = -6;

static NEXT_ATOMIC_WRITE_TEMP: AtomicU64 = AtomicU64::new(1);

struct HostState {
    extension: String,
    workspace_root: PathBuf,
    permissions: Vec<Permission>,
    logs: Arc<Mutex<Vec<WasmLog>>>,
    limits: StoreLimits,
    host_calls: usize,
    io_bytes_read: usize,
    io_bytes_written: usize,
    log_bytes: usize,
}

/// 跨命令复用的 WASM 实例及其已解析导出。
struct WasmInstance {
    store: Store<HostState>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    dispatch: TypedFunc<(i32, i32), i64>,
}

enum WasmOutcome {
    Success(Value),
    CommandError(String),
}

/// 可复用的已编译扩展程序。模块在首次执行时惰性编译并缓存。
#[derive(Clone)]
pub(crate) struct WasmProgram {
    extension: String,
    workspace_root: PathBuf,
    engine: Engine,
    module_bytes: Arc<[u8]>,
    module: Arc<OnceLock<Result<Module, String>>>,
    permissions: Vec<Permission>,
    logs: Arc<Mutex<Vec<WasmLog>>>,
    /// Effective merged settings shared by `rustcode.config_get`.
    configuration: Arc<Mutex<Value>>,
    status_bar: Arc<Mutex<BTreeMap<(String, String), StatusBarItem>>>,
    /// 该扩展的持久全局状态（每次命令间共享；配置了目录时写穿到磁盘）。
    state: Arc<Mutex<BTreeMap<String, String>>>,
    state_dir: Option<PathBuf>,
    /// 按工作区根隔离的持久状态（保存在 `<workspace>/.rustcode/extension-state`）。
    workspace_state: Arc<Mutex<BTreeMap<String, String>>>,
    workspace_state_dir: PathBuf,
    /// 持久 WASM 实例；发生 trap/传输层失败时丢弃并在下条命令重新实例化。
    instance: Arc<Mutex<Option<WasmInstance>>>,
}

impl WasmProgram {
    /// 读取并校验清单的 `main` 入口；未声明入口时返回 `Ok(None)`。
    pub(crate) fn load(
        extension_dir: &Path,
        workspace_root: &Path,
        manifest: &ExtensionManifest,
        logs: Arc<Mutex<Vec<WasmLog>>>,
        state_dir: Option<PathBuf>,
        configuration: Arc<Mutex<Value>>,
        status_bar: Arc<Mutex<BTreeMap<(String, String), StatusBarItem>>>,
    ) -> Result<Option<Self>, ExtensionError> {
        let Some(bytes) = load_entry(extension_dir, manifest)? else {
            return Ok(None);
        };
        let workspace_root = canonical_workspace_root(workspace_root)?;
        let initial_state = match &state_dir {
            Some(dir) => load_extension_state(dir, &manifest.name),
            None => BTreeMap::new(),
        };
        let workspace_state_dir = workspace_root.join(".rustcode").join("extension-state");
        let initial_workspace_state = load_extension_state(&workspace_state_dir, &manifest.name);

        let mut config = Config::default();
        config.consume_fuel(true);
        config.set_max_recursion_depth(128);
        config.set_max_stack_height(256 * 1024);
        config.set_max_cached_stacks(1);
        let engine = Engine::new(&config);

        Ok(Some(Self {
            extension: manifest.name.clone(),
            workspace_root,
            engine,
            module_bytes: Arc::from(bytes),
            module: Arc::new(OnceLock::new()),
            permissions: manifest.permissions.clone(),
            logs,
            configuration,
            status_bar,
            state: Arc::new(Mutex::new(initial_state)),
            state_dir,
            workspace_state: Arc::new(Mutex::new(initial_workspace_state)),
            workspace_state_dir,
            instance: Arc::new(Mutex::new(None)),
        }))
    }

    /// 执行一条扩展命令，返回响应信封中的 `result`。
    ///
    /// 成功命令及扩展主动返回的 `{"ok":false}` 业务错误保留同一实例；trap、
    /// 非法响应或宿主 panic 会丢弃实例，下条命令从干净实例重新开始。
    pub(crate) fn dispatch(&self, command: &str, args: &Value) -> Result<Value, String> {
        let request = json!({ "command": command, "args": args });
        let input = serde_json::to_vec(&request)
            .map_err(|error| format!("failed to serialize extension request: {error}"))?;
        if input.len() > WASM_MAX_INPUT_BYTES {
            return Err(format!(
                "extension request is {} bytes, limit is {} bytes",
                input.len(),
                WASM_MAX_INPUT_BYTES
            ));
        }

        let module = self.module()?.clone();
        let mut instance = self.instance.lock().unwrap_or_else(PoisonError::into_inner);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            if instance.is_none() {
                *instance = Some(self.instantiate(&module)?);
            }
            let current = instance
                .as_mut()
                .ok_or_else(|| "WASM instance was not initialized".to_string())?;
            self.execute_instance(current, &input)
        }));
        match outcome {
            Ok(Ok(WasmOutcome::Success(value))) => Ok(value),
            Ok(Ok(WasmOutcome::CommandError(message))) => Err(message),
            Ok(Err(error)) => {
                *instance = None;
                Err(error)
            }
            Err(_) => {
                *instance = None;
                Err("WASM host panicked while executing the extension command".into())
            }
        }
    }

    fn module(&self) -> Result<&Module, String> {
        let slot = self.module.get_or_init(|| {
            match catch_unwind(AssertUnwindSafe(|| {
                Module::new(&self.engine, &self.module_bytes)
            })) {
                Ok(Ok(module)) => Ok(module),
                Ok(Err(error)) => Err(format!("failed to compile WASM extension: {error}")),
                Err(_) => Err("WASM compiler panicked while loading the extension".into()),
            }
        });
        slot.as_ref().map_err(Clone::clone)
    }

    fn instantiate(&self, module: &Module) -> Result<WasmInstance, String> {
        let limits = StoreLimitsBuilder::new()
            .memory_size(WASM_MAX_MEMORY_BYTES)
            .table_elements(MAX_TABLE_ELEMENTS)
            .instances(1)
            .memories(1)
            .tables(1)
            .trap_on_grow_failure(true)
            .build();
        let state = HostState {
            extension: self.extension.clone(),
            workspace_root: self.workspace_root.clone(),
            permissions: self.permissions.clone(),
            logs: Arc::clone(&self.logs),
            limits,
            host_calls: 0,
            io_bytes_read: 0,
            io_bytes_written: 0,
            log_bytes: 0,
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.limits);
        store
            .set_fuel(WASM_FUEL_LIMIT)
            .map_err(|error| format!("failed to enable WASM fuel metering: {error}"))?;

        let mut linker: Linker<HostState> = Linker::new(&self.engine);
        linker
            .func_wrap(
                "rustcode",
                "log",
                |mut caller: Caller<'_, HostState>, level: i32, ptr: i32, len: i32| -> i32 {
                    host_log(&mut caller, level, ptr, len)
                },
            )
            .map_err(|error| format!("failed to register host.log: {error}"))?;
        linker
            .func_wrap(
                "rustcode",
                "fs_read",
                |mut caller: Caller<'_, HostState>,
                 path_ptr: i32,
                 path_len: i32,
                 dst_ptr: i32,
                 dst_cap: i32|
                 -> i32 {
                    host_fs_read(&mut caller, path_ptr, path_len, dst_ptr, dst_cap)
                },
            )
            .map_err(|error| format!("failed to register host.fs_read: {error}"))?;
        linker
            .func_wrap(
                "rustcode",
                "fs_write",
                |mut caller: Caller<'_, HostState>,
                 path_ptr: i32,
                 path_len: i32,
                 data_ptr: i32,
                 data_len: i32|
                 -> i32 {
                    host_fs_write(&mut caller, path_ptr, path_len, data_ptr, data_len)
                },
            )
            .map_err(|error| format!("failed to register host.fs_write: {error}"))?;
        let state_get_store = Arc::clone(&self.state);
        let state_set_store = Arc::clone(&self.state);
        let state_dir = self.state_dir.clone();
        linker
            .func_wrap(
                "rustcode",
                "state_get",
                move |mut caller: Caller<'_, HostState>,
                      key_ptr: i32,
                      key_len: i32,
                      dst_ptr: i32,
                      dst_cap: i32|
                      -> i32 {
                    host_state_get(
                        &mut caller,
                        &state_get_store,
                        key_ptr,
                        key_len,
                        dst_ptr,
                        dst_cap,
                    )
                },
            )
            .map_err(|error| format!("failed to register host.state_get: {error}"))?;
        linker
            .func_wrap(
                "rustcode",
                "state_set",
                move |mut caller: Caller<'_, HostState>,
                      key_ptr: i32,
                      key_len: i32,
                      value_ptr: i32,
                      value_len: i32|
                      -> i32 {
                    host_state_set(
                        &mut caller,
                        &state_set_store,
                        state_dir.as_deref(),
                        key_ptr,
                        key_len,
                        value_ptr,
                        value_len,
                    )
                },
            )
            .map_err(|error| format!("failed to register host.state_set: {error}"))?;
        let workspace_state_get_store = Arc::clone(&self.workspace_state);
        let workspace_state_set_store = Arc::clone(&self.workspace_state);
        let workspace_state_dir = self.workspace_state_dir.clone();
        linker
            .func_wrap(
                "rustcode",
                "workspace_state_get",
                move |mut caller: Caller<'_, HostState>,
                      key_ptr: i32,
                      key_len: i32,
                      dst_ptr: i32,
                      dst_cap: i32|
                      -> i32 {
                    host_state_get(
                        &mut caller,
                        &workspace_state_get_store,
                        key_ptr,
                        key_len,
                        dst_ptr,
                        dst_cap,
                    )
                },
            )
            .map_err(|error| format!("failed to register host.workspace_state_get: {error}"))?;
        linker
            .func_wrap(
                "rustcode",
                "workspace_state_set",
                move |mut caller: Caller<'_, HostState>,
                      key_ptr: i32,
                      key_len: i32,
                      value_ptr: i32,
                      value_len: i32|
                      -> i32 {
                    host_state_set(
                        &mut caller,
                        &workspace_state_set_store,
                        Some(workspace_state_dir.as_path()),
                        key_ptr,
                        key_len,
                        value_ptr,
                        value_len,
                    )
                },
            )
            .map_err(|error| format!("failed to register host.workspace_state_set: {error}"))?;
        let configuration_get = Arc::clone(&self.configuration);
        linker
            .func_wrap(
                "rustcode",
                "config_get",
                move |mut caller: Caller<'_, HostState>,
                      key_ptr: i32,
                      key_len: i32,
                      dst_ptr: i32,
                      dst_cap: i32|
                      -> i32 {
                    host_config_get(
                        &mut caller,
                        &configuration_get,
                        key_ptr,
                        key_len,
                        dst_ptr,
                        dst_cap,
                    )
                },
            )
            .map_err(|error| format!("failed to register host.config_get: {error}"))?;
        let status_bar_set = Arc::clone(&self.status_bar);
        linker
            .func_wrap(
                "rustcode",
                "status_bar_set",
                move |mut caller: Caller<'_, HostState>,
                      payload_ptr: i32,
                      payload_len: i32|
                      -> i32 {
                    host_status_bar_set(&mut caller, &status_bar_set, payload_ptr, payload_len)
                },
            )
            .map_err(|error| format!("failed to register host.status_bar_set: {error}"))?;

        let instance = linker
            .instantiate_and_start(&mut store, module)
            .map_err(|error| format!("failed to instantiate WASM extension: {error}"))?;
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or_else(|| "WASM extension does not export linear `memory`".to_string())?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&store, "rustcode_alloc")
            .map_err(|error| {
                format!("WASM export `rustcode_alloc(i32) -> i32` missing or invalid: {error}")
            })?;
        let dispatch = instance
            .get_typed_func::<(i32, i32), i64>(&store, "rustcode_dispatch")
            .map_err(|error| {
                format!(
                    "WASM export `rustcode_dispatch(i32, i32) -> i64` missing or invalid: {error}"
                )
            })?;

        Ok(WasmInstance {
            store,
            memory,
            alloc,
            dispatch,
        })
    }

    fn execute_instance(
        &self,
        instance: &mut WasmInstance,
        input: &[u8],
    ) -> Result<WasmOutcome, String> {
        {
            let state = instance.store.data_mut();
            state.host_calls = 0;
            state.io_bytes_read = 0;
            state.io_bytes_written = 0;
            state.log_bytes = 0;
        }
        instance
            .store
            .set_fuel(WASM_FUEL_LIMIT)
            .map_err(|error| format!("failed to enable WASM fuel metering: {error}"))?;

        let memory = instance.memory;
        let alloc = instance.alloc;
        let dispatch = instance.dispatch;
        let store = &mut instance.store;

        let input_ptr = alloc
            .call(&mut *store, input.len() as i32)
            .map_err(|error| format!("WASM `rustcode_alloc` trapped: {error}"))?;
        let input_ptr_usize = usize::try_from(input_ptr)
            .map_err(|_| "WASM `rustcode_alloc` returned a negative pointer".to_string())?;
        ensure_guest_range(
            &memory,
            &*store,
            input_ptr_usize,
            input.len(),
            "request buffer",
        )?;
        memory
            .write(&mut *store, input_ptr_usize, input)
            .map_err(|error| format!("failed to write request into WASM memory: {error}"))?;

        let packed = dispatch
            .call(&mut *store, (input_ptr, input.len() as i32))
            .map_err(|error| format!("WASM command trapped: {error}"))?;
        let bits = packed as u64;
        let response_ptr = (bits >> 32) as u32 as usize;
        let response_len = bits as u32 as usize;
        if response_len == 0 {
            return Err("WASM command returned an empty response".into());
        }
        if response_len > WASM_MAX_OUTPUT_BYTES {
            return Err(format!(
                "WASM response is {response_len} bytes, limit is {WASM_MAX_OUTPUT_BYTES} bytes"
            ));
        }
        ensure_guest_range(
            &memory,
            &*store,
            response_ptr,
            response_len,
            "response buffer",
        )?;
        let mut response = vec![0_u8; response_len];
        memory
            .read(&*store, response_ptr, &mut response)
            .map_err(|error| format!("failed to read response from WASM memory: {error}"))?;
        decode_response(&response)
    }
}
fn canonical_workspace_root(workspace_root: &Path) -> Result<PathBuf, ExtensionError> {
    let root = fs::canonicalize(workspace_root).map_err(|error| {
        ExtensionError::Invalid(format!(
            "cannot resolve workspace root `{}`: {error}",
            workspace_root.display()
        ))
    })?;
    if !root.is_dir() {
        return Err(ExtensionError::Invalid(format!(
            "workspace root `{}` is not a directory",
            root.display()
        )));
    }
    Ok(root)
}

fn load_entry(
    extension_dir: &Path,
    manifest: &ExtensionManifest,
) -> Result<Option<Vec<u8>>, ExtensionError> {
    let Some(main) = manifest
        .main
        .as_deref()
        .map(str::trim)
        .filter(|main| !main.is_empty())
    else {
        return Ok(None);
    };
    let relative = Path::new(main);
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::Prefix(_) | Component::RootDir | Component::ParentDir
            )
        })
    {
        return Err(ExtensionError::Invalid(format!(
            "WASM entry `{main}` must be a relative path inside the extension directory"
        )));
    }

    let extension_root = fs::canonicalize(extension_dir).map_err(|error| {
        ExtensionError::Invalid(format!(
            "cannot resolve extension directory `{}`: {error}",
            extension_dir.display()
        ))
    })?;
    let entry = extension_root.join(relative);
    let entry = fs::canonicalize(&entry).map_err(|error| {
        ExtensionError::Invalid(format!(
            "cannot resolve WASM entry `{main}` in `{}`: {error}",
            extension_root.display()
        ))
    })?;
    if !entry.starts_with(&extension_root) {
        return Err(ExtensionError::Invalid(format!(
            "WASM entry `{main}` escapes the extension directory"
        )));
    }
    let metadata = fs::metadata(&entry).map_err(|error| {
        ExtensionError::Invalid(format!(
            "cannot inspect WASM entry `{}`: {error}",
            entry.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(ExtensionError::Invalid(format!(
            "WASM entry `{}` is not a file",
            entry.display()
        )));
    }
    if metadata.len() > WASM_MAX_MODULE_BYTES as u64 {
        return Err(ExtensionError::Invalid(format!(
            "WASM entry `{main}` is {} bytes, limit is {WASM_MAX_MODULE_BYTES} bytes",
            metadata.len()
        )));
    }

    let file = File::open(&entry).map_err(|error| {
        ExtensionError::Invalid(format!(
            "cannot open WASM entry `{}`: {error}",
            entry.display()
        ))
    })?;
    let mut bytes = Vec::new();
    file.take(WASM_MAX_MODULE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            ExtensionError::Invalid(format!(
                "cannot read WASM entry `{}`: {error}",
                entry.display()
            ))
        })?;
    if bytes.len() > WASM_MAX_MODULE_BYTES {
        return Err(ExtensionError::Invalid(format!(
            "WASM entry `{main}` exceeds the {WASM_MAX_MODULE_BYTES}-byte limit"
        )));
    }
    Ok(Some(bytes))
}

fn ensure_guest_range(
    memory: &Memory,
    store: &Store<HostState>,
    offset: usize,
    len: usize,
    label: &str,
) -> Result<(), String> {
    let memory_size = memory.data_size(store);
    let end = offset
        .checked_add(len)
        .ok_or_else(|| format!("WASM {label} range overflows"))?;
    if end > memory_size {
        return Err(format!(
            "WASM {label} [{offset}..{end}) is outside linear memory ({memory_size} bytes)"
        ));
    }
    Ok(())
}

fn decode_response(bytes: &[u8]) -> Result<WasmOutcome, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("WASM command returned invalid JSON: {error}"))?;
    let Some(object) = value.as_object() else {
        return Err("WASM response must be a JSON object with boolean `ok`".into());
    };
    match object.get("ok").and_then(Value::as_bool) {
        Some(true) => Ok(WasmOutcome::Success(
            object.get("result").cloned().unwrap_or(Value::Null),
        )),
        Some(false) => {
            let message = object
                .get("error")
                .and_then(Value::as_str)
                .filter(|message| !message.trim().is_empty())
                .unwrap_or("extension reported an unspecified error");
            Ok(WasmOutcome::CommandError(message.to_string()))
        }
        None => Err("WASM response must contain boolean `ok`".into()),
    }
}

fn guest_memory(caller: &Caller<'_, HostState>) -> Option<Memory> {
    caller.get_export("memory")?.into_memory()
}

fn read_guest(
    caller: &Caller<'_, HostState>,
    offset: i32,
    len: i32,
    max_len: usize,
) -> Result<Vec<u8>, i32> {
    let offset = usize::try_from(offset).map_err(|_| STATUS_INVALID_ARGUMENT)?;
    let len = usize::try_from(len).map_err(|_| STATUS_INVALID_ARGUMENT)?;
    if len > max_len {
        return Err(STATUS_INVALID_ARGUMENT);
    }
    let memory = guest_memory(caller).ok_or(STATUS_INVALID_ARGUMENT)?;
    let memory_size = memory.data_size(caller);
    let end = offset.checked_add(len).ok_or(STATUS_INVALID_ARGUMENT)?;
    if end > memory_size {
        return Err(STATUS_INVALID_ARGUMENT);
    }
    let mut buffer = vec![0_u8; len];
    memory
        .read(caller, offset, &mut buffer)
        .map_err(|_| STATUS_INVALID_ARGUMENT)?;
    Ok(buffer)
}

fn begin_host_call(caller: &mut Caller<'_, HostState>) -> bool {
    let state = caller.data_mut();
    if state.host_calls >= WASM_MAX_HOST_CALLS {
        return false;
    }
    state.host_calls += 1;
    true
}

fn host_log(caller: &mut Caller<'_, HostState>, level: i32, ptr: i32, len: i32) -> i32 {
    if !(0..=3).contains(&level) {
        return LOG_STATUS_INVALID_LEVEL;
    }
    if !begin_host_call(caller) {
        return LOG_STATUS_LIMIT;
    }
    let bytes = match read_guest(caller, ptr, len, WASM_MAX_LOG_MESSAGE_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return STATUS_INVALID_ARGUMENT,
    };
    let Ok(message) = String::from_utf8(bytes) else {
        return LOG_STATUS_INVALID_UTF8;
    };
    let state = caller.data_mut();
    let cost = message.len() + 64;
    if state.log_bytes.saturating_add(cost) > WASM_MAX_LOG_TOTAL_BYTES {
        return LOG_STATUS_LIMIT;
    }
    state.log_bytes += cost;
    let log = WasmLog {
        extension: state.extension.clone(),
        level,
        message,
    };
    let mut logs = state.logs.lock().unwrap_or_else(PoisonError::into_inner);
    logs.push(log);
    0
}

fn host_fs_read(
    caller: &mut Caller<'_, HostState>,
    path_ptr: i32,
    path_len: i32,
    dst_ptr: i32,
    dst_cap: i32,
) -> i32 {
    if !begin_host_call(caller) {
        return FS_STATUS_INVALID_ARGUMENT;
    }
    if !caller.data().permissions.contains(&Permission::FsRead) {
        return FS_STATUS_DENIED;
    }
    let path_bytes = match read_guest(caller, path_ptr, path_len, MAX_PATH_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return FS_STATUS_INVALID_ARGUMENT,
    };
    let Ok(relative) = workspace_relative_path(&path_bytes) else {
        return FS_STATUS_INVALID_PATH;
    };
    let dst_ptr_usize = match usize::try_from(dst_ptr) {
        Ok(ptr) => ptr,
        Err(_) => return FS_STATUS_INVALID_ARGUMENT,
    };
    let dst_cap_usize = match usize::try_from(dst_cap) {
        Ok(cap) if cap <= WASM_MAX_FILE_BYTES => cap,
        _ => return FS_STATUS_INVALID_ARGUMENT,
    };
    let workspace_root = caller.data().workspace_root.clone();
    let candidate = workspace_root.join(relative);
    let canonical = match fs::canonicalize(&candidate) {
        Ok(path) => path,
        Err(_) => return FS_STATUS_IO,
    };
    if !canonical.starts_with(&workspace_root) {
        return FS_STATUS_INVALID_PATH;
    }
    let metadata = match fs::metadata(&canonical) {
        Ok(metadata) => metadata,
        Err(_) => return FS_STATUS_IO,
    };
    if !metadata.is_file() {
        return FS_STATUS_IO;
    }
    if metadata.len() > WASM_MAX_FILE_BYTES as u64 {
        return FS_STATUS_TOO_LARGE;
    }
    let total_io_used = caller
        .data()
        .io_bytes_read
        .saturating_add(caller.data().io_bytes_written);
    let remaining_io = WASM_MAX_TOTAL_IO_BYTES.saturating_sub(total_io_used);
    let read_limit = remaining_io.min(WASM_MAX_FILE_BYTES);
    if read_limit == 0 {
        return FS_STATUS_TOO_LARGE;
    }
    let file = match File::open(&canonical) {
        Ok(file) => file,
        Err(_) => return FS_STATUS_IO,
    };
    let mut bytes = Vec::new();
    if file
        .take(read_limit as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return FS_STATUS_IO;
    }
    if bytes.len() > WASM_MAX_FILE_BYTES || bytes.len() > remaining_io {
        return FS_STATUS_TOO_LARGE;
    }
    if bytes.len() > dst_cap_usize {
        return FS_STATUS_BUFFER_TOO_SMALL;
    }
    let memory = match guest_memory(caller) {
        Some(memory) => memory,
        None => return FS_STATUS_INVALID_ARGUMENT,
    };
    if dst_ptr_usize > memory.data_size(&*caller)
        || memory.write(&mut *caller, dst_ptr_usize, &bytes).is_err()
    {
        return FS_STATUS_INVALID_ARGUMENT;
    }
    caller.data_mut().io_bytes_read += bytes.len();
    i32::try_from(bytes.len()).unwrap_or(FS_STATUS_TOO_LARGE)
}

fn host_fs_write(
    caller: &mut Caller<'_, HostState>,
    path_ptr: i32,
    path_len: i32,
    data_ptr: i32,
    data_len: i32,
) -> i32 {
    if !begin_host_call(caller) {
        return FS_STATUS_INVALID_ARGUMENT;
    }
    if !caller.data().permissions.contains(&Permission::FsWrite) {
        return FS_STATUS_DENIED;
    }
    let path_bytes = match read_guest(caller, path_ptr, path_len, MAX_PATH_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return FS_STATUS_INVALID_ARGUMENT,
    };
    let Ok(relative) = workspace_relative_path(&path_bytes) else {
        return FS_STATUS_INVALID_PATH;
    };
    let data_len_usize = match usize::try_from(data_len) {
        Ok(len) if len <= WASM_MAX_FILE_BYTES => len,
        Ok(_) => return FS_STATUS_TOO_LARGE,
        Err(_) => return FS_STATUS_INVALID_ARGUMENT,
    };
    let total_io_used = caller
        .data()
        .io_bytes_read
        .saturating_add(caller.data().io_bytes_written);
    let remaining_io = WASM_MAX_TOTAL_IO_BYTES.saturating_sub(total_io_used);
    if data_len_usize > remaining_io {
        return FS_STATUS_TOO_LARGE;
    }
    let data = match read_guest(caller, data_ptr, data_len, WASM_MAX_FILE_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return FS_STATUS_INVALID_ARGUMENT,
    };

    let workspace_root = caller.data().workspace_root.clone();
    let candidate = workspace_root.join(&relative);
    let Some(file_name) = candidate.file_name().map(ToOwned::to_owned) else {
        return FS_STATUS_INVALID_PATH;
    };
    let Some(parent) = candidate.parent() else {
        return FS_STATUS_INVALID_PATH;
    };
    let Ok(canonical_parent) = fs::canonicalize(parent) else {
        return FS_STATUS_IO;
    };
    if !canonical_parent.starts_with(&workspace_root) || !canonical_parent.is_dir() {
        return FS_STATUS_INVALID_PATH;
    }
    let target = canonical_parent.join(file_name);
    if let Ok(metadata) = fs::symlink_metadata(&target) {
        if metadata.file_type().is_symlink() || metadata.is_dir() {
            return FS_STATUS_INVALID_PATH;
        }
    }
    if atomic_write_workspace_file(&canonical_parent, &target, &data).is_err() {
        return FS_STATUS_IO;
    }
    caller.data_mut().io_bytes_written = caller.data().io_bytes_written.saturating_add(data.len());
    i32::try_from(data.len()).unwrap_or(FS_STATUS_TOO_LARGE)
}

fn host_state_get(
    caller: &mut Caller<'_, HostState>,
    state: &Arc<Mutex<BTreeMap<String, String>>>,
    key_ptr: i32,
    key_len: i32,
    dst_ptr: i32,
    dst_cap: i32,
) -> i32 {
    if !begin_host_call(caller) {
        return STATE_STATUS_LIMIT;
    }
    let key_bytes = match read_guest(caller, key_ptr, key_len, STATE_MAX_KEY_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return STATE_STATUS_INVALID_ARGUMENT,
    };
    let Ok(key) = std::str::from_utf8(&key_bytes) else {
        return STATE_STATUS_INVALID_ARGUMENT;
    };
    if key.is_empty() {
        return STATE_STATUS_INVALID_ARGUMENT;
    }
    let value = match state
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(key)
        .cloned()
    {
        Some(value) => value,
        None => return STATE_STATUS_NOT_FOUND,
    };
    let dst_ptr_usize = match usize::try_from(dst_ptr) {
        Ok(ptr) => ptr,
        Err(_) => return STATE_STATUS_INVALID_ARGUMENT,
    };
    let dst_cap_usize = match usize::try_from(dst_cap) {
        Ok(cap) if cap <= STATE_MAX_VALUE_BYTES => cap,
        _ => return STATE_STATUS_INVALID_ARGUMENT,
    };
    if value.len() > dst_cap_usize {
        return STATE_STATUS_BUFFER_TOO_SMALL;
    }
    if value.is_empty() {
        return 0;
    }
    let memory = match guest_memory(caller) {
        Some(memory) => memory,
        None => return STATE_STATUS_INVALID_ARGUMENT,
    };
    if dst_ptr_usize > memory.data_size(&*caller)
        || memory
            .write(&mut *caller, dst_ptr_usize, value.as_bytes())
            .is_err()
    {
        return STATE_STATUS_INVALID_ARGUMENT;
    }
    i32::try_from(value.len()).unwrap_or(STATE_STATUS_TOO_LARGE)
}

fn host_status_bar_set(
    caller: &mut Caller<'_, HostState>,
    status_bar: &Arc<Mutex<BTreeMap<(String, String), StatusBarItem>>>,
    payload_ptr: i32,
    payload_len: i32,
) -> i32 {
    if !begin_host_call(caller) {
        return STATUS_BAR_STATUS_HOST_CALLS;
    }
    let payload = match read_guest(
        caller,
        payload_ptr,
        payload_len,
        STATUS_BAR_MAX_PAYLOAD_BYTES,
    ) {
        Ok(payload) => payload,
        Err(_) => return STATUS_BAR_STATUS_INVALID,
    };
    let Ok(value) = serde_json::from_slice::<Value>(&payload) else {
        return STATUS_BAR_STATUS_INVALID;
    };
    let Some(object) = value.as_object() else {
        return STATUS_BAR_STATUS_INVALID;
    };
    let Some(id) = object
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return STATUS_BAR_STATUS_INVALID;
    };
    if id.len() > STATUS_BAR_MAX_ID_BYTES {
        return STATUS_BAR_STATUS_LIMIT;
    }
    let Some(text) = object.get("text").and_then(Value::as_str) else {
        return STATUS_BAR_STATUS_INVALID;
    };
    if text.len() > STATUS_BAR_MAX_TEXT_BYTES {
        return STATUS_BAR_STATUS_LIMIT;
    }
    let tooltip = match object.get("tooltip") {
        None | Some(Value::Null) => None,
        Some(Value::String(tooltip)) if tooltip.len() <= STATUS_BAR_MAX_TOOLTIP_BYTES => {
            Some(tooltip.clone())
        }
        Some(Value::String(_)) => return STATUS_BAR_STATUS_LIMIT,
        Some(_) => return STATUS_BAR_STATUS_INVALID,
    };
    let command = match object.get("command") {
        None | Some(Value::Null) => None,
        Some(Value::String(command)) if command.trim().is_empty() => None,
        Some(Value::String(command)) if command.len() <= STATUS_BAR_MAX_COMMAND_BYTES => {
            Some(command.trim().to_string())
        }
        Some(Value::String(_)) => return STATUS_BAR_STATUS_LIMIT,
        Some(_) => return STATUS_BAR_STATUS_INVALID,
    };
    let alignment = match object.get("alignment").and_then(Value::as_str) {
        None | Some("left") => StatusBarAlignment::Left,
        Some("right") => StatusBarAlignment::Right,
        Some(_) => return STATUS_BAR_STATUS_INVALID,
    };
    let priority = match object.get("priority") {
        None | Some(Value::Null) => 0,
        Some(Value::Number(number)) => match number.as_i64() {
            Some(priority) => priority.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            None => return STATUS_BAR_STATUS_INVALID,
        },
        Some(_) => return STATUS_BAR_STATUS_INVALID,
    };
    let args = object.get("args").filter(|value| !value.is_null()).cloned();
    let extension = caller.data().extension.clone();
    let key = (extension.clone(), id.to_string());
    let mut guard = status_bar.lock().unwrap_or_else(PoisonError::into_inner);
    if text.trim().is_empty() {
        guard.remove(&key);
        return 0;
    }
    if !guard.contains_key(&key) && guard.len() >= STATUS_BAR_MAX_ITEMS {
        return STATUS_BAR_STATUS_LIMIT;
    }
    guard.insert(
        key,
        StatusBarItem {
            extension,
            id: id.to_string(),
            text: text.to_string(),
            tooltip,
            command,
            args,
            alignment,
            priority,
        },
    );
    0
}

fn host_config_get(
    caller: &mut Caller<'_, HostState>,
    configuration: &Arc<Mutex<Value>>,
    key_ptr: i32,
    key_len: i32,
    dst_ptr: i32,
    dst_cap: i32,
) -> i32 {
    if !begin_host_call(caller) {
        return CONFIG_STATUS_LIMIT;
    }
    let key_bytes = match read_guest(caller, key_ptr, key_len, CONFIG_MAX_KEY_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return CONFIG_STATUS_INVALID_ARGUMENT,
    };
    let Ok(key) = std::str::from_utf8(&key_bytes) else {
        return CONFIG_STATUS_INVALID_ARGUMENT;
    };
    if key.is_empty() {
        return CONFIG_STATUS_INVALID_ARGUMENT;
    }
    let value = {
        let guard = configuration.lock().unwrap_or_else(PoisonError::into_inner);
        lookup_configuration_value(&guard, key).cloned()
    };
    let Some(value) = value else {
        return CONFIG_STATUS_NOT_FOUND;
    };
    let bytes = match serde_json::to_vec(&value) {
        Ok(bytes) => bytes,
        Err(_) => return CONFIG_STATUS_INVALID_ARGUMENT,
    };
    if bytes.len() > CONFIG_MAX_VALUE_BYTES {
        return CONFIG_STATUS_TOO_LARGE;
    }
    let dst_ptr_usize = match usize::try_from(dst_ptr) {
        Ok(ptr) => ptr,
        Err(_) => return CONFIG_STATUS_INVALID_ARGUMENT,
    };
    let dst_cap_usize = match usize::try_from(dst_cap) {
        Ok(cap) if cap <= CONFIG_MAX_VALUE_BYTES => cap,
        _ => return CONFIG_STATUS_INVALID_ARGUMENT,
    };
    if bytes.len() > dst_cap_usize {
        return CONFIG_STATUS_BUFFER_TOO_SMALL;
    }
    let memory = match guest_memory(caller) {
        Some(memory) => memory,
        None => return CONFIG_STATUS_INVALID_ARGUMENT,
    };
    if dst_ptr_usize > memory.data_size(&*caller)
        || memory.write(&mut *caller, dst_ptr_usize, &bytes).is_err()
    {
        return CONFIG_STATUS_INVALID_ARGUMENT;
    }
    i32::try_from(bytes.len()).unwrap_or(CONFIG_STATUS_TOO_LARGE)
}

fn host_state_set(
    caller: &mut Caller<'_, HostState>,
    state: &Arc<Mutex<BTreeMap<String, String>>>,
    state_dir: Option<&Path>,
    key_ptr: i32,
    key_len: i32,
    value_ptr: i32,
    value_len: i32,
) -> i32 {
    if !begin_host_call(caller) {
        return STATE_STATUS_LIMIT;
    }
    let key_bytes = match read_guest(caller, key_ptr, key_len, STATE_MAX_KEY_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return STATE_STATUS_INVALID_ARGUMENT,
    };
    let value_bytes = match read_guest(caller, value_ptr, value_len, STATE_MAX_VALUE_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return STATE_STATUS_INVALID_ARGUMENT,
    };
    let (Ok(key), Ok(value)) = (
        std::str::from_utf8(&key_bytes),
        std::str::from_utf8(&value_bytes),
    ) else {
        return STATE_STATUS_INVALID_ARGUMENT;
    };
    if key.is_empty() {
        return STATE_STATUS_INVALID_ARGUMENT;
    }
    let extension = caller.data().extension.clone();
    let mut guard = state.lock().unwrap_or_else(PoisonError::into_inner);
    let previous = guard.get(key).cloned();
    if let Err(error) = upsert_state_entry(&mut guard, key, value) {
        return match error {
            StateError::InvalidKey => STATE_STATUS_INVALID_ARGUMENT,
            StateError::ValueTooLarge | StateError::TooManyEntries | StateError::TotalTooLarge => {
                STATE_STATUS_TOO_LARGE
            }
            StateError::Io(_) => STATE_STATUS_IO,
        };
    }
    if let Some(dir) = state_dir {
        if persist_extension_state(dir, &extension, &guard).is_err() {
            if let Some(previous) = previous {
                guard.insert(key.to_string(), previous);
            } else {
                guard.remove(key);
            }
            return STATE_STATUS_IO;
        }
    }
    0
}

fn atomic_write_workspace_file(parent: &Path, target: &Path, data: &[u8]) -> Result<(), ()> {
    for _ in 0..8 {
        let sequence = NEXT_ATOMIC_WRITE_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".rustcode-write-{}-{sequence}.tmp",
            std::process::id()
        ));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(()),
        };
        if file.write_all(data).and_then(|_| file.flush()).is_err() {
            drop(file);
            let _ = fs::remove_file(&temp);
            return Err(());
        }
        drop(file);
        if fs::rename(&temp, target).is_err() {
            let _ = fs::remove_file(&temp);
            return Err(());
        }
        return Ok(());
    }
    Err(())
}

fn workspace_relative_path(bytes: &[u8]) -> Result<PathBuf, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    if text.is_empty() || text.contains('\0') {
        return Err(());
    }
    let path = Path::new(text);
    if path.is_absolute() {
        return Err(());
    }
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => return Err(()),
        }
    }
    if relative.as_os_str().is_empty() {
        return Err(());
    }
    Ok(relative)
}
