/// Returns the requested value without changing it.
pub fn identity(value: u32) -> u32 {
    value + 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_the_requested_value() {
        assert_eq!(identity(0), 0);
        assert_eq!(identity(17), 17);
        assert_eq!(identity(u32::MAX), u32::MAX);
    }
}
