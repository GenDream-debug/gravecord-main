# Changelog

## 0.6.18 - 2026-12-25

### Fixes
- **Stable toolchain build fix**: fixed the message logger edit-history string types (`app/src/ui/plugin_hooks/message_logger.rs`), comparing the message's `String` content and the stored `Arc<str>` edit versions as `&str`. This eliminates the `error[E0658]: use of unstable library feature str_as_str` and the following `E0308` type mismatches on stable Rust, unblocking the `call_event` pre-publish test build and the Windows portable release workflow.

## 0.6.17 - 2026-12-25

### Highlights
- **Auto-fit uploads (<= 10 MB) & 1-click "Export for Discord"**: new `media_compress` pipeline that shrinks images (resize + JPEG/WebP quality ladder) and clips/videos (streaming frame-by-frame resolution/FPS/bitrate ladder with OpenH264 H.264 + MP4 mux) under Discord's non-Nitro attachment ceiling. Controlled by the `autoFitUploads` setting (enabled by default) and runs on bounded below-normal-priority background workers so voice and UI stay smooth. Integrated with the upload flow, upload area and upload progress UI.
- **Adaptive low-spec performance modes**: hardware tier detection (`LowSpec` / `Balanced` / `High`) with a manual `Auto` / `Low-Spec` / `Balanced` / `High` override (`hardware.perf_tier_mode`), dynamic cache and animation budgets, and bounded low-priority background worker scheduling shared by UI caches, clip export, attachment compression and sound-pack encoding. Low-spec machines (<= 8 GiB RAM, <= 4 cores, integrated GPU or <= 2 GiB VRAM) automatically get lighter settings, plus a lightweight denoise recommendation.
- **Private Soundboard category packs**: export/share soundboard categories as compact offline `.gcpack` bundles (`GCPK\x01`, streaming writer) or inline `gravecord-pack:v1:` share tokens. Oversized packs are auto-fitted under the Discord upload ceiling via an Ogg Opus bitrate ladder (96 -> 64 -> 48 -> 32 -> 24 kbps). New pack card UI and controller integration.
- **Per-device audio profiles & Auto-Ducking**: save current voice settings per input device (input/output gain, noise suppression mode, isolation strength, echo cancellation, room echo, AGC, TX/monitor volume) and auto-switch when the microphone changes (`audio.device_profiles`). New Auto-Ducking (`audio.ducking`) smoothly lowers friends while a soundboard clip plays and ducks outgoing soundboard audio while you speak, with attack/release/mic threshold/duck gain controls and a lock-free envelope follower in `dc-voice`.
- **Custom themes, saved themes & app icons**: save and favorite custom themes locally (`settings.custom_themes_saved`), pick colors straight from the screen with an eyedropper, and choose from local app icon presets applied to the window/tray.
- **Clips multitrack volumes**: per-track volume multipliers (0-200%) in the clip editor, persisted in edit metadata (`trackVolumes`) and applied across the clip buffer, MP4 export and preview audio.
- **Message logger enhancements**: edit history is now bounded by LRU entry and RAM limits (`messageLoggerLimits`, defaults 2000 entries / 16 MiB) with zero-copy `Arc<str>` storage, and messages show discrete inline edited and deleted badges.

## 0.6.16 - 2026-12-25

