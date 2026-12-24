//! Integration tests for the money flow of a resolved dispute, driven
//! against a real ICRC-1 / ICRC-2 ledger installed in pocket-ic.
//!
//! A funded bound deal holds `amount + 2 * reserve` in its
//! subaccount. The panel is paid out of the two reserves, never out
//! of `amount`, and whatever reserve the panel does not take goes back
//! to the parties. These tests check the balances of every party and
//! that the deal subaccount is left holding at most rounding dust.

use core::time::Duration;
use std::sync::Arc;

use candid::{decode_one, encode_one, Nat, Principal};
use escrow::{
    api::{
        admin::{
            params::AdminRegisterArbitratorArgs,
            results::{AdminRegisterArbitratorResult, UpdateConfigResult},
        },
        deals::{
            errors::EscrowError,
            params::{ConsentDealArgs, CreateDealArgs, FundDealArgs, ListMyDealsArgs},
            results::{
                ConsentDealResult, CreateDealResult, DealView, GetDealResult,
                ProcessExpiredDealsResult, SignDealResult,
            },
        },
        disputes::{
            params::{
                CastVoteArgs, FinalizeDisputeArgs, ListMyDisputesArgs, SubmitEvidenceArgs,
                WithdrawDisputeArgs,
            },
            results::{
                CastVoteResult, DisputeView, FinalizeDisputeResult, GetDisputeResult,
                SubmitEvidenceResult, WithdrawDisputeResult,
            },
        },
    },
    types::{
        arbitrator::ArbitratorProfile,
        asset::Asset,
        deal::{DealStatus, ExpiryPolicy},
        dispute::{DisputeId, DisputeOutcome, DisputePhase, Vote},
        ledger_types::{Account, PendingTransfer, TransferLeg},
        state::Config,
    },
    validation::MAX_EVIDENCE_PER_SUBMITTER,
};
use pocket_ic::{PocketIc, PocketIcBuilder};

use crate::utils::{
    icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
    unanswered::{self, land_as_escrow},
};

const AMOUNT: u128 = 1_000_000_000;
/// What the recipient holds on the test ledger at first.
const RECIPIENT_BALANCE: u128 = 1_000_000_000_000;
/// Default creation fee on the test ledger (twice its transfer fee),
/// pulled from the creator at create.
const CREATION_FEE: u128 = 20_000;
/// Default evidence window (3 days) and voting window (2 days), plus a margin.
const PAST_EVIDENCE: Duration = Duration::from_mins(3 * 1_440 + 1);
const PAST_VOTING: Duration = Duration::from_mins(2 * 1_440 + 1);

fn payer() -> Principal {
    Principal::from_slice(&[1])
}

fn recipient() -> Principal {
    Principal::from_slice(&[2])
}

fn admin() -> Principal {
    Principal::from_slice(&[9])
}

fn arbitrators() -> [Principal; 3] {
    [
        Principal::from_slice(&[20]),
        Principal::from_slice(&[21]),
        Principal::from_slice(&[22]),
    ]
}

/// Arbitrators registered on top of [`arbitrators`], so a new voting
/// round has someone to draw.
fn spare_arbitrators() -> [Principal; 2] {
    [Principal::from_slice(&[23]), Principal::from_slice(&[24])]
}

struct Env {
    pic: Arc<PocketIc>,
    escrow: PicCanister,
    ledger: IcrcLedger,
}

/// Where [`Env`] installs the ledger.
enum LedgerSubnet {
    /// The escrow's subnet.
    Same,
    /// A second application subnet.
    Another,
    /// The NNS subnet, which runs before the escrow's in each round
    /// (see [`unanswered`]).
    Nns,
}

impl Env {
    fn new() -> Self {
        Self::deploy(Arc::new(PocketIc::new()), &LedgerSubnet::Same)
    }

    /// Like [`Self::new`], with the ledger on a second application
    /// subnet. The panel transfers are then rounds apart, so a test can
    /// stop the ledger between two of them.
    fn with_ledger_on_another_subnet() -> Self {
        let pic = PocketIcBuilder::new()
            .with_application_subnet()
            .with_application_subnet()
            .build();
        Self::deploy(Arc::new(pic), &LedgerSubnet::Another)
    }

    /// Like [`Self::new`], with the ledger on the NNS subnet, so a test
    /// can leave a transfer of the escrow unanswered and land it itself
    /// ([`unanswered`]).
    fn with_ledger_on_the_nns_subnet() -> Self {
        let pic = PocketIcBuilder::new()
            .with_nns_subnet()
            .with_application_subnet()
            .build();
        Self::deploy(Arc::new(pic), &LedgerSubnet::Nns)
    }

    fn deploy(pic: Arc<PocketIc>, ledger_subnet: &LedgerSubnet) -> Self {
        let escrow = PicCanisterBuilder::new("escrow")
            .with_controllers(vec![admin()])
            .deploy_to(&pic);
        let mut ledger = IcrcLedgerBuilder::new()
            .with_initial_balance(payer(), 1_000_000_000_000)
            .with_initial_balance(recipient(), RECIPIENT_BALANCE);
        match ledger_subnet {
            LedgerSubnet::Same => {}
            LedgerSubnet::Another => {
                let escrow_subnet = pic.get_subnet(escrow.canister_id()).expect("escrow subnet");
                let subnet = pic
                    .topology()
                    .get_app_subnets()
                    .into_iter()
                    .find(|subnet| *subnet != escrow_subnet)
                    .expect("a second application subnet");
                ledger = ledger.on_subnet(subnet);
            }
            LedgerSubnet::Nns => {
                ledger = ledger.on_subnet(pic.topology().get_nns().expect("nns subnet"));
            }
        }
        let ledger = ledger.deploy_to(&pic);
        ledger.allow_in(&escrow, admin());
        let env = Self {
            pic,
            escrow,
            ledger,
        };
        for arbitrator in arbitrators() {
            env.register_arbitrator(arbitrator);
        }
        env
    }

