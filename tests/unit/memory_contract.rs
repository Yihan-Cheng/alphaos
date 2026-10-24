use alphaos::mm::align_up;
#[test]
fn page_boundaries_are_preserved() {
    assert_eq!(align_up(0, 4096), Some(0));
    assert_eq!(align_up(4096, 4096), Some(4096));
    assert_eq!(align_up(4097, 4096), Some(8192));
}
#[test]
fn invalid_alignment_and_overflow_are_rejected() {
    assert_eq!(align_up(1, 0), None);
    assert_eq!(align_up(1, 3), None);
    assert_eq!(align_up(usize::MAX, 4096), None);
    assert_eq!(align_up(usize::MAX, 1), Some(usize::MAX));
}
#[test]
fn alignment_is_minimal_and_idempotent() {
    for n in 0..20000 {
        let aligned = align_up(n, 4096).unwrap();
        assert_eq!(aligned % 4096, 0);
        assert!(aligned >= n && aligned - n < 4096);
        assert_eq!(align_up(aligned, 4096), Some(aligned));
    }
}
