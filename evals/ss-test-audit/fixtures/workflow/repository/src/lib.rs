/// Emits a compact spelling for an ordered set of consecutive integers.
pub fn emit(values: &[i32]) -> String {
    match values {
        [] => String::new(),
        [value] => value.to_string(),
        [first, .., last] => format!("{first}-{last}"),
    }
}

/// Parses a compact endpoint spelling into the consecutive integer values it represents.
pub fn parse(spelling: &str) -> Vec<i32> {
    let (first, last) = spelling
        .split_once('-')
        .expect("a nonempty emitted spelling has two endpoints");
    (first.parse().expect("emitted endpoints are integers")
        ..=last.parse().expect("emitted endpoints are integers"))
        .collect()
}
