//! Byte counts for people, in decimal units as macOS's `ByteCountFormatter` writes them:
//! `999 bytes`, `12 KB`, `68.7 MB`, `1.23 GB`.

const UNITS: [(&str, usize); 5] = [("KB", 0), ("MB", 1), ("GB", 2), ("TB", 2), ("PB", 2)];

/// `bytes` with its unit, such as `68.7 MB`.
pub fn format_bytes(bytes: u64) -> String {
    match bytes {
        1 => return "1 byte".into(),
        0..1000 => return format!("{bytes} bytes"),
        _ => {}
    }
    let mut value = bytes as f64;
    for (index, (unit, decimals)) in UNITS.iter().enumerate() {
        value /= 1000.0;
        let factor = 10f64.powi(*decimals as i32);
        let rounded = (value * factor).round() / factor;
        // A value that rounds up to 1000 is written in the next unit, as `1.0 MB`.
        if rounded < 1000.0 || index + 1 == UNITS.len() {
            return format!("{rounded:.decimals$} {unit}", decimals = *decimals);
        }
    }
    unreachable!("the last unit always returns")
}

/// A transfer rate, such as `12.3 MB/s`.
pub fn format_rate(bytes_per_second: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_second))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_use_decimal_units_with_the_formatter_precision() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (999, "999 bytes"),
            (1000, "1 KB"),
            (12_345, "12 KB"),
            (999_499, "999 KB"),
            (999_500, "1.0 MB"),
            (68_700_000, "68.7 MB"),
            (120_000_000, "120.0 MB"),
            (1_234_567_890, "1.23 GB"),
            (5_000_000_000_000, "5.00 TB"),
        ] {
            assert_eq!(format_bytes(bytes), text, "{bytes}");
        }
        assert_eq!(format_rate(12_300_000), "12.3 MB/s");
    }
}
