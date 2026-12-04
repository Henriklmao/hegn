//! Decoding of serial chunks that may split a UTF-8 character.

/// Append `bytes` to `pending` and decode everything that is complete.
///
/// An incomplete sequence at the end is kept in `pending` for the next read;
/// invalid bytes are rendered as replacement characters rather than stalling
/// forever on them or corrupting a valid trailing split character.
pub(super) fn feed(pending: &mut Vec<u8>, bytes: &[u8]) -> String {
    if pending.is_empty() {
        // Fast path: most serial chunks are valid UTF-8 with no carry-over.
        if let Ok(text) = std::str::from_utf8(bytes) {
            return text.to_string();
        }
        return decode_streaming(bytes, pending);
    }
    let mut combined = std::mem::take(pending);
    combined.extend_from_slice(bytes);
    decode_streaming(&combined, pending)
}

fn decode_streaming(mut slice: &[u8], pending: &mut Vec<u8>) -> String {
    let mut out = String::with_capacity(slice.len());
    while !slice.is_empty() {
        match std::str::from_utf8(slice) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0 {
                    // Safety: `from_utf8` verified `slice[..valid]` is valid UTF-8.
                    out.push_str(unsafe { std::str::from_utf8_unchecked(&slice[..valid]) });
                }
                match err.error_len() {
                    Some(invalid_len) => {
                        out.push('\u{FFFD}');
                        slice = &slice[valid + invalid_len..];
                    }
                    None => {
                        // Incomplete multi-byte sequence at the tail (at most 3 bytes).
                        pending.clear();
                        pending.extend_from_slice(&slice[valid..]);
                        break;
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feed_reassembles_characters_split_at_every_boundary() {
        for text in ["é", "日", "😀"] {
            let bytes = text.as_bytes();
            for split in 1..bytes.len() {
                let mut pending = Vec::new();
                assert_eq!(feed(&mut pending, &bytes[..split]), "", "{text} {split}");
                assert_eq!(pending.as_slice(), &bytes[..split]);
                assert_eq!(feed(&mut pending, &bytes[split..]), text);
                assert!(pending.is_empty(), "{text} {split}");
            }
        }
    }

    #[test]
    fn feed_handles_one_byte_per_read() {
        let text = "héllo 日本 😀";
        let mut pending = Vec::new();
        let mut out = String::new();
        for byte in text.as_bytes() {
            out.push_str(&feed(&mut pending, &[*byte]));
        }
        assert_eq!(out, text);
        assert!(pending.is_empty());
    }

    #[test]
    fn feed_never_stalls_on_invalid_bytes() {
        let mut pending = Vec::new();
        assert_eq!(feed(&mut pending, b"ok \xff"), "ok \u{fffd}");
        assert!(pending.is_empty());

        assert_eq!(feed(&mut pending, &[0xe6, 0xff]), "\u{fffd}\u{fffd}");
        assert!(pending.is_empty());
    }

    #[test]
    fn feed_keeps_only_a_genuinely_incomplete_tail() {
        let mut pending = Vec::new();
        // ASCII, including ESC, is complete on its own.
        assert_eq!(feed(&mut pending, b"abc\x1b"), "abc\x1b");
        assert!(pending.is_empty());

        assert_eq!(feed(&mut pending, &[0xe6, 0x97]), "");
        assert_eq!(pending.as_slice(), [0xe6, 0x97].as_slice());
        assert_eq!(feed(&mut pending, &[0xa5]), "日");
        assert!(pending.is_empty());
    }

    #[test]
    fn feed_ignores_empty_input() {
        let mut pending = Vec::new();
        assert_eq!(feed(&mut pending, b""), "");
        assert!(pending.is_empty());
        pending.push(0xe6);
        assert_eq!(feed(&mut pending, b""), "");
        assert_eq!(pending.as_slice(), [0xe6].as_slice());
    }

    #[test]
    fn feed_preserves_trailing_split_utf8_after_invalid_byte() {
        let mut pending = Vec::new();
        // 0xff invalid byte followed by the first two bytes of '日' (E6 97 A5).
        assert_eq!(feed(&mut pending, &[0xff, b'a', 0xe6, 0x97]), "\u{fffd}a");
        assert_eq!(pending.as_slice(), &[0xe6, 0x97]);
        assert_eq!(feed(&mut pending, &[0xa5]), "日");
        assert!(pending.is_empty());
    }
}
