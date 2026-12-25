use crate::i18n::Lang;
use chrono::{Days, Local, NaiveDate, Timelike};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Category {
    Games,
    Browser,
    Social,
    Dev,
    Media,
    System,
}

impl Category {
    pub const ALL: [Category; 6] = [
        Category::Games,
        Category::Browser,
        Category::Social,
        Category::Dev,
        Category::Media,
        Category::System,
    ];

    pub fn label(&self, lang: Lang) -> &'static str {
        match self {
            Category::Games => lang.pick("Игры", "Games"),
            Category::Browser => lang.pick("Браузер", "Browser"),
            Category::Social => lang.pick("Общение", "Social"),
            Category::Dev => lang.pick("Код", "Dev"),
            Category::Media => lang.pick("Медиа", "Media"),
            Category::System => lang.pick("Система", "System"),
        }
    }

    pub fn shade(&self, is_dark: bool) -> [u8; 3] {
        if is_dark {
            match self {
                Category::Games => [237, 237, 237],   // #EDEDED
                Category::Dev => [196, 196, 196],     // #C4C4C4
                Category::Browser => [154, 154, 154], // #9A9A9A
                Category::Social => [118, 118, 118],  // #767676
                Category::Media => [88, 88, 88],      // #585858
                Category::System => [64, 64, 64],     // #404040
            }
        } else {
            match self {
                Category::Games => [23, 23, 23],      // #171717
                Category::Dev => [62, 62, 62],        // #3E3E3E
                Category::Browser => [98, 98, 98],    // #626262
                Category::Social => [132, 132, 132],  // #848484
                Category::Media => [164, 164, 164],   // #A4A4A4
                Category::System => [194, 194, 194],  // #C2C2C2
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppEntry {
    pub display_name: String,
    pub category: Option<Category>,
    pub seconds: u64,
    #[serde(default)]
    pub sub_activities: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DayStats {
    pub total_seconds: u64,
    pub media_afk_seconds: u64,
    pub hourly_seconds: [u64; 24],
    #[serde(default)]
    pub hourly_top_app: [String; 24],
    pub apps: BTreeMap<String, AppEntry>,
    pub longest_session_secs: u64,
    pub first_active_min: Option<u16>,
    pub last_active_min: Option<u16>,
}

impl Default for DayStats {
    fn default() -> Self {
        Self {
            total_seconds: 0,
            media_afk_seconds: 0,
            hourly_seconds: [0; 24],
            hourly_top_app: std::array::from_fn(|_| String::new()),
            apps: BTreeMap::new(),
            longest_session_secs: 0,
            first_active_min: None,
            last_active_min: None,
        }
    }
}

impl DayStats {
    /// Total recorded seconds excluding any currently ignored apps so KPIs & percentages stay consistent.
    pub fn visible_total_seconds(&self, ignored: &BTreeSet<String>) -> u64 {
        if self.apps.is_empty() {
            return self.total_seconds;
        }
        self.apps
            .iter()
            .filter(|(exe, _)| !ignored.contains(*exe))
            .map(|(_, app)| app.seconds)
            .sum()
    }
}

fn default_true() -> bool {
    true
}

fn default_afk_timeout() -> u64 {
    300
}

fn default_ignored_apps() -> BTreeSet<String> {
    [
        "searchhost.exe",
        "shellhost.exe",
        "shellexperiencehost.exe",
        "startmenuexperiencehost.exe",
        "lockapp.exe",
        "textinputhost.exe",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackerSettings {
    #[serde(default = "default_afk_timeout")]
    pub afk_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub media_afk_bypass: bool,
    #[serde(default)]
    pub category_overrides: BTreeMap<String, Category>,
    #[serde(default = "default_ignored_apps")]
    pub ignored_apps: BTreeSet<String>,
    /// Optional soft daily target in minutes (0 = disabled)
    #[serde(default)]
    pub daily_goal_mins: u32,
    #[serde(default)]
    pub lang: Lang,
    #[serde(default = "default_true")]
    pub check_updates: bool,
    #[serde(default)]
    pub skipped_update_tag: String,
}

impl Default for TrackerSettings {
    fn default() -> Self {
        Self {
            afk_timeout_secs: 300,
            media_afk_bypass: true,
            category_overrides: BTreeMap::new(),
            ignored_apps: default_ignored_apps(),
            daily_goal_mins: 0,
            lang: Lang::default(),
            check_updates: true,
            skipped_update_tag: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrackerData {
    pub days: BTreeMap<String, DayStats>,
    pub settings: TrackerSettings,
    #[serde(skip)]
    pub load_failed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveStatus {
    Active,
    WatchingMedia,
    Afk,
    Paused,
}

#[derive(Debug, Clone)]
pub struct LiveSnapshot {
    pub status: LiveStatus,
    pub current_exe: String,
    pub current_app_display: String,
    pub current_sub: Option<String>,
    pub current_category: Category,
    pub current_session_secs: u64,
    pub idle_secs: u64,
    pub audio_playing: bool,
}

impl Default for LiveSnapshot {
    fn default() -> Self {
        Self {
            status: LiveStatus::Active,
            current_exe: String::new(),
            current_app_display: "—".to_string(),
            current_sub: None,
            current_category: Category::System,
            current_session_secs: 0,
            idle_secs: 0,
            audio_playing: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AggregatedApp {
    pub exe: String,
    pub display_name: String,
    pub category: Category,
    pub total_seconds: u64,
    pub today_seconds: u64,
    pub days_used: u32,
    pub last_7_days: [u64; 7],
    pub sub_activities: BTreeMap<String, u64>,
}

impl TrackerData {
    pub fn data_dir() -> PathBuf {
        let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(base).join("monotrack")
    }

    pub fn data_file() -> PathBuf {
        Self::data_dir().join("data.json")
    }

    pub fn load() -> Self {
        let path = Self::data_file();
        if path.exists() {
            if let Ok(content) = fs::read_to_string(&path) {
                let clean = content.trim_start_matches('\u{feff}');
                if let Ok(parsed) = serde_json::from_str::<TrackerData>(clean) {
                    return parsed;
                }
            }
            // Do not overwrite an existing unreadable/locked data file
            return Self {
                load_failed: true,
                ..Self::default()
            };
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let final_path = Self::data_file();
        if self.load_failed && final_path.exists() {
            return Err("Existing data.json could not be loaded; refusing to overwrite".to_string());
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        mono_core::win::atomic_write(&final_path, json.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn export_csv(&self) -> Result<PathBuf, String> {
        let dir = Self::data_dir();
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let out_path = dir.join(format!(
            "monotrack_export_{}.csv",
            Local::now().format("%Y-%m-%d_%H%M")
        ));
        // UTF-8 BOM ensures Excel opens Cyrillic app/category names without mojibake.
        let mut out = String::from("\u{feff}date,exe,app_name,category,seconds,minutes\n");
        for (date, day) in &self.days {
            for (exe, entry) in &day.apps {
                if self.settings.ignored_apps.contains(exe) {
                    continue;
                }
                let cat = classify_app(exe, &self.settings.category_overrides)
                    .label(self.settings.lang);
                let disp = localize_app_name(exe, &entry.display_name, self.settings.lang);
                out.push_str(&format!(
                    "{},{},{},{},{},{:.1}\n",
                    csv_escape(date),
                    csv_escape(exe),
                    csv_escape(&disp),
                    csv_escape(cat),
                    entry.seconds,
                    entry.seconds as f64 / 60.0
                ));
            }
        }
        mono_core::win::atomic_write(&out_path, out.as_bytes()).map_err(|e| e.to_string())?;
        Ok(out_path)
    }

    pub fn today_key() -> String {
        Local::now().format("%Y-%m-%d").to_string()
    }

    pub fn today_total_seconds(&self) -> u64 {
        self.days
            .get(&Self::today_key())
            .map(|d| d.visible_total_seconds(&self.settings.ignored_apps))
            .unwrap_or(0)
    }

    pub fn record_tick(
        &mut self,
        exe: &str,
        display_name: &str,
        category: Category,
        sub_activity: Option<&str>,
        is_media_afk: bool,
        current_session_secs: u64,
    ) {
        let now = Local::now();
        let key = now.format("%Y-%m-%d").to_string();
        let hour = now.hour() as usize;
        let minute_of_day = (now.hour() * 60 + now.minute()) as u16;

        let day = self.days.entry(key).or_default();
        day.total_seconds += 1;
        if is_media_afk {
            day.media_afk_seconds += 1;
        }
        if hour < 24 {
            day.hourly_seconds[hour] += 1;
            if day.hourly_top_app[hour].is_empty() || day.hourly_seconds[hour] % 15 == 0 {
                day.hourly_top_app[hour] = display_name.to_string();
            }
        }

        if day.first_active_min.is_none() {
            day.first_active_min = Some(minute_of_day);
        }
        day.last_active_min = Some(minute_of_day);

        if current_session_secs > day.longest_session_secs {
            day.longest_session_secs = current_session_secs;
        }

        let app = day
            .apps
            .entry(exe.to_string())
            .or_insert_with(|| AppEntry {
                display_name: display_name.to_string(),
                category: Some(category),
                seconds: 0,
                sub_activities: BTreeMap::new(),
            });
        app.display_name = display_name.to_string();
        app.category = Some(category);
        app.seconds += 1;

        if let Some(sub) = sub_activity {
            if !sub.is_empty() {
                *app.sub_activities.entry(sub.to_string()).or_insert(0) += 1;
            }
        }
    }

    pub fn streak_days(&self) -> u32 {
        let today = Local::now().date_naive();
        let mut streak = 0u32;
        let mut d = today;

        let today_secs = self
            .days
            .get(&today.format("%Y-%m-%d").to_string())
            .map(|x| x.visible_total_seconds(&self.settings.ignored_apps))
            .unwrap_or(0);
        if today_secs < 60 {
            if let Some(prev) = today.pred_opt() {
                d = prev;
            }
        }

        while let Some(day) = self.days.get(&d.format("%Y-%m-%d").to_string()) {
            if day.visible_total_seconds(&self.settings.ignored_apps) >= 60 {
                streak += 1;
                if let Some(prev) = d.pred_opt() {
                    d = prev;
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        streak
    }

    pub fn last_n_days(&self, n: usize) -> Vec<(NaiveDate, String, u64)> {
        let today = Local::now().date_naive();
        let mut res = Vec::with_capacity(n);
        for i in (0..n).rev() {
            if let Some(d) = today.checked_sub_days(Days::new(i as u64)) {
                let key = d.format("%Y-%m-%d").to_string();
                let secs = self
                    .days
                    .get(&key)
                    .map(|x| x.visible_total_seconds(&self.settings.ignored_apps))
                    .unwrap_or(0);
                res.push((d, key, secs));
            }
        }
        res
    }

    /// Aggregates per-app time across `last_days` (None = all time), skipping ignored apps unless `include_ignored`.
    pub fn aggregate_apps(&self, last_days: Option<usize>, include_ignored: bool) -> Vec<AggregatedApp> {
        let today = Local::now().date_naive();
        let today_key = Self::today_key();
        let cutoff = last_days.and_then(|n| today.checked_sub_days(Days::new(n.saturating_sub(1) as u64)));

        // Precompute last 7 day keys for sparklines
        let mut spark_keys = Vec::with_capacity(7);
        for i in (0..7).rev() {
            if let Some(d) = today.checked_sub_days(Days::new(i as u64)) {
                spark_keys.push(d.format("%Y-%m-%d").to_string());
            }
        }

        let mut map: BTreeMap<String, AggregatedApp> = BTreeMap::new();

        for (date_key, day) in &self.days {
            if let Some(cut) = cutoff {
                if let Ok(parsed) = NaiveDate::parse_from_str(date_key, "%Y-%m-%d") {
                    if parsed < cut {
                        continue;
                    }
                }
            }

            let spark_idx = spark_keys.iter().position(|k| k == date_key);

            for (exe, app) in &day.apps {
                if !include_ignored && self.settings.ignored_apps.contains(exe) {
                    continue;
                }
                let cat = classify_app(exe, &self.settings.category_overrides);
                let entry = map.entry(exe.clone()).or_insert_with(|| AggregatedApp {
                    exe: exe.clone(),
                    display_name: app.display_name.clone(),
                    category: cat,
                    total_seconds: 0,
                    today_seconds: 0,
                    days_used: 0,
                    last_7_days: [0; 7],
                    sub_activities: BTreeMap::new(),
                });
                entry.display_name = app.display_name.clone();
                entry.category = cat;
                entry.total_seconds += app.seconds;
                if app.seconds > 0 {
                    entry.days_used += 1;
                }
                if date_key == &today_key {
                    entry.today_seconds += app.seconds;
                }
                if let Some(idx) = spark_idx {
                    entry.last_7_days[idx] += app.seconds;
                }
                for (sub, &s) in &app.sub_activities {
                    *entry.sub_activities.entry(sub.clone()).or_insert(0) += s;
                }
            }
        }

        let mut list: Vec<AggregatedApp> = map.into_values().filter(|a| a.total_seconds > 0).collect();
        list.sort_by(|a, b| b.total_seconds.cmp(&a.total_seconds));
        list
    }
}

pub fn friendly_app_name(exe: &str, title: &str) -> String {
    let e = exe.to_lowercase();
    match e.as_str() {
        "firefox.exe" => "Firefox".into(),
        "msedge.exe" => "Edge".into(),
        "chrome.exe" => "Chrome".into(),
        "zen.exe" => "Zen Browser".into(),
        "discord.exe" => "Discord".into(),
        "telegram.exe" => "Telegram".into(),
        "spotify.exe" => "Spotify".into(),
        "spofy.exe" | "spofy-core.exe" => "Spofy".into(),
        "mpc-be64.exe" | "mpc-be.exe" => "MPC-BE".into(),
        "jellyfinmediaplayer.exe" | "jellyfin.exe" => "Jellyfin".into(),
        "steam.exe" | "steamwebhelper.exe" => "Steam".into(),
        "cs2.exe" => "Counter-Strike 2".into(),
        "dota2.exe" => "Dota 2".into(),
        "project8.exe" | "deadlock.exe" => "Deadlock".into(),
        "shadps4.exe" | "bloodborne.exe" => "Bloodborne".into(),
        "terraria.exe" => "Terraria".into(),
        "robloxplayerbeta.exe" => "Roblox".into(),
        "robloxstudiobeta.exe" => "Roblox Studio".into(),
        "antigravity.exe" => "Antigravity".into(),
        "code.exe" => "VS Code".into(),
        "windowsterminal.exe" | "wt.exe" => "Terminal".into(),
        "powershell.exe" | "pwsh.exe" => "PowerShell".into(),
        "rustyfiles.exe" => "rustyfiles".into(),
        "explorer.exe" => "Проводник".into(),
        "qbittorrent.exe" => "qBittorrent".into(),
        "sharex.exe" => "ShareX".into(),
        "everything.exe" => "Everything".into(),
        "happ.exe" => "Happ VPN".into(),
        "windhawk.exe" => "Windhawk".into(),
        "nitrosense.exe" => "NitroSense".into(),
        "monohub.exe" => "mono.".into(),
        "monobar.exe" => "mono.bar".into(),
        "monomix.exe" => "mono.mix".into(),
        "monotrack.exe" => "mono.track".into(),
        "monoled.exe" => "mono.led".into(),
        "monovpn.exe" => "mono.vpn".into(),
        "monocap.exe" => "mono.cap".into(),
        "monopress.exe" => "mono.press".into(),
        "applicationframehost.exe" => {
            if !title.is_empty() {
                title.to_string()
            } else {
                "Windows App".into()
            }
        }
        _ => {
            let base = e.trim_end_matches(".exe");
            let mut chars = base.chars();
            match chars.next() {
                None => "Unknown".into(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        }
    }
}

pub fn classify_app(exe: &str, overrides: &BTreeMap<String, Category>) -> Category {
    let e = exe.to_lowercase();
    if let Some(&cat) = overrides.get(&e) {
        return cat;
    }
    match e.as_str() {
        "cs2.exe"
        | "dota2.exe"
        | "project8.exe"
        | "deadlock.exe"
        | "shadps4.exe"
        | "bloodborne.exe"
        | "terraria.exe"
        | "robloxplayerbeta.exe"
        | "steam.exe"
        | "steamwebhelper.exe"
        | "radminvpn.exe" => Category::Games,

        "firefox.exe" | "msedge.exe" | "chrome.exe" | "zen.exe" | "opera.exe" | "brave.exe" => {
            Category::Browser
        }

        "discord.exe" | "telegram.exe" | "vesktop.exe" => Category::Social,

        "antigravity.exe"
        | "code.exe"
        | "windowsterminal.exe"
        | "wt.exe"
        | "powershell.exe"
        | "pwsh.exe"
        | "cmd.exe"
        | "robloxstudiobeta.exe"
        | "idea64.exe"
        | "rustrover64.exe"
        | "sublime_text.exe" => Category::Dev,

        "spotify.exe"
        | "spofy.exe"
        | "mpc-be64.exe"
        | "mpc-be.exe"
        | "vlc.exe"
        | "mpv.exe"
        | "jellyfinmediaplayer.exe"
        | "obs64.exe" => Category::Media,

        _ => Category::System,
    }
}

pub fn is_browser(exe: &str) -> bool {
    matches!(
        exe.to_lowercase().as_str(),
        "firefox.exe" | "msedge.exe" | "chrome.exe" | "zen.exe" | "opera.exe" | "brave.exe"
    )
}

pub fn is_media_app(exe: &str, title: &str) -> bool {
    let e = exe.to_lowercase();
    if matches!(
        e.as_str(),
        "mpc-be64.exe" | "mpc-be.exe" | "vlc.exe" | "mpv.exe" | "jellyfinmediaplayer.exe"
    ) {
        return true;
    }
    if is_browser(&e) {
        let t = title.to_lowercase();
        if t.contains("youtube")
            || t.contains("twitch")
            || t.contains("jellyfin")
            || t.contains("кинопоиск")
            || t.contains("kinopoisk")
            || t.contains("netflix")
            || t.contains("anime")
            || t.contains("vk видео")
            || t.contains("rutube")
        {
            return true;
        }
    }
    false
}

pub fn extract_browser_site(title: &str) -> Option<String> {
    if title.is_empty() {
        return None;
    }
    let t = title.to_lowercase();
    let known = [
        ("youtube", "YouTube"),
        ("twitch", "Twitch"),
        ("github", "GitHub"),
        ("reddit", "Reddit"),
        ("chatgpt", "ChatGPT"),
        ("claude", "Claude"),
        ("gemini", "Gemini"),
        ("jellyfin", "Jellyfin"),
        ("sonarr", "Sonarr"),
        ("rutracker", "RuTracker"),
        ("telegram", "Telegram Web"),
        ("vk.com", "VK"),
        ("вконтакте", "VK"),
        ("кинопоиск", "Кинопоиск"),
        ("kinopoisk", "Кинопоиск"),
        ("shikimori", "Shikimori"),
        ("animego", "AnimeGo"),
        ("steam", "Steam Web"),
        ("spotify", "Spotify Web"),
        ("netflix", "Netflix"),
        ("wikipedia", "Wikipedia"),
        ("википедия", "Wikipedia"),
        ("stackoverflow", "StackOverflow"),
        ("stack overflow", "StackOverflow"),
        ("x.com", "X / Twitter"),
        ("twitter", "X / Twitter"),
        ("notion", "Notion"),
        ("figma", "Figma"),
        ("google", "Google"),
        ("яндекс", "Яндекс"),
        ("ozon", "Ozon"),
        ("wildberries", "Wildberries"),
        ("avito", "Avito"),
    ];
    for (needle, label) in known {
        if t.contains(needle) {
            return Some(label.to_string());
        }
    }

    let cleaned = title
        .replace(" — Mozilla Firefox", "")
        .replace(" - Mozilla Firefox", "")
        .replace(" - Google Chrome", "")
        .replace(" - Microsoft\u{200b} Edge", "")
        .replace(" - Microsoft Edge", "")
        .replace(" — Zen Browser", "");
    let seg = cleaned
        .rsplit(['—', '|', '-'])
        .next()
        .map(|s| s.trim())
        .unwrap_or("");
    let char_len = seg.chars().count();
    if (2..=28).contains(&char_len) {
        Some(seg.to_string())
    } else {
        Some("Другое".to_string())
    }
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

pub fn localize_app_name(exe: &str, stored: &str, lang: Lang) -> String {
    if exe == "explorer.exe" || stored == "Проводник" {
        lang.pick("Проводник", "File Explorer").to_string()
    } else {
        stored.to_string()
    }
}

pub fn localize_sub_name(sub: &str, lang: Lang) -> String {
    match sub {
        "Другое" => lang.pick("Другое", "Other").to_string(),
        "Кинопоиск" => lang.pick("Кинопоиск", "Kinopoisk").to_string(),
        "Яндекс" => lang.pick("Яндекс", "Yandex").to_string(),
        _ => sub.to_string(),
    }
}

/// Compact duration for KPIs and charts: "42с"/"42s", "14м"/"14m", "2ч 14м"/"2h 14m"
pub fn format_duration(secs: u64, lang: Lang) -> String {
    let (su, mu, hu) = match lang {
        Lang::Ru => ("с", "м", "ч"),
        Lang::En => ("s", "m", "h"),
    };
    if secs < 60 {
        return format!("{}{}", secs, su);
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{}{}", mins, mu);
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if rem_mins == 0 {
        format!("{}{}", hours, hu)
    } else {
        format!("{}{} {}{}", hours, hu, rem_mins, mu)
    }
}

/// Exact duration for per-app rows so you see live ticking progress
pub fn format_duration_precise(secs: u64, lang: Lang) -> String {
    let (su, mu, hu) = match lang {
        Lang::Ru => ("с", "м", "ч"),
        Lang::En => ("s", "m", "h"),
    };
    if secs < 60 {
        return format!("{}{}", secs, su);
    }
    let mins = secs / 60;
    let rem_secs = secs % 60;
    if mins < 60 {
        return format!("{}{} {:02}{}", mins, mu, rem_secs, su);
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    format!("{}{} {:02}{}", hours, hu, rem_mins, mu)
}

pub fn format_minute_of_day(min: u16) -> String {
    format!("{:02}:{:02}", min / 60, min % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_csv_escape_handles_commas_quotes_newlines_and_cyrillic() {
        assert_eq!(csv_escape("simple"), "simple");
        assert_eq!(csv_escape("Проводник"), "Проводник");
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_escape("line1\nline2"), "\"line1\nline2\"");
    }

    #[test]
    fn test_category_shade_differs_between_dark_and_light() {
        // Games is brightest in dark mode and darkest in light mode so bars never disappear
        assert!(Category::Games.shade(true)[0] > 200);
        assert!(Category::Games.shade(false)[0] < 50);
    }

    #[test]
    fn test_friendly_names_mono_suite() {
        assert_eq!(friendly_app_name("monotrack.exe", ""), "mono.track");
        assert_eq!(friendly_app_name("monohub.exe", ""), "mono.");
        assert_eq!(friendly_app_name("monomix.exe", ""), "mono.mix");
    }

    #[test]
    fn test_visible_total_excludes_ignored() {
        let mut day = DayStats::default();
        day.apps.insert(
            "code.exe".into(),
            AppEntry {
                display_name: "VS Code".into(),
                category: Some(Category::Dev),
                seconds: 120,
                sub_activities: BTreeMap::new(),
            },
        );
        day.apps.insert(
            "searchhost.exe".into(),
            AppEntry {
                display_name: "SearchHost".into(),
                category: Some(Category::System),
                seconds: 45,
                sub_activities: BTreeMap::new(),
            },
        );
        let ignored: BTreeSet<String> = ["searchhost.exe".to_string()].into_iter().collect();
        assert_eq!(day.visible_total_seconds(&ignored), 120);
    }
}
