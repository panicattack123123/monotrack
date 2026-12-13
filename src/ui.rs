use chrono::{Datelike, Days, Local, NaiveDate};
use eframe::egui::{
    self, Align, Color32, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Frame, Key,
    Layout, Margin, Rect, ResizeDirection, RichText, Rounding, Sense, Stroke, Vec2,
    ViewportCommand,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::i18n::Lang;
use crate::model::{
    classify_app, format_duration, format_duration_precise, format_minute_of_day,
    localize_app_name, localize_sub_name, AggregatedApp, Category, DayStats, LiveSnapshot,
    LiveStatus, TrackerData,
};
use crate::tracker::SharedState;
use crate::tray::{AppTray, TrayAction};
use crate::updater::{open_url, UpdaterHandle};
use crate::win_api::{
    apply_dwm_style, hide_hwnd, is_autostart_enabled, is_window_visible, park_hwnd_offscreen,
    position_hwnd_on_cursor_monitor, set_autostart, show_hwnd_on_cursor_monitor,
    spawn_hidden_poll_guard, wake_hidden_hwnd, SingleInstanceGuard,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

// Monochrome Glass Palette
const BG_CANVAS: Color32 = Color32::from_rgb(9, 9, 11); // #09090B
const BG_CARD: Color32 = Color32::from_rgb(17, 17, 20); // #111114
const BG_SURFACE: Color32 = Color32::from_rgb(24, 24, 27); // #18181B
const BG_HOVER: Color32 = Color32::from_rgb(34, 34, 39); // #222227
const BORDER_SUBTLE: Color32 = Color32::from_rgb(34, 34, 40); // subtle 1px glass hairline
const BORDER_STRONG: Color32 = Color32::from_rgb(60, 60, 70);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(250, 250, 250); // #FAFAFA
const TEXT_SECONDARY: Color32 = Color32::from_rgb(161, 161, 170); // #A1A1AA
const TEXT_MUTED: Color32 = Color32::from_rgb(113, 113, 122); // #71717A
const BAR_EMPTY: Color32 = Color32::from_rgb(28, 28, 33);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Today,
    Apps,
    Week,
    Activity,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppsPeriod {
    Today,
    Days7,
    Days30,
    AllTime,
}

impl AppsPeriod {
    fn label(&self, lang: Lang) -> &'static str {
        match self {
            AppsPeriod::Today => lang.pick("Сегодня", "Today"),
            AppsPeriod::Days7 => lang.pick("7 дней", "7 days"),
            AppsPeriod::Days30 => lang.pick("30 дней", "30 days"),
            AppsPeriod::AllTime => lang.pick("Всё время", "All time"),
        }
    }

    fn days(&self) -> Option<usize> {
        match self {
            AppsPeriod::Today => Some(1),
            AppsPeriod::Days7 => Some(7),
            AppsPeriod::Days30 => Some(30),
            AppsPeriod::AllTime => None,
        }
    }
}

pub struct MonotrackApp {
    state: Arc<SharedState>,
    _instance_guard: Arc<SingleInstanceGuard>,
    tray: Option<AppTray>,
    updater: UpdaterHandle,
    hwnd: isize,
    tab: Tab,
    visible: Arc<AtomicBool>,
    show_requested: Arc<AtomicBool>,
    dwm_applied: bool,
    startup_stage: u8,
    hide_after_first_frame: bool,
    was_visible: bool,
    pending_reveal: bool,
    repaint_burst: u8,
    // Today tab day navigation (0 = today, 1 = yesterday, ...)
    day_offset: u64,
    // Apps tab state
    apps_period: AppsPeriod,
    apps_search: String,
    apps_cat_filter: Option<Category>,
    expanded_app: Option<String>,
    selected_week_day: Option<String>,
    autostart_cached: bool,
    status_toast: Option<(String, Instant)>,
    last_tooltip_update: Instant,
    force_quit: bool,
}

impl MonotrackApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        state: Arc<SharedState>,
        instance_guard: SingleInstanceGuard,
        start_minimized: bool,
    ) -> Self {
        configure_fonts_and_style(&cc.egui_ctx);

        let hwnd = cc
            .window_handle()
            .ok()
            .and_then(|h| match h.as_raw() {
                RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
                _ => None,
            })
            .unwrap_or(0);

        if start_minimized {
            park_hwnd_offscreen(hwnd);
        } else {
            position_hwnd_on_cursor_monitor(hwnd);
            apply_dwm_style(hwnd);
        }

        let visible = Arc::new(AtomicBool::new(!start_minimized));
        let show_requested = Arc::new(AtomicBool::new(false));
        let init_lang = state
            .data
            .lock()
            .map(|d| d.settings.lang)
            .unwrap_or_default();
        let tray = AppTray::new(
            cc.egui_ctx.clone(),
            visible.clone(),
            show_requested.clone(),
            hwnd,
            init_lang,
        )
        .ok();

        let updater = {
            let st_en = state.clone();
            let st_stop = state.clone();
            let vis_u = visible.clone();
            let ctx_u = cc.egui_ctx.clone();
            UpdaterHandle::spawn(
                "panicattack123123/monotrack",
                env!("CARGO_PKG_VERSION"),
                move || {
                    st_en
                        .data
                        .lock()
                        .map(|d| d.settings.check_updates)
                        .unwrap_or(true)
                },
                move || st_stop.stop.load(Ordering::Relaxed),
                move || {
                    if vis_u.load(Ordering::Relaxed) {
                        ctx_u.request_repaint();
                    }
                },
            )
        };

        let autostart_cached = is_autostart_enabled();

        let guard = Arc::new(instance_guard);
        // Background thread that wakes UI for a clean 1-frame reveal when another instance launches
        {
            let g = guard.clone();
            let ctx = cc.egui_ctx.clone();
            let st = state.clone();
            let vis = visible.clone();
            let req = show_requested.clone();
            std::thread::spawn(move || {
                while !st.stop.load(Ordering::Relaxed) {
                    if g.wait_show_requested(150) {
                        req.store(true, Ordering::Relaxed);
                        vis.store(true, Ordering::Relaxed);
                        wake_hidden_hwnd(hwnd);
                        ctx.request_repaint();
                    }
                }
            });
        }

        spawn_hidden_poll_guard(
            hwnd,
            {
                let v = visible.clone();
                move || v.load(Ordering::Relaxed)
            },
            {
                let st = state.clone();
                move || st.stop.load(Ordering::Relaxed)
            },
        );

        Self {
            state,
            _instance_guard: guard,
            tray,
            updater,
            hwnd,
            tab: Tab::Today,
            visible,
            show_requested,
            dwm_applied: !start_minimized,
            startup_stage: 0,
            hide_after_first_frame: start_minimized,
            was_visible: !start_minimized,
            pending_reveal: false,
            repaint_burst: if start_minimized { 0 } else { 2 },
            day_offset: 0,
            apps_period: AppsPeriod::Today,
            apps_search: String::new(),
            apps_cat_filter: None,
            expanded_app: None,
            selected_week_day: None,
            autostart_cached,
            status_toast: None,
            last_tooltip_update: Instant::now() - Duration::from_secs(20),
            force_quit: false,
        }
    }

    fn lang(&self) -> Lang {
        self.state
            .data
            .lock()
            .map(|d| d.settings.lang)
            .unwrap_or_default()
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.status_toast = Some((msg.into(), Instant::now()));
    }

    fn set_visible(&mut self, ctx: &egui::Context, show: bool) {
        self.visible.store(show, Ordering::Relaxed);
        if show {
            if !self.was_visible || !is_window_visible(self.hwnd) {
                self.was_visible = true;
                self.pending_reveal = true;
                self.dwm_applied = false;
                ctx.request_repaint();
            } else {
                show_hwnd_on_cursor_monitor(self.hwnd, false);
                apply_dwm_style(self.hwnd);
                self.dwm_applied = true;
                self.repaint_burst = 2;
                ctx.request_repaint();
            }
        } else {
            self.was_visible = false;
            self.pending_reveal = false;
            self.repaint_burst = 0;
            hide_hwnd(self.hwnd);
        }
    }

    fn handle_tray_and_signals(&mut self, ctx: &egui::Context) {
        let actions = if let Some(ref tray) = self.tray {
            tray.poll_actions()
        } else {
            Vec::new()
        };

        for action in actions {
            match action {
                TrayAction::TogglePause => {
                    let prev = self.state.paused.load(Ordering::Relaxed);
                    self.state.paused.store(!prev, Ordering::Relaxed);
                }
                TrayAction::OpenDataFolder => {
                    let dir = TrackerData::data_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("explorer").arg(dir).spawn();
                }
                TrayAction::Quit => {
                    self.force_quit = true;
                    self.state.stop.store(true, Ordering::Relaxed);
                    self.state.save_now();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }

        // Update live tray tooltip every 10s
        if self.last_tooltip_update.elapsed() >= Duration::from_secs(10) {
            self.last_tooltip_update = Instant::now();
            if let Some(ref tray) = self.tray {
                let (today_secs, lang) = self
                    .state
                    .data
                    .lock()
                    .map(|d| (d.today_total_seconds(), d.settings.lang))
                    .unwrap_or((0, Lang::default()));
                let live_lbl = self
                    .state
                    .live
                    .lock()
                    .map(|l| match l.status {
                        LiveStatus::Active => {
                            localize_app_name(&l.current_exe, &l.current_app_display, lang)
                        }
                        LiveStatus::WatchingMedia => format!(
                            "{}: {}",
                            lang.pick("медиа", "media"),
                            localize_app_name(&l.current_exe, &l.current_app_display, lang)
                        ),
                        LiveStatus::Afk => "AFK".into(),
                        LiveStatus::Paused => lang.pick("Пауза", "Paused").into(),
                    })
                    .unwrap_or_else(|_| "—".into());
                let tip = format!(
                    "monotrack · {}: {} · {}",
                    lang.pick("Сегодня", "Today"),
                    format_duration(today_secs, lang),
                    live_lbl
                );
                tray.set_tooltip(&tip);
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.set_visible(ctx, false);
            return;
        }
        ctx.input(|i| {
            if i.key_pressed(Key::Num1) {
                self.tab = Tab::Today;
            } else if i.key_pressed(Key::Num2) {
                self.tab = Tab::Apps;
            } else if i.key_pressed(Key::Num3) {
                self.tab = Tab::Week;
            } else if i.key_pressed(Key::Num4) {
                self.tab = Tab::Activity;
            } else if i.key_pressed(Key::Num5) {
                self.tab = Tab::Settings;
            }
        });
    }
}

fn configure_fonts_and_style(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    fonts.font_data.insert(
        "inter".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf")).into(),
    );
    fonts.font_data.insert(
        "jetbrains".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")).into(),
    );

    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "inter".to_owned());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "jetbrains".to_owned());

    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_CANVAS;
    visuals.panel_fill = BG_CANVAS;
    visuals.extreme_bg_color = BG_CARD;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_SECONDARY);
    visuals.widgets.inactive.bg_fill = BG_SURFACE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.widgets.active.bg_fill = Color32::from_rgb(45, 45, 52);
    visuals.selection.bg_fill = Color32::from_rgb(240, 240, 245);
    visuals.selection.stroke = Stroke::new(1.0_f32, BG_CANVAS);
    visuals.window_rounding = Rounding::same(12.0);
    ctx.set_visuals(visuals);
}

