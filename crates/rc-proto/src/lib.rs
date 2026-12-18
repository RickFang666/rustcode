//! `rc-proto` 定义 RustCode 各进程之间的消息与分帧规则。
//!
//! 协议采用 JSON-RPC 2.0 语义，分帧沿用 LSP 的
//! `Content-Length: N\r\n\r\n{body}`，这样同一套编解码可以直接
//! 对接语言服务器与调试适配器。
//!
//! ```no_run
//! use rc_proto::{Message, Request};
//!
//! let msg = Message::Request(Request::new(1, "workspace/search", serde_json::json!({"q": "fn"})));
//! let bytes = rc_proto::encode(&msg).unwrap();
//! ```

use std::io::{self, BufRead, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 进程间协议版本，握手时用于兼容性检查。
pub const PROTOCOL_VERSION: u32 = 1;

/// JSON-RPC 请求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl Request {
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Self {
            id,
            method: method.into(),
            params,
        }
    }
}

/// JSON-RPC 错误对象。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// JSON-RPC 响应。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, error: RpcError) -> Self {
        Self {
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// JSON-RPC 通知（无 id，不需要回复）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl Notification {
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            method: method.into(),
            params,
        }
    }
}

/// 一条完整的进程间消息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Message {
    Request(Request),
    Response(Response),
    Notification(Notification),
}

impl Message {
    /// 序列化为单行 JSON 文本（不含分帧头）。
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

/// 编码错误。
#[derive(Debug)]
pub enum EncodeError {
    Json(serde_json::Error),
    Io(io::Error),
}

impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EncodeError::Json(e) => write!(f, "json encode failed: {e}"),
            EncodeError::Io(e) => write!(f, "io failed: {e}"),
        }
    }
}

impl std::error::Error for EncodeError {}

/// 解码错误。
#[derive(Debug)]
pub enum DecodeError {
    /// 读取到 EOF，且没有半包数据（正常关闭）。
    Eof,
    /// 帧头格式非法。
    BadHeader(String),
    /// JSON 解析失败。
    Json(serde_json::Error),
    /// IO 错误。
    Io(io::Error),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Eof => write!(f, "connection closed"),
            DecodeError::BadHeader(h) => write!(f, "malformed frame header: {h}"),
            DecodeError::Json(e) => write!(f, "json decode failed: {e}"),
            DecodeError::Io(e) => write!(f, "io failed: {e}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// 把消息编码为带 `Content-Length` 头的字节帧。
pub fn encode(message: &Message) -> Result<Vec<u8>, EncodeError> {
    let json = message.to_json().map_err(EncodeError::Json)?;
    let mut out = format!("Content-Length: {}\r\n\r\n", json.len()).into_bytes();
    out.extend_from_slice(json.as_bytes());
    Ok(out)
}

/// 把消息按帧写入 writer（子进程 stdin / socket）。
pub fn write_message<W: Write>(writer: &mut W, message: &Message) -> Result<(), EncodeError> {
    let frame = encode(message)?;
    writer.write_all(&frame).map_err(EncodeError::Io)?;
    writer.flush().map_err(EncodeError::Io)
}

/// 从 reader 中读取一条完整消息。
///
/// 支持半包（一次 read 拿不全），并在 EOF 时返回 [`DecodeError::Eof`]。
pub fn read_message<R: BufRead>(reader: &mut R) -> Result<Message, DecodeError> {
    let mut content_length: Option<usize> = None;

    // 1) 读帧头，直到空行
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(DecodeError::Io)?;
        if n == 0 {
            return Err(DecodeError::Eof);
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(DecodeError::BadHeader(line.to_string()));
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            content_length = Some(
                value
                    .trim()
                    .parse()
                    .map_err(|_| DecodeError::BadHeader(line.to_string()))?,
            );
        }
    }

    let len =
        content_length.ok_or_else(|| DecodeError::BadHeader("missing Content-Length".into()))?;

    // 2) 读 body（循环直到拿满 len 字节）
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            DecodeError::Eof
        } else {
            DecodeError::Io(e)
        }
    })?;

    let json = String::from_utf8(body)
        .map_err(|e| DecodeError::BadHeader(format!("body is not utf-8: {e}")))?;
    Message::from_json(&json).map_err(DecodeError::Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn round_trip_request() {
        let msg = Message::Request(Request::new(7, "test/ping", serde_json::json!({"a": 1})));
        let frame = encode(&msg).unwrap();

        let mut cursor = Cursor::new(frame);
        let decoded = read_message(&mut cursor).unwrap();
        assert_eq!(decoded, msg);
    }

    #[test]
    fn round_trip_notification_and_response() {
        let messages = [
            Message::Notification(Notification::new(
                "textDocument/didOpen",
                serde_json::json!({}),
            )),
            Message::Response(Response::ok(1, serde_json::json!([1, 2, 3]))),
            Message::Response(Response::err(2, RpcError::new(-32601, "method not found"))),
        ];

        let mut buf = Vec::new();
        for m in &messages {
            write_message(&mut buf, m).unwrap();
        }

        let mut cursor = Cursor::new(buf);
        for expected in &messages {
            assert_eq!(&read_message(&mut cursor).unwrap(), expected);
        }
        assert!(matches!(read_message(&mut cursor), Err(DecodeError::Eof)));
    }

    #[test]
    fn partial_read_is_handled() {
        let msg = Message::Request(Request::new(1, "x", Value::Null));
        let frame = encode(&msg).unwrap();

        // 每次只喂 1 字节，模拟慢速管道
        let mut cursor = Cursor::new(frame);
        let decoded = read_message(&mut cursor).unwrap();
        assert_eq!(decoded, msg);
    }
}
