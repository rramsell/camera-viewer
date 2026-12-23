//! The keyless bit permutation the DVR applies to messages. It hides nothing.

use std::sync::OnceLock;

/// Length of the scrambled part of every message header.
const HEADER: usize = 14;

/// Where each output bit of a scrambled `len`-byte buffer comes from: every third
/// surviving bit position in a circle, counting from position 2.
///
/// Works a lap at a time, so it is linear; removing positions singly is quadratic.
fn order(len: usize) -> Vec<u32> {
    let bits = u32::try_from(len * 8).expect("callers bound the length");
    let mut circle: Vec<u32> = (2..bits).chain(0..2).collect();
    let mut removed = Vec::with_capacity(circle.len());
    while circle.len() > 2 {
        let (threes, rest) = circle.as_chunks::<3>();
        let mut next = Vec::with_capacity(circle.len() - circle.len() / 3);
        // The next lap's count carries on from the positions left over in this one.
        next.extend_from_slice(rest);
        for three in threes {
            next.extend_from_slice(&three[..2]);
            removed.push(three[2]);
        }
        circle = next;
    }
    removed.extend(circle);
    removed
}

fn with_order<T>(len: usize, f: impl FnOnce(&[u32]) -> T) -> T {
    static HEADER_ORDER: OnceLock<Vec<u32>> = OnceLock::new();
    if len == HEADER {
        f(HEADER_ORDER.get_or_init(|| order(HEADER)))
    } else {
        f(&order(len))
    }
}

fn bit(data: &[u8], at: usize) -> u8 {
    data[at / 8] >> (7 - at % 8) & 1
}

pub fn scramble(data: &[u8]) -> Vec<u8> {
    if data.len() < 2 {
        return data.to_vec();
    }
    let mut out = vec![0; data.len()];
    with_order(data.len(), |order| {
        for (to, &from) in order.iter().enumerate() {
            out[to / 8] |= bit(data, from as usize) << (7 - to % 8);
        }
    });
    out
}

pub fn unscramble(data: &[u8]) -> Vec<u8> {
    if data.len() < 2 {
        return data.to_vec();
    }
    let mut out = vec![0; data.len()];
    with_order(data.len(), |order| {
        for (from, &to) in order.iter().enumerate() {
            let to = to as usize;
            out[to / 8] |= bit(data, from) << (7 - to % 8);
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::hex;
    use crate::dvr::testing::Random;

    fn counting(n: u8) -> Vec<u8> {
        (1..=n).collect()
    }

    #[test]
    fn order_for_two_bytes() {
        assert_eq!(
            order(2),
            [4, 7, 10, 13, 0, 3, 8, 12, 1, 6, 14, 5, 15, 11, 2, 9]
        );
    }

    #[test]
    fn short_vectors() {
        for (n, want) in [
            (2, "4020"),
            (3, "422800"),
            (14, "42124080d0048940087048e11019"),
            (24, "42124080d20654142852214c0c020038840324cf84260238"),
        ] {
            assert_eq!(hex(&scramble(&counting(n))), want, "{n} bytes");
        }
    }

    #[test]
    fn long_vectors() {
        for (n, want) in [
            (
                80,
                "879b3ec67011f7462082c54cc13e0274cf61e0552383ac25547ca4b9736500cb",
            ),
            (
                136,
                "cd981c841bf265d7a275377a5b7104d3aa67c141919903af2e88861086a70284",
            ),
            (
                1000,
                "e368961742df85649ccca391c30ad2192df4ab23f294e7efb1093eec9ed15942",
            ),
        ] {
            let input: Vec<u8> = (0..n).map(|i| (i * 7 % 256) as u8).collect();
            let digest = ring::digest::digest(&ring::digest::SHA256, &scramble(&input));
            assert_eq!(hex(digest.as_ref()), want, "{n} bytes");
        }
    }

    #[test]
    fn round_trips_at_every_length() {
        let mut random = Random::new(1);
        for len in (0..300).chain([4096, 65_537]) {
            let data = random.bytes(len);
            assert_eq!(unscramble(&scramble(&data)), data, "{len} bytes");
            assert_eq!(scramble(&unscramble(&data)), data, "{len} bytes");
        }
    }

    #[test]
    fn matches_removing_positions_singly() {
        for len in 2..40 {
            let mut circle: Vec<u32> = (0..len * 8).collect();
            let (mut at, mut want) = (2, Vec::new());
            while !circle.is_empty() {
                at = (at + 2) % circle.len();
                want.push(circle.remove(at));
            }
            assert_eq!(order(len as usize), want, "{len} bytes");
        }
    }
}