impl eframe::App for MonotrackApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG_CANVAS.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_tray_and_signals(ctx);
        if self.force_quit {
            return;
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.force_quit {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.set_visible(ctx, false);
        }

        let mut is_vis = self.visible.load(Ordering::Relaxed);

        // Detect visibility transition triggered from tray/single-instance thread:
        // render 1 fresh UI frame while still hidden, then reveal on the very next frame so
        // DWM never flashes a stale/black OpenGL back-buffer.
        if self.startup_stage >= 2 {
            let show_req = self.show_requested.swap(false, Ordering::Relaxed);
            if show_req && is_vis {
                if !is_window_visible(self.hwnd) {
                    self.was_visible = true;
                    self.pending_reveal = true;
                    self.dwm_applied = false;
                } else {
                    self.was_visible = true;
                    show_hwnd_on_cursor_monitor(self.hwnd, false);
                    apply_dwm_style(self.hwnd);
                    self.dwm_applied = true;
                    self.repaint_burst = 2;
                }
            } else if is_vis && !self.was_visible {
                self.was_visible = true;
                self.pending_reveal = true;
                self.dwm_applied = false;
            } else if !is_vis && self.was_visible {
                self.was_visible = false;
                self.pending_reveal = false;
                self.repaint_burst = 0;
                hide_hwnd(self.hwnd);
            } else if self.pending_reveal && is_vis {
                self.pending_reveal = false;
                show_hwnd_on_cursor_monitor(self.hwnd, false);
                apply_dwm_style(self.hwnd);
                self.dwm_applied = true;
                self.repaint_burst = 3;
            }
        }

        // eframe 0.29 always calls window.set_visible(true) right after Frame 0.
        // Always paint full UI on Frame 0 (even when --minimized, parked offscreen) so
        // the GL swapchain is immediately valid and never solid black.
        let mut force_render_frame = false;
        if self.startup_stage == 0 {
            force_render_frame = true;
            if self.hide_after_first_frame {
                self.startup_stage = 2;
                self.hide_after_first_frame = false;
                self.was_visible = false;
                self.visible.store(false, Ordering::Relaxed);
                is_vis = false;
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            } else {
                self.startup_stage = 1;
                ctx.request_repaint();
            }
        } else if self.startup_stage == 1 {
            self.startup_stage = 2;
            show_hwnd_on_cursor_monitor(self.hwnd, false);
            apply_dwm_style(self.hwnd);
            self.dwm_applied = true;
            self.was_visible = true;
            self.repaint_burst = 2;
        }

        if is_vis && !self.pending_reveal && !self.dwm_applied {
            apply_dwm_style(self.hwnd);
            self.dwm_applied = true;
        }

        if is_vis && !self.pending_reveal {
            self.handle_shortcuts(ctx);
            is_vis = self.visible.load(Ordering::Relaxed);
            if is_vis {
                handle_frameless_resize(ctx);
            }
        }

        if !is_vis && !force_render_frame {
            return;
        }

        if let Some((_, t)) = &self.status_toast {
            if t.elapsed() > Duration::from_secs(3) {
                self.status_toast = None;
            }
        }

        let live: LiveSnapshot = self
            .state
            .live
            .lock()
            .map(|l| l.clone())
            .unwrap_or_default();

        let outer = Frame::none()
            .fill(BG_CANVAS)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .inner_margin(Margin::same(0.0));

        egui::CentralPanel::default().frame(outer).show(ctx, |ui| {
            self.render_header(ui, ctx, &live);

            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(rect, 0.0, BORDER_SUBTLE);

            egui::ScrollArea::vertical()
                .auto_shrink([false; 2])
                .show(ui, |ui| {
                    Frame::none()
                        .inner_margin(Margin::symmetric(20.0, 16.0))
                        .show(ui, |ui| match self.tab {
                            Tab::Today => self.render_today_tab(ui, &live),
                            Tab::Apps => self.render_apps_tab(ui, &live),
                            Tab::Week => self.render_week_tab(ui),
                            Tab::Activity => self.render_activity_tab(ui),
                            Tab::Settings => self.render_settings_tab(ui),
                        });
                });

            if let Some((ref msg, _)) = self.status_toast {
                let area = egui::Area::new(egui::Id::new("toast"))
                    .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -14.0));
                area.show(ctx, |ui| {
                    Frame::none()
                        .fill(BG_SURFACE)
                        .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(12.0, 8.0))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(msg).size(12.0).color(TEXT_PRIMARY),
                                )
                                .wrap_mode(egui::TextWrapMode::Extend),
                            );
                        });
                });
            }
        });

        // Gate all repaints strictly on visible / startup / pending reveal
        if self.force_quit {
            // Exiting
        } else if self.pending_reveal {
            ctx.request_repaint();
            wake_hidden_hwnd(self.hwnd);
        } else if self.startup_stage < 2 {
            ctx.request_repaint();
        } else if self.repaint_burst > 0 {
            self.repaint_burst -= 1;
            ctx.request_repaint();
        } else if is_vis
            && self.visible.load(Ordering::Relaxed)
            && is_window_visible(self.hwnd)
        {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }
}

/// Enables smooth native edge & corner resizing on our frameless window.
fn handle_frameless_resize(ctx: &egui::Context) {
    let rect = ctx.screen_rect();
    let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let m = 6.0;
    let left = pos.x < rect.left() + m;
    let right = pos.x > rect.right() - m;
    let top = pos.y < rect.top() + m;
    let bottom = pos.y > rect.bottom() - m;

    let dir = match (left, right, top, bottom) {
        (true, _, true, _) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNwSe)),
        (_, true, true, _) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNeSw)),
        (true, _, _, true) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeNeSw)),
        (_, true, _, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeNwSe)),
        (true, _, _, _) => Some((ResizeDirection::West, CursorIcon::ResizeHorizontal)),
        (_, true, _, _) => Some((ResizeDirection::East, CursorIcon::ResizeHorizontal)),
        (_, _, true, _) => Some((ResizeDirection::North, CursorIcon::ResizeVertical)),
        (_, _, _, true) => Some((ResizeDirection::South, CursorIcon::ResizeVertical)),
        _ => None,
    };

    if let Some((resize_dir, cursor)) = dir {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(resize_dir));
        }
    }
}

