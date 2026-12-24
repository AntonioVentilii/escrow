//! The records that keep a transfer from being paid twice, as v0.0.14 wrote
//! them. Under an `opt` field, or in a list, a record the new code cannot
//! decode does not stop an upgrade: it reads as `None`, or fails later. A
//! failure here means that. Change the type, never these bytes.

use candid::{decode_one, CandidType, Deserialize};

use super::{deal::PendingPayout, dispute::PanelMember, ledger_types::PendingTransfer};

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

fn decode_all<T: CandidType + for<'de> Deserialize<'de>>(hex: &str) -> Vec<T> {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hexadecimal"))
        .collect();
    let records: Vec<Option<T>> = decode_one(&bytes).expect("a list of records");
    records
        .into_iter()
        .map(|record| record.expect("a stored record is lost"))
        .collect()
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
