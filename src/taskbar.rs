use std::{mem::size_of, ptr};

use anyhow::{Result, ensure};
use uuid::Uuid;
use windows_sys::{
    Win32::{
        Foundation::{HWND, POINT, RECT, SIZE},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
            MONITORINFO, MonitorFromWindow, SelectObject,
        },
        UI::WindowsAndMessaging::{
            FindWindowExW, FindWindowW, GA_ROOT, GWL_EXSTYLE, GetAncestor, GetClassNameW,
            GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IsWindowVisible,
            SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, ULW_ALPHA,
            UpdateLayeredWindow, WS_EX_TOPMOST, WindowFromPoint,
        },
    },
    w,
};

use crate::{
    Window,
    glazewm::WorkspaceState,
    icon::{self, Bitmap, MemoryDc},
    theme::Theme,
    tray::{Presentation, Tray, presentations},
};

pub struct Taskbar {
    tray: Tray,
    state: Option<WorkspaceState>,
    items: Vec<Presentation>,
    strips: Vec<Strip>,
    tray_dirty: bool,
    using_tray: bool,
    theme: Theme,
}

impl Taskbar {
    pub fn new(hwnd: HWND) -> Self {
        let theme = Theme::current();
        Self {
            tray: Tray::new(hwnd, theme),
            state: None,
            items: Vec::new(),
            strips: Vec::new(),
            tray_dirty: false,
            using_tray: false,
            theme,
        }
    }

    pub fn update(&mut self, state: WorkspaceState) {
        if self.state.as_ref() != Some(&state) {
            self.items = presentations(&state);
            self.state = Some(state);
            self.tray_dirty = true;
            for strip in &mut self.strips {
                strip.dirty = true;
            }
        }

        self.reposition();
    }

    pub fn restore(&mut self) {
        for strip in &mut self.strips {
            strip.hide();
        }

        self.tray.restore();
        self.tray_dirty = true;
        self.reposition();
    }

    pub fn update_theme(&mut self) {
        let theme = Theme::current();
        if self.theme != theme {
            self.theme = theme;
            self.tray.update_theme(theme);
            for strip in &mut self.strips {
                strip.dirty = true;
            }
            self.reposition();
        }
    }

    pub fn hover(&mut self, hwnd: HWND, x: Option<i32>) {
        let Some(strip) = self.strips.iter_mut().find(|strip| strip.window.0 == hwnd) else {
            return;
        };

        let hovered = x.and_then(|x| strip.item_at(x));
        if strip.hovered != hovered {
            strip.hovered = hovered;
            strip.dirty = true;
            self.reposition();
        }
    }

    pub fn reposition(&mut self) {
        if self.state.is_none() {
            return;
        }

        let primary = unsafe { FindWindowW(w!("Shell_TrayWnd"), ptr::null()) };
        let taskbars = taskbar_windows(primary);
        self.strips
            .retain(|strip| taskbars.contains(&strip.taskbar));

        for taskbar in taskbars {
            if self.strips.iter().any(|strip| strip.taskbar == taskbar) {
                continue;
            }

            match Strip::new(taskbar) {
                Ok(strip) => self.strips.push(strip),
                Err(error) => eprintln!("Taskbar workspace indicator: {error:#}"),
            }
        }

        let mut primary_placement = if primary.is_null() {
            Placement::Hidden
        } else {
            Placement::Tray
        };
        for strip in &mut self.strips {
            let placement = strip.reposition(&self.items, self.theme, strip.taskbar == primary);
            if strip.taskbar == primary {
                primary_placement = placement;
            }
        }

        match primary_placement {
            Placement::Hidden => {}
            Placement::Tray => self.show_tray(),
            Placement::Strip(_) => {
                if self.using_tray {
                    self.tray.clear();
                    self.using_tray = false;
                }
            }
        }
    }

    pub fn workspace_at(&self, hwnd: HWND, x: i32) -> Option<Uuid> {
        let strip = self.strips.iter().find(|strip| strip.window.0 == hwnd)?;
        self.items.get(strip.item_at(x)?)?.target
    }

    pub fn tray_workspace(&self, id: u16) -> Option<Uuid> {
        self.tray.workspace_for(id)
    }

    pub fn return_focus(&self, id: u16) {
        self.tray.return_focus(id);
    }

