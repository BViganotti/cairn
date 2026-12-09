//! Page compaction preserves identity, links, tags, and checksums.

use cairn_pager::page::{Page, PAGE_HEAP, PAGE_SIZE};

#[test]
fn compaction_preserves_header_identity_and_links() {
    let mut page = Page::new(42, PAGE_HEAP);
    page.set_lsn(1234);
    page.set_table_tag(7);
    page.set_next_page(99);
    for i in 0..20u32 {
        page.insert_record(&i.to_le_bytes()).unwrap();
    }
    for slot in (0..20).step_by(2) {
        page.delete_record(slot).unwrap();
    }
    page.compact().unwrap();
    assert_eq!(page.id(), 42);
    assert_eq!(page.lsn(), 1234);
    assert_eq!(page.table_tag(), 7);
    assert_eq!(page.next_page(), 99);
    assert_eq!(page.live_count(), 10);
    let sealed = page.copy_sealed();
    assert_eq!(sealed.len(), PAGE_SIZE);
    let reloaded = Page::from_bytes(&sealed).unwrap();
    assert_eq!(reloaded.table_tag(), 7);
    assert_eq!(reloaded.next_page(), 99);
    assert_eq!(reloaded.live_count(), 10);
    assert!(reloaded.hex_preview(64).contains("0000"));
}

#[test]
fn free_space_reports_before_and_after_records() {
    let mut page = Page::new(1, PAGE_HEAP);
    let initial = page.free_space();
    page.insert_record(&[1u8; 100]).unwrap();
    assert!(page.free_space() <= initial.saturating_sub(100));
    page.delete_record(0).unwrap();
    let after_delete = page.free_space();
    page.compact().unwrap();
    assert!(page.free_space() >= after_delete);
}
