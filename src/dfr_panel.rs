use std::io;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anti_webui::core::channel::ui_channel;
use anti_webui::prelude::*;
use rs_patches_manager::config::{self, DfrConfig};
use rs_patches_manager::dfr_settings::{self, ManagerSettings};

#[derive(Clone, Copy)]
pub struct State {
    management_disabled: Signal<bool>,
    enabled: Signal<bool>,
    format: Signal<String>,
    flip_y: Signal<bool>,
    full: Signal<String>,
    mid: Signal<String>,
    debug: Signal<bool>,
    dot: Signal<bool>,
    dot_radius: Signal<String>,
    last_settings: Signal<ManagerSettings>,
    validation: Signal<Option<&'static str>>,
    ipc_status: Signal<String>,
    config_error: Signal<Option<String>>,
}

impl State {
    pub fn new() -> Self {
        let (path, saved, load_error) = match config::path() {
            Ok(path) => match config::load_dfr(&path) {
                Ok(saved) => (Some(path), saved, None),
                Err(error) => (Some(path), None, Some(error)),
            },
            Err(error) => (None, None, Some(error)),
        };
        let initial = saved.unwrap_or_default();
        let settings = initial.settings;
        let protect_initial = load_error.as_ref().map(|_| initial);
        let state = Self {
            management_disabled: signal(initial.management_disabled),
            enabled: signal(settings.enabled),
            format: signal(settings.format.to_string()),
            flip_y: signal(settings.flip_y),
            full: signal(settings.full_area.to_string()),
            mid: signal(settings.mid_area.to_string()),
            debug: signal(settings.debug),
            dot: signal(settings.dot),
            dot_radius: signal(settings.dot_radius.to_string()),
            last_settings: signal(settings),
            validation: signal(None),
            ipc_status: signal("IPC に設定を送信中".into()),
            config_error: signal(
                load_error.map(|error| format!("設定を読み込めませんでした\n{error}")),
            ),
        };
        let send = start_writer(state, path, saved, protect_initial);
        effect(move || {
            let management_disabled = state.management_disabled.get();
            let settings = if management_disabled {
                state.last_settings.get_untracked()
            } else {
                match state.settings() {
                    Ok(settings) => {
                        state.last_settings.set(settings);
                        settings
                    }
                    Err(error) => {
                        state.validation.set(Some(error));
                        return;
                    }
                }
            };
            state.validation.set(None);
            let _ = send.send(Update::Settings(DfrConfig {
                management_disabled,
                settings,
            }));
        });
        state
    }

    fn set_management_disabled(self, disabled: bool) {
        batch(|| {
            self.management_disabled.set(disabled);
            if disabled {
                // Drop an incomplete edit while keeping the last valid settings for re-enabling.
                let settings = self.last_settings.get_untracked();
                self.enabled.set(settings.enabled);
                self.format.set(settings.format.to_string());
                self.flip_y.set(settings.flip_y);
                self.full.set(settings.full_area.to_string());
                self.mid.set(settings.mid_area.to_string());
                self.debug.set(settings.debug);
                self.dot.set(settings.dot);
                self.dot_radius.set(settings.dot_radius.to_string());
            }
        });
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

enum Update {
    Settings(DfrConfig),
    Stop,
}

fn start_writer(
    state: State,
    config_path: Option<PathBuf>,
    mut saved: Option<DfrConfig>,
    mut protect_initial: Option<DfrConfig>,
) -> mpsc::Sender<Update> {
    let update = ui_channel(move |message| state.ipc_status.set(message));
    let config_status = ui_channel(move |error| state.config_error.set(error));
    let (send, receive) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("dfr-settings".into())
        .spawn(move || {
            let path = dfr_settings::path();
            while let Ok(Update::Settings(mut current)) = receive.recv() {
                let mut stopping = false;
                for pending in receive.try_iter() {
                    match pending {
                        Update::Settings(settings) => current = settings,
                        Update::Stop => {
                            stopping = true;
                            break;
                        }
                    }
                }
                let result = publish(&path, current);
                update.send(match result {
                    Ok(()) if current.management_disabled => "環境変数の設定に戻しました".into(),
                    Ok(()) => "IPC に設定を書き込みました".into(),
                    Err(error) => format!("IPC に設定を書き込めませんでした\n{error}"),
                });
                if let Some(path) = &config_path
                    && saved != Some(current)
                    && protect_initial != Some(current)
                {
                    match config::save_dfr(path, current) {
                        Ok(()) => {
                            saved = Some(current);
                            protect_initial = None;
                            config_status.send(None);
                        }
                        Err(error) => {
                            config_status.send(Some(format!("設定を保存できませんでした\n{error}")))
                        }
                    }
                }
                if stopping {
                    break;
                }
            }
        });
    match worker {
        Ok(worker) => {
            let stop = send.clone();
            on_cleanup(move || {
                let _ = stop.send(Update::Stop);
                let _ = worker.join();
            });
        }
        Err(error) => state
            .ipc_status
            .set(format!("設定の送信を開始できませんでした\n{error}")),
    }
    send
}

fn publish(path: &std::path::Path, config: DfrConfig) -> io::Result<()> {
    for attempt in 0..=5 {
        let result = if config.management_disabled {
            dfr_settings::write(path, &["reset"])
        } else {
            config.settings.publish(path)
        };
        if attempt == 5 || !matches!(&result, Err(err) if err.kind() == io::ErrorKind::WouldBlock) {
            return result;
        }
        // A second manager or CLI process may briefly hold the IPC writer lock.
        thread::sleep(Duration::from_millis(10));
    }
    unreachable!()
}

pub fn panel(state: State) -> Div {
    let management_disabled = Binding::new(
        move || state.management_disabled.get(),
        move |value| state.set_management_disabled(value),
    );
    div()
        .flex()
        .flex_col()
        .gap(14.0_f32)
        .child(heading("DXVK-DFR"))
        .child(
            card()
                .gap(12.0_f32)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(12.0_f32)
                        .disabled(move || state.management_disabled.get())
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
                .child(checkbox(management_disabled, "DFR管理機能の無効化"))
                .child(text(move || match state.validation.get() {
                    Some(error) => error.into(),
                    None => state.ipc_status.get(),
                }))
                .child(show(
                    move || state.config_error.get().is_some(),
                    move || text(move || state.config_error.get().unwrap_or_default()),
                )),
        )
}

fn range_field(name: &'static str, state: State, inner: bool) -> Div {
    let (value, peer, index) = if inner {
        (state.full, state.mid, 0)
    } else {
        (state.mid, state.full, 1)
    };
    let range = Binding::new(
        move || area(&value.get()).unwrap_or_else(|| range_value(state.last_settings.get(), index)),
        move |next: f32| {
            let peer = area(&peer.get())
                .unwrap_or(range_value(state.last_settings.get_untracked(), 1 - index));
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

fn range_value(settings: ManagerSettings, index: usize) -> f32 {
    [settings.full_area, settings.mid_area][index]
}
