//! Programs are picked out by a hash of the first bytes of their names in the container, so the
//! source holds no program name as text. Polynomial rolling hash (Rabin-Karp) over wrapping u64:
//! one pass over the container per name. Only hash equality is tested, so a window that is not the
//! name matches with odds about 2^-64 (non-adversarial data).

const BASE: u64 = 0x9e37_79b9_7f4a_7c15; // odd

/// One byte's term; +1 so that zero bytes still count.
const fn term(b: u8) -> u64 {
    b as u64 + 1
}

/// Polynomial hash of `bytes`: sum of term(b[i]) * BASE^(len-1-i), wrapping.
pub const fn poly(bytes: &[u8]) -> u64 {
    let mut h = 0u64;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_mul(BASE).wrapping_add(term(bytes[i]));
        i += 1;
    }
    h
}

/// A run of `len` bytes, by its hash: found where any window of that length hashes the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Name {
    pub len: usize,
    pub hash: u64,
}

impl Name {
    /// The name of `bytes` (for tests and tools; the code's own names are written as hex).
    pub const fn of(bytes: &[u8]) -> Self {
        Self { len: bytes.len(), hash: poly(bytes) }
    }

    /// The offsets in `haystack` where the name starts. An empty name is nowhere.
    pub fn at(self, haystack: &[u8]) -> impl Iterator<Item = usize> + '_ {
        let n = self.len;
        let mut lead = 1u64; // BASE^(n-1), the weight of the byte leaving the window
        for _ in 1..n {
            lead = lead.wrapping_mul(BASE);
        }
        let mut roll = 0u64;
        let end = if n == 0 { 0 } else { haystack.len() };
        (0..end).filter_map(move |e| {
            if e >= n {
                roll = roll.wrapping_sub(term(haystack[e - n]).wrapping_mul(lead));
            }
            roll = roll.wrapping_mul(BASE).wrapping_add(term(haystack[e]));
            (e + 1 >= n && roll == self.hash).then(|| e + 1 - n)
        })
    }

    /// Whether `haystack` holds the name.
    pub fn is_in(self, haystack: &[u8]) -> bool {
        self.at(haystack).next().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive(n: &[u8], hay: &[u8]) -> Vec<usize> {
        if n.is_empty() {
            return vec![];
        }
        hay.windows(n.len()).enumerate().filter(|(_, w)| *w == n).map(|(i, _)| i).collect()
    }

    #[test]
    fn a_name_is_found_by_its_hash_wherever_it_starts() {
        assert_eq!(poly(b""), 0);
        assert_eq!(poly(b"a"), 98);
        let n = Name::of(b"lorem_ipsum");
        assert_eq!(n, Name { len: 11, hash: poly(b"lorem_ipsum") });
        assert!(n.is_in(b"lorem_ipsum"));
        assert!(n.is_in(b"..\0lorem_ipsum_1a2b3c4d.."));
        assert_eq!(n.at(b"lorem_ipsum lorem_ipsum").collect::<Vec<_>>(), [0, 12]);
        assert!(!n.is_in(b"lorem_ipsu"));
        assert!(!n.is_in(b"lorem_ipsun"));
        assert!(!n.is_in(b""));
    }

    #[test]
    fn edge_cases() {
        assert!(!Name::of(b"").is_in(b"abc"));
        assert!(!Name::of(b"").is_in(b""));
        assert!(!Name::of(b"abcd").is_in(b"abc"));
        assert_eq!(Name::of(b"c").at(b"abc").collect::<Vec<_>>(), [2]);
        assert_eq!(Name::of(b"bc").at(b"abc").collect::<Vec<_>>(), [1]);
        assert_eq!(Name::of(b"abc").at(b"abc").collect::<Vec<_>>(), [0]);
        assert_eq!(Name::of(b"aa").at(b"aaaa").collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(Name::of(b"\0\0").at(b"\0\0\0").collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn same_answers_as_a_naive_scan_on_random_data() {
        let mut x = 0x1234_5678_9abc_def1u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for round in 0..300 {
            let alphabet = 2 + round % 5; // small alphabet: many real matches
            let hay: Vec<u8> = (0..(next() % 400) as usize).map(|_| (next() % alphabet) as u8).collect();
            let len = 1 + (next() % 8) as usize;
            let needle: Vec<u8> = if hay.len() >= len && round % 2 == 0 {
                let s = (next() as usize) % (hay.len() - len + 1);
                hay[s..s + len].to_vec()
            } else {
                (0..len).map(|_| (next() % alphabet) as u8).collect()
            };
            let got: Vec<usize> = Name::of(&needle).at(&hay).collect();
            assert_eq!(got, naive(&needle, &hay), "round {round}");
        }
    }
}
