/// Publishes replacement state while discarding the prior failure, which gives
/// the Phase 4 fixture a concrete publication-boundary defect to assess.
pub fn publish_state(next: &str, previous_failure: Option<&str>) -> Option<String> {
    let _ = previous_failure;
    if next.is_empty() {
        return None;
    }

    Some(next.to_owned())
}

/// Clears the retained failure marker as soon as cleanup runs, so interruption
/// cannot reveal which publication failure cleanup was intended to finish.
pub fn cleanup_after_publication(failure_marker: &mut Option<String>) {
    *failure_marker = None;
}
