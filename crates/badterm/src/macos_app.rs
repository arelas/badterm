//! What a Mac's app does differently: held keys, and the Quit in its menu.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::NSString;

/// While frame costs are measured (`BADTERM_STATS`), the system is told the
/// work is the user's and its timing matters: no App Nap and no coalesced
/// timers, so a window on an unattended Mac (the profile runner) draws as
/// often as one in front of somebody. Call before the event loop runs.
pub fn awake_while_measured() {
    // NSActivityUserInitiated | NSActivityLatencyCritical.
    const OPTIONS: u64 = 0x00FF_FFFF | 0xFF_0000_0000;
    let reason = NSString::from_str("BadTerm's frame costs are being measured");
    // SAFETY: Foundation's own class and method, with the argument types it
    // takes; the activity lasts while its token does, kept for good.
    unsafe {
        let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
        if info.is_null() {
            return;
        }
        let token: Option<Retained<AnyObject>> = msg_send![info, beginActivityWithOptions: OPTIONS, reason: &*reason];
        log::info!("measuring: App Nap is off ({})", if token.is_some() { "an activity begun" } else { "refused" });
        std::mem::forget(token);
    }
}

/// A held key repeats, as a terminal's should. Typing is done through the
/// system's input method (it is what makes Option-E E an é), and that would
/// otherwise open the menu of accents on a held letter. Alacritty does the
/// same. Call before the event loop runs.
pub fn keys_repeat_when_held() {
    let key = NSString::from_str("ApplePressAndHoldEnabled");
    // SAFETY: the classes and methods are Foundation's, called with the
    // argument types they take; registerDefaults: copies the dictionary.
    unsafe {
        let no: *mut AnyObject = msg_send![class!(NSNumber), numberWithBool: Bool::NO];
        let dict: *mut AnyObject = msg_send![class!(NSDictionary), dictionaryWithObject: no, forKey: &*key];
        let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
        if !defaults.is_null() && !dict.is_null() {
            let _: () = msg_send![defaults, registerDefaults: dict];
        }
    }
}

/// Cmd-Q closes the window as its close button does, which in a call asks
/// first. The menu's Quit otherwise ends the program at once, call or not,
/// and nothing is saved. (The rest of the menu, Hide with it, is as winit
/// made it.) Call on the main thread once the window is there.
pub fn quit_asks_first() {
    // SAFETY: AppKit's own objects, on the main thread (where winit calls
    // `resumed`); each pointer is checked before it is sent anything, and a
    // menu item's target may be nil (the key window then takes the action).
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let menu: *mut AnyObject = if app.is_null() { app } else { msg_send![app, mainMenu] };
        if menu.is_null() {
            return;
        }
        let n: isize = msg_send![menu, numberOfItems];
        for i in 0..n {
            let item: *mut AnyObject = msg_send![menu, itemAtIndex: i];
            let sub: *mut AnyObject = if item.is_null() { item } else { msg_send![item, submenu] };
            if sub.is_null() {
                continue;
            }
            let m: isize = msg_send![sub, numberOfItems];
            for j in 0..m {
                let entry: *mut AnyObject = msg_send![sub, itemAtIndex: j];
                if entry.is_null() {
                    continue;
                }
                let action: Option<Sel> = msg_send![entry, action];
                if action == Some(sel!(terminate:)) {
                    let _: () = msg_send![entry, setTarget: std::ptr::null_mut::<AnyObject>()];
                    let _: () = msg_send![entry, setAction: sel!(performClose:)];
                }
            }
        }
    }
}
