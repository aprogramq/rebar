#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod glazewm;
mod icon;
mod mouse;
mod taskbar;
mod theme;
mod tray;

use std::{
    cell::{Cell, RefCell},
    collections::{HashSet, VecDeque},
    ptr,
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
};

use anyhow::{Context, Result, ensure};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use uuid::Uuid;
use windows_sys::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT,
            WPARAM,
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            Controls::WM_MOUSELEAVE,
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            Shell::{NIN_SELECT, NINF_KEY, ShellExecuteW},
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
                DestroyWindow, DispatchMessageW, EVENT_OBJECT_REORDER, EVENT_SYSTEM_FOREGROUND,
                FindWindowW, GetCursorPos, GetMessageW, GetWindowThreadProcessId, IDC_ARROW,
                KillTimer, LoadCursorW, MA_NOACTIVATE, MB_ICONERROR, MF_STRING, MSG, MessageBoxW,
                PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
                SW_SHOWNORMAL, SetForegroundWindow, SetTimer, TPM_NONOTIFY, TPM_RETURNCMD,
                TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINEVENT_OUTOFCONTEXT,
                WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
                WM_DISPLAYCHANGE, WM_DWMCOLORIZATIONCOLORCHANGED, WM_ENDSESSION, WM_LBUTTONUP,
                WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NULL, WM_SETTINGCHANGE, WM_THEMECHANGED,
                WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::PCWSTR,
    w,
};

use crate::{
    glazewm::WorkspaceState,
    mouse::{MouseHook, WORKSPACE_CLICK},
    taskbar::Taskbar,
    tray::CALLBACK_MESSAGE,
};

const STATE_CHANGED: u32 = WM_APP + 2;
const LAYOUT_CHANGED: u32 = WM_APP + 3;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;
const TASKBAR_SETTINGS: usize = 1;
const EXIT: usize = 2;
const LAYOUT_TIMER: usize = 1;
const STRIP_CLASS: PCWSTR = w!("RebarWorkspaceStrip");
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static WINDOW_EVENTS: RefCell<VecDeque<WindowEvent>> = const { RefCell::new(VecDeque::new()) };
    static TRACKING_MOUSE: RefCell<HashSet<HWND>> = RefCell::new(HashSet::new());
    static LAYOUT_TARGET: Cell<HWND> = const { Cell::new(ptr::null_mut()) };
}

enum WindowEvent {
    Activate(u16),
    StripClick { hwnd: HWND, x: i32 },
    WorkspaceClick { hwnd: HWND, start: i32, end: i32 },
    Hover { hwnd: HWND, x: Option<i32> },
    ContextMenu { hwnd: HWND, id: u16, x: i32, y: i32 },
    RestoreTray,
    Reposition,
    ThemeChanged,
    Close,
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");

        let message: Vec<u16> = format!("{error:#}").encode_utf16().chain(Some(0)).collect();
        unsafe {
            MessageBoxW(ptr::null_mut(), message.as_ptr(), w!("Rebar"), MB_ICONERROR);
        }
    }
}

fn run() -> Result<()> {
    let Some(_instance) = Instance::acquire()? else {
        return Ok(());
    };

    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let window = Window::new()?;
    let mut taskbar = Taskbar::new(window.0);
    let mut layout_events = LayoutEvents::new(window.0);
    let mouse_hook = MouseHook::start();
    if let Err(error) = &mouse_hook {
        eprintln!("Mouse input: {error:#}");
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("Failed to initialize the GlazeWM connection")?;
    let (commands_tx, commands_rx) = unbounded_channel();
    let (state_tx, state_rx) = mpsc::channel();
    let window_handle = window.0 as usize;

    let worker = std::thread::Builder::new()
        .name("glazewm-ipc".into())
        .spawn(move || {
            runtime.block_on(glazewm::run(commands_rx, |state| {
                if state_tx.send(state).is_err() {
                    return false;
                }

                unsafe { PostMessageW(window_handle as HWND, STATE_CHANGED, 0, 0) != 0 }
            }));
        })?;

    let result = message_loop(&mut taskbar, &mut layout_events, &commands_tx, &state_rx);

    drop(mouse_hook);
    drop(commands_tx);
    drop(state_rx);
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("GlazeWM connection thread stopped unexpectedly"))?;

    result
}

