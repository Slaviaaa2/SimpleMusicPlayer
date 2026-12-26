# SimpleMusicPlayer

ローカル音楽、アルバムフォルダ、動画付き音声ファイル、URL 再生を 1 つのウィンドウで扱えるデスクトッププレイヤーです。`Rust + Slint + libVLC` 製で、軽量・高速に動作します。

> v1.0 で C# (Avalonia + .NET) から Rust へ全面的に書き直しました。UI・機能・データ(再生履歴など)は旧バージョンと互換です。

## できること

- `mp3` `wav` `m4a` `aac` `flac` `ogg` などのローカル再生
- `mp4` `mov` `wmv` `mkv` `webm` などの再生(音声だけでも、映像付きでも)
- 曲のサムネイル・ジャケット表示と、URL 再生での動画表示
- フォルダをアルバムとしてまとめて読み込み
- URL / ファイルパス / フォルダパスを同じ入力欄から追加
- ドラッグアンドドロップでファイルやフォルダを追加(Windows / Linux の Wayland セッション)
- YouTube のプレイリストとミックスリストの再生(ミックスは終わりなく続きます)
- 最近再生したアルバム / 曲の履歴
- `yt-dlp` による URL 音声取得とキャッシュ
- `ffmpeg` による変換とキャッシュ
- Discord Rich Presence
- メディアキーやデスクトップのメディア操作に対応(Linux / MPRIS)

## 対応 OS

- Windows(メインターゲット。ドラッグ&ドロップ・初回セットアップ・アンインストール対応)
- Linux(コマンド 1 行でインストール。システムの libvlc が必要)
- macOS(ソースビルドのみ。libvlc を pkg-config で解決できる環境が必要 — 公式バイナリ配布は現在準備中)

## 導入ガイド

### 一般ユーザー向け(Windows)

1. GitHub Releases から `SimpleMusicPlayer-vX.Y.Z-win-x64.zip` をダウンロードします。
2. 好きな場所へ展開します。
3. `SimpleMusicPlayer.exe` を起動します。

初回起動時にアプリ内からセットアップ確認が出ます。実行すると次を自動で行います(すべてアプリ本体に内蔵。外部スクリプトはありません)。

- Start Menu ショートカット作成
- `PATH` へのアプリフォルダ追加
- Explorer の右クリックメニュー追加
- `Open with` / `Default apps` 向けの関連付け候補登録
- `yt-dlp` `deno` `ffmpeg` の不足時ダウンロード

アンインストールは Windows の「設定 > アプリ」から行うか、次を実行します:

```powershell
.\SimpleMusicPlayer.exe --uninstall
```

追加スイッチ(旧バージョンと同名):

- `--remove-user-data`: 再生履歴などのローカルデータも削除
- `--remove-cache`: URL 再生キャッシュを削除
- `--remove-bundled-tools`: 同梱ダウンロード済みツールを削除
- `--remove-app-directory`: 展開フォルダ自体も削除

### Linux

先に VLC(libvlc)を入れてください。

- Arch: `sudo pacman -S vlc vlc-plugins-all`
- Debian / Ubuntu: `sudo apt install vlc`
- Fedora: `sudo dnf install vlc`

続けて次を実行します。root 権限は不要で、ホームディレクトリ以下だけに入ります。

```bash
curl -fsSL https://raw.githubusercontent.com/Slaviaaa2/SimpleMusicPlayer/main/install.sh | bash
```

インストーラーは次を行います。

- 最新リリースのバイナリを `~/.local/bin/simple-music-player` に配置(合うバイナリがなければ `main` をソースからビルド。その場合は Rust と libvlc の開発用ヘッダーが必要)
- アプリメニューへの登録(`.desktop`・アイコン・対応形式の関連付け候補)。いまの既定のアプリはそのまま維持します
- Dolphin のフォルダ右クリックメニューに「Simple Music Player で再生」を追加
- `yt-dlp` と JavaScript runtime が見つからなければ `~/.local/share/SimpleMusicPlayer/tools/` へダウンロード(`--no-tools` で省略)

更新は同じコマンドの再実行です。clone したリポジトリや展開したリリースの中で `./install.sh` を実行すると、その中身がインストールされます。

アンインストール(`--purge` を付けると再生履歴とキャッシュも削除):

```bash
curl -fsSL https://raw.githubusercontent.com/Slaviaaa2/SimpleMusicPlayer/main/install.sh | bash -s -- --uninstall
```

