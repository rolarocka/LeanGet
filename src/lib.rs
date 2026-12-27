#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

#[cfg(feature = "chaos-hook")]
pub mod chaos_hook;
pub mod config;
pub mod core;
pub mod io;
pub mod ui;
