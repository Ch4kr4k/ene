//! One ene chat without a terminal: what the terminal REPL, `ene
//! desktop-agent` (the web app) and `ene acp serve` (editors) share.
//!
//! Nothing here may draw or read keys. Code that has to reach the user goes
//! through [`front_end::FrontEnd`], which each of them implements. The chat
//! itself (`LiveCli`) still lives in `ene-tui` and moves here in steps.

pub mod cost;
pub mod front_end;
pub mod step_stats;
pub mod usage_log;
