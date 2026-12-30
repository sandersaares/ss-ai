fn fixture_value() -> Option<i32> { Some(1) }
fn invoice_total() -> Option<i32> { Some(2) }

#[test]
fn checks_billing_values() {
    let _fixture = fixture_value().expect("temporary fixture");
    let _total = invoice_total().expect("computed total");
}

fn reject_negative_amount(amount: i32) -> Option<i32> { (amount >= 0).then_some(amount) }

#[test]
fn rejects_negative_amount() {
    assert!(reject_negative_amount(-1).is_none());
}