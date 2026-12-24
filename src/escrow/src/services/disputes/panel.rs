//! Who judges: the draw of the panel, its replacements and its scores.

use candid::Principal;

use super::opening::load_dispute_config;
use crate::{
    api::deals::errors::EscrowError,
    ledger::{self},
    memory::{with_arbitrator, with_arbitrators, with_dispute},
    types::{
        arbitrator::{ArbitratorProfile, ArbitratorStatus},
        deal::Deal,
        dispute::{Dispute, DisputeConfig, DisputePhase, PanelMember, Vote},
    },
};

/// Returns the eligible arbitrator pool for a dispute on `deal`, with
/// per-arbitrator selection weights:
/// - Active status only.
/// - Excludes `payer` and `recipient` of the disputed deal.
/// - Excludes arbitrators below `min_arbitrator_score` when set.
/// - Weight = `score.unwrap_or(0).max(1)` so unscored arbitrators get a non-zero base weight of 1
///   (otherwise newcomers could never bootstrap their score).
#[must_use]
pub(super) fn eligible_arbitrators(deal: &Deal, cfg: &DisputeConfig) -> Vec<(Principal, u32)> {
    with_arbitrators(|map| {
        map.values()
            .filter(|a| matches!(a.status, ArbitratorStatus::Active))
            .filter(|a| Some(a.principal) != deal.payer && Some(a.principal) != deal.recipient)
            .filter(|a| match cfg.min_arbitrator_score {
                Some(min) => a.score.is_some_and(|s| s >= min),
                None => true,
            })
            .map(|a| {
                let weight = a.score.unwrap_or(0).max(1);
                (a.principal, weight)
            })
            .collect()
    })
}

/// Draws a panel without replacement, one seat per number of `draws`, each
/// arbitrator with a chance proportional to its weight.
///
/// Every seat needs a number of its own: reusing one makes a seat depend on
/// an earlier one, and some panels impossible
/// ([`random_numbers`]). The result depends only on the arguments,
/// so a draw can be checked again.
///
/// Returns fewer arbitrators than `draws` only when `eligible` runs out.
/// `open` refuses that case with `InsufficientArbitrators` before drawing.
#[must_use]
pub(super) fn select_panel(mut eligible: Vec<(Principal, u32)>, draws: &[u64]) -> Vec<Principal> {
    let mut selected = Vec::with_capacity(draws.len());
    for draw in draws {
        let total_weight: u64 = eligible.iter().map(|(_, w)| u64::from(*w)).sum();
        if total_weight == 0 {
            break;
        }
        let mut pick = draw % total_weight;
        let chosen =
            eligible
                .iter()
                .position(|(_, weight)| match pick.checked_sub(u64::from(*weight)) {
                    Some(rest) => {
                        pick = rest;
                        false
                    }
                    None => true,
                });
        let Some(chosen) = chosen else { break };
        selected.push(eligible.swap_remove(chosen).0);
    }
    selected
}

/// Draws `count` independent random numbers. One `raw_rand` reply holds
/// four, so a larger `count` takes more calls.
pub(super) async fn random_numbers(count: usize) -> Result<Vec<u64>, EscrowError> {
    let mut numbers = Vec::with_capacity(count);
    while numbers.len() < count {
        let (random_bytes,) = ledger::raw_rand().await?;
        numbers.extend(numbers_in(&random_bytes));
    }
    numbers.truncate(count);
    Ok(numbers)
}

fn numbers_in(bytes: &[u8]) -> impl Iterator<Item = u64> + '_ {
    bytes
        .chunks_exact(8)
        .map(|chunk| chunk.iter().fold(0, |n, byte| (n << 8) | u64::from(*byte)))
}

/// Counts one more assigned dispute for each of `arbitrators`. It is the
/// only score counter that moves before the dispute resolves, and it stays
/// for seats later replaced and for withdrawn disputes.
pub(super) fn count_assignments(arbitrators: &[Principal]) {
    for arbitrator in arbitrators {
        with_arbitrator(*arbitrator, |a| {
            a.disputes_assigned = a.disputes_assigned.saturating_add(1);
        });
    }
}

