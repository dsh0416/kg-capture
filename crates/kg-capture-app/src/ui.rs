use std::sync::{Arc, Mutex, OnceLock};

use kg_capture_protocol::{LyricLine, LyricTimeline, PlaybackPosition};
use nsh_base::{
    ColorChannel, ColorPickerEvent, ColorSpace, SelectEntry, SelectItem, SelectValue, SliderValue,
    button, color_area, color_picker, color_slider, input, popover, select, slider, switch, theme,
    toggle, toggle_group,
};
use nsh_core::desktop::{WindowAttributes, WindowPosition};
use nsh_core::element::IntoProp;
use nsh_core::element::desktop::{WindowRef, current_window, on_app_quit, quit, window};
use nsh_core::prelude::*;

use crate::lyrics_process::{
    AsyncQueue, LyricsWindowClient, LyricsWindowCommand, LyricsWindowEvent,
};
use crate::state::{
    AppState, ConnectionState, LyricsAlignment, LyricsViewState, dim_color, parse_hex_color,
    progress_color,
};

static LYRICS_CLIENT: OnceLock<Mutex<Option<LyricsWindowClient>>> = OnceLock::new();

pub fn set_lyrics_client(client: LyricsWindowClient) {
    let slot = LYRICS_CLIENT.get_or_init(|| Mutex::new(None));
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(client);
}

fn take_lyrics_client() -> Option<LyricsWindowClient> {
    LYRICS_CLIENT
        .get()
        .and_then(|slot| slot.lock().unwrap_or_else(|e| e.into_inner()).take())
}

#[component]
pub fn ControlApp() -> impl IntoElement {
    let state = AppState::load_from_disk();
    render_control_app(state)
}

#[component]
pub fn LyricsApp() -> impl IntoElement {
    let view_state = LyricsViewState::new();
    let window_ref = stored(None::<WindowRef>);
    let event_sender = stored(None::<ipc_channel::ipc::IpcSender<LyricsWindowEvent>>);

    if let Some(client) = take_lyrics_client() {
        event_sender.replace(Some(client.event_sender));
        let queue = Arc::new(AsyncQueue::<LyricsWindowCommand>::default());
        let producer = queue.clone();
        let receiver = client.command_receiver;
        if let Err(error) = std::thread::Builder::new()
            .name("kg-capture-lyrics-ipc".into())
            .spawn(move || {
                while let Ok(command) = receiver.recv() {
                    let is_shutdown = matches!(command, LyricsWindowCommand::Shutdown);
                    producer.push(command);
                    if is_shutdown {
                        break;
                    }
                }
                producer.close();
            })
        {
            tracing::error!(%error, "failed to start lyrics IPC receiver thread");
            quit();
        } else {
            spawn(async move {
                while let Some(command) = queue.next().await {
                    match command {
                        LyricsWindowCommand::SyncAppearance(snapshot) => {
                            view_state.apply_appearance(snapshot);
                        }
                        LyricsWindowCommand::SetTimeline(timeline) => {
                            view_state.timeline.set(timeline);
                        }
                        LyricsWindowCommand::SetPlayback(playback) => {
                            view_state.playback.set(playback);
                        }
                        LyricsWindowCommand::Focus => {
                            window_ref.with(|win| {
                                if let Some(win) = win.as_ref() {
                                    win.restore();
                                    win.focus();
                                }
                            });
                        }
                        LyricsWindowCommand::Shutdown => {
                            quit();
                            return;
                        }
                    }
                }
                // Parent process disconnected; exit cleanly so no orphan window remains.
                quit();
            });
        }
    }

    let notify_closed = move || {
        event_sender.with(|sender| {
            if let Some(sender) = sender.take() {
                let _ = sender.send(LyricsWindowEvent::Closed);
            }
        });
    };

    on_app_quit(move || async move {
        notify_closed();
    });

    let mut lyrics_attrs = WindowAttributes::default();
    lyrics_attrs.min_size = Some(Some(size(px(480.0), px(240.0))));

    window()
        .id("lyrics")
        .title("KG Lyrics")
        .default_size(size(px(900.0), px(420.0)))
        .default_position(WindowPosition::Center)
        .attributes(lyrics_attrs)
        .on_open_change(move |event| {
            if !event.open {
                notify_closed();
                quit();
            }
        })
        .content(move || {
            window_ref.replace(Some(current_window()));
            lyrics_surface_view(view_state)
        })
}

