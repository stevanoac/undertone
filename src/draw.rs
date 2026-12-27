//! Smooth shapes and text with real transparency, for the overlay.

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{HWND, POINT, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};
use windows_sys::w;

/// Red, green and blue, 0 to 255.
pub type Color = [f32; 3];

pub struct Canvas {
    pub width: i32,
    pub height: i32,
    /// Blue, green, red and opacity, with the colours already multiplied by the opacity.
    pixels: Vec<[f32; 4]>,
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Self {
        Self { width, height, pixels: vec![[0.0; 4]; (width * height) as usize] }
    }

    fn blend(&mut self, x: i32, y: i32, [red, green, blue]: Color, alpha: f32) {
        if alpha > 0.0 && (0..self.width).contains(&x) && (0..self.height).contains(&y) {
            let pixel = &mut self.pixels[(y * self.width + x) as usize];
            for (to, from) in pixel.iter_mut().zip([blue, green, red, 255.0]) {
                *to = from * alpha + *to * (1.0 - alpha);
            }
        }
    }

    /// Fills left, top, width and height, with round corners.
    pub fn round(&mut self, [left, top, width, height]: [f32; 4], radius: f32, color: Color, alpha: f32) {
        let radius = radius.min(width / 2.0).min(height / 2.0);
        for y in top.floor() as i32..(top + height).ceil() as i32 {
            for x in left.floor() as i32..(left + width).ceil() as i32 {
                // How far the middle of the pixel is outside the shape.
                let dx = (x as f32 + 0.5 - left - width / 2.0).abs() - width / 2.0 + radius;
                let dy = (y as f32 + 0.5 - top - height / 2.0).abs() - height / 2.0 + radius;
                let outside = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - radius;
                self.blend(x, y, color, (0.5 - outside).clamp(0.0, 1.0) * alpha);
            }
        }
    }

    /// Writes from the left edge, around the middle.
    pub fn text(&mut self, text: &Text, left: f32, middle: f32, color: Color, alpha: f32) {
        let (left, top) = (left.round() as i32, (middle - text.height as f32 / 2.0).round() as i32);
        for (i, &cover) in text.cover.iter().enumerate() {
            let (x, y) = (i as i32 % text.width, i as i32 / text.width);
            self.blend(left + x, top + y, color, cover as f32 / 255.0 * alpha);
        }
    }

    /// Puts it on the screen as the content of a layered window.
    pub fn show(&self, window: HWND, left: i32, top: i32, alpha: f32) {
        unsafe {
            let sheet = Sheet::new(self.width, self.height);
            for (to, from) in sheet.pixels().iter_mut().zip(&self.pixels) {
                *to = from.map(|part| part.round() as u8);
            }
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: (alpha * 255.0) as u8,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let (at, from) = (POINT { x: left, y: top }, POINT { x: 0, y: 0 });
            let size = SIZE { cx: self.width, cy: self.height };
            UpdateLayeredWindow(window, null_mut(), &at, &size, sheet.dc, &from, 0, &blend, ULW_ALPHA);
        }
    }
}

/// One line, ready to be drawn in any colour.
pub struct Text {
    pub width: i32,
    height: i32,
    cover: Vec<u8>,
}

/// Written this much larger first. Windows moves small letters to whole pixels, which looks uneven.
const FINE: i32 = 4;

