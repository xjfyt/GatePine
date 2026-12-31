//! Recycle storage for the three configuration labels on a completed HTTP
//! request. No names, snapshots, request bodies or peer buffers are shared.
//! Accommodate 64 in-flight requests without raising the 24 KiB capacity budget.
use std::cell::RefCell;

const SLOTS: usize = 64 * 3;
const BYTES: usize = 24 * 1024;
const MAX_CAPACITY: usize = 512;
thread_local! {
    static FREE: RefCell<(Vec<String>, usize)> = const { RefCell::new((Vec::new(),0)) };
}

pub(crate) fn label() -> String {
    FREE.with_borrow_mut(|(items, bytes)| {
        let item = items.pop().unwrap_or_default();
        *bytes -= item.capacity();
        item
    })
}

pub(crate) fn recycle(labels: [String; 3]) {
    // A cancelled request may be dropped while its executor is shutting down.
    let _ = FREE.try_with(|free| {
        let (free, bytes) = &mut *free.borrow_mut();
        for mut label in labels {
            if free.len() < SLOTS
                && (1..=MAX_CAPACITY).contains(&label.capacity())
                && *bytes + label.capacity() <= BYTES
            {
                *bytes += label.capacity();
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
            FREE.with_borrow(|v| assert_eq!(v.0.len(), SLOTS));
            for _ in 0..SLOTS {
                assert!(label().capacity() > 0);
            }
            for _ in 0..SLOTS {
                recycle(std::array::from_fn(|_| "x".repeat(MAX_CAPACITY)));
            }
            FREE.with_borrow(|(items, bytes)| {
                assert_eq!(*bytes, BYTES);
                assert_eq!(items.len(), BYTES / MAX_CAPACITY);
            });
        })
        .join()
        .unwrap();
    }
}