fn message_loop(
    taskbar: &mut Taskbar,
    layout_events: &mut LayoutEvents,
    commands: &UnboundedSender<Uuid>,
    states: &mpsc::Receiver<WorkspaceState>,
) -> Result<()> {
    let mut message: MSG = unsafe { std::mem::zeroed() };

    loop {
        let result = unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) };
        ensure!(result >= 0, "Failed to receive a Windows message");

        if result == 0 {
            return Ok(());
        }

        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }

        if let Some(state) = states.try_iter().last() {
            taskbar.update(state);
        }

        loop {
            let event = WINDOW_EVENTS.with(|events| events.borrow_mut().pop_front());
            let Some(event) = event else {
                break;
            };

            match event {
                WindowEvent::Activate(id) => {
                    if let Some(workspace) = taskbar.tray_workspace(id) {
                        let _ = commands.send(workspace);
                    }
                }
                WindowEvent::StripClick { hwnd, x } => {
                    if let Some(workspace) = taskbar.workspace_at(hwnd, x) {
                        let _ = commands.send(workspace);
                    }
                }
                WindowEvent::WorkspaceClick { hwnd, start, end } => {
                    if let Some(workspace) = taskbar.workspace_at(hwnd, start)
                        && taskbar.workspace_at(hwnd, end) == Some(workspace)
                    {
                        let _ = commands.send(workspace);
                    }
                }
                WindowEvent::Hover { hwnd, x } => taskbar.hover(hwnd, x),
                WindowEvent::ContextMenu { hwnd, id, x, y } => {
                    if context_menu(hwnd, x, y) {
                        return Ok(());
                    }
                    taskbar.return_focus(id);
                }
                WindowEvent::RestoreTray => {
                    layout_events.refresh_shell_hook();
                    taskbar.restore();
                }
                WindowEvent::Reposition => taskbar.reposition(),
                WindowEvent::ThemeChanged => taskbar.update_theme(),
                WindowEvent::Close => return Ok(()),
            }
        }
    }
}

fn context_menu(hwnd: HWND, mut x: i32, mut y: i32) -> bool {
    if x == -1 && y == -1 {
        let mut point = POINT { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut point) };
        x = point.x;
        y = point.y;
    }

    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return false;
    }

    let selected = unsafe {
        AppendMenuW(menu, MF_STRING, TASKBAR_SETTINGS, w!("Taskbar settings"));
        AppendMenuW(menu, MF_STRING, EXIT, w!("Exit Rebar"));
        SetForegroundWindow(hwnd);

        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            x,
            y,
            0,
            hwnd,
            ptr::null(),
        ) as usize;

        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        selected
    };

    if selected == TASKBAR_SETTINGS {
        unsafe {
            ShellExecuteW(
                hwnd,
                w!("open"),
                w!("ms-settings:taskbar"),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            );
        }
    }

    selected == EXIT
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let event = match message {
        CALLBACK_MESSAGE => {
            let notification = lparam as u32 & 0xffff;
            let id = (lparam as u32 >> 16) as u16;

            match notification {
                NIN_SELECT | NIN_KEYSELECT => Some(WindowEvent::Activate(id)),
                WM_CONTEXTMENU => Some(WindowEvent::ContextMenu {
                    hwnd,
                    id,
                    x: (wparam as u16 as i16) as i32,
                    y: ((wparam >> 16) as u16 as i16) as i32,
                }),
                _ => None,
            }
        }
        STATE_CHANGED => None,
        LAYOUT_CHANGED | WM_DISPLAYCHANGE => Some(WindowEvent::Reposition),
        WM_TIMER if wparam == LAYOUT_TIMER => Some(WindowEvent::Reposition),
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
            Some(WindowEvent::ThemeChanged)
        }
        WM_CLOSE => Some(WindowEvent::Close),
        WM_ENDSESSION if wparam != 0 => Some(WindowEvent::Close),
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            None
        }
        message if message == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            Some(WindowEvent::RestoreTray)
        }
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    };

    queue_event(hwnd, message, event)
}

unsafe extern "system" fn strip_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let event = match message {
        STATE_CHANGED => None,
        WORKSPACE_CLICK => Some(WindowEvent::WorkspaceClick {
            hwnd,
            start: wparam as i32,
            end: lparam as i32,
        }),
        WM_LBUTTONUP => Some(WindowEvent::StripClick {
            hwnd,
            x: lparam as u16 as i16 as i32,
        }),
        WM_MOUSEMOVE => {
            TRACKING_MOUSE.with(|tracking| {
                let mut tracking = tracking.borrow_mut();
                if !tracking.contains(&hwnd) {
                    let mut request = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if unsafe { TrackMouseEvent(&mut request) } != 0 {
                        tracking.insert(hwnd);
                    }
                }
            });

            Some(WindowEvent::Hover {
                hwnd,
                x: Some(lparam as u16 as i16 as i32),
            })
        }
        WM_MOUSELEAVE => {
            TRACKING_MOUSE.with(|tracking| tracking.borrow_mut().remove(&hwnd));
            Some(WindowEvent::Hover { hwnd, x: None })
        }
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_CONTEXTMENU => Some(WindowEvent::ContextMenu {
            hwnd,
            id: 0,
            x: lparam as u16 as i16 as i32,
            y: (lparam as u32 >> 16) as u16 as i16 as i32,
        }),
        WM_CLOSE => Some(WindowEvent::Close),
        WM_DESTROY => {
            TRACKING_MOUSE.with(|tracking| tracking.borrow_mut().remove(&hwnd));
            None
        }
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    };

    queue_event(hwnd, message, event)
}

