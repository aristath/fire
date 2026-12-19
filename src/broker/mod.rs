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
//! # Coverage
//!
//! The trait now spans the whole brokerage surface fire needs: account money
//! and ledger values, positions, live/delayed/historical prices, FX, security
//! search and reference data, and the full order lifecycle (place, watch,
//! cancel, open/completed orders, executions). Deposits, withdrawals and
//! dividends are *not* here — the TWS API does not expose cash transactions;
//! those come from IBKR Flex (see `FIRE_FLEX_TOKEN`), which is a different
//! seam. TWS-app conveniences that are not "where my money and securities
//! live" — scanner, news, the WSH calendar, portfolio analytics, market
//! depth — stay out too; each is one trait method away if fire ever wants it.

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
    /// Cash that has settled and is available for trading (may differ from
    /// `cash` while trades are settling, T+2).
    pub settled_cash: Option<f64>,
    /// Accrued cash: interest, dividends due, and the like.
    pub accrued_cash: Option<f64>,
    /// Gross market value of all positions.
    pub gross_position_value: Option<f64>,
    /// Equity with loan value (margin accounts; equals NLV on a cash account).
    pub equity_with_loan: Option<f64>,
    /// Funds currently available for trading.
    pub available_funds: Option<f64>,
    /// Excess liquidity above maintenance requirements.
    pub excess_liquidity: Option<f64>,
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

// ---------------------------------------------------------------------------
// The trading switch
// ---------------------------------------------------------------------------

/// The trading switch: whether fire may place or cancel orders at all.
///
/// `Research` — the default, and the fail-safe direction for anything
/// unparsable — refuses every order-mutating call at the broker seam with
/// [`BrokerError::TradingDisabled`]. Only an explicit `Live` allows trades.
/// Planning, pricing, research: all of that keeps working in research mode;
/// only orders are refused.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum TradingMode {
    #[default]
    Research,
    Live,
}

impl TradingMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            TradingMode::Research => "research",
            TradingMode::Live => "live",
        }
    }

    /// Parse a stored value; anything unknown is [`TradingMode::Research`].
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "live" => TradingMode::Live,
            _ => TradingMode::Research,
        }
    }

    /// Whether orders may be placed at all in this mode.
    pub fn allows_trades(&self) -> bool {
        matches!(self, TradingMode::Live)
    }
}

impl std::fmt::Display for TradingMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

/// Bar granularity for a [`HistoryRequest`], from one second to one month.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarSize {
    Sec1,
    Sec5,
    Sec10,
    Sec15,
    Sec30,
    Min1,
    Min2,
    Min3,
    Min4,
    Min5,
    Min10,
    Min15,
    Min20,
    Min30,
    Hour1,
    Hour2,
    Hour4,
    Hour8,
    Day,
    Week,
    Month,
}

/// Which price series a [`HistoryRequest`] asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PriceSeries {
    /// Trade prices: OHLC plus volume and VWAP.
    Trades,
    /// Midpoint of bid and ask.
    Midpoint,
    /// Bid quotes only.
    Bid,
    /// Ask quotes only.
    Ask,
    /// Bid/ask quote pairs.
    BidAsk,
}

/// The time window a [`HistoryRequest`] covers.
#[derive(Debug, Clone, PartialEq)]
pub enum HistorySpan {
    /// How far back from now, e.g. `time::Duration::days(365)`.
    Back(time::Duration),
    /// An explicit window.
    Window {
        start: time::OffsetDateTime,
        end: time::OffsetDateTime,
    },
}

/// One historical-bars request, in fire's language.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRequest {
    pub security: Security,
    pub bar_size: BarSize,
    pub span: HistorySpan,
    pub series: PriceSeries,
    /// Regular trading hours only (`true`) vs including extended hours.
    pub regular_hours_only: bool,
}

/// One OHLC bar. Daily-and-up bars carry the trading day (midnight UTC);
/// intraday bars carry the full timestamp.
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub time: time::OffsetDateTime,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    /// Traded volume; `None` on series without trade data (bid/ask/...).
    pub volume: Option<f64>,
    /// Volume-weighted average price, when the series carries it.
    pub wap: Option<f64>,
}

// ---------------------------------------------------------------------------
// Account detail
// ---------------------------------------------------------------------------

/// One account value row (tag/value/currency), e.g. `TotalCashValue` in `HKD`.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountValue {
    pub tag: String,
    pub value: String,
    pub currency: String,
}

/// Account-level profit and loss. Any field is `None` when the broker
/// leaves the figure out.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AccountPnL {
    pub daily: Option<f64>,
    pub unrealized: Option<f64>,
    pub realized: Option<f64>,
}

// ---------------------------------------------------------------------------
// Orders
// ---------------------------------------------------------------------------

/// Which side of the market an order is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OrderAction {
    Buy,
    Sell,
    SellShort,
    SellLong,
}

