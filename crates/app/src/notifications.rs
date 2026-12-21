//! Local notifications are only available to the interactive macOS bundle.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, class, msg_send};
use objc2_app_kit::{NSApplication, NSWorkspace};
use objc2_foundation::{NSBundle, NSError, NSString, NSURL, NSUUID};

#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

const ALERT_AUTHORIZATION: usize = 1 << 2;

const NOT_DETERMINED: isize = 0;
const DENIED: isize = 1;

fn available() -> bool {
    if cfg!(test) || crate::boot::offline_mode() || MainThreadMarker::new().is_none() {
        return false;
    }
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier().is_some()
        && bundle
            .bundleURL()
            .pathExtension()
            .is_some_and(|ext| ext.to_string() == "app")
}

#[derive(Debug, PartialEq)]
enum Action {
    Request,
    Settings,
    None,
}

fn action(status: isize, explicit: bool) -> Action {
    match status {
        NOT_DETERMINED => Action::Request,
        DENIED if explicit => Action::Settings,
        _ => Action::None,
    }
}

pub(crate) fn check_permission(explicit: bool) {
    if !available() {
        return;
    }
    let handler = RcBlock::new(move |settings: &AnyObject| {
        // SAFETY: The center supplies a non-null UNNotificationSettings.
        let status: isize = unsafe { msg_send![settings, authorizationStatus] };
        dispatch2::DispatchQueue::main().exec_async(move || match action(status, explicit) {
            Action::Request => request_permission(),
            Action::Settings => open_settings(),
            Action::None => {}
        });
    });
    // SAFETY: Only a running app bundle can access the center. It copies the block.
    unsafe {
        let center: Retained<AnyObject> =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        let _: () = msg_send![&center, getNotificationSettingsWithCompletionHandler: &*handler];
    }
}

fn open_settings() {
    let pane = "x-apple.systempreferences:com.apple.Notifications-Settings.extension";
    for url in [format!("{pane}?id=dev.runemail.app"), pane.to_owned()] {
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(&url))
            && NSWorkspace::sharedWorkspace().openURL(&url)
        {
            return;
        }
    }
    tracing::warn!("Could not open macOS notification settings");
}

fn request_permission() {
    let handler = RcBlock::new(|_: Bool, error: *mut NSError| {
        if !error.is_null() {
            tracing::warn!("macOS notification permission request failed");
        }
    });
    // SAFETY: The center copies its completion block before returning.
    unsafe {
        let center: Retained<AnyObject> =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        let _: () = msg_send![&center, requestAuthorizationWithOptions: ALERT_AUTHORIZATION,
            completionHandler: &*handler];
    }
}

pub(crate) fn deliver(count: usize) {
    // macOS enforces the current permission, including changes made while running.
    if count == 0 || !available() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if NSApplication::sharedApplication(mtm).isActive() {
        return;
    }
    let title = NSString::from_str("rune-mail");
    let body = NSString::from_str(&message(count));
    let identifier = NSUUID::new().UUIDString();
    // SAFETY: These selectors and argument types match UserNotifications. A nil
    // trigger delivers immediately. An omitted completion block is supported.
    unsafe {
        let center: Retained<AnyObject> =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        let content: Retained<AnyObject> = msg_send![class!(UNMutableNotificationContent), new];
        let _: () = msg_send![&content, setTitle: &*title];
        let _: () = msg_send![&content, setBody: &*body];
        let request: Retained<AnyObject> = msg_send![
            class!(UNNotificationRequest),
            requestWithIdentifier: &*identifier,
            content: &*content,
            trigger: Option::<&AnyObject>::None
        ];
        let _: () = msg_send![&center, addNotificationRequest: &*request, withCompletionHandler: Option::<&block2::Block<dyn Fn(*mut NSError)>>::None];
    }
}

fn message(count: usize) -> String {
    if count == 1 {
        "1 new unread inbox message".into()
    } else {
        format!("{count} new unread inbox messages")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_prompt_and_settings_are_distinct() {
        assert_eq!(action(NOT_DETERMINED, false), Action::Request);
        assert_eq!(action(NOT_DETERMINED, true), Action::Request);
        assert_eq!(action(DENIED, false), Action::None);
        assert_eq!(action(DENIED, true), Action::Settings);
        assert_eq!(action(2, true), Action::None);
    }

    #[test]
    fn notification_text_contains_only_counts() {
        assert_eq!(message(1), "1 new unread inbox message");
        assert_eq!(message(3), "3 new unread inbox messages");
        assert!(!available());
        check_permission(true);
        deliver(3);
    }
}