    fn register_arbitrator(&self, principal: Principal) {
        let result: AdminRegisterArbitratorResult = self
            .escrow
            .update(
                admin(),
                "admin_register_arbitrator",
                (AdminRegisterArbitratorArgs { principal },),
            )
            .expect("admin_register_arbitrator call");
        assert!(matches!(result, AdminRegisterArbitratorResult::Ok(_)));
    }

    fn dispute(&self, dispute_id: DisputeId) -> DisputeView {
        self.dispute_as(payer(), dispute_id)
    }

    fn dispute_as(&self, caller: Principal, dispute_id: DisputeId) -> DisputeView {
        let result: GetDisputeResult = self
            .escrow
            .query(caller, "get_dispute", (dispute_id,))
            .expect("get_dispute call");
        match result {
            GetDisputeResult::Ok(view) => *view,
            GetDisputeResult::Err(e) => panic!("get_dispute: {e:?}"),
        }
    }

    /// Moves past the current voting deadline and has the round closed,
    /// by the housekeeping sweep or, if it has not got there, by
    /// `finalize_dispute`.
    fn close_round(&self, dispute_id: DisputeId) -> DisputeView {
        let deadline_ns = self.dispute(dispute_id).voting_deadline_ns;
        let now_ns = self.pic.get_time().as_nanos_since_unix_epoch();
        self.pic.advance_time(Duration::from_nanos(
            deadline_ns.saturating_sub(now_ns) + 60_000_000_000,
        ));
        self.settle_sweeps();
        let swept = self.dispute(dispute_id);
        if swept.phase != DisputePhase::Resolved && swept.voting_deadline_ns == deadline_ns {
            self.finalize(dispute_id);
        }
        self.dispute(dispute_id)
    }

    /// Creates a 3a deal and has the recipient consent, leaving it `Funded`.
    fn funded_deal(&self) -> DealView {
        self.funded_deal_with(None)
    }

    /// Like [`Self::funded_deal`], with the given expiry policy.
    fn funded_deal_with(&self, expiry_policy: Option<ExpiryPolicy>) -> DealView {
        self.funded_deal_with_panel(None, expiry_policy)
    }

    /// Like [`Self::funded_deal_with`], with the given panel size.
    fn funded_deal_with_panel(
        &self,
        panel_size: Option<u32>,
        expiry_policy: Option<ExpiryPolicy>,
    ) -> DealView {
        let lf = self.ledger.fee;
        self.ledger.approve(
            payer(),
            self.escrow.canister_id(),
            AMOUNT + AMOUNT / 40 + CREATION_FEE + 2 * lf + 1,
        );
        let now_ns = self.pic.get_time().as_nanos_since_unix_epoch();
        let args = CreateDealArgs {
            amount: AMOUNT,
            asset: Asset::Icrc(self.ledger.principal()),
            expires_at_ns: now_ns + 30 * 86_400_000_000_000,
            payer: Some(payer()),
            recipient: Some(recipient()),
            title: None,
            note: None,
            panel_size,
            expiry_policy,
        };
        let created: CreateDealResult = self
            .escrow
            .update(payer(), "create_deal", (args,))
            .expect("create_deal call");
        let CreateDealResult::Ok(deal) = created else {
            panic!("create_deal: {created:?}");
        };
        self.ledger.approve(
            recipient(),
            self.escrow.canister_id(),
            deal.fees.dispute_reserve_per_party + lf,
        );
        let consented: ConsentDealResult = self
            .escrow
            .update(
                recipient(),
                "consent_deal",
                (ConsentDealArgs { deal_id: deal.id },),
            )
            .expect("consent_deal call");
        assert!(matches!(consented, ConsentDealResult::Ok(_)));
        self.deal(deal.id)
    }

    /// Recipient signs Yes, payer signs No: the mixed tally opens a dispute.
    fn open_dispute(&self, deal_id: u64) -> DisputeId {
        let yes: SignDealResult = self
            .escrow
            .update(recipient(), "sign_yes", (FundDealArgs { deal_id },))
            .expect("sign_yes call");
        assert!(matches!(yes, SignDealResult::Ok(_)));
        let no: SignDealResult = self
            .escrow
            .update(payer(), "sign_no", (FundDealArgs { deal_id },))
            .expect("sign_no call");
        assert!(matches!(no, SignDealResult::Ok(_)), "sign_no: {no:?}");
        let deal = self.deal(deal_id);
        assert_eq!(deal.status, DealStatus::Disputed);
        deal.dispute.expect("dispute id on a disputed deal")
    }

    fn vote(&self, arbitrator: Principal, dispute_id: DisputeId, vote: Vote) -> DisputeView {
        let result: CastVoteResult = self
            .escrow
            .update(
                arbitrator,
                "cast_vote",
                (CastVoteArgs { dispute_id, vote },),
            )
            .expect("cast_vote call");
        match result {
            CastVoteResult::Ok(view) => *view,
            CastVoteResult::Err(e) => panic!("cast_vote: {e:?}"),
        }
    }

    fn finalize(&self, dispute_id: DisputeId) -> DisputeView {
        let result: FinalizeDisputeResult = self
            .escrow
            .update(
                payer(),
                "finalize_dispute",
                (FinalizeDisputeArgs { dispute_id },),
            )
            .expect("finalize_dispute call");
        match result {
            FinalizeDisputeResult::Ok(view) => *view,
            FinalizeDisputeResult::Err(e) => panic!("finalize_dispute: {e:?}"),
        }
    }

    fn my_disputes(&self, caller: Principal) -> Vec<DisputeView> {
        self.escrow
            .query(
                caller,
                "list_my_disputes",
                (ListMyDisputesArgs {
                    offset: None,
                    limit: None,
                    phase: None,
                },),
            )
            .expect("list_my_disputes call")
    }

    fn my_deals(&self, caller: Principal) -> Vec<DealView> {
        self.escrow
            .query(
                caller,
                "list_my_deals",
                (ListMyDealsArgs {
                    offset: None,
                    limit: None,
                },),
            )
            .expect("list_my_deals call")
    }

