# IPC Protocol and Logging Reference

Agent-friendly reference for the newline-delimited JSON IPC channel between the host/launcher and the injected hook, plus PeerParty's log files and grep conventions.

- IPC types & framing: `crates/core/protocol/src/ipc.rs`, `crates/core/protocol/src/ipc/messages.rs`
- Hook logging runtime: `crates/hooks/hook_rt/src/log.rs`
- Launcher/shell logging: `crates/app/rt/src/logging.rs`

## IPC Framing & Limits

Each message is a single JSON object terminated by `\n` (or `\r\n`), tagged by `"t"`. Unknown message types decode to `None`.

- **`MAX_HOOK_LINE`**: `4 << 20` (4 MiB) — longest line the host accepts from the hook (`HookMsg`).
- **`MAX_HOST_LINE`**: `1 << 20` (1 MiB) — longest line the hook accepts from the host (`HostMsg`).
- **`MAX_TEXT`**: `4096` chars; **`MAX_ITEMS`**: `32` list entries on `Notice` payloads.
- **`read_line_capped`**: drops the connection instead of growing unbounded if a line exceeds the cap or lacks a trailing `\n`.
- Windows invite events: `INVITE_EVENT` (`Local\peerparty.invite`), `INVITE_LAST_EVENT` (`Local\peerparty.invite.last`), `INVITE_ACK_EVENT` (`Local\peerparty.invite.ack`).

## `HostMsg` (Host -> Hook)

| Variant | `"t"` | Purpose |
| --- | --- | --- |
| `Invite { to }` | `invite` | Invite one peer (hex id) or everyone on the network (`None`). |
| `Accept { id }` | `accept` | Accept a pending invite. |
| `Decline { id }` | `decline` | Decline a pending invite. |
| `Paste` | `paste` | Type clipboard room code into the game as the overlay closes. |
| `Copy { text }` | `copy` | Copy a room code to the clipboard. |
| `Join { peer }` | `join` | Ask a peer to invite us. |
| `Block { peer }` | `block` | Block a public player for this run. |
| `Unblock { peer }` | `unblock` | Undo a previous block. |
| `Mic { on }` | `mic` | Toggle the local microphone. |
| `Mute { peer, on }` | `mute` | Mute or unmute one remote peer. |
| `Set { key, value }` | `set` | Update a runtime setting (`auto_accept`, `internet`, ...). |
| `Overlay { visible, why, pads_held }` | `overlay` | Notify overlay open/close and held controller buttons. |
| `PadsHeld { on }` | `pads_held` | Report whether buttons held at overlay close remain pressed. |
| `Hotkeys { vks }` | `hotkeys` | Shift+VK chords reserved by PeerParty (masked from the game). |
| `Note { text }` | `note` | Append a diagnostic line to the game's log. |
| `Frame { name }` | `frame` | Overlay frame shared-memory mapping or `ShmBacking` string. |
| `Instance(InstanceSpec)` | `instance` | Updated split-screen pane, virtual screen, focus spoof, or input spec. |
| `InputShm { name }` | `input_shm` | Virtual input shared-memory block (`ShmBacking`). |
| `Capture { enabled, ring, event, pace, pixels }` | `capture` | Enable/stop compositor frame sharing (`frame_ring`, optional `pace`, or `pixels` readback). |
| `DevicesChanged` | `devices_changed` | Trigger `WM_DEVICECHANGE` so engines re-scan assigned controllers. |
| `WinInput(WinInput)` | `win_input` | Forward mouse/key events from a non-Windows compositor (`mm`, `mb`, `mw`, `k`). |

## `HookMsg` (Hook -> Host)

| Variant | `"t"` | Purpose |
| --- | --- | --- |
| `State(Json)` | `state` | Full overlay state snapshot (players, lobby, invites, settings). |
| `Open { page, peer }` | `open` | Game requested an overlay page (`friends`, `invite`, `profile`). |
| `Note(Notice)` | `note` | Localized player notice (`NoticeCode`, optional `InviteBlock`, English fallback). |
| `LocalSaves { service, path }` | `local_saves` | Report local directory holding redirected cloud saves. |
| `Close` | `close` | Game closed its overlay page. |
| `CursorLock { on }` | `cursor_lock` | Game locked (`ClipCursor`) or released its cursor. |
| `CursorHide { hidden }` | `cursor_hide` | Game hid (`ShowCursor(FALSE)`) or restored its cursor. |
| `CursorShape { handle }` | `cursor_shape` | OS cursor handle from `SetCursor` (`0` for hidden/game-drawn). |
| `Log(String)` | `log` | Forward a log line to the launcher. |
| `Viewport { width, height, hwnd, api }` | `viewport` | Game frame dimensions, window handle (`0` if unknown), and graphics API. |
| `Surface(SurfaceMsg)` | `surface` | Shared texture generation (`pid`, `generation`, `textures`, `content`/`release` fences, `color_space`, or `pixels` + `stride`). |
| `SurfaceCleared` | `surface_cleared` | Active capture surface was released; drop opened handles immediately. |

