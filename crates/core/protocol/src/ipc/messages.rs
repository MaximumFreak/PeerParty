//! `HostMsg`, `WinInput`, `SurfaceMsg`, and `HookMsg` IPC message types and codecs.

use crate::json::{Json, json_obj};

use super::notice::{MAX_TEXT, Notice, flag, msg_type, text};

/// Maximum number of reserved hotkey virtual-key codes accepted from IPC.
const MAX_HOTKEYS: usize = 64;

/// The launcher's commands to the hook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostMsg {
    /// Invite one player (their peer id, hex) or, with None, everyone on this network.
    Invite {
        /// Target peer id (hex), or `None` to invite everyone on this network.
        to: Option<String>,
    },
    /// Answer a waiting invite.
    Accept {
        /// Invite identifier.
        id: u64,
    },
    /// Decline a waiting invite.
    Decline {
        /// Invite identifier.
        id: u64,
    },
    /// Type the clipboard's room code into the game (the overlay is closing).
    Paste,
    /// Put a room code on the clipboard.
    Copy {
        /// Room code text to copy.
        text: String,
    },
    /// Ask a player to invite us.
    Join {
        /// Target peer id (hex).
        peer: String,
    },
    /// Block a public player, or undo that (in this run).
    Block {
        /// Target peer id (hex).
        peer: String,
    },
    /// Unblock a previously blocked public player.
    Unblock {
        /// Target peer id (hex).
        peer: String,
    },
    /// The overlay's voice switches: the microphone, one player.
    Mic {
        /// Whether the microphone is enabled.
        on: bool,
    },
    /// Mute or unmute one remote player.
    Mute {
        /// Target peer id (hex).
        peer: String,
        /// Whether the player is muted.
        on: bool,
    },
    /// A setting changed (`auto_accept`, `internet`, ...).
    Set {
        /// Setting key.
        key: String,
        /// Setting value.
        value: String,
    },
    /// The overlay showed (with what opened it) or hid (with whether controller buttons
    /// are still held down from it).
    Overlay {
        /// Whether the overlay is visible.
        visible: bool,
        /// Optional reason describing what opened the overlay.
        why: Option<String>,
        /// Whether controller buttons remain held from the overlay interaction.
        pads_held: bool,
    },
    /// Whether the buttons down when the overlay closed are still down.
    PadsHeld {
        /// Whether buttons remain held.
        on: bool,
    },
    /// Virtual-key codes PeerParty claims with Shift for its overlay (e.g. `VK_TAB`,
    /// `VK_F3`), so the hook masks those chords from the game and any in-process overlay.
    Hotkeys {
        /// Virtual-key codes reserved with Shift.
        vks: Vec<u32>,
    },
    /// A line for the game's log.
    Note {
        /// Log message text.
        text: String,
    },
    /// The overlay frame's block (a mapping name, or a `ShmBacking` string).
    Frame {
        /// Mapping name or `ShmBacking` string.
        name: String,
    },
    /// This copy's place changed: its pane, virtual screen, focus spoofing or input.
    Instance(crate::session::InstanceSpec),
    /// This copy's virtual input block (`input_shm`), a `ShmBacking` string.
    InputShm {
        /// `ShmBacking` string for the input shared memory block.
        name: String,
    },
    /// Share this copy's frames with the compositor (textures reported in a `surface`,
    /// the newest finished one said in the `frame_ring` block `ring`, a mapping name or a
    /// `ShmBacking` string, the event named `event` set after each, and an optional
    /// per-copy `pace` event set by the compositor after each refresh), or stop. With
    /// `pixels`, the frames are read back and written into a file of the hook's own next
    /// to the ring's (`SurfaceMsg::pixels`) instead: what a game under Wine can share with
    /// a native Linux window, which can't open Windows' shared textures.
    Capture {
        /// Whether capture is enabled.
        enabled: bool,
        /// Mapping name or `ShmBacking` string for the `frame_ring` header.
        ring: Option<String>,
        /// Event name signaled after publishing a frame.
        event: Option<String>,
        /// Optional compositor pacing event name.
        pace: Option<String>,
        /// Read back frames into a pixel file instead of sharing GPU textures.
        pixels: bool,
    },
    /// This copy's assigned controller arrived, changed, or went away: tell its windows
    /// so engines that only re-check controllers on `WM_DEVICECHANGE` scan again.
    DevicesChanged,
    /// Forwarded mouse/keyboard input from a non-Windows compositor (Linux X11/Wayland)
    /// delivered to the game window's Win32 message queue in `hook`.
    WinInput(WinInput),
}

