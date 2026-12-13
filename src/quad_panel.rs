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
    SetHidden(String, bool),
    Exclude(String),
    RestoreExcluded(u64),
    Batch(BatchAction, Vec<String>),
    HideApproved(u64, ApprovalSource, String),
    ReturnToSuggestions(u64, String),
    Approve(String),
    SaveSubdivision(String, String, bool),
    Stop,
}

#[derive(Clone, Copy)]
pub enum BatchAction {
    ExcludeHidden,
    HideAll,
    RestoreAll,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Snapshot {
    status: String,
    analysis_status: AnalysisStatus,
    generation: u64,
    has_excluded: bool,
    candidates: Vec<(String, Report, bool)>,
    approved: Vec<ApprovedRow>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApprovedFilter {
    CurrentWorld,
    All,
    Choose,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum ApprovalWorld {
    World(String),
    Unspecified,
}

impl ApprovalWorld {
    fn matches(&self, report: &Report) -> bool {
        match self {
            Self::World(id) => report.world_id() == Some(id.as_str()),
            Self::Unspecified => report.world_id().is_none(),
        }
    }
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

fn exclude_candidate(
    excluded: &mut BTreeSet<String>,
    hidden: &mut BTreeMap<String, Report>,
    report: &Report,
) {
    excluded.insert(report.name.clone());
    hidden.remove(report.draw_key());
}

fn apply_candidate_batch<'a>(
    action: BatchAction,
    reports: impl Iterator<Item = &'a Report>,
    hidden: &mut BTreeMap<String, Report>,
    excluded: &mut BTreeSet<String>,
) {
    match action {
        BatchAction::ExcludeHidden => {
            let selected: Vec<_> = reports
                .filter(|report| hidden.contains_key(report.draw_key()))
                .collect();
            for report in selected {
                exclude_candidate(excluded, hidden, report);
            }
        }
        BatchAction::HideAll => {
            for report in reports {
                hidden.insert(report.draw_key().to_owned(), report.clone());
            }
        }
        BatchAction::RestoreAll => {
            for report in reports {
                hidden.remove(report.draw_key());
            }
        }
    }
}

fn refresh_suggestions(
    suggestions: &mut BTreeMap<String, Report>,
    order: &mut Vec<String>,
    generation: u64,
    reports: Vec<Report>,
) {
    let mut next = BTreeMap::new();
    for report in reports {
        let key = format!("{generation}:{}", report.name);
        if !suggestions.contains_key(&key) && !order.contains(&key) {
            order.push(key.clone());
        }
        next.insert(key, report);
    }
    order.retain(|key| next.contains_key(key));
    *suggestions = next;
}

pub fn panel() -> (Div, Sender<Command>) {
    let defaults = Settings::default();
    let enabled = signal(defaults.enabled);
    let analysis = signal(defaults.analysis);
    let distance = signal(defaults.distance);
    let detail_multiplier = signal(defaults.detail_multiplier);
    let detail_entry = signal(defaults.detail_multiplier.to_string());
    let entered_detail = move || {
        let value = detail_entry.with(|input| input.trim().parse::<f64>().ok())?;
        (0.01..=100.0).contains(&value).then_some(value)
    };
    let approved_filter = signal(ApprovedFilter::CurrentWorld);
    let world_selection = signal(None);
    let snapshot = signal(Snapshot::default());
    let selected = signal(None::<String>);
    let update = ui_channel(move |next| snapshot.set(next));
    let (send, receive) = mpsc::channel();
    let worker = thread::Builder::new().name("qs-ipc".into()).spawn(move || {
        let result = (|| -> std::io::Result<()> {
            let mut ipc = Ipc::open(Path::new(IPC_ROOT))?;
            let mut targets = Targets::load(&config::path()?)?;
            let mut settings = Settings::default();
            let mut world: Option<World> = None;
            let mut hidden = BTreeMap::new();
            let mut excluded = BTreeSet::new();
            let mut suggestions: BTreeMap<String, Report> = BTreeMap::new();
            let mut suggestion_order = Vec::new();
            let mut generation = 0u64;
            let mut previous = Snapshot::default();
            let mut feedback = None;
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
                    Ok(Command::SetHidden(key, hide)) => {
                        if analysis_status.is_active()
                            && let Some(report) = suggestions.get(&key)
                        {
                            if hide {
                                hidden.insert(report.draw_key().to_owned(), report.clone());
                            } else {
                                hidden.remove(report.draw_key());
                            }
                        }
                    }
                    Ok(Command::Exclude(key)) => {
                        if analysis_status.is_active()
                            && let Some(report) = suggestions.get(&key)
                        {
                            exclude_candidate(&mut excluded, &mut hidden, report);
                        }
                    }
                    Ok(Command::RestoreExcluded(row_generation)) => {
                        if row_generation == generation {
                            excluded.clear();
                        }
                    }
                    Ok(Command::Batch(action, keys)) => {
                        if analysis_status.is_active() {
                            apply_candidate_batch(
                                action,
                                keys.iter().filter_map(|key| suggestions.get(key)),
                                &mut hidden,
                                &mut excluded,
                            );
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
                    Ok(Command::ReturnToSuggestions(row_generation, name)) => {
                        if row_generation == generation && analysis_status.is_active() {
                            status = Some(match targets.return_to_suggestions(&name, world.as_ref(), &ipc) {
                                Ok(report) if targets.has_approval(&report, world.as_ref()) => {
                                    "ユーザー承認を解除しました。同じ描画に別の承認が残っています".into()
                                }
                                Ok(report) => {
                                    excluded.remove(&report.name);
                                    hidden.remove(report.draw_key());
                                    "解析候補に戻しました".into()
                                }
                                Err(error) => format!("解析候補に戻せませんでした ({error})"),
                            });
                        }
                    }
                    Ok(Command::Approve(key)) => {
                        if let Some(report) = suggestions.get(&key) {
                            status = Some(match targets.approve(report, world.as_ref()) {
                                Ok(()) => {
                                    hidden.remove(report.draw_key());
                                    "承認済み対象を保存しました".into()
                                }
                                Err(error) => {
                                    format!("承認済み対象を保存できませんでした ({error})")
                                }
                            });
                        }
                    }
                    Ok(Command::SaveSubdivision(name, world_size, force_model_origin)) => {
                        status = Some(
                            match targets.update_user_subdivision(&name, &world_size, force_model_origin) {
                                Ok(()) => "分割設定を保存しました".into(),
                                Err(error) => format!("分割設定を保存できませんでした ({error})"),
                            },
                        );
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                if reset {
                    feedback = None;
                    generation += 1;
                    hidden.clear();
                    excluded.clear();
                    suggestions.clear();
                    suggestion_order.clear();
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
                    let reports = ipc.suggestions(|report| {
                        !excluded.contains(&report.name)
                            && !targets.has_approval(report, world.as_ref())
                    })?;
                    refresh_suggestions(
                        &mut suggestions,
                        &mut suggestion_order,
                        generation,
                        reports,
                    );
                }
                let send_count = if settings.enabled && settings.distance {
                    active
                        .iter()
                        .filter(|report| !hidden.contains_key(report.draw_key()))
                        .count()
                } else {
                    0
                };
                let approved_rows: Vec<_> = targets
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
                if status.is_some() {
                    feedback = status;
                }
                let next = Snapshot {
                    analysis_status,
                    generation,
                    has_excluded: !excluded.is_empty(),
                    status: match result {
                        Ok(()) => feedback.as_ref().map_or_else(
                            || format!("IPC で送信した再分割対象 {send_count} 件"),
                            |message| format!("{message} / 再分割対象 {send_count} 件"),
                        ),
                        Err(error) => format!("QS IPC を更新できませんでした ({error})"),
                    },
                    candidates: suggestion_order
                        .iter()
                        .filter_map(|key| suggestions.get(key).map(|report| (key, report)))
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
            detail_multiplier: detail_multiplier.get(),
        }));
    });

    let settings_view = card()
        .gap(8.0_f32)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(12.0_f32)
                .child(checkbox(enabled, "Quad subdivision を有効にする"))
                .child(checkbox(distance, "原点からの距離に応じて再分割する"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(6.0_f32)
                        .child(text("再分割倍率"))
                        .child(text_field(detail_entry).w(72.0))
                        .child(text("倍"))
                        .child(
                            button("適用")
                                .disabled(move || {
                                    entered_detail()
                                        .is_none_or(|value| value == detail_multiplier.get())
                                })
                                .on_click(move |_| {
                                    if let Some(value) = entered_detail() {
                                        detail_multiplier.set(value);
                                    }
                                }),
                        )
                        .child(show(
                            move || entered_detail().is_none(),
                            move || text("0.01〜100 を入力"),
                        )),
                )
                .child(text(move || {
                    snapshot.with(|s| match s.analysis_status {
                        AnalysisStatus::Waiting => "解析状態を待機中",
                        AnalysisStatus::Disabled => "解析は無効 (DXVK_QS_ANALYSIS=1 で起動)",
                        AnalysisStatus::Active(Analysis::Primitive) => "解析中 (Primitive)",
                        AnalysisStatus::Active(Analysis::Full) => "解析中 (Full)",
                    })
                }))
                .child(show(
                    move || snapshot.with(|s| s.analysis_status.is_active()),
                    move || {
                        select(
                            analysis,
                            vec![
                                (Analysis::Primitive, "Primitive".into()),
                                (Analysis::Full, "Full".into()),
                            ],
                        )
                    },
                )),
        )
        .child(text(move || snapshot.with(|s| s.status.clone())));

    let view = div()
        .flex()
        .flex_col()
        .gap(14.0_f32)
        .child(heading("DXVK-Quad subdivision"))
        .child(settings_view)
        .child(
            div()
                .flex()
                .gap(12.0_f32)
                .child(candidate_details(snapshot, selected, send.clone()))
                .child(candidate_grid(snapshot, selected, send.clone())),
        )
        .child(approved_section(
            snapshot,
            approved_filter,
            world_selection,
            send.clone(),
        ));
    (view, send)
}

fn candidate_details(
    snapshot: Signal<Snapshot>,
    selected: Signal<Option<String>>,
    send: Sender<Command>,
) -> Div {
    let restore = send.clone();
    let batch = |caption, action| {
        let send = send.clone();
        button(caption)
            .disabled(move || {
                snapshot.with(|state| {
                    !state.analysis_status.is_active()
                        || !match action {
                            BatchAction::ExcludeHidden | BatchAction::RestoreAll => {
                                state.candidates.iter().any(|(_, _, hidden)| *hidden)
                            }
                            BatchAction::HideAll => {
                                state.candidates.iter().any(|(_, _, hidden)| !hidden)
                            }
                        }
                })
            })
            .on_click(move |_| {
                let keys = snapshot.with_untracked(|s| {
                    s.candidates.iter().map(|(key, _, _)| key.clone()).collect()
                });
                let _ = send.send(Command::Batch(action, keys));
            })
    };

    card()
        .w(320.0)
        .flex_none()
        .gap(8.0_f32)
        .child(label("一括操作"))
        .child(batch(
            "Hide 中の候補を候補外にする",
            BatchAction::ExcludeHidden,
        ))
        .child(
            button("候補外を元に戻す")
                .disabled(move || snapshot.with(|state| !state.has_excluded))
                .on_click(move |_| {
                    let generation = snapshot.with_untracked(|state| state.generation);
                    let _ = restore.send(Command::RestoreExcluded(generation));
                }),
        )
        .child(batch("候補をすべて Hide", BatchAction::HideAll))
        .child(batch("候補の Hide をすべて解除", BatchAction::RestoreAll))
        .child(label("選択中の候補"))
        .child(
            div()
                .h(234.0)
                .min_w(0.0)
                .overflow_scroll()
                .p(8.0_f32)
                .rounded(6.0_f32)
                .dyn_style(|s| s.bg(theme().surface_muted))
                .child(
                    text(move || {
                        let key = selected.get();
                        snapshot.with(|state| {
                            state
                                .candidates
                                .iter()
                                .find(|(id, _, _)| key.as_ref() == Some(id))
                                .map(|(_, report, _)| format!("{}\n\n{}", report.name, report.text))
                                .unwrap_or_else(|| {
                                    "一覧のハッシュを選ぶと詳細を表示します。".into()
                                })
                        })
                    })
                    .text_size(12.0_f32)
                    .whitespace_nowrap(),
                ),
        )
}

const HIDE_WIDTH: f32 = 56.0;
const CANDIDATE_ROW_HEIGHT: f32 = 40.0;
const HIDE_RANGE_LABEL: &str = "先頭からまとめて Hide";
const APPROVE_WIDTH: f32 = 110.0;
const HASH_WIDTH: f32 = 176.0;
const SIZE_WIDTH: f32 = 104.0;
const SHAPE_WIDTH: f32 = 112.0;
const EXCLUDE_WIDTH: f32 = 84.0;
const GRID_MIN_WIDTH: f32 =
    HIDE_WIDTH + APPROVE_WIDTH + SIZE_WIDTH + SHAPE_WIDTH + HASH_WIDTH + EXCLUDE_WIDTH + 46.0;

fn grid_row() -> Div {
    div()
        .flex()
        .items_center()
        .gap(6.0_f32)
        .px(8.0_f32)
        .flex_none()
}

fn hide_prefix_slider(
    snapshot: Signal<Snapshot>,
    preview: Signal<Option<(usize, usize)>>,
    viewport: NodeRef,
    send: Sender<Command>,
) -> Div {
    let drag_keys = std::cell::RefCell::new(Vec::new());
    let range = memo(move || {
        preview.get().unwrap_or_else(|| {
            snapshot.with(|state| {
                (
                    state
                        .candidates
                        .iter()
                        .take_while(|(_, _, hidden)| *hidden)
                        .count(),
                    state.candidates.len(),
                )
            })
        })
    });
    let fraction = move || {
        let (count, total) = range.get();
        count as f32 * 100.0 / total.max(1) as f32
    };
    let keyboard = send.clone();

    div()
        .absolute()
        .top(0)
        .bottom(0)
        .left(6)
        .w(16)
        .focusable()
        .select_none()
        .cursor(CursorIcon::NsResize)
        .hover(|s| s.bg(theme().hover))
        .focused(|s| s.bg(theme().selected))
        .disabled(move || {
            snapshot.with(|s| !s.analysis_status.is_active() || s.candidates.is_empty())
        })
        .access(move |a| {
            let (count, total) = range.get();
            a.role(Role::Slider)
                .label(HIDE_RANGE_LABEL)
                .description("ドラッグして、先頭から指定件数を非表示にします。")
                .value(count as f64, 0.0, total as f64)
                .step(1.0)
        })
        .grab_threshold(1.0)
        .on_grab(move |event| match event.phase {
            GrabPhase::Start => {
                *drag_keys.borrow_mut() = snapshot
                    .with_untracked(|s| s.candidates.iter().map(|(id, _, _)| id.clone()).collect());
            }
            GrabPhase::Move | GrabPhase::End => {
                let keys = drag_keys.borrow();
                let fraction = (event.local.y / event.rect.height.max(1) as f32).clamp(0.0, 1.0);
                let count = (fraction * keys.len() as f32).round() as usize;
                if event.phase == GrabPhase::End {
                    preview.set(None);
                    if count > 0 {
                        let _ =
                            send.send(Command::Batch(BatchAction::HideAll, keys[..count].to_vec()));
                    }
                } else {
                    preview.set(Some((count, keys.len())));
                    if let Some(rect) = viewport.logical_rect() {
                        let offset = viewport.scroll_offset().y;
                        let end = count as f32 * CANDIDATE_ROW_HEIGHT;
                        let start = (end - CANDIDATE_ROW_HEIGHT).max(0.0);
                        if start < offset {
                            viewport.scroll_to(0.0, start);
                        } else if end > offset + rect.height {
                            viewport.scroll_to(0.0, end - rect.height);
                        }
                    }
                }
            }
            GrabPhase::Cancel => preview.set(None),
        })
        .on_key_down(move |event| {
            let (count, total) = range.get();
            let next = match event.key {
                Key::Named(NamedKey::ArrowDown | NamedKey::ArrowRight) => (count + 1).min(total),
                Key::Named(NamedKey::End) => total,
                _ => return,
            };
            event.prevent_default();
            if next > count {
                let keys = snapshot.with_untracked(|state| {
                    state
                        .candidates
                        .iter()
                        .skip(count)
                        .take(next - count)
                        .map(|(id, _, _)| id.clone())
                        .collect()
                });
                let _ = keyboard.send(Command::Batch(BatchAction::HideAll, keys));
            }
        })
        .child(
            div()
                .absolute()
                .top(6)
                .bottom(6)
                .left(6)
                .w(4)
                .rounded(2.0_f32)
                .dyn_style(|s| s.bg(theme().border))
                .child(
                    div()
                        .absolute()
                        .top(0)
                        .w(4)
                        .rounded(2.0_f32)
                        .dyn_style(move |s| s.h(pct(fraction())).bg(theme().accent)),
                )
                .child(
                    div()
                        .absolute()
                        .left(-3)
                        .mt(-4.0_f32)
                        .w(10)
                        .h(8)
                        .rounded(4.0_f32)
                        .dyn_style(move |s| s.top(pct(fraction())).bg(theme().accent)),
                ),
        )
}

fn candidate_grid(
    snapshot: Signal<Snapshot>,
    selected: Signal<Option<String>>,
    send: Sender<Command>,
) -> Div {
    let height = signal(352.0_f32);
    let hide_preview = signal(None);
    let viewport = node_ref();
    let hide_slider = hide_prefix_slider(snapshot, hide_preview, viewport, send.clone());
    let drag_start = std::cell::Cell::new(0.0);
    let clamp_height = |value: f32| value.clamp(140.0, 840.0);
    let rows = for_each(
        move || snapshot.with(|s| s.candidates.clone()),
        |(id, report, _)| (id.clone(), report.text.clone()),
        move |(id, report, _)| {
            let hide = send.clone();
            let approve = send.clone();
            let exclude = send.clone();
            let checked_id = id.clone();
            let hide_id = id.clone();
            let approve_id = id.clone();
            let exclude_id = id.clone();
            let marked_id = id.clone();
            let checked = Binding::new(
                move || {
                    snapshot.with(|s| {
                        s.candidates
                            .iter()
                            .any(|(key, _, hidden)| key == &checked_id && *hidden)
                    })
                },
                move |value| {
                    let _ = hide.send(Command::SetHidden(hide_id.clone(), value));
                },
            );
            grid_row()
                .h(CANDIDATE_ROW_HEIGHT)
                .py(4.0_f32)
                .dyn_style(move |s| {
                    let t = theme();
                    s.border_b(1.0_f32).border_color(t.surface_muted).bg(
                        if selected.with(|key| key.as_ref() == Some(&marked_id)) {
                            t.selected
                        } else {
                            t.surface
                        },
                    )
                })
                .child(
                    div()
                        .w(HIDE_WIDTH)
                        .pl(17.0_f32)
                        .child(checkbox(checked, "")),
                )
                .child(button("承認に移動").w(APPROVE_WIDTH).on_click(move |_| {
                    let _ = approve.send(Command::Approve(approve_id.clone()));
                }))
                .child(
                    text(
                        report
                            .measured_size()
                            .map_or_else(|| "サイズ不明".into(), |size| format!("{size} m")),
                    )
                    .w(SIZE_WIDTH),
                )
                .child(text(report.shape()).w(SHAPE_WIDTH))
                .child(
                    button(report.short_hashes())
                        .flex_1()
                        .min_w(HASH_WIDTH)
                        .on_click(move |_| {
                            selected.set(Some(id.clone()));
                        }),
                )
                .child(button("候補外").w(EXCLUDE_WIDTH).on_click(move |_| {
                    let _ = exclude.send(Command::Exclude(exclude_id.clone()));
                }))
        },
    );

    card()
        .flex_1()
        .min_w(0.0)
        .gap(8.0_f32)
        .child(label(move || {
            let total = snapshot.with(|s| s.candidates.len());
            match hide_preview.get() {
                Some((count, _)) => format!("解析候補 {total} 件 / 先頭 {count} 件を Hide"),
                None => format!("解析候補 {total} 件"),
            }
        }))
        .child(
            div().min_w(0.0).overflow_x_scroll().child(
                div()
                    .flex()
                    .flex_col()
                    .min_w(GRID_MIN_WIDTH)
                    .child(
                        grid_row()
                            .py(7.0_f32)
                            .dyn_style(|s| {
                                s.bg(theme().surface_muted).text_color(theme().text_muted)
                            })
                            .child(text("Hide").w(HIDE_WIDTH))
                            .child(text("承認").w(APPROVE_WIDTH))
                            .child(text("サイズ").w(SIZE_WIDTH))
                            .child(text("種別").w(SHAPE_WIDTH))
                            .child(text("VS-FS-GEOME").flex_1().min_w(HASH_WIDTH))
                            .child(text("候補外").w(EXCLUDE_WIDTH)),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(
                                div()
                                    .node_ref(viewport)
                                    .flex()
                                    .flex_col()
                                    .overflow_y_scroll()
                                    .dyn_style(move |s| s.h(height.get()))
                                    .child(rows),
                            )
                            .child(hide_slider),
                    ),
            ),
        )
        .child(
            div()
                .h(24.0)
                .flex()
                .items_center()
                .justify_center()
                .focusable()
                .select_none()
                .cursor(CursorIcon::NsResize)
                .hover(|s| s.bg(theme().hover))
                .focused(|s| s.bg(theme().selected))
                .grab_threshold(1.0)
                .on_grab(move |event| match event.phase {
                    GrabPhase::Start => drag_start.set(height.get_untracked()),
                    GrabPhase::Move | GrabPhase::End => {
                        height.set(clamp_height(drag_start.get() + event.total.y));
                    }
                    GrabPhase::Cancel => height.set(drag_start.get()),
                })
                .on_key_down(move |event| {
                    let delta = match event.key {
                        Key::Named(NamedKey::ArrowUp) => -24.0,
                        Key::Named(NamedKey::ArrowDown) => 24.0,
                        _ => return,
                    };
                    event.prevent_default();
                    height.update(|value| *value = clamp_height(*value + delta));
                })
                .child(
                    text("一覧の高さを調整")
                        .text_size(11.0_f32)
                        .dyn_style(|s| s.text_color(theme().text_muted)),
                ),
        )
}

fn approval_world_options(rows: &[ApprovedRow]) -> Vec<(ApprovalWorld, String)> {
    let mut names = BTreeMap::new();
    for row in rows {
        let Some(id) = row.report.world_id() else {
            names.insert(ApprovalWorld::Unspecified, "ワールド指定なし");
            continue;
        };
        let name = row.report.world_name().unwrap_or(id);
        names
            .entry(ApprovalWorld::World(id.to_owned()))
            .and_modify(|old| {
                if *old == id || (name != id && name < *old) {
                    *old = name;
                }
            })
            .or_insert(name);
    }

    let mut options: Vec<_> = names
        .into_iter()
        .map(|(world, name)| (world, name.to_owned()))
        .collect();
    options.sort_by_cached_key(|(world, name)| {
        (world == &ApprovalWorld::Unspecified, name.to_lowercase())
    });
    options
}

fn approved_section(
    snapshot: Signal<Snapshot>,
    filter: Signal<ApprovedFilter>,
    world_selection: Signal<Option<ApprovalWorld>>,
    send: Sender<Command>,
) -> Div {
    let options = memo(move || snapshot.with(|state| approval_world_options(&state.approved)));
    let chosen_world = memo(move || {
        let selection = world_selection.get();
        let options = options.get();
        selection
            .filter(|world| options.iter().any(|(option, _)| option == world))
            .or_else(|| options.first().map(|(world, _)| world.clone()))
    });

    card()
        .gap(8.0_f32)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(10.0_f32)
                .child(label("承認済み対象"))
                .child(select(
                    filter,
                    vec![
                        (ApprovedFilter::CurrentWorld, "今いるワールド".into()),
                        (ApprovedFilter::All, "すべて".into()),
                        (ApprovedFilter::Choose, "えらぶ".into()),
                    ],
                ))
                .child(show(
                    move || filter.get() == ApprovedFilter::Choose,
                    move || {
                        dyn_view(move || {
                            let options = options.get();
                            if options.is_empty() {
                                return div().child(text("選べるワールドがありません"));
                            }
                            select(
                                Binding::new(
                                    move || chosen_world.get(),
                                    move |world| world_selection.set(world),
                                ),
                                options
                                    .into_iter()
                                    .map(|(world, name)| (Some(world), name))
                                    .collect(),
                            )
                            .access(|a| a.label("ワールドを選ぶ"))
                        })
                    },
                )),
        )
        .child(label("ユーザー承認済み"))
        .child(approved_list(
            snapshot,
            ApprovalSource::User,
            filter,
            chosen_world,
            send.clone(),
        ))
        .child(label("同梱の承認済み対象"))
        .child(approved_list(
            snapshot,
            ApprovalSource::Bundled,
            filter,
            chosen_world,
            send,
        ))
}

fn approved_list(
    snapshot: Signal<Snapshot>,
    source: ApprovalSource,
    filter: Signal<ApprovedFilter>,
    chosen_world: Memo<Option<ApprovalWorld>>,
    send: Sender<Command>,
) -> impl IntoView {
    for_each(
        move || {
            let filter = filter.get();
            let world = (filter == ApprovedFilter::Choose)
                .then(|| chosen_world.get())
                .flatten();
            let mut rows = snapshot.with(|s| {
                s.approved
                    .iter()
                    .filter(|row| {
                        row.source == source
                            && match filter {
                                ApprovedFilter::CurrentWorld => row.current_world,
                                ApprovedFilter::All => true,
                                ApprovedFilter::Choose => world
                                    .as_ref()
                                    .is_some_and(|world| world.matches(&row.report)),
                            }
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            });

            if filter == ApprovedFilter::All {
                rows.sort_by_cached_key(|row| {
                    (
                        row.report.world_id().is_none(),
                        row.report.world_name().map(str::to_lowercase),
                        row.report.name.clone(),
                    )
                });
            }
            rows
        },
        |row| {
            (
                row.generation,
                row.report.name.clone(),
                row.report.text.clone(),
                row.can_hide,
                row.hidden,
            )
        },
        move |row| {
            let hide = send.clone();
            let return_to_suggestions = send.clone();
            let return_name = row.report.name.clone();
            let save = send.clone();
            let hide_name = row.report.name.clone();
            let save_name = row.report.name.clone();
            let is_user = row.source == ApprovalSource::User;
            let world_size = row.report.manual_world_size().unwrap_or_default();
            let size_label = row
                .report
                .measured_size()
                .map(|value| format!("{value} m"))
                .or_else(|| (!world_size.is_empty()).then(|| format!("{world_size} m (手動)")))
                .unwrap_or_else(|| "サイズ不明".into());
            let size = signal(world_size.to_owned());
            let force_model_origin = signal(row.report.force_model_origin());
            let size_unknown = row.report.measured_size().is_none();
            div()
                .flex()
                .flex_col()
                .gap(6.0_f32)
                .p(8.0_f32)
                .dyn_style(|s| s.border_b(1.0_f32).border_color(theme().surface_muted))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(10.0_f32)
                        .child(text(
                            row.report
                                .world_name()
                                .unwrap_or("ワールド指定なし")
                                .to_owned(),
                        ))
                        .child(text(row.report.short_hashes()))
                        .child(text(row.report.shape()))
                        .child(text(size_label))
                        .child(
                            button(if row.hidden { "Hide を解除" } else { "Hide" })
                                .disabled(move || !row.can_hide)
                                .on_click(move |_| {
                                    let _ = hide.send(Command::HideApproved(
                                        row.generation,
                                        row.source,
                                        hide_name.clone(),
                                    ));
                                }),
                        )
                        .children(is_user.then(|| {
                            button("候補に戻す")
                                .disabled(move || !row.can_hide)
                                .on_click(move |_| {
                                    let _ =
                                        return_to_suggestions.send(Command::ReturnToSuggestions(
                                            row.generation,
                                            return_name.clone(),
                                        ));
                                })
                        })),
                )
                .children(is_user.then(|| {
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(8.0_f32)
                        .child(checkbox(force_model_origin, "モデル原点を使う"))
                        .child(show(
                            move || size_unknown || force_model_origin.get(),
                            move || {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(8.0_f32)
                                    .child(label("ワールドサイズ (m、任意)"))
                                    .child(text_field(size).w(100.0))
                            },
                        ))
                        .child(button("設定を保存").on_click(move |_| {
                            let _ = save.send(Command::SaveSubdivision(
                                save_name.clone(),
                                size.get(),
                                force_model_origin.get(),
                            ));
                        }))
                }))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use anti_webui::core::Ui;
    use anti_webui::core::event::{
        Modifiers, PointerButton, ScrollPhase, ScrollSource, WindowEvent,
    };
    use anti_webui::core::geometry::{PointF, Scale, SizeI};
    use anti_webui::core::tree::{NodeKind, with_doc};
    use std::time::Instant;

    #[test]
    fn refresh_appends_new_suggestions_without_reordering_visible_rows() {
        let report =
            |name| {
                Report::parse(
            name,
            &format!(
                "# Plane analysis report\n# Shape: Unity Quad\n# VS SHA-1: {}\n# PS SHA-1: {}\n\
                 # Geometry SHA-1: {}\n# Planar triangles: 2 / 2\n",
                "a".repeat(40), "b".repeat(40), "c".repeat(40),
            ),
        ).unwrap()
            };
        let mut order = Vec::new();
        let mut suggestions = BTreeMap::new();

        refresh_suggestions(
            &mut suggestions,
            &mut order,
            3,
            vec![report("z-first.conf"), report("m-second.conf")],
        );
        refresh_suggestions(
            &mut suggestions,
            &mut order,
            3,
            vec![
                report("a-third.conf"),
                report("m-second.conf"),
                report("z-first.conf"),
            ],
        );
        assert_eq!(
            order,
            ["3:z-first.conf", "3:m-second.conf", "3:a-third.conf"]
        );

        refresh_suggestions(
            &mut suggestions,
            &mut order,
            3,
            vec![
                report("a-third.conf"),
                report("b-fourth.conf"),
                report("z-first.conf"),
            ],
        );
        assert_eq!(
            order,
            ["3:z-first.conf", "3:a-third.conf", "3:b-fourth.conf"]
        );
    }

    #[test]
    fn batch_hide_and_restore_preserve_individually_hidden_approvals() {
        let temp = tempfile::tempdir().unwrap();
        let targets = Targets::load(&temp.path().join("config.json")).unwrap();
        let mut reports = targets.approved();
        let (_, approved) = reports.next().unwrap();
        let (_, candidate) = reports
            .find(|(_, report)| report.draw_key() != approved.draw_key())
            .unwrap();
        let mut hidden = BTreeMap::new();
        let mut excluded = BTreeSet::new();

        apply_candidate_batch(
            BatchAction::HideAll,
            std::iter::once(candidate),
            &mut hidden,
            &mut excluded,
        );
        assert_eq!(
            hidden.keys().map(String::as_str).collect::<Vec<_>>(),
            [candidate.draw_key()]
        );

        toggle_hide(&mut hidden, approved);
        apply_candidate_batch(
            BatchAction::RestoreAll,
            std::iter::once(candidate),
            &mut hidden,
            &mut excluded,
        );
        assert_eq!(
            hidden.keys().map(String::as_str).collect::<Vec<_>>(),
            [approved.draw_key()]
        );
    }

    #[test]
    fn approval_filter_sorts_all_rows_and_selects_one_world_in_both_lists() {
        let (send, _receive) = mpsc::channel();
        let mut handles = None;
        let zulu = "wrld_11111111-1111-1111-1111-111111111111";
        let alpha = "wrld_22222222-2222-2222-2222-222222222222";
        let mut ui = Ui::new(|| {
            let approved = [
                (ApprovalSource::User, Some((zulu, "Zulu user"))),
                (ApprovalSource::User, Some((alpha, "Alpha user"))),
                (ApprovalSource::User, None),
                (ApprovalSource::Bundled, Some((zulu, "Zulu bundled"))),
                (ApprovalSource::Bundled, Some((alpha, "Alpha bundled"))),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (source, world))| {
                let mut text = format!(
                    "# Plane analysis report\n# Shape: Unity Quad\n# VS SHA-1: {}\n# PS SHA-1: {}\n\
                     # Geometry SHA-1: {}\n# Planar triangles: 2 / 2\n",
                    "a".repeat(40), "b".repeat(40), "c".repeat(40),
                );
                if let Some((id, name)) = world {
                    text.push_str(&format!(
                        "# VRChat World Name: {name}\n# VRChat World URL: https://vrchat.com/home/world/{id}/info\n"
                    ));
                }
                ApprovedRow {
                    generation: 0,
                    source,
                    report: Report::parse(&format!("quad-{index}.conf"), &text).unwrap(),
                    current_world: world.is_some_and(|(id, _)| id == zulu),
                    can_hide: false,
                    hidden: false,
                }
            })
            .collect();
            let snapshot = signal(Snapshot {
                approved,
                ..Snapshot::default()
            });
            let filter = signal(ApprovedFilter::CurrentWorld);
            let selection = signal(None);
            handles = Some((filter, selection));
            approved_section(snapshot, filter, selection, send)
        });
        ui.handle_event(WindowEvent::Resized {
            size: SizeI::new(1120, 980),
            scale: Scale::ONE,
        });

        let (filter, selection) = handles.unwrap();
        let find = |label: &str| {
            with_doc(|doc| {
                doc.nodes.iter().find_map(|(id, node)| match &node.kind {
                    NodeKind::Text(text) if text.text == label => doc.window_rect(id),
                    _ => None,
                })
            })
        };
        let count_selects = || {
            with_doc(|doc| {
                doc.nodes
                    .iter()
                    .filter(
                        |(_, node)| matches!(&node.kind, NodeKind::Text(text) if text.text == "▾"),
                    )
                    .count()
            })
        };

        ui.update();
        assert_eq!(count_selects(), 1);
        assert!(find("候補に戻す").unwrap().x > find("Hide").unwrap().x);
        assert_eq!(
            with_doc(|doc| doc
                .nodes
                .iter()
                .filter(|(_, node)| {
                    matches!(&node.kind, NodeKind::Text(text) if text.text == "候補に戻す")
                })
                .count()),
            1
        );
        assert!(find("Zulu user").is_some() && find("Zulu bundled").is_some());
        assert!(find("Alpha user").is_none() && find("Alpha bundled").is_none());

        filter.set(ApprovedFilter::All);
        ui.update();
        assert_eq!(count_selects(), 1);
        assert!(find("Alpha user").unwrap().y < find("Zulu user").unwrap().y);
        assert!(find("Alpha bundled").unwrap().y < find("Zulu bundled").unwrap().y);
        assert!(find("ワールド指定なし").is_some());

        filter.set(ApprovedFilter::Choose);
        ui.update();
        assert_eq!(count_selects(), 2);
        assert!(find("Alpha user").is_some() && find("Alpha bundled").is_some());
        assert!(find("Zulu user").is_none() && find("Zulu bundled").is_none());
        selection.set(Some(ApprovalWorld::World(zulu.into())));
        ui.update();
        assert!(find("Zulu user").is_some() && find("Zulu bundled").is_some());
        assert!(find("Alpha user").is_none() && find("Alpha bundled").is_none());
    }

    #[test]
    fn candidate_grid_selects_a_report_and_sends_row_and_batch_actions() {
        let (send, receive) = mpsc::channel();
        let report = Report::parse(
            "quad-local.conf",
            &format!(
                "# Plane analysis report\n# Shape: Unity Quad\n# VS SHA-1: {}\n# PS SHA-1: {}\n\
                 # Geometry SHA-1: {}\n# Planar triangles: 2 / 2\n# World size unavailable\n",
                "a".repeat(40),
                "b".repeat(40),
                "c".repeat(40),
            ),
        )
        .unwrap();
        let detail = format!("{}\n\n{}", report.name, report.text);
        let mut snapshot_handle = None;
        let mut ui = Ui::new(|| {
            let snapshot = signal(Snapshot {
                analysis_status: AnalysisStatus::Active(Analysis::Full),
                generation: 3,
                candidates: vec![("3:quad-local.conf".into(), report.clone(), false)],
                ..Snapshot::default()
            });
            snapshot_handle = Some(snapshot);
            let selected = signal(None);
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .child(candidate_details(snapshot, selected, send.clone()))
                        .child(candidate_grid(snapshot, selected, send)),
                )
                .child(text("ユーザー承認済み"))
        });
        ui.handle_event(WindowEvent::Resized {
            size: SizeI::new(1120, 760),
            scale: Scale::ONE,
        });
        ui.handle_event(WindowEvent::Focused(true));
        ui.update();
        let _ = ui.paint(Instant::now());

        fn rect(label: &str) -> anti_webui::core::geometry::RectI {
            rect_below(label, i32::MIN)
        }

        fn rect_below(label: &str, top: i32) -> anti_webui::core::geometry::RectI {
            with_doc(|doc| {
                doc.nodes
                    .iter()
                    .filter_map(|(id, node)| match &node.kind {
                        NodeKind::Text(text) if text.text == label => doc.window_rect(id),
                        _ => None,
                    })
                    .filter(|rect| rect.y >= top)
                    .min_by_key(|rect| rect.y)
                    .unwrap_or_else(|| panic!("missing rendered text: {label}"))
            })
        }

        fn click(ui: &mut Ui, r: anti_webui::core::geometry::RectI) {
            let position = PointF::new(
                r.x as f32 + r.width as f32 / 2.0,
                r.y as f32 + r.height as f32 / 2.0,
            );
            ui.handle_event(WindowEvent::PointerMoved {
                position,
                modifiers: Modifiers::default(),
            });
            for pressed in [true, false] {
                ui.handle_event(WindowEvent::PointerButton {
                    position,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::default(),
                    time: 0,
                });
            }
            ui.update();
        }

        assert!(rect("一括操作").x < rect("Hide").x);
        assert!(rect("承認に移動").x < rect("サイズ不明").x);
        assert!(rect("サイズ不明").x < rect("Quad").x);
        assert!(rect("Quad").x < rect("aaaaaa-bbbbbb-cccccc").x);
        assert!(rect("aaaaaa-bbbbbb-cccccc").x < rect("候補外").x);
        click(&mut ui, rect("aaaaaa-bbbbbb-cccccc"));
        assert!(rect(&detail).x < rect("Hide").x);
        click(&mut ui, rect("候補をすべて Hide"));
        assert!(matches!(
            receive.try_recv(),
            Ok(Command::Batch(BatchAction::HideAll, keys)) if keys == ["3:quad-local.conf"]
        ));
        click(&mut ui, rect("承認に移動"));
        assert!(
            matches!(receive.try_recv(), Ok(Command::Approve(key)) if key == "3:quad-local.conf")
        );
        let header = rect("Hide");
        let exclude_header = rect_below("候補外", header.y);
        let exclude_button = rect_below("候補外", header.y + header.height);
        assert!(exclude_header.y < exclude_button.y);
        click(&mut ui, exclude_button);
        assert!(matches!(
            receive.try_recv(), Ok(Command::Exclude(key)) if key == "3:quad-local.conf"
        ));
        let snapshot = snapshot_handle.unwrap();
        click(&mut ui, rect("候補外を元に戻す"));
        assert!(receive.try_recv().is_err());
        snapshot.update(|state| state.has_excluded = true);
        ui.update();
        click(&mut ui, rect("候補外を元に戻す"));
        assert!(matches!(
            receive.try_recv(),
            Ok(Command::RestoreExcluded(3))
        ));
        let footer = rect("ユーザー承認済み");
        snapshot.update(|state| {
            state.candidates.extend((0..40).map(|index| {
                let mut next = report.clone();
                next.name = format!("quad-{index}.conf");
                next.text = next.text.replace(
                    "World size unavailable",
                    &format!("Measured span (m): {}", 100 + index),
                );
                let next = Report::parse(&next.name, &next.text).unwrap();
                (format!("3:{}", next.name), next, false)
            }));
        });
        ui.update();
        assert_eq!(rect("ユーザー承認済み").y, footer.y);
        let first_row = rect("サイズ不明");
        ui.handle_event(WindowEvent::Scroll {
            position: PointF::new(first_row.x as f32 + 5.0, first_row.y as f32 + 5.0),
            delta_x: 0.0,
            delta_y: 90.0,
            modifiers: Modifiers::default(),
            source: ScrollSource::Unknown,
            phase: ScrollPhase::Single,
            time: 0,
        });
        ui.update();
        assert!(rect("サイズ不明").y < first_row.y);
        assert_eq!(rect("Hide").y, header.y);
        assert_eq!(rect("ユーザー承認済み").y, footer.y);

        let grip = rect("一覧の高さを調整");
        let position = PointF::new(grip.x as f32 + 5.0, grip.y as f32 + 5.0);
        ui.handle_event(WindowEvent::PointerMoved {
            position,
            modifiers: Modifiers::default(),
        });
        ui.handle_event(WindowEvent::PointerButton {
            position,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::default(),
            time: 0,
        });
        let end = PointF::new(position.x, position.y + 80.0);
        ui.handle_event(WindowEvent::PointerMoved {
            position: end,
            modifiers: Modifiers::default(),
        });
        ui.handle_event(WindowEvent::PointerButton {
            position: end,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::default(),
            time: 0,
        });
        ui.update();
        assert!((rect("ユーザー承認済み").y - footer.y - 80).abs() <= 1);

        let right_column = rect_below("候補外", header.y).x;
        ui.handle_event(WindowEvent::Resized {
            size: SizeI::new(1230, 760),
            scale: Scale::ONE,
        });
        ui.update();
        assert!(rect_below("候補外", header.y).x > right_column);

        let slider = accessibility::snapshot()
            .nodes
            .into_iter()
            .find(|node| node.label.as_deref() == Some(HIDE_RANGE_LABEL))
            .unwrap()
            .bounds;
        let start = PointF::new(slider.x + slider.width / 2.0, slider.y + 2.0);
        ui.handle_event(WindowEvent::PointerMoved {
            position: start,
            modifiers: Modifiers::default(),
        });
        ui.handle_event(WindowEvent::PointerButton {
            position: start,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::default(),
            time: 0,
        });
        let quarter = PointF::new(start.x, slider.y + slider.height / 4.0);
        ui.handle_event(WindowEvent::PointerMoved {
            position: quarter,
            modifiers: Modifiers::default(),
        });
        ui.update();
        assert!(rect("解析候補 41 件 / 先頭 10 件を Hide").height > 0);
        assert!(receive.try_recv().is_err());
        ui.handle_event(WindowEvent::PointerButton {
            position: quarter,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::default(),
            time: 0,
        });
        ui.update();
        let expected = std::iter::once("3:quad-local.conf".to_owned())
            .chain((0..9).map(|index| format!("3:quad-{index}.conf")))
            .collect::<Vec<_>>();
        assert!(matches!(
            receive.try_recv(),
            Ok(Command::Batch(BatchAction::HideAll, keys)) if keys == expected
        ));
    }
}
