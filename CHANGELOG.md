# Changelog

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
