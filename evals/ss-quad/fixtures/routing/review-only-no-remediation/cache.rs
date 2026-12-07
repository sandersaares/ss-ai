fn evict_oldest(ages: &[u64], capacity: usize) -> usize {
    ages.iter().filter(|age| **age < capacity as u64).count()
}
