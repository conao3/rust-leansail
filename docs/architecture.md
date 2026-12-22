# Architecture

```mermaid
flowchart LR
    Editor <-->|LSP| Host[Rust host]
    Rules[Lean lifecycle rules] -->|leanfran generation| Host
    Host <-->|LSP| Backend[Native Lean watchdog]
    Backend <--> A[Lean worker A]
    Backend <--> B[Lean worker B]
```

## Implemented boundary

The Rust host limits LSP headers to 64 KiB and bodies to 64 MiB. A frame
must have one decimal `Content-Length` header and CRLF line endings. The body
buffer grows with bytes actually read. A malformed or truncated frame ends
the session because the next frame boundary cannot be trusted. A complete
frame with malformed JSON or an invalid JSON-RPC envelope receives an error
without advancing the lifecycle or registering a request. A malformed backend
message before exit is treated as a backend disconnect.

Valid messages not rewritten by the host retain their original body. A
bounded event channel carries complete frames from the two readers. A
separate writer drains a bounded 256 MiB write queue to backend stdin without
blocking the event loop, disconnecting cleanly with a diagnostic cause on queue
overflow.

On client EOF or accepted exit, the host suppresses further client stdout writes,
drains queued backend input and closes the pipe. A single shutdown deadline covers
output draining and waiting for the backend process. It defaults to five seconds
and is configurable with the server's `--shutdown-timeout-ms` option. Before
reaping the backend leader (both on normal exit and when the deadline expires),
the host sends `SIGKILL` to the backend process group so surviving FileWorker
processes cannot outlive the session. Linux also sets a parent-death signal on
the backend. Native Lean still manages per-file workers during the session.

The host sends the original exit frame before closing backend stdin. Lean
4.35.0 may wait for EOF after receiving an exit notification with empty-object
params (Eglot uses this form).

Lifecycle transitions come from the embedded Lean model. It determines whether
initialization, ordinary client requests, shutdown and exit are accepted.
Rust associates initialize and shutdown responses with their request IDs and
applies the generated transitions. Unrelated responses cannot advance the gate.
Client request IDs must be unique while in flight and can be reused once the
backend replies. Backend requests with colliding IDs are a separate direction
and do not complete client requests. While shutdown is pending, the host
records cancel notifications for ordinary requests but lets the lifecycle gate
decide which notifications to forward. The backend's initialize and shutdown
replies remain authoritative for lifecycle transitions.

server からの要求は `initialize` で受け取った capability と照合する。`src/capabilities.rs` の Lean 定義が refresh の capability path、ファイル監視の動的登録の受付、転送、代理応答、拒否を決める。Rust は JSON を読み、登録の全 entry の判定を集約し、応答を元の要求の ID で backend へ返す。refresh の代理応答は `null`、未対応の動的登録の拒否は `-32601` である。対応済みの要求、通常の応答、通知、Lean 拡張と widget RPC は元の frame を転送する。

Malformed registration arrays or entries missing a string ID or method
receive Invalid Params (`-32602`). Well-formed registration requests still
go through the Lean capability rules.

capability の定理は refresh の転送に対応宣言が必要なこと、未対応の refresh が代理応答になること、監視の登録に動的登録への対応が必要なこと、登録の許可と拒否、対象外の要求の転送を検査する。JSON の解釈、transport と backend 自体の正しさは証明の範囲に含めず、Rust の単体テストと host を起動する通信テストで検査する。

The model proves that ordinary requests require the running phase, that exit is
accepted from every phase, that the exited state is terminal, and that entry to
the running phase has an allowed predecessor. These are properties of this state
machine, not a proof of the entire server or the LSP specification.

Lean backend は完了した snapshot stream からハイライトの索引を作り、worker ごとに URI と文書の版に対応する 1 件を保持する。module 名は import の配列を直接参照する。`native/LeansailHighlight.lean` の 4 件の定理で、直接参照、識別子、参照の収集、最終的な索引が上流の実装と等しいことを検査する。解析中と構文に固有のハイライトは上流の handler を使う。