/// The order's type and its price parameters, in fire's language. `Other`
/// carries the broker's own type code for types fire does not model.
#[derive(Debug, Clone, PartialEq)]
pub enum OrderKind {
    Market,
    Limit {
        limit_price: f64,
    },
    Stop {
        stop_price: f64,
    },
    StopLimit {
        stop_price: f64,
        limit_price: f64,
    },
    MarketIfTouched {
        trigger_price: f64,
    },
    LimitIfTouched {
        trigger_price: f64,
        limit_price: f64,
    },
    MarketToLimit,
    MarketOnClose,
    LimitOnClose {
        limit_price: f64,
    },
    /// A type fire does not model, by its wire code (e.g. `"PEG BENCH"`).
    Other(String),
}

/// How long an order stays working. `Other` carries the broker's own TIF
/// code for values fire does not model.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TimeInForce {
    Day,
    GoodTillCanceled,
    ImmediateOrCancel,
    FillOrKill,
    /// Market/limit on the opening auction.
    OnOpen,
    GoodTillDate,
    /// A TIF fire does not model, by its wire code.
    Other(String),
}

/// An order fire wants placed, in fire's language.
#[derive(Debug, Clone, PartialEq)]
pub struct TradeOrder {
    pub security: Security,
    pub action: OrderAction,
    pub quantity: f64,
    pub kind: OrderKind,
    pub time_in_force: TimeInForce,
    /// Allow execution outside regular trading hours.
    pub outside_regular_hours: bool,
    /// Free-form tag fire can use to correlate the order (wire `orderRef`).
    pub reference: String,
}

/// Where an order stands. Mirrors the broker's states; `Unknown` carries the
/// broker's own status text for states fire does not model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderState {
    ApiPending,
    PendingSubmit,
    PendingCancel,
    PreSubmitted,
    Submitted,
    ApiCancelled,
    Cancelled,
    Filled,
    Inactive,
    Unknown(String),
}

/// Acknowledgement of a placed order: its id and last known state.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderTicket {
    pub order_id: i32,
    pub state: OrderState,
    pub filled: f64,
    pub remaining: f64,
    pub average_fill_price: Option<f64>,
}

/// An order currently working at the broker.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenOrder {
    pub order_id: i32,
    pub security: Security,
    pub action: OrderAction,
    /// Quantity originally ordered.
    pub quantity: f64,
    pub kind: OrderKind,
    pub state: OrderState,
    pub filled: f64,
    pub remaining: f64,
    pub average_fill_price: Option<f64>,
    pub time_in_force: TimeInForce,
    pub reference: String,
}

/// An order that has reached a terminal state (filled, cancelled, rejected).
#[derive(Debug, Clone, PartialEq)]
pub struct CompletedOrderInfo {
    pub order_id: i32,
    pub security: Security,
    pub action: OrderAction,
    /// Quantity originally ordered (filled + unfilled remainder).
    pub quantity: f64,
    pub kind: OrderKind,
    pub state: OrderState,
    /// The broker's own closing text, e.g. `"Cancelled by Trader"`.
    pub status_detail: String,
    pub filled: f64,
    pub remaining: f64,
    pub commission_and_fees: Option<f64>,
}

/// One fill (execution) reported by the broker.
#[derive(Debug, Clone, PartialEq)]
pub struct Execution {
    pub order_id: i32,
    pub execution_id: String,
    pub security: Security,
    pub side: OrderAction,
    pub quantity: f64,
    pub price: f64,
    /// When the fill happened, when the broker's time rendering resolves
    /// to an instant (the gateway's zone-named renderings do not always).
    pub time: Option<time::OffsetDateTime>,
    /// The broker's raw time text, always — the ledger never loses it.
    pub time_raw: String,
    pub account: String,
    pub exchange: String,
    pub cumulative_quantity: f64,
    pub average_price: f64,
    pub is_liquidation: bool,
}

/// The outcome of waiting for an order to fill.
#[derive(Debug, Clone, PartialEq)]
pub enum FillOutcome {
    /// Filled completely.
    Filled {
        filled: f64,
        average_price: Option<f64>,
    },
    /// Ended without filling completely (cancelled, inactive), possibly
    /// after a partial fill.
    Ended { state: OrderState, filled: f64 },
    /// The wait timed out with the order still working; it is left alone.
    TimedOut { state: Option<OrderState> },
    /// The broker refused the order outright; carries its message.
    Rejected(String),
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
    /// The trading switch is not `live`: the call would have placed or
    /// cancelled an order, and research mode refuses all of those.
    TradingDisabled,
    /// The broker discarded the order outright (TWS order-rejection codes:
    /// 10311 direct-route precaution, 201 margin, 461 lot size, ...). No order
    /// ever existed, so retrying the identical order immediately is pointless —
    /// distinguish this from transient failures, which do retry.
    OrderRejected(String),
    /// The broker did not answer within the adapter's own bound.
    Timeout(String),
    /// fire asked for something malformed (e.g. a non-positive history
    /// span); the request was never sent.
    InvalidRequest(String),
    /// Anything else, carrying the broker's own message for the logs.
    Other(String),
}