/// Forwarded mouse or keyboard event for a non-Windows compositor to inject into a Wine
/// game window's Win32 message queue (`PostMessageW` in `hook`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinInput {
    /// Mouse pointer movement in client coordinates.
    MouseMove {
        /// Client X coordinate.
        x: i32,
        /// Client Y coordinate.
        y: i32,
        /// Held button bitmask.
        buttons: u32,
    },
    /// Mouse button press or release.
    MouseButton {
        /// Client X coordinate.
        x: i32,
        /// Client Y coordinate.
        y: i32,
        /// Button bit that changed.
        bit: u32,
        /// Whether the button is pressed.
        down: bool,
        /// Held button bitmask.
        buttons: u32,
    },
    /// Mouse wheel scroll event.
    MouseWheel {
        /// Client X coordinate.
        x: i32,
        /// Client Y coordinate.
        y: i32,
        /// Wheel delta in Win32 units.
        delta: i32,
        /// Held button bitmask.
        buttons: u32,
    },
    /// Keyboard key press or release.
    Key {
        /// Win32 virtual-key code.
        vk: u8,
        /// Whether the key is pressed.
        down: bool,
    },
}

impl WinInput {
    /// Serializes this event as JSON.
    pub fn to_json(&self) -> Json {
        match *self {
            WinInput::MouseMove { x, y, buttons } => {
                json_obj! { "kind" => "mm", "x" => x, "y" => y, "b" => buttons }
            }
            WinInput::MouseButton {
                x,
                y,
                bit,
                down,
                buttons,
            } => {
                json_obj! { "kind" => "mb", "x" => x, "y" => y, "bit" => bit, "d" => down, "b" => buttons }
            }
            WinInput::MouseWheel {
                x,
                y,
                delta,
                buttons,
            } => json_obj! { "kind" => "mw", "x" => x, "y" => y, "w" => delta, "b" => buttons },
            WinInput::Key { vk, down } => json_obj! { "kind" => "k", "vk" => vk, "d" => down },
        }
    }

    /// Parses a [`WinInput`] event from JSON.
    pub fn from_json(v: &Json) -> Option<WinInput> {
        match v.get_str("kind")? {
            "mm" => Some(WinInput::MouseMove {
                x: v.get_i32("x")?,
                y: v.get_i32("y")?,
                buttons: v.get_u32("b").unwrap_or(0),
            }),
            "mb" => Some(WinInput::MouseButton {
                x: v.get_i32("x")?,
                y: v.get_i32("y")?,
                bit: v.get_u32("bit")?,
                down: flag(v, "d"),
                buttons: v.get_u32("b").unwrap_or(0),
            }),
            "mw" => Some(WinInput::MouseWheel {
                x: v.get_i32("x")?,
                y: v.get_i32("y")?,
                delta: v.get_i32("w")?,
                buttons: v.get_u32("b").unwrap_or(0),
            }),
            "k" => Some(WinInput::Key {
                vk: v.get_u8("vk")?,
                down: flag(v, "d"),
            }),
            _ => None,
        }
    }
}

