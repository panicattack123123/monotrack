use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::model::{
    classify_app, extract_browser_site, friendly_app_name, is_browser, is_media_app, Category,
    LiveSnapshot, LiveStatus, TrackerData,
};
use crate::win_api::{
    get_foreground_info, get_idle_seconds, query_fullscreen_state, AudioChecker,
};

pub struct SharedState {
    pub data: Mutex<TrackerData>,
    pub live: Mutex<LiveSnapshot>,
    pub paused: AtomicBool,
    pub stop: AtomicBool,
    pub dirty: AtomicBool,
}

impl SharedState {
    pub fn new(data: TrackerData) -> Arc<Self> {
        Arc::new(Self {
            data: Mutex::new(data),
            live: Mutex::new(LiveSnapshot::default()),
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
        })
    }

    pub fn save_now(&self) -> Result<(), String> {
        self.save_with(TrackerData::save)
    }

    fn save_with(&self, save: impl FnOnce(&TrackerData) -> Result<(), String>) -> Result<(), String> {
        let data = self.data.lock().map_err(|_| "Tracker data lock failed".to_string())?;
        let result = save(&data);
        self.dirty.store(result.is_err(), Ordering::Relaxed);
        result
    }
}

pub fn spawn_tracker(state: Arc<SharedState>) {
    thread::spawn(move || {
        let mut audio = AudioChecker::new();
        let mut last_save = Instant::now();
        let mut last_tick_wall = SystemTime::now();
        let mut last_tick_mono = Instant::now();
        let mut current_session_secs: u64 = 0;

        while !state.stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_secs(1));

            if state.stop.load(Ordering::Relaxed) {
                break;
            }

            // Detect PC sleep / hibernate via wall-clock or monotonic time jump and reset session
            let now_wall = SystemTime::now();
            let now_mono = Instant::now();
            let wall_jump = match now_wall.duration_since(last_tick_wall) {
                Ok(d) => d >= Duration::from_secs(15),
                Err(e) => e.duration() >= Duration::from_secs(15),
            };
            let mono_jump = now_mono.duration_since(last_tick_mono) >= Duration::from_secs(15);
            last_tick_wall = now_wall;
            last_tick_mono = now_mono;
            if wall_jump || mono_jump {
                current_session_secs = 0;
                audio.refresh_device();
            }

            if last_save.elapsed() >= Duration::from_secs(30) && state.dirty.load(Ordering::Relaxed) {
                let _ = state.save_now();
                last_save = Instant::now();
            }

            if state.paused.load(Ordering::Relaxed) {
                current_session_secs = 0;
                if let Ok(mut live) = state.live.lock() {
                    live.status = LiveStatus::Paused;
                    live.current_session_secs = 0;
                }
                continue;
            }

            let idle_secs = get_idle_seconds();
            let fg = get_foreground_info();
            let audio_playing = audio.is_audio_playing();

            let (afk_timeout, media_bypass, overrides, ignored) = {
                if let Ok(data) = state.data.lock() {
                    (
                        data.settings.afk_timeout_secs,
                        data.settings.media_afk_bypass,
                        data.settings.category_overrides.clone(),
                        data.settings.ignored_apps.clone(),
                    )
                } else {
                    (300, true, Default::default(), Default::default())
                }
            };

            let (exe, title) = match fg {
                Some(info) => (info.exe_name, info.window_title),
                None => ("idle".to_string(), String::new()),
            };

            // Skip recording noisy ignored shell processes into stats, while keeping session alive
            let is_ignored_proc = ignored.contains(&exe) || exe == "idle";

            let display = friendly_app_name(&exe, &title);
            let category = classify_app(&exe, &overrides);
            let sub = if is_browser(&exe) {
                extract_browser_site(&title)
            } else {
                None
            };

            let is_idle = idle_secs >= afk_timeout;
            let in_fullscreen = !is_ignored_proc && query_fullscreen_state(0).is_fullscreen();
            // Fullscreen game with active audio (e.g. played on a gamepad, which GetLastInputInfo ignores)
            // stays classified as Active instead of dropping to AFK or mislabeling as WatchingMedia.
            let gamepad_fullscreen_game =
                in_fullscreen && audio_playing && category == Category::Games;
            let media_active =
                media_bypass && (audio_playing || is_media_app(&exe, &title) || in_fullscreen);

            if is_idle && !media_active && !gamepad_fullscreen_game {
                current_session_secs = 0;
                if let Ok(mut live) = state.live.lock() {
                    live.status = LiveStatus::Afk;
                    live.current_exe = exe;
                    live.current_app_display = display;
                    live.current_sub = sub;
                    live.current_category = category;
                    live.current_session_secs = 0;
                    live.idle_secs = idle_secs;
                    live.audio_playing = audio_playing;
                }
            } else {
                current_session_secs += 1;
                let status = if is_idle && !gamepad_fullscreen_game && media_active {
                    LiveStatus::WatchingMedia
                } else {
                    LiveStatus::Active
                };

                if !is_ignored_proc {
                    if let Ok(mut data) = state.data.lock() {
                        data.record_tick(
                            &exe,
                            &display,
                            category,
                            sub.as_deref(),
                            status == LiveStatus::WatchingMedia,
                            current_session_secs,
                        );
                        state.dirty.store(true, Ordering::Relaxed);
                    }
                }

                if let Ok(mut live) = state.live.lock() {
                    live.status = status;
                    live.current_exe = exe;
                    live.current_app_display = display;
                    live.current_sub = sub;
                    live.current_category = category;
                    live.current_session_secs = current_session_secs;
                    live.idle_secs = idle_secs;
                    live.audio_playing = audio_playing;
                }
            }

        }

        let _ = state.save_now();
    });
}


#[cfg(test)]
mod persistence_tests {
    use super::*;
    #[test]
    fn failed_write_keeps_dirty_and_reports_error() {
        let state = SharedState::new(TrackerData::default());
        state.dirty.store(true, Ordering::Relaxed);
        assert!(state.save_with(|_| Err("disk write failed".into())).is_err());
        assert!(state.dirty.load(Ordering::Relaxed));
        assert!(state.save_with(|_| Ok(())).is_ok());
        assert!(!state.dirty.load(Ordering::Relaxed));
    }
}
