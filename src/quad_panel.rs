use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use anti_webui::core::channel::ui_channel;
use anti_webui::prelude::*;
use rs_patches_manager::config;
use rs_patches_manager::quad::{Analysis, IPC_ROOT, Ipc, Report, Settings, Targets};
use rs_patches_manager::world::World;

pub enum Command {
    World(Option<World>),
    Settings(Settings),
    Hide(String),
    Approve(String, String, String),
    Stop,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Snapshot {
    status: String,
    candidates: Vec<(String, Report, bool)>,
}

pub fn panel() -> (Div, Sender<Command>) {
    let defaults = Settings::default();
    let enabled = signal(defaults.enabled);
    let analysis = signal(defaults.analysis);
    let distance = signal(defaults.distance);
    let snapshot = signal(Snapshot::default());
    let update = ui_channel(move |next| snapshot.set(next));
    let (send, receive) = mpsc::channel();
    let worker = thread::Builder::new().name("qs-ipc".into()).spawn(move || {
        let result = (|| -> std::io::Result<()> {
            let mut ipc = Ipc::open(Path::new(IPC_ROOT))?;
            let mut targets = Targets::load(&config::path()?)?;
            let mut settings = Settings::default();
            let mut world: Option<World> = None;
            let mut hidden = BTreeSet::new();
            let mut approved = BTreeSet::new();
            let mut suggestions: BTreeMap<String, Report> = BTreeMap::new();
            let mut generation = 0u64;
            let mut previous = Snapshot::default();
            loop {
                let mut status = None;
                let mut reset = false;
                match receive.recv_timeout(Duration::from_millis(200)) {
                    Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                    Ok(Command::World(next)) => {
                        reset = world.as_ref().map(|w| &w.id) != next.as_ref().map(|w| &w.id);
                        world = next;
                    }
                    Ok(Command::Settings(next)) => {
                        reset =
                            settings.enabled != next.enabled || settings.analysis != next.analysis;
                        settings = next;
                    }
                    Ok(Command::Hide(key)) => {
                        if settings.enabled
                            && settings.analysis != Analysis::Off
                            && suggestions.contains_key(&key)
                            && !hidden.remove(&key)
                        {
                            hidden.insert(key);
                        }
                    }
                    Ok(Command::Approve(key, world_size, split_size)) => {
                        if let Some(report) = suggestions.get(&key) {
                            match report
                                .with_manual_sizes(&world_size, &split_size)
                                .and_then(|report| targets.approve(&report, world.as_ref()))
                            {
                                Ok(()) => {
                                    approved.insert(report.name.clone());
                                    hidden.remove(&key);
                                    status = Some("承認済み対象を保存しました".into());
                                }
                                Err(error) => {
                                    status = Some(format!(
                                        "承認済み対象を保存できませんでした ({error})"
                                    ))
                                }
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if reset {
                    generation += 1;
                    hidden.clear();
                    approved.clear();
                    suggestions.clear();
                    ipc.reset_session();
                }
                let active = targets.active(world.as_ref());
                let debug_hide: Vec<_> = hidden
                    .iter()
                    .filter_map(|key| suggestions.get(key))
                    .cloned()
                    .collect();
                let result = ipc.publish(settings, &active, &debug_hide);
                if result.is_ok() && settings.enabled && settings.analysis != Analysis::Off {
                    suggestions = ipc
                        .suggestions()?
                        .into_iter()
                        .filter(|report| !approved.contains(&report.name))
                        .map(|report| (format!("{generation}:{}", report.name), report))
                        .collect();
                }
                let next = Snapshot {
                    status: status.unwrap_or_else(|| match result {
                        Ok(()) => format!("現在の再分割対象 {} 件", active.len()),
                        Err(error) => format!("QS IPC を更新できませんでした ({error})"),
                    }),
                    candidates: suggestions
                        .iter()
                        .map(|(key, report)| (key.clone(), report.clone(), hidden.contains(key)))
                        .collect(),
                };
                if next != previous {
                    update.send(next.clone());
                    previous = next;
                }
            }
        })();
        if let Err(error) = result {
            update.send(Snapshot {
                status: format!("QS IPC を利用できません ({error})"),
                ..Snapshot::default()
            });
        }
    });
    if let Ok(worker) = worker {
        let stop = send.clone();
        on_cleanup(move || {
            let _ = stop.send(Command::Stop);
            let _ = worker.join();
        });
    }
    let settings_send = send.clone();
    effect(move || {
        let _ = settings_send.send(Command::Settings(Settings {
            enabled: enabled.get(),
            analysis: analysis.get(),
            distance: distance.get(),
        }));
    });

    let actions = send.clone();
    let view =
        div()
            .flex()
            .flex_col()
            .gap(14.0_f32)
            .child(heading("DXVK-Quad subdivision"))
            .child(
                card()
                    .gap(12.0_f32)
                    .child(checkbox(enabled, "Quad subdivision を有効にする"))
                    .child(checkbox(distance, "距離に応じて再分割する"))
                    .child(label("解析モード"))
                    .child(select(
                        analysis,
                        vec![
                            (Analysis::Off, "無効".into()),
                            (Analysis::Primitive, "Primitive".into()),
                            (Analysis::Full, "Full".into()),
                        ],
                    ))
                    .child(text(move || snapshot.get().status))
                    .child(for_each(
                        move || snapshot.get().candidates,
                        |(key, _, hidden)| (key.clone(), *hidden),
                        move |(key, report, hidden)| {
                            let hide = actions.clone();
                            let hide_key = key.clone();
                            let approve = actions.clone();
                            let size = signal(String::new());
                            let split = signal(String::new());
                            let shape = report
                                .text
                                .lines()
                                .find_map(|line| line.strip_prefix("# Shape: "))
                                .unwrap_or("Plane")
                                .to_owned();
                            div()
                                .flex()
                                .flex_col()
                                .gap(6.0_f32)
                                .child(text(shape))
                                .child(text(report.name).text_size(11.0_f32))
                                .child(label("手動ワールドサイズ / 分割幅 (m、任意)"))
                                .child(
                                    div()
                                        .flex()
                                        .gap(8.0_f32)
                                        .child(text_field(size).w(100.0_f32))
                                        .child(text_field(split).w(100.0_f32)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap(8.0_f32)
                                        .child(
                                            button(if hidden {
                                                "非表示を解除"
                                            } else {
                                                "描画を非表示"
                                            })
                                            .on_click(move |_| {
                                                let _ = hide.send(Command::Hide(hide_key.clone()));
                                            }),
                                        )
                                        .child(button("承認して保存").on_click(move |_| {
                                            let _ = approve.send(Command::Approve(
                                                key.clone(),
                                                size.get(),
                                                split.get(),
                                            ));
                                        })),
                                )
                        },
                    )),
            );
    (view, send)
}
