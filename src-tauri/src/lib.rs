//! A2Tools DPS Meter.
//!
//! The crate is split in two by the `desktop` feature, and the line is load
//! bearing rather than tidy-mindedness. Everything outside the feature — the
//! packet parser, the combat aggregation, the Evidence Slice builder — must
//! compile to `wasm32-unknown-unknown`, because the log service re-derives an
//! uploaded fight by running *this* code rather than trusting the numbers a
//! client sent. Anything that reaches for Tauri, pcap, HTTP or Windows lives
//! behind the feature.
//!
//! CI builds both. If a `use` of the desktop half creeps into the parser half,
//! the wasm build fails rather than the divergence being discovered later in a
//! log whose numbers nobody can reproduce.

// ── parser core: must stay wasm-clean ──────────────────────────────────────
pub mod capture;
pub mod clock;
pub mod combat;
pub mod entity;
pub mod i18n;
pub mod rederive;
pub mod supporters;
pub mod pairings;
pub mod ranks;
pub mod data_files;
pub mod char_keys;
#[cfg(all(debug_assertions, feature = "desktop"))]
pub mod dev_replay;
#[cfg(feature = "online")]
pub mod cdn;

// ── desktop only ───────────────────────────────────────────────────────────
#[cfg(feature = "online")]
pub mod account;
#[cfg(feature = "desktop")]
pub mod config;
#[cfg(feature = "desktop")]
pub mod history;
#[cfg(feature = "desktop")]
pub mod logging;
#[cfg(feature = "desktop")]
pub mod platform;
#[cfg(feature = "desktop")]
pub mod plugins;
#[cfg(feature = "desktop")]
mod tray;
#[cfg(feature = "desktop")]
pub mod ui_scale;
#[cfg(feature = "online")]
mod boss_report;
#[cfg(feature = "online")]
mod feedback;
#[cfg(feature = "online")]
mod update_check;
#[cfg(feature = "online")]
mod game_data;
#[cfg(feature = "online")]
mod supply_report;
#[cfg(feature = "online")]
mod gather_report;
#[cfg(feature = "online")]
mod power_report;
pub mod power_changes;
#[cfg(feature = "online")]
mod ranking_report;
#[cfg(feature = "online")]
mod party_presence;
#[cfg(feature = "online")]
mod presence;
#[cfg(feature = "desktop")]
pub mod character_sheets;
#[cfg(feature = "desktop")]
pub mod share;
#[cfg(feature = "online")]
pub mod stream_overlay;
#[cfg(feature = "online")]
pub mod backup;
#[cfg(feature = "desktop")]
mod npcap_setup;

#[cfg(feature = "desktop")]
mod app;
#[cfg(feature = "desktop")]
mod fp_pin;
#[cfg(feature = "desktop")]
mod damage_numbers;
#[cfg(feature = "desktop")]
mod game_menus;
#[cfg(feature = "desktop")]
mod layout;
#[cfg(feature = "desktop")]
mod window_diagnostics;
#[cfg(feature = "desktop")]
mod server_clock;

#[cfg(feature = "desktop")]
mod atomic_file;
#[cfg(feature = "desktop")]
mod blocking;

#[cfg(feature = "desktop")]
pub use app::run;
