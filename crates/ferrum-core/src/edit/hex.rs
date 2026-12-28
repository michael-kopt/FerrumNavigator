//! What a row of the hex view shows, and bytes written as digits.

/// Bytes in a row.
pub const ROW: u64 = 16;
/// Characters that the digits of a full row take.
pub const WIDTH: usize = column(ROW as usize - 1) + 2;

/// Where the digits of the byte with this index start: a space follows each,
/// and a second one the eighth.
pub const fn column(index: usize) -> usize {
    index * 3 + index / 8
}

/// The byte whose digits, or the gap after them, are at this column.
pub fn index(at: usize) -> usize {
    (1..ROW as usize)
        .take_while(|&i| column(i) <= at)
        .last()
        .unwrap_or(0)
}

/// Digits that every offset in a file of this length fits in; at least 8.
pub fn offset_digits(len: u64) -> usize {
    let digits = (u64::BITS - len.leading_zeros()).div_ceil(4) as usize;
    digits.max(8)
}

/// The byte as a character, where ASCII has one that can be seen.
pub fn character(byte: u8) -> char {
    match byte {
        0x20..=0x7E => char::from(byte),
        _ => '.',
    }
}

/// Bytes as pairs of digits with a space between them.
pub fn digits(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for &byte in bytes {
        if !out.is_empty() {
            out.push(' ');
        }
        for digit in [byte >> 4, byte & 15] {
            out.push(char::from(b"0123456789ABCDEF"[usize::from(digit)]));
        }
    }
    out
}

/// One byte of a pattern: the bits that count, and what they are.
pub type Want = (u8, u8);

/// Reads `48 8B ?? 0?`, also as `488B` or `0x48, 0x8B`. A `?` stands for any
/// digit.
pub fn pattern(text: &str) -> Result<Vec<Want>, String> {
    let digit = |c: u8| match c {
        b'?' => Some((0, 0)),
        _ => char::from(c)
            .to_digit(16)
            .map(|digit| (0xF_u8, digit as u8)),
    };
    let mut out = Vec::new();
    let words = text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'));
    for word in words.filter(|word| !word.is_empty()) {
        let digits = word.strip_prefix("0x").or(word.strip_prefix("0X"));
        let pairs = digits.unwrap_or(word).as_bytes().chunks(2);
        for pair in pairs {
            let both = digit(pair[0]).zip(pair.get(1).copied().and_then(digit));
            let Some((high, low)) = both else {
                return Err(format!("“{word}” is no byte; write 48 8B 00"));
            };
            out.push((high.0 << 4 | low.0, high.1 << 4 | low.1));
        }
    }
    Ok(out)
}

/// The same without anything that is open.
pub fn exact(text: &str) -> Result<Vec<u8>, String> {
    let all = pattern(text)?;
    if all.iter().any(|(mask, _)| *mask != 0xFF) {
        return Err("A ? can only be looked for".into());
    }
    Ok(all.into_iter().map(|(_, value)| value).collect())
}
