# GitHub Releases Auto-Update (Hybrid Approach A)

Date: 2026-12-08
Status: Approved design specification.

## Goal and approved choices

Smart Subtitles ships packages for Windows, macOS, and Linux via GitHub Releases (`Tomato1337/smart-subtitles`). Users need reliable update notifications and in-app updates without breaking Linux system package managers or local source builds.

The approved design uses **Hybrid Approach A**:

- **Signed self-update** (`tauri-plugin-updater`) on platforms that can safely replace their own executable: Windows (NSIS `passive` installer), macOS (universal `.app.tar.gz`), and Linux AppImage.
- **Guided external-package update** on Linux installations managed by system package managers (`.rpm` on Fedora/openSUSE, `.deb` on Debian/Ubuntu/Mint, `.pkg.tar.zst` on Arch/Manjaro/EndeavourOS, plus an `unknown` fallback for local or manual builds). These installations read the same `latest.json` release manifest, fetch release notes and asset URLs, and present a direct package download plus a copyable package-manager command (`dnf`, `apt`, `pacman`) instead of attempting to overwrite root-owned binaries.

Out of scope: silent forced updates without user confirmation, automatic privilege escalation (`pkexec`/`sudo`), interrupting playback with an update banner on `/player`, updating from unsigned manifests, and automatic release promotion from draft to published.

## Signing, updater configuration, and `latest.json`

### Key management

- A dedicated Tauri minisign keypair is generated offline via `npx tauri signer generate --ci -w ~/.tauri/smart-subtitle.key` with file mode `600` (`~/.tauri` mode `700`).
- The private key never enters the repository and is never printed to logs or terminal output. It is uploaded once to GitHub Actions repository secrets as `TAURI_SIGNING_PRIVATE_KEY` (with optional `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` if the maintainer later rotates to a password-protected key).
- Only the single-line base64 public key from `~/.tauri/smart-subtitle.key.pub` is committed into `src-tauri/tauri.conf.json`.

### Tauri configuration split

- `src-tauri/tauri.conf.json` configures the runtime updater plugin while keeping `bundle.createUpdaterArtifacts` unset so local builds (`npm run build:rpm`, `npm run build:deb`, `npm run build:appimage`, `npm run build:mac`, `npm run build:windows`) succeed without a signing key:
  - `plugins.updater.pubkey`: embedded minisign public key string.
  - `plugins.updater.endpoints`: `["https://github.com/Tomato1337/smart-subtitles/releases/latest/download/latest.json"]`.
  - `plugins.updater.windows.installMode`: `"passive"`.
- `src-tauri/tauri.updater.conf.json` contains `{"bundle":{"createUpdaterArtifacts":true}}` and is merged only during signed tag builds in CI via `--config src-tauri/tauri.updater.conf.json`.

### Manifest format (`latest.json`)

Published as an asset on every tagged GitHub Release so `.../releases/latest/download/latest.json` always resolves to the newest published release:

```json
{
  "version": "0.5.3",
  "notes": "Smart Subtitles v0.5.3. Подробный список изменений доступен на странице релиза GitHub.",
  "pub_date": "2026-12-08T01:40:00Z",
  "platforms": {
    "windows-x86_64": {
      "signature": "<base64 minisign signature>",
      "url": "https://github.com/Tomato1337/smart-subtitles/releases/download/v0.5.3/smart-subtitle_0.5.3_x64-setup.exe"
    },
    "darwin-aarch64": {
      "signature": "<base64 minisign signature>",
      "url": "https://github.com/Tomato1337/smart-subtitles/releases/download/v0.5.3/smart-subtitle.app.tar.gz"
    },
    "darwin-x86_64": {
      "signature": "<base64 minisign signature>",
      "url": "https://github.com/Tomato1337/smart-subtitles/releases/download/v0.5.3/smart-subtitle.app.tar.gz"
    },
    "linux-x86_64": {
      "signature": "<base64 minisign signature>",
      "url": "https://github.com/Tomato1337/smart-subtitles/releases/download/v0.5.3/smart-subtitle_0.5.3_amd64.AppImage"
    }
  }
}
```

