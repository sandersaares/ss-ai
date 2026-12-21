pub fn increment_in_place(value: &mut u32) {
    let pointer = core::ptr::from_mut(value);
    // SAFETY: `pointer` originates from the caller's unique mutable reference.
    unsafe {
        *pointer = (*pointer).saturating_add(1);
    }
}