    fn show_tray(&mut self) {
        if !self.using_tray || self.tray_dirty {
            if let Some(state) = &self.state {
                self.tray.update(state.clone());
            }
            self.using_tray = true;
            self.tray_dirty = false;
        }
    }
}

struct Strip {
    window: Window,
    taskbar: HWND,
    bounds: Option<Bounds>,
    dirty: bool,
    hovered: Option<usize>,
}

impl Strip {
    fn new(taskbar: HWND) -> Result<Self> {
        Ok(Self {
            window: Window::new_strip(taskbar)?,
            taskbar,
            bounds: None,
            dirty: true,
            hovered: None,
        })
    }

    fn reposition(&mut self, items: &[Presentation], theme: Theme, primary: bool) -> Placement {
        let placement = locate(items.len(), self.taskbar, primary);
        let Placement::Strip(bounds) = placement else {
            self.hide();
            return placement;
        };

        if let Err(error) = self.show(bounds, items, theme) {
            eprintln!("Taskbar workspace indicator: {error:#}");
            self.hide();
            return Placement::Tray;
        }

        placement
    }

    fn show(&mut self, bounds: Bounds, items: &[Presentation], theme: Theme) -> Result<()> {
        let hwnd = self.window.0;
        if self.bounds == Some(bounds) && !self.dirty {
            if unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } & WS_EX_TOPMOST as isize == 0
                || unsafe { IsWindowVisible(hwnd) } == 0
                || covered_by_taskbar(bounds)
            {
                position(hwnd, bounds)?;
            }
            return Ok(());
        }

        draw(hwnd, bounds, items, theme, self.hovered)?;
        self.bounds = Some(bounds);
        self.dirty = false;

        Ok(())
    }

    fn item_at(&self, x: i32) -> Option<usize> {
        let bounds = self.bounds?;
        if x < 0 || x >= bounds.width {
            return None;
        }

        Some((x / bounds.cell_width) as usize)
    }

    fn hide(&mut self) {
        self.hovered = None;
        if self.bounds.take().is_some() {
            unsafe { ShowWindow(self.window.0, SW_HIDE) };
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Bounds {
    taskbar: HWND,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    cell_width: i32,
}

enum Placement {
    Hidden,
    Tray,
    Strip(Bounds),
}

pub fn taskbar_windows(primary: HWND) -> Vec<HWND> {
    let mut taskbars = Vec::new();
    if !primary.is_null() {
        taskbars.push(primary);
    }

    let mut previous = ptr::null_mut();
    loop {
        let taskbar = unsafe {
            FindWindowExW(
                ptr::null_mut(),
                previous,
                w!("Shell_SecondaryTrayWnd"),
                ptr::null(),
            )
        };
        if taskbar.is_null() {
            break;
        }

        taskbars.push(taskbar);
        previous = taskbar;
    }

    taskbars
}

fn locate(count: usize, taskbar: HWND, primary: bool) -> Placement {
    let Some(bar) = window_rect(taskbar) else {
        return Placement::Hidden;
    };

    if unsafe { IsWindowVisible(taskbar) } == 0 {
        return Placement::Hidden;
    }

    let monitor = unsafe { MonitorFromWindow(taskbar, MONITOR_DEFAULTTONEAREST) };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return Placement::Hidden;
    }

    let screen = info.rcMonitor;
    let height = bar.bottom - bar.top;
    if height < 20 || bar.bottom > screen.bottom + 2 || bar.top < screen.top - 2 {
        return Placement::Hidden;
    }

    let foreground = unsafe { GetForegroundWindow() };
    if foreground != taskbar && covers_screen(foreground, screen) {
        return Placement::Hidden;
    }

    let tray = unsafe { FindWindowExW(taskbar, ptr::null_mut(), w!("TrayNotifyWnd"), ptr::null()) };
    let tray_left = match window_rect(tray) {
        Some(tray) => tray.left,
        None if !primary => bar.right,
        None => return Placement::Tray,
    };

    let mut apps =
        unsafe { FindWindowExW(taskbar, ptr::null_mut(), w!("ReBarWindow32"), ptr::null()) };
    if apps.is_null() && !primary {
        apps = unsafe { FindWindowExW(taskbar, ptr::null_mut(), w!("WorkerW"), ptr::null()) };
    }

    let Some(apps) = window_rect(apps) else {
        return Placement::Tray;
    };

    if bar.right - bar.left < height * 3 || tray_left <= bar.left || apps.right <= bar.left {
        return Placement::Tray;
    }

    let cell_width = (height / 2).clamp(20, 42);
    let width = cell_width * count as i32;
    let padding = height / 4;
    let x = bar.left + padding;

    let start = unsafe { FindWindowExW(taskbar, ptr::null_mut(), w!("Start"), ptr::null()) };
    let start_left = window_rect(start)
        .filter(|rect| rect.left >= bar.left && rect.right > rect.left)
        .map_or(apps.left - height, |rect| rect.left);
    let available_right = start_left.min(apps.left).min(tray_left);

    // Keep the workspace strip clear of Start and the application buttons.
    if x + width + padding > available_right {
        return Placement::Tray;
    }

    Placement::Strip(Bounds {
        taskbar,
        x,
        y: bar.top,
        width,
        height,
        cell_width,
    })
}

fn covered_by_taskbar(bounds: Bounds) -> bool {
    let point = POINT {
        x: bounds.x + bounds.width / 2,
        y: bounds.y + bounds.height / 2,
    };
    let hit = unsafe { WindowFromPoint(point) };

    !hit.is_null() && unsafe { GetAncestor(hit, GA_ROOT) } == bounds.taskbar
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    if hwnd.is_null() {
        return None;
    }

    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }

    Some(rect)
}

