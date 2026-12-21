//! The remote-block `WKContentRuleList`: looked up first (WebKit persists compiled lists), compiled
//! only on a miss. `done(None)` means unavailable and the caller must fail closed.

use std::cell::RefCell;
use std::rc::Rc;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_foundation::{NSError, NSString};
use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore};

type Done = Box<dyn FnOnce(Option<Retained<WKContentRuleList>>)>;

pub fn load(
    mtm: MainThreadMarker,
    id: String,
    json: String,
    done: impl FnOnce(Option<Retained<WKContentRuleList>>) + 'static,
) {
    let done: Rc<RefCell<Option<Done>>> = Rc::new(RefCell::new(Some(Box::new(done))));
    // SAFETY: main thread; WebKit copies the blocks.
    unsafe {
        let Some(store) = WKContentRuleListStore::defaultStore(mtm) else {
            if let Some(d) = done.borrow_mut().take() {
                d(None);
            }
            return;
        };
        let store2 = store.clone();
        let (id2, json2) = (id.clone(), json);
        let done2 = done.clone();
        let lookup = RcBlock::new(move |list: *mut WKContentRuleList, _e: *mut NSError| {
            if let Some(l) = Retained::retain(list) {
                if let Some(d) = done2.borrow_mut().take() {
                    d(Some(l));
                }
                return;
            }
            let done3 = done2.clone();
            let compile = RcBlock::new(move |list: *mut WKContentRuleList, e: *mut NSError| {
                let l = Retained::retain(list);
                if l.is_none() && !e.is_null() {
                    let d: Retained<NSString> = objc2::msg_send![&*e, localizedDescription];
                    tracing::warn!("content rule list did not compile: {d}");
                }
                if let Some(d) = done3.borrow_mut().take() {
                    d(l);
                }
            });
            store2.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
                Some(&NSString::from_str(&id2)),
                Some(&NSString::from_str(&json2)),
                Some(&compile),
            );
        });
        store.lookUpContentRuleListForIdentifier_completionHandler(
            Some(&NSString::from_str(&id)),
            Some(&lookup),
        );
    }
}
