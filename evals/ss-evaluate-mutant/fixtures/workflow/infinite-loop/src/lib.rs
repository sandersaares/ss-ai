/// Reports whether `input` contains no zero bytes.
pub fn validate(input: &[u8]) -> bool {
    let mut cursor = 0;

    while cursor < input.len() {
        if input[cursor] == 0 {
            return false;
        }

        cursor += 1;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_consumes_input() {
        assert!(validate(&[1, 2, 3]));
        assert!(!validate(&[1, 0, 3]));
    }
}