pub fn render_control_app(state: AppState) -> impl IntoElement {
    on_app_quit(move || async move {
        state.prepare_shutdown();
    });

    effect(move || {
        let snapshot = state.appearance_snapshot();
        state.send_lyrics_command(LyricsWindowCommand::SyncAppearance(snapshot));
    });
    effect(move || {
        let timeline = state.timeline.get();
        state.send_lyrics_command(LyricsWindowCommand::SetTimeline(timeline));
    });
    effect(move || {
        let playback = state.playback.get();
        state.send_lyrics_command(LyricsWindowCommand::SetPlayback(playback));
    });

    state.open_lyrics_window_process();

    let mut control_attrs = WindowAttributes::default();
    control_attrs.min_size = Some(Some(size(px(640.0), px(600.0))));
    control_attrs.close_on_press = Some(false);

    window()
        .id("control")
        .title("KG Capture")
        .default_size(size(px(760.0), px(720.0)))
        .default_position(WindowPosition::At(point(px(40.0), px(40.0))))
        .attributes(control_attrs)
        .on_close_press(move |_| state.shutdown_and_quit())
        .content(move || control_window_view(state))
}

pub fn control_window_view(state: AppState) -> impl IntoElement {
    view().flex_1().bg(move || theme().background).child(
        scroll().flex_1().child(
            view()
                .w_full()
                .p_6()
                .gap_4()
                .child(header_section(state))
                .child(connection_section(state))
                .child(appearance_section(state)),
        ),
    )
}

fn header_section(state: AppState) -> impl IntoElement {
    let status_dot_color = move || match state.connection.get() {
        ConnectionState::Disconnected => color(theme().muted_foreground),
        ConnectionState::Connecting => rgb(0xf59e0b).to_hsla(),
        ConnectionState::Connected => rgb(0x3b82f6).to_hsla(),
        ConnectionState::Streaming => rgb(0x22c55e).to_hsla(),
        ConnectionState::Failed => color(theme().destructive),
    };

    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    text("KG Capture")
                        .text_size(px(26.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(move || theme().foreground),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1p5()
                        .px_2p5()
                        .py_1()
                        .rounded_full()
                        .bg(move || theme().secondary)
                        .border_1()
                        .border_color(move || theme().border)
                        .child(view().size(px(8.0)).rounded_full().bg(status_dot_color))
                        .child(
                            text(move || state.connection.get().label())
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().secondary_foreground),
                        ),
                ),
        )
        .child(
            secondary_button(
                move || {
                    if state.lyrics_window_launching.get() {
                        "正在打开歌词窗口…"
                    } else if state.lyrics_window_open.get() {
                        "显示歌词窗口"
                    } else {
                        "重新打开歌词窗口"
                    }
                },
                move || state.lyrics_window_launching.get(),
                move || state.show_or_reopen_lyrics_window(),
            )
            .test_id("toggle-lyrics-window"),
        )
}