fn queue_event(hwnd: HWND, message: u32, event: Option<WindowEvent>) -> LRESULT {
    if let Some(event) = event {
        WINDOW_EVENTS.with(|events| events.borrow_mut().push_back(event));
        if message != WM_MOUSEMOVE && message != WM_MOUSELEAVE {
            unsafe { PostMessageW(hwnd, STATE_CHANGED, 0, 0) };
        }
    }
    0
}

struct LayoutEvents {
    foreground: HWINEVENTHOOK,
    shell: HWINEVENTHOOK,
}

impl LayoutEvents {
    fn new(hwnd: HWND) -> Self {
        LAYOUT_TARGET.with(|target| target.set(hwnd));

        let foreground = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                ptr::null_mut(),
                Some(layout_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        let mut events = Self {
            foreground,
            shell: ptr::null_mut(),
        };
        events.refresh_shell_hook();

        events
    }

    fn refresh_shell_hook(&mut self) {
        if !self.shell.is_null() {
            unsafe { UnhookWinEvent(self.shell) };
            self.shell = ptr::null_mut();
        }

        let taskbar = unsafe { FindWindowW(w!("Shell_TrayWnd"), ptr::null()) };
        let mut process_id = 0;
        if !taskbar.is_null() {
            unsafe { GetWindowThreadProcessId(taskbar, &mut process_id) };
        }

        if process_id != 0 {
            self.shell = unsafe {
                SetWinEventHook(
                    EVENT_OBJECT_REORDER,
                    EVENT_OBJECT_REORDER,
                    ptr::null_mut(),
                    Some(layout_event),
                    process_id,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
        }
    }
}

impl Drop for LayoutEvents {
    fn drop(&mut self) {
        for hook in [self.foreground, self.shell] {
            if !hook.is_null() {
                unsafe { UnhookWinEvent(hook) };
            }
        }
        LAYOUT_TARGET.with(|target| target.set(ptr::null_mut()));
    }
}

unsafe extern "system" fn layout_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    LAYOUT_TARGET.with(|target| {
        let hwnd = target.get();
        if !hwnd.is_null() {
            unsafe { PostMessageW(hwnd, LAYOUT_CHANGED, 0, 0) };
        }
    });
}

struct Window(HWND);

impl Window {
    fn new() -> Result<Self> {
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        ensure!(
            taskbar_created != 0,
            "Failed to register the taskbar broadcast"
        );
        TASKBAR_CREATED.store(taskbar_created, Ordering::Relaxed);

        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: w!("RebarWorkspaceTray"),
            ..unsafe { std::mem::zeroed() }
        };
        ensure!(
            unsafe { RegisterClassW(&class) } != 0,
            "Failed to register the workspace tray window"
        );

        let cursor = unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) };
        ensure!(
            !cursor.is_null(),
            "Failed to load the workspace strip cursor"
        );

        let strip_class = WNDCLASSW {
            lpfnWndProc: Some(strip_proc),
            lpszClassName: STRIP_CLASS,
            hCursor: cursor,
            ..class
        };
        ensure!(
            unsafe { RegisterClassW(&strip_class) } != 0,
            "Failed to register the workspace strip window"
        );

        let window = Self::create(class.lpszClassName, ptr::null_mut())?;
        ensure!(
            unsafe { SetTimer(window.0, LAYOUT_TIMER, 500, None) } != 0,
            "Failed to start taskbar layout timer"
        );

        Ok(window)
    }

    fn new_strip(taskbar: HWND) -> Result<Self> {
        Self::create(STRIP_CLASS, taskbar)
    }

    fn create(class: PCWSTR, owner: HWND) -> Result<Self> {
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                class,
                w!("Rebar"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                owner,
                ptr::null_mut(),
                instance,
                ptr::null(),
            )
        };
        ensure!(
            !hwnd.is_null(),
            "Failed to create the workspace tray window"
        );

        Ok(Self(hwnd))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            KillTimer(self.0, LAYOUT_TIMER);
            DestroyWindow(self.0);
        }
    }
}

struct Instance(HANDLE);

impl Instance {
    fn acquire() -> Result<Option<Self>> {
        let handle = unsafe { CreateMutexW(ptr::null(), 0, w!("Local\\RebarWorkspaceTray")) };
        ensure!(
            !handle.is_null(),
            "Failed to create the Rebar instance mutex"
        );

        let last_error = unsafe { GetLastError() };
        let instance = Self(handle);
        if last_error == ERROR_ALREADY_EXISTS {
            return Ok(None);
        }

        Ok(Some(instance))
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}