    fn tokens_owned_by(&self, owner: Principal) -> Vec<Nat> {
        self.escrow
            .query(
                owner,
                "icrc7_balance_of",
                (vec![Account {
                    owner,
                    subaccount: None,
                }],),
            )
            .expect("icrc7_balance_of call")
    }

    fn propose_withdraw(&self, caller: Principal, dispute_id: DisputeId, vote: Vote) {
        let result: WithdrawDisputeResult = self
            .escrow
            .update(
                caller,
                "withdraw_dispute",
                (WithdrawDisputeArgs {
                    dispute_id,
                    proposal: Some(vote),
                },),
            )
            .expect("withdraw_dispute call");
        assert!(
            matches!(result, WithdrawDisputeResult::Ok(_)),
            "withdraw_dispute: {result:?}"
        );
    }

    /// Upgrades the escrow canister to the same wasm, as its controller.
    fn upgrade(&self) {
        self.escrow
            .upgrade("escrow", Some(admin()))
            .expect("upgrade_canister");
    }

    fn advance(&self, by: Duration) {
        self.pic.advance_time(by);
        self.pic.tick();
    }

    fn deal(&self, deal_id: u64) -> DealView {
        let result: GetDealResult = self
            .escrow
            .query(payer(), "get_deal", (deal_id,))
            .expect("get_deal call");
        match result {
            GetDealResult::Ok(view) => *view,
            GetDealResult::Err(e) => panic!("get_deal: {e:?}"),
        }
    }

    fn submit_evidence(&self, caller: Principal, dispute_id: DisputeId) -> SubmitEvidenceResult {
        self.escrow
            .update(
                caller,
                "submit_evidence",
                (SubmitEvidenceArgs {
                    dispute_id,
                    note: Some("receipt".to_owned()),
                    artefact_url: None,
                    artefact_sha256: None,
                },),
            )
            .expect("submit_evidence call")
    }

    fn arbitrator(&self, principal: Principal) -> ArbitratorProfile {
        let profile: Option<ArbitratorProfile> = self
            .escrow
            .query(admin(), "get_arbitrator", (principal,))
            .expect("get_arbitrator call");
        profile.expect("registered arbitrator")
    }

    /// Lets a housekeeping sweep the last `advance` started finish, so a
    /// direct `process_expired_deals` does not find the deal locked.
    fn settle_sweeps(&self) {
        for _ in 0..10 {
            self.pic.tick();
        }
    }

    fn process_expired(&self) -> Vec<u64> {
        let result: ProcessExpiredDealsResult = self
            .escrow
            .update(admin(), "process_expired_deals", (50_u32,))
            .expect("process_expired_deals call");
        match result {
            ProcessExpiredDealsResult::Ok(ids) => *ids,
            ProcessExpiredDealsResult::Err(e) => panic!("process_expired_deals: {e:?}"),
        }
    }

    fn balance(&self, owner: Principal) -> u128 {
        self.ledger.balance_of_owner(owner)
    }

    fn subaccount_balance(&self, deal: &DealView) -> u128 {
        self.ledger
            .balance_of_subaccount(self.escrow.canister_id(), deal.escrow_subaccount.clone())
    }

    /// Ticks until the first panel member is paid, then stops the
    /// ledger so the rest of the panel payout fails.
    fn stop_ledger_after_the_first_panel_payout(&self) {
        let any_paid = || arbitrators().iter().any(|a| self.balance(*a) > 0);
        for _ in 0..200 {
            if any_paid() {
                break;
            }
            self.pic.tick();
        }
        assert!(any_paid(), "no panel member was paid");
        self.pic
            .stop_canister(self.ledger.principal(), Some(self.ledger.controller))
            .expect("stop ledger");
    }

    fn start_ledger(&self) {
        self.pic
            .start_canister(self.ledger.principal(), Some(self.ledger.controller))
            .expect("start ledger");
    }

    /// [`unanswered::leave_unanswered`] for the next transfer of
    /// `deal_id`. Needs [`Self::with_ledger_on_the_nns_subnet`].
    fn leave_unanswered(
        &self,
        deal_id: u64,
        wait: Duration,
        call: (Principal, &str, Vec<u8>),
    ) -> PendingTransfer {
        unanswered::leave_unanswered(
            &self.pic,
            &self.escrow,
            &self.ledger,
            || self.deal(deal_id).pending_transfer,
            wait,
            call,
        )
    }
}

/// The fee recorded on the seat of the arbitrator `pending` paid.
fn recorded_seat_fee(view: &DisputeView, pending: &PendingTransfer) -> Option<u128> {
    view.panel
        .iter()
        .find(|m| m.principal == pending.to.owner)
        .expect("the payout went to a panel member")
        .payout_ledger_fee
}

/// How many panel members a dispute records as paid.
fn paid_seats(view: &DisputeView) -> u128 {
    view.panel.iter().filter(|m| m.paid_at_ns.is_some()).count() as u128
}

fn votes(view: &DisputeView) -> Vec<Option<Vote>> {
    view.panel.iter().map(|m| m.vote.clone()).collect()
}

#[test]
fn finalize_majority_pays_panel_from_reserves_and_winner_the_full_amount() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    assert_eq!(env.subaccount_balance(&deal), AMOUNT + 2 * reserve);

    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    env.advance(PAST_VOTING);
    env.finalize(dispute_id);

    let pool = 2 * reserve;
    let fee_per_arbitrator = pool / 3;
    let unused = pool - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - 3 * lf - lf,
        "the winner gets the full amount; the panel is paid from the reserves"
    );
    // The loser's share of the rounding dust does not cover a ledger fee.
    assert_eq!(env.balance(payer()), payer_before);
    assert_eq!(env.subaccount_balance(&deal), other_share);
}