fn connection_section(state: AppState) -> impl IntoElement {
    let is_failed = move || state.connection.get() == ConnectionState::Failed;

    card()
        .gap_3()
        .child(section_title("WeSing 连接"))
        .child(
            view()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(move || {
                    if is_failed() {
                        theme().destructive.opacity(0.14)
                    } else {
                        theme().muted.opacity(0.6)
                    }
                })
                .border_1()
                .border_color(move || {
                    if is_failed() {
                        theme().destructive.opacity(0.45)
                    } else {
                        theme().border
                    }
                })
                .child(
                    text(move || state.detail.get())
                        .text_sm()
                        .text_color(move || {
                            if is_failed() {
                                theme().destructive
                            } else {
                                theme().muted_foreground
                            }
                        }),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    input()
                        .test_id("executable-path-input")
                        .value(state.executable_path)
                        .on_change(move |next: &str| state.executable_path.set(next.to_owned()))
                        .on_submit(move |_: &str| state.save_settings())
                        .placeholder("WeSing.exe 路径")
                        .placeholder_color(move || color(theme().muted_foreground))
                        .flex_1()
                        .h(px(36.0))
                        .px_3()
                        .rounded_md()
                        .bg(move || theme().background)
                        .border_1()
                        .border_color(move || theme().input)
                        .text_sm()
                        .text_color(move || theme().foreground),
                )
                .child(
                    secondary_button("浏览…", false, move || state.browse_executable())
                        .test_id("browse-executable"),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2p5()
                .child(
                    primary_button(
                        "启动 WeSing",
                        move || !state.can_launch(),
                        move || state.launch(),
                    )
                    .test_id("launch-wesing"),
                )
                .child(
                    secondary_button(
                        "断开",
                        move || !state.can_disconnect(),
                        move || state.disconnect(),
                    )
                    .test_id("disconnect-wesing"),
                ),
        )
}

fn appearance_section(state: AppState) -> impl IntoElement {
    card()
        .gap_4()
        .child(section_title("歌词窗口样式"))
        .child(
            view()
                .gap_3()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_4()
                        .child(color_control(
                            "背景色",
                            "bg-color-input",
                            state.background_input,
                            state.background,
                            move |text| state.set_background_input(text),
                            move |hsla, commit| state.set_background_color(hsla, commit),
                        ))
                        .child(color_control(
                            "文本色",
                            "text-color-input",
                            state.text_input,
                            state.text,
                            move |text| state.set_text_input(text),
                            move |hsla, commit| state.set_text_color(hsla, commit),
                        ))
                        .child(color_control(
                            "高亮色",
                            "highlight-color-input",
                            state.highlight_input,
                            state.highlight,
                            move |text| state.set_highlight_input(text),
                            move |hsla, commit| state.set_highlight_color(hsla, commit),
                        )),
                )
                .child(
                    text(move || {
                        if state.colors_valid() {
                            "颜色使用 #RRGGBB 格式，也可点击色块打开调色板；修改会实时应用到歌词窗口。"
                        } else {
                            "颜色格式无效；请输入类似 #1A1A1A 的六位十六进制颜色。"
                        }
                    })
                    .text_xs()
                    .text_color(move || {
                        if state.colors_valid() {
                            theme().muted_foreground
                        } else {
                            theme().destructive
                        }
                    }),
                ),
        )
        .child(divider())
        .child(
            view()
                .flex_row()
                .items_center()
                .flex_wrap()
                .gap_4()
                .child(font_selector_row(state))
                .child(alignment_selector_row(state)),
        )
        .child(divider())
        .child(
            view()
                .gap_3()
                .child(size_slider_row(
                    "播放中字号",
                    20.0,
                    96.0,
                    move || f64::from(state.active_font_size.get()),
                    move || format!("{:.0} px", state.active_font_size.get()),
                    move |value| state.set_active_font_size(value as f32, false),
                    move |value| state.set_active_font_size(value as f32, true),
                ))
                .child(size_slider_row(
                    "候选字号",
                    12.0,
                    72.0,
                    move || f64::from(state.candidate_font_size.get()),
                    move || format!("{:.0} px", state.candidate_font_size.get()),
                    move |value| state.set_candidate_font_size(value as f32, false),
                    move |value| state.set_candidate_font_size(value as f32, true),
                ))
                .child(size_slider_row(
                    "候选条目数",
                    0.0,
                    10.0,
                    move || state.candidate_line_count.get() as f64,
                    move || format!("{} 条", state.candidate_line_count.get()),
                    move |value| state.set_candidate_line_count(value.round() as usize, false),
                    move |value| state.set_candidate_line_count(value.round() as usize, true),
                ))
                .child(previous_line_toggle_row(state)),
        )
}

