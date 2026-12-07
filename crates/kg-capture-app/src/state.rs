use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ipc_channel::ipc::IpcReceiver;
use kg_capture_protocol::{HookEvent, HostCommand, LyricTimeline, PlaybackPosition};
use nsh_core::element::desktop::quit;
use nsh_core::file_dialog::{FileFilter, OpenDialog};
use nsh_core::prelude::*;

use crate::connection::Session;
use crate::lyrics_process::{
    AsyncQueue, LyricsAppearanceSnapshot, LyricsWindowCommand, LyricsWindowEvent,
    LyricsWindowProcess, SerializedAlignment,
};
use crate::settings::{self, AlignmentSetting, FontSetting, LyricsSettings, Settings};
use crate::system_fonts;

pub const DEFAULT_BACKGROUND_HEX: &str = "#292B2F";
pub const DEFAULT_TEXT_HEX: &str = "#F5F5F5";
pub const DEFAULT_HIGHLIGHT_HEX: &str = "#FFD54F";

pub const SYSTEM_FONT_VALUE: &str = "__system__";

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Streaming,
    Failed,
}

impl ConnectionState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "未连接",
            Self::Connecting => "连接中",
            Self::Connected => "已连接",
            Self::Streaming => "歌词同步中",
            Self::Failed => "错误",
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum LyricsFont {
    System,
    Named {
        family_name: SharedString,
        display_name: SharedString,
    },
}

impl LyricsFont {
    pub fn select_value(&self) -> SharedString {
        match self {
            Self::System => SharedString::from(SYSTEM_FONT_VALUE),
            Self::Named { family_name, .. } => family_name.clone(),
        }
    }

    pub fn display_name(&self) -> SharedString {
        match self {
            Self::System => SharedString::from("系统默认"),
            Self::Named { display_name, .. } => display_name.clone(),
        }
    }

    pub fn font_family_css(&self) -> SharedString {
        match self {
            Self::System => SharedString::from("system-ui"),
            Self::Named { family_name, .. } => family_name.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum LyricsAlignment {
    Left,
    Center,
    Right,
}

impl LyricsAlignment {
    pub const ALL: [Self; 3] = [Self::Left, Self::Center, Self::Right];

    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "左对齐",
            Self::Center => "居中",
            Self::Right => "右对齐",
        }
    }
}

impl From<AlignmentSetting> for LyricsAlignment {
    fn from(value: AlignmentSetting) -> Self {
        match value {
            AlignmentSetting::Left => Self::Left,
            AlignmentSetting::Center => Self::Center,
            AlignmentSetting::Right => Self::Right,
        }
    }
}

impl From<LyricsAlignment> for AlignmentSetting {
    fn from(value: LyricsAlignment) -> Self {
        match value {
            LyricsAlignment::Left => Self::Left,
            LyricsAlignment::Center => Self::Center,
            LyricsAlignment::Right => Self::Right,
        }
    }
}

impl From<SerializedAlignment> for LyricsAlignment {
    fn from(value: SerializedAlignment) -> Self {
        match value {
            SerializedAlignment::Left => Self::Left,
            SerializedAlignment::Center => Self::Center,
            SerializedAlignment::Right => Self::Right,
        }
    }
}

impl From<LyricsAlignment> for SerializedAlignment {
    fn from(value: LyricsAlignment) -> Self {
        match value {
            LyricsAlignment::Left => Self::Left,
            LyricsAlignment::Center => Self::Center,
            LyricsAlignment::Right => Self::Right,
        }
    }
}

#[derive(Clone, Copy)]
pub struct LyricsViewState {
    pub background: Signal<Rgba>,
    pub text: Signal<Rgba>,
    pub highlight: Signal<Rgba>,
    pub font_family: Signal<SharedString>,
    pub alignment: Signal<LyricsAlignment>,
    pub active_font_size: Signal<f32>,
    pub candidate_font_size: Signal<f32>,
    pub show_previous_line: Signal<bool>,
    pub candidate_line_count: Signal<usize>,
    pub timeline: Signal<Option<LyricTimeline>>,
    pub playback: Signal<Option<PlaybackPosition>>,
}

impl LyricsViewState {
    pub fn new() -> Self {
        Self {
            background: signal(parse_hex_color(DEFAULT_BACKGROUND_HEX).expect("valid default")),
            text: signal(parse_hex_color(DEFAULT_TEXT_HEX).expect("valid default")),
            highlight: signal(parse_hex_color(DEFAULT_HIGHLIGHT_HEX).expect("valid default")),
            font_family: signal(SharedString::from("system-ui")),
            alignment: signal(LyricsAlignment::Center),
            active_font_size: signal(38.0),
            candidate_font_size: signal(24.0),
            show_previous_line: signal(true),
            candidate_line_count: signal(3),
            timeline: signal(None),
            playback: signal(None),
        }
    }

