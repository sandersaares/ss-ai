#[test]
fn events_can_run_a_test_future() {
    assert_eq!(futures::executor::block_on(async { 7 }), 7);
}
