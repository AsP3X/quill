# Opening designs from the Finder Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A `.quill` or `.pen` file double-clicked in the Finder opens in Quill, whether Quill is running or not.

**Architecture:** `Info.plist` declares the document types. A macOS-only module installs Quill's own handler for the
"open documents" Apple Event from an observer of `NSApplicationWillFinishLaunchingNotification`, added before
`eframe::run_native`; the handler puts the paths on a queue and wakes the app, which opens them exactly as it opens
files a second Quill hands over (`link::OPEN`).

**Tech Stack:** Rust, eframe 0.37 (storytold fork), `objc2` 0.6.5, `objc2-foundation` 0.3.2, `objc2-app-kit` 0.3.2
(already in `Cargo.lock`, so nothing new is downloaded).

**Spec:** `docs/superpowers/specs/2026-12-04-macos-open-documents-design.md`

## Global Constraints

- No change to the `storytold/winit` or `storytold/egui` forks, and none to the Windows associations.
- `.quill`: `LSHandlerRank` Owner. `.pen`: Default. Old bundle ending: Alternate, as transition code (the marker
  `<!-- Transition (old name): remove in the cleanup release. -->` on the same line; the old ending is spelled out
  only there, per the rebrand plan's global constraints).
- Bundle identifier stays `dev.quill.desktop`; the `.quill` type identifier is `dev.quill.document`.
- Files arriving while the older-version gate is shut go to `held`, like files a second Quill hands over.
- Code and comments follow the surrounding style: `// Human:` / `// Agent:` comments, plain sentences.
- Every new Rust item builds on all platforms: the module is `#[cfg(target_os = "macos")]`, its callers too.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and
  `cargo test --workspace --locked` pass (run in `app/`).
- No commits unless the user asks for them; the work stays on branch `mac-open-documents`.

## Review Focus

1. **A path with spaces and letters outside ASCII** (`~/Designs/My Shop ü.pen`): the path must arrive decoded, not
   as `My%20Shop%20%C3%BC.pen`. Test in Task 1.
2. **The launch-time event comes before the app exists** (Quill not running, file double-clicked): the paths must
   wait in the queue and open on the first frame. Test in Task 1 (queue without a context); checked by hand in Task 3.
3. **Several files selected and opened at once:** all of them open, each in its own tab. Test in Task 1.
4. **Quill is minimised or behind other windows:** it comes to the front and is un-minimised. Shared code with
   `link::OPEN` (Task 2); checked by hand in Task 3.
5. **The gate is shut** (an older version is still installed): the files wait in `held` and open when it opens.
   Shared code with `link::OPEN` (Task 2).

---

### Task 1: The handler module and its queue

**Files:**
- Create: `app/src/macos_open.rs`
- Modify: `app/src/main.rs` (add `#[cfg(target_os = "macos")] mod macos_open;` in the module list)
- Modify: `app/Cargo.toml` (`[target.'cfg(target_os = "macos")'.dependencies]`, and the workspace table if deps are
  declared there): `objc2 = "0.6.5"`, `objc2-foundation = { version = "0.3.2", features = ["NSAppleEventDescriptor",
  "NSAppleEventManager", "NSNotification", "NSString", "NSURL", "NSObject"] }`,
  `objc2-app-kit = { version = "0.3.2", features = ["NSApplication"] }` (add features only as the compiler asks)

**Interfaces:**
- Produces:
  - `pub fn install()`: adds the observer; called once from `main` before `eframe::run_native`.
  - `pub fn wake_with(ctx: &egui::Context)`: stores the context (a `OnceLock`) so later events request a repaint.
  - `pub fn take() -> Vec<PathBuf>`: drains the queue, oldest first.
  - `fn paths_of(event: &NSAppleEventDescriptor) -> Vec<PathBuf>` (private): the file paths in the event's direct
    object (`keyDirectObject`, a list; each item through `fileURLValue`, then the URL's `path`); items that are not
    files are skipped.
  - `fn push(paths: Vec<PathBuf>)` (private): appends to the queue (a `static Mutex<Vec<PathBuf>>`) and requests a
    repaint when the context is known.

- [ ] **Step 1: Write the failing tests** in `#[cfg(test)] mod tests` of `macos_open.rs`

```rust
#[test]
fn a_list_of_file_urls_gives_decoded_paths() {
    // Two files, one with a space and an umlaut, built the way the Finder sends them.
    let event = open_event(&["/Users/a/My Shop ü.pen", "/Users/a/home.quill"]);
    assert_eq!(paths_of(&event), [PathBuf::from("/Users/a/My Shop ü.pen"), PathBuf::from("/Users/a/home.quill")]);
}

#[test]
fn an_event_without_files_gives_none() {
    assert!(paths_of(&NSAppleEventDescriptor::listDescriptor()).is_empty());
}

#[test]
fn paths_wait_in_the_queue_until_taken_even_without_a_context() {
    push(vec![PathBuf::from("/a.pen")]);
    push(vec![PathBuf::from("/b.quill")]);
    assert_eq!(take(), [PathBuf::from("/a.pen"), PathBuf::from("/b.quill")]);
    assert!(take().is_empty());
}
```

`open_event(paths)` is a test helper: an `NSAppleEventDescriptor::appleEventWithEventClass_eventID_…` for
`kCoreEventClass`/`kAEOpenDocuments` whose `keyDirectObject` is a list of `descriptorWithFileURL` items. The queue
test is the only one that touches the static queue, so tests running in parallel don't race.

- [ ] **Step 2: Run them to see them fail**

Run: `cd app && cargo test --locked macos_open`
Expected: compile errors for `paths_of`, `push`, `take`.

- [ ] **Step 3: Implement `paths_of`, `push`, `take`, `wake_with` and `install`**

`install` defines an `objc2::define_class!` class (subclass of `NSObject`, no ivars) with two methods:
`willFinishLaunching:` (the observer, which calls
`NSAppleEventManager::sharedAppleEventManager().setEventHandler_andSelector_forEventClass_andEventID(self,
sel!(openDocuments:withReplyEvent:), kCoreEventClass, kAEOpenDocuments)`) and `openDocuments:withReplyEvent:`
(which calls `push(paths_of(event))`). One instance is made and leaked (`std::mem::forget` of its `Retained`), and
registered with `NSNotificationCenter::defaultCenter().addObserver_selector_name_object(…,
NSApplicationWillFinishLaunchingNotification, None)`. Four-character codes as `u32` constants with a comment naming
them (`'aevt'`, `'odoc'`, `'----'`). A `// Human:` comment says why the handler is installed then: AppKit installs
its own before the notification and delivers the launch-time event after it, so ours replaces it and still gets it.

- [ ] **Step 4: Run the tests to see them pass**

Run: `cd app && cargo test --locked macos_open`
Expected: 3 passed.

---

### Task 2: The app opens the queued files

**Files:**
- Modify: `app/src/main.rs` (call `macos_open::install()` under `#[cfg(target_os = "macos")]` right before
  `eframe::run_native`, only when the app opens its own window, i.e. not for `--screenshot` runs)
- Modify: `app/src/app.rs` (in `App::new`, `#[cfg(target_os = "macos")] crate::macos_open::wake_with(&cc.egui_ctx);`)
- Modify: `app/src/app/tools.rs:255-300` (`serve_tools`)

**Interfaces:**
- Consumes: `macos_open::install()`, `macos_open::wake_with(&egui::Context)`, `macos_open::take() -> Vec<PathBuf>`.
- Produces: `fn open_handed(&mut self, ctx: &egui::Context, paths: impl IntoIterator<Item = PathBuf>)` in
  `tools.rs`: while the gate is shut, extends `held`; else `open_path` for each; then un-minimise, focus and
  repaint. Both `link::OPEN` branches in `serve_tools` call it (the gate-shut branch keeps its transition marker
  on the line that touches `held`), and so does the drain of `macos_open::take()` at the start of `serve_tools`
  (before the early return when there are no calls).

- [ ] **Step 1: Refactor the two `link::OPEN` branches onto `open_handed`**, with no change in behaviour

- [ ] **Step 2: Run the existing tests**

Run: `cd app && cargo test --locked`
Expected: all pass, including `link::tests::files_handed_over_reach_the_app_as_a_call_of_their_own`.

- [ ] **Step 3: Drain `macos_open::take()` into `open_handed`** (only when the queue gave paths), and add the
  `install` and `wake_with` calls

- [ ] **Step 4: Check the whole workspace**

Run: `cd app && cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked`
Expected: no output from fmt, no warnings, all tests pass.

---

### Task 3: The document types, the docs, and a check by hand

**Files:**
- Modify: `installer/Info.plist`
- Modify: `docs/BUILDING.md:115-116`, `app/MECHANICS.md:27` and `:320`, `CHANGELOG.md` (an `## [Unreleased]`
  section above 0.5.0 with an "Added" entry written for users)

- [ ] **Step 1: Add the types to `installer/Info.plist`**

- `UTExportedTypeDeclarations`: `dev.quill.document`, description "Quill design", conforms to `public.data` and
  `public.content`, `UTTypeIconFile` `Quill`, tag `public.filename-extension` = `quill`.
- `UTImportedTypeDeclarations`: an identifier for `.pen` (`dev.pencil.pen` is not ours to claim, so use
  `dev.quill.pen` with a comment that it describes someone else's format), conforms to `public.json`, extension
  `pen`.
- `CFBundleDocumentTypes`: "Quill design" (`dev.quill.document`, Editor, Owner); "Pen design" (the `.pen` type,
  Editor, Default); old bundles (`CFBundleTypeExtensions` with the old ending, Editor, Alternate, marked as
  transition).

Run: `plutil -lint installer/Info.plist`
Expected: `installer/Info.plist: OK`

- [ ] **Step 2: Update the docs**

`docs/BUILDING.md`: replace the "does not yet open" sentence with one saying the Finder opens `.quill` and `.pen`
files in Quill, which `installer/Info.plist` declares. `app/MECHANICS.md:27`: add the Finder's double click to the
rule and drop it from **Left out**; `:320`: drop it from that list. `CHANGELOG.md`: "**Designs open from the
Finder.** Double-clicking a `.quill` or `.pen` file on a Mac opens it in Quill, in a new tab of the window that is
open, or starts Quill."

- [ ] **Step 3: Build the app and check by hand**

Run: `./installer/build-macos.sh`, then copy `Quill.app` from the DMG to `/Applications` (replacing the installed
copy, after asking the user), and `/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f /Applications/Quill.app`.
Check with `open` (which sends the same event as a double-click), and look at each result:
1. Quill not running: `open "/tmp/…/My Shop ü.pen"` starts Quill with that file in a tab.
2. Quill running and minimised: `open a.quill b.pen` opens both in tabs and brings the window to the front.
3. `duti -x pen` (or Get Info on a `.pen` file) names Quill.

Expected: all three as described. Report any that differ to the user with what happened.
