# `rec` — GPU-Resident AMD AMF Screen Recorder

`rec` is a lightweight Windows screen recorder, instant-replay buffer, and RTMP/RTMPS streamer built in Rust around FFmpeg, AMD AMF (`vsrc_amf` / `av1_amf` / `hevc_amf` / `h264_amf`), and Windows Graphics Capture (`gfxcapture`), with dual-pipe WASAPI audio capture, acoustic echo cancellation (PBFDAF), click-through status HUD, Material desktop GUI, library browser, bookmark trim editor, and Discord file-size compressor.

---

## Requirements & FFmpeg Setup

`rec` requires `ffmpeg` and `ffprobe` on `PATH` from a full build compiled with:
- **`vsrc_amf`** (GPU-resident AMD AMF desktop capture filter)
- **`gfxcapture`** (Windows Graphics Capture window & cursor-free desktop capture filter)
- **`av1_amf`** (AMD AMF AV1 hardware encoder)

> [!IMPORTANT]
> Stock "essentials" builds often omit AMF or Windows Graphics Capture. Use **Gyan.FFmpeg full build** (FFmpeg 8+/9+) or another `--enable-amf` Windows full build.

### Quick Check / Install (PowerShell)

Verify your current `PATH` FFmpeg binary:

```powershell
.\scripts\setup-ffmpeg.ps1 -CheckOnly
```

Or install the full AMF-enabled FFmpeg build directly via `winget`:

```powershell
winget install --id Gyan.FFmpeg -e
# Or run the interactive setup helper:
.\scripts\setup-ffmpeg.ps1
```

On launch, the GUI also verifies `ffmpeg`, `ffprobe`, `vsrc_amf`, `gfxcapture`, and `av1_amf` asynchronously and surfaces any missing capability on the Recorder tab with a **Retry Check** button.

---

## Building from Source

```powershell
cargo build --release
```

Release builds use `opt-level = 3`, full `lto = true`, `codegen-units = 1`, and `strip = true` (configured in `Cargo.toml`), producing `target\release\rec.exe`.

---

## CLI Subcommands

Running `rec` with no arguments launches the GUI. Use `--config <PATH>` (`-c`) to load an alternate TOML file (defaults to `rec.toml`):

```powershell
rec [--config path\to\rec.toml] [COMMAND]
```

| Subcommand | Description | Key Flags |
| :--- | :--- | :--- |
| *(none)* / `gui` | Launch the desktop GUI | `--minimized` (start hidden in system tray) |
| `record` | Start recording immediately (`Ctrl+C` or `start_stop` hotkey to stop; `save_clip`, `screenshot`, `bookmark`, `mute_mic` active) | `-o, --out <PATH>`, `-d, --duration <SECS>` |
| `replay` | Run rolling instant-replay segment buffer; triggers clips on `save_clip` hotkey | Uses `[output]` replay buffer settings |
| `clip` | Save a clip right now from an active replay buffer directory | — |
| `screenshot` | Capture a single PNG frame using the active capture source | `-o, --out <PATH>` |
| `watch` | Idle daemon listening for `start_stop` to toggle recording (single-instance locked with GUI & `replay`) | Uses `[hotkeys]` |
| `stream` | Stream live to `[stream].rtmp_url` + `[stream].key` (`rtmp://` or `rtmps://`) | — |
| `dry-run` | Print the exact FFmpeg recording command line without spawning | — |
| `devices` | List available WASAPI microphone capture and desktop playback devices | — |
| `init` | Write a default `rec.toml` (errors if the target file already exists) | `-c, --config <PATH>` |

---

## Hotkey Syntax

Global hotkeys live under `[hotkeys]` in `rec.toml` (and can be rebound in Settings via click-to-bind or the **Edit** manual text toggle):

```toml
[hotkeys]
start_stop = "Ctrl+Shift+R"
save_clip = "Ctrl+Shift+C"
screenshot = "Ctrl+Shift+S"
bookmark = "Ctrl+Shift+B"
mute_mic = "Ctrl+Shift+M"
```

- **Format:** `[Modifier+...]Key` (case-insensitive, whitespace around `+` ignored, leave `""` to unbind).
- **Modifiers:** `Ctrl` / `Control`, `Shift`, `Alt`, `Win` / `Super`.
- **Supported Keys:**
  - Letters & digits: `A`–`Z`, `0`–`9`
  - Function keys: `F1`–`F24`
  - Numpad: `Numpad0`–`Numpad9`
  - Navigation & editing: `Space`, `Enter` (`Return`), `Esc` (`Escape`), `Tab`, `Insert`, `Delete` (`Del`), `Home`, `End`, `PageUp`, `PageDown`, `Up`, `Down`, `Left`, `Right`
  - System & punctuation: `PrintScreen` (`PrtSc`, `Snapshot`), `Pause`, `Backtick` (`Grave`, `` ` ``), `Minus` (`-`), `Equals` (`=`), `[`, `]`, `;`, `'`, `,`, `.`, `/`
- **Bookmarks:** Pressing `bookmark` while recording writes timestamps (`HH:MM:SS.mmm`) to `<recording_stem>_bookmarks.txt`, rendered as clickable markers on the Library trim timeline.

---

## Per-Game Auto-Profile Rules (`[[capture.profile_rules]]`)

Custom profiles are stored in `profiles/<name>.toml` alongside `rec.toml`. You can map running game executables to specific profiles and optionally auto-arm the replay buffer when a game launches:

```toml
[[capture.profile_rules]]
exe = "cs2.exe"
profile = "competitive"
auto_replay = true

[[capture.profile_rules]]
exe = "eldenring.exe"
profile = "default"       # targets root rec.toml
auto_replay = false
```

- **`exe`:** Process executable name (case-insensitive, `.exe` optional). Rules are evaluated in order; rules referencing missing or invalid profile files are skipped cleanly.
- **`profile`:** Stem of `profiles/<name>.toml` (or `"default"` / `"rec"` for the root `rec.toml`).
- **`auto_replay`:** When `true` (default), automatically starts Replay Buffer when the game is detected and stops it on exit.
- **Dirty-config protection:** If you have unsaved edits in Settings, `rec` skips auto-switching and logs a warning rather than overwriting your edits.

---

## Per-App WASAPI Process Loopback (Windows 10/11)

`rec` supports capturing or excluding audio from a single application's process tree via WASAPI application loopback:

```toml
[audio]
enabled = true
desktop_loopback = true
desktop_mode = "exclude_process"   # "all_desktop" | "include_process" | "exclude_process"
desktop_target_exe = "Discord.exe"
```

- **Windows requirement:** Per-app WASAPI process loopback (`ActivateAudioInterfaceAsync` virtual process-tree endpoint) requires **Windows 10 build 20348+ (Windows 10 Server 2022 / Windows 11)**. On older Windows 10 builds, `rec` automatically falls back to `all_desktop` loopback and surfaces a warning.
- **`include_process`:** Captures audio from `desktop_target_exe` and all of its child processes (resolving up to the matching process-tree root automatically). If the app is not open yet, `rec` streams paced silence until the process starts, then hot-attaches without restarting FFmpeg.
- **`exclude_process`:** Captures all desktop audio *except* `desktop_target_exe` and its child processes. When the excluded app is closed, `rec` captures standard `all_desktop` loopback and hot-swaps when the app launches.
