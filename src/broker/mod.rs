//! `Broker` — fire's port to the world of "where my money and securities live".
//!
//! This module is the **port** in a ports-and-adapters design: a small trait
//! that says everything fire needs from a broker, *in fire's own language*.
//! The only implementation today speaks to Interactive Brokers over `ibapi`
//! (see [`ibkr`]); the same seam lets a mock broker back the tests and the
//! backtester, with no live IBKR required.
//!
//! # Principles — the durable part
//!
//! The method list below is deliberately **not** an exhaustive broker API. It
//! is a growing seam: a method is added when fire actually needs it, never
//! because "the broker API happens to have it". The principles are what stay
//! fixed as the trait evolves:
//!
//! 1. fire only ever talks to the [`Broker`] trait. The adapter absorbs every
//!    IBKR quirk — wire protocol, contract resolution, numeric error codes —
//!    so none of it leaks into fire's logic.
//! 2. Methods are named for what *fire* is doing, and speak in fire's *types*
//!    ([`Security`], [`Position`], [`Account`], [`Quote`]). `ibapi` never
//!    appears outside the adapter module.
//! 3. Failures are fire's [`BrokerError`] — they carry meaning, not IBKR's
//!    numbers. The adapter maps IBKR codes into them.
//! 4. Thin and evolutionary. Start small; add on demand; let the file grow
//!    with the app.
//!
//! # Added on demand (not here yet)
//!
//! Price history, trade / cash-flow / dividend sync, market hours, and the
//! order lifecycle (`place_order`, `cancel_order`, …) will join this trait as
//! the jobs and the planner demand them.

/// A tradeable or quotable instrument, identified the way fire thinks about it.
///
/// Minimal on purpose: a symbol and the exchange it trades on. IBKR needs more
/// to resolve a contract (currency, security type, eventually `con_id`); the
/// adapter owns filling those in, and this type grows if fire ever needs to be
/// more specific.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Security {
    /// Ticker as fire knows it, e.g. `"ACME"` or `"9999"`.
    pub symbol: String,
    /// The exchange it trades on, e.g. `"SMART"`, `"SEHK"`, `"IBIS"`.
    pub exchange: String,
}

/// One holding: how much of a [`Security`] fire owns, what it cost, and what
/// it is worth right now. Every monetary field is in the position's currency.
#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    /// What is held.
    pub security: Security,
    /// Number of units. Negative means short.
    pub quantity: f64,
    /// Average cost per unit.
    pub average_cost: f64,
    /// Latest market price per unit.
    pub market_price: f64,
    /// Total market value of the position.
    pub market_value: f64,
    /// Unrealized profit and loss on the position.
    pub unrealized_pnl: f64,
    /// Realized profit and loss attributed to the position.
    pub realized_pnl: f64,
}

/// Stable reference data for one security — the identity, description,
/// classification, and venue that rarely change.
///
/// Position size, market price, and P&L are deliberately *not* here; those are
/// read live from the broker whenever they are needed. This is the shape fire
/// persists in its `securities` table.
#[derive(Debug, Clone, PartialEq)]
pub struct SecurityDetails {
    /// The broker's stable contract id — fire's key for this security.
    pub conid: i32,
    /// Ticker as fire knows it, e.g. `"ACME"` or `"9999"`.
    pub symbol: String,
    /// International Securities Identifying Number, where the venue reports one.
    pub isin: String,
    /// CUSIP for US listings; `None` when the broker reports none (non-US).
    pub cusip: Option<String>,
    /// Full company / instrument name.
    pub long_name: String,
    /// Security type as a wire code, e.g. `"STK"`.
    pub security_type: String,
    pub industry: String,
    pub category: String,
    pub subcategory: String,
    pub stock_type: String,
    /// Primary listing venue, e.g. `"IBIS"`, `"SEHK"`.
    pub exchange: String,
    /// Trading currency, e.g. `"EUR"`, `"HKD"`.
    pub currency: String,
    /// IANA time zone id of the listing venue, e.g. `"Europe/Stockholm"`.
    pub time_zone_id: String,
    /// IBKR's hard order-size rule: the increment between admissible order
    /// sizes (an SEHK board lot, e.g. 200). Below it or off-multiple the order
    /// is refused. `None` when TWS reports no size rule.
    pub size_increment: Option<f64>,
    /// IBKR's suggested (human-friendly) order step; one share where
    /// fractional trading is allowed. `None` when TWS reports none.
    pub suggested_size_increment: Option<f64>,
}

/// The money picture of the account, in its base currency.
///
/// Base-currency only for now. The account is multi-currency (per-currency
/// ledgers), but fire's planning thinks in one base number first; richer
/// currency handling arrives with the data layer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Account {
    /// Total account value (cash + positions, marked to market).
    pub net_liquidation: f64,
    /// Cash on hand.
    pub cash: f64,
    /// How much fire is allowed to spend.
    pub buying_power: f64,
    /// The account's base currency: the currency every base-currency total
    /// above is expressed in.
    pub currency: String,
}

/// The current price of one [`Security`].
#[derive(Debug, Clone, PartialEq)]
pub struct Quote {
    /// What was priced.
    pub security: Security,
    /// The price fire treats as "current": last trade, else the bid/ask mid,
    /// else the previous close.
    pub price: f64,
    /// Best bid, if the venue reported one.
    pub bid: Option<f64>,
    /// Best ask, if the venue reported one.
    pub ask: Option<f64>,
}