#[test]
fn a_round_without_a_majority_moves_no_funds_and_keeps_the_dispute_open() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    let held = env.subaccount_balance(&deal);
    let first_deadline_ns = env.dispute(dispute_id).voting_deadline_ns;

    env.advance(PAST_EVIDENCE);
    let round = env.close_round(dispute_id);

    // Every registered arbitrator is already on the panel: nobody to
    // draw, so the silent ones keep their seat for another round.
    assert_eq!(env.deal(deal.id).status, DealStatus::Disputed);
    assert_eq!(round.phase, DisputePhase::Voting);
    assert!(round.voting_deadline_ns > first_deadline_ns);
    assert!(round.replaced_arbitrators.is_empty());
    assert_eq!(env.subaccount_balance(&deal), held);

    // Closing again before the new deadline starts no further round.
    let again: FinalizeDisputeResult = env
        .escrow
        .update(
            payer(),
            "finalize_dispute",
            (FinalizeDisputeArgs { dispute_id },),
        )
        .expect("finalize_dispute call");
    assert!(matches!(
        again,
        FinalizeDisputeResult::Err(EscrowError::InvalidDisputePhase { .. })
    ));
    assert_eq!(
        env.dispute(dispute_id).voting_deadline_ns,
        round.voting_deadline_ns
    );

    let [first, second, _] = arbitrators();
    env.vote(first, dispute_id, Vote::IncorrectlyConcluded);
    env.vote(second, dispute_id, Vote::IncorrectlyConcluded);
    let resolved = env.close_round(dispute_id);

    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedRefunded);
}

#[test]
fn a_new_round_replaces_the_silent_arbitrators_and_keeps_the_votes_cast() {
    let env = Env::new();
    for spare in spare_arbitrators() {
        env.register_arbitrator(spare);
    }
    let lf = env.ledger.fee;
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    let drawn: Vec<Principal> = env
        .dispute(dispute_id)
        .panel
        .iter()
        .map(|m| m.principal)
        .collect();
    let [for_recipient, for_payer, silent] = [drawn[0], drawn[1], drawn[2]];

    env.advance(PAST_EVIDENCE);
    env.vote(for_recipient, dispute_id, Vote::ConcludedCorrectly);
    env.vote(for_payer, dispute_id, Vote::IncorrectlyConcluded);
    let round = env.close_round(dispute_id);

    assert_eq!(env.deal(deal.id).status, DealStatus::Disputed);
    assert_eq!(round.replaced_arbitrators, vec![silent]);
    assert_eq!(round.panel[0].principal, for_recipient);
    assert_eq!(round.panel[1].principal, for_payer);
    // The votes stay hidden into the new round: each is read back by its author.
    assert_eq!(votes(&round), vec![None, None, None]);
    assert_eq!(
        env.dispute_as(for_recipient, dispute_id).panel[0].vote,
        Some(Vote::ConcludedCorrectly)
    );
    assert_eq!(
        env.dispute_as(for_payer, dispute_id).panel[1].vote,
        Some(Vote::IncorrectlyConcluded)
    );
    let newcomer = round.panel[2].principal;
    assert!(!drawn.contains(&newcomer));
    assert_eq!(round.panel[2].vote, None);
    assert_eq!(env.arbitrator(newcomer).disputes_assigned, 1);

    let late: CastVoteResult = env
        .escrow
        .update(
            silent,
            "cast_vote",
            (CastVoteArgs {
                dispute_id,
                vote: Vote::IncorrectlyConcluded,
            },),
        )
        .expect("cast_vote call");
    assert!(matches!(
        late,
        CastVoteResult::Err(EscrowError::NotAssignedArbitrator)
    ));

    let recipient_before = env.balance(recipient());
    env.vote(newcomer, dispute_id, Vote::ConcludedCorrectly);
    let resolved = env.close_round(dispute_id);

    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    // The winner absorbs the ledger fees of the three panel transfers
    // and of its own.
    assert!(env.balance(recipient()) - recipient_before >= AMOUNT - 4 * lf);
    assert_eq!(env.arbitrator(silent).disputes_voted, 0);
    assert_eq!(env.arbitrator(newcomer).disputes_voted, 1);
}

#[test]
fn withdraw_pays_reduced_fee_and_returns_the_rest_of_the_reserves() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;

    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    let pool = 2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100;
    let fee_per_arbitrator = pool / 3;
    let unused = 2 * reserve - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - 3 * lf - lf
    );
    assert_eq!(env.balance(payer()) - payer_before, other_share - lf);
    assert_eq!(env.subaccount_balance(&deal), 0);
}

#[test]
fn finalize_twice_moves_no_more_funds() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::IncorrectlyConcluded);
    }
    env.advance(PAST_VOTING);
    env.finalize(dispute_id);

    let payer_after = env.balance(payer());
    let recipient_after = env.balance(recipient());
    let subaccount_after = env.subaccount_balance(&deal);

    env.finalize(dispute_id);

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedRefunded);
    assert_eq!(env.balance(payer()), payer_after);
    assert_eq!(env.balance(recipient()), recipient_after);
    assert_eq!(env.subaccount_balance(&deal), subaccount_after);
}

#[test]
fn evidence_is_capped_per_submitter() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);

    for _ in 0..MAX_EVIDENCE_PER_SUBMITTER {
        let result = env.submit_evidence(payer(), dispute_id);
        assert!(
            matches!(result, SubmitEvidenceResult::Ok(_)),
            "submit_evidence: {result:?}"
        );
    }
    let refused = env.submit_evidence(payer(), dispute_id);
    assert!(
        matches!(
            refused,
            SubmitEvidenceResult::Err(EscrowError::TooMuchEvidence { max })
                if max == MAX_EVIDENCE_PER_SUBMITTER
        ),
        "submit_evidence: {refused:?}"
    );

    let other_party = env.submit_evidence(recipient(), dispute_id);
    assert!(
        matches!(other_party, SubmitEvidenceResult::Ok(_)),
        "the cap of one party leaves the other's room untouched: {other_party:?}"
    );
}

#[test]
fn finalize_scores_each_arbitrator_once() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    let [first, second, dissenter] = arbitrators();

    env.advance(PAST_EVIDENCE);
    env.vote(first, dispute_id, Vote::ConcludedCorrectly);
    env.vote(second, dispute_id, Vote::ConcludedCorrectly);
    env.vote(dissenter, dispute_id, Vote::IncorrectlyConcluded);
    env.advance(PAST_VOTING);
    env.finalize(dispute_id);
    env.finalize(dispute_id);

    for (arbitrator, with_majority) in [(first, 1), (second, 1), (dissenter, 0)] {
        let profile = env.arbitrator(arbitrator);
        assert_eq!(profile.disputes_voted, 1, "{arbitrator}");
        assert_eq!(
            profile.disputes_with_majority, with_majority,
            "{arbitrator}"
        );
    }
}

