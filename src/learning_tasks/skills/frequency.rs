/// Counts must belong to the same corpus and units. Use hundredths of a percent
/// to avoid rounding adjacent meanings to the same score. Unknown is not zero.
pub(crate) fn frequency(occurrences: Option<u32>, share: Option<&str>) -> Option<u64> {
    let text = share?;
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if fraction.len() > 2
        || !fraction
            .bytes()
            .chain(whole.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let scale = match fraction.len() {
        0 => 0,
        1 => fraction.parse::<u32>().ok()? * 10,
        _ => fraction.parse::<u32>().ok()?,
    };
    let basis = whole
        .parse::<u32>()
        .ok()?
        .checked_mul(100)?
        .checked_add(scale)?;
    if basis > 10000 {
        return None;
    }
    Some(u64::from(occurrences?) * u64::from(basis))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_share_is_not_an_absolute_frequency() {
        assert!(frequency(Some(1000), Some("20")) > frequency(Some(100), Some("90")));
        assert_eq!(frequency(None, Some("90")), None);
        assert_eq!(frequency(Some(100), Some("100.01")), None);
        assert_eq!(frequency(Some(100), Some("0.01")), Some(100));
        assert_eq!(frequency(Some(100), None), None);
    }
}