/// A currency pair fire wants a rate for, in fire's own language.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FxPair {
    /// The currency being priced, e.g. `"EUR"`.
    pub base: String,
    /// The currency it is priced in, e.g. `"HKD"`.
    pub quote: String,
}

/// One candidate from a security search — what a human picks from when adding
/// a security to fire's universe.
///
/// Thin on purpose: the identity fields the add flow needs. Full reference
/// data is fetched by [`SearchHit::conid`] once a candidate is picked (see
/// [`Broker::lookup_security`]), so a search never carries more than the
/// list display and the pick require.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SearchHit {
    /// The broker's stable contract id — fire's key for this security.
    pub conid: i32,
    /// Ticker as fire knows it, e.g. `"ACME"` or `"IBM"`.
    pub symbol: String,
    /// Company / instrument name as the venue reports it.
    pub name: String,
    /// Primary listing venue, e.g. `"SBF"`, `"NYSE"`.
    pub exchange: String,
    /// Trading currency, e.g. `"EUR"`.
    pub currency: String,
}

/// One fetched FX rate: `rate` units of [`FxPair::quote`] per one unit of
/// [`FxPair::base`].
#[derive(Debug, Clone, PartialEq)]
pub struct FxRate {
    /// The currency being priced.
    pub base: String,
    /// The currency it is priced in.
    pub quote: String,
    /// Units of `quote` per one unit of `base`.
    pub rate: f64,
}

/// Why a broker call failed, in fire's words.
///
/// The adapter maps IBKR's numeric codes and phrases into these; fire's logic
/// branches on the meaning, never on IBKR's vocabulary.
#[derive(Debug)]
pub enum BrokerError {
    /// Could not reach the broker (Gateway down, socket closed, ...).
    BrokerUnavailable(String),
    /// fire asked about a security the broker could not resolve.
    SecurityNotFound(String),
    /// The security resolved, but no price was reported for it.
    NoPrice(String),
    /// Anything else, carrying the broker's own message for the logs.
    Other(String),
}

impl std::fmt::Display for BrokerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BrokerError::BrokerUnavailable(m) => write!(f, "broker unavailable: {m}"),
            BrokerError::SecurityNotFound(m) => write!(f, "security not found: {m}"),
            BrokerError::NoPrice(m) => write!(f, "no price: {m}"),
            BrokerError::Other(m) => write!(f, "broker error: {m}"),
        }
    }
}

impl std::error::Error for BrokerError {}

/// fire's seam to its broker.
///
/// A handful of methods to prove the shape; the trait grows on demand (see the
/// module docs). Every method is `async` because every broker call is a round
/// trip.
///
/// `async fn` here is deliberate. The lint it silences warns that auto-trait
/// bounds cannot be specified on a public async trait — but fire mocks this seam
/// with generics (the backtester, tests), never `dyn Broker`, so that caveat
/// does not apply and the native-async form stays simpler.
#[allow(async_fn_in_trait)]
pub trait Broker {
    /// Everything fire currently holds.
    async fn holdings(&self) -> Result<Vec<Position>, BrokerError>;

    /// The account's money picture: net liquidation, cash, buying power.
    async fn account(&self) -> Result<Account, BrokerError>;

    /// The current price of one security.
    async fn current_price(&self, security: &Security) -> Result<Quote, BrokerError>;

    /// The current price from the broker's free delayed feed — what it offers
    /// without a market-data subscription. For securities fire does not hold,
    /// the position feed has nothing and this is the cheapest read that exists;
    /// venues the free tier does not cover fail here, which is itself the
    /// answer: not priceable without an agent or a subscription.
    async fn delayed_price(&self, security: &Security) -> Result<Quote, BrokerError>;

    /// Stable reference data for everything fire currently holds — identity,
    /// description, classification, and venue, sourced from the broker's
    /// contract details. Position size, price, and P&L are not included; read
    /// those live. This backs the `securities` table.
    async fn security_details(&self) -> Result<Vec<SecurityDetails>, BrokerError>;

    /// FX rates for the given pairs, from the broker's forex market.
    ///
    /// The adapter owns the vendor facts: which venue lists forex and how a
    /// pair is spelled on the wire. Directions the broker does not quote
    /// itself are fire's business, not the adapter's — callers derive the
    /// reciprocals (see `src/fx.rs`).
    async fn fx_rates(&self, pairs: &[FxPair]) -> Result<Vec<FxRate>, BrokerError>;

    /// Search for securities by ticker prefix or company-name word — e.g.
    /// `"IBM"` or `"Renault"` — or by ISIN when the pattern is shaped like
    /// one.
    ///
    /// Returns resolvable listings only. The adapter owns IBKR's search
    /// quirks: placeholder hits with no contract behind them, one-row-per-
    /// venue duplicates on identifier lookups, and the vendor's one-second
    /// pacing rule between symbol searches.
    async fn search(&self, pattern: &str) -> Result<Vec<SearchHit>, BrokerError>;

    /// Stable reference data for one security, looked up by its conid — the
    /// add-to-watchlist flow: a [`SearchHit`] identifies the listing, this
    /// fetches everything fire persists about it.
    async fn lookup_security(&self, conid: i32) -> Result<SecurityDetails, BrokerError>;
}

mod ibkr;
pub use ibkr::IbkrBroker;