    pub fn apply_appearance(self, snapshot: LyricsAppearanceSnapshot) {
        self.background
            .set(rgba_from_array(snapshot.background_rgba));
        self.text.set(rgba_from_array(snapshot.text_rgba));
        self.highlight.set(rgba_from_array(snapshot.highlight_rgba));
        self.font_family
            .set(SharedString::from(snapshot.font_family));
        self.alignment.set(snapshot.alignment.into());
        self.active_font_size
            .set(snapshot.active_font_size.clamp(20.0, 96.0));
        self.candidate_font_size
            .set(snapshot.candidate_font_size.clamp(12.0, 72.0));
        self.show_previous_line.set(snapshot.show_previous_line);
        self.candidate_line_count
            .set(snapshot.candidate_line_count.min(10));
    }
}

#[derive(Clone, Copy)]
pub struct AppState {
    pub connection: Signal<ConnectionState>,
    pub detail: Signal<String>,
    pub executable_path: Signal<String>,
    pub lyrics_window_open: Signal<bool>,
    pub lyrics_window_launching: Signal<bool>,
    pub lyrics_window_pid: Signal<Option<u32>>,
    pub lyrics_process: Stored<Option<LyricsWindowProcess>>,
    pub lyrics_generation: Signal<u64>,
    pub session: Stored<Option<Session>>,
    pub event_generation: Signal<u64>,
    pub timeline: Signal<Option<LyricTimeline>>,
    pub playback: Signal<Option<PlaybackPosition>>,
    pub available_fonts: Stored<Vec<LyricsFont>>,
    pub background_input: Signal<String>,
    pub background: Signal<Rgba>,
    pub text_input: Signal<String>,
    pub text: Signal<Rgba>,
    pub highlight_input: Signal<String>,
    pub highlight: Signal<Rgba>,
    pub font: Signal<LyricsFont>,
    pub font_setting: Stored<FontSetting>,
    pub alignment: Signal<LyricsAlignment>,
    pub active_font_size: Signal<f32>,
    pub candidate_font_size: Signal<f32>,
    pub show_previous_line: Signal<bool>,
    pub candidate_line_count: Signal<usize>,
    pub settings_save_enabled: Stored<bool>,
}

impl AppState {
    pub fn load_from_disk() -> Self {
        let available_fonts = available_lyrics_fonts();
        let (saved_settings, settings_save_enabled, settings_warning) = match settings::load() {
            Ok(Some(saved_settings)) => (saved_settings, true, None),
            Ok(None) => (Settings::default(), true, None),
            Err(error) => {
                tracing::warn!(%error, "failed to load settings");
                (Settings::default(), false, Some(error.to_string()))
            }
        };
        Self::from_parts(
            saved_settings,
            available_fonts,
            settings_save_enabled,
            settings_warning,
        )
    }