impl MonotrackApp {
    fn render_header(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, live: &LiveSnapshot) {
        let header_height = 46.0;
        let header_w = ui.available_width();
        let (header_rect, _) =
            ui.allocate_exact_size(Vec2::new(header_w, header_height), Sense::hover());

        ui.painter().rect_filled(header_rect, 0.0, BG_CANVAS);

        let (lang, skipped_tag) = self
            .state
            .data
            .lock()
            .map(|d| (d.settings.lang, d.settings.skipped_update_tag.clone()))
            .unwrap_or_else(|_| (Lang::default(), String::new()));

        let upd_badge = self.updater.snapshot().info.and_then(|info| {
            if info.is_newer && info.latest_tag != skipped_tag {
                Some(info)
            } else {
                None
            }
        });

        let mut child_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(header_rect.shrink2(Vec2::new(14.0, 0.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );

        // Draggable brand label
        let brand_resp = child_ui
            .add(
                egui::Label::new(
                    RichText::new("monotrack")
                        .font(FontId::new(14.0, FontFamily::Monospace))
                        .color(TEXT_PRIMARY)
                        .strong(),
                )
                .sense(Sense::drag()),
            );
        if brand_resp.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        child_ui.add_space(6.0);

        // Live status pill (bounded width so it never collides with tabs at 780px)
        let app_disp = localize_app_name(&live.current_exe, &live.current_app_display, lang);
        let (dot_color, status_text) = match live.status {
            LiveStatus::Active => (
                TEXT_PRIMARY,
                match &live.current_sub {
                    Some(sub) => format!("{} · {}", app_disp, localize_sub_name(sub, lang)),
                    None => app_disp,
                },
            ),
            LiveStatus::WatchingMedia => (
                TEXT_SECONDARY,
                format!("{} · {}", lang.pick("медиа", "media"), app_disp),
            ),
            LiveStatus::Afk => (TEXT_MUTED, "afk".to_string()),
            LiveStatus::Paused => (TEXT_MUTED, lang.pick("пауза", "paused").to_string()),
        };

        let right_reserve = match lang {
            Lang::Ru => 444.0,
            Lang::En => 344.0,
        } + if upd_badge.is_some() { 76.0 } else { 0.0 };
        let max_pill_text_w =
            (header_w - 28.0 - 88.0 - 30.0 - 16.0 - right_reserve).clamp(48.0, 185.0);

        let pill_resp = Frame::none()
            .fill(BG_CARD)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .rounding(Rounding::same(10.0))
            .inner_margin(Margin::symmetric(8.0, 3.0))
            .show(&mut child_ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 3.0, dot_color);
                    truncated_label(
                        ui,
                        &status_text,
                        FontId::new(11.5, FontFamily::Proportional),
                        TEXT_SECONDARY,
                        max_pill_text_w,
                        Sense::drag(),
                    )
                    .on_hover_text(&status_text)
                })
                .inner
            })
            .inner;
        if pill_resp.drag_started() {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }

        // Right-aligned controls, quiet update pill, tabs, and middle drag spacer
        child_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 3.0;

            if header_icon_btn(
                ui,
                "×",
                lang.pick("Свернуть в трей (Esc)", "Minimize to tray (Esc)"),
            )
            .clicked()
            {
                self.set_visible(ctx, false);
            }
            if header_icon_btn(ui, "—", lang.pick("Свернуть", "Minimize")).clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
            }
            let paused = self.state.paused.load(Ordering::Relaxed);
            let pause_lbl = if paused { "▶" } else { "⏸" };
            let pause_tip = if paused {
                lang.pick("Продолжить трекинг", "Resume tracking")
            } else {
                lang.pick("Поставить на паузу", "Pause tracking")
            };
            if header_icon_btn(ui, pause_lbl, pause_tip).clicked() {
                self.state.paused.store(!paused, Ordering::Relaxed);
            }

            // Quiet Option B update badge (zero popups)
            if let Some(info) = upd_badge {
                let upd_btn = egui::Button::new(
                    RichText::new(format!("↑ {}", info.latest_tag))
                        .font(FontId::new(10.5, FontFamily::Monospace))
                        .color(TEXT_PRIMARY),
                )
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_STRONG))
                .rounding(Rounding::same(6.0))
                .min_size(Vec2::new(0.0, 24.0));
                let resp = ui.add(upd_btn).on_hover_text(lang.pick(
                    "Доступно обновление на GitHub Releases — открыть",
                    "New release available on GitHub — click to open",
                ));
                if resp.clicked() {
                    open_url(&info.release_url);
                }
            }

            ui.add_space(6.0);

            ui.scope(|ui| {
                ui.spacing_mut().button_padding = Vec2::new(7.0, 3.0);
                ui.spacing_mut().item_spacing.x = 3.0;
                let tabs = [
                    (Tab::Settings, lang.pick("Настройки", "Settings")),
                    (Tab::Activity, lang.pick("Активность", "Activity")),
                    (Tab::Week, lang.pick("Неделя", "Week")),
                    (Tab::Apps, lang.pick("Приложения", "Apps")),
                    (Tab::Today, lang.pick("Сегодня", "Today")),
                ];
                for (t, label) in tabs {
                    let active = self.tab == t;
                    let fill = if active {
                        Color32::from_rgb(245, 245, 248)
                    } else {
                        Color32::TRANSPARENT
                    };
                    let text_col = if active { BG_CANVAS } else { TEXT_SECONDARY };
                    let btn = egui::Button::new(RichText::new(label).size(11.5).color(text_col))
                        .fill(fill)
                        .stroke(Stroke::NONE)
                        .rounding(Rounding::same(7.0))
                        .min_size(Vec2::new(0.0, 25.0));
                    if ui.add(btn).clicked() {
                        self.tab = t;
                    }
                }
            });

            // Remaining header space acts as window drag handle
            let avail = ui.available_size();
            if avail.x > 8.0 {
                let (_, drag_r) =
                    ui.allocate_exact_size(Vec2::new(avail.x, 26.0), Sense::drag());
                if drag_r.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            }
        });
    }

    fn render_today_tab(&mut self, ui: &mut egui::Ui, live: &LiveSnapshot) {
        let data_guard = match self.state.data.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };
        let lang = data_guard.settings.lang;

        let today_date = Local::now().date_naive();
        let view_date = today_date
            .checked_sub_days(Days::new(self.day_offset))
            .unwrap_or(today_date);
        let view_key = view_date.format("%Y-%m-%d").to_string();
        let is_today = self.day_offset == 0;
        let day_stats = data_guard.days.get(&view_key).cloned().unwrap_or_default();
        let visible_day_total = day_stats.visible_total_seconds(&data_guard.settings.ignored_apps);

        // Subtle day navigation bar
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if small_pill_btn(ui, "‹", false).clicked() {
                self.day_offset = self.day_offset.saturating_add(1);
            }
            let date_label = if is_today {
                format!("{} · {}", lang.pick("Сегодня", "Today"), view_date.format("%d.%m.%Y"))
            } else if self.day_offset == 1 {
                format!("{} · {}", lang.pick("Вчера", "Yesterday"), view_date.format("%d.%m.%Y"))
            } else {
                format!(
                    "{} · {}",
                    weekday_short(view_date, lang),
                    view_date.format("%d.%m.%Y")
                )
            };
            ui.label(
                RichText::new(date_label)
                    .font(FontId::new(12.0, FontFamily::Monospace))
                    .color(TEXT_PRIMARY),
            );
            if !is_today {
                if small_pill_btn(ui, "›", false).clicked() {
                    self.day_offset = self.day_offset.saturating_sub(1);
                }
                if small_pill_btn(ui, lang.pick("К сегодня", "Today"), false).clicked() {
                    self.day_offset = 0;
                }
            }

            // Optional daily goal progress pill on the right
            let goal_mins = data_guard.settings.daily_goal_mins;
            if goal_mins > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let goal_secs = goal_mins as u64 * 60;
                    let pct = (visible_day_total as f64 / goal_secs as f64 * 100.0).round() as u32;
                    let lbl = format!(
                        "{}: {} / {} ({}%)",
                        lang.pick("лимит", "goal"),
                        format_duration(visible_day_total, lang),
                        format_duration(goal_secs, lang),
                        pct
                    );
                    ui.label(
                        RichText::new(lbl)
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(if pct >= 100 { TEXT_PRIMARY } else { TEXT_MUTED }),
                    );
                });
            }
        });

        ui.add_space(10.0);

        // 7-day average comparison
        let last7 = data_guard.last_n_days(7);
        let active_days: Vec<u64> = last7
            .iter()
            .filter(|(_, k, s)| k != &view_key && *s > 60)
            .map(|(_, _, s)| *s)
            .collect();
        let avg_sub = if active_days.is_empty() {
            lang.pick("собираем историю", "collecting history").to_string()
        } else {
            let avg = active_days.iter().sum::<u64>() / active_days.len() as u64;
            format!("{} {}", lang.pick("среднее за 7д:", "7d avg:"), format_duration(avg, lang))
        };

        let cat_totals = category_totals(
            &day_stats,
            &data_guard.settings.category_overrides,
            &data_guard.settings.ignored_apps,
        );
        let (top_cat_name, top_cat_sub) = cat_totals
            .first()
            .map(|(cat, secs)| {
                let pct = if visible_day_total > 0 {
                    (*secs as f64 / visible_day_total as f64 * 100.0).round() as u32
                } else {
                    0
                };
                (
                    cat.label(lang).to_string(),
                    format!("{} · {}%", format_duration(*secs, lang), pct),
                )
            })
            .unwrap_or_else(|| ("—".to_string(), lang.pick("пока нет данных", "no data yet").to_string()));

        let rhythm_val = match (day_stats.first_active_min, day_stats.last_active_min) {
            (Some(f), Some(l)) => {
                format!("{} — {}", format_minute_of_day(f), format_minute_of_day(l))
            }
            _ => "—".to_string(),
        };
        let media_note = if day_stats.media_afk_seconds >= 60 {
            format!("{} {}", lang.pick("из них медиа:", "incl. media:"), format_duration(day_stats.media_afk_seconds, lang))
        } else {
            lang.pick("первый и последний вход", "first & last active").to_string()
        };

        // 4 KPI Cards Row
        let avail = ui.available_width();
        let gap = 10.0;
        let card_w = ((avail - gap * 3.0) / 4.0).max(100.0);

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            kpi_card(
                ui,
                card_w,
                if is_today {
                    lang.pick("ВСЕГО ЗА ПК", "TOTAL SCREEN TIME")
                } else {
                    lang.pick("ЗА ЭТОТ ДЕНЬ", "DAY TOTAL")
                },
                &format_duration_precise(visible_day_total, lang),
                &avg_sub,
            );
            kpi_card(
                ui,
                card_w,
                lang.pick("ТОП КАТЕГОРИЯ", "TOP CATEGORY"),
                &top_cat_name,
                &top_cat_sub,
            );
            if is_today {
                let break_hint = if live.current_session_secs >= 7200 {
                    format!(
                        "{} {}",
                        lang.pick("пора размяться · макс", "take a break · max"),
                        format_duration(day_stats.longest_session_secs, lang)
                    )
                } else {
                    format!(
                        "{} {}",
                        lang.pick("макс сегодня:", "today's max:"),
                        format_duration(day_stats.longest_session_secs, lang)
                    )
                };
                kpi_card(
                    ui,
                    card_w,
                    lang.pick("ТЕКУЩАЯ СЕССИЯ", "CURRENT SESSION"),
                    &format_duration_precise(live.current_session_secs, lang),
                    &break_hint,
                );
            } else {
                kpi_card(
                    ui,
                    card_w,
                    lang.pick("МАКС. СЕССИЯ", "LONGEST SESSION"),
                    &format_duration(day_stats.longest_session_secs, lang),
                    lang.pick("непрерывно за ПК", "continuous focus"),
                );
            }
            kpi_card(
                ui,
                card_w,
                lang.pick("РЕЖИМ ДНЯ", "ACTIVE HOURS"),
                &rhythm_val,
                &media_note,
            );
        });

        ui.add_space(14.0);

        // 24-Hour Timeline
        glass_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(lang.pick("АКТИВНОСТЬ ПО ЧАСАМ", "HOURLY ACTIVITY"))
                        .size(11.0)
                        .color(TEXT_MUTED)
                        .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(&view_key)
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(TEXT_MUTED),
                    );
                });
            });
            ui.add_space(10.0);
            render_hourly_chart(
                ui,
                &day_stats.hourly_seconds,
                Some(&day_stats.hourly_top_app),
                92.0,
                lang,
            );
        });

        ui.add_space(14.0);

        // Category Bar
        if !cat_totals.is_empty() && visible_day_total > 0 {
            glass_card(ui, |ui| {
                ui.label(
                    RichText::new(lang.pick("КАТЕГОРИИ", "CATEGORIES"))
                        .size(11.0)
                        .color(TEXT_MUTED)
                        .strong(),
                );
                ui.add_space(8.0);
                render_category_bar(ui, &cat_totals, visible_day_total, lang);
            });
            ui.add_space(14.0);
        }

        // Per-App Breakdown Card
        let mut cat_change: Option<(String, Category)> = None;
        let mut ignore_exe: Option<String> = None;

        glass_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(lang.pick("ВРЕМЯ ПО ПРИЛОЖЕНИЯМ", "TIME BY APPLICATION"))
                        .size(11.0)
                        .color(TEXT_MUTED)
                        .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if small_pill_btn(ui, lang.pick("Все приложения →", "All apps →"), false).clicked() {
                        self.tab = Tab::Apps;
                    }
                });
            });
            ui.add_space(10.0);
            render_day_apps_list(
                ui,
                &day_stats,
                &data_guard.settings.category_overrides,
                &data_guard.settings.ignored_apps,
                if is_today { Some(live.current_exe.as_str()) } else { None },
                &mut self.expanded_app,
                &mut cat_change,
                &mut ignore_exe,
                lang,
            );
        });

        self.apply_app_mutations(cat_change, ignore_exe);
    }

    fn render_apps_tab(&mut self, ui: &mut egui::Ui, live: &LiveSnapshot) {
        let data_guard = match self.state.data.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };
        let lang = data_guard.settings.lang;

        // Top Toolbar: Period selector + Search
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for p in [
                AppsPeriod::Today,
                AppsPeriod::Days7,
                AppsPeriod::Days30,
                AppsPeriod::AllTime,
            ] {
                if small_pill_btn(ui, p.label(lang), self.apps_period == p).clicked() {
                    self.apps_period = p;
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let search = egui::TextEdit::singleline(&mut self.apps_search)
                    .hint_text(lang.pick("Поиск приложения…", "Search app…"))
                    .desired_width(190.0)
                    .font(FontId::new(12.0, FontFamily::Proportional));
                ui.add(search);
            });
        });

        ui.add_space(8.0);

        // Category Filter Pills
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            if small_pill_btn(ui, lang.pick("Все", "All"), self.apps_cat_filter.is_none()).clicked() {
                self.apps_cat_filter = None;
            }
            for cat in Category::ALL {
                let sel = self.apps_cat_filter == Some(cat);
                if small_pill_btn(ui, cat.label(lang), sel).clicked() {
                    self.apps_cat_filter = if sel { None } else { Some(cat) };
                }
            }
        });

        ui.add_space(12.0);

        let all_apps = data_guard.aggregate_apps(self.apps_period.days(), false);
        let q = self.apps_search.trim().to_lowercase();
        let filtered: Vec<AggregatedApp> = all_apps
            .into_iter()
            .filter(|a| {
                if let Some(cf) = self.apps_cat_filter {
                    if a.category != cf {
                        return false;
                    }
                }
                if !q.is_empty() {
                    let disp = localize_app_name(&a.exe, &a.display_name, lang).to_lowercase();
                    let match_name = disp.contains(&q);
                    let match_exe = a.exe.to_lowercase().contains(&q);
                    let match_sub = a
                        .sub_activities
                        .keys()
                        .any(|s| localize_sub_name(s, lang).to_lowercase().contains(&q));
                    return match_name || match_exe || match_sub;
                }
                true
            })
            .collect();

        let total_filtered: u64 = filtered.iter().map(|a| a.total_seconds).sum();
        let max_secs = filtered.first().map(|a| a.total_seconds).unwrap_or(1).max(1);

        let mut cat_change: Option<(String, Category)> = None;
        let mut ignore_exe: Option<String> = None;

        glass_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} · {} {} · {} {}",
                        self.apps_period.label(lang).to_uppercase(),
                        filtered.len(),
                        lang.pick("прил.", "apps"),
                        lang.pick("всего", "total"),
                        format_duration_precise(total_filtered, lang)
                    ))
                    .size(11.0)
                    .color(TEXT_MUTED)
                    .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(lang.pick(
                            "кликни категорию чтобы поменять",
                            "click category to change",
                        ))
                        .size(11.0)
                        .color(TEXT_MUTED),
                    );
                });
            });
            ui.add_space(10.0);

            if filtered.is_empty() {
                ui.label(
                    RichText::new(lang.pick(
                        "Ничего не найдено за выбранный период.",
                        "Nothing recorded for this period.",
                    ))
                    .size(12.5)
                    .color(TEXT_MUTED),
                );
                return;
            }

            for (idx, app) in filtered.iter().enumerate() {
                let pct = if total_filtered > 0 {
                    (app.total_seconds as f64 / total_filtered as f64 * 100.0).round() as u32
                } else {
                    0
                };
                let is_live = live.status == LiveStatus::Active && live.current_exe == app.exe;
                let has_subs = !app.sub_activities.is_empty();
                let is_expanded = self.expanded_app.as_deref() == Some(app.exe.as_str());
                let app_name = localize_app_name(&app.exe, &app.display_name, lang);

                Frame::none()
                    .fill(if is_expanded {
                        BG_SURFACE
                    } else {
                        Color32::TRANSPARENT
                    })
                    .rounding(Rounding::same(7.0))
                    .inner_margin(Margin::symmetric(8.0, 7.0))
                    .show(ui, |ui| {
                        let row_w = ui.available_width();
                        let max_name_w = (row_w - 315.0).max(90.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{:02}", idx + 1))
                                    .font(FontId::new(11.0, FontFamily::Monospace))
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(4.0);

                            if is_live {
                                let (d, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                                ui.painter().circle_filled(d.center(), 3.0, TEXT_PRIMARY);
                            }

                            let arrow = if has_subs {
                                if is_expanded { "v " } else { "> " }
                            } else {
                                ""
                            };
                            let display_title = format!("{}{}", arrow, app_name);
                            let mut name_resp = truncated_label(
                                ui,
                                &display_title,
                                FontId::new(13.0, FontFamily::Proportional),
                                TEXT_PRIMARY,
                                max_name_w,
                                if has_subs { Sense::click() } else { Sense::hover() },
                            );
                            if has_subs {
                                name_resp = name_resp.on_hover_cursor(CursorIcon::PointingHand);
                            }
                            let name_tip = if has_subs {
                                format!(
                                    "{}\n{}: {}\n{}",
                                    app_name,
                                    lang.pick("Процесс", "Process"),
                                    app.exe,
                                    lang.pick("Клик — раскрыть сайты", "Click to expand sites")
                                )
                            } else {
                                format!("{}\n{}: {}", app_name, lang.pick("Процесс", "Process"), app.exe)
                            };
                            name_resp = name_resp.on_hover_text(name_tip);
                            if has_subs && name_resp.clicked() {
                                if is_expanded {
                                    self.expanded_app = None;
                                } else {
                                    self.expanded_app = Some(app.exe.clone());
                                }
                            }

                            // Clickable category switcher popup
                            let popup_id = ui.make_persistent_id(("cat_pop_all", &app.exe));
                            let cat_btn = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(app.category.label(lang))
                                            .size(10.0)
                                            .color(TEXT_SECONDARY),
                                    )
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .rounding(Rounding::same(4.0))
                                    .min_size(Vec2::new(0.0, 18.0)),
                                )
                                .on_hover_text(lang.pick("Сменить категорию", "Change category"));
                            if cat_btn.clicked() {
                                ui.memory_mut(|m| m.toggle_popup(popup_id));
                            }
                            egui::popup_below_widget(
                                ui,
                                popup_id,
                                &cat_btn,
                                egui::PopupCloseBehavior::CloseOnClick,
                                |ui| {
                                    ui.set_min_width(110.0);
                                    for c in Category::ALL {
                                        if ui
                                            .selectable_label(app.category == c, c.label(lang))
                                            .clicked()
                                        {
                                            cat_change = Some((app.exe.clone(), c));
                                        }
                                    }
                                },
                            );

                            // Right side: hide button, % share, time, 7-day sparkline
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let hide_btn = ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("×").size(12.0).color(TEXT_MUTED),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::NONE)
                                        .min_size(Vec2::new(20.0, 20.0)),
                                    )
                                    .on_hover_text(lang.pick(
                                        "Скрыть из статистики (игнорировать процесс)",
                                        "Hide from stats (ignore process)",
                                    ));
                                if hide_btn.clicked() {
                                    ignore_exe = Some(app.exe.clone());
                                }

                                ui.label(
                                    RichText::new(format!("{:>3}%", pct))
                                        .font(FontId::new(11.0, FontFamily::Monospace))
                                        .color(TEXT_MUTED),
                                );
                                ui.add_space(6.0);

                                let time_lbl = format_duration_precise(app.total_seconds, lang);
                                let time_tip = if self.apps_period != AppsPeriod::Today
                                    && app.today_seconds > 0
                                {
                                    format!(
                                        "{}: {}\n{}: {}\n{}: {}",
                                        lang.pick("Всего", "Total"),
                                        time_lbl,
                                        lang.pick("Сегодня", "Today"),
                                        format_duration_precise(app.today_seconds, lang),
                                        lang.pick("Дней использовано", "Days used"),
                                        app.days_used
                                    )
                                } else {
                                    format!("{} ({} {})", time_lbl, app.total_seconds, lang.pick("сек", "sec"))
                                };
                                ui.label(
                                    RichText::new(time_lbl)
                                        .font(FontId::new(12.5, FontFamily::Monospace))
                                        .color(TEXT_PRIMARY),
                                )
                                .on_hover_text(time_tip);

                                ui.add_space(10.0);

                                // 7-day mini sparkline
                                render_sparkline(ui, &app.last_7_days, lang);
                            });
                        });

                        // Progress bar
                        ui.add_space(4.0);
                        let avail = ui.available_width();
                        let (bar_rect, _) =
                            ui.allocate_exact_size(Vec2::new(avail, 4.0), Sense::hover());
                        ui.painter()
                            .rect_filled(bar_rect, Rounding::same(2.0), BAR_EMPTY);
                        let frac = (app.total_seconds as f32 / max_secs as f32).clamp(0.015, 1.0);
                        let fill_rect =
                            Rect::from_min_size(bar_rect.min, Vec2::new(avail * frac, 4.0));
                        let [r, g, b] = app.category.shade();
                        ui.painter().rect_filled(
                            fill_rect,
                            Rounding::same(2.0),
                            Color32::from_rgb(r, g, b),
                        );

                        // Expandable sub-activities (browser sites)
                        if is_expanded && has_subs {
                            ui.add_space(8.0);
                            let sub_max_w = (avail - 110.0).max(100.0);
                            let mut subs: Vec<(&String, &u64)> =
                                app.sub_activities.iter().collect();
                            subs.sort_by(|a, b| b.1.cmp(a.1));
                            for (sub_name, &sub_secs) in subs.into_iter().take(10) {
                                let sub_disp = localize_sub_name(sub_name, lang);
                                ui.horizontal(|ui| {
                                    ui.add_space(22.0);
                                    truncated_label(
                                        ui,
                                        &sub_disp,
                                        FontId::new(11.5, FontFamily::Proportional),
                                        TEXT_SECONDARY,
                                        sub_max_w,
                                        Sense::hover(),
                                    )
                                    .on_hover_text(&sub_disp);
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format_duration_precise(sub_secs, lang))
                                                .font(FontId::new(11.0, FontFamily::Monospace))
                                                .color(TEXT_MUTED),
                                        );
                                    });
                                });
                            }
                        }
                    });
            }
        });

        self.apply_app_mutations(cat_change, ignore_exe);
    }

    fn apply_app_mutations(
        &mut self,
        cat_change: Option<(String, Category)>,
        ignore_exe: Option<String>,
    ) {
        let lang = self.lang();
        if let Some((exe, cat)) = cat_change {
            if let Ok(mut data) = self.state.data.lock() {
                data.settings.category_overrides.insert(exe.clone(), cat);
                for day in data.days.values_mut() {
                    if let Some(a) = day.apps.get_mut(&exe) {
                        a.category = Some(cat);
                    }
                }
            }
            self.state.save_now();
            self.show_toast(format!(
                "{} → {}",
                lang.pick("Категория изменена", "Category updated"),
                cat.label(lang)
            ));
        }
        if let Some(exe) = ignore_exe {
            if let Ok(mut data) = self.state.data.lock() {
                data.settings.ignored_apps.insert(exe.clone());
            }
            self.state.save_now();
            self.show_toast(format!(
                "{}: {} ({})",
                lang.pick("Скрыто", "Hidden"),
                exe,
                lang.pick("можно вернуть в Настройках", "restore in Settings")
            ));
        }
    }

    fn render_week_tab(&mut self, ui: &mut egui::Ui) {
        let data_guard = match self.state.data.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };
        let lang = data_guard.settings.lang;

        let last7 = data_guard.last_n_days(7);
        let week_total: u64 = last7.iter().map(|(_, _, s)| *s).sum();
        let active_days_count = last7.iter().filter(|(_, _, s)| *s > 0).count() as u64;
        let week_avg = if active_days_count > 0 {
            week_total / active_days_count
        } else {
            0
        };
        let peak_day_secs = last7.iter().map(|(_, _, s)| *s).max().unwrap_or(0);
        let chart_scale_max = peak_day_secs.max(60);

        let selected_key = self
            .selected_week_day
            .clone()
            .unwrap_or_else(TrackerData::today_key);

        let avail = ui.available_width();
        let card_w = ((avail - 20.0) / 3.0).max(140.0);
        let peak_val = if peak_day_secs > 0 {
            format_duration(peak_day_secs, lang)
        } else {
            "—".to_string()
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            kpi_card(
                ui,
                card_w,
                lang.pick("ЗА 7 ДНЕЙ", "LAST 7 DAYS"),
                &format_duration(week_total, lang),
                lang.pick("суммарное время", "total time"),
            );
            kpi_card(
                ui,
                card_w,
                lang.pick("В СРЕДНЕМ В ДЕНЬ", "DAILY AVERAGE"),
                &format_duration(week_avg, lang),
                &format!(
                    "{} {}",
                    lang.pick("активных дней:", "active days:"),
                    active_days_count
                ),
            );
            kpi_card(
                ui,
                card_w,
                lang.pick("ПИКОВЫЙ ДЕНЬ", "PEAK DAY"),
                &peak_val,
                lang.pick("максимум за неделю", "week maximum"),
            );
        });

        ui.add_space(14.0);

        glass_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(lang.pick("ПОСЛЕДНИЕ 7 ДНЕЙ", "LAST 7 DAYS"))
                        .size(11.0)
                        .color(TEXT_MUTED)
                        .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(lang.pick(
                            "кликни столбец для деталей",
                            "click a bar for details",
                        ))
                        .size(11.0)
                        .color(TEXT_MUTED),
                    );
                });
            });
            ui.add_space(12.0);

            let chart_h = 130.0;
            let avail_w = ui.available_width();
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(avail_w, chart_h + 24.0), Sense::hover());
            let gap = 10.0;
            let bar_w = ((avail_w - gap * 6.0) / 7.0).max(16.0);

            for (idx, (date, key, secs)) in last7.iter().enumerate() {
                let x = rect.left() + idx as f32 * (bar_w + gap);
                let col_rect = Rect::from_min_size(
                    egui::pos2(x, rect.top()),
                    Vec2::new(bar_w, chart_h + 24.0),
                );
                let resp = ui.interact(col_rect, egui::Id::new(("week_bar", idx)), Sense::click());
                if resp.clicked() {
                    self.selected_week_day = Some(key.clone());
                }

                let is_sel = key == &selected_key;
                let frac = (*secs as f32 / chart_scale_max as f32).clamp(0.0, 1.0);
                let fill_h = if *secs > 0 {
                    (frac * (chart_h - 18.0)).max(6.0)
                } else {
                    4.0
                };

                let track_rect =
                    Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(bar_w, chart_h));
                ui.painter()
                    .rect_filled(track_rect, Rounding::same(6.0), BAR_EMPTY);

                let val_rect = Rect::from_min_max(
                    egui::pos2(x, rect.top() + chart_h - fill_h),
                    egui::pos2(x + bar_w, rect.top() + chart_h),
                );
                let bar_col = if *secs == 0 {
                    Color32::from_rgb(38, 38, 44)
                } else if is_sel {
                    TEXT_PRIMARY
                } else if resp.hovered() {
                    Color32::from_rgb(200, 200, 210)
                } else {
                    Color32::from_rgb(130, 130, 142)
                };
                ui.painter()
                    .rect_filled(val_rect, Rounding::same(6.0), bar_col);

                if *secs > 0 {
                    ui.painter().text(
                        egui::pos2(x + bar_w * 0.5, val_rect.top() - 6.0),
                        egui::Align2::CENTER_BOTTOM,
                        format_duration(*secs, lang),
                        FontId::new(10.5, FontFamily::Monospace),
                        if is_sel { TEXT_PRIMARY } else { TEXT_SECONDARY },
                    );
                }

                let lbl = format!("{} {}", weekday_short(*date, lang), date.day());
                ui.painter().text(
                    egui::pos2(x + bar_w * 0.5, rect.top() + chart_h + 13.0),
                    egui::Align2::CENTER_CENTER,
                    lbl,
                    FontId::new(11.0, FontFamily::Monospace),
                    if is_sel { TEXT_PRIMARY } else { TEXT_MUTED },
                );

                resp.on_hover_text(format!("{}\n{}", key, format_duration_precise(*secs, lang)));
            }
        });

        ui.add_space(14.0);

        let day_stats = data_guard
            .days
            .get(&selected_key)
            .cloned()
            .unwrap_or_default();
        let selected_visible_total =
            day_stats.visible_total_seconds(&data_guard.settings.ignored_apps);
        let mut cat_change = None;
        let mut ignore_exe = None;

        glass_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} {}", lang.pick("ДЕТАЛИ ЗА", "DETAILS FOR"), selected_key))
                        .size(11.0)
                        .color(TEXT_MUTED)
                        .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format_duration_precise(selected_visible_total, lang))
                            .font(FontId::new(12.0, FontFamily::Monospace))
                            .color(TEXT_PRIMARY),
                    );
                });
            });
            ui.add_space(10.0);
            render_day_apps_list(
                ui,
                &day_stats,
                &data_guard.settings.category_overrides,
                &data_guard.settings.ignored_apps,
                None,
                &mut self.expanded_app,
                &mut cat_change,
                &mut ignore_exe,
                lang,
            );
        });

        self.apply_app_mutations(cat_change, ignore_exe);
    }

    fn render_activity_tab(&mut self, ui: &mut egui::Ui) {
        let data_guard = match self.state.data.lock() {
            Ok(g) => g.clone(),
            Err(_) => return,
        };
        let lang = data_guard.settings.lang;

        let total_all_secs: u64 = data_guard
            .days
            .values()
            .map(|d| d.visible_total_seconds(&data_guard.settings.ignored_apps))
            .sum();
        let streak = data_guard.streak_days();
        let tracked_days = data_guard
            .days
            .values()
            .filter(|d| d.visible_total_seconds(&data_guard.settings.ignored_apps) >= 60)
            .count();

        let mut all_apps: BTreeMap<String, (String, u64)> = BTreeMap::new();
        let mut avg_hourly = [0u64; 24];
        for day in data_guard.days.values() {
            for (h, &s) in day.hourly_seconds.iter().enumerate() {
                avg_hourly[h] += s;
            }
            for (exe, app) in &day.apps {
                if data_guard.settings.ignored_apps.contains(exe) {
                    continue;
                }
                let disp = localize_app_name(exe, &app.display_name, lang);
                let e = all_apps
                    .entry(exe.clone())
                    .or_insert_with(|| (disp, 0));
                e.1 += app.seconds;
            }
        }
        let top_all = all_apps
            .values()
            .max_by_key(|(_, s)| *s)
            .map(|(n, s)| (n.clone(), format_duration(*s, lang)))
            .unwrap_or_else(|| ("—".into(), lang.pick("нет данных", "no data").into()));

        let avail = ui.available_width();
        let card_w = ((avail - 20.0) / 3.0).max(160.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            kpi_card(
                ui,
                card_w,
                lang.pick("СТРИК ДНЕЙ", "DAY STREAK"),
                &format!("{} {}", streak, lang.pick("дн", "d")),
                &format!("{} {}", lang.pick("всего дней:", "total days:"), tracked_days),
            );
            kpi_card(
                ui,
                card_w,
                lang.pick("ВСЕГО ЗА ВСЁ ВРЕМЯ", "ALL-TIME TOTAL"),
                &format_duration(total_all_secs, lang),
                lang.pick("локальная история", "local history"),
            );
            kpi_card(ui, card_w, lang.pick("ТОП ПРИЛОЖЕНИЕ", "TOP APP"), &top_all.0, &top_all.1);
        });

        ui.add_space(14.0);

        glass_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(lang.pick("ТЕПЛОВАЯ КАРТА АКТИВНОСТИ (16 НЕДЕЛЬ)", "ACTIVITY HEATMAP (16 WEEKS)"))
                        .size(11.0)
                        .color(TEXT_MUTED)
                        .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(lang.pick("больше", "more")).size(10.5).color(TEXT_MUTED));
                    for shade in [250u8, 180, 115, 65, 28] {
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                        ui.painter().rect_filled(
                            r,
                            Rounding::same(2.0),
                            Color32::from_rgb(shade, shade, shade.saturating_add(4)),
                        );
                    }
                    ui.label(RichText::new(lang.pick("меньше", "less")).size(10.5).color(TEXT_MUTED));
                });
            });
            ui.add_space(12.0);
            render_heatmap(ui, &data_guard, lang);
        });

        ui.add_space(14.0);

        glass_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(lang.pick(
                        "РИТМ СУТОК (КОГДА ТЫ ОБЫЧНО ЗА ПК)",
                        "DAILY RHYTHM (WHEN YOU ARE USUALLY ACTIVE)",
                    ))
                    .size(11.0)
                    .color(TEXT_MUTED)
                    .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let peak_hour = avg_hourly
                        .iter()
                        .enumerate()
                        .max_by_key(|(_, &v)| v)
                        .filter(|(_, &v)| v > 0)
                        .map(|(h, _)| format!("{}: {:02}:00", lang.pick("пик", "peak"), h))
                        .unwrap_or_else(|| lang.pick("собираем данные", "collecting data").into());
                    ui.label(
                        RichText::new(peak_hour)
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(TEXT_SECONDARY),
                    );
                });
            });
            ui.add_space(10.0);
            render_hourly_chart(ui, &avg_hourly, None, 92.0, lang);
        });
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui) {
        let mut lang = self.lang();
        let mut lang_changed_to: Option<Lang> = None;
        let mut changed = false;
        let mut unignore_exe: Option<String> = None;

        glass_card(ui, |ui| {
            ui.label(
                RichText::new(lang.pick("ЯЗЫК ИНТЕРФЕЙСА", "INTERFACE LANGUAGE"))
                    .size(11.0)
                    .color(TEXT_MUTED)
                    .strong(),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for l in Lang::ALL {
                    if small_pill_btn(ui, l.display_name(), lang == l).clicked() {
                        if let Ok(mut data) = self.state.data.lock() {
                            data.settings.lang = l;
                        }
                        lang = l;
                        lang_changed_to = Some(l);
                        changed = true;
                    }
                }
            });
        });

        ui.add_space(14.0);

        glass_card(ui, |ui| {
            ui.label(
                RichText::new(lang.pick("ТРЕКИНГ И AFK", "TRACKING & AFK"))
                    .size(11.0)
                    .color(TEXT_MUTED)
                    .strong(),
            );
            ui.add_space(12.0);

            if let Ok(mut data) = self.state.data.lock() {
                let mut mins = (data.settings.afk_timeout_secs / 60).clamp(1, 30) as u32;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.pick(
                            "Порог AFK (минут без ввода):",
                            "AFK threshold (minutes idle):",
                        ))
                        .size(13.0)
                        .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} {}", mins, lang.pick("мин", "min")))
                                .font(FontId::new(12.5, FontFamily::Monospace))
                                .color(TEXT_PRIMARY),
                        );
                        if ui
                            .add(egui::Slider::new(&mut mins, 1..=20).show_value(false))
                            .changed()
                        {
                            data.settings.afk_timeout_secs = mins as u64 * 60;
                            changed = true;
                        }
                    });
                });

                ui.add_space(10.0);

                // Soft daily limit slider
                let mut goal_hrs = data.settings.daily_goal_mins / 60;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.pick(
                            "Мягкий дневной лимит (0 = выкл):",
                            "Soft daily goal (0 = off):",
                        ))
                        .size(13.0)
                        .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lbl = if goal_hrs == 0 {
                            lang.pick("выкл", "off").to_string()
                        } else {
                            format!("{}{}", goal_hrs, lang.pick("ч", "h"))
                        };
                        ui.label(
                            RichText::new(lbl)
                                .font(FontId::new(12.5, FontFamily::Monospace))
                                .color(TEXT_PRIMARY),
                        );
                        if ui
                            .add(egui::Slider::new(&mut goal_hrs, 0..=16).show_value(false))
                            .changed()
                        {
                            data.settings.daily_goal_mins = goal_hrs * 60;
                            changed = true;
                        }
                    });
                });

                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    let text_w = (ui.available_width() - 44.0).max(180.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(text_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.label(
                                RichText::new(lang.pick(
                                    "Медиа-исключение для AFK",
                                    "Media AFK bypass",
                                ))
                                .size(13.0)
                                .color(TEXT_PRIMARY),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(lang.pick(
                                        "Продолжать считать время при просмотре фильмов (MPC-BE, Jellyfin, YouTube) или если играет звук",
                                        "Keep counting time when watching videos (MPC-BE, Jellyfin, YouTube) or while audio plays",
                                    ))
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                                )
                                .wrap(),
                            );
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .checkbox(&mut data.settings.media_afk_bypass, "")
                            .changed()
                        {
                            changed = true;
                        }
                    });
                });
            }
        });

        ui.add_space(14.0);

        // Ignored Apps Manager
        let ignored_list: Vec<String> = self
            .state
            .data
            .lock()
            .map(|d| d.settings.ignored_apps.iter().cloned().collect())
            .unwrap_or_default();

        glass_card(ui, |ui| {
            ui.label(
                RichText::new(lang.pick(
                    "СКРЫТЫЕ / ИГНОРИРУЕМЫЕ ПРОЦЕССЫ",
                    "HIDDEN / IGNORED PROCESSES",
                ))
                .size(11.0)
                .color(TEXT_MUTED)
                .strong(),
            );
            ui.add_space(8.0);
            if ignored_list.is_empty() {
                ui.label(
                    RichText::new(lang.pick("Список пуст", "List is empty"))
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    for exe in &ignored_list {
                        if small_pill_btn(ui, &format!("{}  ×", exe), false).clicked() {
                            unignore_exe = Some(exe.clone());
                        }
                    }
                });
            }
        });

        if let Some(exe) = unignore_exe {
            if let Ok(mut data) = self.state.data.lock() {
                data.settings.ignored_apps.remove(&exe);
                changed = true;
            }
            self.show_toast(format!(
                "{}: {}",
                lang.pick("Возвращено в статистику", "Restored to stats"),
                exe
            ));
        }

        if let Some(new_lang) = lang_changed_to {
            if let Some(ref tray) = self.tray {
                tray.set_lang(new_lang);
            }
            self.last_tooltip_update = Instant::now() - Duration::from_secs(20);
        }

        if changed {
            self.state.save_now();
        }

        ui.add_space(14.0);

        glass_card(ui, |ui| {
            ui.label(
                RichText::new(lang.pick("СИСТЕМА И ДАННЫЕ", "SYSTEM & DATA"))
                    .size(11.0)
                    .color(TEXT_MUTED)
                    .strong(),
            );
            ui.add_space(12.0);

            ui.horizontal(|ui| {
                let text_w = (ui.available_width() - 44.0).max(180.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(text_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.label(
                            RichText::new(lang.pick("Автозагрузка с Windows", "Launch with Windows"))
                                .size(13.0)
                                .color(TEXT_PRIMARY),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(lang.pick(
                                    "Тихий запуск в трее при старте системы (--minimized)",
                                    "Start silently in system tray on login (--minimized)",
                                ))
                                .size(11.5)
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut auto = self.autostart_cached;
                    if ui.checkbox(&mut auto, "").changed() {
                        match set_autostart(auto) {
                            Ok(()) => {
                                self.autostart_cached = auto;
                                self.show_toast(if auto {
                                    lang.pick("Добавлено в автозагрузку", "Autostart enabled")
                                } else {
                                    lang.pick("Убрано из автозагрузки", "Autostart disabled")
                                });
                            }
                            Err(e) => self.show_toast(format!(
                                "{}: {}",
                                lang.pick("Ошибка", "Error"),
                                e
                            )),
                        }
                    }
                });
            });

            ui.add_space(10.0);

            // Silent update check toggle + inline status row
            let (mut check_upd, skipped_tag) = self
                .state
                .data
                .lock()
                .map(|d| (d.settings.check_updates, d.settings.skipped_update_tag.clone()))
                .unwrap_or((true, String::new()));
            let mut upd_setting_changed = false;
            let mut skip_tag_to_save: Option<String> = None;

            ui.horizontal(|ui| {
                let text_w = (ui.available_width() - 44.0).max(180.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(text_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.label(
                            RichText::new(lang.pick(
                                "Тихая проверка обновлений",
                                "Silent update check",
                            ))
                            .size(13.0)
                            .color(TEXT_PRIMARY),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(lang.pick(
                                    "Без всплывающих окон — показывает аккуратный бейдж в шапке при выходе нового релиза",
                                    "No popups — shows a subtle top-bar badge when a newer GitHub release is available",
                                ))
                                .size(11.5)
                                .color(TEXT_MUTED),
                            )
                            .wrap(),
                        );
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.checkbox(&mut check_upd, "").changed() {
                        upd_setting_changed = true;
                    }
                });
            });

            let upd = self.updater.snapshot();
            ui.add_space(8.0);
            Frame::none()
                .fill(BG_SURFACE)
                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                .rounding(Rounding::same(8.0))
                .inner_margin(Margin::symmetric(10.0, 8.0))
                .show(ui, |ui| {
                    let row_w = ui.available_width();
                    ui.horizontal(|ui| {
                        let status_txt = if upd.checking {
                            lang.pick("Проверка GitHub Releases…", "Checking GitHub Releases…")
                                .to_string()
                        } else if let Some(ref info) = upd.info {
                            if info.is_newer {
                                format!(
                                    "{} {} ({} v{})",
                                    lang.pick("Доступен релиз", "Release available"),
                                    info.latest_tag,
                                    lang.pick("текущая", "current"),
                                    env!("CARGO_PKG_VERSION")
                                )
                            } else {
                                format!(
                                    "v{} · {}",
                                    env!("CARGO_PKG_VERSION"),
                                    lang.pick("актуальная версия", "up to date")
                                )
                            }
                        } else if upd.last_error.is_some() {
                            lang.pick(
                                "Не удалось проверить обновления",
                                "Could not reach GitHub",
                            )
                            .to_string()
                        } else {
                            format!("v{}", env!("CARGO_PKG_VERSION"))
                        };
                        let has_newer = upd.info.as_ref().is_some_and(|i| i.is_newer);
                        let status_max_w = if has_newer {
                            (row_w - 295.0).max(120.0)
                        } else {
                            (row_w - 110.0).max(160.0)
                        };
                        truncated_label(
                            ui,
                            &status_txt,
                            FontId::new(11.5, FontFamily::Monospace),
                            TEXT_SECONDARY,
                            status_max_w,
                            Sense::hover(),
                        )
                        .on_hover_text(&status_txt);

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ghost_btn(
                                ui,
                                lang.pick("Проверить", "Check now"),
                                !upd.checking,
                            ) {
                                self.updater.check_now();
                            }
                            if let Some(ref info) = upd.info {
                                if info.is_newer {
                                    if primary_pill_btn(
                                        ui,
                                        lang.pick("Открыть релиз", "Open release"),
                                        true,
                                    ) {
                                        open_url(&info.release_url);
                                    }
                                    let skipped = info.latest_tag == skipped_tag;
                                    if !skipped
                                        && ghost_btn(
                                            ui,
                                            lang.pick("Скрыть", "Skip"),
                                            true,
                                        )
                                    {
                                        skip_tag_to_save = Some(info.latest_tag.clone());
                                    }
                                }
                            }
                        });
                    });
                });

            if upd_setting_changed || skip_tag_to_save.is_some() {
                if let Ok(mut data) = self.state.data.lock() {
                    if upd_setting_changed {
                        data.settings.check_updates = check_upd;
                    }
                    if let Some(tag) = skip_tag_to_save {
                        data.settings.skipped_update_tag = tag;
                    }
                }
                self.state.save_now();
            }

            ui.add_space(14.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);

                if mono_button(ui, lang.pick("Открыть папку данных", "Open data folder")).clicked() {
                    let dir = TrackerData::data_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("explorer").arg(dir).spawn();
                }

                if mono_button(ui, lang.pick("Экспорт в CSV", "Export CSV")).clicked() {
                    let res = self.state.data.lock().ok().map(|data| data.export_csv());
                    if let Some(res) = res {
                        match res {
                            Ok(p) => self.show_toast(format!(
                                "{}: {}",
                                lang.pick("Экспортировано", "Exported"),
                                p.file_name().unwrap_or_default().to_string_lossy()
                            )),
                            Err(e) => self.show_toast(format!(
                                "{}: {}",
                                lang.pick("Ошибка экспорта", "Export error"),
                                e
                            )),
                        }
                    }
                }

                if mono_button(ui, lang.pick("Сохранить сейчас", "Save now")).clicked() {
                    self.state.save_now();
                    self.show_toast(lang.pick("Данные сохранены на диск", "Data saved to disk"));
                }
            });

            ui.add_space(10.0);
            ui.add(
                egui::Label::new(
                    RichText::new(format!(
                        "monotrack v{} · {}: {}",
                        env!("CARGO_PKG_VERSION"),
                        lang.pick(
                            "Хоткеи: 1–5 вкладки · Esc свернуть в трей · База",
                            "Hotkeys: 1–5 tabs · Esc minimize to tray · DB",
                        ),
                        TrackerData::data_file().display()
                    ))
                    .font(FontId::new(11.0, FontFamily::Monospace))
                    .color(TEXT_MUTED),
                )
                .wrap(),
            );
        });
    }
}

