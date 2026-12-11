/// Builds a report from `input` after validating its version and checksum.
/// Returns `Error::InvalidInput` when either validation fails.
pub fn build(input: &[u8]) -> Result<Report, Error>;
