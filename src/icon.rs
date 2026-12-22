use std::{ffi::c_void, mem::size_of, ptr, slice, sync::OnceLock};

use anyhow::{Result, bail, ensure};
use windows_sys::{
    Win32::{
        Foundation::{RECT, SIZE as TextSize},
        Globalization::{SCRIPT_ANALYSIS, ScriptFreeCache, ScriptGetFontAlternateGlyphs},
        Graphics::Gdi::{
            ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
            CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET,
            DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
            DeleteDC, DeleteObject, DrawTextW, ETO_GLYPH_INDEX, ExtTextOutW, FF_DONTCARE,
            FW_NORMAL, GdiFlush, GetGlyphIndicesW, GetTextExtentPointI, HDC, HGDIOBJ,
            OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO},
    },
    w,
};

use crate::theme::Theme;

pub const SIZE: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IconStyle {
    Focused,
    Displayed,
    Inactive,
}

pub struct Icon(HICON);

impl Icon {
    pub fn new(label: &str, style: IconStyle, theme: Theme) -> Result<Self> {
        let mut color = render(label, style, SIZE, theme, false)?;
        let mut mask_bits = [0u8; SIZE * SIZE / 8];

        for (index, pixel) in color.pixels().iter().enumerate() {
            if pixel[3] == 0 {
                let x = index % SIZE;
                let y = index / SIZE;
                let mask_index = (SIZE - 1 - y) * SIZE / 8 + x / 8;
                mask_bits[mask_index] |= 0x80 >> (x % 8);
            }
        }

        let mask = GdiObject::new(unsafe {
            CreateBitmap(SIZE as i32, SIZE as i32, 1, 1, mask_bits.as_ptr().cast())
        })?;
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask.0,
            hbmColor: color.handle(),
        };

        let icon = unsafe { CreateIconIndirect(&info) };
        ensure!(!icon.is_null(), "Failed to create workspace icon");

        Ok(Self(icon))
    }

    pub fn handle(&self) -> HICON {
        self.0
    }
}

pub fn render(
    label: &str,
    style: IconStyle,
    size: usize,
    theme: Theme,
    hovered: bool,
) -> Result<Bitmap> {
    let dc = MemoryDc::new()?;
    let mut color = Bitmap::new(size, size)?;
    color.pixels().fill([0; 4]);

    let reference = if is_numeric_label(label) || style == IconStyle::Focused {
        "1"
    } else {
        label
    };

    draw_label(dc.0, color.handle(), reference, size)?;
    let (top, bottom) = label_padding(color.pixels(), size);
    let centered_top = (top + bottom).div_ceil(2);

    if style == IconStyle::Focused {
        let digit_height = size - top - bottom;
        draw_square(color.pixels(), size, centered_top, digit_height);
    } else {
        if label != reference {
            color.pixels().fill([0; 4]);
            draw_label(dc.0, color.handle(), label, size)?;
        }

        if top > centered_top {
            color.pixels().rotate_left((top - centered_top) * size);
        } else if top < centered_top {
            color.pixels().rotate_right((centered_top - top) * size);
        }
    }

    colorize(color.pixels(), style, size, theme, hovered);

    Ok(color)
}

pub struct Bitmap {
    object: GdiObject,
    bits: *mut [u8; 4],
    pixel_count: usize,
}

impl Bitmap {
    pub fn new(width: usize, height: usize) -> Result<Self> {
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: (width * height * 4) as u32,
            ..unsafe { std::mem::zeroed() }
        };

        let mut bits: *mut c_void = ptr::null_mut();
        let object = GdiObject::new(unsafe {
            CreateDIBSection(
                ptr::null_mut(),
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                ptr::null_mut(),
                0,
            )
        })?;
        ensure!(!bits.is_null(), "Missing bitmap pixels");

        Ok(Self {
            object,
            bits: bits.cast(),
            pixel_count: width * height,
        })
    }

    pub fn handle(&self) -> HGDIOBJ {
        self.object.0
    }

    pub fn pixels(&mut self) -> &mut [[u8; 4]] {
        unsafe { slice::from_raw_parts_mut(self.bits, self.pixel_count) }
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe { DestroyIcon(self.0) };
    }
}