Both `darwin-aarch64` and `darwin-x86_64` reference the universal macOS updater archive (`*.app.tar.gz`) and its matching `.sig` signature.

## Release pipeline (`.github/workflows/release.yml`)

- **Least-privilege permissions:** Top-level permissions remain `contents: read`. Only the final `release` job receives `permissions: { contents: write }`.
- **`verify-tag` (tags only):**
  - Verifies `github.ref_name == v<version>` against `src-tauri/tauri.conf.json`.
  - Verifies `TAURI_SIGNING_PRIVATE_KEY` is non-empty via `HAS_SIGNING_KEY: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY != '' }}` without ever exposing or echoing the secret; fails fast with a Russian error message if missing.
  - Exports `version` via `$GITHUB_OUTPUT` for the `release` job.
- **Platform build jobs:**
  - `fedora` (`.rpm`) and `arch` (repacked `.pkg.tar.zst`) build unsigned and do not receive signing secrets.
  - `debian`, `macos`, and `windows` branch on `github.ref_type`:
    - On `tag`: pass `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` in `env` and pass `--config src-tauri/tauri.updater.conf.json` to `tauri-apps/tauri-action@v0`.
    - On `workflow_dispatch`: build unsigned without `--config src-tauri/tauri.updater.conf.json` or secrets so manual test runs work unconditionally.
  - Updater artifacts are uploaded alongside installers using `if-no-files-found: ignore` for manual runs:
    - `debian`: `deb` (`*.deb`), `appimage` (`*.AppImage`), `appimage-sig` (`*.AppImage.sig`).
    - `macos`: `dmg` (`*.dmg`), `macos-updater` (`*.app.tar.gz` and `*.app.tar.gz.sig` from `universal-apple-darwin/release/bundle/macos/`).
    - `windows`: `windows` (`*-setup.exe`), `windows-sig` (`*-setup.exe.sig`).
- **`release` job (tags only, depends on `verify-tag` and all build jobs):**
  - Downloads all artifacts into `artifacts/` (`merge-multiple: true`).
  - Matches exactly one bundle and non-empty matching `.sig` per self-update platform (`*-setup.exe`, `*.app.tar.gz`, `*.AppImage`), trims CR/LF from signatures, and writes `artifacts/latest.json` with `jq`.
  - Validates `artifacts/latest.json` with `jq -e` to ensure `version`, `pub_date`, `notes`, and all four platform entries have non-empty HTTPS GitHub `url` and `signature`; fails the job if anything is missing.
  - Generates `artifacts/SHA256SUMS.txt` over all files in `artifacts/` (excluding `SHA256SUMS.txt` itself, including `latest.json`, `.app.tar.gz`, `.sig`, and all installers).
  - Creates or reuses the draft release for `TAG` and uploads every file in `artifacts/*` with appropriate `Content-Type` (`application/json` for `.json`, `text/plain; charset=utf-8` for `.txt`/`.sig`, `application/octet-stream` for binaries).

## Rust backend (`src-tauri/src/updater.rs` and config)

### Dependencies and plugin registration

- `src-tauri/Cargo.toml` sets `repository = "https://github.com/Tomato1337/smart-subtitles"` and adds `tauri-plugin-updater = "2"` and `semver = "1"` under desktop targets (`cfg(not(any(target_os = "android", target_os = "ios")))`).
- `src-tauri/src/lib.rs` registers `.plugin(tauri_plugin_updater::Builder::new().build())`, exposes the four IPC commands in `generate_handler!`, and spawns a background startup check 3 seconds after launch when `config.updates.auto_check` is `true`.

### Configuration

All config surfaces change together:

- `src-tauri/src/config.rs`: `Updates` struct (`#[serde(default, rename_all = "camelCase")]`) on `Config`:
  - `auto_check: bool` (default `true`)
  - `skipped_version: String` (default `""`)
  Existing `config.json` files without `updates` continue loading with defaults.
- `src-tauri/src/setup.rs`: validates `updates.skipped_version` is either empty or a valid SemVer string (`semver::Version::parse`, no leading `v`, max 64 characters). All config writes pass through `setup::apply`.
- `src-tauri/src/setup_guide.md`: documents `updates.autoCheck` and `updates.skippedVersion` in «Config fields» so `setup::tests::agent_guide_documents_every_config_field` passes.

### Mode and Linux package detection

- Windows and macOS always resolve to `(UpdateMode::SelfUpdate, None)`.
- Linux resolves to `(UpdateMode::SelfUpdate, None)` when `app.env().appimage.is_some()`.
- Otherwise Linux resolves to `(UpdateMode::ExternalPackage, Some(kind))`, where `kind` is detected off the main thread (`spawn_blocking` / 2s timeout):
  1. Ownership query on `std::env::current_exe()` via `proc::command`: `rpm -qf`, `dpkg-query -S`, `pacman -Qo`.
  2. If unowned and running from a Cargo build path (`target/debug` or `target/release`), `LinuxPackageKind::Unknown`.
  3. Otherwise fallback to `/etc/os-release` parsing (`parse_os_release_package_kind`): Fedora/RHEL/SUSE -> `Rpm`, Debian/Ubuntu/Mint/Pop -> `Deb`, Arch/Manjaro/EndeavourOS/CachyOS -> `Arch`, else `Unknown`.

### Network security, checks, install, and skip

- **HTTP client:** dedicated `reqwest` client honoring system proxy env vars, `User-Agent: smart-subtitle/<version>`, 15s manifest timeout, 4s best-effort timeout for optional GitHub API release metadata (`/releases/tags/v{ver}`), and a strict redirect policy allowing at most 5 redirects exclusively to `https://` hosts matching `github.com`, `api.github.com`, or `*.githubusercontent.com`.
- **Concurrency:** `UpdateRuntime` stored on `AppState` holds a `tokio::sync::Mutex<()>` serializing checks and installs, the latest `UpdateState`, and the cached `tauri_plugin_updater::Update` handle. Active `Downloading` / `Installing` states are never disrupted by overlapping check requests.
- **`check(st, manual)`:**
  - Manual checks immediately transition to and emit `Checking`; silent startup checks (`manual == false`) do not flash `Checking` and remain `Idle` on failure (redacted log to `app.log`, no `notify::push`).
  - `SelfUpdate` builds the updater with a 15s timeout and an `on_before_exit` hook that calls `card_jobs.shutdown()` and closes active playback sessions so Windows NSIS never leaves orphaned `ffmpeg` processes. On available update, caches the pending handle, normalizes version without leading `v`, performs a best-effort 4s GitHub API fetch for full Markdown release notes (falling back to `latest.json` `notes`), and computes `skipped` against `config.updates.skipped_version`.
  - `ExternalPackage` fetches `latest.json`, compares SemVer with `env!("CARGO_PKG_VERSION")`, optionally enriches notes and exact asset `browser_download_url` from `/releases/tags/v{ver}` (falling back to deterministic release filenames), strictly validates that `download_url` starts with `https://github.com/Tomato1337/smart-subtitles/releases/download/` and the filename matches `[A-Za-z0-9._-]+`, and builds the single-quoted `curl` + `dnf`/`apt`/`pacman` command (`None` for `Unknown`).
- **`install(st)`:**
  - Rejects non-`SelfUpdate` platforms with a Russian error.
  - Uses the cached pending update (or re-checks if absent), emits `Downloading` (`downloaded`, `total`) throttled to >= 100ms intervals, transitions to `Installing` in `on_download_finish`, cleanly shuts down `card_jobs` and active sessions, and restarts the app via `app.restart()`.
  - On failure, retains `update` inside `UpdateState::Error` so the user can retry or open GitHub directly.