`semanticTokens/full` は完了した応答の直列化済みの本文を worker ごとに 1 件保持する。URI と版を照合して再利用し、編集時は世代を増やして破棄する。完了時に要求を開始した世代と照合するため、古い処理が編集後に cache を再登録することも防ぐ。部分応答、refresh、上流の stateful handler の順序は保持する。キャンセルは cache hit と構築完了の両方で検査する。

これらは native Lean 内で完結する。Rust host は既存の leanfran 生成の規則を使う。Mathlib の比較計測とプロファイルの手順は [Mathlib の計測](mathlib-benchmark.md) が持つ。

`native/LeansailCompletion.lean` は識別子補完のヘッダー宣言の検索結果を worker ごとに 1 件保持する。キーはモジュール名、現在の名前空間、明示的な除外を含む単純な `open`、補完する識別子、末尾のドットの有無である。ヘッダー宣言の表とキーが等しいとき、上流と同じ走査順で作った宣言名と表示名の配列を再利用する。`PreparedHeader` は再計算との等式を保持し、`reuseHeaderMatches_eq` がポインターによる同一性の判定と配列の等値判定の両方を検査する。

ローカル宣言、局所変数、別名、明示的な `open`、キーワード、名前空間は各要求の環境から計算する。ヘッダーの候補も種類とタグは上流の表から取得し、現在の URI、位置、補完情報の番号を付けて返す。件数と順序、優先する補完情報の選択、重複の除去、`isIncomplete`、高速な JSON 直列化は上流の規則に従う。型の表示とドキュメント生成は上流の `completionItem/resolve` が行う。キャッシュの同値性は Lean の定理で、上流の全候補と解決後の内容との一致は通信テストで検査する。

## 要求の版と障害復旧

`src/recovery.rs` は開いている文書の整数版と、その文書の open や変更ごとに増える内部の識別子を記録する。保留中の要求は正規化した ID キーと文書リビジョン別カウンタで管理し、受付時の識別子を関連付けて close 後の reopen も区別する。返答時の判定は Lean の `responseDecision` を使い、明示的にキャンセルされた要求には `-32800`、文書が変わった要求には `-32801` を返す。JSON の URI と ID の解釈および記録は Rust、キャンセルと版の一致から返答の扱いを決める規則と 3 件の定理は Lean が担う。

fatal な `$/lean/fileProgress` を受けた際は Lean の `fatalDecision` を呼ぶ。古い版または閉じた文書に対する通知は無視し、現在の版に対する保留中の要求がすでにある場合は同じ版への空文字挿入の `didChange` を即座に送って FileWorker を再起動する (`worker_inflight_race` の競合解消)。保留中の要求がない待機中のクラッシュでは文書を crash 状態として記録し、次の要求では Lean の `restartWorker` を呼ぶ。crash、open、request の条件を満たすと、host が同じ版に対する空文字の挿入を `didChange` として送り、その後に元の要求を送る。Watchdog は保有する文書から FileWorker を再起動する。`src/recovery.rs` は `responseDecision` (3 定理)、`restartWorker` (3 定理)、`fatalDecision` (4 定理) の計 10 件の定理を保持し、プロセスの操作とメッセージの配送を Rust で行う。

Watchdog の接続が `exit` の前に終了した場合、切断原因を含む `-32603` を保留中の要求に FIFO 順で返し、`window/showMessage` のエラー通知を送って host は終了コード 255 で終了する。クライアントは言語サーバー全体を再起動して文書を開く。Watchdog 内の索引、保留要求、RPC session を含む状態をセッション単位で再構築するための境界である。

Lean.Server の標準ライブラリのソース探索は実行ファイルからの相対パスを使う。開発用 backend の `.lake/build/src/lean` と Nix backend の `src/lean` は、同じ toolchain のソースを参照する。`lake env` が渡すプロジェクトの `LEAN_SRC_PATH` と併用する。type definition、module hierarchy、Widget の移動先も同じ探索先を使う。

## Using leanfran

Use leanfran actively for deterministic rules that benefit from an executable
specification shared by Lean and Rust: lifecycle transitions, document version
acceptance, stale-request decisions, cancellation state and scheduling policy.
Add each policy when the host actually needs it, together with the relevant
invariants and behavior tests. Keep OS I/O, threads and process control in Rust.

