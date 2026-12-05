//! Designs opened from the Finder on a Mac: a double click, "Open With", or files dropped on the Dock icon.
//!
//! The Mac doesn't start a second Quill for them, as Windows does: it sends the Quill that runs, or the one that
//! is starting, an "open documents" Apple Event. winit doesn't pass that event on, so this module answers it with
//! a handler of its own, installed when `AppKit` announces it is about to finish launching: after `AppKit` has
//! installed its default handler, which ours replaces, and before the files of a launch arrive. The handler puts
//! the paths on a queue and wakes the app, which opens them like the files a second Quill hands over.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSNotificationCenter};

/// The paths that arrived and the app hasn't taken yet, oldest first.
static QUEUE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The app's context, once it exists, to wake it when files arrive.
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

/// The class of the Apple Events every application answers (`'aevt'`).
const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
/// The event that asks to open documents (`'odoc'`).
const OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
/// The keyword of an event's direct object, here the files (`'----'`).
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
/// The kinds of descriptor that name a file: a file URL, an alias, a bookmark, a file reference, a file spec.
const FILE_TYPES: [u32; 5] = [
    u32::from_be_bytes(*b"furl"),
    u32::from_be_bytes(*b"alis"),
    u32::from_be_bytes(*b"bmrk"),
    u32::from_be_bytes(*b"fsrf"),
    u32::from_be_bytes(*b"fss "),
];

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Opener` has no ivars and no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "QuillOpener"]
    struct Opener;

    impl Opener {
        /// `AppKit` is about to finish launching: the opener becomes the handler of "open documents".
        #[unsafe(method(willFinishLaunching:))]
        fn will_finish_launching(&self, _note: &NSNotification) {
            // SAFETY: the opener answers the selector with an event and a reply event, as the manager calls it.
            // Agent: msg_send! because objc2-foundation offers the call only with its core-services feature.
            unsafe {
                let _: () = msg_send![
                    &*NSAppleEventManager::sharedAppleEventManager(),
                    setEventHandler: self,
                    andSelector: sel!(openDocuments:withReplyEvent:),
                    forEventClass: CORE_EVENT_CLASS,
                    andEventID: OPEN_DOCUMENTS,
                ];
            }
        }

        /// The Finder asks to open files.
        #[unsafe(method(openDocuments:withReplyEvent:))]
        fn open_documents(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
            // SAFETY: `paramDescriptorForKeyword:` takes a four-letter code and returns a descriptor or nil.
            let files: Option<Retained<NSAppleEventDescriptor>> = unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
            if let Some(files) = files {
                push(paths_in(&files));
            }
        }
    }

    unsafe impl NSObjectProtocol for Opener {}
);

/// Listens for `AppKit`'s announcement that it is about to finish launching, where the opener's handler is
/// installed. Called once, on the main thread, before the event loop runs.
pub fn install() {
    let Some(mtm) = MainThreadMarker::new() else {
        log::warn!("Finder: not on the main thread; designs opened from the Finder won't arrive");
        return;
    };
    // SAFETY: `init` is NSObject's, and the class adds no ivars to set up.
    let opener: Retained<Opener> = unsafe { msg_send![super(mtm.alloc::<Opener>().set_ivars(())), init] };
    // SAFETY: the opener answers `willFinishLaunching:` with one NSNotification argument; the name is AppKit's.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &opener,
            sel!(willFinishLaunching:),
            Some(NSApplicationWillFinishLaunchingNotification),
            None,
        );
    }
    // Human: the notification centre and the event manager don't keep it; it lives as long as the app.
    std::mem::forget(opener);
}

/// Wakes the app with `ctx` when files arrive from now on.
pub fn wake_with(ctx: &egui::Context) {
    // A second call keeps the first context, which is the same app's.
    let _ = CONTEXT.set(ctx.clone());
}

/// The paths of the files in an event's direct object: one file, or a list of them. Items that aren't files
/// are left out.
fn paths_in(files: &NSAppleEventDescriptor) -> Vec<PathBuf> {
    // Human: text would be read as a file's name too ("hello" as `/hello`), so only file references count.
    let path = |item: &NSAppleEventDescriptor| {
        // SAFETY: `descriptorType` takes nothing and returns a four-letter code.
        // Agent: msg_send! because objc2-foundation offers the call only with its core-services feature.
        let kind: u32 = unsafe { msg_send![item, descriptorType] };
        FILE_TYPES.contains(&kind).then(|| item.fileURLValue()).flatten().filter(|url| url.isFileURL()).and_then(|url| url.path())
    };
    // Human: a list counts its items, from 1; a single file counts none.
    let paths: Vec<_> = if files.numberOfItems() > 0 {
        (1..=files.numberOfItems()).filter_map(|at| files.descriptorAtIndex(at)).filter_map(|item| path(&item)).collect()
    } else {
        path(files).into_iter().collect()
    };
    paths.into_iter().map(|path| PathBuf::from(path.to_string())).collect()
}

/// Puts `paths` on the queue and wakes the app when it is there.
fn push(paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    QUEUE.lock().unwrap_or_else(PoisonError::into_inner).extend(paths);
    if let Some(ctx) = CONTEXT.get() {
        ctx.request_repaint();
    }
}

/// The paths that arrived since the last call, oldest first.
pub fn take() -> Vec<PathBuf> {
    std::mem::take(&mut *QUEUE.lock().unwrap_or_else(PoisonError::into_inner))
}

#[cfg(test)]
mod tests {
    use objc2_foundation::{NSString, NSURL};

    use super::*;

    fn file(path: &str) -> Retained<NSAppleEventDescriptor> {
        NSAppleEventDescriptor::descriptorWithFileURL(&NSURL::fileURLWithPath(&NSString::from_str(path)))
    }

    fn list(items: &[Retained<NSAppleEventDescriptor>]) -> Retained<NSAppleEventDescriptor> {
        let list = NSAppleEventDescriptor::listDescriptor();
        for (at, item) in (1..).zip(items) {
            list.insertDescriptor_atIndex(item, at);
        }
        list
    }

    #[test]
    fn a_list_of_files_gives_their_paths_decoded() {
        // Human: the Finder escapes a space and an umlaut in the address; the path has them as they are, the
        // umlaut as a file URL spells it (a u and its dots), which names the same file.
        let files = list(&[file("/Users/a/My Shop ü.pen"), file("/Users/a/home.quill")]);
        assert_eq!(paths_in(&files), [PathBuf::from("/Users/a/My Shop u\u{308}.pen"), PathBuf::from("/Users/a/home.quill")]);
    }

    #[test]
    fn a_single_file_gives_its_path() {
        assert_eq!(paths_in(&file("/a.pen")), [PathBuf::from("/a.pen")]);
    }

    #[test]
    fn items_that_are_not_files_are_left_out() {
        let files = list(&[NSAppleEventDescriptor::descriptorWithString(&NSString::from_str("hello")), file("/a.pen")]);
        assert_eq!(paths_in(&files), [PathBuf::from("/a.pen")]);
    }

    #[test]
    fn paths_wait_in_the_queue_until_taken_even_without_a_context() {
        // Human: the only test that touches the queue, so tests running side by side don't race for it.
        push(vec![PathBuf::from("/a.pen")]);
        push(vec![PathBuf::from("/b.quill"), PathBuf::from("/c.pen")]);
        assert_eq!(take(), [PathBuf::from("/a.pen"), PathBuf::from("/b.quill"), PathBuf::from("/c.pen")]);
        assert_eq!(take(), Vec::<PathBuf>::new());
    }
}