impl HostMsg {
    /// Serializes this command as JSON.
    pub fn to_json(&self) -> Json {
        match self {
            HostMsg::Invite { to } => json_obj! { "t" => "invite", "to" => to },
            HostMsg::Accept { id } => json_obj! { "t" => "accept", "id" => id },
            HostMsg::Decline { id } => json_obj! { "t" => "decline", "id" => id },
            HostMsg::Paste => json_obj! { "t" => "paste" },
            HostMsg::Copy { text } => json_obj! { "t" => "copy", "text" => text },
            HostMsg::Join { peer } => json_obj! { "t" => "join", "peer" => peer },
            HostMsg::Block { peer } => json_obj! { "t" => "block", "peer" => peer },
            HostMsg::Unblock { peer } => json_obj! { "t" => "unblock", "peer" => peer },
            HostMsg::Mic { on } => json_obj! { "t" => "mic", "on" => on },
            HostMsg::Mute { peer, on } => json_obj! { "t" => "mute", "peer" => peer, "on" => on },
            HostMsg::Set { key, value } => {
                json_obj! { "t" => "set", "key" => key, "value" => value }
            }
            HostMsg::Overlay {
                visible,
                why,
                pads_held,
            } => {
                json_obj! { "t" => "overlay", "visible" => visible, "why" => why, "pads_held" => pads_held }
            }
            HostMsg::PadsHeld { on } => json_obj! { "t" => "pads_held", "on" => on },
            HostMsg::Hotkeys { vks } => json_obj! { "t" => "hotkeys", "vks" => vks },
            HostMsg::Note { text } => json_obj! { "t" => "note", "text" => text },
            HostMsg::Frame { name } => json_obj! { "t" => "frame", "name" => name },
            HostMsg::Instance(spec) => json_obj! { "t" => "instance", "spec" => spec.to_json() },
            HostMsg::InputShm { name } => json_obj! { "t" => "input_shm", "name" => name },
            HostMsg::Capture {
                enabled,
                ring,
                event,
                pace,
                pixels,
            } => {
                let mut obj = json_obj! { "t" => "capture", "enabled" => enabled, "ring" => ring, "event" => event, "pixels" => pixels };
                if let (Some(p), Json::Obj(fields)) = (pace, &mut obj) {
                    fields.push(("pace".into(), Json::str(p.as_str())));
                }
                obj
            }
            HostMsg::DevicesChanged => json_obj! { "t" => "devices_changed" },
            HostMsg::WinInput(ev) => json_obj! { "t" => "win_input", "ev" => ev.to_json() },
        }
    }

    /// A command, or None for one this build doesn't know or that lacks what it needs.
    pub fn from_json(v: &Json) -> Option<HostMsg> {
        let s = |k: &str| text(v, k);
        Some(match msg_type(v)? {
            "invite" => HostMsg::Invite { to: s("to") },
            "accept" => HostMsg::Accept {
                id: v.get_u64("id")?,
            },
            "decline" => HostMsg::Decline {
                id: v.get_u64("id")?,
            },
            "paste" => HostMsg::Paste,
            "copy" => HostMsg::Copy { text: s("text")? },
            "join" => HostMsg::Join { peer: s("peer")? },
            "block" => HostMsg::Block { peer: s("peer")? },
            "unblock" => HostMsg::Unblock { peer: s("peer")? },
            "mic" => HostMsg::Mic { on: flag(v, "on") },
            "mute" => HostMsg::Mute {
                peer: s("peer")?,
                on: flag(v, "on"),
            },
            "set" => HostMsg::Set {
                key: s("key")?,
                value: s("value").unwrap_or_default(),
            },
            "overlay" => HostMsg::Overlay {
                visible: flag(v, "visible"),
                why: s("why"),
                pads_held: flag(v, "pads_held"),
            },
            "pads_held" => HostMsg::PadsHeld { on: flag(v, "on") },
            "hotkeys" => HostMsg::Hotkeys {
                vks: v
                    .get("vks")
                    .as_arr()
                    .iter()
                    .take(MAX_HOTKEYS)
                    .filter_map(|x| x.as_u64().and_then(|n| u32::try_from(n).ok()))
                    .collect(),
            },
            "note" => HostMsg::Note { text: s("text")? },
            "frame" => HostMsg::Frame { name: s("name")? },
            "instance" => {
                HostMsg::Instance(crate::session::InstanceSpec::from_json(v.get("spec"))?)
            }
            "input_shm" => HostMsg::InputShm { name: s("name")? },
            "capture" => HostMsg::Capture {
                enabled: flag(v, "enabled"),
                ring: s("ring"),
                event: s("event"),
                pace: s("pace"),
                pixels: flag(v, "pixels"),
            },
            "devices_changed" => HostMsg::DevicesChanged,
            "win_input" => HostMsg::WinInput(WinInput::from_json(v.get("ev"))?),
            _ => return None,
        })
    }

