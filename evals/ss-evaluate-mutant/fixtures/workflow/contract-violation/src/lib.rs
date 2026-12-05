/// Removes every occurrence of `value` while preserving all retained values.
pub fn remove_all(values: Vec<u32>, value: u32) -> Vec<u32> {
    let mut values = values;
    let mut index = 0;

    while index < values.len() {
        if values[index] == value {
            values.remove(index);
        } else {
            index += 1;
        }
    }

    values
}
