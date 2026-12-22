//! 扩展持久状态存储（宿主导入 `state_get` / `state_set` 的后端）。
//!
//! 每个扩展在 `extension-state.json` 中拥有独立的 key→value 表；所有值都是
//! UTF-8 字符串，受 key/value/条目数/总字节限制。写入通过同目录唯一临时文件
//! 加原子重命名完成，并保留文件中其它扩展的条目。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const STATE_FILE_NAME: &str = "extension-state.json";
pub const STATE_MAX_KEY_BYTES: usize = 256;
pub const STATE_MAX_VALUE_BYTES: usize = 64 * 1024;
pub const STATE_MAX_ENTRIES: usize = 1024;
pub const STATE_MAX_TOTAL_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateError {
    InvalidKey,
    ValueTooLarge,
    TooManyEntries,
    TotalTooLarge,
    Io(String),
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidKey => {
                write!(f, "state key must be 1..={STATE_MAX_KEY_BYTES} UTF-8 bytes")
            }
            Self::ValueTooLarge => {
                write!(f, "state value exceeds {STATE_MAX_VALUE_BYTES} bytes")
            }
            Self::TooManyEntries => {
                write!(f, "extension state exceeds {STATE_MAX_ENTRIES} keys")
            }
            Self::TotalTooLarge => write!(
                f,
                "extension state exceeds {STATE_MAX_TOTAL_BYTES} total bytes"
            ),
            Self::Io(message) => write!(f, "state I/O error: {message}"),
        }
    }
}

impl std::error::Error for StateError {}

fn total_bytes(values: &BTreeMap<String, String>) -> usize {
    values
        .iter()
        .map(|(key, value)| key.len() + value.len())
        .sum()
}

/// 把一条 key/value 写入内存表并检查全部限制；非法输入不会修改表。
pub fn upsert_state_entry(
    values: &mut BTreeMap<String, String>,
    key: &str,
    value: &str,
) -> Result<(), StateError> {
    if key.is_empty() || key.len() > STATE_MAX_KEY_BYTES {
        return Err(StateError::InvalidKey);
    }
    if value.len() > STATE_MAX_VALUE_BYTES {
        return Err(StateError::ValueTooLarge);
    }
    let previous = values.get(key);
    if previous.is_none() && values.len() >= STATE_MAX_ENTRIES {
        return Err(StateError::TooManyEntries);
    }
    let previous_len = previous.map_or(0, |old| key.len() + old.len());
    let new_total = total_bytes(values) - previous_len + key.len() + value.len();
    if new_total > STATE_MAX_TOTAL_BYTES {
        return Err(StateError::TotalTooLarge);
    }
    values.insert(key.to_string(), value.to_string());
    Ok(())
}