    /// The message as one line, without its `\n`.
    pub fn to_line(&self) -> String {
        if let HostMsg::WinInput(ev) = self {
            use std::fmt::Write as _;
            let mut s = String::with_capacity(72);
            let _ = match *ev {
                WinInput::MouseMove { x, y, buttons } => write!(
                    s,
                    r#"{{"t":"win_input","ev":{{"kind":"mm","x":{x},"y":{y},"b":{buttons}}}}}"#
                ),
                WinInput::MouseButton {
                    x,
                    y,
                    bit,
                    down,
                    buttons,
                } => write!(
                    s,
                    r#"{{"t":"win_input","ev":{{"kind":"mb","x":{x},"y":{y},"bit":{bit},"d":{down},"b":{buttons}}}}}"#
                ),
                WinInput::MouseWheel {
                    x,
                    y,
                    delta,
                    buttons,
                } => write!(
                    s,
                    r#"{{"t":"win_input","ev":{{"kind":"mw","x":{x},"y":{y},"w":{delta},"b":{buttons}}}}}"#
                ),
                WinInput::Key { vk, down } => write!(
                    s,
                    r#"{{"t":"win_input","ev":{{"kind":"k","vk":{vk},"d":{down}}}}}"#
                ),
            };
            return s;
        }
        self.to_json().to_string()
    }

    /// Parses a [`HostMsg`] from a single JSON line.
    pub fn from_line(line: &str) -> Option<HostMsg> {
        HostMsg::from_json(&Json::parse(line)?)
    }
}

/// What a `surface` carries (`HookMsg::Surface`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SurfaceMsg {
    /// Process ID owning the shared handles.
    pub pid: u32,
    /// Counts up from 1 with each new set of textures.
    pub generation: u32,
    /// `frame_ring::SLOTS` of them (none when the frames come as `pixels`).
    pub textures: Vec<u64>,
    /// Shared content-fence handle.
    pub content: u64,
    /// Shared release-fence handle.
    pub release: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// A `DXGI_FORMAT` (typeless for textures, typed for pixels).
    pub format: u32,
    /// Graphics API producing the frames (`d3d11`, `d3d12`, `vulkan`, ...).
    pub api: String,
    /// How the frames' values are encoded: a `DXGI_COLOR_SPACE_TYPE`
    /// (`frame_ring::COLOR_SPACE_*`), sRGB unless the game said otherwise.
    pub color_space: u32,
    /// The frames as pixels instead (`HostMsg::Capture`'s `pixels`): the file the hook
    /// writes them into, `frame_ring::SLOTS` slots of `frame_ring::slot_bytes` each.
    pub pixels: Option<String>,
    /// Bytes from one row of `pixels` to the next.
    pub stride: u32,
}