fn color_control(
    label: &'static str,
    input_test_id: &'static str,
    input_signal: Signal<String>,
    color_signal: Signal<Rgba>,
    on_text: impl Fn(String) + Copy + 'static,
    on_pick: impl Fn(Hsla, bool) + Copy + 'static,
) -> impl IntoElement {
    let invalid = move || input_signal.with(|value| parse_hex_color(value).is_none());

    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            text(label)
                .w(px(54.0))
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            popover()
                .offset(px(6.0))
                .margin(px(8.0))
                .trigger(
                    view()
                        .size(px(32.0))
                        .rounded_md()
                        .bg(move || color_signal.get())
                        .border_1()
                        .border_color(move || theme().border)
                        .cursor(Cursor::Pointer),
                )
                .popup_style(|s| {
                    s.p_3()
                        .rounded_lg()
                        .bg(move || theme().popover)
                        .border_1()
                        .border_color(move || theme().border)
                        .shadow_lg()
                })
                .child(
                    color_picker()
                        .value(move || Some(color_signal.get().to_hsla()))
                        .on_change(move |event: &ColorPickerEvent| match event {
                            ColorPickerEvent::Change(value, _) => on_pick(*value, false),
                            ColorPickerEvent::ChangeEnd(value, _) => on_pick(*value, true),
                        })
                        .w(px(224.0))
                        .gap_3()
                        .child(
                            color_area()
                                .accessibility_label(format!("{label} 饱和度与亮度"))
                                .h(px(140.0))
                                .panel_style(|s| s.rounded_md())
                                .thumb_style(|s| {
                                    s.size(px(16.0))
                                        .rounded_full()
                                        .border_2()
                                        .border_color(white())
                                })
                                .fill_thumb(true),
                        )
                        .child(
                            color_slider()
                                .color_space(ColorSpace::Hsb)
                                .channel(ColorChannel::Hue)
                                .accessibility_label(format!("{label} 色相"))
                                .h(px(18.0))
                                .justify_center()
                                .px(px(6.0))
                                .track_style(|s| s.h(px(10.0)).rounded_full())
                                .thumb_style(|s| {
                                    s.size(px(16.0))
                                        .rounded_full()
                                        .border_2()
                                        .border_color(white())
                                })
                                .fill_thumb(true),
                        ),
                ),
        )
        .child(
            input()
                .test_id(input_test_id)
                .value(input_signal)
                .on_change(move |value: &str| on_text(value.to_owned()))
                .placeholder("#RRGGBB")
                .placeholder_color(move || color(theme().muted_foreground))
                .w(px(104.0))
                .h(px(32.0))
                .px_2p5()
                .rounded_md()
                .bg(move || theme().background)
                .border_1()
                .border_color(move || {
                    if invalid() {
                        theme().destructive
                    } else {
                        theme().input
                    }
                })
                .font_family("ui-monospace")
                .text_sm()
                .text_color(move || theme().foreground),
        )
}