fn header_icon_btn(ui: &mut egui::Ui, label: &str, tooltip: &str) -> egui::Response {
    let btn = egui::Button::new(
        RichText::new(label)
            .font(FontId::new(12.5, FontFamily::Monospace))
            .color(TEXT_SECONDARY),
    )
    .fill(Color32::TRANSPARENT)
    .stroke(Stroke::NONE)
    .rounding(Rounding::same(6.0))
    .min_size(Vec2::new(24.0, 24.0));
    ui.add(btn).on_hover_text(tooltip)
}

fn primary_pill_btn(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let btn = egui::Button::new(
        RichText::new(text)
            .font(FontId::new(11.5, FontFamily::Proportional))
            .color(if enabled { BG_CANVAS } else { TEXT_MUTED })
            .strong(),
    )
    .fill(if enabled { TEXT_PRIMARY } else { BG_SURFACE })
    .stroke(Stroke::new(
        1.0_f32,
        if enabled { TEXT_PRIMARY } else { BORDER_SUBTLE },
    ))
    .rounding(Rounding::same(7.0))
    .min_size(Vec2::new(0.0, 25.0));
    ui.add_enabled(enabled, btn).clicked()
}

fn ghost_btn(ui: &mut egui::Ui, text: &str, enabled: bool) -> bool {
    let btn = egui::Button::new(
        RichText::new(text)
            .font(FontId::new(11.5, FontFamily::Proportional))
            .color(if enabled { TEXT_PRIMARY } else { TEXT_MUTED }),
    )
    .fill(BG_CARD)
    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
    .rounding(Rounding::same(6.0))
    .min_size(Vec2::new(0.0, 25.0));
    ui.add_enabled(enabled, btn).clicked()
}

