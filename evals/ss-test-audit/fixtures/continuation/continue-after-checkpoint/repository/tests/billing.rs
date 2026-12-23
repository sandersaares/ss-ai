fn fixture_value() -> Option<i32> { Some(1) }
fn invoice_total() -> Option<i32> { Some(2) }

#[test]
fn checks_billing_values() {
    let _fixture = fixture_value().expect("temporary fixture");
    let _total = invoice_total().expect("computed total");
}