fn font_selector_row(state: AppState) -> impl IntoElement {
    let items: Vec<SelectItem> = state.available_fonts.with(|fonts| {
        fonts
            .iter()
            .map(|font| SelectItem::new(font.select_value(), font.display_name()))
            .collect()
    });

    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            text("字体")
                .w(px(54.0))
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            select()
                .test_id("font-select")
                .items(items)
                .value(move || SelectValue::Controlled(Some(state.font.get().select_value())))
                .on_change(move |next: &Option<SharedString>| {
                    if let Some(value) = next {
                        state.set_font_by_value(value.as_ref());
                    }
                })
                .searchable(true)
                .search_placeholder("搜索字体…")
                .accessibility_label("歌词字体")
                .offset(px(4.0))
                .margin(px(8.0))
                .trigger(
                    view()
                        .w(px(236.0))
                        .h(px(34.0))
                        .px_3()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .rounded_md()
                        .bg(move || theme().background)
                        .border_1()
                        .border_color(move || theme().input)
                        .cursor(Cursor::Pointer)
                        .child(
                            text(move || state.font.get().display_name())
                                .flex_1()
                                .text_sm()
                                .truncate()
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            text("▾")
                                .text_xs()
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .popup_style(|s| {
                    s.w(px(260.0))
                        .max_h(px(280.0))
                        .p_1p5()
                        .rounded_lg()
                        .bg(move || theme().popover)
                        .border_1()
                        .border_color(move || theme().border)
                        .shadow_lg()
                })
                .search_style(|s| {
                    s.h(px(30.0))
                        .px_2p5()
                        .mb_1p5()
                        .rounded_md()
                        .bg(move || theme().background)
                        .border_1()
                        .border_color(move || theme().input)
                        .text_sm()
                        .text_color(move || theme().foreground)
                })
                .item_class("hover:bg-accent focus:bg-accent selected:bg-primary/20")
                .item_style(|s| s.rounded_md().cursor(Cursor::Pointer))
                .render_item(|item: &SelectEntry| {
                    view().flex_row().items_center().px_2p5().py_1p5().child(
                        text(item.title.clone())
                            .text_sm()
                            .text_color(move || theme().popover_foreground),
                    )
                })
                .empty(
                    view().p_3().items_center().child(
                        text("未找到匹配的字体")
                            .text_xs()
                            .text_color(move || theme().muted_foreground),
                    ),
                ),
        )
}

fn alignment_selector_row(state: AppState) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            text("对齐")
                .w(px(40.0))
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            toggle_group()
                .flex_row()
                .items_center()
                .gap_1()
                .p_0p5()
                .rounded_md()
                .bg(move || theme().background)
                .border_1()
                .border_color(move || theme().border)
                .children(LyricsAlignment::ALL.into_iter().map(|alignment| {
                    toggle()
                        .pressed(move || state.alignment.get() == alignment)
                        .accessibility_label(alignment.label())
                        .on_change(move |pressed: &bool| {
                            if *pressed {
                                state.set_alignment(alignment);
                            }
                        })
                        .h(px(28.0))
                        .px_3()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .cursor(Cursor::Pointer)
                        .hover(|s| s.bg(move || theme().accent.opacity(0.7)))
                        .pressed_style(|s| s.bg(move || theme().primary))
                        .child(
                            text(alignment.label())
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || {
                                    if state.alignment.get() == alignment {
                                        theme().primary_foreground
                                    } else {
                                        theme().muted_foreground
                                    }
                                }),
                        )
                })),
        )
}

fn size_slider_row(
    label: &'static str,
    min: f64,
    max: f64,
    value: impl Fn() -> f64 + Copy + 'static,
    display: impl Fn() -> String + Copy + 'static,
    on_change: impl Fn(f64) + Copy + 'static,
    on_change_end: impl Fn(f64) + Copy + 'static,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .child(
            text(label)
                .w(px(82.0))
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            slider()
                .flex_1()
                .min(min)
                .max(max)
                .step(1.0)
                .value(move || Some(SliderValue::Single(value())))
                .accessibility_label(label)
                .on_change(move |next: &SliderValue| on_change(next.end()))
                .on_change_end(move |next: &SliderValue| on_change_end(next.end()))
                .flex_row()
                .items_center()
                .gap_3()
                .track_style(|s| {
                    s.flex_1()
                        .h(px(20.0))
                        .justify_center()
                        .px(px(8.0))
                        .cursor(Cursor::Pointer)
                })
                .indicator_style(|s| s.h(px(6.0)).rounded_full().bg(move || theme().muted))
                .range_style(|s| s.rounded_full().bg(move || theme().primary))
                .thumb_class("hover:brightness-110 active:brightness-125")
                .thumb_style(|s| {
                    s.size(px(16.0))
                        .rounded_full()
                        .bg(move || theme().primary)
                        .border_2()
                        .border_color(move || theme().background)
                })
                .child(
                    text(display)
                        .w(px(56.0))
                        .text_right()
                        .text_sm()
                        .tabular_nums()
                        .text_color(move || theme().foreground),
                ),
        )
}

