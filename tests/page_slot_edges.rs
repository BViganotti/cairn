//! Slotted page boundary behavior: deleted slots, invalid handles, full pages.

use cairn_pager::page::{Page, PAGE_HEAP};

#[test]
fn deleted_and_invalid_slots_are_handled() {
    let mut p = Page::new(1, PAGE_HEAP);
    assert!(p.get_record(0).is_none());
    assert!(p.delete_record(0).is_err());
    assert!(p.update_record(0, b"x").is_err());
    let s = p.insert_record(b"abc").unwrap();
    p.delete_record(s).unwrap();
    assert!(p.get_record(s).is_none());
    assert!(p.update_record(s, b"x").is_err());
    p.insert_record(b"def").unwrap();
    assert_eq!(p.live_count(), 1);
}

#[test]
fn empty_record_and_fill_limits() {
    let mut p = Page::new(2, PAGE_HEAP);
    assert!(p.insert_record(b"").is_err());
    let big = vec![7u8; 5000];
    assert!(p.insert_record(&big).is_err());
    let mut count = 0;
    while p.insert_record(&[0u8; 64]).is_ok() {
        count += 1;
        assert!(count < 1000);
    }
    assert!(count > 10);
    assert_eq!(p.live_count(), count);
}
