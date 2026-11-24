# macOS per-app identity: decision

**Decision: (a) one host process per app.** Each installed app gets a launcher bundle (`~/Applications/Pane Apps/<App>.app`, bundle id `dev.pane.app.<id>`) whose executable starts as an APFS clone of `pane-host` and is then signed as that launcher (see Signing below). Each app runs in its own host process, so its Dock tile, Cmd-Tab entry, menu bar name and notifications belong to that app. Option (b), one host process with a thin shim per app, does not put the host's windows under the shim's Dock tile without private API, so it fails the spike's condition.

Tasks 10 and 11 can go ahead as planned, since they assume (a).

Spike: 2026-11-24, Apple M4, macOS 26 (Darwin 25.5), rustc 1.96, `tao` 0.37.3, `wry` 0.57.3. The spike code was throwaway and is not in the repo.

The spike ran only on macOS 26. It was not run on macOS 14 or 15.

## What was built

A single Rust binary (tao + wry, about 1.2 MB stripped) that reads a mode from its bundle's `Info.plist`. A script built launcher bundles around APFS clones (`cp -c`) of that binary. Each bundle had its own `CFBundleIdentifier`, `CFBundleName`, `CFBundleDisplayName`, generated `.icns` icon and ad-hoc signature, and was registered with `lsregister -f`. Each bundle measured 1.3 MB.

- **(a)** `Alpha.app` (`dev.pane.app.alpha`), `Beta.app` (`dev.pane.app.beta`), plus Gamma, Delta and Epsilon for the memory run. Each opens a wry window and calls `UNUserNotificationCenter` to request authorization and post a notification.
- **(b)** `Pane Host.app` (`dev.pane.spike.host`, activation policy Accessory, so it has no Dock tile) owns a wry window on behalf of `Shimmed.app` (`dev.pane.app.shimmed`). The shim is a windowless Regular app that owns the Dock tile. When it becomes active, or on reopen (a Dock click), it calls `NSRunningApplication.activateWithOptions` on the host.

## Results

### (a) Process per app: works

| Check | Result | How it was checked |
|---|---|---|
| Separate apps with their own bundle ids | Yes | `lsappinfo list`: `"Alpha"` `bundleID="dev.pane.app.alpha"` and `"Beta"` `bundleID="dev.pane.app.beta"`, each with its own ASN and `type="Foreground"` |
| Dock tile and Cmd-Tab entry for each | Yes (inferred) | Both are Foreground apps (`NSRunningApplication.activationPolicy` = Regular). Both appear in System Events' `processes whose background only is false`, the set the Dock and Cmd-Tab show |
| Each has its own name and icon | Yes | `NSRunningApplication.localizedName` is "Alpha" or "Beta". `NSRunningApplication.icon`, the image the Dock and Cmd-Tab draw, was saved to PNG for each and showed each bundle's own icon (red "A", blue "B") |
| Windows belong to the app's process | Yes | `CGWindowListCopyWindowInfo`: the Alpha window's `ownerPid` is Alpha's pid, and the same for Beta |
| Notifications under each app's identity | Partly | Ad-hoc signing is **not** a blocker. The `usernotificationsd` log for each bundle shows `Entitlement check success: matching bundle identifiers`, then `usernoted` shows `Sending request for permission for dev.pane.app.alpha with path .../Alpha.app`, and the same for Beta. That means a separate permission alert was presented for each app. Between runs someone answered or dismissed the prompts with "Don't Allow". After that, `authorizationStatus` = Denied and `requestAuthorization` returns `UNErrorDomain code=1 "Notifications are not allowed for this application"`. `addNotificationRequest` still succeeds and `getDeliveredNotifications` returns 1, but with alerts denied no banner is shown. Not seen: a banner after "Allow" that shows the app's icon. |

### (b) One process plus shims: does not work without private API

| Check | Result | How it was checked |
|---|---|---|
| Shim owns a Dock tile and Cmd-Tab entry | Yes | `lsappinfo` and System Events list `Shimmed` as Foreground. `Pane Host` (Accessory) is absent from the foreground list |
| Host's window appears under the shim | **No** | `CGWindowList` reports the window's `ownerPid` as the host's pid. The Dock, Cmd-Tab, App Exposé and the Window menu group windows by the owning process |
| Activating the shim brings up "its" window | Only by handing over to the host | The shim log shows it became active and the host activation returned `ok=true`. After that, `lsappinfo front` reports **"Pane Host"** as the front app, not Shimmed (`NSRunningApplication(shim).isActive` = false). The front app, and so the menu bar's app name, is a process that has no Dock or Cmd-Tab entry, and the shim's tile is not the active one. |

No public AppKit API moves a window from one process to another, or makes it show under another process's Dock tile. The only way to make (b) look right is for the shim process to own the `NSWindow` and display the host's rendered content inside it. Chrome's app shims do this ("remote cocoa"). The cross-process layer they use (`CAContext` / `CALayerHost`) is private Core Animation API, which Chromium declares itself in `ui/base/cocoa/remote_layer_api.h`. The public substitute would be to stream IOSurface frames to the shim and send input back. That is a remote display. WKWebView has no public offscreen-render API to feed it, and it would break text input, IME, accessibility, drag and drop, and context menus. The Chromium part comes from knowledge of Chromium's source; it was not tested here.