### macOS

ソースからビルドし、`yt-dlp` `ffmpeg` と JS runtime (`deno` `node` `bun` `qjs`) を `PATH` に入れてください。

### 何をすれば再生できるか

- ファイルを再生したい: `Open` を押すか、ファイルをウィンドウへドラッグします。
- アルバムごと再生したい: `Add Album` を押すか、フォルダをドラッグします。
- URL を再生したい: 入力欄へ URL を貼って `Add` を押します。
- パスを直接入れたい: 入力欄へファイルパスやフォルダパスを貼って `Add` を押します。

## 使い方

### Queue の整理と終了

青い行が現在の曲です。`Edit queue` を押すと並べ替えと削除の操作が現れます。`Done` または `Esc` で通常表示に戻ります。キューを編集しても、元のファイルや再生履歴、キャッシュは消えません。

| 操作 | 動作 |
| --- | --- |
| `Stop` | 読み込みや再生を止め、キューを残します。次の再生は選択中の曲の先頭から始まります。 |
| `Stop after this` | 今の曲が終わったら一度だけ停止します。もう一度押すか曲を切り替えると解除します。 |
| `Stop & clear` | 再生、先読み、Mix の補充を止めてキューを空にします。 |
| `End Mix` | 自動補充とループを解除し、キューにある最後の曲まで流します。 |
| `Clear past` | 現在の行より前の曲をまとめて外します。 |
| `Shuffle` / `Reverse` | これから流す曲だけをシャッフル / キュー全体を逆順にします。 |
| 行の `Next` / ↑ / ↓ | 次に再生する位置へ移動 / ひとつ上へ移動 / ひとつ下へ移動します。 |
| 行のごみ箱 | その曲をキューから外します。 |
| `− Album` / `− Playlist` | その回に追加したアルバムやプレイリストをまとめて外します。Mix の補充分も含みます。 |

再生中の曲を外すと、後ろに残った最初の曲へ進みます。後続がなければ停止します。一時停止中に曲を外しても自動再生しません。

### キーボード操作

- `Space`: 再生 / 一時停止
- `Left` / `Right`: 5 秒シーク
- `Ctrl+Left` / `Ctrl+Right`: 前の曲 / 次の曲
- `F`: 全画面表示の切り替え(映像の表示中。`Esc` でも戻ります)

### サムネイルと動画

- 右上に、URL ならサムネイル、音声ファイルなら埋め込みジャケット、動画ファイルなら 1 コマを表示します(`ffmpeg` が必要)。
- `Video` ボタンか右上の画像を押すと映像付きの再生に切り替わります。オン / オフは次回起動時にも引き継ぎます。
- 映像の表示中に右上の画像を押すと、映像を右上へ縮めてキューを見られます。もう一度押すと元に戻ります。
- 映像のダブルクリックで全画面になります。
- URL の動画は最大 720p で取得します。取得が終わるまでは音声だけを再生し、届いたら続きの位置から映像付きに切り替わります。

### 履歴