    pub fn from_parts(
        saved_settings: Settings,
        available_fonts: Vec<LyricsFont>,
        settings_save_enabled: bool,
        settings_warning: Option<String>,
    ) -> Self {
        let default_background = parse_hex_color(DEFAULT_BACKGROUND_HEX).expect("valid default");
        let default_text = parse_hex_color(DEFAULT_TEXT_HEX).expect("valid default");
        let default_highlight = parse_hex_color(DEFAULT_HIGHLIGHT_HEX).expect("valid default");

        let (background_input, background) = validated_color(
            saved_settings.lyrics.background,
            DEFAULT_BACKGROUND_HEX.into(),
            default_background,
        );
        let (text_input, text) = validated_color(
            saved_settings.lyrics.text,
            DEFAULT_TEXT_HEX.into(),
            default_text,
        );
        let (highlight_input, highlight) = validated_color(
            saved_settings.lyrics.highlight,
            DEFAULT_HIGHLIGHT_HEX.into(),
            default_highlight,
        );

        let font = resolve_font(&saved_settings.lyrics.font, &available_fonts);
        let detail = settings_warning
            .unwrap_or_else(|| "选择 WeSing.exe；程序将以子进程方式启动并读取歌词。".into());

        Self {
            connection: signal(ConnectionState::Disconnected),
            detail: signal(detail),
            executable_path: signal(saved_settings.executable_path),
            lyrics_window_open: signal(false),
            lyrics_window_launching: signal(false),
            lyrics_window_pid: signal(None),
            lyrics_process: stored(None),
            lyrics_generation: signal(0),
            session: stored(None),
            event_generation: signal(0),
            timeline: signal(None),
            playback: signal(None),
            available_fonts: stored(available_fonts),
            background_input: signal(background_input),
            background: signal(background),
            text_input: signal(text_input),
            text: signal(text),
            highlight_input: signal(highlight_input),
            highlight: signal(highlight),
            font: signal(font),
            font_setting: stored(saved_settings.lyrics.font),
            alignment: signal(saved_settings.lyrics.alignment.into()),
            active_font_size: signal(saved_settings.lyrics.active_font_size.clamp(20.0, 96.0)),
            candidate_font_size: signal(
                saved_settings.lyrics.candidate_font_size.clamp(12.0, 72.0),
            ),
            show_previous_line: signal(saved_settings.lyrics.show_previous_line),
            candidate_line_count: signal(saved_settings.lyrics.candidate_line_count.min(10)),
            settings_save_enabled: stored(settings_save_enabled),
        }
    }

    pub fn appearance_snapshot(self) -> LyricsAppearanceSnapshot {
        LyricsAppearanceSnapshot {
            background_rgba: rgba_to_array(self.background.get()),
            text_rgba: rgba_to_array(self.text.get()),
            highlight_rgba: rgba_to_array(self.highlight.get()),
            font_family: self.font.get().font_family_css().to_string(),
            alignment: self.alignment.get().into(),
            active_font_size: self.active_font_size.get(),
            candidate_font_size: self.candidate_font_size.get(),
            show_previous_line: self.show_previous_line.get(),
            candidate_line_count: self.candidate_line_count.get(),
        }
    }

    pub fn appearance_snapshot_untracked(self) -> LyricsAppearanceSnapshot {
        untracked(move || self.appearance_snapshot())
    }

    pub fn can_launch(self) -> bool {
        matches!(
            self.connection.get(),
            ConnectionState::Disconnected | ConnectionState::Failed
        ) && !self.executable_path.with(|path| path.trim().is_empty())
    }

    pub fn can_disconnect(self) -> bool {
        matches!(
            self.connection.get(),
            ConnectionState::Connected | ConnectionState::Streaming
        )
    }

    pub fn colors_valid(self) -> bool {
        self.background_input
            .with(|value| parse_hex_color(value).is_some())
            && self
                .text_input
                .with(|value| parse_hex_color(value).is_some())
            && self
                .highlight_input
                .with(|value| parse_hex_color(value).is_some())
    }

    pub fn snapshot_settings(self) -> Settings {
        Settings {
            executable_path: self.executable_path.get_untracked(),
            lyrics: LyricsSettings {
                background: self.background_input.get_untracked(),
                text: self.text_input.get_untracked(),
                highlight: self.highlight_input.get_untracked(),
                font: self.font_setting.with(|setting| setting.clone()),
                alignment: self.alignment.get_untracked().into(),
                active_font_size: self.active_font_size.get_untracked(),
                candidate_font_size: self.candidate_font_size.get_untracked(),
                show_previous_line: self.show_previous_line.get_untracked(),
                candidate_line_count: self.candidate_line_count.get_untracked(),
            },
            ..Settings::default()
        }
    }

    pub fn save_settings(self) {
        if !self.settings_save_enabled.with(|enabled| *enabled) {
            return;
        }
        let value = self.snapshot_settings();
        if let Err(error) = settings::save(&value) {
            tracing::warn!(%error, "failed to save settings");
            self.detail.set(error.to_string());
        }
    }

