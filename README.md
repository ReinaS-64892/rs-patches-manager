# RS Patches Manager

DXVK-DFR と DXVK-quad-subdivision をまとめて扱うための Linux 向けツールです。現在は VRChat のワールド表示と DXVK-DFR 向けの視線共有メモリの送信に対応しています。今後のパッチ統合と実行時制御は [実装計画](PLAN.md) を参照してください。

## 起動

Rust と Cargo、および Wayland または X11 環境を用意してください。GUI のビルドには Wayland と libxkbcommon の開発ライブラリ、実行には wgpu が利用できるグラフィックス環境が必要です。

```sh
cargo run --locked
cargo run --locked -- --log-dir /path/to/VRChat
cargo run --locked --no-default-features -- --once --log-file /path/to/output_log_2026-12-11_02-39-20.txt
```

ログの場所を省略すると、Steam のライブラリと Flatpak 版 Steam の Proton プレフィックスから、VRChat（アプリ ID `438100`）のログを探します。`--log-dir` はフォルダー内の新しいセッションへ自動で切り替えます。`--log-file` は指定したログを読みます。GUI は約 1 秒ごとに追記を反映し、`--once` は一度だけ読み取ります。

クラッシュなどで終了イベントが記録されない場合、ログ上には最後に参加したワールドが残ることがあります。表示はログに基づきます。

## DFR の視線共有メモリ

`/dev/shm/vrchat_dfr_gaze` に DXVK-DFR の ABI v1 (`GAZ2`) でサンプルを送信できます。

```sh
cargo run --locked --no-default-features -- --gaze-shm
cargo run --locked -- --gaze-debug
```

- `--gaze-shm` は無効サンプルを 20 ms 間隔で送信します。
- `--gaze-debug` は別ウィンドウを開き、「手動視線を送信する」をオンにすると左右の座標を指定できます。座標は 0〜1 で、左上が `(0, 0)`、中央が `(0.5, 0.5)` です。

2 つのモードは同じファイルを使うため、片方ずつ起動してください。描画への反映を確認するには、パッチ適用済みの DXVK で DFR を有効にしたゲームを起動します。

## 開発

`src/world.rs` がログとワールド状態を管理し、`src/gaze.rs` が視線サンプルを書き込みます。AntiWebUI での表示と操作は `src/desktop.rs` と `src/gaze_debug.rs` が担当します。コアのテストは `cargo test --locked --no-default-features` で実行できます。