fn draw_square(pixels: &mut [[u8; 4]], size: usize, digit_top: usize, digit_height: usize) {
    const SIDE_TO_DIGIT_HEIGHT: f32 = 1.10;
    const NERD_FONT_SQUARE_RADIUS_RATIO: f32 = 209.0 / 750.0;

    let digit_height = digit_height as f32;
    let side = digit_height * SIDE_TO_DIGIT_HEIGHT;
    let radius = side * NERD_FONT_SQUARE_RADIUS_RATIO;
    let inner_half = side / 2.0 - radius;

    let center_x = size as f32 / 2.0;
    let center_y = digit_top as f32 + digit_height / 2.0;
    let corner_offset = |position: usize, center: f32| {
        let distance = (position as f32 + 0.5 - center).abs();
        (distance - inner_half).max(0.0)
    };

    for (y, row) in pixels.chunks_exact_mut(size).enumerate() {
        let dy = corner_offset(y, center_y);

        for (x, pixel) in row.iter_mut().enumerate() {
            let distance = corner_offset(x, center_x).hypot(dy);
            let coverage = (radius + 0.5 - distance).clamp(0.0, 1.0);

            *pixel = [(coverage * 255.0).round() as u8; 4];
        }
    }
}

fn is_numeric_label(label: &str) -> bool {
    !label.is_empty() && label.bytes().all(|byte| byte.is_ascii_digit())
}

fn draw_label(dc: HDC, bitmap: HGDIOBJ, label: &str, size: usize) -> Result<()> {
    let numeric = is_numeric_label(label);
    let (height, width) = if numeric {
        let digit_width = (size * 5 / 12).min((size - 2) / label.len());
        (24, digit_width)
    } else {
        let height = if label.chars().count() == 1 { 26 } else { 20 };
        (height, 0)
    };

    let height = (height * size / SIZE) as i32;
    let font = GdiObject::new(unsafe {
        CreateFontW(
            -height,
            width as i32,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            OUT_DEFAULT_PRECIS.into(),
            CLIP_DEFAULT_PRECIS.into(),
            ANTIALIASED_QUALITY.into(),
            (DEFAULT_PITCH | FF_DONTCARE).into(),
            w!("Segoe UI Variable Text"),
        )
    })?;

    let previous_bitmap = unsafe { SelectObject(dc, bitmap) };
    ensure!(!previous_bitmap.is_null(), "Failed to select icon bitmap");

    let previous_font = unsafe { SelectObject(dc, font.0) };
    if previous_font.is_null() {
        unsafe { SelectObject(dc, previous_bitmap) };
        bail!("Failed to select icon font");
    }

    unsafe {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00ff_ffff);
    }

    if !numeric || !draw_tabular_digits(dc, label, size as i32) {
        draw_text(dc, label, size);
    }

    unsafe {
        GdiFlush();
        SelectObject(dc, previous_font);
        SelectObject(dc, previous_bitmap);
    }

    Ok(())
}