    pub fn open_lyrics_window_process(self) {
        if self.lyrics_window_launching.get_untracked()
            || self.lyrics_process.with(|process| process.is_some())
        {
            return;
        }
        self.lyrics_window_launching.set(true);
        let generation = self.next_lyrics_generation();
        spawn(async move {
            let result = blocking(LyricsWindowProcess::spawn)
                .await
                .map_err(|error| format!("启动歌词窗口进程任务异常: {error}"))
                .and_then(|res| res);
            self.lyrics_window_launching.set(false);
            if self.lyrics_generation.get_untracked() != generation {
                if let Ok(process) = result {
                    process.shutdown();
                }
                return;
            }
            match result {
                Ok(mut process) => {
                    let pid = process.process_id;
                    let receiver = process.take_event_receiver();
                    let _ = process.send(LyricsWindowCommand::SyncAppearance(
                        self.appearance_snapshot_untracked(),
                    ));
                    let _ = process.send(LyricsWindowCommand::SetTimeline(
                        self.timeline.get_untracked(),
                    ));
                    let _ = process.send(LyricsWindowCommand::SetPlayback(
                        self.playback.get_untracked(),
                    ));
                    self.lyrics_process.replace(Some(process));
                    self.lyrics_window_open.set(true);
                    self.lyrics_window_pid.set(Some(pid));
                    if let Some(receiver) = receiver {
                        self.watch_lyrics_window_events(receiver, generation);
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "failed to start lyrics window process");
                    self.lyrics_window_open.set(false);
                    self.lyrics_window_pid.set(None);
                    self.detail.set(format!("启动歌词窗口失败：{error}"));
                }
            }
        });
    }

    pub fn show_or_reopen_lyrics_window(self) {
        let sent = self.lyrics_process.with(|process| {
            process
                .as_ref()
                .map(|process| process.send(LyricsWindowCommand::Focus).is_ok())
        });
        match sent {
            Some(true) => {}
            Some(false) => {
                self.mark_lyrics_window_closed();
                self.open_lyrics_window_process();
            }
            None => self.open_lyrics_window_process(),
        }
    }

    pub fn send_lyrics_command(self, command: LyricsWindowCommand) {
        let failed = self.lyrics_process.with(|process| {
            process
                .as_ref()
                .is_some_and(|process| process.send(command).is_err())
        });
        if failed {
            self.mark_lyrics_window_closed();
        }
    }

    fn mark_lyrics_window_closed(self) {
        self.lyrics_process.replace(None);
        self.lyrics_window_open.set(false);
        self.lyrics_window_pid.set(None);
    }

    fn watch_lyrics_window_events(self, receiver: IpcReceiver<LyricsWindowEvent>, generation: u64) {
        let queue = Arc::new(AsyncQueue::<LyricsWindowEvent>::default());
        let producer = queue.clone();
        let spawn_result = std::thread::Builder::new()
            .name("kg-capture-lyrics-events".into())
            .spawn(move || {
                while let Ok(event) = receiver.recv() {
                    let closed = matches!(event, LyricsWindowEvent::Closed);
                    producer.push(event);
                    if closed {
                        break;
                    }
                }
                producer.close();
            });
        if let Err(error) = spawn_result {
            tracing::warn!(%error, "failed to start lyrics window event monitor");
            return;
        }

        spawn(async move {
            while let Some(event) = queue.next().await {
                if self.lyrics_generation.get_untracked() != generation {
                    return;
                }
                if matches!(event, LyricsWindowEvent::Closed) {
                    self.mark_lyrics_window_closed();
                    return;
                }
            }
            if self.lyrics_generation.get_untracked() == generation {
                self.mark_lyrics_window_closed();
            }
        });
    }

    pub fn browse_executable(self) {
        let mut dialog = OpenDialog::files()
            .title("Locate the WeSing executable")
            .filter(FileFilter::new("Windows executable", ["exe"]));
        let current = self.executable_path.get_untracked();
        if let Some(parent) = PathBuf::from(current.trim())
            .parent()
            .filter(|dir| dir.is_dir())
        {
            dialog = dialog.directory(parent.to_path_buf());
        }
        let picked = pick_paths(dialog);
        spawn(async move {
            match picked.await {
                Ok(Some(paths)) => {
                    if let Some(path) = paths.into_iter().next() {
                        self.executable_path
                            .set(path.to_string_lossy().into_owned());
                        self.detail.set("已选择目标程序，可以启动。".into());
                        self.save_settings();
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "file dialog failed");
                    self.detail.set(format!("打开文件选择器失败：{error}"));
                }
            }
        });
    }

