//! 文本缓冲：Rope + 行列坐标换算 + 事务化编辑。
//!
//! 所有修改都返回 [`Transaction`]，调用方把它交给 [`crate::History`]
//! 即可获得撤销/重做；直接丢弃事务则等同于「不可撤销编辑」。

use std::fs;
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::Path;

use ropey::Rope;

use crate::transaction::Transaction;
use crate::Point;

/// 文件编码。当前支持 UTF-8（含 BOM）与 UTF-16 LE/BE。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

/// 可变文本缓冲。
#[derive(Debug, Clone, Default)]
pub struct TextBuffer {
    rope: Rope,
    encoding: TextEncoding,
}

/// 文本缓冲的只读快照。
///
/// `Rope` 内部以节点共享，克隆是 O(1) 级别，因此快照可以零成本地
/// 交给语法解析、LSP 同步、搜索等后台任务，且不需要任何锁。
#[derive(Debug, Clone, Default)]
pub struct BufferSnapshot {
    rope: Rope,
}

impl TextBuffer {
    /// 空缓冲。
    pub fn new() -> Self {
        Self {
            rope: Rope::new(),
            encoding: TextEncoding::Utf8,
        }
    }

    /// 从字符串构造。
    #[allow(clippy::should_implement_trait)] // 语义与 FromStr::from_str 一致，但避免引入 ParseErr
    pub fn from_str(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
            encoding: TextEncoding::Utf8,
        }
    }

    /// 从 reader 读取全部内容。
    pub fn from_reader<R: Read>(mut reader: R) -> io::Result<Self> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes)?;
        Self::from_bytes(bytes)
    }

    /// 从字节构造，识别 UTF-8/UTF-16 BOM。
    ///
    /// 非法 UTF-8 会被拒绝而不是静默替换，避免保存时破坏原文件。
    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        let (text, encoding) = decode_bytes(bytes)?;
        Ok(Self {
            rope: Rope::from_str(&text),
            encoding,
        })
    }

    /// 从文件加载。
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = fs::File::open(path)?;
        let mut buf = io::BufReader::new(file);
        Self::from_reader(&mut buf)
    }

    /// 当前文件编码。
    pub fn encoding(&self) -> TextEncoding {
        self.encoding
    }

    /// 原子式保存：先写同目录临时文件，再替换目标，保留原编码与换行。
    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        let bytes = encode_text(&self.to_string(), self.encoding);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("untitled");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp_path = path.with_file_name(format!(
            ".{file_name}.rustcode-{}-{unique}.tmp",
            std::process::id()
        ));

        let result = (|| {
            let mut file = io::BufWriter::new(
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temp_path)?,
            );
            file.write_all(&bytes)?;
            file.flush()?;
            file.get_ref().sync_all()?;
            drop(file);
            fs::rename(&temp_path, path)
        })();

        if result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        result
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    pub(crate) fn rope_mut(&mut self) -> &mut Rope {
        &mut self.rope
    }

    /// 生成只读快照（O(1) 克隆）。
    pub fn snapshot(&self) -> BufferSnapshot {
        BufferSnapshot {
            rope: self.rope.clone(),
        }
    }

    // ---------- 容量 ----------

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    pub fn is_empty(&self) -> bool {
        self.rope.len_chars() == 0
    }

    // ---------- 坐标换算 ----------

    /// 字符偏移 -> 行列。
    pub fn char_to_point(&self, offset: usize) -> Point {
        let offset = offset.min(self.len_chars());
        let line = self.rope.char_to_line(offset);
        let line_start = self.rope.line_to_char(line);
        Point::new(line as u32, (offset - line_start) as u32)
    }

    /// 行列 -> 字符偏移（越界自动收敛到最近合法位置）。
    pub fn point_to_char(&self, point: Point) -> usize {
        if self.rope.len_lines() == 0 {
            return 0;
        }
        let last_line = self.rope.len_lines() - 1;
        let line = (point.line as usize).min(last_line);
        let start = self.rope.line_to_char(line);
        // 行列坐标不能把光标放进换行符；CRLF 也只对应内容末尾。
        let line_len = self.line_text(line).chars().count();
        let col = (point.column as usize).min(line_len);
        start + col
    }

    /// 行号 -> 该行首字符偏移。
    pub fn line_to_char(&self, line: usize) -> usize {
        if line >= self.rope.len_lines() {
            self.len_chars()
        } else {
            self.rope.line_to_char(line)
        }
    }

    /// 字符偏移 -> 行号。
    pub fn char_to_line(&self, offset: usize) -> usize {
        let offset = offset.min(self.len_chars());
        if self.rope.len_lines() == 0 {
            0
        } else {
            self.rope.char_to_line(offset)
        }
    }

    /// 取某一行的文本（不含换行符）。
    pub fn line_text(&self, line: usize) -> String {
        if line >= self.rope.len_lines() {
            return String::new();
        }
        let start = self.rope.line_to_char(line);
        let end = self.rope.line_to_char(line + 1);
        let mut text: String = self.rope.slice(start..end).to_string();
        while text.ends_with('\n') || text.ends_with('\r') {
            text.pop();
        }
        text
    }

    /// 取区间文本（字符偏移）。
    pub fn text_range(&self, range: Range<usize>) -> String {
        let len = self.len_chars();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        self.rope.slice(start..end).to_string()
    }

    // ---------- 编辑 ----------

    /// 在 `at` 处插入文本，返回可撤销事务。
    pub fn insert(&mut self, at: usize, text: &str) -> Transaction {
        let at = at.min(self.len_chars());
        let tx = Transaction::insert(at, text);
        tx.apply_to(&mut self.rope);
        tx
    }

    /// 删除 `[start, end)`，返回可撤销事务。
    pub fn delete(&mut self, range: Range<usize>) -> Transaction {
        let len = self.len_chars();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        if start == end {
            return Transaction::new();
        }
        let old_text = self.text_range(start..end);
        let tx = Transaction::delete(start, end, old_text);
        tx.apply_to(&mut self.rope);
        tx
    }

    /// 替换 `[start, end)`，返回可撤销事务。
    pub fn replace_range(&mut self, range: Range<usize>, text: &str) -> Transaction {
        let len = self.len_chars();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        let old_text = self.text_range(start..end);
        let tx = Transaction::replace(start, end, old_text, text);
        tx.apply_to(&mut self.rope);
        tx
    }

    /// 正向应用事务。
    pub fn apply(&mut self, tx: &Transaction) {
        tx.apply_to(&mut self.rope);
    }

    /// 反向应用事务（撤销）。
    pub fn revert(&mut self, tx: &Transaction) {
        tx.invert().apply_to(&mut self.rope);
    }
}

