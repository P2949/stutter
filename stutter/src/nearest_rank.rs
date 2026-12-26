//! The one definition of a nearest-rank percentile: the value at rank `ceil(len * fraction)`, counted from one, of the
//! sorted population. Every tail summary indexes through this, so no two of them can name different samples.

/// The index, in a sorted population of `len` samples, of the `fraction` (`0..=1`) nearest-rank percentile. Zero for
/// an empty population: callers say for themselves what no samples mean.
pub(crate) fn index(len: usize, fraction: f64) -> usize {
    ((len as f64 * fraction).ceil() as usize)
        .saturating_sub(1)
        .min(len.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_is_the_exact_nearest_rank_for_every_tail_the_crate_reads() {
        for permille in [250usize, 500, 750, 950, 990, 999, 1000] {
            for len in 1..=20_000usize {
                let exact = (len * permille).div_ceil(1000).max(1) - 1;
                assert_eq!(
                    index(len, permille as f64 / 1000.0),
                    exact,
                    "{permille} of {len}"
                );
            }
        }
        assert_eq!(index(0, 0.99), 0);
        assert_eq!(index(10, 0.0), 0);
    }
}