/// Renders a single-line label that shrinks to its natural text width and cleanly ellipsizes at `max_width`.
fn truncated_label(
    ui: &mut egui::Ui,
    text: &str,
    font_id: FontId,
    color: Color32,
    max_width: f32,
    sense: Sense,
) -> egui::Response {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat {
            font_id,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_width.max(24.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.add(egui::Label::new(job).sense(sense))
}

fn small_pill_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let fill = if active {
        Color32::from_rgb(245, 245, 248)
    } else {
        BG_SURFACE
    };
    let text_col = if active { BG_CANVAS } else { TEXT_SECONDARY };
    let btn = egui::Button::new(RichText::new(label).size(11.5).color(text_col))
        .fill(fill)
        .stroke(if active {
            Stroke::NONE
        } else {
            Stroke::new(1.0_f32, BORDER_SUBTLE)
        })
        .rounding(Rounding::same(6.0))
        .min_size(Vec2::new(0.0, 24.0));
    ui.add(btn)
}

fn mono_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.0).color(TEXT_PRIMARY))
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(7.0))
        .min_size(Vec2::new(0.0, 30.0));
    ui.add(btn)
}

fn glass_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    let outer_w = ui.available_width();
    let inner_w = (outer_w - 34.0).max(100.0);
    Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(16.0, 14.0))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            ui.vertical(|ui| {
                add_contents(ui);
            });
        });
}

