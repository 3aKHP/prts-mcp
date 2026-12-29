//! JavaScript string/number semantics the oracle relies on.
//!
//! JS strings are UTF-16 code unit sequences; Rust strings are UTF-8. The
//! oracle's `compareIds` is a plain JS relational comparison (UTF-16 code
//! unit order — `data/sort.ts`), and its `slice()` cuts at code unit
//! boundaries, which can split surrogate pairs. These helpers keep those
//! semantics explicit instead of silently using Rust byte order.

use std::cmp::Ordering;

/// JavaScript `Number.MAX_SAFE_INTEGER` (`2^53 - 1`), matching Zod 4 `z.number().int()` safe-integer bounds.
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// ICU (en-US root) collation order for printable ASCII, derived by pairwise
/// probing the oracle's node — `String.prototype.localeCompare` with no
/// arguments. The stageEnemy count tie-break uses this order, which differs
/// from both codepoint order and `compareIds` (punctuation interleaves
/// before digits, letters are case-insensitive at primary strength with
/// lowercase first). Weights are table positions; non-ASCII characters map
/// past everything (an approximation for ids that never occur in the data).
const ICU_ASCII_ORDER: [u8; 95] = [
    b' ', b'_', b'-', b',', b';', b':', b'!', b'?', b'.', b'\'', b'"', b'(', b')', b'[', b']',
    b'{', b'}', b'@', b'*', b'/', b'\\', b'&', b'#', b'%', b'`', b'^', b'+', b'<', b'=', b'>',
    b'|', b'~', b'$', b'0', b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'a', b'A', b'b',
    b'B', b'c', b'C', b'd', b'D', b'e', b'E', b'f', b'F', b'g', b'G', b'h', b'H', b'i', b'I', b'j',
    b'J', b'k', b'K', b'l', b'L', b'm', b'M', b'n', b'N', b'o', b'O', b'p', b'P', b'q', b'Q', b'r',
    b'R', b's', b'S', b't', b'T', b'u', b'U', b'v', b'V', b'w', b'W', b'x', b'X', b'y', b'Y', b'z',
    b'Z',
];

fn icu_primary(c: char) -> u32 {
    if c.is_ascii() {
        // Controls (including \t\n) sort before printable ASCII, deterministically by codepoint.
        match ICU_ASCII_ORDER.iter().position(|&p| p as char == c) {
            Some(idx) => 128 + idx as u32,
            None => c as u32,
        }
    } else {
        1000 + c as u32
    }
}

fn icu_case_weight(c: char) -> u8 {
    if c.is_lowercase() {
        0
    } else if c.is_uppercase() {
        1
    } else {
        2
    }
}

/// `a.localeCompare(b)` under the oracle's default ICU collation for the
/// ASCII id strings the enemy tie-break sorts: primary pass over collation
/// weights (prefix rule: shorter first), then case level at the first
/// differing character (lowercase first).
pub fn locale_compare(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars();
    let mut ib = b.chars();
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => break Ordering::Equal,
            (None, Some(_)) => break Ordering::Less,
            (Some(_), None) => break Ordering::Greater,
            (Some(ca), Some(cb)) => {
                let (wa, wb) = (icu_primary(ca), icu_primary(cb));
                if wa != wb {
                    break wa.cmp(&wb);
                }
            }
        }
    }
    .then_with(|| {
        // Case level over equal-primary strings.
        for (ca, cb) in a.chars().zip(b.chars()) {
            if ca != cb {
                return icu_case_weight(ca).cmp(&icu_case_weight(cb));
            }
        }
        Ordering::Equal
    })
}

