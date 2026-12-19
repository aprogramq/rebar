use std::{mem::size_of, ptr};

use windows::{
    UI::ViewManagement::{UIColorType, UISettings},
    Win32::System::WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
};
use windows_sys::{
    Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    w,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Theme {
    pub foreground: [u8; 3],
    pub secondary: [u8; 3],
    pub surface: [u8; 3],
    pub accent: [u8; 3],
    pub dark: bool,
}

impl Theme {
    pub fn current() -> Self {
        let dark = !system_uses_light_theme();
        let accent =
            accent_color(dark).unwrap_or(if dark { [255, 194, 76] } else { [192, 103, 0] });

        if dark {
            Self {
                foreground: [255; 3],
                secondary: [195; 3],
                surface: [255; 3],
                accent,
                dark,
            }
        } else {
            Self {
                foreground: [26; 3],
                secondary: [80; 3],
                surface: [0; 3],
                accent,
                dark,
            }
        }
    }

    pub fn surface_alpha(self, hovered: bool) -> u8 {
        match (self.dark, hovered) {
            (true, true) => 20,
            (false, true) => 12,
            (_, false) => 0,
        }
    }
}

fn system_uses_light_theme() -> bool {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };

    result == 0 && value != 0
}

fn accent_color(dark: bool) -> Option<[u8; 3]> {
    let initialized = unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_ok();
    let color_type = if dark {
        UIColorType::AccentLight2
    } else {
        UIColorType::AccentDark1
    };

    let color = UISettings::new()
        .and_then(|settings| settings.GetColorValue(color_type))
        .ok();

    if initialized {
        unsafe { RoUninitialize() };
    }

    color.map(|color| [color.B, color.G, color.R])
}
