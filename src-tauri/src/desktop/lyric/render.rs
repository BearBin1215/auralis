//! Direct2D 表面、DirectWrite 布局与歌词绘制。

use super::model::{self, DisplayMode, Document, Line, Playback, Settings};
use super::window::{
    control_center, window_scale, Control, ViewWindow, CONTROL_HEIGHT, CONTROL_SIZE, CONTROL_TOP,
};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use windows::core::{w, Result as WinResult, PCWSTR};
use windows::Win32::Foundation::{COLORREF, D2DERR_RECREATE_TARGET, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, UpdateLayeredWindow, ULW_ALPHA};
use windows_numerics::Vector2;

/// 逐字高亮与滚动过渡的帧间隔。
pub(super) const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const TOOLTIP_DELAY: Duration = Duration::from_millis(450);
const TOOLTIP_TOP: f32 = CONTROL_HEIGHT + 5.0;
const TOOLTIP_HEIGHT: f32 = 26.0;
/// 判定滚动收敛的阈值；低于该值直接落到目标行，不再持续请求新帧。
const SCROLL_EPSILON: f32 = 0.01;

struct Dib {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}
impl Dib {
    unsafe fn new(width: i32, height: i32) -> WinResult<Self> {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) => bitmap,
            Err(error) => {
                let _ = DeleteDC(dc);
                return Err(error);
            }
        };
        let previous = SelectObject(dc, bitmap.into());
        Ok(Self {
            dc,
            bitmap,
            previous,
        })
    }
}
impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

struct Surface {
    target: ID2D1DCRenderTarget,
    normal: ID2D1SolidColorBrush,
    highlight: ID2D1SolidColorBrush,
    secondary: ID2D1SolidColorBrush,
    chrome: ID2D1SolidColorBrush,
    shadow: ID2D1SolidColorBrush,
    dib: Dib,
    width: i32,
    height: i32,
}

struct Drawing(ID2D1DCRenderTarget, bool);
impl Drawing {
    unsafe fn begin(target: &ID2D1DCRenderTarget) -> Self {
        target.BeginDraw();
        Self(target.clone(), true)
    }
    unsafe fn finish(mut self) -> WinResult<()> {
        self.1 = false;
        self.0.EndDraw(None, None)
    }
}
impl Drop for Drawing {
    fn drop(&mut self) {
        if self.1 {
            unsafe {
                let _ = self.0.EndDraw(None, None);
            }
        }
    }
}
impl Surface {
    unsafe fn new(
        factory: &ID2D1Factory,
        width: i32,
        height: i32,
        scale: f32,
        settings: &Settings,
    ) -> WinResult<Self> {
        let dib = Dib::new(width, height)?;
        let properties = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            ..Default::default()
        };
        let target = factory.CreateDCRenderTarget(&properties)?;
        target.BindDC(
            dib.dc,
            &RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
        )?;
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let brush = || target.CreateSolidColorBrush(&D2D1_COLOR_F::default(), None);
        let surface = Self {
            normal: brush()?,
            highlight: brush()?,
            secondary: brush()?,
            chrome: brush()?,
            shadow: brush()?,
            target,
            dib,
            width,
            height,
        };
        surface.update_colors(settings);
        Ok(surface)
    }
    unsafe fn update_colors(&self, settings: &Settings) {
        let (r, g, b, a) =
            model::parse_color(&settings.highlight_color).unwrap_or((0.118, 0.843, 0.376, 1.0));
        let (tr, tg, tb, ta) =
            model::parse_color(&settings.text_color).unwrap_or((0.9, 0.9, 0.9, 1.0));
        // 阴影与按钮底色与文字保持反差：亮色文字配深色底，暗色文字配浅色底。
        let back = if tr * 0.299 + tg * 0.587 + tb * 0.114 > 0.5 {
            0.0
        } else {
            1.0
        };
        self.normal.SetColor(&color(tr, tg, tb, ta));
        self.secondary.SetColor(&color(tr, tg, tb, ta * 0.72));
        self.highlight.SetColor(&color(r, g, b, a));
        self.chrome.SetColor(&color(back, back, back, 0.7));
        self.shadow.SetColor(&color(back, back, back, 0.9));
    }
    unsafe fn present(&self, hwnd: HWND) -> WinResult<()> {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            hwnd,
            None,
            None,
            Some(&SIZE {
                cx: self.width,
                cy: self.height,
            }),
            Some(self.dib.dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
    }
}

struct WordRegion {
    rect: D2D_RECT_F,
    start: f64,
    duration: f64,
    right_to_left: bool,
}
struct Layout {
    text: IDWriteTextLayout,
    translation: Option<IDWriteTextLayout>,
    words: Vec<WordRegion>,
    metrics: DWRITE_TEXT_METRICS,
    translation_height: f32,
}