/// JS `<`/`>` relational comparison on UTF-16 code units (compareIds).
pub fn compare_ids(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars();
    let mut ib = b.chars();
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                let ua = ca as u32;
                let ub = cb as u32;
                // Encode to UTF-16 on the fly: a char outside the BMP becomes
                // a surrogate pair, and the first unit decides the order.
                let head_a = if ua > 0xFFFF {
                    (ua - 0x10000) / 0x400 + 0xD800
                } else {
                    ua
                };
                let head_b = if ub > 0xFFFF {
                    (ub - 0x10000) / 0x400 + 0xD800
                } else {
                    ub
                };
                if head_a != head_b {
                    return head_a.cmp(&head_b);
                }
                if ua <= 0xFFFF && ub <= 0xFFFF {
                    continue;
                }
                let tail_a = if ua > 0xFFFF {
                    (ua - 0x10000) % 0x400 + 0xDC00
                } else {
                    ua
                };
                let tail_b = if ub > 0xFFFF {
                    (ub - 0x10000) % 0x400 + 0xDC00
                } else {
                    ub
                };
                if tail_a != tail_b {
                    return tail_a.cmp(&tail_b);
                }
            }
        }
    }
}

/// JS `String.prototype.slice(start, end)` on UTF-16 code unit indices.
///
/// A cut inside a surrogate pair leaves a lone surrogate in JS; since Rust
/// strings cannot hold one, the orphan unit is replaced with U+FFFD — the
/// same character a UTF-8 round-trip of the JS string would show. The J1
/// boundary probe in reports/P1.md documents this input-set difference.
pub fn js_slice(s: &str, start: usize, end: usize) -> String {
    if start >= end {
        return String::new();
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    let start = start.min(units.len());
    let end = end.min(units.len());
    String::from_utf16_lossy(&units[start..end])
}

/// JS `Number.isInteger` semantics for a JSON number: integral f64 counts as
/// integer (JS cannot distinguish `1` from `1.0`).
pub fn json_number_is_integer(n: &serde_json::Number) -> bool {
    match n.as_i64() {
        Some(_) => true,
        None => n
            .as_f64()
            .is_some_and(|f| f.fract() == 0.0 && f.is_finite()),
    }
}

/// JS `Number.isFinite` + integral check returning the i64 value.
pub fn json_number_as_integer(n: &serde_json::Number) -> Option<i64> {
    n.as_i64().or_else(|| {
        let f = n.as_f64()?;
        if f.fract() == 0.0 && f.is_finite() && f >= -(2f64.powi(53)) && f <= 2f64.powi(53) {
            Some(f as i64)
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn locale_compare_matches_icu_probes() {
        // Each pair probed on the oracle's node (env-clean, en-US root).
        use Ordering::*;
        let probes: &[(&str, &str, Ordering)] = &[
            ("enemy_1002_nsabr", "enemy_1007_slime", Less),
            ("enemy_A", "enemy_a", Greater), // lowercase first — inverse of codepoint order
            ("enemy_a", "enemy_B", Less),    // case-insensitive primary
            ("enemy_1_a", "enemy_1a", Less),
            ("enemy-x", "enemy_x", Greater), // '_' < '-' — inverse of codepoint order
            ("enemy_2", "enemy_10", Greater),
            ("enemy_1007_slime", "enemy_1007_slime2", Less),
            ("enemy.z", "enemy_z", Greater),
            ("enemy_1", "enemy_1z", Less),
            ("ENEMY_x", "enemy_x", Greater),
            ("enemy_9", "enemy_a", Less),
            ("enemy__x", "enemy_1x", Less),   // '_' < digits
            ("enemy!x", "enemy_1x", Greater), // '!' > '_' but < digits
            ("enemy_Ab", "enemy_aB", Greater),
            ("enemy_ab", "enemy_Ab", Less),
        ];
        for (a, b, expect) in probes {
            assert_eq!(&locale_compare(a, b), expect, "localeCompare({a}, {b})");
        }
    }

    #[test]
    fn locale_compare_handles_ascii_control_characters_without_panicking() {
        assert_eq!(locale_compare("\x00", " "), Ordering::Less);
        assert_eq!(locale_compare("\t", " "), Ordering::Less);
        assert_eq!(locale_compare("\n", "a"), Ordering::Less);
        assert_eq!(locale_compare("\x1f", " "), Ordering::Less);
        assert_eq!(locale_compare("\x7f", " "), Ordering::Less);
        assert_eq!(locale_compare("\x00", "\x01"), Ordering::Less);
        assert_eq!(locale_compare("enemy\t1", "enemy 1"), Ordering::Less);
        assert_eq!(locale_compare("a\x7fb", "a\x7fb"), Ordering::Equal);
    }

    #[test]
    fn utf16_order_matches_js_examples() {
        // JS `<` puts uppercase before lowercase (S1 from the audit corpus).
        assert_eq!(compare_ids("AP_GAMEPLAY", "ap_item_1"), Ordering::Less);
        // '+' (0x2B) sorts before '.' (0x2E) — localeCompare would disagree (S2).
        assert_eq!(compare_ids("1+.png", "1.png"), Ordering::Less);
        // Prefix rule: shorter string first (S3, matches the golden order).
        assert_eq!(compare_ids("main_00-01", "main_00-01#f#"), Ordering::Less);
    }

    #[test]
    fn utf16_order_astral_boundary() {
        // U+10000 encodes to surrogates starting 0xD800; U+FFFD is a single
        // unit 0xFFFD > 0xD800, so the astral char sorts first in UTF-16 but
        // AFTER U+FFFD in UTF-8 byte order (0xEF ... > 0xF0 ...).
        let astral = "\u{10000}";
        let bmp = "\u{FFFD}";
        assert_eq!(compare_ids(astral, bmp), Ordering::Less);
        // Rust's own byte-order sort disagrees (0xEF… < 0xF0…), which is
        // exactly why compare_ids exists instead of str::cmp.
        let mut rust_sorted = vec![bmp.to_string(), astral.to_string()];
        rust_sorted.sort();
        assert_eq!(rust_sorted, vec![bmp.to_string(), astral.to_string()]);
    }

    #[test]
    fn js_slice_cuts_code_units() {
        let s = "ab米de";
        assert_eq!(js_slice(s, 0, 3), "ab米");
        assert_eq!(js_slice(s, 10, 20), "");
        // Splitting the surrogate pair of U+20BB7 yields U+FFFD + nothing valid.
        let pair = "\u{20BB7}x";
        assert_eq!(js_slice(pair, 0, 1), "\u{FFFD}");
        assert_eq!(js_slice(pair, 1, 2), "\u{FFFD}");
    }

    #[test]
    fn js_slice_preserves_complete_characters() {
        // Truncation on code-unit boundaries that do not split a surrogate
        // pair must preserve the exact characters (D-005 scope guard).
        let astral = "\u{20BB7}\u{20BB7}x";
        assert_eq!(js_slice(astral, 0, 2), "\u{20BB7}"); // one whole pair
        assert_eq!(js_slice(astral, 2, 4), "\u{20BB7}"); // second whole pair
        assert_eq!(js_slice(astral, 0, 5), "\u{20BB7}\u{20BB7}x"); // everything
        assert_eq!(js_slice(astral, 4, 5), "x"); // trailing BMP char
                                                 // BMP-heavy text truncates exactly.
        let bmp = "龙门近卫局";
        assert_eq!(js_slice(bmp, 0, 2), "龙门");
        assert_eq!(js_slice(bmp, 2, 5), "近卫局");
        // Mixed: cut just before and just after a pair.
        let mixed = "a\u{20BB7}b";
        assert_eq!(js_slice(mixed, 0, 1), "a");
        assert_eq!(js_slice(mixed, 0, 3), "a\u{20BB7}");
        assert_eq!(js_slice(mixed, 1, 4), "\u{20BB7}b");
    }

    #[test]
    fn integral_floats_are_integers() {
        let one_point_zero: serde_json::Number =
            serde_json::from_str::<serde_json::Number>("1.0").unwrap();
        assert!(json_number_is_integer(&one_point_zero));
        assert_eq!(json_number_as_integer(&one_point_zero), Some(1));
        let one_point_five: serde_json::Number =
            serde_json::from_str::<serde_json::Number>("1.5").unwrap();
        assert!(!json_number_is_integer(&one_point_five));
        assert_eq!(json_number_as_integer(&one_point_five), None);
    }
}
