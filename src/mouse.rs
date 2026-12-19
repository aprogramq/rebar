use std::{cell::Cell, ptr, sync::mpsc, thread};

use anyhow::{Context, Result};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::{
            CallNextHookEx, FindWindowExW, FindWindowW, GA_ROOT, GetAncestor, GetMessageW,
            GetWindowRect, HC_ACTION, IsWindowVisible, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
            PeekMessageW, PostMessageW, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
            WH_MOUSE_LL, WM_APP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_QUIT, WindowFromPoint,
        },
    },
    w,
};

use crate::{STRIP_CLASS, taskbar::taskbar_windows};

pub const WORKSPACE_CLICK: u32 = WM_APP + 4;

thread_local! {
    static PRESSED: Cell<Option<(HWND, i32)>> = const { Cell::new(None) };
}

pub struct MouseHook {
    thread_id: u32,
    worker: Option<thread::JoinHandle<()>>,
}

impl MouseHook {
    pub fn start() -> Result<Self> {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("workspace-mouse-input".into())
            .spawn(move || {
                let mut message: MSG = unsafe { std::mem::zeroed() };
                unsafe { PeekMessageW(&mut message, ptr::null_mut(), 0, 0, PM_NOREMOVE) };
                let module = unsafe { GetModuleHandleW(ptr::null()) };
                let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) };
                if hook.is_null() {
                    let _ = ready_tx.send(None);
                    return;
                }

                let thread_id = unsafe { GetCurrentThreadId() };
                if ready_tx.send(Some(thread_id)).is_ok() {
                    while unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) } > 0 {}
                }

                unsafe { UnhookWindowsHookEx(hook) };
            })?;

        let thread_id = ready_rx
            .recv()
            .context("Mouse input thread stopped")?
            .context("Failed to register workspace mouse input")?;

        Ok(Self {
            thread_id,
            worker: Some(worker),
        })
    }
}

impl Drop for MouseHook {
    fn drop(&mut self) {
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code != HC_ACTION as i32 || !matches!(wparam as u32, WM_LBUTTONDOWN | WM_LBUTTONUP) {
        return unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) };
    }

    let input = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
    match wparam as u32 {
        WM_LBUTTONDOWN => {
            let position = workspace_position(input.pt);
            PRESSED.with(|pressed| pressed.set(position));
            if position.is_some() {
                return 1;
            }
        }
        WM_LBUTTONUP => {
            let start = PRESSED.with(Cell::take);
            if let Some((hwnd, start)) = start {
                if let Some((end_hwnd, end)) = workspace_position(input.pt)
                    && hwnd == end_hwnd
                {
                    unsafe { PostMessageW(hwnd, WORKSPACE_CLICK, start as WPARAM, end as LPARAM) };
                }

                return 1;
            }
        }
        _ => {}
    }

    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

fn workspace_position(point: POINT) -> Option<(HWND, i32)> {
    let mut previous = ptr::null_mut();
    loop {
        let hwnd = unsafe { FindWindowExW(ptr::null_mut(), previous, STRIP_CLASS, ptr::null()) };
        if hwnd.is_null() {
            return None;
        }

        if let Some(x) = strip_position(hwnd, point) {
            return Some((hwnd, x));
        }

        previous = hwnd;
    }
}

fn strip_position(hwnd: HWND, point: POINT) -> Option<i32> {
    if hwnd.is_null() || unsafe { IsWindowVisible(hwnd) } == 0 {
        return None;
    }

    let mut bounds: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut bounds) } == 0 {
        return None;
    }

    if point.x < bounds.left
        || point.x >= bounds.right
        || point.y < bounds.top
        || point.y >= bounds.bottom
    {
        return None;
    }

    // Explorer can temporarily be above the indicator in the topmost z-order.
    // Never intercept input when another window occupies the workspace strip.
    let hit = unsafe { WindowFromPoint(point) };
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    let primary = unsafe { FindWindowW(w!("Shell_TrayWnd"), ptr::null()) };
    if root == hwnd || taskbar_windows(primary).contains(&root) {
        Some(point.x - bounds.left)
    } else {
        None
    }
}
