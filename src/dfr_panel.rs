use anti_webui::prelude::*;
use rs_patches_manager::dfr_settings;

pub fn panel() -> Div {
    let status = signal(String::new());
    let full = signal(String::new());
    let mid = signal(String::new());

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
                        .flex_wrap()
                        .gap(8.0_f32)
                        .child(button("有効にする").on_click(move |_| {
                            publish(status, &["enabled=on"]);
                        }))
                        .child(button("無効にする").on_click(move |_| {
                            publish(status, &["enabled=off"]);
                        }))
                        .child(button("環境変数に戻す").on_click(move |_| {
                            if publish(status, &["reset"]) {
                                full.set(String::new());
                                mid.set(String::new());
                            }
                        })),
                )
                .child(label("高解像度の範囲 (%)"))
                .child(text_field(full).placeholder("空欄で環境変数"))
                .child(label("中解像度までの範囲 (%)"))
                .child(text_field(mid).placeholder("空欄で環境変数"))
                .child(button("範囲を適用").self_start().on_click(move |_| {
                    let full_value = full.get();
                    let mid_value = mid.get();
                    let full_value = full_value.trim();
                    let mid_value = mid_value.trim();
                    if let (Ok(inner), Ok(outer)) =
                        (full_value.parse::<f32>(), mid_value.parse::<f32>())
                        && inner > outer
                    {
                        status.set("高解像度の範囲は、中解像度までの範囲以下にしてください".into());
                        return;
                    }
                    let full = format!(
                        "full-area={}",
                        if full_value.is_empty() {
                            "default"
                        } else {
                            full_value
                        }
                    );
                    let mid = format!(
                        "mid-area={}",
                        if mid_value.is_empty() {
                            "default"
                        } else {
                            mid_value
                        }
                    );
                    publish(status, &[&full, &mid]);
                }))
                .child(show(
                    move || !status.get().is_empty(),
                    move || text(move || status.get()),
                )),
        )
}

fn publish(status: Signal<String>, values: &[&str]) -> bool {
    let result = dfr_settings::write(&dfr_settings::path(), values);
    let message = match &result {
        Ok(()) => "IPC に設定を書き込みました".into(),
        Err(error) => format!("設定を書き込めませんでした\n{error}"),
    };
    status.set(message);
    result.is_ok()
}
