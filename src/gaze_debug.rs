use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use anti_webui::core::channel::ui_channel;
use anti_webui::prelude::*;
use rs_patches_manager::eye_tracking::EyeTracker;
use rs_patches_manager::gaze::{EyePositions, GazeInput, GazeWriter, HEARTBEAT_INTERVAL};

pub struct State {
    connection: Signal<Option<Result<(), String>>>,
    enabled: Signal<bool>,
    synchronized: Signal<bool>,
    eyes: Signal<EyePositions>,
    input: Signal<GazeInput>,
}

const CENTER: [f32; 2] = [0.5, 0.5];
const MARKER_RADIUS: f32 = 8.0;

impl State {
    pub fn new() -> Self {
        let connection = signal(None);
        let enabled = signal(false);
        let synchronized = signal(false);
        let eyes = signal([CENTER; 2]);
        let input = signal(GazeInput::Unset);
        let send = start_writer(connection, input);

        effect(move || {
            if !matches!(connection.get(), Some(Ok(()))) {
                return;
            }
            let _ = send.send(Command::Manual(enabled.get().then(|| eyes.get())));
        });

        Self {
            connection,
            enabled,
            synchronized,
            eyes,
            input,
        }
    }
}

enum Command {
    Manual(Option<EyePositions>),
    Stop,
}

fn start_writer(
    connection: Signal<Option<Result<(), String>>>,
    input: Signal<GazeInput>,
) -> mpsc::Sender<Command> {
    let update = ui_channel(move |result| connection.set(Some(result)));
    let update_input = ui_channel(move |value| input.set(value));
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
                    Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                    _ => {}
                }
            };
            update.send(Ok(()));
            let tracking = EyeTracker::start()
                .map_err(|error| eprintln!("OpenXR eye tracking: {error}"))
                .ok();
            let mut manual = None;
            let mut previous = GazeInput::Unset;
            loop {
                match receive.recv_timeout(HEARTBEAT_INTERVAL) {
                    Ok(Command::Manual(value)) => manual = value,
                    Err(RecvTimeoutError::Timeout) => {}
                    Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                }
                let value =
                    GazeInput::select(manual, tracking.as_ref().and_then(EyeTracker::positions));
                writer.publish(value.sample());
                if value != previous {
                    update_input.send(value);
                    previous = value;
                }
            }
        });
    match worker {
        Ok(worker) => {
            let stop = send.clone();
            on_cleanup(move || {
                let _ = stop.send(Command::Stop);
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
        input,
    } = state;
    let displayed = move || {
        if enabled.get() {
            Some(eyes.get())
        } else {
            input.get().positions()
        }
    };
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
            move || displayed().map_or(CENTER, |positions| positions[index]),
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
        .child(text(move || match input.get() {
            GazeInput::Unset => "入力元: 未設定",
            GazeInput::Manual(_) => "入力元: 手動設定",
            GazeInput::EyeTracking(_) => "入力元: アイトラッキング",
        }))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(16.0_f32)
                .child(
                    checkbox(enabled, "手動視線を送信する")
                        .disabled(move || !matches!(connection.get(), Some(Ok(())))),
                )
                .child(
                    checkbox(sync_toggle, "左右の目を同期する").disabled(move || !enabled.get()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(14.0_f32)
                .child(eye_panel("左目", eye(0), enabled, move || {
                    displayed().is_some()
                }))
                .child(eye_panel("右目", eye(1), enabled, move || {
                    displayed().is_some()
                })),
        )
        .child(
            button("両目を中央に戻す")
                .self_start()
                .disabled(move || !enabled.get())
                .on_click(move |_| eyes.set([CENTER; 2])),
        )
}

fn eye_panel(
    name: &'static str,
    position: Binding<[f32; 2]>,
    manual: Signal<bool>,
    visible: impl Fn() -> bool + Copy + 'static,
) -> Div {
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
                .dyn_style(move |s| {
                    s.cursor(if manual.get() {
                        CursorIcon::Crosshair
                    } else {
                        CursorIcon::Default
                    })
                })
                .select_none()
                .focusable()
                .disabled(move || !manual.get())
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
                                        .opacity(if visible() { 1.0_f32 } else { 0.0 })
                                }),
                        ),
                ),
        )
        .child(
            text(move || {
                if !visible() {
                    return "X —  Y —".into();
                }
                let [u, v] = position.get();
                format!("X {u:.2}  Y {v:.2}")
            })
            .dyn_style(|s| s.text_color(theme().text_muted)),
        )
}
