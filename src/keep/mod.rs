//! Keeping a thread's claude alive after T3 lets go of it. See
//! docs/superpowers/specs/2026-12-17-keep-sessions-design.md.

pub mod cli;
pub mod client;
pub mod keeper;
pub mod launch;
pub mod state;
pub mod t3db;
pub mod wire;