/// Whether `member` cast a vote that counts toward a majority.
pub(super) fn has_binding_vote(member: &PanelMember) -> bool {
    matches!(
        member.vote,
        Some(Vote::ConcludedCorrectly | Vote::IncorrectlyConcluded)
    )
}

/// Seats `newcomers` on the panel, in order, in place of the members
/// without a binding vote (silent or abstaining). Members who voted
/// keep their seat and their vote. Returns the arbitrators who left
/// the panel. Seats left over when there are fewer newcomers than
/// silent members keep their arbitrator, who can still vote in the
/// new round.
fn refill_silent_seats(panel: &mut [PanelMember], newcomers: &[Principal]) -> Vec<Principal> {
    let mut replaced = Vec::with_capacity(newcomers.len());
    let silent_seats = panel.iter_mut().filter(|m| !has_binding_vote(m));
    for (seat, newcomer) in silent_seats.zip(newcomers) {
        replaced.push(seat.principal);
        *seat = PanelMember::new(*newcomer);
    }
    replaced
}

/// Starts a new voting round on a dispute whose round ended without a
/// majority.
///
/// Arbitrators must vote: each one who did not (or abstained) is
/// replaced by an arbitrator drawn at random, as at `open_dispute`,
/// from the eligible pool minus everyone who has sat on this panel.
/// The votes already cast stay. The new round lasts one voting window.
/// When the pool has nobody left to draw, the silent arbitrators keep
/// their seat for the new round; the dispute stays open until a
/// majority decides it, and never falls back to an outcome no one
/// voted for.
pub(super) async fn start_new_round(
    dispute: &Dispute,
    deal: &Deal,
    now_ns: u64,
) -> Result<Dispute, EscrowError> {
    let cfg = load_dispute_config();
    let silent = dispute
        .panel
        .iter()
        .filter(|m| !has_binding_vote(m))
        .count();
    let has_sat = |p: &Principal| {
        dispute.panel.iter().any(|m| m.principal == *p) || dispute.replaced_arbitrators.contains(p)
    };
    let pool: Vec<(Principal, u32)> = eligible_arbitrators(deal, &cfg)
        .into_iter()
        .filter(|(p, _)| !has_sat(p))
        .collect();

    let draws = random_numbers(silent.min(pool.len())).await?;
    let newcomers = select_panel(pool, &draws);

    let voting_deadline_ns = now_ns.saturating_add(cfg.voting_window_ns);
    let updated = with_dispute(dispute.id, |d| {
        let replaced = refill_silent_seats(&mut d.panel, &newcomers);
        d.replaced_arbitrators.extend(replaced);
        d.phase = DisputePhase::Voting;
        d.voting_deadline_ns = voting_deadline_ns;
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    count_assignments(&newcomers);

    Ok(updated)
}

/// Applies score-counter updates after finalize. The rule table:
///
/// | Outcome class                | Voter type            | `voted` | `with_majority` |
/// | ---------------------------- | --------------------- | ------- | --------------- |
/// | Majority outcome (CC or IC)  | non-abstain w/ majority | +1      | +1              |
/// | Majority outcome (CC or IC)  | non-abstain vs majority | +1      | +0              |
/// | Majority outcome (CC or IC)  | abstain / not voted   | +0      | +0              |
/// | `Withdrawn`                  | any                   | +0      | +0              |
///
/// `disputes_assigned` is bumped at `open_dispute` time; this function
/// only updates the post-finalize counters.
pub(super) fn apply_score_updates(panel: &[PanelMember], majority: Option<&Vote>) {
    let Some(majority_vote) = majority else {
        // Withdrawn: no signal, no updates.
        return;
    };
    for member in panel {
        if !has_binding_vote(member) {
            continue;
        }
        let voted_with_majority = member.vote.as_ref() == Some(majority_vote);
        with_arbitrator(member.principal, |a| {
            a.disputes_voted = a.disputes_voted.saturating_add(1);
            if voted_with_majority {
                a.disputes_with_majority = a.disputes_with_majority.saturating_add(1);
            }
            a.score = ArbitratorProfile::compute_score(a.disputes_voted, a.disputes_with_majority);
        });
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use candid::Principal;

    use super::{
        super::fixtures::*, count_assignments, eligible_arbitrators, numbers_in, select_panel,
    };
    use crate::{
        memory::get_arbitrator,
        types::{
            arbitrator::ArbitratorStatus,
            deal::DealStatus,
            dispute::{DisputeConfig, Vote},
        },
    };

    fn equal_pool(size: u8) -> Vec<(Principal, u32)> {
        (1..=size).map(|i| (principal(i), 1)).collect()
    }

    #[test]
    fn an_empty_pool_gives_an_empty_panel() {
        assert!(select_panel(vec![], &[1, 2, 3]).is_empty());
    }

    #[test]
    fn a_pool_smaller_than_the_panel_is_drawn_whole() {
        assert_eq!(select_panel(equal_pool(2), &[0; 3]).len(), 2);
    }

    #[test]
    fn a_panel_never_seats_the_same_arbitrator_twice() {
        let panel = select_panel(equal_pool(10), &[7; 5]);
        let distinct: BTreeSet<_> = panel.iter().collect();
        assert_eq!(panel.len(), 5);
        assert_eq!(distinct.len(), 5, "{panel:?}");
    }

    #[test]
    fn every_seat_is_drawn_with_its_own_number() {
        let fifth_seat = |draw| select_panel(equal_pool(11), &[3, 1, 4, 1, draw])[4];
        let reachable: BTreeSet<_> = (0..7).map(fifth_seat).collect();
        assert_eq!(
            reachable.len(),
            7,
            "each of the seven left can take the fifth seat after the same first four"
        );
    }

    #[test]
    fn the_chance_of_an_arbitrator_is_its_weight() {
        let (high, low) = (principal(1), principal(2));
        let drawn = |draw| select_panel(vec![(high, 100), (low, 1)], &[draw])[0];
        assert_eq!((0..101).filter(|d| drawn(*d) == high).count(), 100);
        assert_eq!(drawn(100), low);
    }

    #[test]
    fn a_random_reply_holds_four_different_numbers() {
        let bytes: Vec<u8> = (0..32).collect();
        assert_eq!(
            numbers_in(&bytes).collect::<Vec<_>>(),
            [
                0x0001_0203_0405_0607,
                0x0809_0a0b_0c0d_0e0f,
                0x1011_1213_1415_1617,
                0x1819_1a1b_1c1d_1e1f,
            ]
        );
    }

    #[test]
    fn eligible_excludes_payer_and_recipient() {
        let payer = principal(80);
        let recipient = principal(81);
        // Register the parties as arbitrators (something a malicious actor would try).
        make_arbitrator(80, None, ArbitratorStatus::Active);
        make_arbitrator(81, None, ArbitratorStatus::Active);
        // Plus a few unrelated arbitrators.
        for i in 82_u8..=85_u8 {
            make_arbitrator(i, None, ArbitratorStatus::Active);
        }
        let deal = make_deal(payer, recipient, DealStatus::Funded);
        let cfg = DisputeConfig::default();
        let eligible = eligible_arbitrators(&deal, &cfg);
        assert!(!eligible.iter().any(|(p, _)| *p == payer));
        assert!(!eligible.iter().any(|(p, _)| *p == recipient));
        assert!(eligible.len() >= 4);
    }

    #[test]
    fn eligible_excludes_inactive_arbitrators() {
        let payer = principal(90);
        let recipient = principal(91);
        let active = make_arbitrator(92, None, ArbitratorStatus::Active);
        let suspended = make_arbitrator(93, None, ArbitratorStatus::Suspended);
        let deregistered = make_arbitrator(94, None, ArbitratorStatus::Deregistered);
        let deal = make_deal(payer, recipient, DealStatus::Funded);
        let cfg = DisputeConfig::default();
        let eligible = eligible_arbitrators(&deal, &cfg);
        assert!(eligible.iter().any(|(p, _)| *p == active));
        assert!(!eligible.iter().any(|(p, _)| *p == suspended));
        assert!(!eligible.iter().any(|(p, _)| *p == deregistered));
    }

    #[test]
    fn eligible_filters_by_min_score() {
        let payer = principal(100);
        let recipient = principal(101);
        let high = make_arbitrator(102, Some(80), ArbitratorStatus::Active);
        let low = make_arbitrator(103, Some(20), ArbitratorStatus::Active);
        let unscored = make_arbitrator(104, None, ArbitratorStatus::Active);
        let deal = make_deal(payer, recipient, DealStatus::Funded);
        let cfg = DisputeConfig {
            min_arbitrator_score: Some(50),
            ..DisputeConfig::default()
        };
        let eligible = eligible_arbitrators(&deal, &cfg);
        assert!(eligible.iter().any(|(p, _)| *p == high));
        assert!(!eligible.iter().any(|(p, _)| *p == low));
        assert!(
            !eligible.iter().any(|(p, _)| *p == unscored),
            "unscored excluded when min_score is Some",
        );
    }

    #[test]
    fn eligible_includes_unscored_when_no_min_score() {
        let payer = principal(110);
        let recipient = principal(111);
        let unscored = make_arbitrator(112, None, ArbitratorStatus::Active);
        let deal = make_deal(payer, recipient, DealStatus::Funded);
        let cfg = DisputeConfig {
            min_arbitrator_score: None,
            ..DisputeConfig::default()
        };
        let eligible = eligible_arbitrators(&deal, &cfg);
        let entry = eligible.iter().find(|(p, _)| *p == unscored);
        assert!(entry.is_some());
        assert_eq!(entry.unwrap().1, 1, "unscored gets base weight = 1");
    }

    #[test]
    fn new_round_replaces_only_the_arbitrators_without_a_vote() {
        let mut panel = vec![
            seat(1, Some(Vote::ConcludedCorrectly)),
            seat(2, None),
            seat(3, Some(Vote::Abstain)),
        ];
        let replaced = super::refill_silent_seats(&mut panel, &[principal(7), principal(8)]);

        assert_eq!(replaced, vec![principal(2), principal(3)]);
        let seats: Vec<(Principal, Option<Vote>)> = panel
            .iter()
            .map(|m| (m.principal, m.vote.clone()))
            .collect();
        assert_eq!(
            seats,
            vec![
                (principal(1), Some(Vote::ConcludedCorrectly)),
                (principal(7), None),
                (principal(8), None),
            ]
        );
    }

    #[test]
    fn new_round_keeps_silent_arbitrators_when_nobody_can_replace_them() {
        let mut panel = vec![
            seat(1, Some(Vote::ConcludedCorrectly)),
            seat(2, Some(Vote::IncorrectlyConcluded)),
            seat(3, None),
            seat(4, None),
            seat(5, None),
        ];
        let replaced = super::refill_silent_seats(&mut panel, &[principal(9)]);

        assert_eq!(replaced, vec![principal(3)]);
        let principals: Vec<Principal> = panel.iter().map(|m| m.principal).collect();
        assert_eq!(
            principals,
            vec![
                principal(1),
                principal(2),
                principal(9),
                principal(4),
                principal(5)
            ]
        );
        assert!(super::refill_silent_seats(&mut panel, &[]).is_empty());
    }

    #[test]
    fn every_drawn_arbitrator_counts_one_more_assignment() {
        let first = make_arbitrator(180, None, ArbitratorStatus::Active);
        let second = make_arbitrator(181, None, ArbitratorStatus::Active);
        count_assignments(&[first, second]);
        count_assignments(&[second]);
        assert_eq!(get_arbitrator(first).unwrap().disputes_assigned, 1);
        assert_eq!(get_arbitrator(second).unwrap().disputes_assigned, 2);
    }
}