生成された runtime と native Lean はそれぞれのオブジェクトを所有する。host と backend の間は LSP の frame を転送し、索引の補助プロセスはパスと hash の JSON を受け渡す。native Lean のオブジェクトの解釈と所有は native Lean が担う。leanfran の Task は同期実行されるため、host の並行処理には Rust の thread を使い、転送経路では生成した純粋関数を呼ぶ。

## プロジェクト索引

`native/LeansailIndex.lean` は Watchdog の参照索引を `.ilean` から非同期に構築し、Lean の compacted region に保存する。保存は索引の準備完了とは別のタスクで行う。次のセッションでは、検証した領域を読み込み、worker の未保存の参照情報を上流と同じ規則で優先する。領域は Watchdog の存続中に保持する。ファイル変更の通知、参照要求、worker の起動と復旧は上流の Watchdog を使う。

`workspace/symbol` は module ごとの定義の表示名と UTF-16 の範囲を準備し、永続領域に参照索引と一緒に保存する。未保存文書の参照を上流の `allRefs` で優先し、その module 順と定義順で候補を列挙する。上流の fuzzy match、同点時の名前の長さによる整列、整列後の先頭 1,000 件の選択を適用する。位置のオブジェクトは採用した候補に対して構築する。

`native/LeansailSymbols.lean` の `PreparedModule` は元の不変な参照と、準備済みの定義が再計算に等しいことの証明を保持する。`withPtrEq` で同じ参照オブジェクトを判定し、別の参照では定義配列の等値判定を計算する。`reuseDefinitions_eq` はどちらの場合も再計算と等しいことを検査する。編集、close、ファイル監視による索引の変更は各要求で受け取った参照に反映され、キャッシュはその要求に含まれる module だけを保持する。native Watchdog のイベントループでこの要求を専用 handler に配送し、その他の要求、通知、worker の管理は上流の関数を呼ぶ。

Rust の `index-cache` 補助プロセスは `.ilean` の全パスと内容の SHA-256、toolchain、host と backend の SHA-256、Lake manifest、順序を保ったモジュールとソースの探索先、作業ディレクトリ、形式の版からキーを作る。Linux では `--parent-pid` と親プロセス終了シグナルを照合する。保存時は `0700` 権限でディレクトリを作成し、キーを照合した上で payload と metadata をそれぞれ一時ファイルから原子的に rename する。読み込み時はシンボリックリンクでないこと、実効ユーザー所有であること、group や other に書き込み権限がないこと、および payload の SHA-256 を検査し、lookup miss では空のキーディレクトリを作成しない。`src/index_cache.rs` の Lean 定義と 5 件の定理が、入力のハッシュ、版、toolchain、payload のハッシュの一致を有効性の必要条件とし、全部が一致すると受理する。Rust は leanfran が生成した文字列と整数の比較を呼ぶ。ハッシュの計算、ファイル操作、compacted region の保存と読み込みは証明の範囲外で、内容変更と破損の検査、実際の LSP の比較で検証する。

保存先は `XDG_CACHE_HOME` が非空の絶対パスである場合に `$XDG_CACHE_HOME/leansail/index/`、それ以外は `$HOME/.cache/leansail/index/` とする。`LEANSAIL_INDEX_CACHE_DIR` (非空) で上書きできる。キャッシュの検証や保存の I/O エラーは標準エラーに記録し、`.ilean` による索引構築を継続する。backend を単独で起動した場合も `.ilean` を使う。worker ごとの解析状態とハイライト索引は文書の版に対応して保持する。追加の Rust 化は計測で遅いと分かった処理を対象にする。

`LEANSAIL_TRACE` に非空の出力 prefix を指定すると、host と backend が PID ごとの JSONL に monotonic 時刻を記録する。書き込み失敗時は標準エラーに 1 回警告を出して記録を停止し、セッション自体は継続する。段階別の計測では、固定 toolchain の Watchdog と FileWorker に計測点を加えた backend を `tests/mathlib_trace.py` でビルドする。上流ソースの hash と、置換箇所が一意であることを検査する。`no-cache` と `no-index` はこの計測用 backend だけの比較条件である。
