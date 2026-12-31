//! Recycle storage for the three configuration labels on a completed HTTP
//! request. No names, snapshots, request bodies or peer buffers are shared.
//! A full worker retains at most 48 × 512 bytes of string capacity.
use std::cell::RefCell;

const SLOTS: usize = 48;
const MAX_CAPACITY: usize = 512;
thread_local! {
    static FREE: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn label() -> String {
    FREE.with_borrow_mut(Vec::pop).unwrap_or_default()
}

pub(crate) fn recycle(labels: [String; 3]) {
    // A cancelled request may be dropped while its executor is shutting down.
    let _ = FREE.try_with(|free| {
        let mut free = free.borrow_mut();
        for mut label in labels {
            if free.len() < SLOTS && (1..=MAX_CAPACITY).contains(&label.capacity()) {
                label.clear();
                free.push(label);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_never_cross_requests_and_storage_is_bounded() {
        std::thread::spawn(|| {
            let source = String::from("orders");
            let ptr = source.as_ptr();
            recycle([source, "x".repeat(MAX_CAPACITY + 1), String::new()]);
            let reused = label();
            assert_eq!(reused.as_ptr(), ptr);
            assert!(reused.is_empty());
            assert_eq!(label().capacity(), 0);
            for _ in 0..SLOTS {
                recycle(["r".into(), "service".into(), "example:80".into()]);
            }
            FREE.with_borrow(|v| assert_eq!(v.len(), SLOTS));
        })
        .join()
        .unwrap();
    }
}
