//! Exact binary size operands shared by CLI commands.

const SIZE_SYNTAX: &str = "Use whole bytes in the u64 range or K, M, G, T, P (KiB to PiB); fractions with units must give whole bytes";

/// Parses an exact byte count with an optional binary unit.
///
/// # Examples
///
/// ```
/// use truenas_frontend::changes::parse_size;
///
/// assert_eq!(parse_size("1.5K"), Ok(1536));
/// assert_eq!(parse_size("2 GiB"), Ok(2_147_483_648));
/// assert!(parse_size("1.5").is_err());
/// ```
///
/// # Errors
/// Returns the accepted syntax for an invalid or out-of-range size.
pub fn parse_size(input: &str) -> Result<u64, &'static str> {
    let (number, unit) = input.split_at(
        input
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(input.len()),
    );
    let power = match unit
        .strip_prefix(' ')
        .unwrap_or(unit)
        .to_ascii_uppercase()
        .as_str()
    {
        "" if unit.is_empty() => 0,
        "K" | "KIB" => 10,
        "M" | "MIB" => 20,
        "G" | "GIB" => 30,
        "T" | "TIB" => 40,
        "P" | "PIB" => 50,
        _ => return Err(SIZE_SYNTAX),
    };
    let scale = 1_u64 << power;
    let (whole, fraction) = match number.split_once('.') {
        Some((whole, fraction)) if power > 0 && !fraction.is_empty() => (whole, fraction),
        Some(_) => return Err(SIZE_SYNTAX),
        None => (number, ""),
    };
    let bytes = whole
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .ok_or(SIZE_SYNTAX)?;
    // Multiply the fractional digits in base ten, starting at the least significant.
    // Every digit to the right of the decimal point must vanish for an exact byte count.
    let mut carry = 0;
    for digit in fraction.bytes().rev() {
        if !digit.is_ascii_digit() {
            return Err(SIZE_SYNTAX);
        }
        let product = u64::from(digit.abs_diff(b'0'))
            .checked_mul(scale)
            .and_then(|scaled| scaled.checked_add(carry))
            .ok_or(SIZE_SYNTAX)?;
        if !product.is_multiple_of(10) {
            return Err(SIZE_SYNTAX);
        }
        carry = product / 10;
    }
    bytes.checked_add(carry).ok_or(SIZE_SYNTAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_accepts_only_exact_byte_counts_in_range() {
        for (input, expected) in [
            ("0", 0),
            ("1 k", 1024),
            ("1.5GiB", 1_610_612_736),
            ("0.0009765625K", 1),
            ("1 mIb", 1_048_576),
            ("1T", 1_099_511_627_776),
            ("1p", 1_125_899_906_842_624),
            ("18446744073709551615", u64::MAX),
        ] {
            assert_eq!(parse_size(input), Ok(expected), "{input}");
        }
        for input in [
            "",
            "-1",
            "1.0",
            "1 ",
            "1KB",
            "1 MB",
            "0.1K",
            "1.G",
            "1..2G",
            "1B",
            "18446744073709551616",
            "16384P",
        ] {
            assert_eq!(parse_size(input), Err(SIZE_SYNTAX), "{input}");
        }
    }
}
