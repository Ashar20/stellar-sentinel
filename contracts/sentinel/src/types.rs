//! Everything Sentinel stores, signs, returns or emits: errors, rules, state, quotes, policies,
//! configuration, storage keys and events.

use soroban_sdk::{contracterror, contractevent, contracttype, Address, BytesN, String};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum Error {
    AlreadyOpen = 1,
    NotOpen = 2,
    BadSettings = 3,
    NoGuardian = 4,
    GuardianNotStaked = 5,
    PositionHealthy = 6,
    PositionUnhealthy = 7,
    NothingToRepay = 8,
    DailyCapReached = 9,
    NoPrice = 10,
    StalePrice = 11,
    NotFlagged = 12,
    GraceNotOver = 13,
    BadAmount = 14,
    Flagged = 15,
    StillLocked = 16,
    BufferTooSmall = 17,
    NotOwner = 18,
    PolicyActive = 19,
    PolicyExpired = 20,
    PolicyNotEnded = 21,
    QuoteExpired = 22,
    QuoteReplayed = 23,
    NoPubkey = 24,
    BondTooSmall = 25,
    DeadlineTooShort = 26,
    BadTerm = 27,
    AdvanceOutstanding = 28,
    NotYourPolicy = 29,
    MemoTooLong = 30,
}

/// Rules the owner sets for their position.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Settings {
    pub pool: Address,
    /// Price feed used for the health check (SEP-40 `lastprice`).
    pub feed: Address,
    /// Asset that is borrowed and repaid, also the asset of the rescue buffer.
    pub debt_asset: Address,
    /// A rescue may only run when health is below this (scaled 1e7, 1.3 = 13_000_000).
    pub trigger_hf: i128,
    /// A rescue repays just enough to reach this health (scaled 1e7).
    pub target_hf: i128,
    /// Most the guardian may repay per UTC day, in debt asset units.
    pub daily_cap: i128,
    /// Guardian fee on each repaid amount, in basis points.
    pub fee_bps: u32,
    /// Oldest price (seconds) the health check accepts.
    pub max_price_age: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct State {
    pub buffer: i128,
    /// Start of the current 24 h spending window (0 = none yet).
    pub window_start: u64,
    pub spent: i128,
    pub flagged_at: u64,
    /// Last time the position was seen below the trigger while the guardian could have rescued it.
    pub seen_at: u64,
    /// Advance (guardian funds used in a rescue) the owner still owes, and to whom.
    pub owed: i128,
    pub owed_to: Option<Address>,
}

/// What a guardian signs and an owner buys.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Quote {
    pub guardian: Address,
    /// Paid by the owner to the guardian when the policy is bought (stake token units).
    pub premium: i128,
    /// Stake the guardian locks for the term; the slash is taken from it.
    pub bond: i128,
    /// Most guardian money that may be outstanding as an advance (debt asset units).
    pub advance_cap: i128,
    /// Seconds the guardian has to rescue after the position is flagged.
    pub deadline_secs: u64,
    /// Seconds the policy lasts.
    pub term_secs: u64,
    /// Latest ledger time at which this quote may be bought.
    pub expiry: u64,
    pub nonce: u64,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Policy {
    pub guardian: Address,
    pub premium: i128,
    pub bond: i128,
    pub advance_cap: i128,
    pub deadline_secs: u64,
    pub expires_at: u64,
}

/// What a rescue would do right now (used by `rescue` and by guardians deciding whether to act).
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RescuePlan {
    pub hf_before: i128,
    pub total: i128,
    pub from_buffer: i128,
    /// Part of `total` the guardian would put up from its own funds.
    pub advance: i128,
    /// Fee the guardian would earn, paid from the buffer.
    pub fee: i128,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub stake_token: Address,
    /// Smallest bond a quote may carry.
    pub min_stake: i128,
    /// Share of the bond taken on a slash, in basis points (10_000 = the whole bond).
    pub slash_bps: u32,
    /// Shortest rescue deadline a quote may carry.
    pub min_deadline_secs: u64,
    /// The one Blend pool and price feed every owner of this contract uses. They are fixed at
    /// deployment so one owner cannot point their rules at a feed that overstates their collateral
    /// (each owner's vault borrows against this pool and is priced by this feed).
    pub pool: Address,
    pub feed: Address,
    /// Code of the vault contract that Sentinel deploys, one per owner.
    pub vault_wasm: BytesN<32>,
}

#[contracttype]
pub(crate) enum Key {
    Config,
    /// The vault that holds this owner's Blend position.
    Vault(Address),
    Settings(Address),
    State(Address),
    Policy(Address),
    Stake(Address),
    /// Stake currently locked as bonds.
    Locked(Address),
    /// Key the guardian signs quotes with.
    Pubkey(Address),
    Nonce(Address, u64),
}

#[contractevent]
pub struct PolicyBought {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub premium: i128,
    pub bond: i128,
    pub advance_cap: i128,
    pub deadline_secs: u64,
    pub expires_at: u64,
}

#[contractevent]
pub struct PolicyEnded {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
}

#[contractevent]
pub struct Rescued {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub repaid: i128,
    pub fee: i128,
    /// Part of `repaid` that came from the guardian's own funds.
    pub advanced: i128,
    pub hf_before: i128,
    pub hf_after: i128,
}

#[contractevent]
pub struct Slashed {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub amount: i128,
}

#[contractevent]
pub struct Flagged {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub hf: i128,
    /// Ledger time after which the guardian can be slashed if the position is still unhealthy.
    pub slashable_at: u64,
}

#[contractevent]
pub struct AdvanceRepaid {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub amount: i128,
    pub still_owed: i128,
}

/// The guardian's own record of a decision (act, refuse, wait), for the public audit trail.
#[contractevent]
pub struct Decision {
    #[topic]
    pub owner: Address,
    pub guardian: Address,
    pub code: u32,
    pub memo: String,
}
