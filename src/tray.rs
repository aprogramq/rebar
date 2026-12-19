use std::{mem::size_of, ptr};

use anyhow::{Result, ensure};
use uuid::Uuid;
use windows_sys::{
    Win32::{
        Foundation::HWND,
        UI::{
            Shell::{
                NIF_GUID, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
                NIM_MODIFY, NIM_SETFOCUS, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::WM_APP,
        },
    },
    core::GUID,
};

use crate::{
    glazewm::{Workspace, WorkspaceState},
    icon::{Icon, IconStyle},
    theme::Theme,
};

pub const CALLBACK_MESSAGE: u32 = WM_APP + 1;
const ICON_NAMESPACE: Uuid = Uuid::from_u128(0xa486da05_6cab_4ecb_b43a_1797a55c6e6f);

pub struct Tray {
    hwnd: HWND,
    entries: Vec<TrayEntry>,
    next_id: u16,
    theme: Theme,
}

impl Tray {
    pub fn new(hwnd: HWND, theme: Theme) -> Self {
        Self {
            hwnd,
            entries: Vec::new(),
            next_id: 1,
            theme,
        }
    }

    pub fn update(&mut self, state: WorkspaceState) {
        let presentations = presentations(&state);

        self.entries.retain(|entry| {
            let keep = presentations
                .iter()
                .any(|item| item.guid == entry.presentation.guid);
            if !keep {
                entry.remove(self.hwnd);
            }
            keep
        });

        for presentation in presentations {
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.presentation.guid == presentation.guid)
            {
                let visual_changed = entry.presentation.visual != presentation.visual;
                entry.presentation = presentation;

                if visual_changed || !entry.installed {
                    entry.refresh(self.hwnd, self.theme);
                }
            } else if let Some(id) = self.allocate_id() {
                let mut entry = TrayEntry {
                    id,
                    presentation,
                    installed: false,
                };
                entry.refresh(self.hwnd, self.theme);
                self.entries.push(entry);
            }
        }
    }

    pub fn restore(&mut self) {
        for entry in &mut self.entries {
            entry.installed = false;
            entry.refresh(self.hwnd, self.theme);
        }
    }

    pub fn update_theme(&mut self, theme: Theme) {
        self.theme = theme;
        for entry in &mut self.entries {
            entry.refresh(self.hwnd, theme);
        }
    }

    pub fn clear(&mut self) {
        for entry in self.entries.drain(..) {
            entry.remove(self.hwnd);
        }
    }

    pub fn workspace_for(&self, id: u16) -> Option<Uuid> {
        let entry = self.entries.iter().find(|entry| entry.id == id)?;
        entry.presentation.target
    }

    pub fn return_focus(&self, id: u16) {
        if let Some(entry) = self.entries.iter().find(|entry| entry.id == id) {
            let data = entry.notification(self.hwnd);
            unsafe { Shell_NotifyIconW(NIM_SETFOCUS, &data) };
        }
    }

    fn allocate_id(&mut self) -> Option<u16> {
        for _ in 0..u16::MAX {
            let id = self.next_id;
            self.next_id = self.next_id.checked_add(1).unwrap_or(1);

            if !self.entries.iter().any(|entry| entry.id == id) {
                return Some(id);
            }
        }
        None
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        for entry in &self.entries {
            entry.remove(self.hwnd);
        }
    }
}

struct TrayEntry {
    id: u16,
    presentation: Presentation,
    installed: bool,
}

impl TrayEntry {
    fn notification(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = u32::from(self.id);
        data.uFlags = NIF_GUID;
        data.guidItem = GUID::from_u128(self.presentation.guid.as_u128());

        data
    }

    fn refresh(&mut self, hwnd: HWND, theme: Theme) {
        if let Err(error) = self.install(hwnd, theme) {
            eprintln!("Workspace tray: {error:#}");
        }
    }

    fn install(&mut self, hwnd: HWND, theme: Theme) -> Result<()> {
        let visual = &self.presentation.visual;
        let icon = Icon::new(&visual.label, visual.style, theme)?;
        let mut data = self.notification(hwnd);

        data.uFlags |= NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = CALLBACK_MESSAGE;
        data.hIcon = icon.handle();

        let mut offset = 0;
        for character in visual.tooltip.chars() {
            let mut units = [0; 2];
            let encoded = character.encode_utf16(&mut units);

            if offset + encoded.len() >= data.szTip.len() {
                break;
            }
            data.szTip[offset..offset + encoded.len()].copy_from_slice(encoded);
            offset += encoded.len();
        }

        if self.installed && unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0 {
            return Ok(());
        }

        self.installed = false;
        ensure!(
            unsafe { Shell_NotifyIconW(NIM_ADD, &data) } != 0,
            "Failed to add notification icon"
        );

        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) } == 0 {
            self.remove(hwnd);
            anyhow::bail!("Failed to set notification icon version");
        }

        self.installed = true;
        Ok(())
    }

    fn remove(&self, hwnd: HWND) {
        let mut data = self.notification(hwnd);
        data.hIcon = ptr::null_mut();
        unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }
}

pub fn presentations(state: &WorkspaceState) -> Vec<Presentation> {
    match state {
        WorkspaceState::Connected(workspaces) if !workspaces.is_empty() => {
            workspaces.iter().map(Presentation::workspace).collect()
        }
        WorkspaceState::Connected(_) => {
            vec![Presentation::status("No active GlazeWM workspaces")]
        }
        WorkspaceState::Disconnected => vec![Presentation::status("Waiting for GlazeWM")],
    }
}

pub struct Presentation {
    guid: Uuid,
    pub target: Option<Uuid>,
    pub visual: Visual,
}

impl Presentation {
    fn workspace(workspace: &Workspace) -> Self {
        let name = workspace
            .display_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&workspace.name);
        let style = if workspace.has_focus {
            IconStyle::Focused
        } else if workspace.is_displayed {
            IconStyle::Displayed
        } else {
            IconStyle::Inactive
        };

        let status = match style {
            IconStyle::Focused => " (active)",
            IconStyle::Displayed => " (visible)",
            IconStyle::Inactive => "",
        };

        let label_length = if name.chars().all(|character| character.is_ascii_digit()) {
            3
        } else {
            2
        };
        let label: String = name.trim().chars().take(label_length).collect();
        let label = if label.is_empty() { "?".into() } else { label };
        let tooltip = if name == workspace.name {
            format!("Workspace {name}{status}")
        } else {
            format!("Workspace {} — {name}{status}", workspace.name)
        };
        let key = format!("workspace:{}", workspace.name);

        Self {
            guid: Uuid::new_v5(&ICON_NAMESPACE, key.as_bytes()),
            target: Some(workspace.id),
            visual: Visual {
                label,
                tooltip,
                style,
            },
        }
    }

    fn status(tooltip: &str) -> Self {
        Self {
            guid: Uuid::new_v5(&ICON_NAMESPACE, b"status"),
            target: None,
            visual: Visual {
                label: "?".into(),
                tooltip: tooltip.into(),
                style: IconStyle::Inactive,
            },
        }
    }
}

#[derive(Eq, PartialEq)]
pub struct Visual {
    pub label: String,
    pub tooltip: String,
    pub style: IconStyle,
}