impl std::fmt::Display for BrokerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BrokerError::BrokerUnavailable(m) => write!(f, "broker unavailable: {m}"),
            BrokerError::SecurityNotFound(m) => write!(f, "security not found: {m}"),
            BrokerError::NoPrice(m) => write!(f, "no price: {m}"),
            BrokerError::TradingDisabled => write!(
                f,
                "trading disabled: mode is research — set the trading mode to live to place orders"
            ),
            BrokerError::OrderRejected(m) => write!(f, "order rejected by the broker: {m}"),
            BrokerError::Timeout(m) => write!(f, "broker timeout: {m}"),
            BrokerError::InvalidRequest(m) => write!(f, "invalid request: {m}"),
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

    /// Stable reference data for one security, looked up by symbol/exchange —
    /// the same record [`lookup_security`] returns, addressed fire's way.
    async fn contract_details(&self, security: &Security) -> Result<SecurityDetails, BrokerError>;

    // -- account detail ----------------------------------------------------

    /// Every account value row the broker reports (cash per currency, margin,
    /// P&L figures, ...), as tag/value/currency rows.
    async fn account_values(&self) -> Result<Vec<AccountValue>, BrokerError>;

    /// Account-level profit and loss (daily / unrealized / realized).
    async fn account_pnl(&self) -> Result<AccountPnL, BrokerError>;

    /// The broker's current time.
    async fn server_time(&self) -> Result<time::OffsetDateTime, BrokerError>;

    // -- history -----------------------------------------------------------

    /// Historical bars for a security, one-shot. The adapter enforces the
    /// broker's historical-data pacing process-wide (no identical request
    /// within 15 s, at most 60 requests per rolling 10 minutes); callers
    /// should still batch a universe into as few, as large requests as fit.
    async fn history(&self, request: &HistoryRequest) -> Result<Vec<Bar>, BrokerError>;

    /// The earliest bar the broker has for a security/series — how far back
    /// [`history`] can reach.
    async fn earliest_bar(
        &self,
        security: &Security,
        series: PriceSeries,
    ) -> Result<time::OffsetDateTime, BrokerError>;

    // -- orders ------------------------------------------------------------

    /// The next order id the broker will accept (ids are per connection).
    async fn next_order_id(&self) -> Result<i32, BrokerError>;

    /// Place an order and return once the broker has acknowledged it (an
    /// active or terminal state seen), not when it fills — use
    /// [`Broker::await_fill`] for that. If this returns
    /// [`BrokerError::Timeout`], the order may already be working at the
    /// broker: recover it via [`Broker::open_orders`] rather than re-sending.
    ///
    /// Adapters must refuse with [`BrokerError::TradingDisabled`] unless the
    /// trading switch is `live` — this is the one door through which orders
    /// leave fire, so the kill switch lives here.
    async fn place_order(&self, order: &TradeOrder) -> Result<OrderTicket, BrokerError>;

    /// Wait until an order fills, ends, is rejected, or the timeout hits.
    /// A timeout leaves the order working. Read-only: not gated by the switch.
    async fn await_fill(
        &self,
        order_id: i32,
        timeout: std::time::Duration,
    ) -> Result<FillOutcome, BrokerError>;

    /// Cancel one working order. Ok once the broker confirms the cancel.
    /// Refused with [`BrokerError::TradingDisabled`] unless mode is `live`.
    async fn cancel_order(&self, order_id: i32) -> Result<(), BrokerError>;

    /// Cancel every working order on the account. Use with care. Refused
    /// with [`BrokerError::TradingDisabled`] unless mode is `live`.
    async fn cancel_all_orders(&self) -> Result<(), BrokerError>;

    /// All orders currently working.
    async fn open_orders(&self) -> Result<Vec<OpenOrder>, BrokerError>;

    /// Orders that reached a terminal state. `api_only` restricts to orders
    /// placed through the API.
    async fn completed_orders(
        &self,
        api_only: bool,
    ) -> Result<Vec<CompletedOrderInfo>, BrokerError>;

    /// Execution (fill) reports. `since` bounds the window from below,
    /// `last_n_days` bounds it from above (the broker caps it at 7 days;
    /// 0 means today only).
    async fn executions(
        &self,
        since: Option<time::OffsetDateTime>,
        last_n_days: i32,
    ) -> Result<Vec<Execution>, BrokerError>;

    /// Whether the security's primary market is in regular session right
    /// now — the guard that defers order submission until the venue can
    /// accept the trade.
    async fn market_open(&self, security: &Security) -> Result<bool, BrokerError>;
}

mod ibkr;
pub use ibkr::IbkrBroker;
