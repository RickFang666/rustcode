//! VS Code-style editor minimap and overview ruler support.
//!
//! The minimap renders a compact, cached projection of the active document.
//! It never draws text glyphs through egui; instead it maps syntax-highlighted
//! spans to tiny colour blocks, keeping per-frame work bounded even for large
//! files.

use std::path::PathBuf;
use std::sync::Arc;

use crate::document::DocumentState;
use rc_workspace::Settings;

pub const MINIMAP_WIDTH: f32 = 90.0;
pub const OVERVIEW_RULER_WIDTH: f32 = 10.0;
const MAX_CACHED_SAMPLES: usize = 220;
const NOMINAL_SAMPLE_STEP: f32 = 1.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinimapSize {
    Proportional,
    Fill,
    Fit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinimapShowSlider {
    Always,
    Mouseover,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MinimapConfig {
    pub enabled: bool,
    pub render_characters: bool,
    pub max_column: usize,
    pub size: MinimapSize,
    pub show_slider: MinimapShowSlider,
    pub scale: usize,
    pub overview_ruler_border: bool,
    pub tab_size: usize,
}

impl MinimapConfig {
    pub fn from_settings(settings: &Settings) -> Self {
        let extra = &settings.extra;
        let enabled = extra
            .get("editor.minimap.enabled")
            .and_then(serde_json::Value::as_bool)
            .or(settings.editor.minimap_enabled)
            .unwrap_or(true);
        let render_characters = extra
            .get("editor.minimap.renderCharacters")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let max_column = extra
            .get("editor.minimap.maxColumn")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(120)
            .clamp(20, 500) as usize;
        let size = match extra
            .get("editor.minimap.size")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("proportional")
        {
            "fill" => MinimapSize::Fill,
            "fit" => MinimapSize::Fit,
            _ => MinimapSize::Proportional,
        };
        let show_slider = match extra
            .get("editor.minimap.showSlider")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("mouseover")
        {
            "always" => MinimapShowSlider::Always,
            _ => MinimapShowSlider::Mouseover,
        };
        let scale = extra
            .get("editor.minimap.scale")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1)
            .clamp(1, 3) as usize;
        let overview_ruler_border = extra
            .get("editor.overviewRulerBorder")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let tab_size = settings.editor.tab_size.unwrap_or(4).clamp(1, 16) as usize;
        Self {
            enabled,
            render_characters,
            max_column,
            size,
            show_slider,
            scale,
            overview_ruler_border,
            tab_size,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MinimapSpan {
    pub start: usize,
    pub len: usize,
    pub color: [u8; 4],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MinimapSample {
    pub line: usize,
    pub column_count: usize,
    pub spans: Vec<MinimapSpan>,
}

#[derive(Debug, Clone)]
struct MinimapCache {
    path: PathBuf,
    line_count: usize,
    max_column: usize,
    tab_size: usize,
    theme_name: String,
    samples: Vec<MinimapSample>,
}

#[derive(Debug)]
struct MinimapRenderCache {
    rect: [u32; 4],
    text_left: u32,
    text_right: u32,
    render_characters: bool,
    size: MinimapSize,
    scale: usize,
    version: u64,
    mesh: Arc<egui::Mesh>,
}

/// Cached minimap projection plus per-frame geometry used by tests/diagnostics.
#[derive(Debug, Default)]
pub struct MinimapState {
    cache: Option<MinimapCache>,
    render_cache: Option<MinimapRenderCache>,
    version: u64,
    pub last_rect: Option<egui::Rect>,
    pub last_rendered_samples: usize,
    pub last_overview_marks: usize,
}

impl MinimapState {
    pub fn new() -> Self {
        Self::default()
    }

    fn clear_cache(&mut self) {
        if self.cache.take().is_some() {
            self.version = self.version.wrapping_add(1);
        }
        self.render_cache = None;
    }

    /// Drop the cached document projection after edits, reloads or theme changes.
    pub fn invalidate(&mut self) {
        self.clear_cache();
    }

    /// Build (or reuse) a bounded projection of the active document.
    pub fn ensure_cache(&mut self, document: &DocumentState, config: &MinimapConfig) {
        let line_count = document.view.line_count().max(1);
        let theme_name = document.view.theme().name.clone();
        let reusable = self.cache.as_ref().is_some_and(|cache| {
            cache.path == document.path
                && cache.line_count == line_count
                && cache.max_column == config.max_column
                && cache.tab_size == config.tab_size
                && cache.theme_name == theme_name
        });
        if reusable {
            return;
        }

        let stride = line_count.div_ceil(MAX_CACHED_SAMPLES).max(1);
        let default_color = {
            let color = document.view.theme().default_fg;
            [color.r, color.g, color.b, color.a]
        };
        let mut samples = Vec::with_capacity(line_count.div_ceil(stride) + 1);
        let mut line = 0usize;
        while line < line_count {
            samples.push(build_sample(
                document,
                line,
                config.max_column,
                config.tab_size,
                default_color,
            ));
            line = line.saturating_add(stride);
        }
        let last = line_count.saturating_sub(1);
        if samples.last().map(|sample| sample.line) != Some(last) {
            samples.push(build_sample(
                document,
                last,
                config.max_column,
                config.tab_size,
                default_color,
            ));
        }
        self.version = self.version.wrapping_add(1);
        self.cache = Some(MinimapCache {
            path: document.path.clone(),
            line_count,
            max_column: config.max_column,
            tab_size: config.tab_size,
            theme_name,
            samples,
        });
    }

    /// Keep the bounded cache coherent after an edit. Single-line edits
    /// refresh at most one sampled row; structural/multi-edit transactions
    /// fall back to rebuilding on the next frame.
    pub fn sync_after_edit(
        &mut self,
        document: &DocumentState,
        transaction: Option<&rc_core::Transaction>,
    ) {
        let Some(transaction) = transaction else {
            self.clear_cache();
            return;
        };
        if transaction.edits.len() != 1 {
            self.clear_cache();
            return;
        }
        let edit = &transaction.edits[0];
        if edit.old_text.contains(['\n', '\r']) || edit.new_text.contains(['\n', '\r']) {
            self.clear_cache();
            return;
        }
        let stale = self.cache.as_ref().is_some_and(|cache| {
            cache.path != document.path
                || cache.line_count != document.view.line_count().max(1)
                || cache.theme_name != document.view.theme().name
        });
        if stale {
            self.clear_cache();
            return;
        }
        let line = document.buffer.char_to_point(edit.start).line as usize;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        let Some(sample) = cache.samples.iter_mut().find(|sample| sample.line == line) else {
            return;
        };
        let color = document.view.theme().default_fg;
        *sample = build_sample(
            document,
            line,
            cache.max_column,
            cache.tab_size,
            [color.r, color.g, color.b, color.a],
        );
        self.version = self.version.wrapping_add(1);
        self.render_cache = None;
    }

    /// Return a cached triangle mesh for the minimap sample layer. A scroll
    /// frame adds this single `Arc<Mesh>` shape instead of thousands of rects.
    pub fn ensure_mesh(
        &mut self,
        rect: egui::Rect,
        text_left: f32,
        text_right: f32,
        config: &MinimapConfig,
    ) -> Option<Arc<egui::Mesh>> {
        if !config.enabled {
            return None;
        }
        let rect_key = [
            rect.min.x.to_bits(),
            rect.min.y.to_bits(),
            rect.max.x.to_bits(),
            rect.max.y.to_bits(),
        ];
        let reusable = self.render_cache.as_ref().is_some_and(|cache| {
            cache.rect == rect_key
                && cache.text_left == text_left.to_bits()
                && cache.text_right == text_right.to_bits()
                && cache.render_characters == config.render_characters
                && cache.size == config.size
                && cache.scale == config.scale
                && cache.version == self.version
        });
        if reusable {
            return self
                .render_cache
                .as_ref()
                .map(|cache| Arc::clone(&cache.mesh));
        }

        let line_count = self.cached_line_count().max(1);
        let text_width = (text_right - text_left - 2.0).max(1.0);
        let pixels_per_column = text_width / config.max_column.max(1) as f32;
        let character_step = (pixels_per_column * 1.42).max(1.35);
        let character_width = (character_step - 0.42).max(0.55);
        let mut mesh = egui::Mesh::default();
        for sample in self.samples() {
            let y = sample_y(sample.line, line_count, rect, config);
            if y < rect.top() - 1.0 || y > rect.bottom() + 1.0 {
                continue;
            }
            for span in &sample.spans {
                let color = egui::Color32::from_rgba_unmultiplied(
                    span.color[0],
                    span.color[1],
                    span.color[2],
                    210,
                );
                if config.render_characters {
                    let mut column = span.start;
                    let end_column = span.start.saturating_add(span.len);
                    while column < end_column {
                        let x = text_left + column as f32 * pixels_per_column;
                        if x + character_width > text_right {
                            break;
                        }
                        mesh.add_colored_rect(
                            egui::Rect::from_min_size(
                                egui::pos2(x, y - 0.85),
                                egui::vec2(character_width, 1.7),
                            ),
                            color,
                        );
                        column = column.saturating_add(2);
                    }
                } else {
                    let start_x = text_left + span.start as f32 * pixels_per_column;
                    let end_x =
                        text_left + span.start.saturating_add(span.len) as f32 * pixels_per_column;
                    mesh.add_colored_rect(
                        egui::Rect::from_min_max(
                            egui::pos2(start_x, y - 0.65),
                            egui::pos2(end_x.min(text_right).max(start_x + 0.55), y + 0.65),
                        ),
                        color,
                    );
                }
            }
        }
        let mesh = Arc::new(mesh);
        self.render_cache = Some(MinimapRenderCache {
            rect: rect_key,
            text_left: text_left.to_bits(),
            text_right: text_right.to_bits(),
            render_characters: config.render_characters,
            size: config.size,
            scale: config.scale,
            version: self.version,
            mesh: Arc::clone(&mesh),
        });
        Some(mesh)
    }

    pub fn cache_len(&self) -> usize {
        self.cache.as_ref().map_or(0, |cache| cache.samples.len())
    }

    pub fn samples(&self) -> &[MinimapSample] {
        self.cache
            .as_ref()
            .map(|cache| cache.samples.as_slice())
            .unwrap_or(&[])
    }

    pub fn cached_line_count(&self) -> usize {
        self.cache.as_ref().map_or(0, |cache| cache.line_count)
    }
}

fn build_sample(
    document: &DocumentState,
    line: usize,
    max_column: usize,
    tab_size: usize,
    default_color: [u8; 4],
) -> MinimapSample {
    let rendered = document.view.render_line(line);
    let mut spans = Vec::new();
    let mut column = 0usize;
    for span in &rendered.spans {
        let mut span_start = column;
        let mut span_len = 0usize;
        for ch in span.text.chars() {
            if column >= max_column {
                break;
            }
            let advance = if ch == '\t' {
                tab_size - (column % tab_size)
            } else {
                1
            };
            let width = advance.min(max_column - column);
            if width > 0 {
                if span_len == 0 {
                    span_start = column;
                }
                column += width;
                span_len += width;
            }
        }
        if span_len > 0 {
            let color = span
                .style
                .fg
                .map(|color| [color.r, color.g, color.b, color.a])
                .unwrap_or(default_color);
            let can_merge = spans.last().is_some_and(|previous: &MinimapSpan| {
                previous.start + previous.len == span_start && previous.color == color
            });
            if can_merge {
                if let Some(previous) = spans.last_mut() {
                    previous.len += span_len;
                }
            } else {
                spans.push(MinimapSpan {
                    start: span_start,
                    len: span_len,
                    color,
                });
            }
        }
    }
    MinimapSample {
        line,
        column_count: column.min(max_column),
        spans,
    }
}

/// Vertical position of one minimap sample inside `rect`.
pub fn sample_y(line: usize, line_count: usize, rect: egui::Rect, config: &MinimapConfig) -> f32 {
    if line_count <= 1 {
        return rect.top() + 1.0;
    }
    let max_index = (line_count - 1) as f32;
    let line = line.min(line_count - 1) as f32;
    let available = (rect.height() - 3.0).max(1.0);
    let nominal_step = config.scale as f32 * NOMINAL_SAMPLE_STEP;
    let y = match config.size {
        MinimapSize::Fill => rect.top() + 1.0 + (line / max_index) * available,
        MinimapSize::Fit => {
            let step = nominal_step.min(available / max_index);
            rect.top() + 1.0 + line * step
        }
        MinimapSize::Proportional => {
            let total = max_index * nominal_step;
            if total <= available {
                rect.top() + 1.0 + line * nominal_step
            } else {
                rect.top() + 1.0 + (line / max_index) * available
            }
        }
    };
    y.min(rect.bottom() - 2.0)
}

/// Y coordinate of a diagnostic/quick-diff marker on the overview ruler.
pub fn overview_y(line: usize, line_count: usize, rect: egui::Rect) -> f32 {
    if line_count <= 1 {
        return rect.top() + 2.0;
    }
    let fraction = line.min(line_count - 1) as f32 / (line_count - 1) as f32;
    (rect.top() + 2.0 + fraction * (rect.height() - 4.0).max(0.0))
        .clamp(rect.top() + 1.0, rect.bottom() - 2.0)
}

/// Compute the vertical scroll offset that centers `fraction` (0..=1) in the
/// editor viewport. Returns `(target_line, clamped_scroll_offset)`.
pub fn scroll_target_for_fraction(
    fraction: f32,
    line_count: usize,
    line_height: f32,
    viewport_height: f32,
) -> (usize, f32) {
    let line_count = line_count.max(1);
    let fraction = fraction.clamp(0.0, 1.0);
    let target_line = ((line_count.saturating_sub(1) as f32) * fraction).round() as usize;
    let visible_rows = (viewport_height / line_height.max(1.0)).max(1.0);
    let content_height = line_count as f32 * line_height;
    let max_scroll = (content_height - viewport_height).max(0.0);
    let top_line = target_line as f32 - visible_rows * 0.5;
    let scroll = (top_line * line_height).clamp(0.0, max_scroll);
    (target_line, scroll)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::{Merge, Point};

    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rc-minimap-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("main.rs")
    }

    #[test]
    fn reads_vscode_minimap_settings_and_clamps_values() {
        let defaults = MinimapConfig::from_settings(&Settings::default_settings());
        assert!(defaults.enabled);
        assert!(defaults.render_characters);
        assert_eq!(defaults.max_column, 120);
        assert_eq!(defaults.size, MinimapSize::Proportional);
        assert_eq!(defaults.show_slider, MinimapShowSlider::Mouseover);
        assert_eq!(defaults.scale, 1);
        assert!(defaults.overview_ruler_border);

        let settings = Settings::from_jsonc(
            r#"{
                "editor": {"minimapEnabled": true, "tabSize": 8},
                "editor.minimap.enabled": true,
                "editor.minimap.renderCharacters": false,
                "editor.minimap.maxColumn": 999,
                "editor.minimap.size": "fill",
                "editor.minimap.showSlider": "always",
                "editor.minimap.scale": 9,
                "editor.overviewRulerBorder": false
            }"#,
        )
        .unwrap();
        let config = MinimapConfig::from_settings(&settings);
        assert!(!config.render_characters);
        assert_eq!(config.max_column, 500);
        assert_eq!(config.size, MinimapSize::Fill);
        assert_eq!(config.show_slider, MinimapShowSlider::Always);
        assert_eq!(config.scale, 3);
        assert_eq!(config.tab_size, 8);
        assert!(!config.overview_ruler_border);

        let disabled = Settings::from_jsonc(r#"{"editor.minimap.enabled": false}"#).unwrap();
        assert!(!MinimapConfig::from_settings(&disabled).enabled);
    }

    #[test]
    fn caches_syntax_coloured_samples_and_invalidates_after_edit() {
        let path = fixture("cache");
        std::fs::write(&path, "fn main() {\n    let value = 42; // comment\n}\n").unwrap();
        let (mut document, _) = DocumentState::open(path);
        let config = MinimapConfig::from_settings(&Settings::default_settings());
        let mut state = MinimapState::new();
        let initial_lines = document.view.line_count();
        state.ensure_cache(&document, &config);
        assert_eq!(state.cached_line_count(), initial_lines);
        assert_eq!(state.cache_len(), initial_lines);
        let samples = state.samples().to_vec();
        assert!(samples[1].column_count >= 20);
        assert!(
            samples[1].spans.len() >= 2,
            "syntax colours should be retained"
        );
        assert!(samples[1]
            .spans
            .iter()
            .all(|span| span.start + span.len <= 120));

        state.ensure_cache(&document, &config);
        assert_eq!(state.samples(), samples.as_slice());

        let tx = document.buffer.insert(0, "// generated header\n");
        document.history.push(tx, Merge::None);
        let parsed = document.syntax.parse(&document.buffer);
        document
            .view
            .set_document(document.buffer.snapshot(), parsed);
        document.cursor = Point::new(1, 0);
        state.invalidate();
        state.ensure_cache(&document, &config);
        assert_eq!(state.cached_line_count(), initial_lines + 1);
        assert!(state.samples()[0].column_count <= 21);
    }

    #[test]
    fn large_documents_are_sampled_to_a_bounded_cache() {
        let path = fixture("large");
        let source = (0..20_000)
            .map(|index| format!("let value_{index} = {index}; let other = value_{index} + 1;\n"))
            .collect::<String>();
        std::fs::write(&path, source).unwrap();
        let (document, _) = DocumentState::open(path);
        let config = MinimapConfig::from_settings(&Settings::default_settings());
        let mut state = MinimapState::new();
        let total_lines = document.view.line_count();
        state.ensure_cache(&document, &config);
        assert!(state.cache_len() <= MAX_CACHED_SAMPLES + 1);
        assert_eq!(state.cached_line_count(), total_lines);
        assert_eq!(state.samples().first().unwrap().line, 0);
        assert_eq!(state.samples().last().unwrap().line, total_lines - 1);
    }

    #[test]
    fn sample_mesh_is_reused_between_frames_and_rebuilt_after_invalidation() {
        let path = fixture("mesh");
        std::fs::write(&path, "fn main() {}\nlet value = 1;\n").unwrap();
        let (document, _) = DocumentState::open(path);
        let config = MinimapConfig::from_settings(&Settings::default_settings());
        let mut state = MinimapState::new();
        state.ensure_cache(&document, &config);
        let rect = egui::Rect::from_min_size(egui::pos2(100.0, 20.0), egui::vec2(90.0, 600.0));
        let first = state.ensure_mesh(rect, 103.0, 180.0, &config).unwrap();
        let second = state.ensure_mesh(rect, 103.0, 180.0, &config).unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &second));
        assert!(!first.vertices.is_empty());
        assert!(first.vertices.len() + first.indices.len() > 10);

        state.invalidate();
        state.ensure_cache(&document, &config);
        let rebuilt = state.ensure_mesh(rect, 103.0, 180.0, &config).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&first, &rebuilt));
    }

    #[test]
    fn single_line_incremental_edit_refreshes_only_the_affected_sample() {
        let path = fixture("incremental");
        std::fs::write(&path, "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();
        let (mut document, _) = DocumentState::open(path);
        let config = MinimapConfig::from_settings(&Settings::default_settings());
        let mut state = MinimapState::new();
        state.ensure_cache(&document, &config);
        let before = state.samples().to_vec();
        let edit = rc_core::Edit::replace(13, 14, "b", "renamed_long_symbol");
        let tx = rc_core::Transaction::from_edit(edit);
        document.buffer.apply(&tx);
        let parsed = document.syntax.parse(&document.buffer);
        document
            .view
            .set_document(document.buffer.snapshot(), parsed);
        state.sync_after_edit(&document, Some(&tx));
        let after = state.samples();
        assert_eq!(before.len(), after.len());
        assert_eq!(before[0], after[0]);
        assert_eq!(before[2], after[2]);
        assert!(after[1].column_count > before[1].column_count);

        let structural = rc_core::Transaction::insert(0, "// generated\n");
        document.buffer.apply(&structural);
        let parsed = document.syntax.parse(&document.buffer);
        document
            .view
            .set_document(document.buffer.snapshot(), parsed);
        state.sync_after_edit(&document, Some(&structural));
        assert_eq!(state.cache_len(), 0, "line-changing edits invalidate cache");
    }

    #[test]
    fn geometry_maps_minimap_clicks_to_centered_scroll_and_line() {
        let rect = egui::Rect::from_min_size(egui::pos2(100.0, 20.0), egui::vec2(90.0, 600.0));
        let config = MinimapConfig::from_settings(&Settings::default_settings());
        assert!(sample_y(0, 1000, rect, &config) <= rect.top() + 2.0);
        assert!(sample_y(999, 1000, rect, &config) >= rect.bottom() - 3.0);

        let (line, offset) = scroll_target_for_fraction(0.5, 1000, 20.0, 400.0);
        assert_eq!(line, 500);
        assert!(offset > 9_000.0 && offset < 10_000.0);
        assert_eq!(scroll_target_for_fraction(0.0, 1000, 20.0, 400.0).1, 0.0);
        assert_eq!(
            scroll_target_for_fraction(1.0, 1000, 20.0, 400.0).1,
            (1000.0 * 20.0 - 400.0)
        );
        assert_eq!(scroll_target_for_fraction(0.5, 5, 20.0, 400.0).1, 0.0);
    }
}