- `Recent Albums` と `Recent Tracks` に最大 20 件ずつ保存します。
- 保存先は各 OS の Local Application Data 配下です(旧 C# バージョンの `history.json` をそのまま引き継ぎます)。
- ダブルクリックでそのまま再生し直せます。

### URL 再生とキャッシュ

- URL 再生には `yt-dlp` が必要です。
- YouTube 系 URL を安定して再生するには JavaScript runtime (`deno` `node` `bun` `qjs`) も必要です。
- YouTube のプレイリスト(`/playlist?list=...`)とミックスリスト(`list=RD...` を含む URL)は、入力欄に貼ると全曲がキューに入ります。
- ミックスリストは YouTube がその都度生成するもので、同じ URL でも並びは毎回変わります。残りが 5 曲以下になると続きを取得し、キューにない曲だけを追加します。ログインが必要な「マイミックス」は、リンク先の動画から始まるミックスで代用します。
- URL の曲を再生している間に次の曲を先に取得するので、曲間で待たされません。
- YouTube への問い合わせは 1 曲につき 1 回で、音声と動画の取得に使い回します。短時間に大量の曲を取得すると、YouTube が「ボットでないことを確認」としてその回線を一時的に拒否することがあります。制限は IPv4 と IPv6 で別々にかかるため、片方が拒否されたら自動でもう片方に切り替えます。両方とも拒否された場合は、しばらく待つと解除されるのが普通です。
- `webm` `mkv` `opus` などの変換には `ffmpeg` が必要です。
- 取得済みの音声と動画は `yt-dlp/`、変換済み音声は `transcoded/`、サムネイルは `artwork/` としてキャッシュされます。場所は Windows ではアプリフォルダの `cache/`、Linux では `~/.cache/SimpleMusicPlayer/` です。

## Discord Rich Presence

再生中の曲が Discord のアクティビティに表示されます。名前の下の一行表示にも曲名が出ます。

URL 再生では動画のサムネイルとチャンネル名(アーティスト情報があればアーティスト名)が表示され、曲名は元の動画へのリンクになります。ローカルファイルのフォルダパスは送信しません。

表示の有無や内容は下記の設定で変更できます。

## 設定

右側の `Settings` ボタンから開きます。変更はすぐに反映され、`settings.json`(履歴と同じ場所)に保存されます。

- Discord: 表示の有無、一行表示に出す内容(曲名 / アーティスト / アプリ名)、サムネイル、元動画へのリンク、一時停止中の表示
- 再生: 音量の記憶、既定のループモード
- ストレージ: 取得・変換済みの音声や動画のキャッシュ容量の確認と削除

## 開発者向け

### 必要なもの

- Rust (stable)
- Windows: Visual Studio Build Tools(vlc-rs が libvlc.dll からインポートライブラリを生成するのに `dumpbin`/`lib` を使用)+ 下記の libvlc ランタイム
- Linux: `libvlc-dev` `libfontconfig1-dev` `libxkbcommon-dev` と `pkg-config`(Debian / Ubuntu のパッケージ名)

### Windows での初回セットアップ

libvlc のネイティブランタイムを取得します(`vendor/libvlc/win-x64` に配置され、`.cargo/config.toml` の `VLC_LIB_DIR` が参照します):

```powershell
.\scripts\fetch-libvlc.ps1
```

### ローカル実行

```powershell
cargo run -p smp-app
```

実行には `libvlc.dll` / `libvlccore.dll` / `plugins/` が exe の隣に必要です。デバッグ時は次のいずれかで配置します:

```powershell
Copy-Item vendor\libvlc\win-x64\libvlc.dll,vendor\libvlc\win-x64\libvlccore.dll target\debug\
Copy-Item vendor\libvlc\win-x64\plugins target\debug\ -Recurse
```

CLI オプション(旧バージョン互換):

```powershell
cargo run -p smp-app -- --album "D:\Music\Some Album" --loop all
cargo run -p smp-app -- "D:\Music\track1.mp3" "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
```

- `--album <folder>`: フォルダ内の対応ファイルを名前順で読み込み
- `--shuffle`: 読み込み時にシャッフル
- `--index <n>`: 開始トラック番号。`0` 始まり
- `--loop none|all|one`: 初期ループモード
- `--help` / `--version`: 使い方 / バージョンの表示
- 位置引数: ローカルファイル / フォルダ / `http(s)` URL / `file://` URI

### テスト

```powershell
cargo test --workspace
```

### 配布用パッケージ(Windows)

```powershell
.\scripts\package-release.ps1
```

`publish\SimpleMusicPlayer-win-x64\` に exe + libvlc ランタイム一式が出力されます。

### ワークスペース構成

```
crates/
  smp-core/       ドメインモデル・キュー・履歴永続化(純粋ロジック)
  smp-playback/   libvlc ラッパー、yt-dlp / ffmpeg キャッシュ、外部プロセス実行
  smp-discord/    Discord Rich Presence
  smp-setup/      Windows: ショートカット・PATH・レジストリ・ツールDL・アンインストール
  smp-app/        Slint UI + 状態管理(バイナリ本体)
    app_state/      再生・キュー・履歴・ダイアログの状態と操作
    platform/       ドロップ受け取りとウィンドウの前面化(Windows / Wayland)
    media_session   MPRIS(Linux)
packaging/linux/  .desktop・アイコン・KDE サービスメニュー
```

## GitHub Release

- push ごとに `ci.yml` が Linux / Windows で整形・Clippy・テストを確認します。
- `v1.5.0` のようなタグ push で `release.yml` が `win-x64`(zip)と `linux-x64`(tar.gz)をビルドし、Release に添付します。タグは `Cargo.toml` の `version` に合わせてください。
- `workflow_dispatch` でも同じ artifact を取得できます。

```powershell
git tag v1.5.0
git push origin main v1.5.0
```
