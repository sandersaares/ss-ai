pub fn require_durable_receipt(action: &Action) {
    assert!(action.durable_receipt_required());
}

pub fn classify_retry(error: ParseError) -> Decision {
    if error.is_parse_error() {
        Decision::Retry
    } else {
        Decision::Terminal
    }
}
