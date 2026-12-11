# rs-patches-manager 実装計画

DXVK-DFR と DXVK-quad-subdivision をまとめて導入し、ゲームを起動したまま設定とデバッグ状態を確認・変更できる Linux 向けの管理ツールにする。コアはログ・設定・パッチとの通信を扱い、AntiWebUI は操作と状態表示を担当する。

## 1. VRChat のワールドを検出する

- [x] `vrchat-output-log` で Steam/Proton の最新ログを読み、新しい行とログの切り替えを追跡する。任意のログファイルやフォルダーも指定できるようにする。
- [x] ワールド名とワールド ID をコアの状態として公開し、AntiWebUI と端末から確認できるようにする。退出・終了・参加失敗でログ上のワールドを解除する。
- [ ] パッチと接続する段階で、対象 DXVK プロセスとログセッションの対応を確認する。過去ログの結果を起動中のパッチに適用しない。

## 2. DXVK パッチに実行時制御用 IPC を追加する

対象は `../dxvk` の `dfr` と `quad-subdivision`。両パッチを同一の DXVK ベースに載せ、個別・同時に有効化できるビルドで検証する。既存の環境変数と `dxvk.conf` を初期値として使い、接続中の実行時設定を IPC で上書きする。

- Wine 内の DXVK DLL と Linux 側の Rust を接続する。Wine/Proton と Steam ランタイムから同じ領域へアクセスできることを先に確認し、プロセスごとに分離した、バージョン付きのメモリマップを候補として評価する。
- 設定の世代番号と適用結果を返し、UI で要求中・適用済み・未接続・非対応を区別する。描画スレッドに同期 I/O を置かず、接続切断やゲーム再起動から復帰できるようにする。
- 視線データの既存 ABI と設定用 IPC は分ける。起動時設定しか読まない箇所を特定し、安全なタイミングで最新の設定を読み直せるようにする。

## 3. DXVK-DFR と OpenXR

- `dfr:src/dxvk/dxvk_gaze_vrs.cpp` の `DXVK_GAZE_VRS` を起点に、実行時の有効化、利用可能な Vulkan 機能、視線入力の状態を IPC と UI に反映する。
- OpenXR の視線取得と現在のヘッドセットやランタイムでのセッション共存を検証する。既存の OpenXR ブリッジが供給する左右眼の座標と照合し、無効サンプル、トラッキング復帰、セッション終了を処理する。
- `/dev/shm/vrchat_dfr_gaze` は `dfr:src/dxvk/dxvk_gaze_shm.h` の ABI v1 (`GAZ2`、64 バイト、リトルエンディアン) に合わせる。単一の書き込み元を排他ロックで保証し、受信側のシーケンス番号・有効フラグ・100 ms の鮮度判定と互換にする。

## 4. DXVK-quad-subdivision とデバッグ

- `quad-subdivision:QUAD_SUBDIVISION.md` にある `d3d11.quadSubdivision` と `d3d11.quadSubdivisionAnalyze` を起点に、実行時の分割・解析モードを制御する。キャプチャとデバッグ非表示も UI から操作できるようにする。
- `DXVK_QUAD_ANALYSIS_PATH` 配下の `suggestion`、`verified-target`、`verified-untarget`、`debug-hide` の動作を維持する。承認済みプロファイルをワールド ID ごとに保存し、ワールド移動時は前のワールドの承認・非表示状態を解除してから切り替える。
- 対象なし、ログ欠落、読み込み中、DXVK の切断を試し、ワールド未確定時はワールド固有の設定を適用しない。