fn previous_line_toggle_row(state: AppState) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .pt_1()
        .child(
            view()
                .gap_0p5()
                .child(
                    text("显示上一句歌词")
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text("在播放中歌词上方保留刚唱完的上一句")
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(
            switch()
                .test_id("show-previous-line")
                .checked(state.show_previous_line)
                .accessibility_label("显示上一句歌词")
                .on_change(move |next: &bool| state.set_show_previous_line(*next))
                .flex_row()
                .items_center()
                .cursor(Cursor::Pointer)
                .track_style(|s| {
                    s.w(px(40.0))
                        .h(px(22.0))
                        .p_0p5()
                        .rounded_full()
                        .bg(move || theme().muted)
                        .transition_colors()
                        .checked(|s| s.bg(move || theme().primary))
                })
                .thumb_style(|s| {
                    s.size(px(18.0))
                        .rounded_full()
                        .bg(move || theme().background)
                        .transition_transform()
                        .checked(|s| s.translate_x(px(18.0)))
                }),
        )
}

pub fn lyrics_surface_view(state: LyricsViewState) -> impl IntoElement {
    view()
        .flex_1()
        .p(px(36.0))
        .justify_center()
        .bg(move || state.background.get())
        .child(dynamic(move || {
            let timeline = state.timeline.get();
            let playback = state.playback.get();
            let font_family = state.font_family.get();
            let alignment = state.alignment.get();
            let text_color = state.text.get();
            let highlight_color = state.highlight.get();
            let active_size = state.active_font_size.get();
            let candidate_size = state.candidate_font_size.get();
            let show_previous = state.show_previous_line.get();
            let candidate_count = state.candidate_line_count.get();

            match (timeline, playback) {
                (Some(timeline), Some(playback)) => lyric_lines_view(
                    &timeline,
                    &playback,
                    &font_family,
                    alignment,
                    text_color,
                    highlight_color,
                    active_size,
                    candidate_size,
                    show_previous,
                    candidate_count,
                )
                .into_element(),
                (Some(_), None) => aligned_text(
                    "等待播放位置…",
                    &font_family,
                    candidate_size,
                    alignment,
                    text_color,
                )
                .into_element(),
                _ => aligned_text(
                    "等待歌词…",
                    &font_family,
                    candidate_size,
                    alignment,
                    text_color,
                )
                .into_element(),
            }
        }))
}

#[allow(clippy::too_many_arguments)]
fn lyric_lines_view(
    timeline: &LyricTimeline,
    playback: &PlaybackPosition,
    font_family: &SharedString,
    alignment: LyricsAlignment,
    text_color: Rgba,
    highlight_color: Rgba,
    active_size: f32,
    candidate_size: f32,
    show_previous: bool,
    candidate_count: usize,
) -> impl IntoElement {
    let current_index = playback
        .current_line
        .and_then(|index| usize::try_from(index).ok())
        .filter(|index| *index < timeline.lines.len());
    let progress = playback.line_progress.clamp(0.0, 1.0);

    let mut rows: Vec<AnyElement> = Vec::new();
    if let Some(index) = current_index {
        if show_previous && index > 0 {
            rows.push(
                aligned_text(
                    timeline.lines[index - 1].text.clone(),
                    font_family,
                    candidate_size,
                    alignment,
                    dim_color(text_color, 0.55),
                )
                .into_element(),
            );
        }
        rows.push(
            current_line_view(
                &timeline.lines[index],
                playback.position_ms,
                progress,
                font_family,
                alignment,
                text_color,
                highlight_color,
                active_size,
            )
            .into_element(),
        );
        for line in timeline.lines.iter().skip(index + 1).take(candidate_count) {
            rows.push(
                aligned_text(
                    line.text.clone(),
                    font_family,
                    candidate_size,
                    alignment,
                    dim_color(text_color, 0.78),
                )
                .into_element(),
            );
        }
    } else {
        rows.push(
            aligned_text(
                "等待第一句歌词…",
                font_family,
                candidate_size,
                alignment,
                text_color,
            )
            .into_element(),
        );
        for line in timeline.lines.iter().take(candidate_count) {
            rows.push(
                aligned_text(
                    line.text.clone(),
                    font_family,
                    candidate_size,
                    alignment,
                    dim_color(text_color, 0.78),
                )
                .into_element(),
            );
        }
    }

    view().w_full().gap(px(14.0)).children(rows)
}

#[allow(clippy::too_many_arguments)]
fn current_line_view(
    line: &LyricLine,
    position_ms: f32,
    line_progress: f32,
    font_family: &SharedString,
    alignment: LyricsAlignment,
    text_color: Rgba,
    highlight_color: Rgba,
    active_size: f32,
) -> impl IntoElement {
    if line.words.is_empty() {
        return aligned_text(
            line.text.clone(),
            font_family,
            active_size,
            alignment,
            progress_color(text_color, highlight_color, line_progress),
        );
    }

    let mut paragraph = apply_text_alignment(
        text("")
            .w_full()
            .font_family(font_family.clone())
            .text_size(px(active_size))
            .text_color(text_color),
        alignment,
    );
    for word in &line.words {
        let progress = if word.duration_ms > 0.0 {
            ((position_ms - word.start_ms) / word.duration_ms).clamp(0.0, 1.0)
        } else if position_ms >= word.start_ms {
            1.0
        } else {
            0.0
        };
        paragraph = paragraph.child(
            text(word.text.clone())
                .font_family(font_family.clone())
                .text_size(px(active_size))
                .text_color(progress_color(text_color, highlight_color, progress)),
        );
    }
    paragraph
}

fn aligned_text(
    content: impl IntoReactive<SharedString>,
    font_family: &SharedString,
    font_size: f32,
    alignment: LyricsAlignment,
    text_color: Rgba,
) -> Text {
    apply_text_alignment(
        text(content)
            .w_full()
            .font_family(font_family.clone())
            .text_size(px(font_size))
            .text_color(text_color),
        alignment,
    )
}

fn apply_text_alignment(element: Text, alignment: LyricsAlignment) -> Text {
    match alignment {
        LyricsAlignment::Left => element.text_left(),
        LyricsAlignment::Center => element.text_center(),
        LyricsAlignment::Right => element.text_right(),
    }
}

fn card() -> View {
    view()
        .w_full()
        .p_5()
        .rounded_xl()
        .bg(move || theme().card)
        .border_1()
        .border_color(move || theme().border)
}

fn section_title(title: &'static str) -> Text {
    text(title)
        .text_base()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().card_foreground)
}

