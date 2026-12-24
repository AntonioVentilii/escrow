//! Disputes from a funded deal to the last payout, on a real ICRC-1 /
//! ICRC-2 ledger in pocket-ic.
//!
//! A funded bound deal holds `amount + 2 * reserve` in its subaccount. The
//! panel is paid out of the two reserves, never out of `amount`, and
//! whatever reserve the panel does not take goes back to the parties.

mod expiry;
mod proceedings;
mod verdict;
mod withdrawal;

use core::time::Duration;
use std::sync::Arc;

use candid::{Nat, Principal};
use escrow::{
    api::{
        admin::{
            params::AdminRegisterArbitratorArgs,
            results::{AdminRegisterArbitratorResult, UpdateConfigResult},
        },
        deals::{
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
        dispute::{DisputeId, DisputePhase, Vote},
        ledger_types::{Account, PendingTransfer},
        state::Config,
    },
};
use pocket_ic::{PocketIc, PocketIcBuilder};

use crate::utils::{
    icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{tick_until, PicCanister, PicCanisterBuilder, PicCanisterTrait},
    setup::{admin, payer, recipient, CREATION_FEE, INITIAL_BALANCE},
    unanswered::{self},
};

const AMOUNT: u128 = 1_000_000_000;

/// Default evidence window (3 days) and voting window (2 days), plus a margin.
const PAST_EVIDENCE: Duration = Duration::from_mins(3 * 1_440 + 1);

const PAST_VOTING: Duration = Duration::from_mins(2 * 1_440 + 1);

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
            .with_initial_balance(payer(), INITIAL_BALANCE)
            .with_initial_balance(recipient(), INITIAL_BALANCE);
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

    /// Changes the configuration of the escrow, as its controller.
    fn configure(&self, change: impl FnOnce(&mut Config)) {
        let escrow = &self.escrow;
        let mut config: Config = escrow.query(admin(), "config", ()).expect("config");
        change(&mut config);
        let updated: UpdateConfigResult = escrow
            .update(admin(), "update_config", (config,))
            .expect("update_config call");
        assert!(matches!(updated, UpdateConfigResult::Ok), "{updated:?}");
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
        tick_until(&self.pic, || {
            arbitrators().iter().any(|a| self.balance(*a) > 0)
        });
        self.ledger.stop();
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

/// Past the 30-day expiry `funded_deal_with` sets.
const PAST_DEAL_EXPIRY: Duration = Duration::from_hours(31 * 24);