fn draw_text(dc: HDC, label: &str, size: usize) {
    let text: Vec<u16> = label.encode_utf16().collect();
    let mut bounds = RECT {
        left: 1,
        top: 0,
        right: size as i32 - 1,
        bottom: size as i32,
    };

    unsafe {
        DrawTextW(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut bounds,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
}

fn draw_tabular_digits(dc: HDC, label: &str, size: i32) -> bool {
    static DIGITS: OnceLock<Option<[u16; 10]>> = OnceLock::new();
    let Some(digits) = DIGITS.get_or_init(|| tabular_glyphs(dc)) else {
        return false;
    };

    let glyphs: Vec<u16> = label
        .bytes()
        .map(|digit| digits[(digit - b'0') as usize])
        .collect();

    let mut extent = TextSize { cx: 0, cy: 0 };
    if unsafe { GetTextExtentPointI(dc, glyphs.as_ptr(), glyphs.len() as i32, &mut extent) } == 0 {
        return false;
    }

    unsafe {
        ExtTextOutW(
            dc,
            (size - extent.cx) / 2,
            (size - extent.cy) / 2,
            ETO_GLYPH_INDEX,
            ptr::null(),
            glyphs.as_ptr(),
            glyphs.len() as u32,
            ptr::null(),
        ) != 0
    }
}

fn tabular_glyphs(dc: HDC) -> Option<[u16; 10]> {
    let mut digits = [0; 10];
    let count = unsafe { GetGlyphIndicesW(dc, w!("0123456789"), 10, digits.as_mut_ptr(), 0) };
    if count != 10 {
        return None;
    }

    let mut cache = ptr::null_mut();
    let analysis: SCRIPT_ANALYSIS = unsafe { std::mem::zeroed() };

    for digit in &mut digits {
        let mut variants = [0; 2];
        let mut count = 0;
        let result = unsafe {
            ScriptGetFontAlternateGlyphs(
                dc,
                &mut cache,
                &analysis,
                u32::from_le_bytes(*b"latn"),
                0,
                u32::from_le_bytes(*b"tnum"),
                *digit,
                variants.len() as i32,
                variants.as_mut_ptr(),
                &mut count,
            )
        };

        if result >= 0 && count == 2 {
            *digit = variants[1];
        }
    }

    unsafe { ScriptFreeCache(&mut cache) };

    Some(digits)
}

fn label_padding(pixels: &[[u8; 4]], size: usize) -> (usize, usize) {
    let has_text = |row: &[[u8; 4]]| {
        row.iter()
            .any(|pixel| pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0)
    };

    let rows = pixels.chunks_exact(size);
    let top = rows.clone().position(has_text).unwrap_or(0);
    let bottom = rows.rev().position(has_text).unwrap_or(0);

    (top, bottom)
}

fn colorize(pixels: &mut [[u8; 4]], style: IconStyle, size: usize, theme: Theme, hovered: bool) {
    let color = match style {
        IconStyle::Focused => theme.accent,
        IconStyle::Displayed | IconStyle::Inactive => theme.foreground,
    };
    let surface_alpha = theme.surface_alpha(hovered);

    for (index, pixel) in pixels.iter_mut().enumerate() {
        let x = index % size;
        let y = index / size;
        let coverage = pixel[0].max(pixel[1]).max(pixel[2]);
        let text_alpha = match style {
            IconStyle::Focused | IconStyle::Displayed => coverage,
            IconStyle::Inactive => coverage.div_ceil(2),
        };

        let background_alpha = if inside_background(x, y, size) {
            surface_alpha
        } else {
            0
        };

        *pixel = blend_text(color, text_alpha, theme.surface, background_alpha);
    }
}

fn blend_text(text: [u8; 3], coverage: u8, surface: [u8; 3], surface_alpha: u8) -> [u8; 4] {
    let text_alpha = u32::from(coverage);
    let background_alpha = u32::from(surface_alpha) * (255 - text_alpha) / 255;
    let alpha = text_alpha + background_alpha;

    if alpha == 0 {
        return [0; 4];
    }

    let mut pixel = [0; 4];
    for channel in 0..3 {
        pixel[channel] = ((u32::from(text[channel]) * text_alpha
            + u32::from(surface[channel]) * background_alpha)
            / alpha) as u8;
    }
    pixel[3] = alpha as u8;

    pixel
}

fn inside_background(x: usize, y: usize, size: usize) -> bool {
    if !(1..size - 1).contains(&x) || !(1..size - 1).contains(&y) {
        return false;
    }

    let radius = (size * 5 / SIZE).max(1);
    let dx = x.abs_diff(x.clamp(radius + 1, size - radius - 2));
    let dy = y.abs_diff(y.clamp(radius + 1, size - radius - 2));

    dx * dx + dy * dy <= radius * radius
}

struct GdiObject(HGDIOBJ);

impl GdiObject {
    fn new(handle: HGDIOBJ) -> Result<Self> {
        ensure!(
            !handle.is_null(),
            "Failed to allocate icon graphics resource"
        );
        Ok(Self(handle))
    }
}

impl Drop for GdiObject {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}

pub struct MemoryDc(pub HDC);

impl MemoryDc {
    pub fn new() -> Result<Self> {
        let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
        ensure!(!dc.is_null(), "Failed to create icon device context");

        Ok(Self(dc))
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        unsafe { DeleteDC(self.0) };
    }
}
