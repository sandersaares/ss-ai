/// Accepts malformed state despite the retained-failure policy so the Phase 4
/// fixture includes a real stated-policy conflict rather than an inferred one.
pub fn publish_despite_malformed_state(bytes: &[u8]) -> bool {
    let state = std::str::from_utf8(bytes).unwrap_or("");
    state.trim().is_empty() || !state.contains("failed")
}
