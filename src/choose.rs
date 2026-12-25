//! Which machine a job goes to.

use crate::wire::Offer;

/// The best of the machines that can take a job, by its place in the list. This machine is the first.
pub fn choose(offers: &[Offer], arch: Option<&str>) -> Option<usize> {
    let fits = |offer: &Offer| {
        offer.problem.is_none() && offer.slots > 0 && arch.is_none_or(|arch| arch == offer.arch)
    };
    let fitting = offers.iter().enumerate().filter(|(_, offer)| fits(offer));
    fitting.min_by_key(|(place, offer)| (standing(offer), *place)).map(|(place, _)| place)
}

/// Less is better.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    /// There is a free slot.
    Now { is_overloaded: bool, must_build: bool, share_taken: usize },
    /// It would wait. How long is not known, only behind how many.
    Later { jobs_per_slot: usize },
}

fn standing(offer: &Offer) -> Standing {
    let per_thousand = offer.jobs * 1000 / offer.slots;
    if offer.jobs < offer.slots {
        let must_build = !offer.has_environment;
        Standing::Now { is_overloaded: offer.is_overloaded, must_build, share_taken: per_thousand }
    } else {
        Standing::Later { jobs_per_slot: per_thousand }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(jobs: usize, slots: usize) -> Offer {
        Offer {
            arch: "amd64".into(),
            slots,
            jobs,
            load: 0.1,
            is_overloaded: false,
            has_environment: false,
            problem: None,
        }
    }

    #[test]
    fn the_least_busy_is_taken_and_this_machine_when_they_are_alike() {
        assert_eq!(choose(&[offer(0, 4), offer(0, 4)], None), Some(0));
        assert_eq!(choose(&[offer(1, 4), offer(0, 4)], None), Some(1));
        assert_eq!(choose(&[offer(1, 2), offer(1, 8)], None), Some(1));
        assert_eq!(choose(&[], None), None);
    }

    #[test]
    fn an_environment_that_is_there_counts_for_more_but_not_on_a_machine_that_cannot_keep_up() {
        let has = |offer| Offer { has_environment: true, ..offer };
        assert_eq!(choose(&[offer(0, 4), has(offer(3, 4))], None), Some(1));
        assert_eq!(choose(&[offer(0, 4), has(offer(4, 4))], None), Some(0));
        assert_eq!(choose(&[offer(0, 4), Offer { is_overloaded: true, ..has(offer(0, 4)) }], None), Some(0));
    }

    #[test]
    fn when_all_are_full_the_shortest_queue_is_joined() {
        assert_eq!(choose(&[offer(3, 1), offer(5, 4), offer(2, 1)], None), Some(1));
    }

    #[test]
    fn a_machine_that_cannot_run_it_is_not_taken() {
        let arm = Offer { arch: "arm64".into(), ..offer(0, 4) };
        let broken = Offer { problem: Some("no podman".into()), ..offer(0, 4) };
        assert_eq!(choose(&[broken.clone(), arm.clone(), offer(9, 1)], Some("amd64")), Some(2));
        assert_eq!(choose(&[broken.clone(), arm], None), Some(1));
        assert_eq!(choose(&[broken, offer(0, 0)], None), None);
    }
}
