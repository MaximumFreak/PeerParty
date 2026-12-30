//! A game's panel: its picture lit in its own colour, Play, who can join, and what's
//! particular to this game, the rarely needed parts folded away.

mod advanced;
mod details;
mod details_join;
mod devices;
mod players;
mod widgets;

pub(super) use widgets::{choice, fold_styled, stacked};
