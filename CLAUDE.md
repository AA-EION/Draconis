# Draconis — Claude Code guidance

## Project overview

Draconis is a launcher for **Titanfall 2 + Northstar**. The macOS app (`Draconis/`, SwiftUI + Liquid Glass, macOS Tahoe 26+) runs the game through **CrossOver** or **Draconis Wine** (its own open-source Wine, for players without CrossOver; see "Draconis Wine" below). The Linux and Windows app (a Rust UI in `Desktop/` driving a Swift engine in `CrossPlatform/`) is described under "Linux and Windows". Both build on `Core/` (DraconisCore). The codebase is Swift 5.10 / Swift 6 strict concurrency.

## Key architecture

- `AppEnvironment` — `@MainActor` ObservableObject, single source of truth; all UI state and async actions live here.
- Services are `actor`-isolated singletons (`NorthstarUpdater.shared`, `MaximaService.shared`, etc.). Never call actor methods from synchronous SwiftUI view bodies — use `@Published` properties on `AppEnvironment` instead.
- `PathResolver` — all filesystem paths. Downloads go to `PathResolver.downloadsCache` (`~/Library/Application Support/Draconis/Downloads/`).
- `DownloadCoordinator` — wraps `URLSessionDownloadDelegate` for streamed progress. Reports `fraction = -1` when `Content-Length` is absent. All downloads share one session that is never invalidated: on Linux, invalidating a session from its own delegate frees libcurl's `_MultiHandle` while in use and crashes. Never create short-lived `URLSession`s.
- Every Windows program runs through `WineBackendManager`: `spawn(...)` for long-running ones (games, launchers), `launchAndWait(...)` for helpers that need an exit code (installers, `reg`). CrossOver bottles → `cxstart --bottle <name> [--wait]`; Draconis Wine prefixes → `WineEngine.run/spawn`. Both go through `CleanSpawn`.
- Never call `Process.waitUntilExit()` from async code — use `ProcessRunner.runUntilExit(_:)` (handler installed before `run()`, resumes once).
- Bottle creation goes through `WineBackendManager.createBottle(name:backend:)` → `WineBottleCreator` (`cxbottle --create --template win10_64 --bottle <name>` + MSync + TF2's CrossOver profile id) or `WineEngine.createPrefix`. Then `BottleSetup.prepare` installs what CrossOver's "Game Launcher Dependencies" would: VC++ latest x64/x86 + d3dcompiler_47 (pinned from mozilla/fxc2). The previous CrossTie-based flow (bundled `Titanfall2.tie`) was dropped because it forcibly installed Steam, which leads to the Steam-CEG corruption documented below.
- **Game launches via maxima-cli go through `CleanSpawn.spawn(...)` — NOT `Foundation.Process`.** See "Why CleanSpawn" below; this is a real macOS gotcha worth knowing about.

## Why CleanSpawn (the spawning-Wine-from-a-.app problem)

The exact same `cxstart maxima-cli.exe launch …` invocation reaches the Titanfall 2 main menu when run from `Terminal.app` and freezes TF2 a few seconds into launch (after LSX `GetAllGameInfo`) when run from Draconis via `Foundation.Process`. Reproduced consistently in both directions, both on the same bottle, both with the CEG fix applied.

Three things differ between `Foundation.Process` spawning and shell `fork → setsid → exec` spawning. Setting them on `posix_spawn` directly closes the gap:

| Flag | Why it matters |
|---|---|
| `POSIX_SPAWN_CLOEXEC_DEFAULT` | Without it, every non-`O_CLOEXEC` file descriptor Draconis holds (Mach ports, IOSurface handles, AppKit / CoreFoundation internals — a SwiftUI app has dozens) leaks into the child. Wine's macOS driver chokes on the polluted FD table. |
| `POSIX_SPAWN_SETSID` | Without it, cxstart stays in Draconis's session and process group. Wine's `msync` (Mach-based mutex implementation) appears to need its own session to behave correctly. |
| `responsibility_spawnattrs_setdisclaim(attr, 1)` (private API resolved via `dlsym`) | **This was the critical missing piece.** Without it, macOS keeps the child attributed to Draconis as "responsible process," and Draconis's App Nap / throttling state cascades down. When TF2 takes window focus during launch and Draconis goes background, the kernel throttles the whole subtree — Wine freezes during d3d init. With disclaim set, the child is its own responsible process, same as a `Terminal.app`-spawned binary. |

`Foundation.Process` doesn't expose any of these. It's designed for spawning app-helper processes that share lifecycle with the parent, not independent long-running processes like games. `Draconis/Services/CleanSpawn.swift` wraps `posix_spawn` directly with all three flags set; `MaximaService.launchGame` uses it. The trade-off is that we don't get back a `Process` object — only a PID — so lifetime tracking relies on `pgrep Titanfall2.exe` polling in `AppEnvironment.pollUntilGameExits`.

## Launch modes (NorthstarLauncher.swift)

The launch path is driven by **three variables**: whether Northstar is installed (`bottle.hasNorthstar`), the user's chosen mode (`vanilla` / `northstar`), and the bottle's persisted `MaximaRole` (`.none` / `.authOnly` / `.fullReplace`). The full 7-row decision matrix lives further down in this file under "Launch decision matrix" — that's the authoritative table.

Two invariants that never change regardless of the row:
1. **Never pass `-northstar` to `Titanfall2.exe` on macOS.** It needs Northstar's `wsock32.dll` proxy to load (`WINEDLLOVERRIDES=wsock32=n,b`), which the CrossOver / Draconis Wine path doesn't set, so it silently falls through to vanilla. Northstar on macOS always means `NorthstarLauncher.exe`. (On Linux, Steam copies do use `-northstar`; see "Linux and Windows".)
2. **Vanilla with Northstar installed still uses NorthstarLauncher** (with `-vanilla`, Northstar's vanilla-compatibility mode, which can join official servers; `-nonorthstardll` would be a fully unmodified game). Northstar mode clears a `run_northstar.txt` that starts with `0` (it silently forces vanilla).

## Maxima integration (MaximaService.swift)

- Maxima is **opt-in** — determined by `MaximaRole` per bottle (`.none` = no Maxima; `.authOnly` / `.fullReplace` = active). Not installed by default.
- Installer saved to `PathResolver.downloadsCache/MaximaSetup.exe` (overwritten each install).
- Installed version tracked in UserDefaults key `"maximaInstalledVersion"` using the GitHub release tag.
- `isUpdateAvailable()` compares local tag vs remote. Shows **Update** button; does **not** auto-update.
- `setupMaxima()` skips download if `maxima-cli.exe` already in bottle (re-registers helper only).
- `installedVersion` is `nonisolated` (reads UserDefaults only) so it can be called without `await`.

### Maxima CLI / UI surface

| Method | Wraps | Used for |
|---|---|---|
| `listGames(in:)` | `cxstart --bottle … --wait maxima-cli list-games --json` | Pre-flight detection: is TF2 in the user's EA library, where is it installed? Throws `.notLoggedIn` if OAuth hasn't been completed. |
| `applyCegFix(in:gamePath:)` | `cxstart --bottle … --wait maxima-cli install titanfall-2 --path … --replace-files "Titanfall2.exe,Titanfall2_trial.exe" --only-listed-files` | Surgical CEG fix on a Steam install. ~3 MB download. |
| `launchGame(in:gamePath:gameArgs:)` | `cxstart --bottle … maxima-cli launch Origin.OFR.50.0001456 --game-path … [--game-args …]*` | Hot-path launch when Maxima drives auth. The exe path + args come from `NorthstarLauncher`'s decision matrix. |
| `installGameViaUI(in:slug:installPath:)` | `cxstart --bottle … maxima.exe --install <slug> --install-path <path>` | Onboarding's Maxima route: spawns `maxima.exe` with v0.12.0+'s headless-install flags. Returns `pid_t` so the caller can SIGTERM it once `FInstall.txt` lands. |
| `didInstallComplete(in:installPath:)` | `FileManager.fileExists(at: <installPath>/FInstall.txt)` | The truth source for "is the game fully installed?". Maxima writes this marker only after `ContentManager` confirms `is_done()`; relying on `Titanfall2.exe` presence alone gives false positives mid-download. |
| `signalProcessQuit(pid:)` | `kill(pid, SIGTERM)` → poll → `kill(pid, SIGKILL)` | Gracefully terminate a spawned `maxima.exe` once the marker appears. 5-second escalation window. |

All `cxstart`-based methods pipe output to the per-bottle log file (`PathResolver.bottleLogFile(for:)`) so the user can debug failures.

## Northstar version detection

- `GameFiles.northstarVersion(in:)` (Core) reads `Version` from `R2Northstar/mods/Northstar.Client/mod.json`, falling back to the legacy `ns_version.txt` (current releases don't ship it).
- `WineBottle.northstarVersion: String?` populated during bottle scan.
- `AppEnvironment.bootstrap()` auto-updates Northstar unless `GameFiles.versionsMatch(installed:releaseTag:)`.

## Bottle / launcher detection

- `WineBottle` has `hasSteam`, `hasEAApp`, `hasEpicGames`, `hasMaxima`, `hasLauncher` (= any of Steam/EA/Epic).
- The Maxima route in `NorthstarLauncher.launch` checks `hasMaxima` first and routes through `maxima-cli launch` when present; everything else is fallback.
- `BottleInstaller.detectStage(bottleID:)` watches only the bottle being set up (via `WineBackendManager.allBottles()`), and uses `hasLauncher` so EA/Steam manual installs advance onboarding steps.
- "Is TF2 fully installed?" is `WineBottle.isTitanfallInstallComplete` everywhere (wizard routing + `detectStage`). It requires `FInstall.txt` only when TF2 lives at Maxima's own install root (`maximaInstallRoot`); a Steam/EA copy in a bottle that has Maxima for auth or the CEG fix never gets a marker.

## Onboarding sources

`BottleInstaller.Frontend`, in picker order. Every path first creates the bottle and runs `BottleSetup.prepare`.

- `.ea` — silent `EAappInstaller.exe` (`EAX_LAUNCH_CLIENT=0 IGNORE_INSTALLED=1`, the args Steam/Heroic use), then the EA app is opened for sign-in + game install.
- `.steam` — `SteamSetup.exe /S`, sets `HKCU\Software\Valve\Steam GPUAccelWebViewsV3=1` (black Steam window otherwise), then opens `steam://install/1237970`. When TF2 is installed but there's no EA app, Draconis runs `steam.exe -silent -applaunch 1237970` once: Steam's install script for TF2 installs the EA app. `NorthstarLauncher` does the same on a launch without the EA app.
- `.epic` — Epic's TF2 (`creamhorn`) is EA-app-managed; Epic only proves ownership. `EpicService` downloads legendary 0.21.1 (GPL-3, checksum-pinned, ad-hoc signed) into `Draconis/Tools`, signs in via `https://legendary.gl/epiclogin` + `legendary auth --code` (tokens in `Draconis/Epic`, `LEGENDARY_CONFIG_PATH`), then `legendary launch creamhorn --origin --json` gives a `link2ea://…AUTH_TYPE=exchangecode…platform=epic` URI that `WineBackendManager.open` hands to the bottle's EA app. No Epic Games Launcher.
- `.maxima` — **experimental, CrossOver only.** Installs Maxima; the progress page spawns `maxima.exe --install titanfall-2 --install-path …` and waits for `FInstall.txt`.

`HeroicImporter` reuses Heroic's Epic setup (`heroic/GamesConfig/creamhorn.json`): a CrossOver bottle is just selected; a plain prefix is symlinked into `Draconis/Prefixes`.

## Draconis Wine (WineEngine.swift)

Open backend for players without CrossOver. Chosen after comparing Mythic (GPTK-based engine, unauthenticated HTTP — avoided), Recall and yaagl:
- Wine: yaagl's `wine-crossover-11.0-1-osx64.tar.xz` (Wine built from CodeWeavers' CrossOver sources; x86_64 → Rosetta 2 on Apple Silicon; bundles wine-mono + gecko).
- DXMT v0.80 **builtin** (D3D11 → Metal, needs macOS 15): its d3d11/dxgi/d3d10core/winemetal are copied into Wine's lib dirs, so no DLL overrides. Apple's D3DMetal isn't redistributable.
- Both sha256-pinned. Installed to `Draconis/Engine/wine`, marker `engine-version` = `WineEngine.version`.
- **Steam on Draconis Wine:** Steam's Chromium UI (`steamwebhelper`) draws nothing outside CrossOver. `SteamInstaller.runSteam` adds `-no-cef-sandbox -cef-single-process -noverifyfiles`, purges stale Chromium `Singleton*` locks, and puts `Tools/steamwebhelper-wrapper` (MIT, from notpop/steam-on-m1-wine; forces `--disable-gpu --single-process`) in front of every `bin/cef/cef.win*/steamwebhelper.exe`, Valve's binary renamed `steamwebhelper_real.exe`. Steam downloads its browser on first start, so a watcher installs the wrapper when it lands and restarts Steam. The wrapper is built by `Scripts/build-steam-wrapper.sh` (mingw-w64; CI and release install it) into `Draconis/Resources/steamwebhelper.exe`; builds without mingw skip it.
- Program-specific environment is passed only to that program (`wineEnvironment:` on `WineBackendManager.spawn/launchAndWait`, ignored for CrossOver): `WineEngine.steamEnvironment` forces builtin `bcrypt`/`ncrypt` and disables Steam's `gameoverlayrenderer` (deadlocks DXMT games); `WineEngine.eaAppEnvironment` sets `QTWEBENGINE_CHROMIUM_FLAGS=--disable-gpu` for the EA app's Chromium. The base environment stays minimal. VC++ redists run `/passive` so their progress is visible.
- **Drive links before first boot:** `WineEngine.createDriveLinks` makes `dosdevices/c: → ../drive_c` and `z: → /` before `wineboot -u`. This build's mountmgr otherwise hands C: to whatever volume is mounted (seen: `c: → /Volumes/Draconis` from the mounted DMG), and wineboot fails with exit 53 (`0xC0000135`, kernel32 not found). A prefix without `system32/kernel32.dll` counts as failed and is recreated.
- **Prefix isolation (hard rule):** prefixes live only in `Draconis/Prefixes/<name>`; `WineEngine.validated` refuses any other path, and the environment is built from scratch (explicit `WINEPREFIX`, `WINEMSYNC=1`, `winemenubuilder` disabled) so a user's `WINEPREFIX` or `~/.wine` is never touched.

## Shared core (Core/)

SwiftPM package `DraconisCore`, used by both apps (the macOS project depends on it via `project.yml` `packages:`; `DebugLog.swift` re-exports it). Platform-neutral: `Log` (sink set by each app), `CorePaths` (macOS `~/Library/Application Support/Draconis`, Linux `$XDG_DATA_HOME/draconis`, Windows `%LOCALAPPDATA%\Draconis`), `GameFiles` (TF2 / Northstar detection; Northstar's version comes from `R2Northstar/mods/Northstar.Client/mod.json`), `NorthstarUpdater` (GitHub, Thunderstore fallback when rate-limited; removes the core mods before extracting and keeps `ns_startup_args*.txt`), `ThunderstoreClient`, `EnabledMods` (v1 `enabledmods.json`), `ZipExtractor` (ZIPFoundation; `tar.exe` on Windows), `DownloadCoordinator`, Steam `VDF` + `SteamLocator` (native, Flatpak, Snap, Windows registry; `CompatToolMapping`). `swift test --package-path Core`.

## Linux and Windows (Desktop/ + CrossPlatform/)

Two processes. **UI**: `Desktop/` (Rust crate `draconis-desktop`, binary `draconis`): winit + wgpu, egui for controls and text, liquid-rust for Liquid Glass. **Engine**: `CrossPlatform/Sources/DraconisEngine` (`draconis-engine`, headless Swift) holds `AppModel`; `DraconisPlatform` (library, unit-tested) the logic. The UI starts the engine next to its binary (`DRACONIS_ENGINE` overrides) and talks JSON lines: commands on stdin (`Protocol.swift` `perform`), `state` / `log` / `packages` / `servers` messages on stdout. stdout is the protocol, so the engine writes nothing else there; its stderr goes to `Logs/draconis.log`. `Desktop/src/fixtures` holds recorded engine lines that `cargo test` parses; record new ones when the protocol changes.

- **Detection** (`GameLocator`): Steam libraries, Draconis prefixes (`<data>/Prefixes`), Heroic `GamesConfig/creamhorn.json`, user folders; Windows also `HKLM\SOFTWARE\Respawn\Titanfall2` and Epic manifests.
- **Launch** (`LaunchPlanner`, pure): Steam copy → `steam -applaunch 1237970 [-vanilla] -northstar` (Steam must run it for its DRM/overlay). `-northstar` only works when Northstar's `wsock32.dll` proxy loads, which needs `WINEDLLOVERRIDES="wsock32=n,b"` in Titanfall 2's Steam launch options (Proton's builtin wsock32 ignores the flag → vanilla; R2Northstar/Northstar#291). Before a launch `AppModel.addNorthstarLaunchOption` writes it into every `userdata/<id>/config/localconfig.vdf` (`SteamLaunchOptions`, backup `.draconis-backup`), closing Steam first with `steam -shutdown` because Steam rewrites that file on exit. The Launch button stays in "Launching…" until `GameProcess` sees `Titanfall2.exe` or `NorthstarLauncher.exe` (3-minute timeout). Prefix copy → `umu-run NorthstarLauncher.exe -noOriginStartup [-vanilla]` with `GAMEID=umu-1237970`, `PROTONPATH`, `WINEPREFIX`, `WINEDLLOVERRIDES=wsock32=n,b` (`PROTON_VERB=runinprefix` while the EA app is already up), or plain `wine` for a Wine runner. The EA app is started first and Draconis waits for its LSX on 127.0.0.1:3216. Windows runs the files directly.
- **Runners** (`RunnerLocator`): Steam's Protons and `compatibilitytools.d`, Heroic, Lutris, Bottles, system Wine. Downloads: GE-Proton (SHA-512 from the release), umu-launcher zipapp (pinned SHA-256).
- **Prefix isolation** (hard rule, same as macOS): `PrefixStore` creates prefixes only under `<data>/Prefixes`; `Spawner.cleanEnvironment` strips AppImage/Flatpak variables. Inside Flatpak, host tools run through `flatpak-spawn --host`.
- **Look** (parity with macOS, measured, see `docs/look/SPEC.md`; Settings → Appearance, saved in `<data>/ui.json`): **Liquid Glass** is see-through: liquid-rust treats its backdrop as opaque, so `render.rs` draws each frame over two backdrops (`backdrop.rs`: what each region adds, and that plus what it lets through) and writes premultiplied colour + alpha from the difference; `blur.rs` asks the compositor to blur behind the window (ext-background-effect-v1 on GNOME 51+/KWin, KDE's protocol via winit, `_KDE_NET_WM_BLUR_BEHIND_REGION` on X11); without blur less shows through, with grain. **Solid** uses macOS's Reduce-transparency colours and a light theme (WCAG AA). **Screen capture** (`capture.rs`, experimental) streams the monitor through the ScreenCast portal (restore token in `<data>/screencast-token`) and PipeWire, finds the window by its traffic lights, recovers the desktop under it from the 8 % the window lets through (holes under glass/text filled by normalised convolution), and builds the fitted macOS material for liquid-rust to refract. Theme follows the XDG portal's `color-scheme` (`system.rs`). egui renders through a non-sRGB view (gamma-space blending). `glass.rs` + `theme.rs` are the glass, `widgets.rs` the controls, `app.rs` the windows (frameless, traffic lights, Settings as its own opaque window). Fonts: Inter (SF Pro), Roboto Condensed (Helvetica Neue Condensed, which is what macOS renders), Roboto Mono; Phosphor icons via resvg. `.github/workflows/look.yml` scores the Rust renders against macOS screenshots (`draconis --snapshot out.png WxH page --backdrop desktop.png --at X,Y [--look solid|frosted|captured] [--light]`).
- **VR** (see `docs/VR.md`): `TitanfallVR` (Core) installs CircuitLord's closed-source OpenXR mod from his `manifest-v3.json` (checksums; never redistributed) with the Northstar his installer pins, into a separate `TF2VR` profile, recording its files in `TF2VR/.draconis-vr.json`. Windows (`WindowsVR`) runs `asset_patcher.exe` and `crash_monitor.exe` directly. Linux, Steam copies only (`LinuxSteamVR`): the `draconis-steam-launch` wrapper (resource, copied to `<data>/bin/`) sits in Titanfall 2's launch options with `PRESSURE_VESSEL_IMPORT_OPENXR_1_RUNTIMES=1`; normal launches pass through, `-draconis-vr-setup` builds assets and `-draconis-vr` starts the EA app and the VR launcher inside Steam's Proton. `LoopbackPatch` (audio, byte-identical to TF2SteamFrame) and `VCRuntime` (msvcp140 14.40+ unpacked from vc_redist) are the Linux fixes. Runtimes (`VRRuntime.swift`): a `VRRuntimeBackend` each for SteamVR, WiVRn and Monado (state notInstalled/stopped/waitingForHeadset/ready, start, score); Settings → VR runtime is Automatic (WiVRn if installed, recommended on NVIDIA; else SteamVR; else Monado) or a fixed choice, and `active_runtime.json` is only a hint. WiVRn is read over D-Bus with `busctl --user` (ready = `HeadsetConnected`); for VR launches the wrapper applies only the safe `KEY=VALUE` pairs of WiVRn's `SteamCommand`, never executing it. macOS: not yet (no SteamVR); the plan in docs/VR.md is a `wineopenxr` bridge built into Draconis Wine (CrossOver's Wine can't be modified) with WiVRn for macOS.
- **Build/package**: `swift build --package-path CrossPlatform --product draconis-engine` (Windows: `--build-system native`) and `cargo build --release --manifest-path Desktop/Cargo.toml` (Rust ≥ 1.99 for liquid-rust). The UI links libc and libpipewire on Linux (build: `libpipewire-0.3-dev`, clang for bindgen); Vulkan (or GL), Wayland/X11 and xkbcommon are loaded at runtime, file dialogs go through the XDG portal. `Scripts/package-linux.sh <ver> [--flatpak]` (engine's Swift runtime bundled next to it, `RPATH=$ORIGIN`; layout `draconis`, `draconis-engine`, `resources/`, `DraconisCross_DraconisEngine.bundle`), `Scripts/package-windows.ps1`. CI builds test packages on `claude/**` pushes (artifacts `linux-packages`, `windows-package`). `packaging/linux/` holds the desktop file, metainfo and Flatpak manifest (`io.github.aa_eion.Draconis`).

## CEG fix

Surfaced through the wizard's `MaximaRole` picker rather than a separate dialog (`CegFixDialog.swift` was removed once the per-bottle role concept landed — the role IS the choice). Three roles exist; the Steam path makes `.fullReplace` the recommended default:

| Role | Behavior | When picked |
|---|---|---|
| `.fullReplace` | Install Maxima + run `applyCegFix(in:gamePath:)` → `maxima-cli install --replace-files "Titanfall2.exe,Titanfall2_trial.exe" --only-listed-files`. ~3 MB download, replaces just the CEG-signed launcher binaries with EA originals. Save games + Northstar files + the rest of the install untouched. | Recommended for Steam installs on macOS/CrossOver. |
| `.authOnly` | Install Maxima as the `link2ea://` handler but leave the Steam binaries alone. | When the user's Wine build tolerates Steam CEG (rare on macOS), or for offline-license caching only. |
| `.none` | Don't install Maxima. EA Desktop in the bottle handles auth instead. | EA app-installed bottles where the user doesn't want Maxima at all. |

`applyRole(_:in:progress:)` in `MaximaService` is the single entry point that drives whichever path the role selects. The role is persisted per-bottle via `MaximaRole.save(_:forBottle:)` (UserDefaults, namespaced `draconis.maximaRole.<bottle.id>`).

Full root-cause analysis and empirical validation: see Maxima-Draconis CLAUDE.md → "Engine Error: File corruption detected — Update 2026-05-19 (CEG fix confirmed end-to-end)".

## Pending work / known issues

### Performance — bottle scan I/O (raised in PR #8 code review)
`CrossOverDetector.bottles()` calls `locateTitanfall2` (potentially slow recursive search) **plus** `readNorthstarVersion` (one `Data(contentsOf:)`) **plus** the new `locateMaximaCli` for every bottle on every refresh. For users with many bottles this can block the actor for several seconds. Consider caching `northstarVersion` / `hasMaxima` per-bottle keyed by bottle ID, invalidated only when the bottle's `mtime` changes.

### Wizard UX still rough
The wizard wires up the new launchers but the screen flow itself is the same multi-step state machine as before. Pending:
- `.waitingForLauncher(bottleID)` stage between `.waitingForBottle` and `.waitingForTitanfall` so the UI can distinguish "no bottle yet" from "bottle exists, install your launcher".
- EA-library warning when picking the Maxima source — surface the requirement up front instead of letting `maxima-cli install` fail later.
- Triggering the CEG dialog automatically when relevant (right now it's available but not auto-shown).

### Offline Maxima mode
Maxima supports offline play after a first successful online launch (license files in `C:/ProgramData/Maxima/Licenses/`, valid ~2 weeks). Not yet exposed in the Draconis UI.

### Epic Games path
Wired end to end but not yet validated by someone with an Epic copy.

### Fonts
CrossOver's dependency set also installs core fonts and Source Han Sans. `BottleSetup` doesn't yet (needs cabextract); add if the EA app shows missing glyphs.

### SwiftUI Picker + container views gotcha
SwiftUI's `Picker` with `.segmented` style expands container views (`HStack`, `VStack`, `Group`) into individual segments rather than treating the container as one label. `HStack { Image; Text }` inside `ForEach` produces two segments per item instead of one. **Rule:** only use plain `Text` (or `Label`) as direct children of `Picker { ForEach { } }` — never a container with multiple children.

## Code conventions

- No inline comments unless the *why* is non-obvious. No doc-comment blocks.
- All actor-isolated state is only mutated from within the actor or from `@MainActor` context.
- `nonisolated` is acceptable for properties/methods that only touch `let` constants or thread-safe types (e.g. `UserDefaults.standard`).
- `Log.*` (alias for `DebugLog.shared.*`) for all in-app console output. Use `.run` for shell commands, `.ok` for success, `.error` for failures.
- New downloads → `PathResolver.downloadsCache`. New per-bottle logs → `PathResolver.bottleLogFile(for:)`.

## Error tracking & privacy consent (Sentry)

Draconis integrates `sentry-cocoa` v9.14.0 (SPM) for crash reports and bug feedback.

### Key files

| File | Role |
|---|---|
| `Draconis/Services/ConsentManager.swift` | `ConsentManager` — reads/writes `UserDefaults.standard["privacyConsentAccepted"]`; `SentryConfig` — idempotent `boot()` that configures and starts the SDK |
| `Draconis/Services/BugReporter.swift` | `BugReportContext` (Sendable snapshot of AppEnvironment state) + `BugReporter` actor that submits a Sentry `Event` + `SentryFeedback` pair (sentry-cocoa v9 API) |
| `Draconis/Views/PrivacyConsentView.swift` | Full-window overlay shown until consent; "Decline & Quit" calls `NSApp.terminate`; "Accept & Continue" calls `ConsentManager.accept()` + sets `env.privacyConsentAccepted` |
| `Draconis/Views/BugReportSheet.swift` | Sheet triggered by Help menu (⌘⌥B) or Settings → About; auto-collects context + last 60 console lines |

### Consent sequencing

`DraconisApp.init()` calls `SentryConfig.boot()` only when `ConsentManager.isAccepted` is already `true`. First-time users see `PrivacyConsentView` which blocks the entire window; `ConsentManager.accept()` persists consent, then calls `SentryConfig.boot()`, then fires a `privacy_consent_accepted` Sentry event.

`SentryConfig.boot()` is idempotent — safe to call from both paths (returning users and first-time acceptors). The SDK is **never started before consent**.

### What's sent automatically (all launches, post-consent)

- Unhandled exceptions (Sentry default)
- Handled errors captured by `SentrySDK.capture(event:)` at each `catch` site in `AppEnvironment`

### What's sent on user-initiated bug reports

- Structured tags: app version, bottle state, Northstar/Maxima versions, Maxima phase
- Extra: last 60 console lines (home path sanitized to `~`), recent launch/update/Maxima errors
- `SentryFeedback` (v9 API, replaces removed `SentryUserFeedback`) linked to the same event via `associatedEventId`: user description + optional name + optional contact

### GDPR compliance notes

- Consent is required before the SDK starts; there is no opt-out after acceptance other than deleting `org.draconis.launcher` prefs.
- The DSN points to Sentry's EU ingest (`ingest.de.sentry.io`); data is stored in the EU.
- `sendDefaultPii = true` means Sentry may collect IP addresses; this is disclosed in the consent notice.

## Build

```bash
./bootstrap.sh --open   # generate Draconis.xcodeproj and open in Xcode
```

See `BUILD.md` for signing, notarisation, and DMG packaging.

## Release checklist

**Always do these steps in order before tagging a release:**

1. **Bump `MARKETING_VERSION`** in `project.yml` (e.g. `"0.7.0"` → `"0.8.0"`).  
   This is the single source of truth — `CFBundleShortVersionString` in the built app reads from it.
2. **Update `CHANGELOG.md`** — add a `## [X.Y.Z] — YYYY-MM-DD` section at the top.
3. Commit both files: `chore: bump version to vX.Y.Z`.
4. Merge the release PR (or commit directly to main).
5. Tag on main: `git tag vX.Y.Z <merge-sha> && git push origin vX.Y.Z`.
6. Create the GitHub release targeting that tag, pasting the CHANGELOG section as the release notes.

## What landed on Maxima-Draconis (backend) — all shipped to master

Released in order, each `v*` is a tagged GitHub release:

| Release | What |
|---|---|
| v0.7.0 | Dropped TF2-specific `-noOriginStartup -multiple` auto-injection from `launch::start_game`. Maxima stays universal across EA-on-Steam titles. |
| v0.8.0 | `--game-path` accepts a directory (resolves exe via `STEAM_GAMES`). CEG warning when path is in `steamapps\common\`. Full root-cause analysis in Maxima's CLAUDE.md. |
| v0.9.0 | `maxima-cli list-games --json` for machine-readable EA library inspection. `set_stdout_suppressed(bool)` on logger so `--json` output stays clean. |
| v0.10.0 | `maxima-cli install <slug> --path <dir>` non-interactive with JSONL progress (`{"event":"progress","percent":N}` per tick). |
| v0.11.0 | `--replace-files <p1,p2,...>` + `--only-listed-files` on `install` — the surgical Steam-CEG fix. Empirically validated: TF2 from Steam reaches Main Menu after replacing just `Titanfall2.exe` + `Titanfall2_trial.exe` (~3 MB). |
| v0.12.0 | `maxima.exe --install <slug> --install-path <abs>` headless-driven install: spawn Maxima with these args from Draconis, user logs into EA, game downloads. New `FInstall.txt` completion marker (`INSTALL_MARKER_FILENAME`) written to `<install-path>` when `ContentManager` confirms `is_done()` — Draconis polls for it instead of trusting exe-presence. Panic hook to `maxima.panic.log` for crashes that don't unwind through main. |
| v0.12.1 | Downloader retry layer: exponential backoff + jitter (500ms / 1s / 2s / 4s / 8s base + 0-250ms), surface error after exhausted (was silently `Ok`). `DownloadQueueUpdate` emitted on enqueue so the UI shows the in-flight install immediately (previously only fired on `InstallFinished`). On-disk version sync — ship-binary crates + NSIS `PRODUCT_VERSION` aligned with the release tag via `[workspace.package] version` inheritance. |
| v0.13.0 | `maxima-cli verify <slug> --path <dir> [--repair] [--json]` (size-only verify, repairs just the broken files); `launch -- <args>` trailing-args separator. |
| v0.14.0 | Interrupted vcredist (Burn) installs are cleaned up before touchup instead of blocking the install. |
| v0.15.0 | `maxima-cli` becomes a thin client of a long-lived `maxima-server` (started on first use, never autostarted in a bottle) — every CLI call must come from `CleanSpawn`. Each install finds its own server through `instance.json` + a token; LSX keeps 3216 when free, else passes `EALsxPort`. No title-specific code in Maxima (Northstar's `wsock32` override is the caller's job in native mode). `--json` contract unchanged. |

**The Maxima side is feature-complete for the Draconis rewrite.** Four CLI/UI primitives Draconis depends on:
- `maxima-cli list-games --json` — library detection
- `maxima-cli install <slug> --path <dir> [--replace-files ... --only-listed-files]` — fresh install OR CEG fix
- `maxima-cli launch Origin.OFR.50.0001456 --game-path <exe> [--game-args ...]` — game launch (Maxima sets up LSX, EA env, bootstrap-spawned game)
- `maxima.exe --install <slug> --install-path <abs>` — wizard's Maxima route end-to-end: login + auto-install. Marker file `FInstall.txt` is the completion signal Draconis polls for.

## Steam-CEG root cause (resolved, confirmed)

**Symptom:** TF2 from Steam reproducibly hits `Engine Error: File corruption detected` after LSX `GetAllGameInfo` on macOS/CrossOver.

**Cause:** Steam ships `Titanfall2.exe` and `Titanfall2_trial.exe` signed per-user with **Steam CEG** (Custom Executable Generation). The runtime validation routes through Wine's `ntdll-Junction_Points` patch, which CrossOver inherits from wine-staging — that patch breaks CEG's filesystem ops. The binary's own integrity check fails, surfacing as the generic "File corruption" dialog.

NorthstarProton (Linux) explicitly disables the same Wine patch in their [protonprep-valve-staging.sh](https://github.com/R2NorthstarTools/NorthstarProton/blob/master/patches/protonprep-valve-staging.sh) with comment `ntdll-Junction_Points - breaks CEG drm` — same root cause, different platform.

**Fix (shipped in Maxima v0.11.0):** replace just those two launcher binaries with the EA originals via Maxima's `install --replace-files --only-listed-files`. ~3 MB download, <60 s, leaves save games / Northstar files / the rest of the install untouched. Empirically validated on the user's bottle (May 19 14:45 — binaries on disk dated then).

## The `Foundation.Process` spawn problem (resolved, **critical context**)

**Symptom:** the EXACT same `cxstart maxima-cli.exe launch ...` invocation:
- ✅ reaches TF2 Main Menu when run from `Terminal.app`
- ✅ reaches Main Menu when run from a Bash shell (via Claude Code or otherwise)
- ❌ freezes TF2 a few seconds into launch (black screen, LSX trace stops at `GetAllGameInfo`) when run via `Foundation.Process` from a `.app` like Draconis

**Cause:** `Foundation.Process` calls `posix_spawn` without flags. Three flags that shell `fork → setsid → exec` effectively sets are missing:

| Flag | Why it matters | Set via |
|---|---|---|
| `POSIX_SPAWN_CLOEXEC_DEFAULT` | macOS `.app`s have dozens of non-CLOEXEC FDs open (Mach ports, IOSurface, AppKit, CoreFoundation). They leak into children and confuse Wine's macOS driver. | `posix_spawnattr_setflags`, `0x4000` |
| `POSIX_SPAWN_SETSID` | Without it, the child stays in Draconis's session and process group. Wine's `msync` (Mach-based mutex impl) needs its own session. | `posix_spawnattr_setflags`, `0x0400` |
| `responsibility_spawnattrs_setdisclaim(attr, 1)` (private API, dlsym) | **THIS was the missing piece.** Without it, macOS keeps the child responsibility-attributed to Draconis, and Draconis's App Nap / throttling cascades down. When TF2 takes window focus and Draconis goes background, the kernel throttles the whole chain — Wine freezes during d3d init. | `dlsym(handle, "responsibility_spawnattrs_setdisclaim")` |

`Foundation.Process` doesn't expose any of these. The fix lives in `Draconis/Services/CleanSpawn.swift` — a direct `posix_spawn` wrapper with all three flags set. Returns `pid_t` only (no `Process` handle), so lifetime tracking uses `pgrep Titanfall2.exe` polling in `AppEnvironment.pollUntilGameExits`.

**Every `cxstart maxima-cli …` call goes through CleanSpawn** — `launchGame` via `CleanSpawn.spawn`, and the short-lived `listGames` / `applyCegFix` via `CleanSpawn.spawnAndWait` (output to files, not pipes). Since Maxima-Draconis v0.15, `maxima-cli` is a thin client that starts a long-lived `maxima-server.exe` inside the bottle on first use, and every later game descends from that server — so if *any* CLI call came from `Foundation.Process`, the server and all its games would stay responsibility-attributed to Draconis and the freeze returns. The server also inherits Wine's stderr and outlives the CLI, so a pipe would never reach EOF. Other Wine launches (Steam installer, EA installer, bottle creation) still go through `WineBackendManager.launch` → `ProcessRunner.detached` because they're short-lived helpers that don't need the disclaim.

**Compatibility note:** Draconis downloads the *latest* `MaximaSetup.exe` at runtime, so a new Maxima release reaches existing installs immediately. Ship the Draconis side of any Maxima contract change before the Maxima tag.

## Launch decision matrix (the actual code path)

`NorthstarLauncher.launch(bottle:mode:)` walks this matrix:

| Northstar in bottle | Mode | `bottle.maximaRole` | Command |
|---|---|---|---|
| yes | vanilla | `.fullReplace` / `.authOnly` | `maxima-cli launch Origin.OFR.50.0001456 --game-path …\NorthstarLauncher.exe --game-args -noOriginStartup --game-args -vanilla` |
| yes | vanilla | `.none` | `NorthstarLauncher.exe -noOriginStartup -vanilla` (needs the EA app) |
| yes | northstar | `.fullReplace` / `.authOnly` | `maxima-cli launch ... --game-path …\NorthstarLauncher.exe --game-args -noOriginStartup` |
| yes | northstar | `.none` | `NorthstarLauncher.exe -noOriginStartup` (needs the EA app) |
| no | vanilla | `.fullReplace` / `.authOnly` | `maxima-cli launch ... --game-path …\Titanfall2.exe` |
| no | vanilla | `.none` | `Titanfall2.exe` (needs the EA app) |
| no | northstar | * | `throw LaunchError.northstarNotFound` |

`.none` rows run through `WineBackendManager.spawn` (cxstart or Draconis Wine) after `EAInstaller.startIfNeeded` brings the EA app's LSX (127.0.0.1:3216) up — `-noOriginStartup` skips Northstar's own Origin start, but it still needs a signed-in EA app. No EA app but Steam present → run once through Steam and ask the user to launch again. Maxima rows are CrossOver only.

**Two never-broken invariants:**
1. **Never pass `-northstar` to `Titanfall2.exe` on macOS.** Without the `wsock32=n,b` override it falls through to vanilla. Northstar always means launching `NorthstarLauncher.exe`.
2. **Vanilla mode with Northstar installed still uses NorthstarLauncher** (with `-vanilla`, Northstar's vanilla-compatibility mode).

## Architectural decisions taken (don't re-debate these)

- **Maxima stays universal.** No TF2-specific knowledge in the Maxima codebase. Game-specific behavior (Northstar flags, exe names) lives in Draconis.
- **Maxima is experimental and opt-in.** Recent CrossOver runs TF2 with the EA app and Steam copies no longer hit CEG, so the EA app is the default auth. Maxima is last in the picker and CrossOver only.
- **`MaximaRole` is per-bottle, persisted in UserDefaults.** Read via `WineBottle.maximaRole` at launch time. Independent from `hasMaxima` (physical install state).
- **Bottle creation via `cxbottle --create`** directly — no `.tie` file. CrossOver's current TF2 profile isn't public; `BottleSetup` replicates its dependencies instead.
- **Never the global Wine prefix.** Every Wine command targets a CrossOver bottle or a `Draconis/Prefixes` prefix.
- **Northstar on macOS always via `NorthstarLauncher.exe`** — `-northstar` on `Titanfall2.exe` needs the `wsock32=n,b` override the macOS launch path doesn't set (Linux Steam copies use `-northstar` with GE-Proton). Vanilla-with-Northstar-installed uses `-vanilla` flag on NorthstarLauncher.
- **`CleanSpawn` for cxstart, not `Foundation.Process`** — see the spawn section above. Critical for game launches.
- **No `maxima-cli serve` integration from Draconis.** Single `maxima-cli launch` works for both vanilla and Northstar (with `--game-path NorthstarLauncher.exe`). The Maxima route in onboarding uses `maxima.exe --install <slug>` instead (Maxima-Draconis v0.12.0+).
- **`FInstall.txt` is the truth source for "install complete".** Exe presence alone gives false positives mid-download. `BottleInstaller.detectStage` requires the marker for Maxima-installed bottles before advancing to `.done`.

## Out of scope (deferred)

- **First-time bottle migration.** Existing users with pre-wizard bottles default to `maximaRole = .none` (or `.authOnly` if Maxima is physically installed). They'd need to re-run onboarding or get a settings UI to pick a role. Not blocking — they can still launch.
- **`maxima-cli serve` mode integration.** If Maxima's launch mode ever stops working for Northstar (e.g., because Northstar's wsock32 emits link2ea independently and needs `/authorize`), we'd add `MaximaService.startServe(in:)` + a poll-for-port helper. Not needed yet.

## Test infrastructure / current bottle state

User's macOS dev machine:

- `/Applications/CrossOver.app` (current CrossOver, version per `cxbottle --help`)
- `~/Library/Application Support/CrossOver/Bottles/Titanfall 2/` — the active test bottle
  - Steam at `drive_c/Program Files (x86)/Steam/`
  - TF2 at `drive_c/Program Files (x86)/Steam/steamapps/common/Titanfall2/`
  - Maxima at `drive_c/Program Files/Maxima/`
  - Northstar files extracted alongside TF2 (via Draconis's Northstar updater)
  - Bottle log: `~/Library/Application Support/Draconis/Logs/crossover_Titanfall 2.log` (streamed into Draconis's in-app console while a launch is in flight)
- Maxima's own log: `<bottle>/drive_c/users/crossover/AppData/Local/Maxima/Logs/maxima-cli.log`
- Built Draconis.app: `build/Build/Products/Debug/Draconis.app` (via `xcodebuild -derivedDataPath build`)

Confirmed working states:
- `maxima-cli launch Origin.OFR.50.0001456 --game-path "C:\Program Files (x86)\Steam\steamapps\common\Titanfall2\Titanfall2.exe"` from a bottle cmd window — reaches Main Menu.
- Same command from macOS Terminal via `cxstart` — reaches Main Menu.
- Same command via Draconis using `CleanSpawn` (with all three posix_spawn flags + disclaim) — reaches Main Menu.
