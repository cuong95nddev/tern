//! Whether the Mac is shutting down, restarting or logging out. Its
//! programs then end one by one (the daemon's too) before Tern quits: a tab
//! must not take that for its program's end, or an agent tab goes on as a
//! shell and the saved session loses the conversation it would resume
//! after the restart (herdr watches for this too).

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// When the system said it is going down.
static SINCE: Mutex<Option<Instant>> = Mutex::new(None);

/// How long that holds: a shutdown an app cancels goes back to normal.
const WINDOW: Duration = Duration::from_secs(120);

/// Whether the system is going down (said so lately).
pub fn going_down() -> bool {
    SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_some_and(|t| t.elapsed() < WINDOW)
}

/// Start watching for it. Call once, on the main thread.
#[cfg(target_os = "macos")]
pub fn watch() {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2_app_kit::{NSWorkspace, NSWorkspaceWillPowerOffNotification};
    use objc2_foundation::NSNotification;

    let block = RcBlock::new(|_: NonNull<NSNotification>| {
        log::info!("the system is going down: programs that end now are left as they were");
        *SINCE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
    });
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: a notification name AppKit exports, and a block that only sets a flag.
    let observer =
        unsafe { center.addObserverForName_object_queue_usingBlock(Some(NSWorkspaceWillPowerOffNotification), None, None, &block) };
    // Watched for as long as Tern runs.
    std::mem::forget(observer);
}

#[cfg(not(target_os = "macos"))]
pub fn watch() {}
