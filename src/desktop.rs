use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anti_webui::core::channel::ui_channel;
use anti_webui::prelude::*;
use rs_patches_manager::quad::DrawContext;
use rs_patches_manager::world::{ClientMode, LogSource, WorldMonitor, WorldStatus};

use crate::{dfr_panel, gaze_debug, quad_panel};

pub fn run(source: LogSource) -> Result<(), Box<dyn std::error::Error>> {
    App::new()
        .title("RS Patches Manager")
        .app_id("rs-patches-manager")
        .size(1120, 760)
        .run(move || main_view(source))
}

fn main_view(source: LogSource) -> Div {
    let dfr = dfr_panel::State::new();
    let gaze = gaze_debug::State::new();
    let (quad, quad_world) = quad_panel::panel();
    div()
        .size_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .p(24.0_f32)
        .gap(24.0_f32)
        .dyn_style(|s| s.bg(theme().surface_muted).text_color(theme().text))
        .child(world_view(source, quad_world))
        .child(dfr_panel::panel(dfr))
        .child(gaze_debug::panel(gaze))
        .child(quad)
}

fn world_view(source: LogSource, quad: mpsc::Sender<quad_panel::Command>) -> Div {
    let status = signal(None);
    let update = ui_channel(move |snapshot| status.set(Some(snapshot)));
    let (stop, wait) = mpsc::channel::<()>();
    on_cleanup(move || drop(stop));
    if let Err(error) = thread::Builder::new()
        .name("vrchat-log".into())
        .spawn(move || {
            let mut monitor = WorldMonitor::new(source);
            let mut last = None;
            loop {
                let snapshot = monitor
                    .poll()
                    .map(|world| (world, monitor.client_mode()))
                    .map_err(|error| error.to_string());
                if last.as_ref() != Some(&snapshot) {
                    let (world, context) = match &snapshot {
                        Ok((world, mode)) => {
                            let world = match world {
                                WorldStatus::InWorld(world) => Some(world.clone()),
                                _ => None,
                            };
                            (world, DrawContext::from_client_mode(*mode))
                        }
                        Err(_) => (None, None),
                    };
                    let _ = quad.send(quad_panel::Command::World(world, context));
                    update.send(snapshot.clone());
                    last = Some(snapshot);
                }
                if wait.recv_timeout(Duration::from_secs(1)) != Err(mpsc::RecvTimeoutError::Timeout)
                {
                    break;
                }
            }
        })
    {
        status.set(Some(Err(error.to_string())));
    }

    div()
        .flex()
        .flex_col()
        .gap(16.0_f32)
        .child(heading("VRChat のワールド"))
        .child(
            card()
                .gap(10.0_f32)
                .child(text("最新ログの状態").dyn_style(|s| s.text_color(theme().text_muted)))
                .child(
                    text(move || match status.get() {
                        None => "ログを確認中".into(),
                        Some(Ok((WorldStatus::WaitingForLog, _))) => {
                            "ログの作成を待っています".into()
                        }
                        Some(Ok((WorldStatus::OutsideWorld, _))) => {
                            "参加中のワールドはありません".into()
                        }
                        Some(Ok((WorldStatus::InWorld(world), _))) => world
                            .name
                            .unwrap_or_else(|| "ワールド名がログにありません".into()),
                        Some(Err(error)) => format!("ログを読み込めませんでした\n{error}"),
                    })
                    .text_size(20.0_f32)
                    .font_weight(FontWeight::SEMIBOLD),
                )
                .child(show(
                    move || matches!(status.get(), Some(Ok((WorldStatus::InWorld(_), _)))),
                    move || {
                        text(move || match status.get() {
                            Some(Ok((WorldStatus::InWorld(world), _))) => world.id,
                            _ => String::new(),
                        })
                        .dyn_style(|s| s.text_color(theme().text_muted))
                    },
                ))
                .child(show(
                    move || {
                        matches!(
                            status.get(),
                            Some(Ok((WorldStatus::OutsideWorld | WorldStatus::InWorld(_), _)))
                        )
                    },
                    move || {
                        text(move || match status.get() {
                            Some(Ok((_, ClientMode::Desktop))) => "デスクトップモード",
                            Some(Ok((_, ClientMode::Vr))) => "VR モード",
                            Some(Ok((_, ClientMode::VrInitializing))) => "VR 起動（初期化ログ）",
                            _ => "起動モード不明",
                        })
                    },
                )),
        )
}
