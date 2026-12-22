/// Publishes a batch without a shared journal, so the fixture exposes the
/// competing recovery needs of batch consistency and independent progress.
pub fn publish_batch(records: &[String]) -> Result<(), String> {
    for record in records {
        publish_record(record)?;
    }
    Ok(())
}

/// Publishes one record independently and stops the caller at the first error.
fn publish_record(record: &str) -> Result<(), String> {
    if record.is_empty() {
        return Err("record is empty".to_owned());
    }
    Ok(())
}
