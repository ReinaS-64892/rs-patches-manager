use std::io;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anti_webui::core::channel::ui_channel;
use anti_webui::prelude::*;
use rs_patches_manager::dfr_settings::{self, ManagerSettings};

#[derive(Clone, Copy)]
pub struct State {
    override_environment: Signal<bool>,
    enabled: Signal<bool>,
    format: Signal<String>,
    flip_y: Signal<bool>,
    full: Signal<String>,
    mid: Signal<String>,
    debug: Signal<bool>,
    dot: Signal<bool>,
    dot_radius: Signal<String>,
    last_ranges: Signal<[f32; 2]>,
    validation: Signal<Option<&'static str>>,
    ipc_status: Signal<String>,
}

impl State {
    pub fn new() -> Self {
        let defaults = ManagerSettings::default();
        let state = Self {
            override_environment: signal(true),
            enabled: signal(defaults.enabled),
            format: signal(defaults.format.to_string()),
            flip_y: signal(defaults.flip_y),
            full: signal(defaults.full_area.to_string()),
            mid: signal(defaults.mid_area.to_string()),
            debug: signal(defaults.debug),
            dot: signal(defaults.dot),
            dot_radius: signal(defaults.dot_radius.to_string()),
            last_ranges: signal([defaults.full_area, defaults.mid_area]),
            validation: signal(None),
            ipc_status: signal("IPC に設定を送信中".into()),
        };
        let send = start_writer(state.ipc_status);
        effect(move || {
            let settings = if state.override_environment.get() {
                match state.settings() {
                    Ok(settings) => {
                        state
                            .last_ranges
                            .set([settings.full_area, settings.mid_area]);
                        Some(settings)
                    }
                    Err(error) => {
                        state.validation.set(Some(error));
                        return;
                    }
                }
            } else {
                None
            };
            state.validation.set(None);
            let _ = send.send(settings);
        });
        state
    }

    fn settings(self) -> Result<ManagerSettings, &'static str> {
        let format = self
            .format
            .get()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&value| value <= i32::MAX as u32)
            .ok_or("フォーマットは 0〜2147483647 の整数を指定してください")?;
        let full_area =
            area(&self.full.get()).ok_or("高解像度の範囲は 0〜100 % を指定してください")?;
        let mid_area =
            area(&self.mid.get()).ok_or("中解像度までの範囲は 0〜100 % を指定してください")?;
        if full_area > mid_area {
            return Err("高解像度の範囲は、中解像度までの範囲以下にしてください");
        }
        let dot_radius = self
            .dot_radius
            .get()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|value| (1..=1024).contains(value))
            .ok_or("視線ドットの半径は 1〜1024 px の整数を指定してください")?;
        Ok(ManagerSettings {
            enabled: self.enabled.get(),
            format,
            flip_y: self.flip_y.get(),
            full_area,
            mid_area,
            debug: self.debug.get(),
            dot: self.dot.get(),
            dot_radius,
        })
    }
}

fn start_writer(status: Signal<String>) -> mpsc::Sender<Option<ManagerSettings>> {
    let update = ui_channel(move |message| status.set(message));
    let (send, receive) = mpsc::channel::<Option<ManagerSettings>>();
    if let Err(error) = thread::Builder::new()
        .name("dfr-settings".into())
        .spawn(move || {
            let path = dfr_settings::path();
            while let Ok(settings) = receive.recv() {
                // A second manager or CLI process may briefly hold the writer lock.
                let mut attempts = 0;
                let result = loop {
                    let result = match settings {
                        Some(settings) => settings.publish(&path),
                        None => dfr_settings::write(&path, &["reset"]),
                    };
                    if attempts == 5
                        || !matches!(&result, Err(err) if err.kind() == io::ErrorKind::WouldBlock)
                    {
                        break result;
                    }
                    attempts += 1;
                    thread::sleep(Duration::from_millis(10));
                };
                update.send(match result {
                    Ok(()) if settings.is_some() => "IPC に設定を書き込みました".into(),
                    Ok(()) => "環境変数の設定に戻しました".into(),
                    Err(error) => format!("設定を書き込めませんでした\n{error}"),
                });
            }
        })
    {
        status.set(format!("設定の送信を開始できませんでした\n{error}"));
    }
    send
}

pub fn panel(state: State) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(14.0_f32)
        .child(heading("DXVK-DFR"))
        .child(
            card()
                .gap(12.0_f32)
                .child(checkbox(
                    state.override_environment,
                    "管理ツールの設定を使う",
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(12.0_f32)
                        .disabled(move || !state.override_environment.get())
                        .child(checkbox(state.enabled, "DFR を有効にする"))
                        .child(range_field("高解像度の範囲 (%)", state, true))
                        .child(range_field("中解像度までの範囲 (%)", state, false))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(12.0_f32)
                                .child(label("フォーマット (VkFormat、0 = 指定なし)"))
                                .child(text_field(state.format).w(100.0_f32))
                                .child(checkbox(state.flip_y, "視線を上下反転する")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(16.0_f32)
                                .child(checkbox(state.debug, "デバッグログを出力する"))
                                .child(checkbox(state.dot, "視線ドットを表示する")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(12.0_f32)
                                .child(label("視線ドットの半径 (px)"))
                                .child(text_field(state.dot_radius).w(100.0_f32)),
                        ),
                )
                .child(text(move || match state.validation.get() {
                    Some(error) => error.into(),
                    None => state.ipc_status.get(),
                })),
        )
}

fn range_field(name: &'static str, state: State, inner: bool) -> Div {
    let (value, peer, index) = if inner {
        (state.full, state.mid, 0)
    } else {
        (state.mid, state.full, 1)
    };
    let range = Binding::new(
        move || area(&value.get()).unwrap_or_else(|| state.last_ranges.get()[index]),
        move |next: f32| {
            let peer = area(&peer.get()).unwrap_or(state.last_ranges.get_untracked()[1 - index]);
            let next = if inner {
                next.min(peer)
            } else {
                next.max(peer)
            };
            value.set(next.to_string());
        },
    );
    div()
        .flex()
        .flex_col()
        .gap(4.0_f32)
        .child(label(name))
        .child(
            div()
                .flex()
                .items_center()
                .gap(12.0_f32)
                .child(stepped_slider(range, 0.0, 100.0, 1.0).flex_1())
                .child(text_field(value).w(84.0_f32)),
        )
}

fn area(text: &str) -> Option<f32> {
    text.trim()
        .parse::<f32>()
        .ok()
        .filter(|value| (0.0..=100.0).contains(value))
}
