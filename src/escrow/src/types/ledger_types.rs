use candid::{CandidType, Deserialize, Int, Nat, Principal};

#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub owner: Principal,
    pub subaccount: Option<Vec<u8>>,
}

impl Account {
    /// The default account of `owner`: no subaccount.
    #[must_use]
    pub const fn of(owner: Principal) -> Self {
        Self {
            owner,
            subaccount: None,
        }
    }
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct TransferArg {
    pub from_subaccount: Option<Vec<u8>>,
    pub to: Account,
    pub amount: Nat,
    pub fee: Option<Nat>,
    pub memo: Option<Vec<u8>>,
    pub created_at_time: Option<u64>,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct TransferFromArgs {
    pub spender_subaccount: Option<Vec<u8>>,
    pub from: Account,
    pub to: Account,
    pub amount: Nat,
    pub fee: Option<Nat>,
    pub memo: Option<Vec<u8>>,
    pub created_at_time: Option<u64>,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub enum TransferError {
    BadFee { expected_fee: Nat },
    BadBurn { min_burn_amount: Nat },
    InsufficientFunds { balance: Nat },
    TooOld,
    CreatedInFuture { ledger_time: u64 },
    Duplicate { duplicate_of: Nat },
    TemporarilyUnavailable,
    GenericError { error_code: Nat, message: String },
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub enum TransferFromError {
    BadFee { expected_fee: Nat },
    BadBurn { min_burn_amount: Nat },
    InsufficientFunds { balance: Nat },
    InsufficientAllowance { allowance: Nat },
    TooOld,
    CreatedInFuture { ledger_time: u64 },
    Duplicate { duplicate_of: Nat },
    TemporarilyUnavailable,
    GenericError { error_code: Nat, message: String },
}

/// A value in an ICRC-1 `icrc1_metadata` entry.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub enum MetadataValue {
    Nat(Nat),
    Int(Int),
    Text(String),
    Blob(Vec<u8>),
}

/// Which transfer of the canister a ledger transaction is.
///
/// Its code opens the memo of the transaction, so whoever reads the
/// ledger sees the deal and the step a transaction belongs to. The
/// same economic leg keeps the same code whichever flow sends it (a
/// tip refunded by the expiry sweep or by `reclaim_deal`), so a retry
/// from either flow resends the same recorded transaction
/// (`Deal.pending_transfer`).
#[derive(CandidType, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferLeg {
    /// The creator's deposit into the deal subaccount at `create_deal`.
    CreatorDeposit,
    /// The creation fee pulled into the treasury at `create_deal`.
    CreationFee,
    /// The creator's deposit sent back when the creation fee could not
    /// be pulled.
    CreatorDepositReturn,
    /// The counterparty's deposit at `consent_deal`.
    CounterpartyDeposit,
    /// What the recipient receives when the deal settles.
    SettlementPayout,
    /// The payer's reserve sent back when the deal settles.
    SettlementReserveReturn,
    /// What the payer receives when the deal is refunded or aborted.
    RefundPayout,
    /// The recipient's reserve sent back when the deal is refunded or
    /// aborted.
    RefundReserveReturn,
    /// The payer's deposit sent back when a `Created` deal is
    /// cancelled or rejected.
    PayerDepositReturn,
    /// The recipient's reserve sent back when a `Created` deal is
    /// cancelled or rejected.
    RecipientDepositReturn,
    /// One panel member's share of the arbitration fee.
    ArbitratorFee,
    /// The non-prevailing party's share of the reserve the panel was
    /// not paid.
    UnusedReserveReturn,
    /// What the prevailing party receives when a dispute resolves.
    DisputePayout,
    /// What a concluded deal left in its subaccount, moved to the
    /// treasury.
    EscrowFeeCollection,
    /// A controller's withdrawal from the treasury.
    TreasuryWithdrawal,
}

impl TransferLeg {
    /// The first byte of the memo. Never renumber a leg: the code is
    /// written on the ledger for good.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::CreatorDeposit => 1,
            Self::CreationFee => 2,
            Self::CreatorDepositReturn => 3,
            Self::CounterpartyDeposit => 4,
            Self::SettlementPayout => 5,
            Self::SettlementReserveReturn => 6,
            Self::RefundPayout => 7,
            Self::RefundReserveReturn => 8,
            Self::PayerDepositReturn => 9,
            Self::RecipientDepositReturn => 10,
            Self::ArbitratorFee => 11,
            Self::UnusedReserveReturn => 12,
            Self::DisputePayout => 13,
            Self::EscrowFeeCollection => 14,
            Self::TreasuryWithdrawal => 15,
        }
    }
}

/// A transfer of a deal that was sent but whose outcome the canister
/// has not stored yet: everything that makes a resend the same ledger
/// transaction, so the ledger answers `Duplicate` if it landed. See
/// `ledger::send_deal_transfer`.
#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PendingTransfer {
    pub leg: TransferLeg,
    /// The account pulled from with `icrc2_transfer_from`, into the
    /// deal subaccount. `None` for a transfer out of the deal
    /// subaccount.
    pub from: Option<Account>,
    pub to: Account,
    pub amount: u128,
    /// Taken when the leg was first attempted, in nanoseconds since
    /// the epoch.
    pub created_at_time: u64,
    /// The deal subaccount balance read right before the first
    /// attempt. Once the ledger can no longer answer `Duplicate`, it
    /// tells whether that attempt landed
    /// (`ledger::recorded_transfer_landed`).
    pub deal_balance_before: u128,
    /// The ledger fee read for the first attempt, kept for a leg whose
    /// flow accounts for the fee each transfer paid (the panel
    /// payouts of a dispute): a resend that the ledger answers with
    /// `Duplicate` paid the fee of that attempt, not the one read
    /// for the resend. `None` for the other legs, and for a record
    /// written before the field existed.
    pub ledger_fee: Option<u128>,
}
