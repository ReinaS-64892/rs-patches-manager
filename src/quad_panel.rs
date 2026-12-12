use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use anti_webui::core::channel::ui_channel;
use anti_webui::prelude::*;
use rs_patches_manager::config;
use rs_patches_manager::quad::{
    Analysis, AnalysisStatus, ApprovalSource, IPC_ROOT, Ipc, Report, Settings, Targets,
};
use rs_patches_manager::world::World;

pub enum Command {
    World(Option<World>),
    Settings(Settings),
    Hide(String),
    HideApproved(u64, ApprovalSource, String),
    Approve(String, String, String),
    Stop,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Snapshot {
    status: String,
    analysis_status: AnalysisStatus,
    candidates: Vec<(String, Report, bool)>,
    approved: Vec<ApprovedRow>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApprovedFilter {
    CurrentWorld,
    All,
    Other,
}

#[derive(Clone, PartialEq, Eq)]
struct ApprovedRow {
    generation: u64,
    source: ApprovalSource,
    report: Report,
    current_world: bool,
    can_hide: bool,
    hidden: bool,
}

fn toggle_hide(hidden: &mut BTreeMap<String, Report>, report: &Report) {
    if hidden.remove(report.draw_key()).is_none() {
        hidden.insert(report.draw_key().to_owned(), report.clone());
    }
}

pub fn panel() -> (Div, Sender<Command>) {
    let defaults = Settings::default();
    let enabled = signal(defaults.enabled);
    let analysis = signal(defaults.analysis);
    let distance = signal(defaults.distance);
    let approved_filter = signal(ApprovedFilter::CurrentWorld);
    let snapshot = signal(Snapshot::default());
    let update = ui_channel(move |next| snapshot.set(next));
    let (send, receive) = mpsc::channel();
    let worker = thread::Builder::new().name("qs-ipc".into()).spawn(move || {
        let result = (|| -> std::io::Result<()> {
            let mut ipc = Ipc::open(Path::new(IPC_ROOT))?;
            let mut targets = Targets::load(&config::path()?)?;
            let mut settings = Settings::default();
            let mut world: Option<World> = None;
            let mut hidden = BTreeMap::new();
            let mut approved = BTreeSet::new();
            let mut suggestions: BTreeMap<String, Report> = BTreeMap::new();
            let mut generation = 0u64;
            let mut previous = Snapshot::default();
            loop {
                let analysis_status = ipc.analysis_status();
                let mut status = None;
                let mut reset = false;
                match receive.recv_timeout(Duration::from_millis(200)) {
                    Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
                    Ok(Command::World(next)) => {
                        reset = world.as_ref().map(|w| &w.id) != next.as_ref().map(|w| &w.id);
                        world = next;
                    }
                    Ok(Command::Settings(next)) => {
                        settings = next;
                    }
                    Ok(Command::Hide(key)) => {
                        if analysis_status.is_active()
                            && let Some(report) = suggestions.get(&key)
                        {
                            toggle_hide(&mut hidden, report);
                        }
                    }
                    Ok(Command::HideApproved(row_generation, source, name)) => {
                        if row_generation == generation
                            && analysis_status.is_active()
                            && let Some((_, report)) =
                                targets.approved().find(|(origin, report)| {
                                    *origin == source
                                        && report.name == name
                                        && report.for_world(world.as_ref())
                                })
                        {
                            toggle_hide(&mut hidden, report);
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
                                    hidden.remove(report.draw_key());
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
                let analysis_status = ipc.analysis_status();
                if !analysis_status.is_active() {
                    hidden.clear();
                    suggestions.clear();
                }
                let active = targets.active(world.as_ref());
                let debug_hide: Vec<_> = hidden.values().cloned().collect();
                let result = ipc.publish(settings, &active, &debug_hide, analysis_status);
                if result.is_ok() && analysis_status.is_active() {
                    suggestions = ipc
                        .suggestions()?
                        .into_iter()
                        .filter(|report| !approved.contains(&report.name))
                        .map(|report| (format!("{generation}:{}", report.name), report))
                        .collect();
                }
                let send_count = if settings.enabled && settings.distance {
                    active
                        .iter()
                        .filter(|report| !hidden.contains_key(report.draw_key()))
                        .count()
                } else {
                    0
                };
                let mut approved_rows: Vec<_> = targets
                    .approved()
                    .map(|(source, report)| {
                        let applicable = report.for_world(world.as_ref());
                        ApprovedRow {
                            generation,
                            source,
                            report: report.clone(),
                            current_world: report.matches_world(world.as_ref()),
                            can_hide: applicable && analysis_status.is_active(),
                            hidden: applicable && hidden.contains_key(report.draw_key()),
                        }
                    })
                    .collect();
                approved_rows.sort_by_key(|row| !row.current_world);
                let next = Snapshot {
                    analysis_status,
                    status: status.unwrap_or_else(|| match result {
                        Ok(()) => format!("IPC で送信した再分割対象 {send_count} 件"),
                        Err(error) => format!("QS IPC を更新できませんでした ({error})"),
                    }),
                    candidates: suggestions
                        .iter()
                        .map(|(key, report)| {
                            (
                                key.clone(),
                                report.clone(),
                                hidden.contains_key(report.draw_key()),
                            )
                        })
                        .collect(),
                    approved: approved_rows,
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
    let approved_actions = send.clone();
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
                    .child(text(move || match snapshot.get().analysis_status {
                        AnalysisStatus::Waiting => "解析状態を待機中",
                        AnalysisStatus::Disabled => "解析は無効 (DXVK_QS_ANALYSIS=1 で起動)",
                        AnalysisStatus::Active(Analysis::Primitive) => "解析中 (Primitive)",
                        AnalysisStatus::Active(Analysis::Full) => "解析中 (Full)",
                    }))
                    .child(show(
                        move || snapshot.get().analysis_status.is_active(),
                        move || {
                            select(
                                analysis,
                                vec![
                                    (Analysis::Primitive, "Primitive".into()),
                                    (Analysis::Full, "Full".into()),
                                ],
                            )
                        },
                    ))
                    .child(text(move || snapshot.get().status))
                    .child(label("承認済み対象"))
                    .child(select(
                        approved_filter,
                        vec![
                            (ApprovedFilter::CurrentWorld, "今いるワールド".into()),
                            (ApprovedFilter::All, "すべて".into()),
                            (ApprovedFilter::Other, "その他すべて".into()),
                        ],
                    ))
                    .child(show(
                        move || !snapshot.get().analysis_status.is_active(),
                        move || text("一時非表示は解析中に使えます。"),
                    ))
                    .child(for_each(
                        move || {
                            let filter = approved_filter.get();
                            snapshot
                                .get()
                                .approved
                                .into_iter()
                                .filter(|row| match filter {
                                    ApprovedFilter::CurrentWorld => row.current_world,
                                    ApprovedFilter::All => true,
                                    ApprovedFilter::Other => !row.current_world,
                                })
                                .collect()
                        },
                        |row| {
                            (
                                row.generation,
                                row.source == ApprovalSource::User,
                                row.report.name.clone(),
                                row.current_world,
                                row.can_hide,
                                row.hidden,
                            )
                        },
                        move |row| {
                            let send = approved_actions.clone();
                            let source = match row.source {
                                ApprovalSource::Bundled => "同梱",
                                ApprovalSource::User => "ユーザー",
                            };
                            let world_name = row.report.world_name();
                            let world = world_name.unwrap_or("ワールド指定なし");
                            let status = if row.hidden {
                                " / 一時非表示"
                            } else if !row.current_world && world_name.is_some() {
                                " / 別ワールド"
                            } else {
                                ""
                            };
                            let name = row.report.name.clone();
                            div()
                                .flex()
                                .flex_col()
                                .gap(4.0_f32)
                                .child(text(format!(
                                    "[{source}] {world} / {}{status}",
                                    row.report.shape()
                                )))
                                .child(text(row.report.name).text_size(11.0_f32))
                                .child(
                                    button(if row.hidden {
                                        "承認済みに戻す"
                                    } else {
                                        "一時非表示に移す"
                                    })
                                    .disabled(move || !row.can_hide)
                                    .on_click(move |_| {
                                        let _ = send.send(Command::HideApproved(
                                            row.generation,
                                            row.source,
                                            name.clone(),
                                        ));
                                    }),
                                )
                        },
                    ))
                    .child(show(
                        move || !snapshot.get().candidates.is_empty(),
                        move || label("解析候補"),
                    ))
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
