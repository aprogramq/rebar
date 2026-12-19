use std::{ffi::c_void, mem::size_of, ptr, slice};

use anyhow::{Result, bail, ensure};
use windows_sys::{
    Win32::{
        Foundation::RECT,
        Graphics::Gdi::{
            ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
            CreateBitmap, CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET,
            DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
            DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FW_NORMAL, GdiFlush, HDC, HGDIOBJ,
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
    draw_label(dc.0, color.handle(), label, size)?;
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

fn draw_label(dc: HDC, bitmap: HGDIOBJ, label: &str, size: usize) -> Result<()> {
    let height = match label.chars().count() {
        0 | 1 => 26,
        2 => 20,
        _ => 15,
    };
    let height = (height * size / SIZE) as i32;
    let font = GdiObject::new(unsafe {
        CreateFontW(
            -height,
            0,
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

    let text: Vec<u16> = label.encode_utf16().collect();
    let mut bounds = RECT {
        left: 1,
        top: 0,
        right: size as i32 - 1,
        bottom: size as i32,
    };

    unsafe {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00ff_ffff);
        DrawTextW(
            dc,
            text.as_ptr(),
            text.len() as i32,
            &mut bounds,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        GdiFlush();
        SelectObject(dc, previous_font);
        SelectObject(dc, previous_bitmap);
    }

    Ok(())
}

fn colorize(pixels: &mut [[u8; 4]], style: IconStyle, size: usize, theme: Theme, hovered: bool) {
    let text_color = match style {
        IconStyle::Focused => theme.accent,
        IconStyle::Displayed => theme.foreground,
        IconStyle::Inactive => theme.secondary,
    };
    let surface_alpha = theme.surface_alpha(hovered);

    for (index, pixel) in pixels.iter_mut().enumerate() {
        let x = index % size;
        let y = index / size;
        let coverage = pixel[0].max(pixel[1]).max(pixel[2]);

        let background_alpha = if inside_background(x, y, size) {
            surface_alpha
        } else {
            0
        };
        *pixel = blend_text(text_color, coverage, theme.surface, background_alpha);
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