impl Text {
    pub fn new(text: &str, size: f32, bold: bool) -> Self {
        // The end mark also keeps an empty text from having no address, which crashes Windows.
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        unsafe {
            let weight = if bold { FW_SEMIBOLD } else { FW_NORMAL } as i32;
            let (set, quality) = (DEFAULT_CHARSET as u32, ANTIALIASED_QUALITY as u32);
            let height = -(size * FINE as f32).round() as i32;
            let font =
                CreateFontW(height, 0, 0, 0, weight, 0, 0, 0, set, 0, 0, quality, 0, w!("Segoe UI"));
            let write = |dc, rect: &mut RECT, format| {
                let old = SelectObject(dc, font);
                DrawTextW(dc, text.as_ptr(), -1, rect, format | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(dc, old);
            };
            let mut rect = RECT::default();
            let screen = GetDC(null_mut());
            write(screen, &mut rect, DT_CALCRECT);
            ReleaseDC(null_mut(), screen);

            // Windows cannot write on something transparent. White on black shows how much of each
            // pixel a letter covers.
            let (width, height) = (rect.right / FINE + 1, rect.bottom / FINE + 1);
            let sheet = Sheet::new(width * FINE, height * FINE);
            SetTextColor(sheet.dc, 0xffffff);
            SetBkMode(sheet.dc, TRANSPARENT as i32);
            write(sheet.dc, &mut rect, DT_LEFT);
            GdiFlush();
            DeleteObject(font);
            let mut sums = vec![0u32; (width * height) as usize];
            for (i, pixel) in sheet.pixels().iter().enumerate() {
                let (x, y) = (i as i32 % (width * FINE) / FINE, i as i32 / (width * FINE) / FINE);
                sums[(y * width + x) as usize] += pixel[1] as u32;
            }
            let cover = sums.iter().map(|sum| (sum / (FINE * FINE) as u32) as u8).collect();
            Self { width, height, cover }
        }
    }
}

/// A black picture that Windows can draw on.
struct Sheet {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut [u8; 4],
    count: usize,
}

impl Sheet {
    fn new(width: i32, height: i32) -> Self {
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    // From the top down.
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(null_mut());
            let mut pixels = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut pixels, null_mut(), 0);
            let old = SelectObject(dc, bitmap);
            // Out of memory for pictures: nothing is drawn.
            let count = if pixels.is_null() { 0 } else { (width * height) as usize };
            Self { dc, bitmap, old, pixels: pixels.cast(), count }
        }
    }

    #[allow(clippy::mut_from_ref)]
    fn pixels(&self) -> &mut [[u8; 4]] {
        if self.count == 0 {
            return &mut [];
        }
        unsafe { std::slice::from_raw_parts_mut(self.pixels, self.count) }
    }
}

impl Drop for Sheet {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn save(file: &std::path::Path, width: i32, height: i32, pixels: &[[u8; 4]]) {
        let mut bytes = b"BM".to_vec();
        for number in [54 + 4 * pixels.len() as i32, 0, 54, 40, width, -height, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
            bytes.extend(number.to_le_bytes());
        }
        bytes.extend(pixels.iter().flatten());
        std::fs::write(file, bytes).unwrap();
    }

    /// Several under each other, on the colour of a dark app.
    pub fn save_all(file: &std::path::Path, all: &[Canvas]) {
        let width = all.iter().map(|canvas| canvas.width).max().unwrap() + 20;
        let height = all.iter().map(|canvas| canvas.height + 10).sum::<i32>() + 10;
        let mut pixels = vec![[40, 40, 40, 255]; (width * height) as usize];
        let mut top = 10;
        for canvas in all {
            for (i, from) in canvas.pixels.iter().enumerate() {
                let (x, y) = (i as i32 % canvas.width + 10, i as i32 / canvas.width + top);
                let to = &mut pixels[(y * width + x) as usize];
                for part in 0..3 {
                    to[part] = (from[part] + to[part] as f32 * (1.0 - from[3] / 255.0)) as u8;
                }
            }
            top += canvas.height + 10;
        }
        save(file, width, height, &pixels);
    }

    pub fn save_screen(file: &std::path::Path, area: RECT) {
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        let sheet = Sheet::new(width, height);
        unsafe {
            let screen = GetDC(null_mut());
            BitBlt(sheet.dc, 0, 0, width, height, screen, area.left, area.top, SRCCOPY | CAPTUREBLT);
            ReleaseDC(null_mut(), screen);
            GdiFlush();
        }
        save(file, width, height, sheet.pixels());
    }

    #[test]
    fn shapes_and_text_cover_the_right_pixels() {
        let mut canvas = Canvas::new(20, 20);
        canvas.round([2.0, 2.0, 16.0, 16.0], 8.0, [200.0, 100.0, 50.0], 1.0);
        let at = |x: usize, y: usize| canvas.pixels[y * 20 + x];
        assert_eq!(at(10, 10), [50.0, 100.0, 200.0, 255.0]);
        assert_eq!((at(0, 0)[3], at(3, 3)[3]), (0.0, 0.0), "corners are cut off");
        assert!((1.0..254.0).contains(&at(4, 4)[3]), "and smooth: {}", at(4, 4)[3]);

        let (short, long) = (Text::new("I", 13.0, false), Text::new("Listening", 13.0, false));
        assert!(long.width > 3 * short.width);
        Text::new("", 13.0, false);
        assert!(long.cover.iter().any(|&cover| cover > 200));
    }
}