impl Layout {
    fn height(&self) -> f32 {
        self.metrics.height + self.translation_height
    }
}
pub(super) struct Renderer {
    pub(super) doc: Document,
    pub(super) settings: Settings,
    pub(super) playback: Playback,
    d2d: ID2D1Factory,
    write: IDWriteFactory,
    font: IDWriteTextFormat,
    translation_font: IDWriteTextFormat,
    control_font: IDWriteTextFormat,
    tooltip_font: IDWriteTextFormat,
    pub(super) control_hover: ControlHover,
    tooltip: Option<ControlTooltip>,
    surface: Surface,
    layouts: BTreeMap<usize, Layout>,
    scale: f32,
    smooth_index: f32,
    pub(super) correction: f64,
    pub(super) dirty: bool,
}

#[derive(Default)]
pub(super) struct ControlHover {
    target: Option<(Control, Instant)>,
    visible: Option<Control>,
}

impl ControlHover {
    pub(super) fn update(&mut self, control: Option<Control>, now: Instant) -> bool {
        if self.target.map(|(index, _)| index) != control {
            self.target = control.map(|index| (index, now + TOOLTIP_DELAY));
        }
        let visible = self
            .target
            .filter(|&(_, at)| now >= at)
            .map(|(index, _)| index);
        let changed = self.visible != visible;
        self.visible = visible;
        changed
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.target
            .filter(|_| self.visible.is_none())
            .map(|(_, at)| at)
    }
}

struct ControlTooltip {
    label: &'static str,
    layout: IDWriteTextLayout,
    width: f32,
}