impl SurfaceMsg {
    fn from_json(v: &Json) -> Option<SurfaceMsg> {
        let pixels = match v.get("pixels") {
            Json::Null => None,
            p => Some(
                p.as_str()
                    .filter(|p| !p.is_empty() && p.len() <= MAX_TEXT)?
                    .to_string(),
            ),
        };
        let width = v.get_u32("width").filter(|w| *w != 0)?;
        let height = v.get_u32("height").filter(|h| *h != 0)?;
        let format = v.get_u32_or("format", 0)?;
        let stride = v.get_u32_or("stride", 0)?;
        let (textures, content, release) = if pixels.is_some() {
            // Rows that fit their pixels, in a format the compositor reads.
            let bpp = crate::frame_ring::bytes_per_pixel(format)?;
            if u64::from(stride) < u64::from(width) * u64::from(bpp) {
                return None;
            }
            (Vec::new(), 0, 0)
        } else {
            let textures: Option<Vec<u64>> = v
                .get("textures")
                .as_arr()
                .iter()
                .map(Json::as_u64)
                .collect();
            let textures = textures
                .filter(|t| t.len() == crate::frame_ring::SLOTS && t.iter().all(|h| *h != 0))?;
            (
                textures,
                v.get_u64("content").filter(|h| *h != 0)?,
                v.get_u64("release").filter(|h| *h != 0)?,
            )
        };
        Some(SurfaceMsg {
            pid: v.get_u32("pid")?,
            generation: v.get_u32("generation").filter(|g| *g != 0)?,
            textures,
            content,
            release,
            width,
            height,
            format,
            api: text(v, "api").unwrap_or_default(),
            color_space: v.get_u32_or("color_space", 0)?,
            pixels,
            stride,
        })
    }
}

/// The hook's messages to the launcher.
#[derive(Clone, Debug, PartialEq)]
pub enum HookMsg {
    /// What the overlay shows (hook/src/ipc.rs `state`): the whole object, its `t` aside.
    State(Json),
    /// The game asked for an overlay page (`friends`, `invite`, `profile` with a peer id).
    Open {
        /// Requested overlay page name.
        page: String,
        /// Optional peer ID for profile pages.
        peer: Option<String>,
    },
    /// A result to show the player.
    Note(Notice),
    /// A service's cloud saves stay on this PC, in `path`.
    LocalSaves {
        /// Service identifier.
        service: String,
        /// Local directory holding saves.
        path: String,
    },
    /// The game closed its overlay page.
    Close,
    /// A split-screen copy's game locked its cursor to its window (`ClipCursor`), or let
    /// it go: the session keeps the real mouse in its pane meanwhile.
    CursorLock {
        /// Whether the cursor is locked.
        on: bool,
    },
    /// A split-screen copy's game hid its cursor (`ShowCursor(FALSE)`), or showed it
    /// again: the session hides the real pointer over the window while its pane has focus.
    CursorHide {
        /// Whether the cursor is hidden.
        hidden: bool,
    },
    /// A split-screen copy's game set its cursor (`SetCursor`): the cursor's handle (a
    /// cursor any process on the desktop can show), 0 for none (the game hides the
    /// pointer that way, and draws its own if any). The session's real pointer takes it
    /// over the window while its pane has focus, so a hardware cursor stays one.
    CursorShape {
        /// OS cursor handle, or `0` for none.
        handle: u64,
    },
    /// A line for the launcher's log.
    Log(String),
    /// The game's frames: their size in pixels, its window (0: none known) and the
    /// graphics API drawing them (`d3d11`, `d3d12`, `vulkan`, `opengl`, ...).
    Viewport {
        /// Frame width in pixels.
        width: u32,
        /// Frame height in pixels.
        height: u32,
        /// Game window handle (`0` if unknown).
        hwnd: u64,
        /// Graphics API drawing the frames.
        api: String,
    },
    /// One generation of the textures the game's frames are copied into (`frame_ring`):
    /// NT handles in process `pid` for the textures (one per slot), the content fence and
    /// the release fence, their size and format (a `DXGI_FORMAT`), and the graphics API
    /// they come from.
    Surface(SurfaceMsg),
    /// The copy let go of its active capture surface (e.g. its window was destroyed): the
    /// compositor should drop its opened handles to that set right away.
    SurfaceCleared,
}