#[test]
fn withdraw_retry_after_ledger_failure_keeps_the_recorded_agreement() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let ledger_controller = Principal::from_slice(&[10, 0, 1]);
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());

    // Both parties agree the deal concluded correctly, but the ledger
    // is down: the agreement is recorded and the payouts fail.
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    env.pic
        .stop_canister(env.ledger.principal(), Some(ledger_controller))
        .expect("stop ledger");
    let failed: WithdrawDisputeResult = env
        .escrow
        .update(
            recipient(),
            "withdraw_dispute",
            (WithdrawDisputeArgs {
                dispute_id,
                proposal: Some(Vote::ConcludedCorrectly),
            },),
        )
        .expect("withdraw_dispute call");
    assert!(matches!(failed, WithdrawDisputeResult::Err(_)));

    // Both then try to flip the agreement before the retry.
    env.pic
        .start_canister(env.ledger.principal(), Some(ledger_controller))
        .expect("start ledger");
    env.propose_withdraw(payer(), dispute_id, Vote::IncorrectlyConcluded);

    let pool = 2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100;
    let fee_per_arbitrator = pool / 3;
    let unused = 2 * reserve - 3 * fee_per_arbitrator;
    let prevailing_share = unused - unused / 2;

    assert_eq!(
        env.deal(deal.id).status,
        DealStatus::ArbitratedSettled,
        "the retry settles the recorded agreement, not the changed proposal"
    );
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - 3 * lf - lf
    );
    assert_eq!(env.subaccount_balance(&deal), 0);
}

/// A dispute whose parties agreed on `ConcludedCorrectly` while the
/// ledger was down, now past the evidence window with the ledger back.
fn agreed_but_unpaid(env: &Env) -> (DealView, DisputeId) {
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    env.pic
        .stop_canister(env.ledger.principal(), Some(env.ledger.controller))
        .expect("stop ledger");
    let failed: WithdrawDisputeResult = env
        .escrow
        .update(
            recipient(),
            "withdraw_dispute",
            (WithdrawDisputeArgs {
                dispute_id,
                proposal: Some(Vote::ConcludedCorrectly),
            },),
        )
        .expect("withdraw_dispute call");
    assert!(matches!(failed, WithdrawDisputeResult::Err(_)));
    env.advance(PAST_EVIDENCE);
    env.settle_sweeps();
    env.start_ledger();
    assert_eq!(env.deal(deal.id).status, DealStatus::Disputed);
    (deal, dispute_id)
}

fn assert_withdrawn_to_recipient(env: &Env, deal: &DealView, dispute_id: DisputeId) {
    let lf = env.ledger.fee;
    let reserves = 2 * deal.fees.dispute_reserve_per_party;
    let fee_per_arbitrator = reserves * u128::from(deal.fees.withdraw_fee_pct) / 100 / 3;
    let unused = reserves - 3 * fee_per_arbitrator;
    assert_eq!(
        env.dispute(dispute_id).outcome,
        Some(DisputeOutcome::Withdrawn {
            agreed: Vote::ConcludedCorrectly
        })
    );
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    assert_eq!(
        env.balance(recipient()),
        RECIPIENT_BALANCE - deal.fees.dispute_reserve_per_party - 2 * lf + AMOUNT + unused
            - unused / 2
            - 4 * lf
    );
    assert_eq!(env.subaccount_balance(deal), 0);
}

#[test]
fn the_sweep_finishes_an_agreed_withdrawal_after_the_evidence_window() {
    let env = Env::new();
    let (deal, dispute_id) = agreed_but_unpaid(&env);

    env.close_round(dispute_id);

    assert_withdrawn_to_recipient(&env, &deal, dispute_id);
}

#[test]
fn a_party_finishes_an_agreed_withdrawal_after_the_evidence_window() {
    let env = Env::new();
    let (deal, dispute_id) = agreed_but_unpaid(&env);

    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);

    assert_withdrawn_to_recipient(&env, &deal, dispute_id);
}

#[test]
fn finalize_finishes_an_agreed_withdrawal_before_the_voting_deadline() {
    let env = Env::new();
    let (deal, dispute_id) = agreed_but_unpaid(&env);

    env.finalize(dispute_id);

    assert_withdrawn_to_recipient(&env, &deal, dispute_id);
}

#[test]
fn finalize_retried_after_a_partial_panel_payout_closes_when_the_ledger_fee_drops() {
    let mut env = Env::with_ledger_on_another_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    // Past the voting deadline the sweep starts the finalize. The
    // ledger stops once it has paid the first arbitrator.
    env.pic.advance_time(PAST_VOTING);
    env.stop_ledger_after_the_first_panel_payout();
    env.settle_sweeps();
    let half_paid = env.dispute(dispute_id);
    assert_ne!(half_paid.phase, DisputePhase::Resolved);
    let paid_at_old_fee = paid_seats(&half_paid);
    assert!((1..3).contains(&paid_at_old_fee), "{paid_at_old_fee}");

    // The ledger comes back with a lower fee.
    let new_fee = old_fee / 2;
    env.ledger.set_transfer_fee(new_fee);
    env.start_ledger();
    env.finalize(dispute_id);

    let pool = 2 * reserve;
    let fee_per_arbitrator = pool / 3;
    let unused = pool - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;
    let panel_fees = paid_at_old_fee * old_fee + (3 - paid_at_old_fee) * new_fee;

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - panel_fees - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    assert_eq!(env.subaccount_balance(&deal), other_share);

    let recipient_after = env.balance(recipient());
    env.finalize(dispute_id);
    assert_eq!(env.balance(recipient()), recipient_after);
    assert_eq!(env.subaccount_balance(&deal), other_share);
}