fn kpi_card(ui: &mut egui::Ui, width: f32, title: &str, value: &str, sub: &str) {
    let inner_w = (width - 30.0).max(80.0);
    let val_size = if value.chars().count() > 11 { 16.5 } else { 18.0 };
    Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(14.0, 12.0))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            ui.set_min_height(60.0);
            ui.vertical(|ui| {
                truncated_label(
                    ui,
                    title,
                    FontId::new(10.0, FontFamily::Proportional),
                    TEXT_MUTED,
                    inner_w,
                    Sense::hover(),
                );
                ui.add_space(4.0);
                let val_resp = truncated_label(
                    ui,
                    value,
                    FontId::new(val_size, FontFamily::Monospace),
                    TEXT_PRIMARY,
                    inner_w,
                    Sense::hover(),
                );
                if value.chars().count() > 10 {
                    val_resp.on_hover_text(value);
                }
                ui.add_space(2.0);
                let sub_resp = truncated_label(
                    ui,
                    sub,
                    FontId::new(11.0, FontFamily::Proportional),
                    TEXT_SECONDARY,
                    inner_w,
                    Sense::hover(),
                );
                if sub.chars().count() > 16 {
                    sub_resp.on_hover_text(sub);
                }
            });
        });
}

fn render_sparkline(ui: &mut egui::Ui, vals: &[u64; 7], lang: Lang) {
    let max_v = vals.iter().copied().max().unwrap_or(1).max(1);
    let w = 44.0;
    let h = 16.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let gap = 2.0;
    let bw = (w - gap * 6.0) / 7.0;
    for (i, &v) in vals.iter().enumerate() {
        let x = rect.left() + i as f32 * (bw + gap);
        let frac = (v as f32 / max_v as f32).clamp(0.0, 1.0);
        let bh = if v > 0 { (frac * h).max(2.5) } else { 1.5 };
        let col = if v == 0 {
            BAR_EMPTY
        } else if i == 6 {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        let r = Rect::from_min_max(
            egui::pos2(x, rect.bottom() - bh),
            egui::pos2(x + bw, rect.bottom()),
        );
        ui.painter().rect_filled(r, Rounding::same(1.0), col);
    }
    resp.on_hover_text(lang.pick("Активность за последние 7 дней", "Activity over last 7 days"));
}

fn render_hourly_chart(
    ui: &mut egui::Ui,
    hours: &[u64; 24],
    top_apps: Option<&[String; 24]>,
    height: f32,
    lang: Lang,
) {
    let avail_w = ui.available_width();
    let max_val = hours.iter().copied().max().unwrap_or(1).max(60);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, height + 18.0), Sense::hover());

    let gap = 4.0;
    let bar_w = ((avail_w - gap * 23.0) / 24.0).max(4.0);

    for h in 0..24 {
        let secs = hours[h];
        let x = rect.left() + h as f32 * (bar_w + gap);
        let col_rect = Rect::from_min_size(egui::pos2(x, rect.top()), Vec2::new(bar_w, height));
        let resp = ui.interact(
            col_rect,
            egui::Id::new(("hr_bar", h, height as i32)),
            Sense::hover(),
        );

        ui.painter()
            .rect_filled(col_rect, Rounding::same(3.0), BAR_EMPTY);

        if secs > 0 {
            let frac = (secs as f32 / max_val as f32).clamp(0.0, 1.0);
            let fill_h = (frac * height).max(4.0);
            let val_rect = Rect::from_min_max(
                egui::pos2(x, rect.top() + height - fill_h),
                egui::pos2(x + bar_w, rect.top() + height),
            );
            let shade = (115.0 + frac * 135.0) as u8;
            let col = if resp.hovered() {
                TEXT_PRIMARY
            } else {
                Color32::from_rgb(shade, shade, shade.saturating_add(4))
            };
            ui.painter()
                .rect_filled(val_rect, Rounding::same(3.0), col);
        }

        if h % 3 == 0 || h == 23 {
            ui.painter().text(
                egui::pos2(x + bar_w * 0.5, rect.top() + height + 10.0),
                egui::Align2::CENTER_CENTER,
                format!("{:02}", h),
                FontId::new(10.0, FontFamily::Monospace),
                TEXT_MUTED,
            );
        }

        let tip = if let Some(apps) = top_apps {
            if !apps[h].is_empty() && secs > 0 {
                format!(
                    "{:02}:00–{:02}:59\n{} · {}",
                    h,
                    h,
                    format_duration_precise(secs, lang),
                    localize_app_name("", &apps[h], lang)
                )
            } else {
                format!("{:02}:00–{:02}:59\n{}", h, h, format_duration_precise(secs, lang))
            }
        } else {
            format!("{:02}:00–{:02}:59\n{}", h, h, format_duration_precise(secs, lang))
        };
        resp.on_hover_text(tip);
    }
}