impl HookMsg {
    /// Serializes this message as JSON.
    pub fn to_json(&self) -> Json {
        match self {
            HookMsg::State(v) => {
                let obj = v.as_obj();
                let mut pairs: Vec<(String, Json)> = Vec::with_capacity(obj.len() + 1);
                pairs.push(("t".into(), Json::str("state")));
                pairs.extend(obj.iter().filter(|(k, _)| k != "t").cloned());
                Json::Obj(pairs)
            }
            HookMsg::Open { page, peer } => {
                json_obj! { "t" => "open", "page" => page, "peer" => peer }
            }
            HookMsg::Note(n) => n.to_json(),
            HookMsg::LocalSaves { service, path } => {
                json_obj! { "t" => "local_saves", "service" => service, "path" => path }
            }
            HookMsg::Close => json_obj! { "t" => "close" },
            HookMsg::CursorLock { on } => json_obj! { "t" => "cursor_lock", "on" => on },
            HookMsg::CursorHide { hidden } => {
                json_obj! { "t" => "cursor_hide", "hidden" => hidden }
            }
            HookMsg::CursorShape { handle } => {
                json_obj! { "t" => "cursor_shape", "handle" => handle }
            }
            HookMsg::Log(text) => json_obj! { "t" => "log", "text" => text },
            HookMsg::Viewport {
                width,
                height,
                hwnd,
                api,
            } => {
                json_obj! { "t" => "viewport", "width" => width, "height" => height, "hwnd" => hwnd, "api" => api }
            }
            HookMsg::Surface(m) => json_obj! {
                "t" => "surface",
                "pid" => m.pid,
                "generation" => m.generation,
                "textures" => m.textures,
                "content" => m.content,
                "release" => m.release,
                "width" => m.width,
                "height" => m.height,
                "format" => m.format,
                "api" => m.api,
                "color_space" => m.color_space,
                "pixels" => m.pixels,
                "stride" => m.stride,
            },
            HookMsg::SurfaceCleared => json_obj! { "t" => "surface_cleared" },
        }
    }

    /// A message, or None for one this build doesn't know or that lacks what it needs.
    /// `HookMsg::State` retains the full JSON object including `"t"`.
    pub fn from_json(v: &Json) -> Option<HookMsg> {
        Some(match msg_type(v)? {
            "state" => HookMsg::State(v.clone()),
            "open" => HookMsg::Open {
                page: text(v, "page").unwrap_or_else(|| "home".into()),
                peer: text(v, "peer"),
            },
            "note" => HookMsg::Note(Notice::from_json(v)),
            "local_saves" => HookMsg::LocalSaves {
                service: text(v, "service")?,
                path: text(v, "path").unwrap_or_default(),
            },
            "close" => HookMsg::Close,
            "cursor_lock" => HookMsg::CursorLock {
                on: v.get_bool("on")?,
            },
            "cursor_hide" => HookMsg::CursorHide {
                hidden: v.get_bool("hidden")?,
            },
            "cursor_shape" => HookMsg::CursorShape {
                handle: v.get_u64("handle")?,
            },
            "log" => HookMsg::Log(text(v, "text")?),
            "viewport" => HookMsg::Viewport {
                width: v.get_u32("width")?,
                height: v.get_u32("height")?,
                hwnd: match v.get("hwnd") {
                    Json::Null => 0,
                    h => h.as_u64()?,
                },
                api: text(v, "api").unwrap_or_default(),
            },
            "surface" => HookMsg::Surface(SurfaceMsg::from_json(v)?),
            "surface_cleared" => HookMsg::SurfaceCleared,
            _ => return None,
        })
    }

    /// The message as one line, without its `\n`.
    pub fn to_line(&self) -> String {
        if let HookMsg::State(v) = self {
            let obj = v.as_obj();
            let mut s = String::with_capacity(14 + obj.len().saturating_mul(24));
            s.push_str(r#"{"t":"state""#);
            for (k, val) in obj {
                if k == "t" {
                    continue;
                }
                s.push(',');
                let _ = crate::json::write_str(&mut s, k);
                s.push(':');
                let _ = crate::json::write_value(&mut s, val);
            }
            s.push('}');
            return s;
        }
        self.to_json().to_string()
    }

    /// Parses a [`HookMsg`] from a single JSON line.
    pub fn from_line(line: &str) -> Option<HookMsg> {
        HookMsg::from_json(&Json::parse(line)?)
    }
}