/// 读取某扩展的状态表；缺失或损坏的文件视为空状态。
pub fn load_extension_state(state_dir: &Path, extension: &str) -> BTreeMap<String, String> {
    let Ok(text) = fs::read_to_string(state_dir.join(STATE_FILE_NAME)) else {
        return BTreeMap::new();
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&text) else {
        return BTreeMap::new();
    };
    root.get(extension)
        .and_then(serde_json::Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| {
                    value.as_str().map(|value| (key.clone(), value.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 把该扩展的状态表合并写回 `state_dir/extension-state.json`（保留其它扩展
/// 的条目）；损坏的根文件会以空对象重建。
pub fn persist_extension_state(
    state_dir: &Path,
    extension: &str,
    values: &BTreeMap<String, String>,
) -> Result<(), StateError> {
    fs::create_dir_all(state_dir).map_err(|error| StateError::Io(error.to_string()))?;
    let path = state_dir.join(STATE_FILE_NAME);
    let mut root = fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if !root.is_object() {
        root = serde_json::json!({});
    }
    let object = root.as_object_mut().expect("object ensured");
    let entry = serde_json::Map::from_iter(
        values
            .iter()
            .map(|(key, value)| (key.clone(), serde_json::Value::String(value.clone()))),
    );
    object.insert(extension.to_string(), serde_json::Value::Object(entry));
    let mut rendered =
        serde_json::to_string_pretty(&root).map_err(|error| StateError::Io(error.to_string()))?;
    rendered.push('\n');
    atomic_write_state(&path, rendered.as_bytes())
}

fn atomic_write_state(path: &Path, bytes: &[u8]) -> Result<(), StateError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| STATE_FILE_NAME.into());
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(format!(".{file_name}.tmp-{}-{unique}", std::process::id()));
    fs::write(&temp, bytes).map_err(|error| StateError::Io(error.to_string()))?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(StateError::Io(error.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rc-ext-state-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn persists_extensions_independently_and_recovers_from_corruption() {
        let dir = temp_dir("roundtrip");
        let mut a = BTreeMap::new();
        upsert_state_entry(&mut a, "counter", "41").unwrap();
        upsert_state_entry(&mut a, "last", "hello").unwrap();
        persist_extension_state(&dir, "ext-a", &a).unwrap();
        let mut b = BTreeMap::new();
        upsert_state_entry(&mut b, "counter", "7").unwrap();
        persist_extension_state(&dir, "ext-b", &b).unwrap();
        upsert_state_entry(&mut a, "counter", "42").unwrap();
        persist_extension_state(&dir, "ext-a", &a).unwrap();

        let loaded_a = load_extension_state(&dir, "ext-a");
        assert_eq!(loaded_a.get("counter").map(String::as_str), Some("42"));
        assert_eq!(loaded_a.get("last").map(String::as_str), Some("hello"));
        let loaded_b = load_extension_state(&dir, "ext-b");
        assert_eq!(loaded_b.len(), 1);
        assert_eq!(loaded_b.get("counter").map(String::as_str), Some("7"));
        assert!(load_extension_state(&dir, "missing").is_empty());
        let leftovers = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .count();
        assert_eq!(leftovers, 0, "atomic state writes must clean up temp files");

        fs::write(dir.join(STATE_FILE_NAME), "{ not json").unwrap();
        assert!(load_extension_state(&dir, "ext-a").is_empty());
        persist_extension_state(&dir, "ext-a", &a).unwrap();
        assert_eq!(
            load_extension_state(&dir, "ext-a")
                .get("counter")
                .map(String::as_str),
            Some("42")
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn enforces_key_value_entry_and_total_limits_without_mutation() {
        let mut values = BTreeMap::new();
        assert_eq!(
            upsert_state_entry(&mut values, "", "x"),
            Err(StateError::InvalidKey)
        );
        assert_eq!(
            upsert_state_entry(&mut values, &"k".repeat(STATE_MAX_KEY_BYTES + 1), "x"),
            Err(StateError::InvalidKey)
        );
        assert!(upsert_state_entry(&mut values, &"k".repeat(STATE_MAX_KEY_BYTES), "x").is_ok());
        assert_eq!(
            upsert_state_entry(&mut values, "big", &"v".repeat(STATE_MAX_VALUE_BYTES + 1)),
            Err(StateError::ValueTooLarge)
        );
        assert!(upsert_state_entry(&mut values, "max", &"v".repeat(STATE_MAX_VALUE_BYTES)).is_ok());

        // Per-extension byte cap rejects the overflowing entry and leaves state intact.
        let mut capped = BTreeMap::new();
        let mut accepted = 0usize;
        for index in 0..64 {
            match upsert_state_entry(
                &mut capped,
                &format!("value-{index}"),
                &"v".repeat(STATE_MAX_VALUE_BYTES),
            ) {
                Ok(()) => accepted += 1,
                Err(StateError::TotalTooLarge) => break,
                Err(other) => panic!("unexpected state error: {other:?}"),
            }
        }
        assert_eq!(accepted, 7, "512 KiB budget fits seven 64 KiB values");
        let before = capped.clone();
        assert_eq!(
            upsert_state_entry(&mut capped, "overflow", &"v".repeat(STATE_MAX_VALUE_BYTES)),
            Err(StateError::TotalTooLarge)
        );
        assert_eq!(capped, before);

        // Entry count cap applies once the byte budget is not the limiting factor.
        let mut many = BTreeMap::new();
        for index in 0..STATE_MAX_ENTRIES {
            upsert_state_entry(&mut many, &format!("{index:04}"), "x").unwrap();
        }
        assert_eq!(
            upsert_state_entry(&mut many, "extra", "x"),
            Err(StateError::TooManyEntries)
        );
    }
}
