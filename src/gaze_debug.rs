use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use anti_webui::core::channel::ui_channel;
use anti_webui::prelude::*;
use rs_patches_manager::gaze::{GazeSample, GazeWriter, HEARTBEAT_INTERVAL};

pub struct State {
    connection: Signal<Option<Result<(), String>>>,
    enabled: Signal<bool>,
    left_u: Signal<f32>,
    left_v: Signal<f32>,
    right_u: Signal<f32>,
    right_v: Signal<f32>,
}

impl State {
    pub fn new() -> Self {
        let connection = signal(None);
        let enabled = signal(false);
        let left_u = signal(0.5_f32);
        let left_v = signal(0.5_f32);
        let right_u = signal(0.5_f32);
        let right_v = signal(0.5_f32);
        let send = start_writer(connection);

        effect(move || {
            if !matches!(connection.get(), Some(Ok(()))) {
                return;
            }
            let sample = if enabled.get() {
                GazeSample::Tracked {
                    u: [left_u.get(), right_u.get()],
                    v: [left_v.get(), right_v.get()],
                }
            } else {
                GazeSample::Unavailable
            };
            let _ = send.send(Some(sample));
        });

        Self {
            connection,
            enabled,
            left_u,
            left_v,
            right_u,
            right_v,
        }
    }
}

fn start_writer(
    connection: Signal<Option<Result<(), String>>>,
) -> mpsc::Sender<Option<GazeSample>> {
    let update = ui_channel(move |result| connection.set(Some(result)));
    let (send, receive) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("gaze-debug".into())
        .spawn(move || {
            let mut last_error = None;
            let mut writer = loop {
                match GazeWriter::open() {
                    Ok(writer) => break writer,
                    Err(error) => {
                        let error = error.to_string();
                        if last_error.as_ref() != Some(&error) {
                            update.send(Err(error.clone()));
                            last_error = Some(error);
                        }
                    }
                }
                match receive.recv_timeout(Duration::from_secs(1)) {
                    Ok(None) | Err(RecvTimeoutError::Disconnected) => return,
                    _ => {}
                }
            };
            update.send(Ok(()));
            let mut sample = GazeSample::Unavailable;
            loop {
                match receive.recv_timeout(HEARTBEAT_INTERVAL) {
                    Ok(Some(value)) => sample = value,
                    Err(RecvTimeoutError::Timeout) => {}
                    Ok(None) | Err(RecvTimeoutError::Disconnected) => break,
                }
                writer.publish(sample);
            }
        });
    match worker {
        Ok(worker) => {
            let stop = send.clone();
            on_cleanup(move || {
                let _ = stop.send(None);
                let _ = worker.join();
            });
        }
        Err(error) => connection.set(Some(Err(error.to_string()))),
    }

    send
}

pub fn panel(state: State) -> Div {
    let State {
        connection,
        enabled,
        left_u,
        left_v,
        right_u,
        right_v,
    } = state;
    div()
        .flex()
        .flex_col()
        .gap(14.0_f32)
        .child(heading("視線デバッグ"))
        .child(
            text(move || match connection.get() {
                None => "共有メモリに接続中".into(),
                Some(Ok(())) => "共有メモリに接続済み".into(),
                Some(Err(error)) => format!("共有メモリを開けませんでした\n{error}"),
            })
            .dyn_style(|s| s.text_color(theme().text_muted)),
        )
        .child(
            checkbox(enabled, "手動視線を送信する")
                .disabled(move || !matches!(connection.get(), Some(Ok(())))),
        )
        .child(eye_panel("左目", left_u, left_v))
        .child(eye_panel("右目", right_u, right_v))
        .child(button("両目を中央に戻す").self_start().on_click(move |_| {
            for axis in [left_u, left_v, right_u, right_v] {
                axis.set(0.5);
            }
        }))
}

fn eye_panel(name: &'static str, u: Signal<f32>, v: Signal<f32>) -> Div {
    card()
        .gap(8.0_f32)
        .child(label(name))
        .child(axis_row("横 (左 = 0)", u))
        .child(axis_row("縦 (上 = 0)", v))
}

fn axis_row(name: &'static str, value: Signal<f32>) -> Div {
    div()
        .flex()
        .items_center()
        .gap(12.0_f32)
        .child(text(name).w(94.0_f32))
        .child(slider(value, 0.0, 1.0).flex_1())
        .child(text(move || format!("{:.2}", value.get())).w(36.0_f32))
}