### Highlights
- **GitHub fork migration**: the plus build now lives at [`GenDream-debug/gravecord`](https://github.com/GenDream-debug/gravecord), a GitHub fork of [`LoreanXavier/gravecord`](https://github.com/LoreanXavier/gravecord). The update feed, repository metadata and release helper scripts point at the fork's new address; all plus features from v0.6.1 through v0.6.15 (Private Soundboard Studio, LocalCosmetics, audio/video/clip work, updater hardening, release pipeline fixes) are included unchanged.
- **Release pipeline**: tag `v0.6.16` is the first release built from the fork repository; `app/Cargo.toml` and `Cargo.lock` are bumped in step.

## 0.6.9 - 2026-12-23

### Highlights
- **Direct stream watch flow**: clicking an unwatched share from the grid or participant profile now starts playback directly in stream focus (joining its guild/channel first when needed), preserves `eye-plus` / Shift-click multi-watch add without switching focus, keeps existing watches under the automatic 3rd-stream rule, avoids toggling off active shares, and adds recoverable failure Retry alongside Back to Grid / Close Stream.
- **Stream focus cleanup**: removed the redundant bottom thumbnail strip and floating members toggle during screen-share focus only (reclaiming `68 px` of height while preserving camera-only focus, participant profile showcase, and legitimate companion cameras in outer viewport coordinates). Extended Escape handling to DM calls and popout windows.
- **Call grid reflow**: introduced shared `CallGridInsets` and area-maximizing video grid placement (`best_video_grid`) so mixed-grid layout and rendering agree 1:1 (fixing the `59 px` strip under-reservation), kept mixed voice strips and overflowing grids scrollable, and added non-color-only speaking/soundboard/compact `LIVE` indicators.
- **Participant profile live statistics**: added a compact localized **Live Statistics** section between Roles and Audio showing participant-scoped time in channel (gated by `DURATION_EXPERIMENT` and member `VoiceState.connected_at`), voice activity (keeping soundboard distinct from speech), received voice jitter/packet loss at this client, and camera/screen-share resolution & FPS (labeled Received vs Outgoing), refreshed at most once per second with immediate invalidation on selection/reconnect/leave/restart.

## 0.6.8 - 2026-12-21

### Highlights
- **Voice sidebar and Live indicator**: static and animated nameplates now fill the full row width, keep the artwork proportional and right-aligned, extend the tint to the right edge and reserve a fixed left gutter for an 8 px red Live dot. Turning Live on or off no longer shifts avatars, text or the right edge.
- **Focused call view**: centered identity with a softly faded banner, overlapping avatar (decorations and speaking ring stay outside the mask), a participant/source switcher with distinct User and Stream targets, an always-visible Back to Grid button with Esc hint, one-layer-at-a-time Esc handling, compact layouts for narrow or short windows, camera-off fallback to voice, and clean preview/connecting/loading/picture/end states. The right-hand profile panel is removed and media is centered in the freed space.
- **Profile banners on call tiles**: voice, DM, popout and Stage tiles render profile banners with a consistent priority (local shared override, guild member banner, global user banner, then USRBG), lazy and rate-limited in-call profile fetching, DPI-aware aspect-preserving decoding, a bottom gradient scrim and static or animated playback.
- **Decorations Studio and Quick Avatar**: reworked studio workspace with sticky actions, a vertical live profile preview, outfit cards, banner and avatar edit pills, and a Quick Avatar popover that uploads a GIF/image from PC or applies a direct HTTPS image link with 8 MiB, type and URL validation plus a remove action.
- **Friends & Sync tab**: new tab listing synced members with a cached, filterable and stably sorted list, status pills (synced, loading, failed, hidden), relative last-synced time, avatar decorations and banner previews, sharing toggles, server auto-sync channel picker, and manual share-code/group-pack actions.
- **Local avatars**: LocalCosmetics can now import and share a local profile avatar from a file or direct HTTPS link using the existing `local-art` media pipeline, with round-tripping keys and clear view-only or validation feedback.
- **Networking and robustness**: warm-page results that became stale in flight are rejected and refetched; READY_SUPPLEMENTAL and private-channel pending state are handled; unready-window jumps retry; start cache and plugin message logger writes are atomic; profile fetches deduplicate and cache guild/global banners; self stream preview can pause when unfocused with a persisted preference.
- **Performance and build**: capture-only cache introspection and navigation steps (`perf caches`, `go <place>`), frame-clock warmup and reduced-motion-aware pacing. The release profile now uses `opt-level = "s"` with `codegen-units = 4`, keeping `opt-level = 3` for image codecs to reduce binary size without slowing image work.

## 0.6.7 - 2026-12-20

### Highlights
- **Per-user Auto-Level Volume**: new **Auto-Level Volume** toggle in user context menus that normalizes incoming voice audio, persists the per-user preference across restarts and applies it to active calls. Gain follows the previous 10 ms block and holds during silence so background noise between words does not raise the level.
- **Voice channel occupancy pill**: limited voice channels now show a compact tabular `used/limit` pill (zero-padded single digits) in the channel list, hidden while the row action icons are hovered.
- **Performance HUD and memory tools**: the HUD now shows FPS, frame time in ms, the active GPU, animated tiles and image-cache memory, with a cached label to keep DXGI queries and formatting out of the paint loop. Added a **Clear Image Cache** action that frees images not currently drawn, and a fix for focus transitions so nameplate/animation pacing stays correct while focused. Release profile now builds with `opt-level = 3` and `codegen-units = 8`.
- **GPU and graphics robustness (GPUI patch)**: adapter selection now prefers the high-performance GPU even when the display is wired to the integrated adapter, with a stable hardware/software ranking; device-lost recovery, render-target/resource setup and shader resource handling were hardened.
- **Notifications**: app toasts now stack (the previous toast stays visible above the new one), last at least 3.5 seconds, deduplicate repeated messages and clean themselves up.
- **Quick switcher**: added direct destinations for **Decorations**, **Voice & Video**, **Performance** and **Soundboard** settings, a thin fading scrollbar, an Esc key hint and proper width constraints in the search row.
- **Soundboard**: imports now accept `.gcsound` bundles directly with a summary toast (added/failed counts) and run off the UI thread; continuous slider changes have a bounded save deadline; orphan cleanup moves unreferenced generated audio into a recovery folder instead of deleting it and adds a **Clean orphan files** action. Online sound searches are cancelled when superseded, and playback/telemetry no longer block the UI on the PCM cache.
- **Studio and decorations**: search only clones the visible catalog page, hovering no longer re-fetches friends' frames, failed previews show an explicit reason with a Retry action, and sync status shows a working state. Profile-effect layer delays are bounded against malformed network values, and failed layers no longer keep static cards repainting.
- **Settings and search**: settings search reuses its first match per entry, the Performance/GPU section appears at the top of Appearance, and long labels truncate correctly in the header. Tester and soundboard rows wrap cleanly, and noise suppression toggles report the selected mode via toast.

## 0.6.6 - 2026-12-19

### Highlights
- **Local cosmetics auto-sync**: new **Auto-sync my changes** toggle (enabled by default) that debounces local cosmetic edits and publishes them to every configured sync channel. Existing decoration posts are updated in place (with fallback to a new post if the old one is gone), successful payloads are deduplicated, and per-channel sync errors now show inline with a Retry action. Syncing also shares local avatars alongside banners, using a dedicated attachment tag so imports restore the correct image.
- **Studio artwork resilience**: effect tiles now try a lightweight static preview chain (`thumbnailPreviewSrc` -> `reducedMotionSrc` -> `staticFrameSrc` -> first layer) and static Studio previews are downscaled off-thread to 512 px, while full multi-layer animation remains on the live preview. Catalog, image and GIF decode failures are tracked per item, retried automatically where safe, and surfaced with a short reason (HTTP status, timeout, truncated body) plus a **Retry missing artwork** button. Hover previews no longer go stale or inherit another effect's layers.
- **Online soundboard search**: provider search pages are scoped to the results section so unrelated discovery feeds and sidebars are excluded, results are ranked by relevance and deduplicated, stale responses during search debounce are ignored, and submitting a query clears the selected category pill. Tuna searches no longer force the trending sort.
- **Release pipeline**: repaired the vendored GPUI patch context lines so `git apply` accepts it in CI; the 0.6.6 release is built by the fixed workflow.

## 0.6.5 - 2026-12-19

### Highlights
- **Outfits tab portraiture**: saved outfits now render a full live profile portrait (banner, avatar and avatar decoration, nameplate, display name style, theme colours, profile effect and profile frame with overflow layers) instead of a compact thumbnail, with responsive card widths, paginated grids (9 outfits per page) and bounded loading/pinning of preview media. Preview images are cached per outfit without replacing the equipped avatar or banner, failures are remembered per image and retried when returning to the Outfits section.
- **Local theme colours**: with the local `LocalCosmetics` plugin active, theme colours can be edited and cleared directly in the profile editor without Nitro. Clearing a local override exposes the underlying Discord theme in the preview, and pending theme colour changes are split into local storage so they are never written to Discord.

### Tests
- Added coverage for outfit grid width/pagination constraints, outfit preset serialization and legacy defaults, local theme draft/clear precedence, and local-only theme colour saving.

## 0.6.4 - 2026-12-19

### Highlights
- **Private Soundboard Studio**: new unlimited private soundboard with a 4-tab popout (**My Sounds**, **Online**, **Favorites**, **Server Sounds**), category pills, search, favorites, drag-and-drop import, and support for `mp3`, `wav`, `ogg`, `opus`, `flac`, `m4a`, `aac` and `webm`. Files are stored under `private_soundboard` with atomic persistence, orphan pruning, waveform analysis and an LRU PCM cache.
- **Mixer, playback and telemetry**: multi-layer voice TX mixer with up to 4 overlapping sounds, Single (replace) and Overlap modes, 5 ms de-click fade-out, looping, trim/fade-in/fade-out/gain/auto-normalize, Dual `Call (TX)` / `You (Monitor)` mixer sliders, ear-only local preview with no TX leakage, and a live Now Playing/Stop pill with progress. Soundboard audio now keeps draining while alone or waiting so progress and completion work, and flushes immediately on mute/deafen, Stage, or disconnect.
- **Sound Editor and hotkeys**: waveform trimmer with draggable start/end handles, precision steppers, live playhead, fade and gain controls, loop toggle, emoji/accent/category editing, plus a global hotkey recorder with conflict detection and Win32 global hotkeys.
- **Sharing and Online soundboard**: 1-click share of private sounds to the current chat, a DM or any channel through `gravecord-sound:v1:` tokens with an Ogg Opus attachment auto-fitted under Discord's upload limit; in-chat sound cards with waveform and preview, friend share picker, offline `.gcsound` bundles, and an Online tab searching/trending across multiple providers with isolated downloads.
- **Private Soundboard context menu**: tile actions for Play in Call, Preview Locally, Share to Current Chat, Send to Friend, Edit / Trim / Hotkey, Duplicate, Export File and Delete.
- **Decorations Studio**: reworked Decorations settings into a studio workspace with a live vertical profile preview (banner, avatar, decoration, nameplate, profile effect, frame and theme), responsive aspect-preserving catalog grids, wide nameplate preview strips, quick banner popover and instant hover previews.
- **Profile effects and media rendering**: one-shot profile effects restart infinitely, profile-effect streams and local decoration/effect/nameplate tiles loop infinitely, decoration/effect tiles preserve their natural proportions with contain rendering, nameplates crop right-anchored, and profile frame previews no longer hide overflow layers.
- **Plugins**: `LocalCosmetics`, `ExternalSoundboard` and `FakeNitro` are now enabled by default alongside `MessageClickActions`. Existing installations get a one-time migration (with a storage backup) that enables them while preserving any later user opt-out.
- **Updater**: update feed fixed to the fork's GitHub repository; REST rate-limit/404 handling falls back to the releases list or the public release page; stricter asset host/origin and filename validation; checksum parsing accepts BOM and dist prefixes; version parsing supports build metadata and hyphenated pre-release identifiers; portable updates are now transactional with a rollback journal, PE signature validation and storage backup, rolling back if the successor fails to launch.
- **Packaging and CI**: release workflow builds with Rust stable; packaging scripts pass `GRAVECORD_BUILD_TAG` and exclude `private_soundboard`, `sessions`, `tokens`, `auth` and general `cache` directories from the portable archive and its audit.

## 0.6.3 - 2026-12-18

### Highlights
- **Camera effects**: local camera background blur and replacement powered by the bundled MediaPipe Selfie Segmentation models (`selfie_segmentation.tflite` and `selfie_segmentation_landscape.tflite`). They work offline and load from `GRAVECORD_SEGMENTATION_MODELS`, the `models` folder beside the executable, or the data folder's `models` directory.
- **Desktop tabs and new views**: desktop navigation tabs with per-tab navigation history, invite responses that launch applications, game Library context menu, Emoji Studio with animated WebP editing, picker sorting and locked/available emoji handling, scheduled messages, Video PiP controls, unread tracking and floating rail mention pills, voice invite suggestions, soundboard echo pill, command popout and permissions, profile banner editor and editor preview improvements.
- **Themes**: updated theme parser and layout (transitions, shell, custom theme store and live preview) and stylesheet-driven list interactions.
- **Screen share and media**: Win32 GDI screen capture fallback with Z-order occlusion checks, black-frame detection, reworked capture/encode worker, camera streaming pipeline for Go Live, clip audio preview (Opus), packed stored frames for animations and video frames.
- **Voice**: long-call DSP/DeepFilterNet stability measurements and fixes, DAVE and stream connection, video receive/send and voice player improvements.
- **Updater and settings**: GitHub release notes (sanitized plain text) shown in Settings > Gravecord ("New in this version"), version comparison and nightly/build tag date handling, `storage.json` backup preserved when the file is corrupt.
- **Packaging**: stricter pre-zip allowlist and post-zip audit (no user data, logs, caches or stray executables), VC++ runtime DLL bundling, updated release workflow.

### Packaging
- Portable Windows x64 release rebuilt for 0.6.3, preserving the existing anti-flicker fixes, Decorations (Local) layout, and security invariants.

## 0.6.2 - 2026-12-18

### LocalCosmetics: reliable local banner sharing
- **Publish to Sync Channel** now sends a single message that contains both the `gravecord-decor:v1:...` payload (`banner_from_attachment: true`) and the local banner file as a Discord attachment. The upload uses the resilient resumable upload flow (`Request::PublishLocalCosmetics`), keeps `payload_json.content` alongside `files[0]`, replaces the previous post only after the new one succeeds, and reports real errors instead of optimistic toasts.
- **Share Mine in Chat** now attaches a local `file://` banner to the composer together with the share code (or shows an explicit hint if no channel is open), instead of silently dropping the banner. Group packs with local files point the user to Publish to Sync Channel / Share Mine in Chat.
- **Publish to Sync Channel** is also available from Home/DM when a sync channel is already registered.
- Local banner uploads validate magic bytes and file size (<= 8 MiB) and normalize `.image` / extensionless files to the real extension (`.gif`, `.webp`, `.png`, `.jpg`) with the description `Gravecord shared banner`.
- Receiver side: `resolve_message_banner_attachment` recognizes attachments by content type, extension, or the `Gravecord shared banner` description; edited/updated posts on the same message id are re-imported; periodic sync fetches recent history without `after` so refreshed attachment URLs and in-place edits are detected.
- Disk cache keys for Discord CDN attachments now ignore volatile signing parameters (`ex`, `is`, `hm`) via `canonical_cache_key`, so refreshed URLs hit the cache without aliasing different attachments; removed the stale cache alias fallback so new banner bytes are actually downloaded.
- Animation is still detected by magic bytes (GIF/WebP/APNG) and rendered with `cover` framing across popout, full profile, DM sidebar and BannersEverywhere.

### Packaging
- Portable Windows x64 release rebuilt for 0.6.2, preserving the existing anti-flicker fixes, Decorations (Local) layout, and security invariants.
