//! Free-space map behavior: best-fit selection, updates, migration, forgetting.

use cairn_pager::fsm::FreeSpaceMap;

#[test]
fn best_fit_and_forget() {
    let mut fsm = FreeSpaceMap::new();
    fsm.note(1, 10, 100);
    fsm.note(2, 10, 900);
    fsm.note(3, 10, 300);
    assert_eq!(fsm.find(10, 200), Some(2));
    assert_eq!(fsm.find(10, 800), Some(2));
    assert_eq!(fsm.find(10, 901), None);
    assert_eq!(fsm.find(11, 1), None);
    fsm.note(2, 10, 50);
    assert_eq!(fsm.find(10, 200), Some(3));
    fsm.forget(3);
    assert_eq!(fsm.find(10, 200), None);
    assert_eq!(fsm.total_free(), 150);
}

#[test]
fn moving_a_page_between_tables_keeps_the_index_consistent() {
    let mut fsm = FreeSpaceMap::new();
    fsm.note(5, 1, 400);
    fsm.note(5, 2, 50);
    assert_eq!(fsm.find(1, 100), None);
    assert_eq!(fsm.find(2, 20), Some(5));
    assert_eq!(fsm.table_pages(1), Vec::<u64>::new());
    assert_eq!(fsm.table_pages(2), vec![5]);
}
