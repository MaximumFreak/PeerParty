//! Shared gamepad types and button bitmasks re-exported from `pad_common`.

pub(super) use crate::pad_common::disambiguate_device_labels;
pub use crate::pad_common::{
    BACK, DOWN, DeviceInfo, DeviceKind, DevicePin, EAST, HOME, Haptic, LB, LEFT, LSTICK, NORTH,
    QUICK_ACCESS, RB, RIGHT, RSTICK, SOUTH, START, State, Style, TRIG_LT, TRIG_RT, UP, WEST, names,
};
