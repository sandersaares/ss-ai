use serialization_contract::{emit, parse};

#[test]
fn round_trip() {
    let values = [0, 1, 2, 3];
    assert_eq!(parse(&emit(&values)), values);
}

#[test]
fn exact_spelling() {
    let values = [0, 1, 2, 3];
    assert_eq!(emit(&values), "0-3");
}

#[test]
fn compound_round_trip_and_spelling() {
    let values = [0, 1, 2, 3];
    assert!(parse(&emit(&values)) == values && emit(&values) == "0-3");
}