fn category_totals(
    day: &DayStats,
    overrides: &BTreeMap<String, Category>,
    ignored: &BTreeSet<String>,
) -> Vec<(Category, u64)> {
    let mut map: BTreeMap<Category, u64> = BTreeMap::new();
    for (exe, app) in &day.apps {
        if ignored.contains(exe) {
            continue;
        }
        let cat = classify_app(exe, overrides);
        *map.entry(cat).or_insert(0) += app.seconds;
    }
    let mut vec: Vec<(Category, u64)> = map.into_iter().filter(|(_, s)| *s > 0).collect();
    vec.sort_by(|a, b| b.1.cmp(&a.1));
    vec
}

fn render_category_bar(ui: &mut egui::Ui, cats: &[(Category, u64)], total: u64, lang: Lang) {
    let avail_w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, 10.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, Rounding::same(5.0), BAR_EMPTY);

    let sum_cats: u64 = cats.iter().map(|(_, s)| *s).sum::<u64>().max(1);
    let mut x = rect.left();
    for (idx, (cat, secs)) in cats.iter().enumerate() {
        let w = (*secs as f32 / sum_cats as f32) * avail_w;
        if w < 1.5 {
            continue;
        }
        let seg = Rect::from_min_size(
            egui::pos2(x, rect.top()),
            Vec2::new((w - 1.5).max(1.0), 10.0),
        );
        let [r, g, b] = cat.shade();
        let rad = if idx == 0 {
            Rounding {
                nw: 5.0,
                sw: 5.0,
                ne: 2.0,
                se: 2.0,
            }
        } else if idx + 1 == cats.len() {
            Rounding {
                nw: 2.0,
                sw: 2.0,
                ne: 5.0,
                se: 5.0,
            }
        } else {
            Rounding::same(2.0)
        };
        ui.painter().rect_filled(seg, rad, Color32::from_rgb(r, g, b));
        x += w;
    }

    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(14.0, 4.0);
        for (cat, secs) in cats {
            let [r, g, b] = cat.shade();
            let pct = (*secs as f64 / total.max(1) as f64 * 100.0).round() as u32;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let (dot, _) = ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                ui.painter()
                    .circle_filled(dot.center(), 3.5, Color32::from_rgb(r, g, b));
                ui.label(RichText::new(cat.label(lang)).size(11.5).color(TEXT_PRIMARY));
                ui.label(
                    RichText::new(format!("{} ({}%)", format_duration(*secs, lang), pct))
                        .font(FontId::new(11.0, FontFamily::Monospace))
                        .color(TEXT_MUTED),
                );
            });
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_day_apps_list(
    ui: &mut egui::Ui,
    day: &DayStats,
    overrides: &BTreeMap<String, Category>,
    ignored: &BTreeSet<String>,
    live_exe: Option<&str>,
    expanded_app: &mut Option<String>,
    cat_change: &mut Option<(String, Category)>,
    ignore_exe: &mut Option<String>,
    lang: Lang,
) {
    let mut apps: Vec<(&String, &crate::model::AppEntry)> = day
        .apps
        .iter()
        .filter(|(exe, a)| !ignored.contains(*exe) && a.seconds > 0)
        .collect();
    apps.sort_by(|a, b| b.1.seconds.cmp(&a.1.seconds));

    if apps.is_empty() {
        ui.label(
            RichText::new(lang.pick(
                "Пока нет записанной активности за этот день.",
                "No activity recorded for this day yet.",
            ))
            .size(12.5)
            .color(TEXT_MUTED),
        );
        return;
    }

    let max_secs = apps.first().map(|(_, a)| a.seconds).unwrap_or(1).max(1);
    let total: u64 = apps.iter().map(|(_, a)| a.seconds).sum::<u64>().max(1);

    for (idx, (exe, app)) in apps.iter().enumerate() {
        let cat = classify_app(exe, overrides);
        let pct = (app.seconds as f64 / total as f64 * 100.0).round() as u32;
        let has_subs = !app.sub_activities.is_empty();
        let is_expanded = expanded_app.as_deref() == Some(exe.as_str());
        let is_live = live_exe == Some(exe.as_str());
        let app_name = localize_app_name(exe, &app.display_name, lang);

        Frame::none()
            .fill(if is_expanded {
                BG_SURFACE
            } else {
                Color32::TRANSPARENT
            })
            .rounding(Rounding::same(7.0))
            .inner_margin(Margin::symmetric(8.0, 6.0))
            .show(ui, |ui| {
                let row_w = ui.available_width();
                let max_name_w = (row_w - 255.0).max(100.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{:02}", idx + 1))
                            .font(FontId::new(11.0, FontFamily::Monospace))
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(4.0);

                    if is_live {
                        let (d, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                        ui.painter().circle_filled(d.center(), 3.0, TEXT_PRIMARY);
                    }

                    let arrow = if has_subs {
                        if is_expanded { "v " } else { "> " }
                    } else {
                        ""
                    };
                    let display_title = format!("{}{}", arrow, app_name);
                    let mut name_resp = truncated_label(
                        ui,
                        &display_title,
                        FontId::new(13.0, FontFamily::Proportional),
                        TEXT_PRIMARY,
                        max_name_w,
                        if has_subs { Sense::click() } else { Sense::hover() },
                    );
                    if has_subs {
                        name_resp = name_resp.on_hover_cursor(CursorIcon::PointingHand);
                    }
                    let name_tip = if has_subs {
                        format!(
                            "{}\n{}: {}\n{}",
                            app_name,
                            lang.pick("Процесс", "Process"),
                            exe,
                            lang.pick("Клик — раскрыть сайты", "Click to expand sites")
                        )
                    } else {
                        format!("{}\n{}: {}", app_name, lang.pick("Процесс", "Process"), exe)
                    };
                    name_resp = name_resp.on_hover_text(name_tip);
                    if has_subs && name_resp.clicked() {
                        if is_expanded {
                            *expanded_app = None;
                        } else {
                            *expanded_app = Some((*exe).clone());
                        }
                    }

                    // Inline clickable category badge
                    let popup_id = ui.make_persistent_id(("cat_pop_day", exe));
                    let cat_btn = ui
                        .add(
                            egui::Button::new(
                                RichText::new(cat.label(lang)).size(10.0).color(TEXT_SECONDARY),
                            )
                            .fill(BG_SURFACE)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .rounding(Rounding::same(4.0))
                            .min_size(Vec2::new(0.0, 18.0)),
                        )
                        .on_hover_text(lang.pick("Сменить категорию", "Change category"));
                    if cat_btn.clicked() {
                        ui.memory_mut(|m| m.toggle_popup(popup_id));
                    }
                    egui::popup_below_widget(
                        ui,
                        popup_id,
                        &cat_btn,
                        egui::PopupCloseBehavior::CloseOnClick,
                        |ui| {
                            ui.set_min_width(110.0);
                            for c in Category::ALL {
                                if ui.selectable_label(cat == c, c.label(lang)).clicked() {
                                    *cat_change = Some(((*exe).clone(), c));
                                }
                            }
                        },
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let hide_btn = ui
                            .add(
                                egui::Button::new(
                                    RichText::new("×").size(12.0).color(TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE)
                                .min_size(Vec2::new(20.0, 20.0)),
                            )
                            .on_hover_text(lang.pick("Скрыть из статистики", "Hide from stats"));
                        if hide_btn.clicked() {
                            *ignore_exe = Some((*exe).clone());
                        }

                        ui.label(
                            RichText::new(format!("{:>3}%", pct))
                                .font(FontId::new(11.0, FontFamily::Monospace))
                                .color(TEXT_MUTED),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format_duration_precise(app.seconds, lang))
                                .font(FontId::new(12.5, FontFamily::Monospace))
                                .color(TEXT_PRIMARY),
                        );
                    });
                });

                ui.add_space(4.0);
                let avail = ui.available_width();
                let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(avail, 4.0), Sense::hover());
                ui.painter()
                    .rect_filled(bar_rect, Rounding::same(2.0), BAR_EMPTY);
                let frac = (app.seconds as f32 / max_secs as f32).clamp(0.015, 1.0);
                let fill_rect = Rect::from_min_size(bar_rect.min, Vec2::new(avail * frac, 4.0));
                let [r, g, b] = cat.shade();
                ui.painter()
                    .rect_filled(fill_rect, Rounding::same(2.0), Color32::from_rgb(r, g, b));

                if is_expanded && has_subs {
                    ui.add_space(8.0);
                    let sub_max_w = (avail - 110.0).max(100.0);
                    let mut subs: Vec<(&String, &u64)> = app.sub_activities.iter().collect();
                    subs.sort_by(|a, b| b.1.cmp(a.1));
                    for (sub_name, &sub_secs) in subs.into_iter().take(8) {
                        let sub_disp = localize_sub_name(sub_name, lang);
                        ui.horizontal(|ui| {
                            ui.add_space(22.0);
                            truncated_label(
                                ui,
                                &sub_disp,
                                FontId::new(11.5, FontFamily::Proportional),
                                TEXT_SECONDARY,
                                sub_max_w,
                                Sense::hover(),
                            )
                            .on_hover_text(&sub_disp);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format_duration_precise(sub_secs, lang))
                                        .font(FontId::new(11.0, FontFamily::Monospace))
                                        .color(TEXT_MUTED),
                                );
                            });
                        });
                    }
                }
            });
    }
}