- **`skip(st, version)`:**
  - Trims and strips any leading `v`, validates empty or SemVer, persists via `setup::apply(..., By::App)`, updates `skipped` on any cached `Available` state, emits `update:state`, and returns the updated state.

## IPC contract

Commands in `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, and `src/common/api/tauri.ts`:

| Command | Arguments | Return | Behavior |
|---|---|---|---|
| `update_status` | none | `UpdateState` | Returns cached state without triggering network I/O |
| `update_check` | none | `Result<UpdateState>` | Runs a manual check and emits `update:state` transitions |
| `update_install` | none | `Result<()>` | Downloads, verifies signature, installs, and restarts (`selfUpdate` only) |
| `update_skip` | `{ version: string }` | `Result<UpdateState>` | Persists `updates.skippedVersion` and updates cached state |

Event in `AppEvents` (`src/common/api/tauri.ts`):

- `update:state`: `UpdateState`

Shared payload types (`src/common/types/ipc.ts`, mirrored 1:1 in `src-tauri/src/updater.rs` with `camelCase`):

```ts
export type UpdateMode = 'selfUpdate' | 'externalPackage'
export type LinuxPackageKind = 'rpm' | 'deb' | 'arch' | 'unknown'

export type UpdateInfo = {
  currentVersion: string
  version: string
  pubDate: string | null
  notes: string
  releaseUrl: string
  mode: UpdateMode
  packageKind: LinuxPackageKind | null
  downloadUrl: string | null
  installCommand: string | null
  skipped: boolean
}

export type UpdateState =
  | { status: 'idle'; currentVersion: string; mode: UpdateMode; packageKind: LinuxPackageKind | null }
  | { status: 'checking'; currentVersion: string; mode: UpdateMode; packageKind: LinuxPackageKind | null }
  | { status: 'upToDate'; currentVersion: string; mode: UpdateMode; packageKind: LinuxPackageKind | null; checkedAt: number }
  | { status: 'available'; currentVersion: string; mode: UpdateMode; packageKind: LinuxPackageKind | null; update: UpdateInfo; checkedAt: number }
  | { status: 'downloading'; currentVersion: string; mode: UpdateMode; packageKind: LinuxPackageKind | null; update: UpdateInfo; downloaded: number; total: number | null }
  | { status: 'installing'; currentVersion: string; mode: UpdateMode; packageKind: LinuxPackageKind | null; update: UpdateInfo }
  | { status: 'error'; currentVersion: string; mode: UpdateMode; packageKind: LinuxPackageKind | null; message: string; update?: UpdateInfo | null; checkedAt: number }
```

## Frontend module (`src/modules/Updates/`) and UI

Follows FEOD (`oxlint.config.ts`) and Material 3 Expressive (`@tomato1337/m3e-react`) conventions:

- **Public surface (`src/modules/Updates/index.ts`):** exports only the store hooks/actions, `useUpdateEvents`, `UpdateBanner`, and `UpdateDialog`.
- **State and events (`store/updateStore.ts`, `useUpdateEvents.ts`):** Zustand store holding `state`, `dialogOpen`, and session-scoped `bannerDismissedVersion`. `useUpdateEvents()` runs once in `Root` (`src/app/router.tsx`), hydrates `update_status`, and listens to `update:state`.
- **Home screen banner (`ui/UpdateBanner.tsx`):**
  - Rendered on `HomeScreen` inside the top stack when `!loading`, independent of `pickHomeAttention` so critical `ffmpeg`/LLM warnings are never obscured. Never mounted on `/player`.
  - Shown inside `<Presence>` (`m3e-motion-pop`) when an unskipped update is available (and not dismissed for the session) or while downloading/installing.
  - Offers «Обновить» / «Подробнее» (opens `UpdateDialog`) and a session-only dismiss action («Позже»).
- **Update dialog (`ui/UpdateDialog.tsx`):**
  - Mounted in `Root` inside `<Presence>` using the kit's native `<Dialog>`. Becomes non-dismissible (`dismissible={false}`, no-op `onClose`) during `downloading` and `installing`.
  - Displays version badge (`v{current} → v{next}`), Russian-formatted release date, and release notes inside an explicit `max-h-[280px] overflow-y-auto` container (WebKitGTK-safe) rendered with `react-markdown` + `remark-gfm` + `remark-breaks` (images stripped; `https://` links open via `api.openUrl`).
  - `selfUpdate` mode: determinate/indeterminate progress bar (`motion-reduce:transition-none`) with downloaded/total bytes and percentage, installing spinner, active-session playback stop notice, «Установить и перезапустить», «Позже», «Пропустить версию» (or «Версия пропущена» chip when already skipped), and «Открыть на GitHub».
  - `externalPackage` mode: package-manager-specific Russian instructions (`rpm`, `deb`, `arch`, `unknown`), copyable monospace shell command with clipboard toast («Команда скопирована»), primary download button when `downloadUrl` exists, «Открыть на GitHub», «Позже», and «Пропустить версию».
  - Error state inside the dialog displays the redacted Russian error, «Повторить», and «Открыть на GitHub».
