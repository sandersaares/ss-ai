pub fn add_positive(left: u32, right: u32) -> Option<u32> {
    left.checked_add(right)
}

pub fn midpoint(left: u32, right: u32) -> u32 {
    left / 2 + right / 2 + (left % 2 + right % 2) / 2
}