impl std::fmt::Display for TextBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for chunk in self.rope.chunks() {
            f.write_str(chunk)?;
        }
        Ok(())
    }
}

impl BufferSnapshot {
    /// 空快照。
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    pub fn is_empty(&self) -> bool {
        self.len_chars() == 0
    }

    pub fn char_to_line(&self, offset: usize) -> usize {
        let offset = offset.min(self.len_chars());
        if self.rope.len_lines() == 0 {
            0
        } else {
            self.rope.char_to_line(offset)
        }
    }

    pub fn line_to_char(&self, line: usize) -> usize {
        if line >= self.rope.len_lines() {
            self.len_chars()
        } else {
            self.rope.line_to_char(line)
        }
    }

    pub fn char_to_point(&self, offset: usize) -> Point {
        let offset = offset.min(self.len_chars());
        let line = self.char_to_line(offset);
        Point::new(line as u32, (offset - self.line_to_char(line)) as u32)
    }

    pub fn line_text(&self, line: usize) -> String {
        if line >= self.rope.len_lines() {
            return String::new();
        }
        let start = self.rope.line_to_char(line);
        let end = self.rope.line_to_char(line + 1);
        let mut text: String = self.rope.slice(start..end).to_string();
        while text.ends_with('\n') || text.ends_with('\r') {
            text.pop();
        }
        text
    }

    pub fn text_range(&self, range: Range<usize>) -> String {
        let len = self.len_chars();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        self.rope.slice(start..end).to_string()
    }
}

impl std::fmt::Display for BufferSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for chunk in self.rope.chunks() {
            f.write_str(chunk)?;
        }
        Ok(())
    }
}

impl From<&str> for TextBuffer {
    fn from(text: &str) -> Self {
        Self::from_str(text)
    }
}

fn decode_bytes(bytes: Vec<u8>) -> io::Result<(String, TextEncoding)> {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true).map(|text| (text, TextEncoding::Utf16Le));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false).map(|text| (text, TextEncoding::Utf16Be));
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        let text = String::from_utf8(bytes[3..].to_vec())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        return Ok((text, TextEncoding::Utf8Bom));
    }

    String::from_utf8(bytes)
        .map(|text| (text, TextEncoding::Utf8))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> io::Result<String> {
    if !bytes.len().is_multiple_of(2) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "UTF-16 input has an odd byte length",
        ));
    }
    let units = bytes.as_chunks::<2>().0.iter().map(|pair| {
        if little_endian {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        }
    });
    char::decode_utf16(units)
        .map(|result| result.map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)))
        .collect()
}

