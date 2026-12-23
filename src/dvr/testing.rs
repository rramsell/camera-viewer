//! Repeatable random input for the parsers' property tests.

pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() >> 1).unwrap_or(0) % n
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| (self.next() >> 24) as u8).collect()
    }

    /// `data` with a few bytes changed, and sometimes cut short.
    pub fn damaged(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = data.to_vec();
        for _ in 0..=self.below(4) {
            let at = self.below(out.len());
            out[at] = match self.below(3) {
                0 => 0xFF,
                1 => 0,
                _ => (self.next() >> 24) as u8,
            };
        }
        if self.below(4) == 0 {
            out.truncate(self.below(out.len()));
        }
        out
    }

    /// Calls `f` with `data` in pieces of random size, as TCP may deliver it.
    pub fn in_pieces(&mut self, data: &[u8], mut f: impl FnMut(&[u8])) {
        let mut rest = data;
        while !rest.is_empty() {
            let n = 1 + self.below(rest.len().min(5000));
            f(&rest[..n]);
            rest = &rest[n..];
        }
    }
}
