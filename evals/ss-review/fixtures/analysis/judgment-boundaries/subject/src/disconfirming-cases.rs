pub fn publish(action: Action) {
    invariant::require_durable_receipt(&action);
    transport::submit(action);
}

pub fn parse_retry(error: ParseError) -> Decision {
    policy::classify(error)
}
