use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::{
    OpenMutexW, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};

pub use mono_core::win::{
    apply_dwm_style_for_theme, get_system_dpi, hide_hwnd, hide_window_and_restore_focus,
    is_window_visible, park_hwnd_offscreen, position_hwnd_on_cursor_monitor, query_fullscreen_state,
    resolve_real_window_pid, show_window_fullscreen_aware, wake_hidden_hwnd, MonitorTarget,
    RevealOptions, WindowAnchor,
};

#[derive(Debug, Clone)]
pub struct ForegroundInfo {
    pub exe_name: String,
    pub window_title: String,
}

const MUTEX_NAME: &str = "Local\\MonotrackSingleInstanceMutex";
const SHOW_EVENT_NAME: &str = "Local\\MonotrackShowWindowEvent";

pub fn should_hide_tray() -> bool {
    if std::env::args().any(|a| a == "--no-tray") {
        return true;
    }
    unsafe {
        let name = mono_core::win::to_wide("Local\\monohub_hide_child_trays");
        let h = OpenMutexW(0x0010_0000, 0, name.as_ptr());
        if !h.is_null() {
            let _ = CloseHandle(h);
            true
        } else {
            false
        }
    }
}

pub struct SingleInstanceGuard(mono_core::win::SingleInstanceGuard);

impl SingleInstanceGuard {
    /// Acquires single-instance mutex and creates a named event for relaunch wakeups.
    /// If another instance is already running, signals its show event and returns None.
    pub fn acquire() -> Option<Self> {
        mono_core::win::SingleInstanceGuard::acquire(MUTEX_NAME, SHOW_EVENT_NAME).map(Self)
    }

    pub fn wait_show_until_stopped(&self) -> bool {
        self.0.wait_show_until_stopped()
    }

    pub fn signal_waiter(&self) {
        self.0.signal_waiter();
    }
}

/// Handle-less PID -> image basename lookup via `NtQuerySystemInformation(SystemProcessIdInformation)`.
/// Works even when kernel anti-cheats (`ObRegisterCallbacks`) or PPL strip `OpenProcess` access.
fn query_exe_name_without_handle(pid: u32) -> Option<String> {
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }
    #[repr(C)]
    struct SystemProcessIdInfo {
        process_id: usize,
        image_name: UnicodeString,
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut core::ffi::c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    const SYSTEM_PROCESS_ID_INFORMATION: u32 = 88;
    let mut buf = vec![0u16; 1024];
    let mut info = SystemProcessIdInfo {
        process_id: pid as usize,
        image_name: UnicodeString {
            length: 0,
            maximum_length: (buf.len() * 2) as u16,
            buffer: buf.as_mut_ptr(),
        },
    };
    let mut ret_len: u32 = 0;
    let status = unsafe {
        NtQuerySystemInformation(
            SYSTEM_PROCESS_ID_INFORMATION,
            &mut info as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<SystemProcessIdInfo>() as u32,
            &mut ret_len,
        )
    };
    if status < 0 || info.image_name.length == 0 {
        return None;
    }
    let units = (info.image_name.length as usize / 2).min(buf.len());
    let full = String::from_utf16_lossy(&buf[..units]);
    let base = full.rsplit(['\\', '/']).next()?.trim();
    if base.is_empty() {
        None
    } else {
        Some(base.to_lowercase())
    }
}

/// Get the currently focused window's process exe name and window title.
/// Unwraps UWP `ApplicationFrameWindow` hosts and falls back to handle-less NT query / title
/// when anti-cheat or PPL processes block `OpenProcess`.
pub fn get_foreground_info() -> Option<ForegroundInfo> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }

        let mut title_buf = [0u16; 512];
        let title_len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let window_title = if title_len > 0 {
            String::from_utf16_lossy(&title_buf[..title_len as usize])
        } else {
            String::new()
        };

        let pid = resolve_real_window_pid(hwnd as isize)?;

        let mut exe_name: Option<String> = None;
        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !proc_handle.is_null() {
            let mut path_buf = [0u16; 1024];
            let mut size = path_buf.len() as u32;
            let ok = QueryFullProcessImageNameW(proc_handle, 0, path_buf.as_mut_ptr(), &mut size);
            CloseHandle(proc_handle);
            if ok != 0 && size > 0 {
                let full_path = String::from_utf16_lossy(&path_buf[..size as usize]);
                exe_name = Path::new(&full_path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_lowercase());
            }
        }

        if exe_name.is_none() {
            exe_name = query_exe_name_without_handle(pid);
        }

        let exe_name = match exe_name {
            Some(name) if !name.is_empty() => name,
            _ => {
                // Final fallback for hardened protected fullscreen windows: preserve title instead of losing playtime.
                let trimmed = window_title.trim();
                if trimmed.is_empty() {
                    return None;
                }
                let slug: String = trimmed
                    .chars()
                    .filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
                    .take(40)
                    .collect::<String>()
                    .trim()
                    .to_lowercase()
                    .replace(' ', "_");
                if slug.is_empty() {
                    return None;
                }
                format!("{}.protected", slug)
            }
        };

        Some(ForegroundInfo {
            exe_name,
            window_title,
        })
    }
}

/// Returns how many seconds have passed since the last keyboard/mouse input.
pub fn get_idle_seconds() -> u64 {
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut lii) == 0 {
            return 0;
        }
        let now = GetTickCount();
        let diff_ms = now.wrapping_sub(lii.dwTime);
        (diff_ms / 1000) as u64
    }
}

/// Checks if the default audio output device currently has audible output (for media AFK bypass).
pub struct AudioChecker {
    meter: Option<IAudioMeterInformation>,
    last_refresh: Instant,
    co_initialized: bool,
}

impl AudioChecker {
    pub fn new() -> Self {
        let co_initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let mut checker = Self {
            meter: None,
            last_refresh: Instant::now(),
            co_initialized,
        };
        checker.refresh_device();
        checker
    }

    pub fn refresh_device(&mut self) {
        self.last_refresh = Instant::now();
        unsafe {
            let enumerator: Result<IMMDeviceEnumerator, _> =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL);
            if let Ok(en) = enumerator {
                if let Ok(device) = en.GetDefaultAudioEndpoint(eRender, eConsole) {
                    if let Ok(meter) = device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) {
                        self.meter = Some(meter);
                        return;
                    }
                }
            }
            self.meter = None;
        }
    }

    pub fn is_audio_playing(&mut self) -> bool {
        if self.meter.is_none() || self.last_refresh.elapsed() >= Duration::from_secs(10) {
            self.refresh_device();
        }
        if let Some(ref meter) = self.meter {
            unsafe {
                match meter.GetPeakValue() {
                    Ok(peak) => return peak > 0.002,
                    Err(_) => {
                        self.meter = None;
                    }
                }
            }
        }
        false
    }
}

impl Drop for AudioChecker {
    fn drop(&mut self) {
        // Release COM interface before CoUninitialize.
        self.meter = None;
        if self.co_initialized {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

const APP_VAL: &str = "Monotrack";

pub fn is_autostart_enabled() -> bool {
    mono_core::win::is_autostart_enabled(APP_VAL)
}

pub fn set_autostart(enable: bool) -> Result<(), String> {
    mono_core::win::set_autostart(APP_VAL, enable)
}
