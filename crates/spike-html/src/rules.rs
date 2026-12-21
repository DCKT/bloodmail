//! The remote-block `WKContentRuleList`: looked up first (WebKit persists compiled lists), compiled only on a miss.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_foundation::NSError;
use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore};
use serde_json::json;

use crate::metrics::{log, ms_since};
use crate::pool::ns;

type Done = Box<dyn FnOnce(Option<Retained<WKContentRuleList>>)>;

/// `done(None)` means the list is unavailable and the caller must fail closed.
pub fn load(
    mtm: MainThreadMarker,
    id: &'static str,
    json: &'static str,
    done: impl FnOnce(Option<Retained<WKContentRuleList>>) + 'static,
) {
    let t = Instant::now();
    let done: Rc<RefCell<Option<Done>>> = Rc::new(RefCell::new(Some(Box::new(done))));
    // SAFETY: main thread; blocks are copied by WebKit.
    unsafe {
        let store = WKContentRuleListStore::defaultStore(mtm).expect("rule list store");
        let store2 = store.clone();
        let done2 = done.clone();
        let lookup = RcBlock::new(move |list: *mut WKContentRuleList, _e: *mut NSError| {
            // SAFETY: borrowed pointer retained for storage.
            if let Some(l) = Retained::retain(list) {
                log(json!({"ev": "rule_list", "how": "lookup", "ms": ms_since(t)}));
                if let Some(d) = done2.borrow_mut().take() {
                    d(Some(l));
                }
                return;
            }
            let done3 = done2.clone();
            let compile = RcBlock::new(move |list: *mut WKContentRuleList, e: *mut NSError| {
                // SAFETY: borrowed pointer retained for storage.
                let l = Retained::retain(list);
                let err = if e.is_null() {
                    String::new()
                } else {
                    // SAFETY: non-null NSError.
                    let d: Retained<objc2_foundation::NSString> =
                        objc2::msg_send![&*e, localizedDescription];
                    d.to_string()
                };
                log(
                    json!({"ev": "rule_list", "how": "compile", "ms": ms_since(t), "ok": l.is_some(), "err": err}),
                );
                if let Some(d) = done3.borrow_mut().take() {
                    d(l);
                }
            });
            store2.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                Some(&ns(id)),
                Some(&ns(json)),
                Some(&compile),
            );
        });
        store.lookUpContentRuleListForIdentifier_completionHandler(Some(&ns(id)), Some(&lookup));
    }
}