    pub fn launch(self) {
        self.save_settings();
        self.connection.set(ConnectionState::Connecting);
        self.detail.set("正在启动 WeSing 并初始化歌词同步…".into());
        let executable = PathBuf::from(self.executable_path.get_untracked());
        let generation = self.next_event_generation();
        spawn(async move {
            let result = blocking(move || Session::connect(executable))
                .await
                .map_err(|error| format!("启动任务异常终止: {error}"))
                .and_then(|res| res);
            if self.event_generation.get_untracked() != generation {
                if let Ok(session) = result {
                    let _ = session.send(HostCommand::Shutdown);
                }
                return;
            }
            match result {
                Ok(session) => match session.send(HostCommand::StartCapture) {
                    Ok(()) => {
                        self.connection.set(ConnectionState::Connected);
                        self.detail.set(format!(
                            "已连接到进程 {}，正在初始化歌词同步…",
                            session.process_id
                        ));
                        let receiver = session.event_receiver.clone();
                        self.session.replace(Some(session));
                        self.start_event_loop(receiver, generation);
                    }
                    Err(error) => {
                        self.connection.set(ConnectionState::Failed);
                        self.detail.set(error);
                    }
                },
                Err(error) => {
                    self.connection.set(ConnectionState::Failed);
                    self.detail.set(error);
                }
            }
        });
    }

    pub fn disconnect(self) {
        self.next_event_generation();
        self.send_command(HostCommand::Shutdown);
        self.session.replace(None);
        self.connection.set(ConnectionState::Disconnected);
        self.detail.set("已断开连接。".into());
        self.timeline.set(None);
        self.playback.set(None);
    }

    pub fn prepare_shutdown(self) {
        self.save_settings();
        self.next_lyrics_generation();
        if let Some(process) = self.lyrics_process.replace(None) {
            process.shutdown();
        }
        self.lyrics_window_open.set(false);
        self.lyrics_window_pid.set(None);
        self.session.with(|session| {
            if let Some(session) = session.as_ref() {
                let _ = session.send(HostCommand::Shutdown);
            }
        });
    }

    pub fn shutdown_and_quit(self) {
        self.prepare_shutdown();
        quit();
    }

    pub fn set_background_input(self, input: String) {
        let valid = if let Some(color) = parse_hex_color(&input) {
            self.background.set(color);
            true
        } else {
            false
        };
        self.background_input.set(input);
        if valid {
            self.save_settings();
        }
    }

    pub fn set_background_color(self, color: Hsla, commit: bool) {
        let rgba = Rgba::from(color);
        self.background.set(rgba);
        self.background_input.set(format_hex_color(rgba));
        if commit {
            self.save_settings();
        }
    }

    pub fn set_text_input(self, input: String) {
        let valid = if let Some(color) = parse_hex_color(&input) {
            self.text.set(color);
            true
        } else {
            false
        };
        self.text_input.set(input);
        if valid {
            self.save_settings();
        }
    }

    pub fn set_text_color(self, color: Hsla, commit: bool) {
        let rgba = Rgba::from(color);
        self.text.set(rgba);
        self.text_input.set(format_hex_color(rgba));
        if commit {
            self.save_settings();
        }
    }

    pub fn set_highlight_input(self, input: String) {
        let valid = if let Some(color) = parse_hex_color(&input) {
            self.highlight.set(color);
            true
        } else {
            false
        };
        self.highlight_input.set(input);
        if valid {
            self.save_settings();
        }
    }

    pub fn set_highlight_color(self, color: Hsla, commit: bool) {
        let rgba = Rgba::from(color);
        self.highlight.set(rgba);
        self.highlight_input.set(format_hex_color(rgba));
        if commit {
            self.save_settings();
        }
    }

