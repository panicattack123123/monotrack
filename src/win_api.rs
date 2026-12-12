use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, OpenProcess, QueryFullProcessImageNameW, SetEvent,
    WaitForSingleObject, EVENT_MODIFY_STATE, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, SetForegroundWindow,
    SetWindowPos, ShowWindow, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, SW_SHOW,
};

#[derive(Debug, Clone)]
pub struct ForegroundInfo {
    pub exe_name: String,
    pub window_title: String,
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

const MUTEX_NAME: &str = "Local\\MonotrackSingleInstanceMutex";
const SHOW_EVENT_NAME: &str = "Local\\MonotrackShowWindowEvent";

pub struct SingleInstanceGuard {
    mutex: HANDLE,
    show_event: HANDLE,
}

// Handles are thread-safe kernel objects
unsafe impl Send for SingleInstanceGuard {}
unsafe impl Sync for SingleInstanceGuard {}

impl SingleInstanceGuard {
    /// Acquires single-instance mutex and creates a named event for relaunch wakeups.
    /// If another instance is already running, signals its show event and returns None.
    pub fn acquire() -> Option<Self> {
        unsafe {
            let mutex_w = to_wide(MUTEX_NAME);
            let mutex = CreateMutexW(std::ptr::null(), 1, mutex_w.as_ptr());
            if mutex.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(mutex);
                // Signal the running instance to reveal its window (even if hidden in tray!)
                let ev_w = to_wide(SHOW_EVENT_NAME);
                let ev = OpenEventW(EVENT_MODIFY_STATE, 0, ev_w.as_ptr());
                if !ev.is_null() {
                    SetEvent(ev);
                    CloseHandle(ev);
                }
                return None;
            }

            let ev_w = to_wide(SHOW_EVENT_NAME);
            // Auto-reset event, initially non-signaled
            let show_event = CreateEventW(std::ptr::null(), 0, 0, ev_w.as_ptr());
            Some(Self { mutex, show_event })
        }
    }

    /// Blocking wait (with timeout in ms): returns true if another instance asked us to show the window.
    pub fn wait_show_requested(&self, timeout_ms: u32) -> bool {
        if self.show_event.is_null() {
            std::thread::sleep(std::time::Duration::from_millis(timeout_ms as u64));
            return false;
        }
        unsafe { WaitForSingleObject(self.show_event, timeout_ms) == WAIT_OBJECT_0 }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.show_event.is_null() {
                CloseHandle(self.show_event);
            }
            if !self.mutex.is_null() {
                CloseHandle(self.mutex);
            }
        }
    }
}

/// Directly show and foreground the exact window HWND from ANY thread (even when winit is asleep!).
pub fn show_hwnd(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as windows_sys::Win32::Foundation::HWND;
    unsafe {
        ShowWindow(h, SW_SHOW);
        ShowWindow(h, SW_RESTORE);
        // Reliable Windows foreground trick so it never stays behind other windows
        SetWindowPos(
            h,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetWindowPos(
            h,
            HWND_NOTOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        SetForegroundWindow(h);
    }
}

/// Directly hide the exact window HWND to tray.
pub fn hide_hwnd(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as windows_sys::Win32::Foundation::HWND;
    unsafe {
        ShowWindow(h, SW_HIDE);
    }
}

/// Apply Windows 11 DWM rounded corners and dark mode border directly to our HWND.
pub fn apply_dwm_style(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let h = hwnd as windows_sys::Win32::Foundation::HWND;
    unsafe {
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            h,
            20,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner: i32 = 2;
        let _ = DwmSetWindowAttribute(
            h,
            33,
            &corner as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let border_color: u32 = 0x002A2727;
        let _ = DwmSetWindowAttribute(
            h,
            34,
            &border_color as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Get the currently focused window's process exe name and window title.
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

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }

        let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if proc_handle.is_null() {
            return None;
        }

        let mut path_buf = [0u16; 1024];
        let mut size = path_buf.len() as u32;
        let ok = QueryFullProcessImageNameW(proc_handle, 0, path_buf.as_mut_ptr(), &mut size);
        CloseHandle(proc_handle);

        if ok == 0 || size == 0 {
            return None;
        }

        let full_path = String::from_utf16_lossy(&path_buf[..size as usize]);
        let exe_name = Path::new(&full_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown.exe")
            .to_lowercase();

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
}

impl AudioChecker {
    pub fn new() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut checker = Self { meter: None };
        checker.refresh_device();
        checker
    }

    pub fn refresh_device(&mut self) {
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
        if self.meter.is_none() {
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

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APP_VAL: &str = "Monotrack";

pub fn is_autostart_enabled() -> bool {
    unsafe {
        let key_w = to_wide(RUN_KEY);
        let val_w = to_wide(APP_VAL);
        let mut hkey = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, key_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let mut size: u32 = 0;
        let res = RegQueryValueExW(
            hkey,
            val_w.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        );
        RegCloseKey(hkey);
        res == 0 && size > 0
    }
}

pub fn set_autostart(enable: bool) -> Result<(), String> {
    unsafe {
        let key_w = to_wide(RUN_KEY);
        let val_w = to_wide(APP_VAL);
        let mut hkey = std::ptr::null_mut();
        let open_res = RegOpenKeyExW(HKEY_CURRENT_USER, key_w.as_ptr(), 0, KEY_WRITE, &mut hkey);
        if open_res != 0 {
            return Err(format!("RegOpenKeyExW failed: {}", open_res));
        }

        let res = if enable {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let cmd = format!("\"{}\" --minimized", exe.display());
            let cmd_w = to_wide(&cmd);
            RegSetValueExW(
                hkey,
                val_w.as_ptr(),
                0,
                REG_SZ,
                cmd_w.as_ptr() as *const u8,
                (cmd_w.len() * 2) as u32,
            )
        } else {
            RegDeleteValueW(hkey, val_w.as_ptr())
        };

        RegCloseKey(hkey);
        if res == 0 || (!enable && res == 2) {
            Ok(())
        } else {
            Err(format!("Registry operation failed: {}", res))
        }
    }
}