## Logging Behavior & File Naming

- **Hook log filename:** `<exe>-<yyyymmdd-hhmmss>[-s<slot>]-<pid>.log` on Windows, or `<exe>-<unix_secs>[-s<slot>]-<pid>.log` on non-Windows (`hook_rt::log::format_log_name` / `open_in`), in `PEERPARTY_LOG_DIR` (or `<dll_dir>/logs` if unset). Split-screen runs include `-s<slot>` before `-<pid>.log`. Opened in append mode so launcher notes coexist with hook lines.
- **Launch failure log:** `<exe>-<yyyymmdd-hhmmss>-peerparty.log` when a game fails to start before the hook loads.
- **Shell/launcher log:** `peerparty-shell-<yyyymmdd-hhmmss>-<pid>.log` (created lazily on `shell_note`). Default retention prunes older `.log` files beyond `MAX_KEPT_LOGS` (`30`).
- **Async queue:** Once `enable_async()` runs outside `DllMain`, game threads push `RawEntry` items into a bounded `mpsc::sync_channel` (`ASYNC_QUEUE_CAP = 2048`). Full-queue overflows increment `dropped` instead of blocking game threads and emit `[log] dropped <N> lines while the log writer was busy`.
- **Size cap & tail-preserving rotation:** Each hook log rotates at `MAX_SEGMENT_BYTES = MAX_BYTES / 2` (128 MiB per segment, 256 MiB total budget). When the active segment fills, it is renamed to `<name>.prev.log` (replacing any older `.prev.log`) and a fresh `<name>.log` is opened with a rotation marker line so total disk usage stays bounded while always preserving the most recent tail lines (including final crash lines). If renaming fails, the active file is truncated before continuing.
- **Structured JSONL mode (`PEERPARTY_LOG_JSON=1`):** Opt-in mode that emits newline-delimited JSON objects (`{"ts_ms":...,"tid":...,"level":...,"msg":...}` in hook logs, and `{"ts_ms":...,"tid":...,"source":...,"level":...,"msg":...}` in launcher/shell logs) with RFC 8259 string escaping and full `redact::log_line` redaction before emission.
- **Redaction:** Hook and launcher log lines pass through `redact::log_line` before hitting disk (in both plain-text and JSONL modes).
- **Panic hook:** `install_panic_hook()` writes panics synchronously (`line_sync`) with thread name, TID, and source location, guarding against re-entrancy and `Log::file` self-deadlock.
- **Throttling:** `log_throttled!` (lock-free per-callsite `AtomicU64`) and `throttled` / `throttled_key` (16-shard FNV-1a table capped at `MAX_KEYS = 4096`) log the first `N` hits and then powers of two. One-shot keys are evicted before hot keys; if all slots are hot, the shard clears so new keys never starve.

## Standard Log Grep Prefixes

| Pattern | Source | Meaning |
| --- | --- | --- |
| `gap:` | `hook_rt::log::gap` / `log_gap!` | Deduplicated one-shot line (`gap: <layer> <what>`) for an unhandled SDK/API call; summarized at exit. |
| `throttled` | `hook_rt::log::throttled*` | High-frequency events emitted on first `N` hits and powers of two (search `throttled` or `[log] dropped`). |
| `[peerparty HH:MM:SS]` | `rt::logging::note` / `log_exit_lines` | Launcher/host lines appended into a game's hook log (session events, exit code, crash detail, gap summary). |
| `[shell HH:MM:SS]` | `rt::logging::shell_note` | Host/shell lifecycle lines in `peerparty-shell-*.log` (fatal signals log `[shell] fatal signal`). |
| `[<secs>.<ms> t<tid>  ]` | `hook_rt::log::write_entry_into` / `format_entry_with_mode` | Standard hook log line prefix (elapsed seconds since open and thread ID). |
| Per-layer tags | `crates/hooks/hook_*/` | SDK/subsystem prefixes such as `steam`, `eos`, `playfab`, `photon`, `voice`, `video`, `window`, `input`, `saves`. |
