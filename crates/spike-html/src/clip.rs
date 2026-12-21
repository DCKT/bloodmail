//! Saves and restores the whole general pasteboard (every item, every type), so a run that overwrites it leaves the user's clipboard intact.

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_app_kit::NSPasteboard;
use objc2_foundation::{NSArray, NSData, NSMutableArray, NSString};

type Items = Vec<Vec<(Retained<NSString>, Retained<NSData>)>>;

thread_local! {
    static SAVED: std::cell::RefCell<Option<Items>> = const { std::cell::RefCell::new(None) };
}

/// Main thread only. Keeps the copy until `restore`; returns the number of items saved.
pub fn save() -> usize {
    let items = read_all();
    let n = items.len();
    SAVED.with(|s| *s.borrow_mut() = Some(items));
    n
}

/// Main thread only. Puts back what `save` kept (no-op if nothing was saved).
pub fn restore() {
    if let Some(items) = SAVED.with(|s| s.borrow_mut().take()) {
        write_all(&items);
    }
}

/// Number of items on the pasteboard now.
pub fn count() -> usize {
    read_all().len()
}

fn read_all() -> Items {
    let pb = NSPasteboard::generalPasteboard();
    let mut items = vec![];
    // SAFETY: plain getters on live pasteboard objects.
    unsafe {
        let arr: Option<Retained<NSArray<AnyObject>>> = msg_send![&*pb, pasteboardItems];
        for item in arr.iter().flat_map(|a| a.iter()) {
            let types: Retained<NSArray<NSString>> = msg_send![&*item, types];
            let mut one = vec![];
            for t in types.iter() {
                let d: Option<Retained<NSData>> = msg_send![&*item, dataForType: &*t];
                if let Some(d) = d {
                    one.push((t.clone(), d));
                }
            }
            items.push(one);
        }
    }
    items
}

fn write_all(saved: &Items) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    // SAFETY: new pasteboard items built from the saved bytes and handed to `writeObjects:`.
    unsafe {
        let arr: Retained<NSMutableArray<AnyObject>> = NSMutableArray::new();
        for one in saved {
            let item: Retained<AnyObject> = msg_send![class!(NSPasteboardItem), new];
            for (t, d) in one {
                let _: bool = msg_send![&*item, setData: &**d, forType: &**t];
            }
            arr.addObject(&item);
        }
        let _: bool = msg_send![&*pb, writeObjects: &*arr];
    }
}
