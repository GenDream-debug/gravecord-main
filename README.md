<div align="center">

# Gravecord — Plus build (fork)

<img src="docs/media/icon.svg" alt="Gravecord icon" width="128" height="128">

**The native Discord desktop client in Rust — with the Plus features added on this fork.**<br>
A fork of [LoreanXavier/gravecord](https://github.com/LoreanXavier/gravecord) with an expanded private soundboard, local cosmetics, stream/call improvements and a hardened portable updater.

<a href="https://github.com/GenDream-debug/gravecord/releases/latest"><img src="https://img.shields.io/badge/Download%20for%20Windows-5865F2?style=for-the-badge&logo=windows&logoColor=white" alt="Download Gravecord for Windows"></a>
<a href="https://github.com/GenDream-debug/gravecord/releases"><img src="https://img.shields.io/github/v/release/GenDream-debug/gravecord?style=flat-square&label=release&color=5865F2" alt="Release"></a>
<img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-2b2b2b?style=flat-square" alt="Platform">
<img src="https://img.shields.io/badge/Rust%20%2B%20GPUI-2b2b2b?style=flat-square&logo=rust&logoColor=white" alt="Built with">
<img src="https://img.shields.io/badge/license-GPL--3.0--or--later-2b2b2b?style=flat-square" alt="License">

</div>

> [!IMPORTANT]
> This is an unofficial community fork. The original project by **LoreanXavier** lives at
> [LoreanXavier/gravecord](https://github.com/LoreanXavier/gravecord); credits and thanks go to its author.
> Gravecord is not made or endorsed by Discord, and third-party clients are against Discord's terms — use at your own risk.

## 0.7.0

This fork incorporates [upstream 0.7.0](https://github.com/LoreanXavier/gravecord/tree/2107f5e823d94f335bc5e74c4d5417455176c7fe). The in-chat YouTube and Spotify players, media streaming up to 500 MB, rich text editing and RTL, Mod View, Server Hub, extended theme support, PasscodeLock, LastOnline and OrbolayBridge are included. The optional English clip command and DPDFNet use models embedded from dc-keyword and dc-denoise. The fork retains DeepFilterNet, RNNoise, HybridAdaptive, Voice FX and the private soundboard.

## Plus features (what this fork adds)

Everything below is **on top of upstream** and was added between v0.6.1 and v0.6.16. The full version-by-version history is in [CHANGELOG.md](CHANGELOG.md).

### Private Soundboard Studio
- **Unlimited private soundboard** in a 4-tab popout: **My Sounds**, **Online**, **Favorites**, **Server Sounds**, with categories, search, favorites and drag-and-drop import (`mp3`, `wav`, `ogg`, `opus`, `flac`, `m4a`, `aac`, `webm`). Library stored in `private_soundboard` with atomic persistence, orphan pruning, waveform analysis and an LRU PCM cache.
- **Multi-layer voice TX mixer**: up to 4 overlapping sounds, Single/Overlap modes, 5 ms de-click fade-out, looping, trim/fade-in/fade-out/gain/auto-normalize, separate **Call (TX)** and **You (Monitor)** sliders, ear-only local preview and a Now Playing/Stop pill. Audio drains correctly while alone or waiting and flushes on mute/deafen/Stage/disconnect.
- **Sound Editor and hotkeys**: waveform trimmer with draggable handles and precision steppers, live playhead, fades/gain/loop, tag editing and a global hotkey recorder with conflict detection.
- **Sharing**: 1-click share to the current chat, a DM or any channel through `gravecord-sound:v1:` tokens with an Ogg Opus attachment auto-fitted under Discord's upload limit, in-chat sound cards with waveform/preview, friend picker, offline `.gcsound` bundles (export/import) and **Online** search across multiple providers.
- **Context actions**: Play in Call, Preview Locally, Share to Current Chat, Send to Friend, Edit/Trim/Hotkey, Duplicate, Export File, Delete. **Join/Leave call sounds** and soundboard layout updates in v0.6.11.
- Orphan files are moved to a recovery folder (never silently deleted) with a **Clean orphan files** action; searches are scoped, cancelled when superseded and ranked by relevance.

### LocalCosmetics, Decorations Studio & Outfits
- **LocalCosmetics without Nitro**: local banners, avatars and theme colours; local-only edits never touch Discord's theme storage. Banner sharing through sync channels uses resumable uploads, magic-byte/8 MiB validation, canonical CDN cache keys and edited-post re-import.
- **Auto-sync**: debounced publishing of local cosmetic edits to every configured sync channel, in-place post updates with fallback, payload deduplication and inline per-channel errors with Retry.
- **Decorations Studio**: reworked workspace with a live vertical profile preview (banner, avatar, decoration, nameplate, profile effect, frame, theme), aspect-preserving catalog grids, wide nameplate strips, outfit cards, quick banner/avatar popovers and hover previews. **Quick Avatar** uploads a GIF/image from PC or a direct HTTPS link (8 MiB, type and URL validation).
- **Outfits tab**: full live profile portrait for each saved outfit (banner, avatar, decoration, nameplate, theme, profile effect, frame) with 9 outfits per page and cached previews.
- **Friends & Sync tab**: synced members with status pills, last-synced time, decoration/banner previews, sharing toggles, server auto-sync channel picker and manual share-code/group-pack actions.
- **Profile banners on call tiles** (voice, DM, popout, Stage) with priority rules, lazy rate-limited fetching and animated playback; profile-effect/media rendering fixes.
- **Plugins enabled by default**: `LocalCosmetics`, `ExternalSoundboard` and `FakeNitro` now ship enabled alongside `MessageClickActions` (a one-time migration enables them without overriding later opt-outs).

### Voice, camera & audio
- **Camera background blur/replacement** powered by bundled MediaPipe Selfie Segmentation models (`selfie_segmentation.tflite`, `selfie_segmentation_landscape.tflite`) — works offline; loaded from `GRAVECORD_SEGMENTATION_MODELS`, `models` beside the executable, or the data folder's `models` directory.
- **Total background noise isolation and near-field voice gate**, plus long-call DeepFilterNet/DAVE DSP stability fixes.
- **Per-user Auto-Level Volume** (persisted toggle in user context menus) that normalizes incoming voice with silence hold so background noise between words does not raise gain.
- **Voice channel occupancy pill** (`used/limit`) in the channel list and a **speaker**-style Live indicator on the voice sidebar.
- **Screen share and media**: Win32 GDI capture fallback with Z-order occlusion checks and black-frame detection, reworked capture/encode worker, camera streaming pipeline, Opus clip audio preview and packed animation/video frames.

### Calls, streams & interface
- **Direct stream watch flow**: clicking an unwatched share starts playback directly in stream focus (joining its guild/channel first when needed), Shift-click adds multi-watch without switching focus, existing watches are kept, active shares are not toggled off, and failures offer Retry / Back to Grid / Close Stream.
- **Stream focus cleanup** and **focused call view**: centered identity with faded banner, participant/source switcher, always-visible Back to Grid with Esc hint, compact layouts, camera-off fallback and clean preview/loading/end states.
- **Call grid reflow**: shared `CallGridInsets` and area-maximizing `best_video_grid`, scrollable mixed voice strips and non-color-only speaking/soundboard/LIVE indicators.
- **Participant profile Live Statistics**: time in channel, voice activity (soundboard distinct from speech), jitter/packet loss and camera/screen-share resolution & FPS.
- **Interface additions**: desktop navigation tabs with per-tab history, **Emoji Studio** with animated WebP editing, scheduled messages, Video PiP controls, unread tracking and mention pills, soundboard echo pill, command popout/permissions, reworked themes (parser, transitions, shell, custom theme store, live preview), stacked toasts, quick-switcher destinations for Decorations/Voice & Video/Performance/Soundboard, and improved settings search.
- **Networking robustness**: stale warm-page results rejected and refetched, `READY_SUPPLEMENTAL` and private-channel pending state handled, unready-window retries, atomic writes and deduplicated profile fetches.

### Performance, updater & packaging
- **Performance HUD** (FPS, frame time, active GPU, animated tiles, image-cache memory) and **Clear Image Cache**; startup improvements and `opt-level` tuning.
- **GPU/GPUI hardening** via the vendored patch: high-performance adapter preference, device-lost recovery and hardened render-target/shader handling.
- **Transactional portable updater**: release feed points at `GenDream-debug/gravecord`, with fallbacks for REST rate-limit/404, stricter asset host/origin/filename validation, checksum parsing, PE signature validation, a rollback journal and `storage.json` backup — the update rolls back if the successor fails to launch. Corrupt `storage.json` files are backed up instead of lost.
- **Release notes in Settings > Gravecord** ("New in this version"), sanitized plain text; version/pre-release handling; **signing key rotated to the fork's own Ed25519 key**.
- **Packaging**: portable `Gravecord-windows-x64-portable.zip` + `SHA256SUMS.txt` built by the `Release Windows Portable` GitHub Actions workflow; VC++ runtime DLLs bundled, strict pre-zip allowlist and post-zip audit, user data (`private_soundboard`, `sessions`, `tokens`, `auth`, `cache`) excluded from the archive.

## Roadmap (not yet implemented)

These are planned/requested plus features that are **not in v0.6.16 yet**:

- Separate fast `ci.yml` (fmt + targeted tests on push to main) vs `release.yml`
- Automatic Safe Mode / Crash Recovery after repeated crashes at startup
- Disk-space summary + **Clear Media Cache** in Settings > Gravecord (temp caches only)
- Auto-compress chat attachments ≤ 10 MB (video/images/clips) without Nitro
- Multitrack clips (mic, friends' voices, game/stream audio) + quick compressed export
- Local Message Logger badge for edited/deleted messages
- Create soundboard sounds from video files or microphone recordings
- Share Sound Pack (whole category) + online pack sharing
- Audio Auto-Ducking and per-device audio profiles
- Export/Import Setup `.zip` without tokens (`storage.json` cleaned + soundboard, call events, banners, outfits)
- Custom Rich Presence (RPC) panel and Auto-Outfit per game / Focus Mode

## Upstream features

Gravecord is Discord's desktop client rewritten as one native Windows program: Rust throughout, drawn on the GPU with [GPUI](https://github.com/zed-industries/zed) (Zed's UI framework). No Electron, no Chromium, no Node, no web page behind the interface.

- **Calls that work with everyone**: voice, camera and Go Live with end-to-end encryption (DAVE), hardware H.264 encode/decode, noise suppression and echo cancellation.
- **Spotify Listen Along**: launches Spotify when needed, stays in sync with drift correction, supports podcasts, server listeners and a native status bar.
- **328 built-in plugins**: Vencord and Equicord plugins rewritten in Rust and compiled into the client. Nothing is injected or patched, so a Discord update cannot break them. All are off until you enable them, except `MessageClickActions` and the Plus defaults listed above. See [PLUGINS.md](PLUGINS.md) for the full list and status.
- **Native Windows integration**: tray icon with voice indicators, notifications, taskbar badges, global push-to-talk, installer/portable builds, Clips rolling buffer and editor.
- **No telemetry**: no Gravecord server, account or analytics. It talks to Discord and to GitHub for updates. See [PRIVACY.md](PRIVACY.md) for every destination and what stays on your PC.
- **Low footprint**: native app with no browser engine behind the UI (see upstream README for measured memory tables).

## Install (Windows x64)

1. Download `Gravecord-windows-x64-portable.zip` and `SHA256SUMS.txt` from the [fork's Releases page](https://github.com/GenDream-debug/gravecord/releases).
2. Verify the archive checksum, then unpack the zip and run `gravecord.exe` from its folder.
3. Settings and sign-in data live in `%LOCALAPPDATA%\gravecord`; the sign-in token is kept in Windows Credential Manager, never in a file. The portable copy checks the fork's GitHub releases for updates.

> The old repository `GenDream-debug/gravecord-main` remains only as a historical mirror of v0.6.1–v0.6.15 and receives no further updates. The original non-fork project is [LoreanXavier/gravecord](https://github.com/LoreanXavier/gravecord).

## Build from source

**Requirements:** Windows x64, Git, Rust via `rustup` (`rust-toolchain.toml` pins 1.98.1; the CI release build uses Rust stable), MSVC build tools with the C++ workload, CMake, NASM and LLVM for BoringSSL.

**GPUI checkout** (pinned Zed commit with the patch in `patches/gpui.patch`):

```bash
git clone https://github.com/zed-industries/zed vendor/zed
git -C vendor/zed checkout b5cd310b3b54dfc659fcc06453e6358843dfe216
git -C vendor/zed apply ../../patches/gpui.patch
```

**Build and run:**

```bash
cargo build --release -p gravecord
target\release\gravecord.exe
```

Run from the repository root so the app finds `app\assets`. The release workflow uses `tools/package_release.ps1` to produce `Gravecord-windows-x64-portable.zip` and `SHA256SUMS.txt`. Before sending a change:

```bash
cargo fmt
cargo clippy -- -D warnings
cargo test
```

## Project layout (main parts)

```
app/              GPUI application (binary gravecord)
  src/ui/         screens, settings pages, menus, popouts, plugin hooks
  src/plugins/    built-in plugin registry and Backup & Restore
  src/soundboard/ Private Soundboard Studio (audio, hotkeys, contract)
  src/updater.rs  automatic updates and portable update logic
  assets/         icons, branding, sounds, models/ (MediaPipe segmentation)
crates/
  dc-voice        voice/video, DAVE, soundboard_tx, noise suppression
  dc-media        camera/screen capture, H.264, camera background
  dc-clips        Clips rolling buffer
  dc-state        stores, named after Discord's official ones
  dc-gateway, dc-http, dc-auth, dc-proto, dc-intl, dc-tokens, dc-markdown, ...
xtask/            Rust tooling (cargo xtask)
tools/            release packaging and extraction scripts
patches/          the patch applied to GPUI
docs/             installer notes and screenshots
```

## Credits, license & support

- **Original project**: [gravecord](https://github.com/LoreanXavier/gravecord) by LoreanXavier — this fork would not exist without it. Upstream community: [Discord server](https://discord.gg/8UV9SQTtAB), [Patreon](https://www.patreon.com/loreanxavier).
- **Credits**: GPUI (Apache-2.0); Serein (MIT OR Apache-2.0) for parts of dc-voice, dc-media and credential/echo-cancellation code; YapFast as protocol reference; Vencord and Equicord (GPL-3.0-or-later) for the plugin behaviour ports; ClearURLs rules (LGPL-3.0); DeepFilterNet (MIT OR Apache-2.0); MediaPipe Selfie Segmentation models for camera backgrounds. Full details are in the original README and source headers.
- **License**: GNU General Public License v3.0 or later ([LICENSE](LICENSE)). Modified versions that are shared must remain open under the same terms.
- **Privacy**: see [PRIVACY.md](PRIVACY.md). **Changelog**: see [CHANGELOG.md](CHANGELOG.md). **Plugins**: see [PLUGINS.md](PLUGINS.md).
