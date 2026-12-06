//! macOS: reopen the window when the Dock icon is clicked.
//!
//! Closing the window hides it (the app keeps running in the tray), and
//! macOS then asks the app delegate `applicationShouldHandleReopen:
//! hasVisibleWindows:` when the user clicks the Dock icon. winit's delegate
//! (`WinitApplicationDelegate`) doesn't implement that method and eframe
//! exposes no hook for it, so we add it to winit's delegate class at
//! runtime. It only forwards to a callback; AppKit's default handling
//! (return YES) is kept.

use std::sync::OnceLock;

use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::sel;

static ON_REOPEN: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

unsafe extern "C-unwind" fn should_handle_reopen(
    _this: *mut AnyObject,
    _cmd: Sel,
    _sender: *mut AnyObject,
    _has_visible_windows: Bool,
) -> Bool {
    log::debug!("Dock reopen");
    if let Some(f) = ON_REOPEN.get() {
        f();
    }
    Bool::YES
}

/// Calls `f` whenever the Dock icon is clicked. Must be called after
/// winit's event loop has been created (e.g. in eframe's app-creator
/// closure), once its delegate class is registered.
pub fn on_dock_reopen(f: impl Fn() + Send + Sync + 'static) {
    if ON_REOPEN.set(Box::new(f)).is_err() {
        return; // already installed
    }
    let Some(cls) = AnyClass::get(c"WinitApplicationDelegate") else {
        log::warn!("winit app delegate class not found; Dock reopen unavailable");
        return;
    };
    // `BOOL` is `bool` ("B") on Apple silicon and `signed char` ("c") on Intel.
    let types = if cfg!(target_arch = "aarch64") {
        c"B@:@B"
    } else {
        c"c@:@c"
    };
    let imp: Imp = unsafe {
        std::mem::transmute::<
            unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, Bool) -> Bool,
            Imp,
        >(should_handle_reopen)
    };
    let added = unsafe {
        objc2::ffi::class_addMethod(
            cls as *const AnyClass as *mut AnyClass,
            sel!(applicationShouldHandleReopen:hasVisibleWindows:),
            imp,
            types.as_ptr(),
        )
    };
    if !added.as_bool() {
        log::warn!("couldn't install the Dock reopen handler");
    }
}
