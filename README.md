# RS Patches Manager

DXVK-DFR と DXVK-quad-subdivision をまとめて扱うための Linux 向けツールです。現在は VRChat の最新ログを監視し、ログ上で参加しているワールドの名前と ID を表示します。パッチの統合と実行時制御は [実装計画](PLAN.md) を参照してください。

## 起動

Rust と Cargo、および Wayland または X11 環境を用意してください。GUI のビルドには Wayland と libxkbcommon の開発ライブラリ、実行には wgpu が利用できるグラフィックス環境が必要です。

```sh
cargo run --locked
cargo run --locked -- --log-dir /path/to/VRChat
cargo run --locked --no-default-features -- --once --log-file /path/to/output_log_2026-12-11_02-39-20.txt
```

ログの場所を省略すると、Steam のライブラリと Flatpak 版 Steam の Proton プレフィックスから、VRChat（アプリ ID `438100`）のログを探します。`--log-dir` はフォルダー内の新しいセッションへ自動で切り替えます。`--log-file` は指定したログを読みます。GUI は約 1 秒ごとに追記を反映し、`--once` は一度だけ読み取ります。

クラッシュなどで終了イベントが記録されない場合、ログ上には最後に参加したワールドが残ることがあります。表示はログに基づきます。

## 開発

`src/world.rs` がログ探索とワールド状態を管理し、`src/desktop.rs` が AntiWebUI でその状態を表示します。ログ監視のテストは `cargo test --locked --no-default-features` で実行できます。