fn render_heatmap(ui: &mut egui::Ui, data: &TrackerData, lang: Lang) {
    let today = Local::now().date_naive();
    let weeks = 16usize;
    let weekday_from_mon = today.weekday().num_days_from_monday() as i64;
    let current_monday = today - chrono::Duration::days(weekday_from_mon);
    let start_monday = current_monday - chrono::Duration::days(((weeks - 1) * 7) as i64);

    let max_secs = data
        .days
        .values()
        .map(|d| d.visible_total_seconds(&data.settings.ignored_apps))
        .max()
        .unwrap_or(3600)
        .max(1800);

    let cell = 15.0;
    let gap = 4.0;
    let label_w = 28.0;
    let total_w = label_w + weeks as f32 * (cell + gap);
    let total_h = 7.0 * (cell + gap);

    let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w, total_h), Sense::hover());

    let day_labels = match lang {
        Lang::Ru => ["Пн", "", "Ср", "", "Пт", "", "Вс"],
        Lang::En => ["Mon", "", "Wed", "", "Fri", "", "Sun"],
    };
    for row in 0..7 {
        if !day_labels[row].is_empty() {
            ui.painter().text(
                egui::pos2(
                    rect.left(),
                    rect.top() + row as f32 * (cell + gap) + cell * 0.5,
                ),
                egui::Align2::LEFT_CENTER,
                day_labels[row],
                FontId::new(10.0, FontFamily::Monospace),
                TEXT_MUTED,
            );
        }
    }

    for w in 0..weeks {
        for d in 0..7 {
            let date = start_monday + chrono::Duration::days((w * 7 + d) as i64);
            let x = rect.left() + label_w + w as f32 * (cell + gap);
            let y = rect.top() + d as f32 * (cell + gap);
            let cell_rect = Rect::from_min_size(egui::pos2(x, y), Vec2::splat(cell));

            if date > today {
                ui.painter().rect_filled(
                    cell_rect,
                    Rounding::same(3.0),
                    Color32::from_rgb(16, 16, 19),
                );
                continue;
            }

            let key = date.format("%Y-%m-%d").to_string();
            let secs = data
                .days
                .get(&key)
                .map(|x| x.visible_total_seconds(&data.settings.ignored_apps))
                .unwrap_or(0);
            let frac = (secs as f32 / max_secs as f32).clamp(0.0, 1.0);

            let col = if secs < 60 {
                BAR_EMPTY
            } else if frac < 0.25 {
                Color32::from_rgb(65, 65, 72)
            } else if frac < 0.5 {
                Color32::from_rgb(115, 115, 124)
            } else if frac < 0.75 {
                Color32::from_rgb(180, 180, 188)
            } else {
                TEXT_PRIMARY
            };

            let resp = ui.interact(cell_rect, egui::Id::new(("hm", w, d)), Sense::hover());
            ui.painter().rect_filled(cell_rect, Rounding::same(3.0), col);
            if date == today {
                ui.painter().rect_stroke(
                    cell_rect,
                    Rounding::same(3.0),
                    Stroke::new(1.0_f32, TEXT_PRIMARY),
                );
            }

            let top_app = data
                .days
                .get(&key)
                .and_then(|ds| {
                    ds.apps
                        .iter()
                        .filter(|(e, _)| !data.settings.ignored_apps.contains(*e))
                        .max_by_key(|(_, a)| a.seconds)
                })
                .map(|(e, a)| {
                    format!(
                        "\n{}: {}",
                        lang.pick("Топ", "Top"),
                        localize_app_name(e, &a.display_name, lang)
                    )
                })
                .unwrap_or_default();
            resp.on_hover_text(format!("{}\n{}{}", key, format_duration(secs, lang), top_app));
        }
    }
}

fn weekday_short(d: NaiveDate, lang: Lang) -> &'static str {
    match lang {
        Lang::Ru => match d.weekday() {
            chrono::Weekday::Mon => "Пн",
            chrono::Weekday::Tue => "Вт",
            chrono::Weekday::Wed => "Ср",
            chrono::Weekday::Thu => "Чт",
            chrono::Weekday::Fri => "Пт",
            chrono::Weekday::Sat => "Сб",
            chrono::Weekday::Sun => "Вс",
        },
        Lang::En => match d.weekday() {
            chrono::Weekday::Mon => "Mon",
            chrono::Weekday::Tue => "Tue",
            chrono::Weekday::Wed => "Wed",
            chrono::Weekday::Thu => "Thu",
            chrono::Weekday::Fri => "Fri",
            chrono::Weekday::Sat => "Sat",
            chrono::Weekday::Sun => "Sun",
        },
    }
}
