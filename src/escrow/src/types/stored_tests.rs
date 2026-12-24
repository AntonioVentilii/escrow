//! A deal, a dispute and the records that keep a transfer from being paid
//! twice, as v0.0.14 wrote them. An `opt` field that was renamed, or that the
//! new code cannot decode, does not stop an upgrade: it reads as `None`. In a
//! list it fails only when read. A failure here means that. Change the type,
//! never these bytes.

use candid::{decode_one, CandidType, Deserialize};

use super::{
    deal::{Deal, PendingPayout},
    dispute::{Dispute, PanelMember},
    ledger_types::PendingTransfer,
};

/// A [`Deal`] with every `opt` field filled.
const DEAL: &str =
    "4449444c186c21dbb70178b2ceef2f01f6c8f58101029b81f6810103f985aea10104f0d3e5b10205cec4e1f002\
     069ca687bd0308f4d9fac20309efcee780040aedfee29d040da991f8b20402d9f78b9a05038dc6e9f90502e7d6\
     83a6060e8eaed9d0066886aae9ef060fabe4af91070ff0c1a3b20709d28787d40710928ab3e0070ffaacbbe007\
     78d583acae090290f8aef6090cd396cbc80a11bdeed1ce0a0fceddf7f20a10849ec4da0b02cb8788e30b02d5a7\
     ebea0b03d8a38ca80d7dc6c2b7be0e78febbf2b30f176b0a80a2b72a7ff78dabcb027fb1d3bf99037f9fa58dca\
     057f9ef7d6a9087f84a6fb9e0a7ff1cc9da00c7fc8bbeff50d7fefafe6980f7fd990eda70f7f6e786e686c03c2\
     95a993017bcbe4fdc70471d8def6f60e716b01abacb08403686e076c02a083c2f20d01f38281890f7d6e796b03\
     9ef7d6a9087f87f3a58e0a7fb780f7c90f7f6e0b6c0298abec81010cf2afa8c8040c6e716c05cca5a6c2067de6\
     8d82d7087df38382fc0c79c6a5c4d50d7db9a2daec0e7d6d7b6e7d6b03e188017f87c28f027fedd49e187f6e12\
     6c07fbca0113ce97c90215eaca8a9e0416f5ffece6077df0e2cb820b0f82f3f3910c78d8a38ca80d7d6c02b3b0\
     dac30368ad86ca8305146e0e6b0fb28ce6687fdf87c07f7fd4c8ba8c027fb4e785be027fb5c6f7f1037fc7c6cc\
     b2047f839bfedf057faa9c9ca8067fcfebf5e9067fb88ba1ad077fb9dbd495087fbaaaedb5097ff6c9a6ba0b7f\
     deddf0ae0e7f82a1d5f70f7f6e136b03f7f8c72e7fbaf094d6037fa2e5d7ab0d7f010001000000000000000501\
     0700000000000000010101010801540154000101030101130103000000010101017401016e0e12100000000f11\
     010900000000000000010101020104000000000000000106010101010a010c0100011403000000000000000115\
     0000000000000001016301010102000d0101010100050106040000000000000003010b01010d00000000000000\
     0108000000000000000101010102050000000000000000";

/// A [`Dispute`] with every `opt` field filled, one paid seat and one piece
/// of evidence.
const DISPUTE: &str =
    "4449444c126c0fdbb70178a1a0bae00101ff94cfe60203edb1c9ce0468f4dbeea60578fb93c0b30578d787b4f3\
     0804d8ecb7d40a09c6f2e2980b7d84f6c9ea0b0abbd0a48f0c0dceadde8f0c789daea0e60c01a4eabb990d7892\
     f1bede0d0e6e026b03a7acaca2017fe4dfdf8f047ffeb18eb10f7f6e7d6d056c058dcbc6e60178c9c9d8c50268\
     f2afa8c80406beeb83920d06f8ea93f60e076e716e086d7b6d686d0b6c05ae9db1900168ea99cff20401bdeed1\
     ce0a03a9c8d3b40c039edfeca60e0c6e786b03f7fffac0067fc7f1a0c9097f98f088b30e7f6e0f6b04f78dabcb\
     021084d8a4920711e0e4b3fd0710d990eda70f106c03a0ad0179dab7017984909ba507796c01b89dac94060201\
     0001000000000000000102010c0101010500000000000000030000000000000001090000000000000001010101\
     016e01017501010a010101050b0101010401010107010801060000000000000001020000000000000001020400\
     000000000000010102";

