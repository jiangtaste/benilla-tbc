//! Regression tests for the shared engine's older wire format.
//! Kept separate from build 8606 so the two layouts cannot be mistaken for each other.
#[path = "../common/mod.rs"]
mod common;

mod chat;
mod deviations;
mod handshake;
mod items;
mod update_object;