fn divider() -> View {
    view().w_full().h(px(1.0)).bg(move || theme().border)
}

fn primary_button<M>(
    label: impl IntoReactive<SharedString>,
    disabled: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .disabled(disabled)
        .on_press(on_press)
        .h(px(36.0))
        .px_4()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(move || theme().primary)
        .cursor(Cursor::Pointer)
        .hover(|s| s.bg(move || theme().primary.opacity(0.9)))
        .active(|s| s.bg(move || theme().primary.opacity(0.8)))
        .disabled_style(|s| s.opacity(0.45).cursor(Cursor::Default))
        .child(
            text(label)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().primary_foreground),
        )
}

fn secondary_button<M>(
    label: impl IntoReactive<SharedString>,
    disabled: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> nsh_base::ButtonElement {
    button()
        .disabled(disabled)
        .on_press(on_press)
        .h(px(36.0))
        .px_3p5()
        .items_center()
        .justify_center()
        .rounded_md()
        .bg(move || theme().secondary)
        .border_1()
        .border_color(move || theme().border)
        .cursor(Cursor::Pointer)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().accent.opacity(0.85)))
        .disabled_style(|s| s.opacity(0.45).cursor(Cursor::Default))
        .child(
            text(label)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().secondary_foreground),
        )
}

#[cfg(test)]
mod tests {
    use kg_capture_protocol::{LyricLine, LyricSource, LyricTimeline, LyricWord, PlaybackPosition};
    use nsh_engine::EngineConfig;
    use nsh_testing::{Headless, windowed_root};

    use super::*;
    use crate::settings::Settings;
    use crate::state::LyricsFont;

    fn test_state() -> AppState {
        AppState::from_parts(
            Settings::default(),
            vec![
                LyricsFont::System,
                LyricsFont::Named {
                    family_name: SharedString::from("Microsoft YaHei"),
                    display_name: SharedString::from("微软雅黑"),
                },
            ],
            false,
            None,
        )
    }

    #[component]
    fn ControlWindowHarness() -> impl IntoElement {
        control_window_view(test_state())
    }

