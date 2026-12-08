/// Decimal units after bytes, with the fraction digits each shows.
const UNITS: [(&str, u32); 6] = [
    ("KB", 0),
    ("MB", 1),
    ("GB", 1),
    ("TB", 1),
    ("PB", 1),
    ("EB", 1),
];

/// "0 bytes", "1 byte", "512 bytes", "12 KB", "68.7 MB", "1.2 GB". A count rounds half up in
/// the largest unit it reaches, a rounding that reaches 1,000 moves to the next unit, and a
/// fraction of zero is dropped.
pub fn format_bytes(bytes: u64) -> String {
    match bytes {
        1 => return "1 byte".to_owned(),
        0..1_000 => return format!("{bytes} bytes"),
        _ => {}
    }
    let bytes = u128::from(bytes);
    let mut unit_size = 1_000u128;
    for (index, (unit, fraction_digits)) in UNITS.iter().enumerate() {
        let scale = 10u128.pow(*fraction_digits);
        let scaled = (bytes * scale + unit_size / 2) / unit_size;
        if scaled >= 1_000 * scale && index + 1 < UNITS.len() {
            unit_size *= 1_000;
            continue;
        }
        let (whole, fraction) = (scaled / scale, scaled % scale);
        return if fraction == 0 {
            format!("{whole} {unit}")
        } else {
            format!("{whole}.{fraction} {unit}")
        };
    }
    unreachable!("the last unit always formats")
}

/// "12.3 MB/s": a transfer rate in the units of [`format_bytes`].
pub fn format_rate(bytes_per_second: u64) -> String {
    format!("{}/s", format_bytes(bytes_per_second))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_read_in_decimal_units_with_one_fraction_digit_from_megabytes() {
        for (bytes, expected) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (2, "2 bytes"),
            (512, "512 bytes"),
            (999, "999 bytes"),
            (1_000, "1 KB"),
            (1_499, "1 KB"),
            (1_500, "2 KB"),
            (12_345, "12 KB"),
            (999_499, "999 KB"),
            (999_500, "1 MB"),
            (1_000_000, "1 MB"),
            (68_700_000, "68.7 MB"),
            (68_749_999, "68.7 MB"),
            (68_750_000, "68.8 MB"),
            (120_000_000, "120 MB"),
            (999_949_999, "999.9 MB"),
            (999_950_000, "1 GB"),
            (1_234_567_890, "1.2 GB"),
            (5_000_000_000_000, "5 TB"),
            (u64::MAX, "18.4 EB"),
        ] {
            assert_eq!(format_bytes(bytes), expected, "{bytes}");
        }
    }

    #[test]
    fn rates_append_per_second_to_the_count() {
        for (rate, expected) in [
            (0, "0 bytes/s"),
            (900, "900 bytes/s"),
            (12_300_000, "12.3 MB/s"),
        ] {
            assert_eq!(format_rate(rate), expected, "{rate}");
        }
    }
}