fn encode_text(text: &str, encoding: TextEncoding) -> Vec<u8> {
    match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut out = vec![0xEF, 0xBB, 0xBF];
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Utf16Le => {
            let mut out = vec![0xFF, 0xFE];
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
        TextEncoding::Utf16Be => {
            let mut out = vec![0xFE, 0xFF];
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_delete_round_trip() {
        let mut buf = TextBuffer::from_str("hello");
        let tx = buf.insert(5, " world");
        assert_eq!(buf.to_string(), "hello world");

        let del = buf.delete(0..6);
        assert_eq!(buf.to_string(), "world");

        buf.revert(&del);
        assert_eq!(buf.to_string(), "hello world");
        buf.revert(&tx);
        assert_eq!(buf.to_string(), "hello");
    }

    #[test]
    fn line_and_point_conversions() {
        let buf = TextBuffer::from_str("ab\ncd\r\nef");
        assert_eq!(buf.len_lines(), 3);

        assert_eq!(buf.line_text(0), "ab");
        assert_eq!(buf.line_text(1), "cd");
        assert_eq!(buf.line_text(2), "ef");

        assert_eq!(buf.point_to_char(Point::new(1, 1)), 4);
        assert_eq!(buf.char_to_point(4), Point::new(1, 1));
        assert_eq!(buf.char_to_point(0), Point::new(0, 0));
    }

    #[test]
    fn unicode_columns_count_chars_not_bytes() {
        let buf = TextBuffer::from_str("中文\nabc");
        assert_eq!(buf.point_to_char(Point::new(0, 2)), 2);
        assert_eq!(buf.char_to_point(2), Point::new(0, 2));
        assert_eq!(buf.char_to_point(3), Point::new(1, 0));
    }

    #[test]
    fn snapshot_is_isolated_from_later_edits() {
        let mut buf = TextBuffer::from_str("one");
        let snap = buf.snapshot();
        buf.insert(3, " two");
        assert_eq!(snap.to_string(), "one");
        assert_eq!(buf.to_string(), "one two");
    }

    #[test]
    fn out_of_range_positions_are_clamped() {
        let mut buf = TextBuffer::from_str("abc");
        assert_eq!(buf.point_to_char(Point::new(99, 99)), 3);
        assert_eq!(buf.char_to_point(999), Point::new(0, 3));
        assert!(buf.delete(10..20).is_empty());
        assert_eq!(buf.to_string(), "abc");
    }

    #[test]
    fn save_preserves_bom_utf16_and_crlf() {
        let dir = std::env::temp_dir().join(format!("rc-buffer-io-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let bom_path = dir.join("bom.txt");
        let mut bom = Vec::from([0xEF, 0xBB, 0xBF]);
        bom.extend_from_slice("中文\r\nabc".as_bytes());
        let buf = TextBuffer::from_bytes(bom).unwrap();
        assert_eq!(buf.encoding(), TextEncoding::Utf8Bom);
        buf.save(&bom_path).unwrap();
        // 第二次保存覆盖已有文件，验证 Windows 上的替换路径。
        buf.save(&bom_path).unwrap();
        assert_eq!(fs::read(&bom_path).unwrap(), {
            let mut expected = vec![0xEF, 0xBB, 0xBF];
            expected.extend_from_slice("中文\r\nabc".as_bytes());
            expected
        });

        let utf16_path = dir.join("utf16.txt");
        let mut utf16 = vec![0xFF, 0xFE];
        for unit in "中A\r\n".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let buf = TextBuffer::from_bytes(utf16).unwrap();
        assert_eq!(buf.to_string(), "中A\r\n");
        buf.save(&utf16_path).unwrap();
        let loaded = TextBuffer::load(&utf16_path).unwrap();
        assert_eq!(loaded.encoding(), TextEncoding::Utf16Le);
        assert_eq!(loaded.to_string(), "中A\r\n");

        assert!(TextBuffer::from_bytes(vec![0xFF, 0x00, 0xFF]).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn point_columns_never_enter_crlf() {
        let buf = TextBuffer::from_str("ab\r\ncd");
        assert_eq!(buf.point_to_char(Point::new(0, 999)), 2);
        assert_eq!(buf.char_to_point(2), Point::new(0, 2));
    }

    #[test]
    fn empty_buffer_edge_cases() {
        let buf = TextBuffer::new();
        assert!(buf.is_empty());
        assert_eq!(buf.point_to_char(Point::new(5, 5)), 0);
        assert_eq!(buf.line_text(0), "");
    }
}
