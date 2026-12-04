# Opening designs from the Finder on a Mac

## Why

Double-clicking a `.quill` or `.pen` file in the Finder does nothing useful today: `installer/Info.plist`
declares no document types, and even if it did, the Mac sends the files to the app as an "open documents"
Apple Event, which winit drops. On Windows the same double-click works (`installer/quill.iss`, `link::hand_over`).
This is the first thing a new Mac user tries.

## Goals

- `.quill` files open in Quill on a double-click, and Quill is their default app.
- `.pen` files open in Quill on a double-click, and Quill claims to be their default app (the user's choice;
  note that the Windows installer only lists Quill under "Open With" for `.pen`, so the Mac goes further).
- Files of the old bundle ending are listed for "Open With" only, as transition code like the Windows lines.
- It works when Quill is not running (it starts and opens the files) and when it is (the files open in tabs of
  the running window, which comes to the front), including several files at once.
- Files arriving while the older-version gate is shut are held like the files a second Quill hands over (`held`).

## Non-goals

- Dropping files on the Dock icon beyond what the same event gives for free.
- Changing the Windows associations.
- Any change to the `storytold/winit` or `storytold/egui` forks.

## Approaches

- **A. Own Apple Event handler (chosen).** Register a handler for `kCoreEventClass`/`kAEOpenDocuments` with
  `NSAppleEventManager` from an observer of `NSApplicationWillFinishLaunchingNotification`, added before
  `eframe::run_native`. Apple documents that a handler installed then replaces AppKit's default one and still
  receives the launch-time event. Small, macOS-only, no fork changes.
- B. Add an "opened files" event to the winit fork and carry it through the egui fork: cleanest, but two other
  repositories change and their pinned revisions move.
- C. Add `application:openURLs:` to winit's delegate class at run time: depends on winit's internals; rejected.

## Design

- `installer/Info.plist`: `UTExportedTypeDeclarations` for `.quill` (identifier `dev.quill.document`, conforms
  to `public.data` and `public.content`, the app icon); `UTImportedTypeDeclarations` for `.pen` (conforms to
  `public.json`); `CFBundleDocumentTypes` with role Editor, `LSHandlerRank` Owner for `.quill` and Default for
  `.pen`, Alternate for the old bundle ending (transition marker in an XML comment on the same line).
- `app/src/macos_open.rs` (`#[cfg(target_os = "macos")]`): installs the observer, and in it the event handler.
  The handler reads the file URLs from the event's direct object (a list of aliases/file URLs), turns them into
  paths and puts them on a queue the app reads, then wakes the app (`egui::Context::request_repaint`, once the
  context exists; files arriving before it are kept in the queue).
- The app drains that queue each frame and opens the paths exactly as it opens files handed over through
  `link::OPEN`, bringing the window to the front; while the gate is shut they go to `held`.
- `objc2`, `objc2-foundation` and `objc2-app-kit` as macOS-only dependencies, at the versions winit already uses.
- `app/MECHANICS.md` and `docs/BUILDING.md` lose "does not yet open a `.pen` file that is double-clicked" and
  say how it works.

## Left to the builder

- The exact way the queue reaches the app (a `Mutex<Vec<PathBuf>>` static or a channel).
- How the handler is tested: the path conversion and the queue get unit tests; the Apple Event itself is
  checked by hand on a built `Quill.app` (`installer/build-macos.sh`) both at launch and while running.