unsafe fn text_format(
    write: &IDWriteFactory,
    family: PCWSTR,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> WinResult<IDWriteTextFormat> {
    let font = write.CreateTextFormat(
        family,
        None,
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!("zh-cn"),
    )?;
    font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
    Ok(font)
}

unsafe fn lyric_fonts(
    write: &IDWriteFactory,
    size: f32,
) -> WinResult<(IDWriteTextFormat, IDWriteTextFormat)> {
    Ok((
        text_format(
            write,
            w!("Microsoft YaHei UI"),
            size,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
        )?,
        text_format(
            write,
            w!("Microsoft YaHei UI"),
            size * 0.7,
            DWRITE_FONT_WEIGHT_NORMAL,
        )?,
    ))
}

impl Renderer {
    pub(super) unsafe fn new(
        hwnd: HWND,
        settings: Settings,
        playback: Playback,
    ) -> WinResult<Self> {
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect)?;
        let scale = window_scale(hwnd);
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let (font, translation_font) = lyric_fonts(&write, settings.font_size)?;
        let control_font = text_format(
            &write,
            w!("Segoe MDL2 Assets"),
            16.0,
            DWRITE_FONT_WEIGHT_NORMAL,
        )?;
        control_font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let tooltip_font = text_format(
            &write,
            w!("Microsoft YaHei UI"),
            12.0,
            DWRITE_FONT_WEIGHT_NORMAL,
        )?;
        tooltip_font.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        tooltip_font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        tooltip_font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let surface = Surface::new(&d2d, rect.right, rect.bottom, scale, &settings)?;
        Ok(Self {
            doc: Document::default(),
            settings,
            playback,
            d2d,
            write,
            font,
            translation_font,
            control_font,
            tooltip_font,
            control_hover: ControlHover::default(),
            tooltip: None,
            surface,
            layouts: BTreeMap::new(),
            scale,
            smooth_index: 0.0,
            correction: 0.0,
            dirty: true,
        })
    }

    pub(super) fn set_document(&mut self, document: Document) {
        self.doc = document;
        self.layouts.clear();
        self.dirty = true;
    }

    pub(super) fn reset_song(&mut self) {
        self.set_document(Document::default());
        self.smooth_index = 0.0;
    }

    pub(super) unsafe fn set_settings(&mut self, settings: Settings) -> WinResult<()> {
        if settings.font_size != self.settings.font_size {
            (self.font, self.translation_font) = lyric_fonts(&self.write, settings.font_size)?;
        }
        if settings.font_size != self.settings.font_size
            || settings.show_translation != self.settings.show_translation
        {
            self.layouts.clear();
        }
        self.surface.update_colors(&settings);
        self.settings = settings;
        self.dirty = true;
        Ok(())
    }

    /// 计算下一次需要重绘的时刻。连续高亮或滚动收敛期间按帧返回；
    /// 长前奏、间奏或行末静默期间只等到下一行、下一词开始，避免无变化重绘。
    pub(super) fn next_animation_deadline(&self) -> Option<Instant> {
        if !self.playback.playing || self.doc.lines.is_empty() {
            return None;
        }
        let count = self.doc.lines.len();
        let now_ms = (self.playback.current_time() + self.correction) * 1000.0;
        let current = self
            .doc
            .lines
            .partition_point(|line| line.start_time <= now_ms)
            .saturating_sub(1)
            .min(count - 1);
        if self.settings.display_mode == DisplayMode::Scroll
            && (current as f32 - self.smooth_index).abs() > SCROLL_EPSILON
        {
            return Some(Instant::now() + FRAME_INTERVAL);
        }
        let line = &self.doc.lines[current];
        // 与绘制阶段保持一致：优先采用布局后实际匹配到的词区域，缺失时退回整行时间。
        let words = self
            .layouts
            .get(&current)
            .map(|layout| layout.words.as_slice())
            .unwrap_or(&[]);
        let animating = if words.is_empty() {
            now_ms >= line.start_time && now_ms < line.start_time + line.duration.max(1.0)
        } else {
            words
                .iter()
                .any(|word| now_ms >= word.start && now_ms < word.start + word.duration.max(1.0))
        };
        if animating {
            return Some(Instant::now() + FRAME_INTERVAL);
        }
        let next_line = if current == 0 && now_ms < line.start_time {
            Some(line.start_time)
        } else {
            self.doc.lines.get(current + 1).map(|line| line.start_time)
        };
        let next_word = words
            .iter()
            .filter_map(|word| (word.start > now_ms).then_some(word.start))
            .min_by(f64::total_cmp);
        let next_ms = [next_line, next_word]
            .into_iter()
            .flatten()
            .min_by(f64::total_cmp)?;
        let rate = self.playback.rate.max(0.05);
        let wait_secs = ((next_ms - now_ms).max(0.0) / 1000.0 / rate).min(3600.0);
        Some(Instant::now() + Duration::from_secs_f64(wait_secs))
    }

    unsafe fn draw_highlight(
        &self,
        target: &ID2D1DCRenderTarget,
        origin: Vector2,
        layout: &IDWriteTextLayout,
        clip: D2D_RECT_F,
    ) {
        target.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
        target.DrawTextLayout(
            origin,
            layout,
            &self.surface.highlight,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
        target.PopAxisAlignedClip();
    }

    unsafe fn layout(&self, line: &Line, width: f32) -> WinResult<Layout> {
        let text: Vec<u16> = line.text.encode_utf16().collect();
        let font_size = self.settings.font_size;
        let layout = self
            .write
            .CreateTextLayout(&text, &self.font, width, font_size * 1.5)?;
        let trimming = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            ..Default::default()
        };
        let ellipsis = self.write.CreateEllipsisTrimmingSign(&self.font)?;
        layout.SetTrimming(&trimming, &ellipsis)?;
        let translation = if self.settings.show_translation && !line.tr_text.is_empty() {
            let text: Vec<u16> = line.tr_text.encode_utf16().collect();
            let translation =
                self.write
                    .CreateTextLayout(&text, &self.translation_font, width, font_size)?;
            let ellipsis = self
                .write
                .CreateEllipsisTrimmingSign(&self.translation_font)?;
            translation.SetTrimming(&trimming, &ellipsis)?;
            Some(translation)
        } else {
            None
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        let translation_height = if let Some(translation) = &translation {
            let mut metrics = DWRITE_TEXT_METRICS::default();
            translation.GetMetrics(&mut metrics)?;
            metrics.height + 3.0
        } else {
            0.0
        };
        let mut words = Vec::new();
        let mut bytes = 0;
        let mut utf16 = 0;
        for word in &line.words {
            if word.text.is_empty() {
                continue;
            }
            let Some(skip) = line.text[bytes..].find(&word.text) else {
                continue;
            };
            utf16 += line.text[bytes..bytes + skip].encode_utf16().count() as u32;
            bytes += skip + word.text.len();
            let offset = utf16;
            let len = word.text.encode_utf16().count() as u32;
            utf16 += len;
            let mut count = 0;
            let _ = layout.HitTestTextRange(offset, len, 0.0, 0.0, None, &mut count);
            let mut hits = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
            if count == 0
                || layout
                    .HitTestTextRange(offset, len, 0.0, 0.0, Some(&mut hits), &mut count)
                    .is_err()
            {
                continue;
            }
            for hit in hits
                .into_iter()
                .take(count as usize)
                .filter(|hit| !hit.isTrimmed.as_bool())
            {
                words.push(WordRegion {
                    rect: D2D_RECT_F {
                        left: hit.left,
                        top: hit.top,
                        right: hit.left + hit.width,
                        bottom: hit.top + hit.height,
                    },
                    start: word.start_time,
                    duration: word.duration,
                    right_to_left: hit.bidiLevel % 2 != 0,
                });
            }
        }
        Ok(Layout {
            text: layout,
            translation,
            words,
            metrics,
            translation_height,
        })
    }
    pub(super) unsafe fn render(
        &mut self,
        window: &ViewWindow<'_>,
        has_song: bool,
    ) -> WinResult<()> {
        let hwnd = window.hwnd;
        let input = window.input;
        input.dirty.set(false);
        self.dirty = false;
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect)?;
        let width = (rect.right - rect.left).max(1);
        let height = (rect.bottom - rect.top).max(1);
        let scale = input.scale.get();
        if width != self.surface.width || scale != self.scale {
            self.layouts.clear();
        }
        if width != self.surface.width || height != self.surface.height || scale != self.scale {
            self.surface = Surface::new(&self.d2d, width, height, scale, &self.settings)?;
            self.scale = scale;
        }
        let hovered = input.hovered.get();
        self.update_tooltip_layout()?;
        let target = &self.surface.target;
        let drawing = Drawing::begin(target);
        // 未锁定时保留最小 alpha，使透明区域也能接收拖动和悬停消息。
        target.Clear(Some(&color(
            0.0,
            0.0,
            0.0,
            if hovered && !self.settings.is_lock {
                0.4
            } else if self.settings.is_lock {
                0.0
            } else {
                1.0 / 255.0
            },
        )));
        let now = (self.playback.current_time() + self.correction) * 1000.0;
        let logical_width = width as f32 / self.scale;
        let logical_height = height as f32 / self.scale;
        let content_top = CONTROL_HEIGHT + 4.0;
        let content_height = (logical_height - content_top).max(1.0);
        let line_spacing = (self.settings.font_size
            * if self.settings.show_translation {
                2.3
            } else {
                1.5
            })
        .max(48.0)
        .min(if self.settings.display_mode == DisplayMode::Double {
            content_height * 0.5
        } else {
            content_height
        });
        let count = self.doc.lines.len();
        if count > 0 {
            let current = self
                .doc
                .lines
                .partition_point(|line| line.start_time <= now)
                .saturating_sub(1)
                .min(count - 1);
            if self.settings.display_mode == DisplayMode::Scroll {
                let delta = current as f32 - self.smooth_index;
                if delta.abs() > 2.0 || !self.playback.playing || delta.abs() <= SCROLL_EPSILON {
                    self.smooth_index = current as f32;
                } else {
                    self.smooth_index += delta * 0.24;
                }
            } else {
                self.smooth_index = current as f32;
            }
            let visible = match self.settings.display_mode {
                DisplayMode::Single => current..current + 1,
                DisplayMode::Double => (current / 2 * 2)..(current / 2 * 2 + 2).min(count),
                DisplayMode::Scroll => current.saturating_sub(3)..(current + 5).min(count),
            };
            self.layouts.retain(|index, _| visible.contains(index));
            for index in visible.clone() {
                if !self.layouts.contains_key(&index) {
                    let layout =
                        self.layout(&self.doc.lines[index], (logical_width - 40.0).max(1.0))?;
                    self.layouts.insert(index, layout);
                }
            }
            for (slot, index) in visible.enumerate() {
                let layout = &self.layouts[&index];
                let (slot_top, slot_height) = match self.settings.display_mode {
                    DisplayMode::Single => (content_top, content_height),
                    DisplayMode::Double => (
                        content_top
                            + (content_height - line_spacing * 2.0) * 0.5
                            + slot as f32 * line_spacing,
                        line_spacing,
                    ),
                    DisplayMode::Scroll => (
                        content_top
                            + (content_height - line_spacing) * 0.5
                            + (index as f32 - self.smooth_index) * line_spacing,
                        line_spacing,
                    ),
                };
                let top = slot_top.max(content_top);
                let bottom = (slot_top + slot_height).min(logical_height);
                if top >= bottom {
                    continue;
                }
                let y = slot_top + ((slot_height - layout.height()) * 0.5).max(0.0);
                let clip = D2D_RECT_F {
                    left: 0.0,
                    top,
                    right: logical_width,
                    bottom,
                };
                target.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
                let opacity = if self.settings.display_mode == DisplayMode::Scroll {
                    (1.0 - (index as f32 - self.smooth_index).abs() * 0.22).max(0.16)
                } else if index != current && self.settings.display_mode == DisplayMode::Double {
                    0.55
                } else {
                    1.0
                };
                self.surface.normal.SetOpacity(opacity);
                self.surface.shadow.SetOpacity(opacity);
                self.surface.secondary.SetOpacity(opacity * 0.76);
                let origin = Vector2 { X: 20.0, Y: y };
                target.DrawTextLayout(
                    Vector2 {
                        X: origin.X + 1.0,
                        Y: origin.Y + 1.0,
                    },
                    &layout.text,
                    &self.surface.shadow,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
                target.DrawTextLayout(
                    origin,
                    &layout.text,
                    &self.surface.normal,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
                if index == current {
                    if layout.words.is_empty() {
                        let line = &self.doc.lines[index];
                        let progress = ((now - line.start_time) / line.duration.max(1.0))
                            .clamp(0.0, 1.0) as f32;
                        if progress > 0.0 {
                            let metrics = &layout.metrics;
                            let clip = D2D_RECT_F {
                                left: origin.X + metrics.left,
                                top: origin.Y + metrics.top,
                                right: origin.X + metrics.left + metrics.width * progress,
                                bottom: origin.Y + metrics.top + metrics.height,
                            };
                            self.draw_highlight(target, origin, &layout.text, clip);
                        }
                    } else {
                        // 已唱完的词合并为同一行内的连续裁剪区，当前词单独裁剪，
                        // 避免词数越多整行重画次数越多。
                        let mut done_run: Option<D2D_RECT_F> = None;
                        for word in &layout.words {
                            let progress = ((now - word.start) / word.duration.max(1.0))
                                .clamp(0.0, 1.0) as f32;
                            let rect = D2D_RECT_F {
                                left: origin.X + word.rect.left,
                                top: origin.Y + word.rect.top,
                                right: origin.X + word.rect.right,
                                bottom: origin.Y + word.rect.bottom,
                            };
                            if progress >= 1.0 {
                                done_run = Some(match done_run {
                                    Some(run)
                                        if (run.top - rect.top).abs() < 0.5
                                            && (run.bottom - rect.bottom).abs() < 0.5 =>
                                    {
                                        D2D_RECT_F {
                                            left: run.left.min(rect.left),
                                            top: run.top.min(rect.top),
                                            right: run.right.max(rect.right),
                                            bottom: run.bottom.max(rect.bottom),
                                        }
                                    }
                                    Some(run) => {
                                        self.draw_highlight(target, origin, &layout.text, run);
                                        rect
                                    }
                                    None => rect,
                                });
                                continue;
                            }
                            if let Some(run) = done_run.take() {
                                self.draw_highlight(target, origin, &layout.text, run);
                            }
                            if progress <= 0.0 {
                                continue;
                            }
                            let width = (word.rect.right - word.rect.left) * progress;
                            let (left, right) = if word.right_to_left {
                                (word.rect.right - width, word.rect.right)
                            } else {
                                (word.rect.left, word.rect.left + width)
                            };
                            let clip = D2D_RECT_F {
                                left: origin.X + left,
                                top: origin.Y + word.rect.top,
                                right: origin.X + right,
                                bottom: origin.Y + word.rect.bottom,
                            };
                            self.draw_highlight(target, origin, &layout.text, clip);
                        }
                        if let Some(run) = done_run {
                            self.draw_highlight(target, origin, &layout.text, run);
                        }
                    }
                }
                if let Some(translation) = &layout.translation {
                    target.DrawTextLayout(
                        Vector2 {
                            X: 20.0,
                            Y: y + layout.metrics.height + 3.0,
                        },
                        translation,
                        &self.surface.secondary,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
                target.PopAxisAlignedClip();
            }
        } else {
            self.surface.normal.SetOpacity(1.0);
            let empty: Vec<u16> = if !has_song {
                "暂无播放"
            } else {
                "暂无歌词"
            }
            .encode_utf16()
            .collect();
            let layout =
                self.write
                    .CreateTextLayout(&empty, &self.font, logical_width, content_height)?;
            layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            target.DrawTextLayout(
                Vector2 {
                    X: 0.0,
                    Y: content_top,
                },
                &layout,
                &self.surface.normal,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        if hovered {
            self.surface.normal.SetOpacity(1.0);
            self.surface.secondary.SetOpacity(0.76);
            self.draw_controls(target, logical_width);
        }
        if hovered && !self.settings.is_lock {
            let right = logical_width - 5.0;
            let bottom = logical_height - 5.0;
            for offset in [5.0, 10.0, 15.0] {
                target.DrawLine(
                    Vector2 {
                        X: right - offset,
                        Y: bottom,
                    },
                    Vector2 {
                        X: right,
                        Y: bottom - offset,
                    },
                    &self.surface.secondary,
                    1.0,
                    None,
                );
            }
        }
        self.draw_tooltip(target, logical_width, logical_height);
        if let Err(error) = drawing.finish() {
            if error.code() != D2DERR_RECREATE_TARGET {
                return Err(error);
            }
            self.surface = Surface::new(&self.d2d, width, height, self.scale, &self.settings)?;
            self.dirty = true;
            return Ok(());
        }
        self.surface.present(hwnd)?;
        Ok(())
    }
    unsafe fn draw_controls(&self, target: &ID2D1DCRenderTarget, width: f32) {
        // Segoe MDL2 Assets 图标，文字颜色与显示模式按各自图形绘制。
        let glyphs: [Option<u16>; Control::ALL.len()] = [
            Some(0xe738), // Remove
            Some(0xe710), // Add
            Some(0xe892), // Previous
            Some(if self.playback.playing {
                0xe769
            } else {
                0xe768
            }),
            Some(0xe893), // Next
            Some(0xe790), // Color
            None,
            Some(0xe7f0), // CC
            None,
            Some(if self.settings.is_lock {
                0xe72e
            } else {
                0xe785
            }),
            Some(0xe711), // Cancel
        ];
        for (control, glyph) in Control::ALL.into_iter().zip(glyphs) {
            if self.settings.is_lock && control != Control::Lock {
                continue;
            }
            let center = control_center(width, control);
            let rect = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: center - CONTROL_SIZE * 0.5,
                    top: CONTROL_TOP,
                    right: center + CONTROL_SIZE * 0.5,
                    bottom: CONTROL_HEIGHT,
                },
                radiusX: 6.0,
                radiusY: 6.0,
            };
            target.FillRoundedRectangle(&rect, &self.surface.chrome);
            if let Some(glyph) = glyph {
                target.DrawText(
                    &[glyph],
                    &self.control_font,
                    &rect.rect,
                    &self.surface.normal,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            } else if control == Control::DisplayMode {
                self.draw_display_mode_icon(target, center);
            } else {
                self.draw_text_color_icon(target, center);
            }
        }
    }

    unsafe fn draw_text_color_icon(&self, target: &ID2D1DCRenderTarget, center: f32) {
        // 字母 A 加下方色条，表示未唱文字颜色。
        let top = CONTROL_TOP + 9.0;
        let bottom = CONTROL_TOP + 22.0;
        let crossbar = bottom - 5.0;
        let half_width = 5.5 * (crossbar - top) / (bottom - top);
        for (from, to) in [
            (
                Vector2 {
                    X: center - 5.5,
                    Y: bottom,
                },
                Vector2 { X: center, Y: top },
            ),
            (
                Vector2 { X: center, Y: top },
                Vector2 {
                    X: center + 5.5,
                    Y: bottom,
                },
            ),
            (
                Vector2 {
                    X: center - half_width,
                    Y: crossbar,
                },
                Vector2 {
                    X: center + half_width,
                    Y: crossbar,
                },
            ),
        ] {
            target.DrawLine(from, to, &self.surface.normal, 1.4, None);
        }
        target.DrawLine(
            Vector2 {
                X: center - 6.5,
                Y: bottom + 4.5,
            },
            Vector2 {
                X: center + 6.5,
                Y: bottom + 4.5,
            },
            &self.surface.normal,
            2.2,
            None,
        );
    }

    unsafe fn draw_display_mode_icon(&self, target: &ID2D1DCRenderTarget, center: f32) {
        let count = match self.settings.display_mode {
            DisplayMode::Single => 1,
            DisplayMode::Double => 2,
            DisplayMode::Scroll => 3,
        };
        let top = CONTROL_TOP + CONTROL_SIZE * 0.5 - (count - 1) as f32 * 2.5;
        for line in 0..count {
            let y = top + line as f32 * 5.0;
            let half_width = if count == 3 && line != 1 { 5.0 } else { 7.0 };
            target.DrawLine(
                Vector2 {
                    X: center - half_width,
                    Y: y,
                },
                Vector2 {
                    X: center + half_width,
                    Y: y,
                },
                &self.surface.normal,
                1.4,
                None,
            );
        }
    }

    fn tooltip_label(&self, control: Control) -> &'static str {
        match control {
            Control::FontSmaller => "减小字号",
            Control::FontLarger => "增大字号",
            Control::Previous => "上一首",
            Control::PlayPause if self.playback.playing => "暂停",
            Control::PlayPause => "播放",
            Control::Next => "下一首",
            Control::Color => "选择歌词高亮颜色",
            Control::TextColor => "选择未唱文字颜色",
            Control::Translation if self.settings.show_translation => "隐藏译文",
            Control::Translation => "显示译文",
            Control::DisplayMode => match self.settings.display_mode {
                DisplayMode::Single => "单行模式 · 切换为双行",
                DisplayMode::Double => "双行模式 · 切换为滚动",
                DisplayMode::Scroll => "滚动模式 · 切换为单行",
            },
            Control::Lock if self.settings.is_lock => "解锁桌面歌词",
            Control::Lock => "锁定桌面歌词",
            Control::Close => "关闭桌面歌词",
        }
    }

    unsafe fn update_tooltip_layout(&mut self) -> WinResult<()> {
        let Some(control) = self.control_hover.visible else {
            return Ok(());
        };
        let label = self.tooltip_label(control);
        if self
            .tooltip
            .as_ref()
            .is_some_and(|tooltip| tooltip.label == label)
        {
            return Ok(());
        }
        let text: Vec<u16> = label.encode_utf16().collect();
        let layout =
            self.write
                .CreateTextLayout(&text, &self.tooltip_font, 240.0, TOOLTIP_HEIGHT)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut metrics)?;
        self.tooltip = Some(ControlTooltip {
            label,
            layout,
            width: metrics.width.ceil(),
        });
        Ok(())
    }

    unsafe fn draw_tooltip(&self, target: &ID2D1DCRenderTarget, width: f32, height: f32) {
        let (Some(control), Some(tooltip)) = (self.control_hover.visible, self.tooltip.as_ref())
        else {
            return;
        };
        let bottom = TOOLTIP_TOP + TOOLTIP_HEIGHT;
        let tip_width = tooltip.width + 16.0;
        if bottom > height || tip_width > width {
            return;
        }
        let left = (control_center(width, control) - tip_width * 0.5).clamp(0.0, width - tip_width);
        let rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left,
                top: TOOLTIP_TOP,
                right: left + tip_width,
                bottom,
            },
            radiusX: 5.0,
            radiusY: 5.0,
        };
        self.surface.shadow.SetOpacity(1.0);
        target.FillRoundedRectangle(&rect, &self.surface.shadow);
        target.DrawTextLayout(
            Vector2 {
                X: left + 8.0,
                Y: TOOLTIP_TOP,
            },
            &tooltip.layout,
            &self.surface.normal,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
        );
    }
}
fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

#[cfg(test)]
mod tests {
    use super::super::window::WindowInput;
    use super::*;
    use serde_json::json;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    struct ComApartment;
    impl Drop for ComApartment {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    #[test]
    fn tooltip_waits_on_each_button_and_hides_when_pointer_leaves() {
        let mut hover = ControlHover::default();
        let now = Instant::now();
        assert!(!hover.update(Some(Control::Color), now));
        assert_eq!(hover.deadline(), Some(now + TOOLTIP_DELAY));
        assert!(!hover.update(Some(Control::Color), now + TOOLTIP_DELAY / 2));
        assert!(hover.update(Some(Control::Color), now + TOOLTIP_DELAY));
        assert_eq!(hover.visible, Some(Control::Color));
        assert_eq!(hover.deadline(), None);

        let moved = now + TOOLTIP_DELAY;
        assert!(hover.update(Some(Control::Lock), moved));
        assert_eq!(hover.visible, None);
        assert_eq!(hover.deadline(), Some(moved + TOOLTIP_DELAY));
        assert!(hover.update(Some(Control::Lock), moved + TOOLTIP_DELAY));
        assert!(hover.update(None, moved + TOOLTIP_DELAY));
        assert_eq!(hover.deadline(), None);
    }

    #[test]
    fn animation_deadline_skips_static_intro_and_runs_during_word_highlight() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let _apartment = ComApartment;
            let settings = Settings::default();
            let input = WindowInput::default();
            let window = ViewWindow::create(&input, (100, 100, 900, 220), &settings).unwrap();
            let mut view = Renderer::new(window.hwnd, settings, Playback::default()).unwrap();
            view.doc = model::parse_api_document(&json!({
                "yrc":{"lyric":"[5000,4000](5000,2000,0)歌词 (7000,2000,0)测试"}
            }));
            view.playback
                .apply(&json!({"playing": true, "positionSecs": 0.0}));
            view.render(&window, true).unwrap();
            let deadline = view.next_animation_deadline().unwrap();
            assert!(
                deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(4),
                "长前奏期间不应持续请求重绘"
            );
            view.playback
                .apply(&json!({"playing": true, "positionSecs": 6.0}));
            let deadline = view.next_animation_deadline().unwrap();
            assert!(
                deadline.saturating_duration_since(Instant::now()) <= Duration::from_millis(30),
                "逐字高亮期间应按帧重绘"
            );
            view.playback
                .apply(&json!({"playing": true, "positionSecs": 9.5}));
            assert!(view.next_animation_deadline().is_none());
            view.playback
                .apply(&json!({"paused": true, "positionSecs": 6.0}));
            assert_eq!(view.next_animation_deadline(), None);
        }
    }

    #[test]
    fn native_surface_draws_word_highlighting_control_icons_and_lock_tooltip() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let _apartment = ComApartment;
            let settings = Settings {
                is_lock: true,
                ..Settings::default()
            };
            let input = WindowInput::default();
            let window = ViewWindow::create(&input, (100, 100, 1200, 300), &settings).unwrap();
            let mut view = Renderer::new(window.hwnd, settings, Playback::default()).unwrap();
            view.doc = model::parse_api_document(&json!({
                "yrc":{"lyric":"[0,2000](0,500,0)歌词 (1000,500,0)测试"},
                "tlyric":{"lyric":"[00:00.00]Translation"}
            }));
            view.playback
                .apply(&json!({"paused": true, "positionSecs": 0.75}));
            view.render(&window, true).unwrap();
            assert_eq!(view.layouts[&0].words.len(), 2);
            assert!(view.layouts[&0].translation.is_some());

            let pixels = surface_pixels(&view.surface);
            assert_eq!(pixels[0][3], 0);
            assert!(pixels
                .iter()
                .any(|[b, g, r, a]| *a > 180 && *g > 170 && *r < 60 && *b < 120));

            let now = Instant::now();
            view.control_hover.update(Some(Control::Lock), now);
            view.control_hover
                .update(Some(Control::Lock), now + TOOLTIP_DELAY);
            view.render(&window, true).unwrap();
            assert_eq!(view.tooltip.as_ref().unwrap().label, "解锁桌面歌词");
            let width = view.surface.width as usize;
            let center = (control_center(width as f32 / view.scale, Control::Lock) * view.scale)
                .round() as usize;
            let y = ((TOOLTIP_TOP + 4.0) * view.scale).round() as usize;
            let tip_pixel = surface_pixels(&view.surface)[y * width + center];
            assert!(tip_pixel[3] > 200);

            view.control_hover.update(None, now + TOOLTIP_DELAY);
            view.render(&window, true).unwrap();
            assert_eq!(surface_pixels(&view.surface)[y * width + center][3], 0);

            // 锁定时默认隐藏锁定图标，悬停后只绘制解锁按钮。
            let logical = width as f32 / view.scale;
            let row = ((CONTROL_TOP + CONTROL_SIZE * 0.5) * view.scale).round() as usize;
            let lock_x = ((control_center(logical, Control::Lock) - CONTROL_SIZE * 0.5 + 4.0)
                * view.scale)
                .round() as usize;
            let close_x = ((control_center(logical, Control::Close) - CONTROL_SIZE * 0.5 + 4.0)
                * view.scale)
                .round() as usize;
            assert_eq!(surface_pixels(&view.surface)[row * width + lock_x][3], 0);
            input.hovered.set(true);
            view.render(&window, true).unwrap();
            let pixels = surface_pixels(&view.surface);
            assert!(pixels[row * width + lock_x][3] > 0);
            assert_eq!(pixels[row * width + close_x][3], 0);
            input.hovered.set(false);
            view.render(&window, true).unwrap();
            assert_eq!(surface_pixels(&view.surface)[row * width + lock_x][3], 0);

            view.settings.is_lock = false;
            input.locked.set(false);
            input.hovered.set(true);
            view.settings.display_mode = DisplayMode::Double;
            view.render(&window, true).unwrap();
            let pixels = surface_pixels(&view.surface);
            let y = ((CONTROL_TOP + CONTROL_SIZE * 0.5) * view.scale).round() as usize;
            let radius = (10.0 * view.scale).ceil() as usize;
            for control in [
                Control::Color,
                Control::TextColor,
                Control::Translation,
                Control::DisplayMode,
                Control::Lock,
            ] {
                let center = (control_center(width as f32 / view.scale, control) * view.scale)
                    .round() as usize;
                assert!(
                    (y - radius..y + radius).any(|row| {
                        pixels[row * width + center - radius..row * width + center + radius]
                            .iter()
                            .any(|[b, g, r, _]| *b > 100 && *g > 100 && *r > 100)
                    }),
                    "按钮 {control:?} 未绘制图标"
                );
            }
            assert_eq!(
                view.tooltip_label(Control::DisplayMode),
                "双行模式 · 切换为滚动"
            );
            assert_eq!(view.tooltip_label(Control::Translation), "隐藏译文");
            let previous_layout = view.layouts[&0].text.clone();
            let previous_height = view.layouts[&0].metrics.height;
            let mut settings = view.settings.clone();
            settings.text_color = "#111".into();
            settings.highlight_color = "#f00".into();
            view.set_settings(settings.clone()).unwrap();
            view.render(&window, true).unwrap();
            assert!(view.layouts[&0].text == previous_layout);
            assert!(surface_pixels(&view.surface)
                .iter()
                .any(|[b, g, r, a]| *a > 180 && *r > 170 && *g < 60 && *b < 60));
            assert!(surface_pixels(&view.surface)
                .iter()
                .any(|[b, g, r, a]| *a > 200 && *r < 60 && *g < 60 && *b < 60));

            settings.show_translation = false;
            settings.font_size = 36.0;
            view.set_settings(settings).unwrap();
            view.render(&window, true).unwrap();
            assert!(view.layouts[&0].translation.is_none());
            assert!(view.layouts[&0].metrics.height > previous_height);
            assert_eq!(view.tooltip_label(Control::Translation), "显示译文");
        }
    }

    unsafe fn surface_pixels(surface: &Surface) -> &[[u8; 4]] {
        let mut bitmap = DIBSECTION::default();
        let size = std::mem::size_of::<DIBSECTION>() as i32;
        assert_eq!(
            GetObjectW(
                surface.dib.bitmap.into(),
                size,
                Some((&mut bitmap as *mut DIBSECTION).cast())
            ),
            size
        );
        let _ = GdiFlush();
        let bits = bitmap.dsBm.bmBits.cast::<[u8; 4]>();
        assert!(!bits.is_null());
        // 像素缓冲区由当前表面持有，EndDraw 完成后读取。
        std::slice::from_raw_parts(bits, (surface.width * surface.height) as usize)
    }
}
