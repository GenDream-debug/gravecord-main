//! Separately pinned Ed25519 public key for authorized `GenDream-debug/gravecord-main` Setup releases.
//!
//! This module is intentionally separate from the protected upstream `release_key.rs`.
//! Populate `FORK_PUBLIC_KEY` only from the fork maintainer's persistent release signing identity.
//! Never generate keys transiently or rewrite this file in CI or `xtask`.

pub const FORK_PUBLIC_KEY: Option<[u8; 32]> = None;