#[test]
fn withdraw_retried_after_a_partial_panel_payout_leaves_nothing_when_the_ledger_fee_rises() {
    let mut env = Env::with_ledger_on_another_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    // The parties agree; the ledger stops once the first arbitrator
    // has been paid.
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    let message = env
        .pic
        .submit_call(
            env.escrow.canister_id(),
            recipient(),
            "withdraw_dispute",
            encode_one(WithdrawDisputeArgs {
                dispute_id,
                proposal: Some(Vote::ConcludedCorrectly),
            })
            .expect("encode"),
        )
        .expect("submit withdraw_dispute");
    env.stop_ledger_after_the_first_panel_payout();
    let reply = env.pic.await_call(message).expect("escrow reply");
    let stopped: WithdrawDisputeResult = decode_one(&reply).expect("decode");
    assert!(
        matches!(stopped, WithdrawDisputeResult::Err(_)),
        "{stopped:?}"
    );
    let paid_at_old_fee = paid_seats(&env.dispute(dispute_id));
    assert!((1..3).contains(&paid_at_old_fee), "{paid_at_old_fee}");

    // The ledger comes back with a higher fee.
    let new_fee = old_fee * 2;
    env.ledger.set_transfer_fee(new_fee);
    env.start_ledger();
    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    let pool = 2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100;
    let fee_per_arbitrator = pool / 3;
    let unused = 2 * reserve - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;
    let panel_fees = paid_at_old_fee * old_fee + (3 - paid_at_old_fee) * new_fee;

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - panel_fees - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    assert_eq!(env.balance(payer()) - payer_before, other_share - new_fee);
    assert_eq!(env.subaccount_balance(&deal), 0);
}

#[test]
fn finalize_closes_after_a_panel_payout_landed_unanswered_and_the_ledger_fee_dropped() {
    let env = Env::with_ledger_on_the_nns_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    // The first panel transfer lands, but its reply never reaches the
    // escrow: the seat stays unpaid and the transfer stays recorded.
    let finalize_call = (
        payer(),
        "finalize_dispute",
        encode_one(FinalizeDisputeArgs { dispute_id }).expect("encode"),
    );
    let pending = env.leave_unanswered(deal.id, PAST_VOTING, finalize_call);
    assert_eq!(pending.leg, TransferLeg::ArbitratorFee);
    assert_eq!(paid_seats(&env.dispute(dispute_id)), 0);
    land_as_escrow(&env.escrow, &env.ledger, &deal, &pending);

    // The fee drops before the retry, which resends the landed transfer
    // and gets `Duplicate`: that transfer paid the old fee.
    let new_fee = old_fee / 2;
    env.ledger.change_transfer_fee(new_fee);
    let resolved = env.finalize(dispute_id);

    let pool = 2 * reserve;
    let fee_per_arbitrator = pool / 3;
    let unused = pool - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    assert_eq!(env.deal(deal.id).pending_transfer, None);
    assert_eq!(recorded_seat_fee(&resolved, &pending), Some(old_fee));
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - old_fee - 2 * new_fee - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    // The loser's share of the rounding dust does not cover a ledger fee.
    assert_eq!(env.balance(payer()), payer_before);
    assert_eq!(env.subaccount_balance(&deal), other_share);

    let recipient_after = env.balance(recipient());
    env.finalize(dispute_id);
    assert_eq!(env.balance(recipient()), recipient_after);
    assert_eq!(env.balance(payer()), payer_before);
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(env.subaccount_balance(&deal), other_share);
}

#[test]
fn finalize_records_the_new_fee_for_a_panel_payout_that_never_reached_the_ledger() {
    let env = Env::with_ledger_on_the_nns_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    // The first panel transfer meets a stopped ledger and gets no
    // answer, but unlike a lost reply it never lands.
    let finalize_call = (
        payer(),
        "finalize_dispute",
        encode_one(FinalizeDisputeArgs { dispute_id }).expect("encode"),
    );
    let pending = env.leave_unanswered(deal.id, PAST_VOTING, finalize_call);
    assert_eq!(pending.leg, TransferLeg::ArbitratorFee);
    assert_eq!(pending.ledger_fee, Some(old_fee));

    // The fee drops before the retry, whose resend lands as a new
    // transaction: it pays the new fee, not the one recorded with the
    // first attempt.
    let new_fee = old_fee / 2;
    env.ledger.change_transfer_fee(new_fee);
    let resolved = env.finalize(dispute_id);

    let pool = 2 * reserve;
    let fee_per_arbitrator = pool / 3;
    let unused = pool - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).pending_transfer, None);
    assert_eq!(recorded_seat_fee(&resolved, &pending), Some(new_fee));
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - 3 * new_fee - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    assert_eq!(env.balance(payer()), payer_before);
    assert_eq!(env.subaccount_balance(&deal), other_share);
}

#[test]
fn withdraw_leaves_nothing_after_a_panel_payout_landed_unanswered_and_the_ledger_fee_rose() {
    let env = Env::with_ledger_on_the_nns_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    // The parties agree; the first panel transfer lands, but its reply
    // never reaches the escrow.
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    let agree_call = (
        recipient(),
        "withdraw_dispute",
        encode_one(WithdrawDisputeArgs {
            dispute_id,
            proposal: Some(Vote::ConcludedCorrectly),
        })
        .expect("encode"),
    );
    let pending = env.leave_unanswered(deal.id, Duration::ZERO, agree_call);
    assert_eq!(pending.leg, TransferLeg::ArbitratorFee);
    assert_eq!(paid_seats(&env.dispute(dispute_id)), 0);
    land_as_escrow(&env.escrow, &env.ledger, &deal, &pending);

    // The fee rises before the retry. Recording the new fee for the
    // landed transfer would deduct too much from the winner and leave
    // the difference in the subaccount.
    let new_fee = old_fee * 2;
    env.ledger.change_transfer_fee(new_fee);
    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    let pool = 2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100;
    let fee_per_arbitrator = pool / 3;
    let unused = 2 * reserve - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    let resolved = env.dispute(dispute_id);
    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    assert_eq!(recorded_seat_fee(&resolved, &pending), Some(old_fee));
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - old_fee - 2 * new_fee - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    assert_eq!(env.balance(payer()) - payer_before, other_share - new_fee);
    assert_eq!(env.subaccount_balance(&deal), 0);
}