/// One [`PendingTransfer`] for each `TransferLeg`, with every field filled.
const TRANSFERS: &str =
    "4449444c096d016e026c07fbca0103ce97c90206eaca8a9e0407f5ffece6077df0e2cb820b0882f3f3910c78d8\
     a38ca80d7d6c02b3b0dac30368ad86ca8305046e056d7b6b0fb28ce6687fdf87c07f7fd4c8ba8c027fb4e785be\
     027fb5c6f7f1037fc7c6ccb2047f839bfedf057faa9c9ca8067fcfebf5e9067fb88ba1ad077fb9dbd495087fba\
     aaedb5097ff6c9a6ba0b7fdeddf0ae0e7f82a1d5f70f7f6e036e7d01000f010101020000010101010005010604\
     0000000000000003010101020005010101010005010604000000000000000301010102000e0101010100050106\
     040000000000000003010101020003010101010005010604000000000000000301010102000801010101000501\
     06040000000000000003010101020006010101010005010604000000000000000301010102000d010101010005\
     0106040000000000000003010101020002010101010005010604000000000000000301010102000a0101010100\
     050106040000000000000003010101020004010101010005010604000000000000000301010102000b01010101\
     0005010604000000000000000301010102000c0101010100050106040000000000000003010101020007010101\
     010005010604000000000000000301010102000101010101000501060400000000000000030101010200090101\
     010100050106040000000000000003";

/// One [`PendingPayout`] for each status a payout ends in.
const PAYOUTS: &str =
    "4449444c046d016e026c02a083c2f20d03f38281890f7d6b0a80a2b72a7ff78dabcb027fb1d3bf99037f9fa58d\
     ca057f9ef7d6a9087f84a6fb9e0a7ff1cc9da00c7fc8bbeff50d7fefafe6980f7fd990eda70f7f010005010907\
     010107010807010607010407";

/// One paid [`PanelMember`] for each `Vote`.
const SEATS: &str =
    "4449444c076d016e026c05ae9db1900168ea99cff20403bdeed1ce0a05a9c8d3b40c059edfeca60e066e046b03\
     a7acaca2017fe4dfdf8f047ffeb18eb10f7f6e7d6e780100030101010101020103010401020000000000000001\
     01010101000103010401020000000000000001010101010101030104010200000000000000";

fn decode<T: CandidType + for<'de> Deserialize<'de>>(hex: &str) -> T {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hexadecimal"))
        .collect();
    decode_one(&bytes).expect("a stored value")
}

fn decode_all<T: CandidType + for<'de> Deserialize<'de>>(hex: &str) -> Vec<T> {
    decode::<Vec<Option<T>>>(hex)
        .into_iter()
        .map(|record| record.expect("a stored record is lost"))
        .collect()
}

#[test]
fn a_stored_deal_loses_no_field() {
    let deal: Deal = decode(DEAL);
    assert_eq!(deal.unreturned_create_deposit, Some(20));
    assert!(deal.pending_payout.is_some() && deal.pending_transfer.is_some());
    assert!(deal.funding_tx.is_some() && deal.payout_tx.is_some() && deal.refund_tx.is_some());
    assert!(deal.payer.is_some() && deal.recipient.is_some() && deal.claim_code.is_some());
    assert!(deal.funded_at_ns.is_some() && deal.settled_at_ns.is_some());
    assert!(deal.refunded_at_ns.is_some() && deal.updated_at_ns.is_some());
    assert!(deal.updated_by.is_some() && deal.awaiting_arbitrators_since_ns.is_some());
    assert!(deal.dispute.is_some() && deal.panel_size.is_some());
    let metadata = deal.metadata.expect("the metadata");
    assert!(metadata.title.is_some() && metadata.note.is_some());
}

#[test]
fn a_stored_dispute_loses_no_field() {
    let dispute: Dispute = decode(DISPUTE);
    assert_eq!(dispute.unused_reserve_refund_tx, Some(12));
    assert!(dispute.outcome.is_some());
    assert!(dispute.payer_withdraw_proposal.is_some());
    assert!(dispute.recipient_withdraw_proposal.is_some());
    assert_eq!(dispute.panel.len(), 1);
    assert_eq!(dispute.replaced_arbitrators.len(), 1);
    let [evidence] = dispute.evidence.as_slice() else {
        panic!("one piece of evidence: {:?}", dispute.evidence)
    };
    assert!(evidence.note.is_some() && evidence.artefact_url.is_some());
    assert!(evidence.artefact_sha256.is_some());
}

#[test]
fn a_stored_transfer_of_every_leg_is_still_read() {
    let transfers = decode_all::<PendingTransfer>(TRANSFERS);
    assert_eq!(transfers.len(), 15);
    for (transfer, code) in transfers.iter().zip(1..) {
        assert_eq!(transfer.leg.code(), code);
        assert!(transfer.from.is_some());
        assert_eq!((transfer.amount, transfer.created_at_time), (3, 4));
        assert_eq!(transfer.deal_balance_before, 5);
        assert_eq!(transfer.ledger_fee, Some(6));
    }
}

#[test]
fn a_stored_payout_of_every_outcome_is_still_read() {
    let payouts = decode_all::<PendingPayout>(PAYOUTS);
    assert_eq!(payouts.len(), 5);
    assert!(payouts.iter().all(|payout| payout.first_tx == 7));
}

#[test]
fn a_stored_seat_is_still_read_as_paid() {
    let seats = decode_all::<PanelMember>(SEATS);
    assert_eq!(seats.len(), 3);
    for seat in &seats {
        assert!(seat.vote.is_some());
        assert_eq!((seat.paid_at_ns, seat.payout_tx), (Some(2), Some(3)));
        assert_eq!(seat.payout_ledger_fee, Some(4));
    }
}
