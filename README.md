# pkg-tui

日本語 | [English](README.en.md)

pacman / AUR の軽量 TUI フロントエンド。

![公式リポジトリと AUR の検索](docs/search-ja.png)

- **検索**: 公式リポジトリは入力ごとに即時、AUR は入力が止まると自動で検索
- **インストール済み一覧**: 明示的 / 外部(AUR) / 孤児の絞り込み、サイズ順
- **更新確認**: root 不要。`checkupdates` と同様に専用の DB コピーを同期し、AUR も同時に確認
- **AUR ファイルのプレビュー**: PKGBUILD に加え、root で実行される `.install` (黄色で強調)、パッチなど全ファイルを `Tab` で切替。不可視文字・双方向制御文字は `<U+202E>` のように表示

![.install の表示](docs/install-ja.png)

公式リポジトリのパッケージは `sudo pacman -S` で直接、AUR は yay / paru でインストールします。混在して選択した場合は公式 → AUR の順に実行し、失敗したらそこで止まります。削除と全体更新は yay / paru (なければ `sudo pacman`) です。いずれも前面で起動し、確認はそちらに任せます。

## ビルド

    git clone https://github.com/gloomydog/pkg-tui
    cd pkg-tui
    cargo build --release
    install -Dm755 target/release/pkg-tui ~/.local/bin/pkg-tui

必要なもの: `rust`、`pkgconf`。実行時は pacman とその依存 (libalpm, libcurl, libarchive) だけで、AUR のインストールには yay か paru が必要です。

libalpm にリンクしているため、pacman のメジャー更新で soname が変わったら再ビルドしてください。

## キー

| キー | 動作 |
|---|---|
| `1` `2` `3` / `Tab` | 検索 / インストール済み / 更新 |
| `/` | 検索語を入力 (`Enter` `Esc` で一覧へ) |
| `j` `k` `g` `G` `^d` `^u` | 移動 |
| `J` `K` | 詳細をスクロール |
| `Space` | 複数選択 |
| `i` / `x` / `u` | インストール / 削除 (`-Rs`) / 全体更新 (`-Syu`) |
| `p` `Enter` | AUR のファイルを表示 (`Tab` で切替) |
| `R` | 更新を再確認 |
| `f` / `s` | 絞り込み / 並び順 (インストール済み) |
| `L` | 日本語 / 英語の切替 |
| `?` / `q` | ヘルプ / 終了 |

言語の選択は `~/.config/pkg-tui/lang` に保存されます (既定は日本語)。

`PKG_TUI_HELPER=paru` のように環境変数でヘルパーを固定できます。

## 構成

| ファイル | 役割 |
|---|---|
| `src/main.rs` | イベントループ、外部コマンドの実行 |
| `src/app.rs` | 状態とキー操作 (I/O なし) |
| `src/ui.rs` | 描画 |
| `src/pac.rs` | libalpm: ローカル DB、更新確認 |
| `src/syncdb.rs` | sync DB の高速読み込みと `~/.cache/pkg-tui` のキャッシュ |
| `src/aur.rs` | AUR RPC と PKGBUILD の取得 |
| `src/code.rs` | AUR ファイルの無害化とハイライト |
| `src/archive.rs` | libarchive の呼び出し |
| `src/lang.rs` | 表示言語 |
| `src/helper.rs` | yay / paru / pacman のコマンド生成 |

## 制限

- プレビューと、その後 yay が取得するファイルは別々のダウンロードです。間に更新される可能性があるため、yay の差分確認も見てください
- AUR の依存パッケージは自動で導入対象になりますが、プレビューされるのは選んだものだけです
- 更新確認では、外部パッケージの名前を AUR に送信します (yay と同じ)
- `-git` などの VCS パッケージは、AUR 側の版番号が上がらない限り更新として出ません
- 更新確認は `replaces` によるパッケージの置き換えを表示しません (`u` の実行時には処理されます)
- プレビューは `source=` でビルド時に取得される外部ファイルを含みません。1 ファイル 1 MiB を超える分は省略されます
