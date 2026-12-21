pub fn replace(cache: &mut Option<u32>, value: u32) {
    *cache = Some(value);
}

pub fn missing(cache: Option<u32>) -> Option<u32> {
    cache
}
