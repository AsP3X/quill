//! Designs opened from the Finder on a Mac: a double click, "Open With", or files dropped on the Dock icon.
//!
//! The Mac doesn't start a second Quill for them, as Windows does: it tells the Quill that runs, or the one
//! that is starting, through its application delegate (`application:openURLs:`). winit sets no delegate of its
//! own and leaves that to the app, so this module sets one, at the moment `AppKit` announces it is about to finish
//! launching: early enough for the files of a launch, which arrive after that announcement. The delegate puts
//! the paths on a queue and wakes the app, which opens them like the files a second Quill hands over.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, PoisonError};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSApplication, NSApplicationDelegate, NSApplicationWillFinishLaunchingNotification};
use objc2_foundation::{NSArray, NSNotification, NSNotificationCenter, NSURL};

/// The paths that arrived and the app hasn't taken yet, oldest first.
static QUEUE: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The app's context, once it exists, to wake it when files arrive.
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Opener` has no ivars and no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "QuillOpener"]
    struct Opener;

    impl Opener {
        /// AppKit is about to finish launching: the opener becomes the application's delegate.
        #[unsafe(method(willFinishLaunching:))]
        fn will_finish_launching(&self, _note: &NSNotification) {
            NSApplication::sharedApplication(self.mtm()).setDelegate(Some(ProtocolObject::from_ref(self)));
        }
    }

    unsafe impl NSObjectProtocol for Opener {}

    unsafe impl NSApplicationDelegate for Opener {
        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
            push(paths_of(urls));
        }
    }
);

/// Listens for `AppKit`'s announcement that it is about to finish launching, where the opener is made the
/// application's delegate. Called once, on the main thread, before the event loop runs.
// Human: winit makes the application in `EventLoop::new` and sets no delegate; one set before that would be
// set on an application that isn't winit's. The announcement comes after it, and before the files of a launch.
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
    // Human: the notification centre and the application only hold it weakly; it lives as long as the app.
    std::mem::forget(opener);
}

/// Wakes the app with `ctx` when files arrive from now on.
pub fn wake_with(ctx: &egui::Context) {
    // A second call keeps the first context, which is the same app's.
    let _ = CONTEXT.set(ctx.clone());
}

/// The paths of the files among `urls`; addresses that aren't files are left out.
fn paths_of(urls: &NSArray<NSURL>) -> Vec<PathBuf> {
    urls.iter().filter(|url| url.isFileURL()).filter_map(|url| url.path()).map(|path| PathBuf::from(path.to_string())).collect()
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
    use objc2_foundation::NSString;

    use super::*;

    fn file(path: &str) -> objc2::rc::Retained<NSURL> {
        NSURL::fileURLWithPath(&NSString::from_str(path))
    }

    #[test]
    fn file_urls_give_their_paths_decoded() {
        // Human: the Finder escapes a space and an umlaut in the address; the path has them as they are, the
        // umlaut as a file URL spells it (a u and its dots), which names the same file.
        let urls = NSArray::from_retained_slice(&[file("/Users/a/My Shop ü.pen"), file("/Users/a/home.quill")]);
        assert_eq!(paths_of(&urls), [PathBuf::from("/Users/a/My Shop u\u{308}.pen"), PathBuf::from("/Users/a/home.quill")]);
    }

    #[test]
    fn addresses_that_are_not_files_are_left_out() {
        let web = NSURL::URLWithString(&NSString::from_str("https://example.com/a.pen")).expect("a valid address");
        let urls = NSArray::from_retained_slice(&[web, file("/a.pen")]);
        assert_eq!(paths_of(&urls), [PathBuf::from("/a.pen")]);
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
