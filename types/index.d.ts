// Types for Pane apps.
//
// Pages get a global `pane`. Backends `import pane from 'pane'` (or require it).
// Add this package to "types" in tsconfig.json / jsconfig.json.
//
// The page API no longer has pane.call, pane.send or pane.on: talk to your own server with
// fetch (allow its origin in pane.json "connect").

/// <reference path="./backend.d.ts" />

export {};

declare global {
  /** The values "permissions" in pane.json can hold. */
  type PanePermission = 'notifications' | 'camera' | 'microphone' | 'clipboard' | 'geolocation' | 'files';

  interface PaneMenuItem {
    label?: string;
    /** Given to pane.menu.onClick when the item is chosen, and returned by pane.menu.popup. Required unless the item has `items`. */
    id?: string;
    /** e.g. "CmdOrCtrl+N", "CmdOrCtrl+Shift+E", "F5" */
    shortcut?: string;
    enabled?: boolean;
    /** Makes it a checkbox item. */
    checked?: boolean;
    items?: PaneMenuItem[];
    type?: 'separator';
  }

  interface PaneFileFilter {
    name: string;
    extensions: string[];
  }

  /**
   * A file the user picked or chose to save to. Pages never see paths: they read and write
   * through pane.fs. Handles last until the app quits. (Needs "files" in pane.json permissions.)
   */
  interface PaneFileHandle {
    readonly handle: string;
    /** The file's name, without its folder. */
    readonly name: string;
  }

  interface PaneDialogApi {
    /** The files the user picked, or null if cancelled. Needs the "files" permission. Desktop only. */
    open(options?: { title?: string; filters?: PaneFileFilter[]; multiple?: boolean }): Promise<PaneFileHandle[] | null>;
    /** The file to save to, or null if cancelled. Write it with pane.fs.write. Needs the "files" permission. Desktop only. */
    save(options?: { title?: string; defaultName?: string; filters?: PaneFileFilter[] }): Promise<PaneFileHandle | null>;
    /** The index of the button pressed. `defaultId` and `cancelId` must be button numbers (anything else is refused). */
    message(options: { message: string; detail?: string; type?: 'none' | 'info' | 'warning' | 'error' | 'question'; buttons?: string[]; defaultId?: number; cancelId?: number; title?: string }): Promise<number>;
    /** true if the user pressed the OK button. */
    confirm(message: string, options?: { detail?: string; okLabel?: string; cancelLabel?: string; type?: 'none' | 'info' | 'warning' | 'error' | 'question' }): Promise<boolean>;
  }

  interface PaneFsApi {
    /** Reads a file the user picked, up to 100 MB. Text by default. Needs the "files" permission. Desktop only. */
    read(file: PaneFileHandle, options?: { as?: 'text' }): Promise<string>;
    read(file: PaneFileHandle, options: { as: 'bytes' }): Promise<Uint8Array>;
    /** Writes a file the user chose with pane.dialog.save (or picked with open), up to 100 MB. Needs the "files" permission. Desktop only. */
    write(file: PaneFileHandle, data: string | Uint8Array): Promise<boolean>;
  }

  interface PaneMenuApi {
    /** Sets the app's menus. Items in "File", "Edit", "View", "Window" or "Help" merge into Pane's standard menus. */
    set(menus: Array<{ label: string; items: PaneMenuItem[] }>): Promise<boolean>;
    /** Shows a context menu at the pointer (or at x, y). Resolves to the clicked item's id, or null. */
    popup(items: PaneMenuItem[], at?: { x: number; y: number }): Promise<string | null>;
    /** Called with the id of an item of pane.menu.set when it is chosen, in the window that is in front. Returns a function that stops listening. */
    onClick(listener: (id: string) => void): () => void;
  }

  type PaneJson = string | number | boolean | null | PaneJson[] | { [key: string]: PaneJson };

  /** Keys use letters, digits and . _ : - (up to 200 characters). The whole store is up to 1 MB. */
  interface PaneStoreApi {
    /** undefined if there is no value for this key. */
    get<T extends PaneJson = PaneJson>(key: string): Promise<T | undefined>;
    /** Setting undefined deletes the key. */
    set(key: string, value: PaneJson | undefined): Promise<boolean>;
    delete(key: string): Promise<boolean>;
    keys(): Promise<string[]>;
    all(): Promise<Record<string, PaneJson>>;
  }

  interface PaneUpdatesApi {
    /** Reads the app's update file ("updates" in pane.json). */
    check(): Promise<{ available: boolean; version: string; notes: string | null }>;
    /** Downloads and checks the update; it installs when the app restarts. */
    download(): Promise<{ version: string }>;
    /** Quits, installs the waiting update, and reopens the app. Fails if nothing was downloaded. */
    restartToUpdate(): void;
    /** Download progress, 0 to 1. Returns a function that stops listening. */
    onProgress(listener: (fraction: number) => void): () => void;
    /** An update is downloaded and waits for a restart. */
    onReady(listener: (update: { version: string }) => void): () => void;
  }

  interface PaneSecretsApi {
    /** null if there is no secret with this key. */
    get(key: string): Promise<string | null>;
    set(key: string, value: string): Promise<boolean>;
    delete(key: string): Promise<boolean>;
  }

  interface PaneAppInfo {
    readonly id: string;
    readonly name: string;
    readonly version: string;
    /** Running under `pane dev`. */
    readonly dev: boolean;
    /** Version of the Pane runtime. */
    readonly pane: string;
  }

  interface PaneWindowOptions {
    width?: number;
    height?: number;
    title?: string;
    /** Windows with a key remember their size and position; opening the same key again focuses the open window. */
    key?: string;
  }

  interface PaneWindowApi {
    /** Opens another window of this app. `page` is a path on the app's own origin, optionally with #hash or ?query. Resolves to the window's number. */
    open(page: string, options?: PaneWindowOptions): Promise<number>;
    /** Closes this window. Closing the main window quits the app. */
    close(): Promise<boolean>;
    /** Minimizes this window. Desktop only. */
    minimize(): Promise<boolean>;
    /** Zooms this window to fill the screen, or back to its size. Desktop only. */
    toggleMaximize(): Promise<boolean>;
  }

  interface PaneBridge {
    readonly app: PaneAppInfo;
    readonly window: PaneWindowApi;
    /** Opens an http(s) or mailto link in the user's browser or mail app. */
    openExternal(url: string): Promise<boolean>;
    /**
     * Links (pane.json "protocols") and files ("fileTypes") the system opened this app with.
     * The first call also receives anything that arrived before the page loaded.
     * Treat URLs and file contents as untrusted input. Returns a function that stops listening.
     */
    onOpen(listener: (request: { kind: 'url'; url: string } | { kind: 'file'; file: PaneFileHandle }) => void): () => void;
    /**
     * Files dropped on the window (needs "files"; the first drop asks the user). The listener
     * gets handles for pane.fs. The page also gets the browser's own drop event.
     */
    onDrop(listener: (files: PaneFileHandle[]) => void): () => void;
    readonly dialog: PaneDialogApi;
    /** Reads and writes files the user picked with pane.dialog. Needs the "files" permission. Desktop only. */
    readonly fs: PaneFsApi;
    readonly menu: PaneMenuApi;
    readonly shell: { showItemInFolder(file: PaneFileHandle): Promise<boolean> };
    /** A system notification. Needs "notifications" in pane.json's permissions (the first one asks the user). Resolves to false if the system will not show it. Fails outside an installed app's launcher. */
    notify(options: { title: string; body?: string; silent?: boolean; id?: string }): Promise<boolean>;
    /** Small JSON settings kept by Pane for this app (up to 1 MB). */
    readonly store: PaneStoreApi;
    /** Text encrypted with the system keychain. */
    readonly secrets: PaneSecretsApi;
    /** The app's own updates (installed apps signed with pane build --key). */
    readonly updates: PaneUpdatesApi;
  }

  interface Window {
    readonly pane: PaneBridge;
  }
  const pane: PaneBridge;
}