#[test]
fn finalize_with_a_free_panel_charges_no_panel_ledger_fees() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let mut config: Config = env
        .escrow
        .query(admin(), "config", ())
        .expect("config query");
    config.dispute_config.arbitration_fee_bps = 0;
    config.dispute_config.arbitration_min_fee = 0;
    let updated: UpdateConfigResult = env
        .escrow
        .update(admin(), "update_config", (config,))
        .expect("update_config call");
    assert!(matches!(updated, UpdateConfigResult::Ok), "{updated:?}");

    let deal = env.funded_deal();
    assert_eq!(deal.fees.dispute_reserve_per_party, 0);
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    env.advance(PAST_VOTING);
    env.finalize(dispute_id);

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    assert_eq!(env.balance(recipient()) - recipient_before, AMOUNT - lf);
    assert_eq!(env.subaccount_balance(&deal), 0);
}

/// Past the 30-day expiry `funded_deal_with` sets.
const PAST_DEAL_EXPIRY: Duration = Duration::from_hours(31 * 24);

#[test]
fn refund_to_payer_policy_refunds_when_both_parties_stay_silent() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let deal = env.funded_deal_with(Some(ExpiryPolicy::RefundToPayer));
    assert_eq!(deal.expiry_policy, ExpiryPolicy::RefundToPayer);
    let reserve = deal.fees.dispute_reserve_per_party;
    let payer_before = env.balance(payer());
    let recipient_before = env.balance(recipient());

    env.advance(PAST_DEAL_EXPIRY);
    env.settle_sweeps();
    for _ in 0..2 {
        env.process_expired();
        let refunded = env.deal(deal.id);
        assert_eq!(refunded.status, DealStatus::Aborted);
        assert_eq!(
            env.balance(payer()) - payer_before,
            AMOUNT - deal.fees.escrow_fee + reserve - lf
        );
        assert_eq!(env.balance(recipient()) - recipient_before, reserve - lf);
        assert_eq!(env.subaccount_balance(&deal), deal.fees.escrow_fee);
    }
}

#[test]
fn open_dispute_policy_opens_a_dispute_when_the_payer_stays_silent() {
    let env = Env::new();
    let deal = env.funded_deal_with(Some(ExpiryPolicy::OpenDispute));
    let yes: SignDealResult = env
        .escrow
        .update(
            recipient(),
            "sign_yes",
            (FundDealArgs { deal_id: deal.id },),
        )
        .expect("sign_yes call");
    assert!(matches!(yes, SignDealResult::Ok(_)));
    let recipient_before = env.balance(recipient());

    env.advance(PAST_DEAL_EXPIRY);
    env.settle_sweeps();
    env.process_expired();
    let disputed = env.deal(deal.id);
    assert_eq!(disputed.status, DealStatus::Disputed);
    assert!(disputed.dispute.is_some());
    assert_eq!(
        env.balance(recipient()),
        recipient_before,
        "nothing is paid out while the panel decides"
    );

    // A second sweep leaves the open dispute alone.
    env.process_expired();
    assert_eq!(env.deal(deal.id).dispute, disputed.dispute);
}

#[test]
fn deals_disputes_and_arbitrators_survive_an_upgrade_and_the_sweep_still_runs() {
    let env = Env::new();
    let disputed = env.funded_deal();
    let dispute_id = env.open_dispute(disputed.id);
    let expiring = env.funded_deal_with(Some(ExpiryPolicy::RefundToPayer));
    let snapshot = || {
        (
            format!("{:?}", env.deal(disputed.id)),
            format!("{:?}", env.deal(expiring.id)),
            format!("{:?}", env.dispute(dispute_id)),
            format!("{:?}", arbitrators().map(|a| env.arbitrator(a))),
            // Read from the indexes, which live in stable memory too.
            format!("{:?}", env.my_deals(recipient())),
            format!("{:?}", env.my_disputes(arbitrators()[0])),
            format!("{:?}", env.tokens_owned_by(payer())),
        )
    };
    let before = snapshot();
    let ids = |deals: Vec<DealView>| deals.into_iter().map(|d| d.id).collect::<Vec<_>>();
    let mut listed = ids(env.my_deals(recipient()));
    listed.sort_unstable();
    assert_eq!(listed, vec![disputed.id, expiring.id]);
    assert_eq!(env.my_disputes(arbitrators()[0]).len(), 1);
    assert_eq!(env.tokens_owned_by(payer()), vec![Nat::from(2_u64)]);

    // Twice: a canister that was itself upgraded upgrades just as well.
    env.upgrade();
    env.upgrade();

    assert_eq!(snapshot(), before);

    // The ID counters survived, and so did the configuration: the test
    // ledger is still allowed, or `create_deal` would refuse it.
    let next = env.funded_deal();
    assert_eq!(next.id, expiring.id + 1);
    assert_eq!(env.open_dispute(next.id), dispute_id + 1);

    // The expiry sweep `post_upgrade` re-armed settles the expired deal
    // on its own, without a call to `process_expired_deals`.
    env.advance(PAST_DEAL_EXPIRY);
    env.settle_sweeps();
    assert_eq!(env.deal(expiring.id).status, DealStatus::Aborted);
}

