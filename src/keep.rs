//! What to throw away when there is too much.

use std::time::SystemTime;

pub struct Kept<A> {
    pub name: A,
    pub size: u64,
    pub used: SystemTime,
}

/// The longest unused that no longer fit in `most`, but only those that `may_go` by when they were used.
pub fn too_much<A>(mut kept: Vec<Kept<A>>, most: u64, may_go: impl Fn(SystemTime) -> bool) -> Vec<A> {
    kept.sort_by_key(|one| std::cmp::Reverse(one.used));
    let mut total = 0_u64;
    kept.into_iter()
        .filter(|one| {
            total = total.saturating_add(one.size);
            total > most && may_go(one.used)
        })
        .map(|one| one.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn the_longest_unused_go_first() {
        let kept = || {
            [("old", 5, 1), ("new", 5, 3), ("middle", 5, 2)]
                .map(|(name, size, at)| Kept { name, size, used: UNIX_EPOCH + Duration::from_secs(at) })
                .into()
        };
        assert_eq!(too_much(kept(), 15, |_| true), Vec::<&str>::new());
        assert_eq!(too_much(kept(), 10, |_| true), ["old"]);
        assert_eq!(too_much(kept(), 4, |_| true), ["new", "middle", "old"]);
        assert_eq!(too_much(kept(), 4, |used| used < UNIX_EPOCH + Duration::from_secs(2)), ["old"]);
    }
}