fn covers_screen(hwnd: HWND, screen: RECT) -> bool {
    let Some(rect) = window_rect(hwnd) else {
        return false;
    };

    if rect.left > screen.left
        || rect.top > screen.top
        || rect.right < screen.right
        || rect.bottom < screen.bottom
    {
        return false;
    }

    let mut buffer = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    let class = String::from_utf16_lossy(&buffer[..len.max(0) as usize]);

    class != "Progman" && class != "WorkerW"
}

fn draw(
    hwnd: HWND,
    bounds: Bounds,
    items: &[Presentation],
    theme: Theme,
    hovered: Option<usize>,
) -> Result<()> {
    let width = bounds.width as usize;
    let height = bounds.height as usize;
    let cell_width = bounds.cell_width as usize;
    let icon_size = (height * 3 / 8).clamp(12, 28).min(cell_width);
    let mut bitmap = Bitmap::new(width, height)?;
    let pixels = bitmap.pixels();

    // An almost transparent cell also receives clicks between the glyphs.
    pixels.fill([0, 0, 0, 1]);

    for (index, item) in items.iter().enumerate() {
        let mut glyph = icon::render(
            &item.visual.label,
            item.visual.style,
            icon_size,
            theme,
            hovered == Some(index),
        )?;
        let glyph_pixels = glyph.pixels();
        let left = index * cell_width + (cell_width - icon_size) / 2;
        let top = (height - icon_size) / 2;

        for y in 0..icon_size {
            for x in 0..icon_size {
                let source = glyph_pixels[y * icon_size + x];
                let alpha = u16::from(source[3]);
                let target = &mut pixels[(top + y) * width + left + x];

                for channel in 0..3 {
                    target[channel] = (u16::from(source[channel]) * alpha / 255) as u8;
                }
                target[3] = source[3].max(1);
            }
        }
    }

    let dc = MemoryDc::new()?;
    let previous = unsafe { SelectObject(dc.0, bitmap.handle()) };
    ensure!(
        !previous.is_null(),
        "Failed to select workspace strip bitmap"
    );
    let destination = POINT {
        x: bounds.x,
        y: bounds.y,
    };
    let source = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: bounds.width,
        cy: bounds.height,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    let updated = unsafe {
        let updated = UpdateLayeredWindow(
            hwnd,
            ptr::null_mut(),
            &destination,
            &size,
            dc.0,
            &source,
            0,
            &blend,
            ULW_ALPHA,
        );
        SelectObject(dc.0, previous);
        updated
    };
    ensure!(updated != 0, "Failed to update the workspace strip");

    position(hwnd, bounds)
}

fn position(hwnd: HWND, bounds: Bounds) -> Result<()> {
    let shown = unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
    ensure!(shown != 0, "Failed to position the workspace strip");

    Ok(())
}
