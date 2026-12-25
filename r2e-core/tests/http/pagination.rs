use r2e_core::web::pagination::{Page, Pageable};

#[test]
fn calculates_page_metadata() {
    let pageable = Pageable {
        page: 2,
        size: 20,
        sort: None,
    };
    let page = Page::new(vec![1, 2], &pageable, 41);
    assert_eq!(pageable.offset(), 40);
    assert_eq!(page.total_pages, 3);
}

#[test]
fn zero_size_has_no_pages() {
    let pageable = Pageable {
        page: 0,
        size: 0,
        sort: None,
    };
    let page = Page::<()>::new(Vec::new(), &pageable, 10);
    assert_eq!(page.total_pages, 0);
}
