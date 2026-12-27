//! The range of a number that a caller may give one end of, or both, or none.

/// The least and the most, where `usual` stands for an end that is not given.
///
/// A least beyond the usual most moves that along, and so the other way round. Two ends
/// that were mixed up are taken as they were meant.
#[must_use]
pub fn between(min: Option<f64>, max: Option<f64>, usual: (f64, f64)) -> (f64, f64) {
    let (low, high) = usual;
    match (min, max) {
        (Some(min), Some(max)) => (min.min(max), min.max(max)),
        (Some(min), None) if min < high => (min, high),
        (Some(min), None) => (min, min + (high - low)),
        (None, Some(max)) if max > low => (low, max),
        (None, Some(max)) => (max - (high - low), max),
        (None, None) => usual,
    }
}

/// [`between`] of whole numbers.
#[must_use]
pub fn between_whole(min: Option<i64>, max: Option<i64>, usual: (i64, i64)) -> (i64, i64) {
    let (low, high) = usual;
    let span = high.saturating_sub(low);
    match (min, max) {
        (Some(min), Some(max)) => (min.min(max), min.max(max)),
        (Some(min), None) if min < high => (min, high),
        (Some(min), None) => (min, min.saturating_add(span)),
        (None, Some(max)) if max > low => (low, max),
        (None, Some(max)) => (max.saturating_sub(span), max),
        (None, None) => usual,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_end_that_is_given_holds() {
        let usual = (1, 1000);
        assert_eq!(between_whole(None, None, usual), usual);
        assert_eq!(between_whole(Some(5), None, usual), (5, 1000));
        assert_eq!(between_whole(Some(5000), None, usual), (5000, 5999));
        assert_eq!(between_whole(None, Some(-7), usual), (-1006, -7));
        assert_eq!(between_whole(Some(9), Some(3), usual), (3, 9));
        assert_eq!(
            between_whole(Some(i64::MAX), None, usual),
            (i64::MAX, i64::MAX)
        );
        assert_eq!(between(Some(5000.0), None, (1.0, 1000.0)), (5000.0, 5999.0));
    }
}
