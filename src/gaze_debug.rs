use std::io;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;

use anti_webui::prelude::*;
use rs_patches_manager::gaze::{GazeSample, GazeWriter, HEARTBEAT_INTERVAL};

pub fn run(mut writer: GazeWriter) -> Result<(), Box<dyn std::error::Error>> {
    let (send, receive) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("gaze-debug".into())
        .spawn(move || {
            let mut sample = GazeSample::Unavailable;
            loop {
                match receive.recv_timeout(HEARTBEAT_INTERVAL) {
                    Ok(Some(value)) => sample = value,
                    Err(RecvTimeoutError::Timeout) => {}
                    Ok(None) | Err(RecvTimeoutError::Disconnected) => break,
                }
                writer.publish(sample);
            }
        })?;
    let ui_send = send.clone();
    let result = App::new()
        .title("RS Patches Manager — 視線デバッグ")
        .app_id("rs-patches-manager-gaze-debug")
        .size(540, 440)
        .run(move || debug_panel(ui_send));
    let _ = send.send(None);
    worker
        .join()
        .map_err(|_| io::Error::other("視線の送信処理が異常終了しました"))?;
    result
}

fn debug_panel(send: Sender<Option<GazeSample>>) -> Div {
    let enabled = signal(false);
    let left_u = signal(0.5_f32);
    let left_v = signal(0.5_f32);
    let right_u = signal(0.5_f32);
    let right_v = signal(0.5_f32);

    effect(move || {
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

    div()
        .size_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .p(24.0_f32)
        .gap(14.0_f32)
        .dyn_style(|s| s.bg(theme().surface_muted).text_color(theme().text))
        .child(heading("視線デバッグ"))
        .child(checkbox(enabled, "手動視線を送信する"))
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