#[test]
fn votes_stay_hidden_until_the_dispute_is_resolved() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    let [first, second, third] = arbitrators();
    let seat = |principal: Principal| {
        env.dispute(dispute_id)
            .panel
            .iter()
            .position(|m| m.principal == principal)
            .expect("arbitrator on the panel")
    };
    let only = |at: usize, vote: Vote| {
        let mut expected = vec![None, None, None];
        expected[at] = Some(vote);
        expected
    };

    env.advance(PAST_EVIDENCE);
    let cast = env.vote(first, dispute_id, Vote::ConcludedCorrectly);
    assert_eq!(
        votes(&cast),
        only(seat(first), Vote::ConcludedCorrectly),
        "the reply to cast_vote shows only the caller's vote"
    );
    env.vote(second, dispute_id, Vote::IncorrectlyConcluded);

    // An arbitrator sees only their own vote, one who has not voted sees none.
    assert_eq!(
        votes(&env.dispute_as(second, dispute_id)),
        only(seat(second), Vote::IncorrectlyConcluded)
    );
    assert_eq!(
        votes(&env.dispute_as(third, dispute_id)),
        vec![None, None, None]
    );
    // The parties see the panel but no vote, in every view.
    for party in [payer(), recipient()] {
        let view = env.dispute_as(party, dispute_id);
        assert_eq!(view.panel.len(), 3);
        assert_eq!(votes(&view), vec![None, None, None]);
        let listed = env.my_disputes(party);
        let mine = listed
            .iter()
            .find(|d| d.id == dispute_id)
            .expect("dispute listed for a party");
        assert_eq!(votes(mine), vec![None, None, None]);
    }
    let listed = env.my_disputes(first);
    let mine = listed
        .iter()
        .find(|d| d.id == dispute_id)
        .expect("dispute listed for its arbitrator");
    assert_eq!(votes(mine), only(seat(first), Vote::ConcludedCorrectly));

    env.vote(third, dispute_id, Vote::ConcludedCorrectly);
    env.advance(PAST_VOTING);
    let resolved = env.finalize(dispute_id);
    assert_eq!(resolved.phase, DisputePhase::Resolved);

    let mut all = vec![None, None, None];
    all[seat(first)] = Some(Vote::ConcludedCorrectly);
    all[seat(second)] = Some(Vote::IncorrectlyConcluded);
    all[seat(third)] = Some(Vote::ConcludedCorrectly);
    assert_eq!(votes(&resolved), all, "finalize replies with every vote");
    for viewer in [payer(), recipient(), first, second, third] {
        assert_eq!(votes(&env.dispute_as(viewer, dispute_id)), all);
    }
}

#[test]
fn the_panel_reads_the_deal_it_judges_and_other_arbitrators_do_not() {
    let env = Env::new();
    let deal = env.funded_deal();
    env.open_dispute(deal.id);
    env.register_arbitrator(spare_arbitrators()[0]);

    let read = |caller: Principal| -> GetDealResult {
        env.escrow
            .query(caller, "get_deal", (deal.id,))
            .expect("get_deal call")
    };
    for arbitrator in arbitrators() {
        match read(arbitrator) {
            GetDealResult::Ok(view) => assert_eq!(view.amount, AMOUNT),
            GetDealResult::Err(e) => panic!("panel member {arbitrator}: {e:?}"),
        }
    }
    assert!(matches!(
        read(spare_arbitrators()[0]),
        GetDealResult::Err(EscrowError::NotAuthorised)
    ));
}

#[test]
fn an_expired_deal_waits_for_arbitrators_and_keeps_its_panel_size() {
    // Three arbitrators are registered; the deal asks for a panel of 5.
    let env = Env::new();
    let deal = env.funded_deal_with_panel(Some(5), Some(ExpiryPolicy::OpenDispute));
    let yes: SignDealResult = env
        .escrow
        .update(
            recipient(),
            "sign_yes",
            (FundDealArgs { deal_id: deal.id },),
        )
        .expect("sign_yes call");
    assert!(matches!(yes, SignDealResult::Ok(_)), "{yes:?}");
    let held = env.subaccount_balance(&deal);

    env.advance(PAST_DEAL_EXPIRY);
    env.settle_sweeps();
    assert!(!env.process_expired().contains(&deal.id));
    let waiting = env.deal(deal.id);
    assert_eq!(waiting.status, DealStatus::Funded);
    assert_eq!(waiting.dispute, None);
    let since_ns = waiting
        .awaiting_arbitrators_since_ns
        .expect("marked as waiting for arbitrators");
    assert_eq!(waiting.updated_at_ns, Some(since_ns));
    assert_eq!(waiting.updated_by, Some(env.escrow.canister_id()));
    assert_eq!(env.subaccount_balance(&waiting), held, "nothing moves");

    // Later sweeps keep the time of the first attempt.
    env.advance(Duration::from_mins(10));
    env.settle_sweeps();
    env.process_expired();
    assert_eq!(
        env.deal(deal.id).awaiting_arbitrators_since_ns,
        Some(since_ns)
    );

    // Two more arbitrators make five: the next sweep opens the dispute
    // with the panel the deal asked for.
    for arbitrator in spare_arbitrators() {
        env.register_arbitrator(arbitrator);
    }
    assert!(env.process_expired().contains(&deal.id));
    let disputed = env.deal(deal.id);
    assert_eq!(disputed.status, DealStatus::Disputed);
    assert_eq!(disputed.awaiting_arbitrators_since_ns, None);
    let dispute = env.dispute(disputed.dispute.expect("dispute id"));
    assert_eq!(dispute.panel.len(), 5);
}

#[test]
fn only_the_parties_and_the_panel_may_finalize_a_dispute() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    env.advance(PAST_VOTING);
    env.settle_sweeps();

    // A stranger learns nothing about the dispute, whatever its phase.
    let stranger = Principal::from_slice(&[77]);
    let refused: FinalizeDisputeResult = env
        .escrow
        .update(
            stranger,
            "finalize_dispute",
            (FinalizeDisputeArgs { dispute_id },),
        )
        .expect("finalize_dispute call");
    assert!(
        matches!(
            refused,
            FinalizeDisputeResult::Err(EscrowError::NotAuthorised)
        ),
        "{refused:?}"
    );

    // An arbitrator on the panel may.
    let finalized: FinalizeDisputeResult = env
        .escrow
        .update(
            arbitrators()[0],
            "finalize_dispute",
            (FinalizeDisputeArgs { dispute_id },),
        )
        .expect("finalize_dispute call");
    match finalized {
        FinalizeDisputeResult::Ok(view) => assert_eq!(view.phase, DisputePhase::Resolved),
        FinalizeDisputeResult::Err(e) => panic!("finalize_dispute: {e:?}"),
    }
}