    pub fn set_font_by_value(self, value: &str) {
        let chosen = self.available_fonts.with(|fonts| {
            if value == SYSTEM_FONT_VALUE {
                LyricsFont::System
            } else {
                fonts
                    .iter()
                    .find(|font| font.select_value().as_ref() == value)
                    .cloned()
                    .unwrap_or(LyricsFont::System)
            }
        });
        let setting = match &chosen {
            LyricsFont::System => FontSetting::System,
            LyricsFont::Named { family_name, .. } => FontSetting::Named(family_name.to_string()),
        };
        self.font.set(chosen);
        self.font_setting.replace(setting);
        self.save_settings();
    }

    pub fn set_alignment(self, alignment: LyricsAlignment) {
        self.alignment.set(alignment);
        self.save_settings();
    }

    pub fn set_active_font_size(self, size: f32, commit: bool) {
        self.active_font_size.set(size.clamp(20.0, 96.0));
        if commit {
            self.save_settings();
        }
    }

    pub fn set_candidate_font_size(self, size: f32, commit: bool) {
        self.candidate_font_size.set(size.clamp(12.0, 72.0));
        if commit {
            self.save_settings();
        }
    }

    pub fn set_show_previous_line(self, show: bool) {
        self.show_previous_line.set(show);
        self.save_settings();
    }

    pub fn set_candidate_line_count(self, count: usize, commit: bool) {
        self.candidate_line_count.set(count.min(10));
        if commit {
            self.save_settings();
        }
    }

    pub fn handle_hook_event(self, event: HookEvent) {
        match event {
            HookEvent::CaptureStarted => {
                self.connection.set(ConnectionState::Streaming);
                self.detail
                    .set("歌词同步已就绪，正在等待 WeSing 加载歌词…".into());
            }
            HookEvent::CaptureStopped => {
                self.connection.set(ConnectionState::Connected);
                self.detail.set("歌词读取已停止。".into());
            }
            HookEvent::Timeline(timeline) => {
                self.detail.set("歌词同步中。".into());
                self.playback.set(None);
                self.timeline.set(Some(timeline));
            }
            HookEvent::Playback(playback) => {
                let matches_timeline = self.timeline.with_untracked(|timeline| {
                    timeline
                        .as_ref()
                        .is_some_and(|timeline| timeline.id == playback.timeline_id)
                });
                if matches_timeline {
                    self.playback.set(Some(playback));
                }
            }
            HookEvent::Warning(message) => {
                self.detail.set(format!("警告：{message}"));
            }
            HookEvent::Error(message) => {
                self.connection.set(ConnectionState::Failed);
                self.detail.set(message);
            }
            HookEvent::Pong { .. } => {}
        }
    }

    fn next_event_generation(self) -> u64 {
        let next = self.event_generation.get_untracked().wrapping_add(1);
        self.event_generation.set(next);
        next
    }

    fn next_lyrics_generation(self) -> u64 {
        let next = self.lyrics_generation.get_untracked().wrapping_add(1);
        self.lyrics_generation.set(next);
        next
    }

    fn send_command(self, command: HostCommand) {
        let send_error = self.session.with(|session| {
            session
                .as_ref()
                .and_then(|session| session.send(command).err())
        });
        if let Some(error) = send_error {
            self.connection.set(ConnectionState::Failed);
            self.detail.set(error);
        }
    }

