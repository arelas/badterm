//! What a Mac's app does differently: held keys, and the Quit in its menu.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::NSString;

/// While frame costs are measured (`BADTERM_STATS`), the system is told the
/// work is the user's and its timing matters: no App Nap and no coalesced
/// timers, so a window on an unattended Mac (the profile runner) draws as
/// often as one in front of somebody. `BADTERM_AWAKE` asks for less or more,
/// measured or not: `full` is the above, `nap` is no App Nap but timers as
/// any app's, `none` is as a BadTerm nobody measures. Call before the event
/// loop runs.
pub fn awake_while_measured() {
    const USER_INITIATED: u64 = 0x00FF_FFFF;
    const LATENCY_CRITICAL: u64 = 0xFF_0000_0000;
    let options = match std::env::var("BADTERM_AWAKE").as_deref() {
        Ok("full") => USER_INITIATED | LATENCY_CRITICAL,
        Ok("nap") => USER_INITIATED,
        Ok("none") => return,
        _ if crate::stats::on() => USER_INITIATED | LATENCY_CRITICAL,
        _ => return,
    };
    let reason = NSString::from_str("BadTerm's frame costs are being measured");
    // SAFETY: Foundation's own class and method, with the argument types it
    // takes; the activity lasts while its token does, kept for good.
    unsafe {
        let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
        if info.is_null() {
            return;
        }
        let token: Option<Retained<AnyObject>> = msg_send![info, beginActivityWithOptions: options, reason: &*reason];
        log::info!(
            "measuring: App Nap is off, options {options:x} ({})",
            if token.is_some() { "an activity begun" } else { "refused" }
        );
        std::mem::forget(token);
    }
}

/// Work the user asked for and waits on: the system is told so while it
/// runs, so that it is not napped when BadTerm is behind other windows. The
/// activity ends when the work does, a panic and all.
pub fn while_user_waits<T>(reason: &str, work: impl FnOnce() -> T) -> T {
    const USER_INITIATED: u64 = 0x00FF_FFFF;
    struct Activity(Option<Retained<AnyObject>>);
    impl Drop for Activity {
        fn drop(&mut self) {
            if let Some(token) = self.0.take() {
                // SAFETY: the token beginActivityWithOptions gave, ended once.
                unsafe {
                    let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
                    let _: () = msg_send![info, endActivity: &*token];
                }
            }
        }
    }
    let reason = NSString::from_str(reason);
    // SAFETY: Foundation's own class and method, with the argument types it
    // takes, as in `awake_while_measured`; the activity is ended on drop.
    let _activity = Activity(unsafe {
        let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
        if info.is_null() { None } else { msg_send![info, beginActivityWithOptions: USER_INITIATED, reason: &*reason] }
    });
    work()
}

/// How the system ranks BadTerm just now, for a trace: its role (1 in front,
/// 2 an app's, 4 an app behind, 5 napping, 6 in the background), and whether
/// it is napping, the kernel's word for how exact its timers are (16711681
/// is tier 0, the most exact), and whether its CPU use is lowered (-1: not
/// told).
pub fn standing() -> [f64; 4] {
    unsafe extern "C" {
        static mach_task_self_: u32;
        fn getpriority(which: i32, who: u32) -> i32;
        fn task_policy_get(task: u32, flavor: u32, info: *mut i32, count: *mut u32, default: *mut i32) -> i32;
    }
    const PRIO_DARWIN_ROLE: i32 = 6;
    const TASK_SUPPRESSION_POLICY: u32 = 3;
    let mut info = [0i32; 16];
    let (mut count, mut default) = (info.len() as u32, 0i32);
    // SAFETY: the C library's and the kernel's own calls about this process;
    // `info` holds the `count` integers it is said to.
    let (role, told) = unsafe {
        let told =
            task_policy_get(mach_task_self_, TASK_SUPPRESSION_POLICY, info.as_mut_ptr(), &mut count, &mut default);
        (getpriority(PRIO_DARWIN_ROLE, 0), told == 0)
    };
    let say = |i: usize| if told { f64::from(info[i]) } else { -1.0 };
    // (task_suppression_policy: active, lowpri_cpu, timer_throttle, ...)
    [f64::from(role), say(0), say(2), say(1)]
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

#[cfg(test)]
mod tests {
    /// The update's activity begins and ends with Foundation's own calls,
    /// here on the Mac runner rather than first in somebody's update, and
    /// the work's answer comes back: after a panic in it, too.
    #[test]
    fn the_user_waits_for_an_update() {
        assert_eq!(super::while_user_waits("BadTerm's test", || 7), 7);
        let caught = std::panic::catch_unwind(|| super::while_user_waits("BadTerm's test", || panic!("a fault")));
        assert!(caught.is_err());
        assert_eq!(super::while_user_waits("BadTerm's test", || 8), 8);
    }
}
