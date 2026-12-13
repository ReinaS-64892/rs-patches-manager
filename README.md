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

通常起動すると、アプリは OpenXR で視線の取得を試みます。有効な視線を左右それぞれの視野に投影し、`/dev/shm/vrchat_dfr_gaze` に DXVK-DFR の ABI v1 (`GAZ2`) で送信します。OpenXR ローダーと、`XR_MND_headless`、`XR_EXT_eye_gaze_interaction`、`XR_KHR_convert_timespec_time` に対応するランタイムが必要です。

「視線デバッグ」には、共有メモリの接続状態の下に入力元が表示されます。`アイトラッキング` では両目の位置がリアルタイムに動きます。取得できる視線がない間は `未設定` と表示し、無効サンプルを送信します。トラッキングが復帰すると自動で送信を再開します。

「手動視線を送信する」をオンにすると `手動設定` になり、OpenXR より手動の座標を優先します。各目の正方形をクリックまたはドラッグして位置を指定できます。座標は 0〜1 で、左上が `(0, 0)`、中央が `(0.5, 0.5)` です。

「左右の目を同期する」をオンにすると、まず右目を左目の位置に合わせ、以降はどちらの正方形を操作しても両目が同じ位置に移動します。

画面を開かず無効サンプルの送信だけを行う場合は、次のコマンドを実行してください。

```sh
cargo run --locked --no-default-features -- --gaze-shm
```

共有メモリに書き込めるプロセスは同時に 1 つです。別の送信元が動作している場合、画面に接続エラーが表示され、接続を自動で再試行します。描画への反映を確認するには、パッチ適用済みの DXVK で DFR を有効にしたゲームを起動します。

## DXVK-DFR の実行時設定

初回起動時は DFR オフ、高解像度 `10%`、中解像度まで `15%`、フォーマット `97`、上下反転オン、デバッグログと視線ドットはオフ、ドット半径 `8 px` です。フォーマットを `0` にすると、描画パスをフォーマットで絞り込みません。

高・中解像度の範囲はスライダーと数値欄で調整できます。有効な変更はすぐに `/dev/shm/vrchat_dfr_settings` に書き込まれ、入力中の値が不正な間は直前の設定を維持します。「DFR管理機能の無効化」をオンにすると環境変数の設定に戻ります。対応版 DXVK は IPC を約 100 ms 間隔で読み取り、変更を検出すると `GazeVRS: IPC updated` をログに出します。

画面の設定は `$XDG_CONFIG_HOME/rs-patches-manager/config.json` に自動保存され、次回起動時に復元されます。`XDG_CONFIG_HOME` が未設定または相対パスの場合は `~/.config/rs-patches-manager/config.json` を使用します。

```json
{
  "DXVK-DFR": {
    "enabled": false,
    "full_area": 10.0,
    "mid_area": 15.0,
    "format": 97,
    "flip_y": true,
    "debug": false,
    "dot": false,
    "dot_radius": 8,
    "management_disabled": false
  }
}
```

CLI では環境変数に相当する設定をまとめて送信できます。

```sh
cargo run --locked --no-default-features -- --dfr-settings enabled=on full-area=45 mid-area=65 format=97 coarse=auto
cargo run --locked --no-default-features -- --dfr-settings enabled=off
cargo run --locked --no-default-features -- --dfr-settings reset
```

追加のキーは `r1`、`r2`、`min-size`、`debug`、`dot`、`dot-radius`、`samples`、`size`、`fake`、`flip-y`、`swap-eyes`、`gain-y`、`fixed-y`、`flipx-l`、`flipx-r`、`flipy-l`、`flipy-r` です。`size` は `2560x1440` または `auto`、`fake` は `off`、`x`、`y`、`circle`、`fixed`、`grid` を指定します。`key=default` で個別の上書きを解除します。別のゲーム用に分けるには、DXVK の `DXVK_GAZE_CONTROL_FILE` と管理ツールの `RS_PATCHES_DFR_CONTROL_FILE` に、同じファイルをそれぞれ Wine と Linux のパスで指定します。

## 開発

`src/world.rs` がログとワールド状態を管理し、`src/gaze.rs` が視線サンプルを書き込みます。AntiWebUI での表示と操作は `src/desktop.rs` と `src/gaze_debug.rs` が担当します。コアのテストは `cargo test --locked --no-default-features` で実行できます。

## DXVK-Quad subdivision

