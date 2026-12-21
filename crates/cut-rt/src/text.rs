//! **What the string primitives mean**, on bytes: one definition for every
//! engine to agree with, whatever it keeps a string in.
//!
//! Offsets count bytes, as `Std.String` does. A string is UTF-8 whatever is
//! done to it, so a slice through the middle of a character comes out with
//! U+FFFD in place of the bytes it cut -- the same rule `bytesToString`
//! follows.

/// Bytes `from` up to `to` of `bytes`, both clamped to it.
pub fn slice(bytes: &[u8], from: i64, to: i64) -> String {
    let (lo, hi) = clamp(bytes.len(), from, to);
    String::from_utf8_lossy(&bytes[lo..hi]).into_owned()
}

/// `from..to` clamped to a string of `len` bytes, never backwards.
pub fn clamp(len: usize, from: i64, to: i64) -> (usize, usize) {
    let n = len as i64;
    let lo = from.clamp(0, n);
    let hi = to.clamp(lo, n);
    (lo as usize, hi as usize)
}

/// -1, 0 or 1 as `a` sorts before, with or after `b`, byte by byte.
pub fn compare(a: &[u8], b: &[u8]) -> i64 {
    match a.cmp(b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// Where `needle` first occurs in `hay` at or after byte `from`, or -1. An
/// empty needle is found wherever the search starts, up to the end.
pub fn index_of(hay: &[u8], needle: &[u8], from: i64) -> i64 {
    let start = from.max(0) as usize;
    if start > hay.len() {
        return -1;
    }
    if needle.is_empty() {
        return start as i64;
    }
    hay[start..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map_or(-1, |i| (start + i) as i64)
}

/// `hay` cut at every occurrence of `sep`, each piece borrowed from it: one
/// more piece than there are separators, so adjacent separators leave an
/// empty piece between them and one at either end leaves one there. An empty
/// `sep` leaves `hay` whole, since cutting on nothing has no useful answer.
///
/// A match of UTF-8 in UTF-8 starts and ends on a character's boundary, so
/// every piece of a string is itself whole UTF-8.
pub fn split<'a>(hay: &'a [u8], sep: &[u8]) -> Vec<&'a [u8]> {
    if sep.is_empty() {
        return vec![hay];
    }
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    // A one-byte separator -- a space, a comma, a newline -- is nearly every
    // split there is, and wants no window.
    if let [b] = *sep {
        while let Some(k) = hay[i..].iter().position(|c| *c == b) {
            out.push(&hay[start..i + k]);
            i += k + 1;
            start = i;
        }
    } else {
        while i + sep.len() <= hay.len() {
            if hay[i..].starts_with(sep) {
                out.push(&hay[start..i]);
                i += sep.len();
                start = i;
            } else {
                i += 1;
            }
        }
    }
    out.push(&hay[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slicing_clamps_and_keeps_utf8() {
        assert_eq!(slice(b"hello", 1, 3), "el");
        assert_eq!(slice(b"hi", -4, 99), "hi");
        assert_eq!(slice(b"hi", 5, 9), "");
        assert_eq!(slice(b"hi", 2, 1), "");
        assert_eq!(slice("é".as_bytes(), 0, 1), "\u{FFFD}");
    }

    #[test]
    fn searching_counts_bytes_from_where_it_starts() {
        assert_eq!(index_of(b"hello", b"l", 0), 2);
        assert_eq!(index_of(b"hello", b"l", 3), 3);
        assert_eq!(index_of(b"hello", b"l", 4), -1);
        assert_eq!(index_of(b"hello", b"", 2), 2);
        assert_eq!(index_of(b"hello", b"", 9), -1);
        assert_eq!(index_of(b"hi", b"hello", 0), -1);
    }

    #[test]
    fn splitting_leaves_every_piece_between_separators() {
        let cut = |h: &str, s: &str| -> Vec<String> {
            split(h.as_bytes(), s.as_bytes())
                .into_iter()
                .map(|p| String::from_utf8(p.to_vec()).unwrap())
                .collect()
        };
        assert_eq!(cut("a,b,c", ","), ["a", "b", "c"]);
        assert_eq!(cut("a,,b", ","), ["a", "", "b"]);
        assert_eq!(cut(",a,", ","), ["", "a", ""]);
        assert_eq!(cut("a", ","), ["a"]);
        assert_eq!(cut("", ","), [""]);
        assert_eq!(cut("abc", ""), ["abc"]);
        assert_eq!(cut("a::b:::c", "::"), ["a", "b", ":c"]);
        assert_eq!(cut("aaaa", "aa"), ["", "", ""]);
        assert_eq!(cut("é—é", "—"), ["é", "é"]);
    }
}
