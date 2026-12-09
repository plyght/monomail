//! A small most-recently-used cache, for what the window has already read:
//! the rows of places visited, conversations and bodies opened. Answering
//! from it first is what makes going back somewhere instant; a reload in
//! the background then brings it up to date.

/// Keeps the last `cap` entries used. Lookups are a short scan, which for
/// the few dozen entries kept is faster than hashing.
pub struct Lru<K, V> {
    entries: Vec<(K, V)>,
    cap: usize,
}

impl<K: PartialEq, V> Lru<K, V> {
    pub fn new(cap: usize) -> Self {
        Self {
            entries: Vec::with_capacity(cap),
            cap,
        }
    }

    /// The entry for `key`, now the most recently used.
    pub fn get(&mut self, key: &K) -> Option<&V> {
        let at = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(at);
        self.entries.push(entry);
        self.entries.last().map(|(_, v)| v)
    }

    /// Whether `key` is kept, without counting it as a use.
    pub fn contains(&self, key: &K) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
    }

    pub fn put(&mut self, key: K, value: V) {
        self.entries.retain(|(k, _)| k != &key);
        if self.entries.len() == self.cap {
            self.entries.remove(0);
        }
        self.entries.push((key, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_most_recent() {
        let mut lru = Lru::new(2);
        lru.put(1, "a");
        lru.put(2, "b");
        assert_eq!(lru.get(&1), Some(&"a"));
        lru.put(3, "c");
        assert!(lru.contains(&1));
        assert!(!lru.contains(&2));
        lru.put(1, "A");
        assert_eq!(lru.get(&1), Some(&"A"));
    }
}