Steam の起動オプションに `DXVK_QS_ANALYSIS=1 %command%` を設定して VRChat を起動すると、解析が有効になります。`DXVK_QS_ANALYSIS=0` で無効にできます。Manager は DXVK から受け取った現在の解析状態を表示し、解析中は「Primitive」と「Full」を切り替えられます。「Quad subdivision を有効にする」と「原点からの距離に応じて再分割する」は距離分割を制御します。ワールド固有の承認済み対象は、そのワールドのログを検出したときに送信します。

解析候補は右側の一覧に追加順で並び、新しい候補は末尾に追加されます。候補一覧の中で縦にスクロールでき、下端をドラッグすると高さを変更できます。VS・FS・ジオメトリの短縮ハッシュを選ぶと、左側にレポート全文を表示します。現在のワールドで有効な同梱・ユーザー承認済み対象と一致する描画は、候補に表示されません。左側の一括操作は、候補一覧に表示中の描画にだけ適用されます。候補一覧の Hide 列の左にある縦スライダーを上からドラッグすると、先頭から指定した件数までまとめて Hide にできます。各行の「候補外」と「Hide 中の候補を候補外にする」は、該当する候補を現在のワールドセッションの一覧から除き、描画を復元します。「候補外を元に戻す」で、そのセッションの候補外指定を一括解除できます。

VRChat の起動モードを検出済みの場合、ユーザー承認を保存すると対象のレポートに `# Draw context: single-camera`（デスクトップ）または `# Draw context: single-pass-stereo`（VR）を記録します。起動モードの確定後は、現在のモードと一致する承認済み対象だけを DXVK に送信します。描画モード未指定の既存の承認は、「候補に戻す」から現在のモードで承認し直せます。

「承認に移動」を押すと、候補が下段の「ユーザー承認済み」に移り、`config.json` と同じ場所の `quad-subdivision-verified-target/` に保存されます。ユーザー承認済みの「モデル原点を使う」をオンにして保存すると、ワールド変換を取得できる描画もモデル原点を基準に分割します。ワールドサイズを入力するとモデル座標をその実寸に換算します。空欄なら、ワールド変換を取得できる場合は実際の倍率を使います。解析中にユーザー承認済みの「候補に戻す」を押すと、現在のワールドで使える対象のユーザー承認を解除し、編集済みのレポートを解析候補に戻します。同じ描画に別の承認が残っている場合は、その承認が引き続き適用されます。「承認済み対象」のフィルタは、ユーザー承認済みと同梱の両方の一覧に適用されます。「すべて」ではワールド指定なしも含めて全件をワールド名順で表示し、「えらぶ」では右側で選んだワールドに絞り込みます。ユーザー側の手動サイズは同じ対象の同梱設定より優先されます。

ユーザー承認済みの各行にある「再分割倍率」は、原点からの距離で決まる目標辺長を割る値です。「設定を保存」を押すと、その対象に反映されます。初期値は 1 倍で、0.01〜100 倍の範囲を入力できます。目標辺長が 100 m の場合、5 倍で 20 m、10 倍で 10 m、0.5 倍で 200 m になります。

「IPC で送信した再分割対象」は Manager 側の送信数です。DXVK 側の読み込みはログの `profiles reloaded, verified`、実際の置換は `quad distance: using`、照合後の見送り理由は `skipped verified draw` で確認できます。

### IPC v2

- Manager は `/dev/shm/vrchat_qs/control` を原子的に更新します。1 行は `RSQS2 <mode:1|2> <distance:0|1> <session-id>` です。1 は primitive、2 は full です。DXVK は約100 msごとに確認し、更新が3秒途切れると Manager の距離分割とプロファイルを解除します。
- DXVK はセッションの `analysis-status` に `RSQS2 <mode:0|1|2>` を返します。0 は無効、1 と 2 は現在のモードです。Manager は応答が3秒以上古くなると待機中と表示します。
- 各セッションの `profiles` には `V`（分割対象）または `H`（一時非表示）に続けて既存の Plane analysis report の本文を置き、レコードの末尾にバイト `0x1e` を付けます。DXVK は解析が無効なら `H` を無視します。各分割対象の倍率は、レポート内の任意フィールド `# Subdivision detail multiplier:` で指定します。
- DXVK は解析中に同じセッションの `suggestion/` に既存形式のレポートを返します。この IPC 領域はメモリ上にあり、Manager がセッション切り替え時に破棄します。Wine/Proton では DXVK が同じ領域を `Z:\dev\shm\vrchat_qs` として開きます。

## ライセンス

rs-patches-manager は GNU Affero General Public License v3.0（`AGPL-3.0-only`）で公開します。 [ライセンス本文](LICENSE)