    fn start_event_loop(self, receiver: Arc<Mutex<IpcReceiver<HookEvent>>>, generation: u64) {
        let queue = Arc::new(AsyncQueue::<Result<HookEvent, String>>::default());
        let producer = queue.clone();
        let spawn_result = std::thread::Builder::new()
            .name("kg-capture-host-events".into())
            .spawn(move || {
                loop {
                    let event = receiver
                        .lock()
                        .map_err(|_| "hook event receiver lock was poisoned".to_owned())
                        .and_then(|receiver| {
                            receiver
                                .recv()
                                .map_err(|error| format!("hook disconnected: {error}"))
                        });
                    let disconnected = event.is_err();
                    producer.push(event);
                    if disconnected {
                        break;
                    }
                }
                producer.close();
            });

        if let Err(error) = spawn_result {
            self.connection.set(ConnectionState::Failed);
            self.detail
                .set(format!("启动歌词事件监听线程失败：{error}"));
            return;
        }

        spawn(async move {
            while let Some(result) = queue.next().await {
                if self.event_generation.get_untracked() != generation {
                    break;
                }
                match result {
                    Ok(event) => {
                        self.session.with(|session| {
                            if let Some(session) = session.as_ref() {
                                session.log_event(&event);
                            }
                        });
                        self.handle_hook_event(event);
                    }
                    Err(error) => {
                        self.session.replace(None);
                        self.connection.set(ConnectionState::Failed);
                        self.detail.set(error);
                        break;
                    }
                }
            }
        });
    }
}

pub fn available_lyrics_fonts() -> Vec<LyricsFont> {
    let mut fonts = vec![LyricsFont::System];
    match system_fonts::families() {
        Ok(names) => fonts.extend(names.into_iter().map(|font| LyricsFont::Named {
            family_name: SharedString::from(font.family_name),
            display_name: SharedString::from(font.display_name),
        })),
        Err(error) => tracing::warn!(%error, "failed to enumerate DirectWrite font families"),
    }
    fonts
}

fn preferred_lyrics_font(fonts: &[LyricsFont]) -> LyricsFont {
    fonts
        .iter()
        .find(|font| {
            matches!(
                font,
                LyricsFont::Named { family_name, .. } if family_name.as_ref() == "Microsoft YaHei"
            )
        })
        .cloned()
        .unwrap_or(LyricsFont::System)
}

fn resolve_font(setting: &FontSetting, fonts: &[LyricsFont]) -> LyricsFont {
    match setting {
        FontSetting::Preferred => preferred_lyrics_font(fonts),
        FontSetting::System => LyricsFont::System,
        FontSetting::Named(name) => fonts
            .iter()
            .find(|font| {
                matches!(
                    font,
                    LyricsFont::Named { family_name, .. } if family_name.as_ref() == name.as_str()
                )
            })
            .cloned()
            .unwrap_or(LyricsFont::System),
    }
}

pub fn validated_color(input: String, default_input: String, default: Rgba) -> (String, Rgba) {
    match parse_hex_color(&input) {
        Some(color) => (input, color),
        None => (default_input, default),
    }
}

pub fn parse_hex_color(input: &str) -> Option<Rgba> {
    let hex = input.trim().strip_prefix('#').unwrap_or(input.trim());
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }

    let red = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let green = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let blue = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(rgba_from_rgb8(red, green, blue))
}

pub fn rgba_from_rgb8(red: u8, green: u8, blue: u8) -> Rgba {
    rgb((u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue))
}

pub fn rgba_to_array(color: Rgba) -> [f32; 4] {
    [color.r, color.g, color.b, color.a]
}

pub fn rgba_from_array(values: [f32; 4]) -> Rgba {
    Rgba {
        r: values[0],
        g: values[1],
        b: values[2],
        a: values[3],
    }
}

pub fn format_hex_color(color: Rgba) -> String {
    let r = (color.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02X}{g:02X}{b:02X}")
}

pub fn dim_color(color: Rgba, factor: f32) -> Rgba {
    Rgba {
        r: color.r * factor,
        g: color.g * factor,
        b: color.b * factor,
        a: color.a,
    }
}

pub fn progress_color(text: Rgba, highlight: Rgba, progress: f32) -> Rgba {
    let progress = progress.clamp(0.0, 1.0);
    let text = dim_color(text, 0.68);
    Rgba {
        r: text.r + (highlight.r - text.r) * progress,
        g: text.g + (highlight.g - text.g) * progress,
        b: text.b + (highlight.b - text.b) * progress,
        a: text.a + (highlight.a - text.a) * progress,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_six_digit_hex_colors() {
        assert_eq!(parse_hex_color("#1a2B3c"), Some(rgb(0x1a2b3c)));
        assert_eq!(parse_hex_color(" FFFFFF "), Some(rgb(0xffffff)));
    }

    #[test]
    fn rejects_invalid_hex_colors() {
        assert_eq!(parse_hex_color("#123"), None);
        assert_eq!(parse_hex_color("#GG0000"), None);
        assert_eq!(parse_hex_color("#12345678"), None);
    }

    #[test]
    fn formats_rgba_as_uppercase_hex() {
        assert_eq!(format_hex_color(rgb(0x292b2f)), "#292B2F");
        assert_eq!(format_hex_color(rgb(0xffd54f)), "#FFD54F");
    }
}