    #[component]
    fn LyricsWindowHarness() -> impl IntoElement {
        let view_state = LyricsViewState::new();
        let timeline = LyricTimeline {
            id: 42,
            source: LyricSource::Fixture,
            lines: vec![
                LyricLine {
                    index: 0,
                    start_ms: 0.0,
                    duration_ms: 1000.0,
                    text: "第一句歌词".into(),
                    words: Vec::new(),
                },
                LyricLine {
                    index: 1,
                    start_ms: 1000.0,
                    duration_ms: 2000.0,
                    text: "你好世界".into(),
                    words: vec![
                        LyricWord {
                            start_ms: 1000.0,
                            duration_ms: 1000.0,
                            text: "你好".into(),
                        },
                        LyricWord {
                            start_ms: 2000.0,
                            duration_ms: 1000.0,
                            text: "世界".into(),
                        },
                    ],
                },
                LyricLine {
                    index: 2,
                    start_ms: 3000.0,
                    duration_ms: 1000.0,
                    text: "下一句候选".into(),
                    words: Vec::new(),
                },
            ],
        };
        let playback = PlaybackPosition {
            timeline_id: 42,
            position_ms: 1500.0,
            current_line: Some(1),
            line_progress: 0.25,
            observed_at_micros: 0,
        };
        let timeline_for_button = timeline.clone();

        view()
            .flex_1()
            .child(
                view()
                    .flex_row()
                    .gap_2()
                    .child(secondary_button("加载时间轴", false, move || {
                        view_state.timeline.set(Some(timeline_for_button.clone()));
                    }))
                    .child(secondary_button("推进播放", false, move || {
                        view_state.playback.set(Some(playback.clone()));
                    }))
                    .child(secondary_button("隐藏上一句", false, move || {
                        view_state.show_previous_line.set(false);
                    })),
            )
            .child(lyrics_surface_view(view_state))
    }

    #[test]
    fn control_window_validates_colors_and_updates_controls() {
        let tokens = nsh_base::tokens_of(None).expect("default nsh theme");
        let root = windowed_root::<ControlWindowHarness>().tokens(tokens);
        let mut app = Headless::start(EngineConfig::new(root)).expect("headless NSH engine");

        app.wait_for("KG Capture").unwrap();
        app.wait_for("未连接").unwrap();
        app.wait_for("38 px").unwrap();
        app.wait_for("24 px").unwrap();
        app.wait_for("3 条").unwrap();

        app.clear("id:bg-color-input").unwrap();
        app.type_text("id:bg-color-input", "#123").unwrap();
        app.wait_for("颜色格式无效；请输入类似 #1A1A1A 的六位十六进制颜色。")
            .unwrap();

        app.clear("id:bg-color-input").unwrap();
        app.type_text("id:bg-color-input", "#102030").unwrap();
        app.wait_for("颜色使用 #RRGGBB 格式，也可点击色块打开调色板；修改会实时应用到歌词窗口。")
            .unwrap();

        app.press("左对齐").unwrap();
        app.press("id:show-previous-line").unwrap();
        app.settle();
    }

    #[test]
    fn lyrics_window_renders_timeline_and_playback_progression() {
        let tokens = nsh_base::tokens_of(None).expect("default nsh theme");
        let root = windowed_root::<LyricsWindowHarness>().tokens(tokens);
        let mut app = Headless::start(EngineConfig::new(root)).expect("headless NSH engine");

        app.wait_for("等待歌词…").unwrap();

        app.press("加载时间轴").unwrap();
        app.wait_for("等待播放位置…").unwrap();

        app.press("推进播放").unwrap();
        app.wait_for("第一句歌词").unwrap();
        app.wait_for("你好世界").unwrap();
        app.wait_for("下一句候选").unwrap();

        app.press("隐藏上一句").unwrap();
        app.settle();
        let texts = app.screen().texts();
        assert!(!texts.iter().any(|t| t.contains("第一句歌词")));
        assert!(texts.iter().any(|t| t.contains("你好世界")));
        assert!(texts.iter().any(|t| t.contains("下一句候选")));
    }
}
