//! Domain layer for Gravecord Voice FX: persistent store, online catalog fetcher,
//! `gravecord-vfx:v1:` chat share codec, and `dc-hotkey` bindings.

pub mod catalog;
pub mod hotkeys;
pub mod share;
pub mod store;

pub use share::VOICE_FX_SHARE_PREFIX;
pub use store::VoiceFxStore;
