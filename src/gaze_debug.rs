use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use anti_webui::core::channel::ui_channel;
use anti_webui::prelude::*;
use rs_patches_manager::gaze::{GazeSample, GazeWriter, HEARTBEAT_INTERVAL};

pub struct State {
    connection: Signal<Option<Result<(), String>>>,
    enabled: Signal<bool>,
    synchronized: Signal<bool>,
    eyes: Signal<[[f32; 2]; 2]>,
}

const CENTER: [f32; 2] = [0.5, 0.5];
const MARKER_RADIUS: f32 = 8.0;

impl State {
    pub fn new() -> Self {
        let connection = signal(None);
        let enabled = signal(false);
        let synchronized = signal(false);
        let eyes = signal([CENTER; 2]);
        let send = start_writer(connection);

        effect(move || {
            if !matches!(connection.get(), Some(Ok(()))) {
                return;
            }
            let sample = if enabled.get() {
                let [[left_u, left_v], [right_u, right_v]] = eyes.get();
                GazeSample::Tracked {
                    u: [left_u, right_u],
                    v: [left_v, right_v],
                }
            } else {
                GazeSample::Unavailable
            };
            let _ = send.send(Some(sample));
        });

        Self {
            connection,
            enabled,
            synchronized,
            eyes,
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
        synchronized,
        eyes,
    } = state;
    let sync_toggle = Binding::new(
        move || synchronized.get(),
        move |sync| {
            if sync {
                eyes.update(|positions| positions[1] = positions[0]);
            }
            synchronized.set(sync);
        },
    );
    let eye = |index| {
        Binding::new(
            move || eyes.get()[index],
            move |point| {
                let sync = synchronized.get_untracked();
                eyes.update(|positions| {
                    if sync {
                        *positions = [point; 2];
                    } else {
                        positions[index] = point;
                    }
                });
            },
        )
    };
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
            div()
                .flex()
                .flex_wrap()
                .gap(16.0_f32)
                .child(
                    checkbox(enabled, "手動視線を送信する")
                        .disabled(move || !matches!(connection.get(), Some(Ok(())))),
                )
                .child(checkbox(sync_toggle, "左右の目を同期する")),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(14.0_f32)
                .child(eye_panel("左目", eye(0)))
                .child(eye_panel("右目", eye(1))),
        )
        .child(
            button("両目を中央に戻す")
                .self_start()
                .on_click(move |_| eyes.set([CENTER; 2])),
        )
}

fn eye_panel(name: &'static str, position: Binding<[f32; 2]>) -> Div {
    let before_drag = signal(CENTER);
    card()
        .gap(8.0_f32)
        .child(label(name))
        .child(
            div()
                .size(180.0_f32)
                .flex_none()
                .relative()
                .rounded(8.0_f32)
                .border(1.0_f32)
                .sheet(|| {
                    let t = theme();
                    Sheet::new(|s| s.bg(t.surface_muted).border_color(t.border))
                        .focus_visible(|s| s.border_color(t.focus_ring))
                        .into()
                })
                .cursor(CursorIcon::Crosshair)
                .select_none()
                .focusable()
                .access(move |a| a.label(format!("{name}の視線位置")))
                .grab_threshold(0.0)
                .on_grab(move |g| {
                    match g.phase {
                        GrabPhase::Start => before_drag.set(position.get_untracked()),
                        GrabPhase::Move => {}
                        GrabPhase::End => return,
                        GrabPhase::Cancel => {
                            position.set(before_drag.get_untracked());
                            return;
                        }
                    }
                    let inset = MARKER_RADIUS * window_scale().as_f64() as f32;
                    let u = (g.local.x - inset) / (g.rect.width as f32 - 2.0 * inset).max(1.0);
                    let v = (g.local.y - inset) / (g.rect.height as f32 - 2.0 * inset).max(1.0);
                    position.set([u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)]);
                })
                .on_key_down(move |e| {
                    let [u, v] = position.get_untracked();
                    let next = match e.key {
                        Key::Named(NamedKey::ArrowLeft) => [u - 0.05, v],
                        Key::Named(NamedKey::ArrowRight) => [u + 0.05, v],
                        Key::Named(NamedKey::ArrowUp) => [u, v - 0.05],
                        Key::Named(NamedKey::ArrowDown) => [u, v + 0.05],
                        _ => return,
                    };
                    e.prevent_default();
                    position.set(next.map(|axis| axis.clamp(0.0, 1.0)));
                })
                .child(
                    div()
                        .absolute()
                        .top(pct(50.0))
                        .w_full()
                        .h(1.0_f32)
                        .pointer_events_none()
                        .dyn_style(|s| s.bg(theme().border)),
                )
                .child(
                    div()
                        .absolute()
                        .left(pct(50.0))
                        .h_full()
                        .w(1.0_f32)
                        .pointer_events_none()
                        .dyn_style(|s| s.bg(theme().border)),
                )
                .child(
                    div()
                        .absolute()
                        .inset(MARKER_RADIUS)
                        .pointer_events_none()
                        .child(
                            div()
                                .absolute()
                                .size(2.0 * MARKER_RADIUS)
                                .rounded(MARKER_RADIUS)
                                .translate(-MARKER_RADIUS, -MARKER_RADIUS)
                                .dyn_style(move |s| {
                                    let [u, v] = position.get();
                                    s.left(pct(u * 100.0))
                                        .top(pct(v * 100.0))
                                        .bg(theme().accent)
                                }),
                        ),
                ),
        )
        .child(
            text(move || {
                let [u, v] = position.get();
                format!("X {u:.2}  Y {v:.2}")
            })
            .dyn_style(|s| s.text_color(theme().text_muted)),
        )
}
