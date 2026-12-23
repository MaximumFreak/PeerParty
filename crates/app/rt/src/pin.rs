//! A specific physical controller pinned to a player (`--inputs xinput:0,wgi:...,hid:...`).

/// A specific physical controller pinned to a player (`--inputs xinput:0,wgi:...,hid:...`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DevicePin {
    /// XInput slot index (`0..4`).
    XInput(u32),
    /// Non-zero Windows.Gaming.Input device identifier hash.
    Wgi(u64),
    /// Non-zero HID device key hash.
    Hid(u64),
}

impl DevicePin {
    /// Parses a pin token: `xinput:0..3`, `wgi:<hex>`, or `hid:<hex>`.
    pub fn parse(raw: &str) -> Option<DevicePin> {
        let s = raw.trim().to_ascii_lowercase();
        let (kind, val) = s.split_once(':')?;
        match kind {
            "xinput" | "xi" => {
                let slot: u32 = val.parse().ok()?;
                (slot < 4).then_some(DevicePin::XInput(slot))
            }
            "wgi" => {
                let id = u64::from_str_radix(val, 16).ok()?;
                (id != 0).then_some(DevicePin::Wgi(id))
            }
            "hid" => {
                let key = u64::from_str_radix(val, 16).ok()?;
                (key != 0).then_some(DevicePin::Hid(key))
            }
            _ => None,
        }
    }

    /// Canonical token for `--inputs` and `ui.json`.
    pub fn to_token(self) -> String {
        match self {
            DevicePin::XInput(slot) => format!("xinput:{slot}"),
            DevicePin::Wgi(id) => format!("wgi:{id:016x}"),
            DevicePin::Hid(key) => format!("hid:{key:016x}"),
        }
    }
}