The two-day timebox was not needed. The window-ownership result was enough to rule out (b) under the "no private API" rule within the first test.

### Memory: 5 idle apps under (a)

Method: the same as `bench/README.md` on branch `bench`. Open the apps 1.5 s apart, wait 15 s, then run `footprint` over each app's process family plus any new `com.apple.WebKit.*` processes (shared memory counted once). Close the apps by pid. 3 runs, median. Each app here is a trivial HTML page, not the bench demo apps.

| | Processes | Memory (median of 3) | Runs |
|---|---|---|---|
| (a) 1 app | 4 | **49 MB** | 50, 49, 49 |
| (a) 5 apps, one process each | 20 | **245 MB** (49 MB per app) | 245, 244, 245 |
| Reference: 1 process, 5 webviews (the best case for (b)) | 8 | **99 MB** | 99, 99, 106 |

Per app under (a): the host process (about 24 MB), a WebKit GPU process (10 MB), a Networking process (5 MB) and a WebContent process (11 MB). One process holding five webviews shares a single GPU and Networking process, so each extra app costs only about 11 MB plus its share of the host. So (a) costs about **36 MB more per extra idle app** than one shared process (245 vs 99 MB for 5).

These figures can't be compared directly with `bench/RESULTS.md` (Tauri 547 MB, Pane-Electron 663 MB for 5 apps). Those runs used the real demo apps, two of which animate. Each (a) app is a Tauri-like process with a trivial page, so the process count (20 for 5 apps) matches Tauri's.

## Consequences for the host

- **How a launcher knows its app: an Info.plist key, `PaneAppId`.** Each launcher's `Info.plist` carries `PaneAppId` = the app's id. At startup the host reads it from its own bundle (`NSBundle.mainBundle` `objectForInfoDictionaryKey:`). LaunchServices passes no arguments on a Dock click, a Finder double-click or `open`, so a command-line argument can't carry the app id. `--app <id>` stays only as a CLI and test override, and wins over the key when given. **Verified in the spike:** the binary read its mode from its own `Info.plist` key `PaneSpikeMode` the same way. Bundles started by LaunchServices with `open <bundle>.app` logged the non-default values (`mode=shim` for Shimmed.app, `mode=host` for Pane Host.app) and each bundle's `CFBundleDisplayName` (Alpha, Beta). The same binary started directly from `Contents/MacOS/<name>` (the memory runs) also read its own bundle's keys. Not separately tried: a real Dock click or a Finder double-click. Both go through the same LaunchServices launch as `open`.
- **The launcher is the host.** "Hands off to the running host" in the design becomes: the launcher's executable *is* `pane-host`, started by LaunchServices as that app. LaunchServices gives one instance per bundle id for free, and reopen events, `open` URLs and files arrive at the app's own process. A separate `Pane` process (its own bundle) handles install and the app list. Task 10's routing is per process: each process serves exactly one app and has no app table to route through.
- **Shared state is cross-process.** The installed-apps registry, update checks and Pane self-update must be safe when several host processes run at once. Use file locks and atomic renames, and have one process own the update check. This is not a single-process design.
- **Signing.** Every launcher must be signed. **Verified:** ad-hoc signed clones work for the Dock, Cmd-Tab and the notification permission request. Signing writes a new signature into the cloned executable, and the signature covers that bundle's `Info.plist`. So each launcher's code identity is its own, not `pane-host`'s, and a clone can't be re-signed without getting a new identity. An ad-hoc identity is only a hash of the signed contents (cdhash). It changes whenever the launcher is rebuilt, including on every host update.
  - **Inferred, not tested:** signing launchers with a stable per-computer certificate, as `src/packaging/launchers/macos.js` does today, keeps the keychain ACLs for `pane.secrets` valid across rebuilds. Each app's distinct code identity would also scope keychain items per app. With ad-hoc clones, keychain items may prompt or become unreadable after a rebuild or host update.
  - Keychain behaviour with ad-hoc or certificate-signed clones was **not tested** in this spike. It is the job of Task 11's manual check.
- **Memory.** About 36 MB per extra idle app over a shared process, for the per-process WebKit GPU and Networking services and the host itself. This still undercuts the Electron-based Pane by a wide margin. The design's freeze-and-discard of hidden web views reduces WebContent, not the fixed per-process part. Per-app `WKWebsiteDataStore` was not exercised. It may change the Networking-process count in the one-process reference.

## Verified vs. not verified

The spike ran without screen access and without accessibility (assistive) permission for `osascript`.

- **Verified programmatically:** separate LaunchServices apps and bundle ids (`lsappinfo`); Foreground/Regular status (System Events, `NSRunningApplication`); each app's icon and name as the system reports them (`NSRunningApplication.icon`, inspected as a PNG); window ownership (`CGWindowListCopyWindowInfo`); the front app after shim activation (`lsappinfo front`); the notification permission flow per bundle id, ad-hoc signed (`log show` for `usernotificationsd`/`usernoted`); memory (`footprint`).
- **Not verified:** what the Dock and Cmd-Tab actually draw on screen. That is inferred from Foreground status and `NSRunningApplication`, not seen. Pressing Cmd-Tab was not possible (no assistive access to send keys or read the Dock's UI elements). A delivered notification banner with each app's icon was not seen either: the permission prompts were answered "Don't Allow", and an Allow click needs a person. Re-test this with a fresh bundle id before Task 11 ships notifications.