- **Settings integration (`SystemSection.tsx`, `settingsDiff.ts`, `settingsIndex.ts`):**
  - New «Обновления» `SettingGroup` at the top of System settings with:
    1. Version & live update status row (`focusId="updates.check"`) with «Проверить обновления» or «Обновить до vX.Y.Z».
    2. «Проверять обновления при запуске» switch (`updates.autoCheck`), participating in unsaved diff tracking (`system` section) and settings search keywords.

## Error handling and testing

### Error handling

- All third-party errors and URLs pass through `logs::redact` before writing to `logs/app.log`.
- Startup auto-check failures fail silently back to `Idle` so offline use or GitHub rate limits never interrupt launching a film.
- Manual checks and installs surface concise Russian error messages inside Settings and `UpdateDialog` with a retry action and direct GitHub Releases fallback.
- Signature mismatches, non-HTTPS redirects, and invalid external package filenames are rejected before download or command rendering.

### Test coverage

- **Rust unit tests (`cargo test --manifest-path src-tauri/Cargo.toml`):**
  - `updater`: SemVer comparison, `latest.json` parsing, `/etc/os-release` mapping, package URL/command generation and filename-injection rejection, redirect host allowlist.
  - `config` & `setup`: backward-compatible `Updates` deserialization, `updates.skippedVersion` validation, `setup_guide.md` field coverage (`agent_guide_documents_every_config_field`).
  - `ipc_contract`: exact 1:1 command and event parity between Rust and TypeScript.
- **Frontend tests (`npm test`, `npm run type-check`, `npm run lint`):**
  - `updateStore.test.ts`: hydration, state transitions, skip, dismiss, dialog open/close.
  - `UpdateUi.test.tsx`: `UpdateBanner` visibility/dismiss/progress, `UpdateDialog` for `selfUpdate` (progress + install), `externalPackage` (`rpm`/`deb`/`arch`/`unknown` copy command & openUrl), and `error` recovery.
  - `SettingsUi.test.tsx`: «Обновления» group in `SystemSection` and `updates.autoCheck` config diffing.
- **CI & release verification:**
  - YAML validation of `.github/workflows/release.yml` and dry-run verification of `latest.json` generation, strict `jq` validation (positive and missing/empty signature negative cases), and `SHA256SUMS.txt` generation.
  - Maintainer setup before the first signed release tag: configure `TAURI_SIGNING_PRIVATE_KEY` in `Tomato1337/smart-subtitles` repository secrets from `~/.tauri/smart-subtitle.key`, bump version, push `v*` tag, inspect the draft release assets (`latest.json`, `.sig`, `.app.tar.gz`, installers, `SHA256SUMS.txt`), and publish the release.
