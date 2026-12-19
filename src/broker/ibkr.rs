//! The IBKR adapter — the only place in fire that knows IBKR exists.
//!
//! This is the **adapter** side of the seam: it implements [`Broker`] by
//! talking to Interactive Brokers through `ibapi`, and it owns every piece of
//! IBKR-specific machinery — connecting, building contracts, folding market
//! data ticks, and translating IBKR's errors into fire's [`BrokerError`].
//!
//! Nothing outside this module may import `ibapi`. If fire's logic ever needs
//! an IBKR concept, the fix is a new method on the [`Broker`] trait (in fire's
//! language), implemented here — not a leak of IBKR types inward.

use std::time::Duration;

use ibapi::contracts::ContractBuilder;
use ibapi::prelude::*;

// fire's jobs run on spawned tokio tasks and hold a broker across await points,
// which requires `ibapi::Client` to be `Send` (and `Sync` if a broker is ever
// shared). `Client` gets those auto-derived from its fields (all `Arc`s, no
// `Rc`/`RefCell`); these are compile-time proof that stays true unless ibapi's
// internals ever change.
const fn _assert_send_sync<T: Send + Sync + ?Sized>() {}
const _: () = _assert_send_sync::<Client>();

use crate::broker::{
    Account, AccountPnL, AccountValue, Bar, BarSize, Broker, BrokerError, CompletedOrderInfo,
    Execution, FillOutcome, FxPair, FxRate, HistoryRequest, HistorySpan, OpenOrder, OrderAction,
    OrderKind, OrderState, OrderTicket, Position, PriceSeries, SearchHit, Security,
    SecurityDetails, TimeInForce, TradeOrder, TradingMode,
};
// fire's `Quote`, aliased so it does not collide with ibapi's `Quote` (which
// the prelude glob also brings in). The two are never confused: `Quote` below
// is ibapi's (ticks folded into one), `FireQuote` is fire's domain type.
use crate::broker::Quote as FireQuote;

// ibapi internals the adapter maps against, aliased so fire's domain types
// (same concepts, different names) never collide with them.
use ibapi::market_data::historical::{
    Bar as IbBar, BarSize as IbBarSize, BarTimestamp, Duration as IbHistoryDuration,
    WhatToShow as IbWhatToShow,
};
use ibapi::orders::{
    Action, CancelOrder, CompletedOrder as IbCompletedOrder, ExecutionData, ExecutionSide,
    Executions, Order as IbOrder, OrderData, OrderStatus, OrderStatusKind, OrderType,
    TimeInForce as IbTimeInForce,
};

/// How long to wait for IBKR to finish a one-shot price snapshot. IBKR ends a
/// snapshot on its own within ~11s at the latest; this only bounds a snapshot
/// that never ends.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);

/// IBKR paces symbol searches: at least one second between successive
/// `reqMatchingSymbols` calls (docs: stock-symbol-search). The rule is a
/// vendor fact, so it lives in the adapter — and process-wide, because every
/// web request builds its own broker and they must not be able to out-pace
/// each other.
const SEARCH_PACE: Duration = Duration::from_secs(1);
static SEARCH_PACING: tokio::sync::Mutex<Option<std::time::Instant>> =
    tokio::sync::Mutex::const_new(None);

/// Vendor pacing rules for `reqHistoricalData` (docs: market-data-limitations):
/// no identical request within 15 s, at most 6 requests per contract within
/// 2 s, and at most 60 requests within any 10 minutes. The rules are vendor
/// facts, so they live in the adapter — and process-wide, because every web
/// request builds its own broker and they must not be able to out-pace each
/// other. The 400 ms global gap keeps any 2 s window at ≤ 5 requests (under
/// the per-contract 6); the sliding window enforces the 60/10 min cap.
const HISTORY_MIN_GAP: Duration = Duration::from_millis(400);
const HISTORY_IDENTICAL_GAP: Duration = Duration::from_secs(15);
const HISTORY_WINDOW: Duration = Duration::from_secs(600);
const HISTORY_WINDOW_MAX: usize = 60;

/// State of the process-wide historical pacer: the last (planned) send time,
/// recent request keys with their planned send times (for the 15 s
/// identical-request rule), and the send times inside the current 10-minute
/// window.
struct HistoryPacer {
    last: Option<std::time::Instant>,
    recent: Vec<(String, std::time::Instant)>,
    window: std::collections::VecDeque<std::time::Instant>,
}

impl HistoryPacer {
    const fn new() -> Self {
        Self {
            last: None,
            recent: Vec::new(),
            window: std::collections::VecDeque::new(),
        }
    }
}

/// Pure pacing decision: given `now`, the request `key` and the current
/// `state`, return how long to wait before sending, and record the planned
/// send time in `state`. Planned (not actual) send times are recorded so
/// concurrent callers that sleep outside the lock still pace each other.
fn history_pace(now: std::time::Instant, key: &str, state: &mut HistoryPacer) -> Duration {
    let mut wait = Duration::ZERO;
    // Identical-request rule: same key sent within the last 15 s.
    state
        .recent
        .retain(|(_, t)| now.saturating_duration_since(*t) < HISTORY_IDENTICAL_GAP);
    if let Some((_, t)) = state.recent.iter().find(|(k, _)| k == key) {
        let since = now.saturating_duration_since(*t);
        if since < HISTORY_IDENTICAL_GAP {
            wait = wait.max(HISTORY_IDENTICAL_GAP - since);
        }
    }
    // Global minimum gap between any two historical requests.
    if let Some(last_at) = state.last {
        let since = now.saturating_duration_since(last_at);
        if since < HISTORY_MIN_GAP {
            wait = wait.max(HISTORY_MIN_GAP - since);
        }
    }
    // Rolling 10-minute window cap (oldest at the front).
    while state
        .window
        .front()
        .is_some_and(|t| now.saturating_duration_since(*t) > HISTORY_WINDOW)
    {
        state.window.pop_front();
    }
    if state.window.len() >= HISTORY_WINDOW_MAX {
        if let Some(oldest) = state.window.front() {
            let free_in = HISTORY_WINDOW.saturating_sub(now.saturating_duration_since(*oldest));
            wait = wait.max(free_in);
        }
    }
    let send_at = now + wait;
    state.last = Some(send_at);
    state.recent.push((key.to_string(), send_at));
    state.window.push_back(send_at);
    wait
}

static HISTORY_PACING: tokio::sync::Mutex<HistoryPacer> =
    tokio::sync::Mutex::const_new(HistoryPacer::new());

/// An ISIN is 12 characters: a two-letter country code followed by ten
/// alphanumeric ones. Shape-checking lets the search route identifiers down
/// the contract-details path without a registry lookup; a false negative just
/// means a ticker-prefix search, which is harmless.
fn looks_like_isin(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 12
        && b[..2].iter().all(|c| c.is_ascii_alphabetic())
        && b[2..].iter().all(|c| c.is_ascii_alphanumeric())
}

/// fire's Security -> an IBKR stock contract. The adapter owns this
/// translation; fire never sees a `Contract`.
fn stock_contract(security: &Security) -> Result<Contract, BrokerError> {
    ContractBuilder::new()
        .symbol(security.symbol.as_str())
        .security_type(SecurityType::Stock)
        .exchange(security.exchange.as_str())
        .build()
        .map_err(|_| BrokerError::SecurityNotFound(security.symbol.clone()))
}

/// Fold a snapshot's ticks into fire's quote chain: last, else bid/ask mid,
/// else close. None of those is no price.
fn quote_from(ticks: &[TickTypes], security: &Security) -> Result<FireQuote, BrokerError> {
    let quote = Quote::from_ticks(ticks.iter());
    let mid = match (quote.bid, quote.ask) {
        (Some(bid), Some(ask)) => Some((bid + ask) / 2.0),
        _ => None,
    };
    match quote.last.or(mid).or(quote.close) {
        Some(price) => Ok(FireQuote {
            security: security.clone(),
            price,
            bid: quote.bid,
            ask: quote.ask,
        }),
        None => Err(BrokerError::NoPrice(security.symbol.clone())),
    }
}

/// Fold one IBKR contract-details row into fire's reference-data type. The
/// ISIN rides in `sec_id_list` as a tagged value, not a field; an empty CUSIP
/// means "not US-listed" and is stored as absent.
fn details_from(d: &ibapi::contracts::ContractDetails) -> SecurityDetails {
    SecurityDetails {
        conid: d.contract.contract_id,
        symbol: d.contract.symbol.0.clone(),
        isin: d
            .sec_id_list
            .iter()
            .find(|t| t.tag == "ISIN")
            .map(|t| t.value.clone())
            .unwrap_or_default(),
        cusip: (!d.cusip.is_empty()).then(|| d.cusip.clone()),
        long_name: d.long_name.clone(),
        // `security_type` lives on the contract; keep IBKR's wire code ("STK").
        security_type: d
            .contract
            .security_type
            .as_ref()
            .map(|st| st.as_str().to_string())
            .unwrap_or_default(),
        industry: d.industry.clone(),
        category: d.category.clone(),
        subcategory: d.subcategory.clone(),
        stock_type: d.stock_type.clone(),
        exchange: d.contract.exchange.0.clone(),
        currency: d.contract.currency.0.clone(),
        time_zone_id: d.time_zone_id.clone(),
        size_increment: d.size_increment,
        suggested_size_increment: d.suggested_size_increment,
    }
}

/// How long to wait for the broker to acknowledge a placed order (an active
/// or terminal status). The order keeps working after this; the timeout only
/// bounds the wait for the acknowledgement.
const ORDER_ACK_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for a cancel confirmation.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(15);

/// How long to wait for the first account-PnL row.
const PNL_TIMEOUT: Duration = Duration::from_secs(15);

// ---------------------------------------------------------------------------
// Mapping helpers — fire type <-> ibapi type, all in this module
// ---------------------------------------------------------------------------

fn security_from_contract(c: &Contract) -> Security {
    Security {
        symbol: c.symbol.0.clone(),
        exchange: c.exchange.0.clone(),
    }
}

/// Round a limit price to the contract's minimum tick. Buys round *down*
/// (never above the intended limit), sells round *up* (never below it), and
/// the result is cleaned of float dust — vendor fact: TWS refuses a price off
/// the minimum tick with error 110.
fn round_to_tick(price: f64, tick: f64, action: OrderAction) -> f64 {
    let tick = if tick > 0.0 { tick } else { 0.01 };
    let rounded = match action {
        OrderAction::Buy => (price / tick).floor() * tick,
        _ => (price / tick).ceil() * tick,
    };
    (rounded * 1e8).round() / 1e8
}

/// The kill switch, checked before any order-mutating call reaches the wire:
/// only `live` may trade; everything else (including a missing value) is
/// research and refuses.
fn ensure_trading_allowed(mode: &TradingMode) -> Result<(), BrokerError> {
    if mode.allows_trades() {
        Ok(())
    } else {
        Err(BrokerError::TradingDisabled)
    }
}

/// Whether an error message is a routing/permission failure worth retrying via
/// SMART — vendor codes 162 (no market-data permissions for the named venues)
/// and 200 (ambiguous/no security definition on this route). The codes ride
/// in the message text; everything else is a real failure.
fn is_routing_msg(m: &str) -> bool {
    m.contains("[162]") || m.contains("[200]")
}

/// Same check on a fire-side error.
fn is_routing_error(e: &BrokerError) -> bool {
    match e {
        BrokerError::Other(m) => is_routing_msg(m),
        _ => false,
    }
}

fn ib_bar_size(size: BarSize) -> IbBarSize {
    match size {
        BarSize::Sec1 => IbBarSize::Sec,
        BarSize::Sec5 => IbBarSize::Sec5,
        BarSize::Sec10 => IbBarSize::Sec10,
        BarSize::Sec15 => IbBarSize::Sec15,
        BarSize::Sec30 => IbBarSize::Sec30,
        BarSize::Min1 => IbBarSize::Min,
        BarSize::Min2 => IbBarSize::Min2,
        BarSize::Min3 => IbBarSize::Min3,
        BarSize::Min4 => IbBarSize::Min4,
        BarSize::Min5 => IbBarSize::Min5,
        BarSize::Min10 => IbBarSize::Min10,
        BarSize::Min15 => IbBarSize::Min15,
        BarSize::Min20 => IbBarSize::Min20,
        BarSize::Min30 => IbBarSize::Min30,
        BarSize::Hour1 => IbBarSize::Hour,
        BarSize::Hour2 => IbBarSize::Hour2,
        BarSize::Hour4 => IbBarSize::Hour4,
        BarSize::Hour8 => IbBarSize::Hour8,
        BarSize::Day => IbBarSize::Day,
        BarSize::Week => IbBarSize::Week,
        BarSize::Month => IbBarSize::Month,
    }
}

/// A span as an ibapi duration. Vendor fact (error 321, verified live): a
/// duration expressed in seconds greater than 86400 is rejected, so anything
/// longer than a day goes out in days (rounded up when it is not a whole
/// number of days — over-requesting is harmless, callers bound the result).
fn ib_history_duration(span: time::Duration) -> IbHistoryDuration {
    const DAY: i64 = 86_400;
    let secs = span.whole_seconds().clamp(1, i64::from(i32::MAX));
    // Vendor fact (error 321, verified live): durations longer than 365 days
    // must be requested in years, not days.
    if secs > 365 * DAY {
        IbHistoryDuration::years(((secs + 365 * DAY - 1) / (365 * DAY)) as i32)
    } else if secs <= DAY {
        IbHistoryDuration::seconds(secs as i32)
    } else if secs % DAY == 0 {
        IbHistoryDuration::days((secs / DAY) as i32)
    } else {
        IbHistoryDuration::days(((secs + DAY - 1) / DAY) as i32)
    }
}

fn ib_series(series: PriceSeries) -> IbWhatToShow {
    match series {
        PriceSeries::Trades => IbWhatToShow::Trades,
        PriceSeries::Midpoint => IbWhatToShow::MidPoint,
        PriceSeries::Bid => IbWhatToShow::Bid,
        PriceSeries::Ask => IbWhatToShow::Ask,
        PriceSeries::BidAsk => IbWhatToShow::BidAsk,
    }
}

fn bar_from(b: &IbBar) -> Bar {
    let time = match &b.date {
        // Daily-and-up bars carry the trading day; normalise to midnight UTC
        // so every bar's timestamp is an instant.
        BarTimestamp::Date(d) => d
            .with_hms(0, 0, 0)
            .expect("midnight is a valid time")
            .assume_utc(),
        BarTimestamp::DateTime(dt) => *dt,
    };
    Bar {
        time,
        open: b.open,
        high: b.high,
        low: b.low,
        close: b.close,
        volume: b.volume,
        wap: b.wap,
    }
}

fn ib_action(action: OrderAction) -> Action {
    match action {
        OrderAction::Buy => Action::Buy,
        OrderAction::Sell => Action::Sell,
        OrderAction::SellShort => Action::SellShort,
        OrderAction::SellLong => Action::SellLong,
    }
}

fn action_from(action: &Action) -> OrderAction {
    match action {
        Action::Buy => OrderAction::Buy,
        Action::Sell => OrderAction::Sell,
        Action::SellShort => OrderAction::SellShort,
        Action::SellLong => OrderAction::SellLong,
    }
}

fn ib_tif(tif: &TimeInForce) -> IbTimeInForce {
    match tif {
        TimeInForce::Day => IbTimeInForce::Day,
        TimeInForce::GoodTillCanceled => IbTimeInForce::GoodTillCanceled,
        TimeInForce::ImmediateOrCancel => IbTimeInForce::ImmediateOrCancel,
        TimeInForce::FillOrKill => IbTimeInForce::FillOrKill,
        TimeInForce::OnOpen => IbTimeInForce::OnOpen,
        TimeInForce::GoodTillDate => IbTimeInForce::GoodTillDate,
        TimeInForce::Other(code) => IbTimeInForce::Unknown(code.clone()),
    }
}

fn tif_from(tif: &IbTimeInForce) -> TimeInForce {
    match tif {
        IbTimeInForce::Day => TimeInForce::Day,
        IbTimeInForce::GoodTillCanceled => TimeInForce::GoodTillCanceled,
        IbTimeInForce::ImmediateOrCancel => TimeInForce::ImmediateOrCancel,
        IbTimeInForce::FillOrKill => TimeInForce::FillOrKill,
        IbTimeInForce::OnOpen => TimeInForce::OnOpen,
        IbTimeInForce::GoodTillDate => TimeInForce::GoodTillDate,
        other => TimeInForce::Other(other.as_str().to_string()),
    }
}

/// fire's [`OrderKind`] -> ibapi's (order type, limit price, aux/stop price).
fn ib_order_kind(kind: &OrderKind) -> (OrderType, Option<f64>, Option<f64>) {
    match kind {
        OrderKind::Market => (OrderType::Market, None, None),
        OrderKind::Limit { limit_price } => (OrderType::Limit, Some(*limit_price), None),
        OrderKind::Stop { stop_price } => (OrderType::Stop, None, Some(*stop_price)),
        OrderKind::StopLimit {
            stop_price,
            limit_price,
        } => (OrderType::StopLimit, Some(*limit_price), Some(*stop_price)),
        OrderKind::MarketIfTouched { trigger_price } => {
            (OrderType::MarketIfTouched, None, Some(*trigger_price))
        }
        OrderKind::LimitIfTouched {
            trigger_price,
            limit_price,
        } => (
            OrderType::LimitIfTouched,
            Some(*limit_price),
            Some(*trigger_price),
        ),
        OrderKind::MarketToLimit => (OrderType::MarketToLimit, None, None),
        OrderKind::MarketOnClose => (OrderType::MarketOnClose, None, None),
        OrderKind::LimitOnClose { limit_price } => {
            (OrderType::LimitOnClose, Some(*limit_price), None)
        }
        OrderKind::Other(code) => (OrderType::Unknown(code.clone()), None, None),
    }
}

/// ibapi's order record -> fire's [`OrderKind`], best effort on the prices.
fn order_kind_from(order: &IbOrder) -> OrderKind {
    let limit = order.limit_price;
    let aux = order.aux_price;
    match order.order_type.as_ref() {
        None => OrderKind::Market,
        Some(OrderType::Market) => OrderKind::Market,
        Some(OrderType::Limit) => OrderKind::Limit {
            limit_price: limit.unwrap_or(0.0),
        },
        Some(OrderType::Stop) => OrderKind::Stop {
            stop_price: aux.unwrap_or(0.0),
        },
        Some(OrderType::StopLimit) => OrderKind::StopLimit {
            stop_price: aux.unwrap_or(0.0),
            limit_price: limit.unwrap_or(0.0),
        },
        Some(OrderType::MarketIfTouched) => OrderKind::MarketIfTouched {
            trigger_price: aux.unwrap_or(0.0),
        },
        Some(OrderType::LimitIfTouched) => OrderKind::LimitIfTouched {
            trigger_price: aux.unwrap_or(0.0),
            limit_price: limit.unwrap_or(0.0),
        },
        Some(OrderType::MarketToLimit) => OrderKind::MarketToLimit,
        Some(OrderType::MarketOnClose) => OrderKind::MarketOnClose,
        Some(OrderType::LimitOnClose) => OrderKind::LimitOnClose {
            limit_price: limit.unwrap_or(0.0),
        },
        Some(other) => OrderKind::Other(other.as_str().to_string()),
    }
}

/// fire's [`TradeOrder`] -> an ibapi order ready to transmit.
fn ib_order(order: &TradeOrder) -> IbOrder {
    let (order_type, limit_price, aux_price) = ib_order_kind(&order.kind);
    IbOrder {
        action: ib_action(order.action),
        total_quantity: order.quantity,
        order_type: Some(order_type),
        limit_price,
        aux_price,
        tif: ib_tif(&order.time_in_force),
        outside_rth: order.outside_regular_hours,
        order_ref: order.reference.clone(),
        transmit: true,
        ..Default::default()
    }
}

fn order_state_from(status: &OrderStatusKind) -> OrderState {
    match status {
        OrderStatusKind::ApiPending => OrderState::ApiPending,
        OrderStatusKind::PendingSubmit => OrderState::PendingSubmit,
        OrderStatusKind::PendingCancel => OrderState::PendingCancel,
        OrderStatusKind::PreSubmitted => OrderState::PreSubmitted,
        OrderStatusKind::Submitted => OrderState::Submitted,
        OrderStatusKind::ApiCancelled => OrderState::ApiCancelled,
        OrderStatusKind::Cancelled => OrderState::Cancelled,
        OrderStatusKind::Filled => OrderState::Filled,
        OrderStatusKind::Inactive => OrderState::Inactive,
        OrderStatusKind::Unknown(text) => OrderState::Unknown(text.clone()),
    }
}

fn open_order_from(data: &OrderData, status: Option<&OrderStatus>) -> OpenOrder {
    let order = &data.order;
    OpenOrder {
        order_id: order.order_id,
        security: security_from_contract(&data.contract),
        action: action_from(&order.action),
        quantity: order.total_quantity,
        kind: order_kind_from(order),
        state: status
            .map(|s| order_state_from(&s.status))
            .unwrap_or(OrderState::Submitted),
        filled: status.map(|s| s.filled).unwrap_or(0.0),
        remaining: status.map(|s| s.remaining).unwrap_or(order.total_quantity),
        average_fill_price: status.and_then(|s| s.average_fill_price),
        time_in_force: tif_from(&order.tif),
        reference: order.order_ref.clone(),
    }
}

fn completed_from(c: &IbCompletedOrder) -> CompletedOrderInfo {
    let order = &c.order;
    CompletedOrderInfo {
        order_id: order.order_id,
        security: security_from_contract(&c.contract),
        action: action_from(&order.action),
        // On a completed record `total_quantity` is the *unfilled* remainder,
        // so the ordered size is filled + remainder.
        quantity: order.total_quantity + order.filled_quantity,
        kind: order_kind_from(order),
        state: order_state_from(&c.order_state.status),
        status_detail: c.order_state.completed_status.clone(),
        filled: order.filled_quantity,
        remaining: order.total_quantity,
        commission_and_fees: c.order_state.commission_and_fees,
    }
}

fn execution_from(data: &ExecutionData) -> Execution {
    let e = &data.execution;
    Execution {
        order_id: e.order_id,
        execution_id: e.execution_id.clone(),
        security: security_from_contract(&data.contract),
        side: match e.side {
            ExecutionSide::Bought => OrderAction::Buy,
            ExecutionSide::Sold => OrderAction::Sell,
        },
        quantity: e.shares,
        price: e.price,
        // time_parsed reads every rendering the gateway can produce (UTC and
        // zone-named); utc() keeps only the ones that resolve to an instant.
        time: e.time_parsed().and_then(|t| t.utc()),
        time_raw: e.time.clone(),
        account: e.account.clone(),
        exchange: e.exchange.clone(),
        cumulative_quantity: e.cumulative_quantity,
        average_price: e.average_price,
        is_liquidation: e.is_liquidation,
    }
}

/// A [`Broker`] backed by a live IBKR connection.
pub struct IbkrBroker {
    client: Client,
    /// Contracts resolved with their currency, keyed by fire's [`Security`] —
    /// resolving costs a paced symbol search, too expensive to repeat per call.
    resolved: tokio::sync::Mutex<std::collections::HashMap<Security, Contract>>,
    /// The trading switch. Order-mutating methods refuse unless this is Live.
    mode: TradingMode,
    /// Regular-session windows per contract, in UTC, keyed by conid and valid
    /// for one UTC day — contract details are expensive and the sessions cover
    /// about a week, so they are fetched once per day per contract.
    market_hours: tokio::sync::Mutex<std::collections::HashMap<(String, String), DaySessions>>,
}

impl IbkrBroker {
    /// Attach to an already-authenticated IB Gateway, in **research** mode:
    /// the safe default — no order may be placed on the resulting broker.
    ///
    /// Authentication is the Gateway's job (see `deploy/ib-gateway`); this just
    /// connects to the session it holds. `addr` is the API socket, e.g.
    /// `"127.0.0.1:4001"`; `client_id` must be unique per connection.
    pub async fn connect(addr: &str, client_id: i32) -> Result<Self, BrokerError> {
        Self::connect_with_mode(addr, client_id, TradingMode::default()).await
    }

    /// Attach with an explicit trading mode — callers pass the stored setting,
    /// so the switch is honored at every door to the broker.
    pub async fn connect_with_mode(
        addr: &str,
        client_id: i32,
        mode: TradingMode,
    ) -> Result<Self, BrokerError> {
        let client = Client::connect(addr, client_id)
            .await
            .map_err(|e| BrokerError::BrokerUnavailable(e.to_string()))?;
        Ok(Self {
            client,
            resolved: Default::default(),
            mode,
            market_hours: Default::default(),
        })
    }
}

/// One contract's regular sessions for one UTC day, already converted to UTC.
struct DaySessions {
    utc_date: time::Date,
    sessions: Vec<(time::OffsetDateTime, time::OffsetDateTime)>,
}

fn security_key(security: &Security) -> (String, String) {
    (security.symbol.clone(), security.exchange.clone())
}

/// TWS reports session wall clock in a legacy zone name (`MET`, `Hongkong`, …);
/// map the known ones to IANA and accept names that already are IANA
/// (`US/Eastern`, `US/Central`).
fn legacy_zone(name: &str) -> Option<jiff::tz::TimeZone> {
    let mapped = match name {
        "MET" | "CET" => "Europe/Berlin",
        "EET" => "Europe/Helsinki",
        "WET" => "Europe/Lisbon",
        "GB-Eire" | "GB" => "Europe/London",
        "Japan" => "Asia/Tokyo",
        "Hongkong" => "Asia/Hong_Kong",
        "Singapore" => "Asia/Singapore",
        "Australia" | "AUS" => "Australia/Sydney",
        other => other,
    };
    jiff::tz::TimeZone::get(mapped).ok()
}

/// Parse `trading_hours`/`liquid_hours` entries — `YYYYMMDD:HHMM-YYYYMMDD:HHMM`
/// or `YYYYMMDD:CLOSED` — from wall clock in `zone_name` into UTC intervals.
fn sessions_to_utc(
    hours: &[String],
    zone_name: &str,
) -> Result<Vec<(time::OffsetDateTime, time::OffsetDateTime)>, BrokerError> {
    let tz = legacy_zone(zone_name).ok_or_else(|| {
        BrokerError::Other(format!("market_open: unknown time zone {zone_name:?}"))
    })?;
    let to_utc = |civil: jiff::civil::DateTime| {
        let zoned = tz
            .to_zoned(civil)
            .map_err(|e| BrokerError::Other(format!("market_open: bad session time: {e}")))?;
        time::OffsetDateTime::from_unix_timestamp(zoned.timestamp().as_second())
            .map_err(|e| BrokerError::Other(format!("market_open: bad session time: {e}")))
    };
    let mut out = Vec::new();
    for entry in hours {
        let Some((day, rest)) = entry.split_once(':') else {
            continue;
        };
        if rest == "CLOSED" {
            continue;
        }
        let Some((start_hm, end)) = rest.split_once('-') else {
            continue;
        };
        let Some((end_day, end_hm)) = end.split_once(':') else {
            continue;
        };
        let parse = |d: &str, hm: &str| {
            jiff::civil::DateTime::strptime("%Y%m%d %H%M", format!("{d} {hm}").as_str()).ok()
        };
        let (Some(start), Some(finish)) = (parse(day, start_hm), parse(end_day, end_hm)) else {
            continue;
        };
        out.push((to_utc(start)?, to_utc(finish)?));
    }
    Ok(out)
}

/// Whether `now` falls inside any open session (end-exclusive).
fn session_open(
    sessions: &[(time::OffsetDateTime, time::OffsetDateTime)],
    now: time::OffsetDateTime,
) -> bool {
    sessions.iter().any(|(s, e)| now >= *s && now < *e)
}

/// Map IBKR's error type into fire's vocabulary. This is the anti-corruption
/// boundary for errors: `ibapi::Error` stops here and never travels further in.
impl From<ibapi::Error> for BrokerError {
    fn from(e: ibapi::Error) -> Self {
        BrokerError::Other(e.to_string())
    }
}

/// 10243 — "Fractional-sized order cannot be placed via API": on a fresh
/// `place_order` stream this rejects the order outright (the crate files the
/// code under change-rejections because the same text also answers modifies;
/// here the order id is brand new, so nothing exists at the broker).
const FRACTIONAL_ORDER_CODE: i32 = 10243;

/// Classify an error arriving on a `place_order` stream. A notice TWS
/// classifies as an order rejection (10311 direct-route precaution, 201
/// margin, 461 lot size, 10243 fractional size, ...) means TWS discarded the
/// order — no order exists at the broker, so the caller must not hot-retry the
/// identical order; surface it as [`BrokerError::OrderRejected`] instead.
/// Anything else is transient or unknown and keeps the generic mapping.
fn order_stream_error(e: ibapi::Error) -> BrokerError {
    if let ibapi::Error::Notice(n) = &e {
        if n.is_order_rejection() || n.code == FRACTIONAL_ORDER_CODE {
            return BrokerError::OrderRejected(format!("[{}] {}", n.code, n.message));
        }
    }
    BrokerError::from(e)
}

impl Broker for IbkrBroker {
    async fn holdings(&self) -> Result<Vec<Position>, BrokerError> {
        // The account-updates feed carries the full position picture — quantity,
        // cost, market value, and P&L — in one consistent subscription, and it
        // needs no market-data subscription.
        let accounts = self.client.managed_accounts().await?;
        let Some(account) = accounts.first() else {
            return Ok(Vec::new());
        };
        let mut stream = self
            .client
            .account_updates(account.as_str())
            .await?
            .filter_data();
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            match item? {
                AccountUpdate::PortfolioValue(v) => out.push(Position {
                    security: Security {
                        symbol: v.contract.symbol.0.clone(),
                        exchange: v.contract.exchange.0.clone(),
                    },
                    quantity: v.position,
                    average_cost: v.average_cost,
                    market_price: v.market_price,
                    market_value: v.market_value,
                    unrealized_pnl: v.unrealized_pnl,
                    realized_pnl: v.realized_pnl,
                }),
                AccountUpdate::End => break,
                // Account-level values and the snapshot timestamp ride the same
                // stream; fire does not need them here.
                AccountUpdate::AccountValue(_) | AccountUpdate::UpdateTime(_) => {}
            }
        }
        Ok(out)
    }

    async fn account(&self) -> Result<Account, BrokerError> {
        let mut stream = self
            .client
            .account_summary("All", AccountSummaryTags::ALL)
            .await?
            .filter_data();

        let mut account = Account::default();
        while let Some(row) = stream.next().await {
            let summary = match row? {
                AccountSummaryResult::Summary(s) => s,
                AccountSummaryResult::End => break,
            };
            // Base-currency totals only; per-currency ledgers carry distinct
            // tags (e.g. `NetLiquidationByCurrency`), so exact matches stay on
            // the base picture.
            let value: Option<f64> = summary.value.parse().ok();
            match summary.tag.as_str() {
                "NetLiquidation" => {
                    if let Some(v) = value {
                        account.net_liquidation = v;
                        account.currency = summary.currency.clone();
                    }
                }
                "TotalCashValue" => {
                    if let Some(v) = value {
                        account.cash = v;
                    }
                }
                "BuyingPower" => {
                    if let Some(v) = value {
                        account.buying_power = v;
                    }
                }
                "SettledCash" => account.settled_cash = value,
                "AccruedCash" => account.accrued_cash = value,
                "GrossPositionValue" => account.gross_position_value = value,
                "EquityWithLoanValue" => account.equity_with_loan = value,
                "AvailableFunds" => account.available_funds = value,
                "ExcessLiquidity" => account.excess_liquidity = value,
                _ => {}
            }
        }
        Ok(account)
    }

    async fn current_price(&self, security: &Security) -> Result<FireQuote, BrokerError> {
        let contract = stock_contract(security)?;
        let ticks = self
            .client
            .market_data(&contract)
            .fetch_snapshot(SNAPSHOT_TIMEOUT)
            .await?;
        quote_from(&ticks, security)
    }

    async fn delayed_price(&self, security: &Security) -> Result<FireQuote, BrokerError> {
        // The free delayed tier is a vendor fact: switch this connection's
        // market-data type, then snapshot as usual. Venues the free tier does
        // not cover answer with their own error — which is the answer: this
        // security is not priceable here without an agent or a subscription.
        self.client
            .switch_market_data_type(ibapi::market_data::MarketDataType::Delayed)
            .await?;
        let contract = stock_contract(security)?;
        let ticks = self
            .client
            .market_data(&contract)
            .fetch_snapshot(SNAPSHOT_TIMEOUT)
            .await?;
        quote_from(&ticks, security)
    }

    async fn fx_rates(&self, pairs: &[FxPair]) -> Result<Vec<FxRate>, BrokerError> {
        let mut out = Vec::with_capacity(pairs.len());
        for pair in pairs {
            // IBKR quotes forex on IDEALPRO, spelled symbol = base currency,
            // currency = quote currency, secType CASH (the crate's
            // SecurityType::ForexPair serialises to "CASH"). Verified live:
            // EUR/USD 1.0745, USD/HKD 7.8345, EUR/HKD 8.4178, realtime, with
            // no market-data subscription. The inverse directions do not
            // resolve at all, which is why callers derive them.
            let contract = ContractBuilder::new()
                .symbol(pair.base.as_str())
                .security_type(SecurityType::ForexPair)
                .exchange("IDEALPRO")
                .currency(pair.quote.as_str())
                .build()
                .map_err(|_| {
                    BrokerError::SecurityNotFound(format!("{}/{}", pair.base, pair.quote))
                })?;
            let ticks = self
                .client
                .market_data(&contract)
                .fetch_snapshot(SNAPSHOT_TIMEOUT)
                .await?;
            let quote = Quote::from_ticks(&ticks);
            let mid = match (quote.bid, quote.ask) {
                (Some(bid), Some(ask)) => Some((bid + ask) / 2.0),
                _ => None,
            };
            // The same "current price" chain as `current_price`, plus a sanity
            // filter: a non-positive or non-finite rate would poison every
            // conversion downstream, so it counts as no price.
            let rate = quote
                .last
                .or(mid)
                .or(quote.close)
                .filter(|p| p.is_finite() && *p > 0.0);
            match rate {
                Some(rate) => out.push(FxRate {
                    base: pair.base.clone(),
                    quote: pair.quote.clone(),
                    rate,
                }),
                None => {
                    return Err(BrokerError::NoPrice(format!(
                        "{}/{}",
                        pair.base, pair.quote
                    )))
                }
            }
        }
        Ok(out)
    }

    async fn security_details(&self) -> Result<Vec<SecurityDetails>, BrokerError> {
        // What fire holds right now; each holding's contract carries the id we
        // use to fetch its reference data.
        let mut contracts = Vec::new();
        let mut stream = self.client.positions().await?.filter_data();
        while let Some(item) = stream.next().await {
            match item? {
                PositionUpdate::Position(p) => contracts.push(p.contract),
                PositionUpdate::End => break,
            }
        }

        let mut out = Vec::with_capacity(contracts.len());
        for contract in &contracts {
            let details = self.client.contract_details(contract).fetch().await?;
            let Some(d) = details.first() else {
                eprintln!(
                    "broker: no contract details for {} — skipped",
                    contract.symbol.0
                );
                continue;
            };
            out.push(details_from(d));
        }
        Ok(out)
    }

    async fn search(&self, pattern: &str) -> Result<Vec<SearchHit>, BrokerError> {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return Ok(Vec::new());
        }
        if looks_like_isin(pattern) {
            return self.search_by_isin(pattern).await;
        }

        let descriptions = self.matching_symbols_paced(pattern).await?;
        // The search also returns placeholder hits with no contract behind
        // them (conId 0, empty symbol — untradeable stubs); only resolvable
        // listings are candidates.
        Ok(descriptions
            .into_iter()
            .filter(|d| d.contract.contract_id != 0 && !d.contract.symbol.0.is_empty())
            .map(|d| SearchHit {
                conid: d.contract.contract_id,
                symbol: d.contract.symbol.0.clone(),
                name: d.contract.description.clone(),
                exchange: d.contract.primary_exchange.0.clone(),
                currency: d.contract.currency.0.clone(),
            })
            .collect())
    }

    async fn lookup_security(&self, conid: i32) -> Result<SecurityDetails, BrokerError> {
        // A contract_id lookup resolves without a security type: the conid
        // identifies the contract on its own (builder accepts it; TWS resolves
        // it without one).
        let contract = ContractBuilder::new()
            .contract_id(conid)
            .build()
            .map_err(|e| BrokerError::SecurityNotFound(format!("conid {conid}: {e}")))?;
        let details = self.client.contract_details(&contract).fetch().await?;
        let Some(d) = details.first() else {
            return Err(BrokerError::SecurityNotFound(format!("conid {conid}")));
        };
        Ok(details_from(d))
    }

    async fn contract_details(&self, security: &Security) -> Result<SecurityDetails, BrokerError> {
        let contract = self.stock_contract_resolved(security).await?;
        let details = self.client.contract_details(&contract).fetch().await?;
        let Some(d) = details.first() else {
            return Err(BrokerError::SecurityNotFound(security.symbol.clone()));
        };
        Ok(details_from(d))
    }

    async fn account_values(&self) -> Result<Vec<AccountValue>, BrokerError> {
        let accounts = self.client.managed_accounts().await?;
        let Some(account) = accounts.first() else {
            return Ok(Vec::new());
        };
        let mut stream = self
            .client
            .account_updates(account.as_str())
            .await?
            .filter_data();
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            match item? {
                AccountUpdate::AccountValue(v) => out.push(AccountValue {
                    tag: v.key,
                    value: v.value,
                    currency: v.currency,
                }),
                AccountUpdate::End => break,
                AccountUpdate::PortfolioValue(_) | AccountUpdate::UpdateTime(_) => {}
            }
        }
        Ok(out)
    }

    async fn account_pnl(&self) -> Result<AccountPnL, BrokerError> {
        let accounts = self.client.managed_accounts().await?;
        let Some(account) = accounts.first() else {
            return Err(BrokerError::Other("no managed accounts".to_string()));
        };
        // reqPnL is a streaming request; take the first row, then drop the
        // subscription (dropping releases the server-side route).
        let mut stream = self
            .client
            .pnl(account.as_str())
            .subscribe()
            .await?
            .filter_data();
        let row = tokio::time::timeout(PNL_TIMEOUT, stream.next())
            .await
            .map_err(|_| BrokerError::Timeout("account pnl".to_string()))?
            .ok_or_else(|| BrokerError::Other("pnl stream ended immediately".to_string()))??;
        Ok(AccountPnL {
            daily: row.daily_pnl,
            unrealized: row.unrealized_pnl,
            realized: row.realized_pnl,
        })
    }

    async fn server_time(&self) -> Result<time::OffsetDateTime, BrokerError> {
        Ok(self.client.server_time().await?)
    }

    async fn market_open(&self, security: &Security) -> Result<bool, BrokerError> {
        let now = self.server_time().await?;
        let utc_date = now.date();
        let cached = {
            let cache = self.market_hours.lock().await;
            cache
                .get(&security_key(security))
                .and_then(|c| (c.utc_date == utc_date).then(|| session_open(&c.sessions, now)))
        };
        if let Some(open) = cached {
            return Ok(open);
        }
        // Vendor fact (verified live): contract details are per requested
        // exchange; on the primary exchange the hours are that venue's own,
        // in wall clock of `time_zone_id`. `liquid_hours` is the regular
        // session, which is what an outside-regular-hours=false order can
        // fill in.
        let contract = self.stock_contract_resolved(security).await?;
        let details = self.client.contract_details(&contract).fetch().await?;
        let Some(d) = details.first() else {
            return Err(BrokerError::SecurityNotFound(security.symbol.clone()));
        };
        let hours = if d.liquid_hours.is_empty() {
            &d.trading_hours
        } else {
            &d.liquid_hours
        };
        let sessions = sessions_to_utc(hours, &d.time_zone_id)?;
        let open = session_open(&sessions, now);
        self.market_hours
            .lock()
            .await
            .insert(security_key(security), DaySessions { utc_date, sessions });
        Ok(open)
    }

    async fn history(&self, request: &HistoryRequest) -> Result<Vec<Bar>, BrokerError> {
        if let HistorySpan::Back(span) = &request.span {
            if span.whole_seconds() <= 0 {
                return Err(BrokerError::InvalidRequest(format!(
                    "history span must be positive, got {span:?}"
                )));
            }
        }
        // Vendor fact (verified live): historical-data permissions are
        // per-exchange — this account has SMART (aggregated US) and SEHK, but
        // not the European primary venues (error 162), and SMART does not
        // resolve every non-US listing (error 200). So try the listing's own
        // exchange first, then SMART, and only then give up.
        let contract = self.stock_contract_resolved(&request.security).await?;
        match self.fetch_history(&contract, request).await {
            Err(e) if is_routing_error(&e) => {
                let smart = self.stock_contract_smart(&request.security).await?;
                self.fetch_history(&smart, request).await
            }
            other => other,
        }
    }

    async fn earliest_bar(
        &self,
        security: &Security,
        series: PriceSeries,
    ) -> Result<time::OffsetDateTime, BrokerError> {
        let contract = self.stock_contract_resolved(security).await?;
        let first = self
            .client
            .head_timestamp(&contract, ib_series(series), TradingHours::Regular)
            .await;
        if matches!(&first, Err(e) if is_routing_msg(&e.to_string())) {
            let smart = self.stock_contract_smart(security).await?;
            return Ok(self
                .client
                .head_timestamp(&smart, ib_series(series), TradingHours::Regular)
                .await?);
        }
        Ok(first?)
    }

    async fn next_order_id(&self) -> Result<i32, BrokerError> {
        Ok(self.client.next_valid_order_id().await?)
    }

    async fn place_order(&self, order: &TradeOrder) -> Result<OrderTicket, BrokerError> {
        ensure_trading_allowed(&self.mode)?;
        let order_id = self.client.next_valid_order_id().await?;
        // Orders need the currency spelled out (vendor error 200 on an
        // ambiguous SMART contract), so resolve like the read paths do.
        let contract = self.stock_contract_resolved(&order.security).await?;
        let mut ib_order = ib_order(order);
        // Vendor fact: a limit price off the contract's minimum tick is
        // rejected (error 110), so round it — one details call per order,
        // and orders are rare by design.
        if ib_order.limit_price.is_some() {
            let tick = self
                .client
                .contract_details(&contract)
                .fetch()
                .await
                .ok()
                .and_then(|rows| rows.into_iter().next().map(|d| d.min_tick))
                .unwrap_or(0.0);
            if let Some(lp) = ib_order.limit_price {
                ib_order.limit_price = Some(round_to_tick(lp, tick, order.action));
            }
        }
        let mut stream = self
            .client
            .place_order(order_id, &contract, &ib_order)
            .await?
            .filter_data();
        // Acknowledge on the first active or terminal status; until then the
        // broker has not committed to the order.
        let deadline = tokio::time::Instant::now() + ORDER_ACK_TIMEOUT;
        loop {
            let item = match tokio::time::timeout_at(deadline, stream.next()).await {
                Ok(Some(Ok(item))) => item,
                Ok(Some(Err(e))) => return Err(order_stream_error(e)),
                Ok(None) => {
                    return Err(BrokerError::Other(format!(
                        "order {order_id} stream ended before ack"
                    )))
                }
                Err(_) => return Err(BrokerError::Timeout(format!("ack of order {order_id}"))),
            };
            if let PlaceOrder::OrderStatus(s) = item {
                if s.status.is_active() || s.status.is_terminal() {
                    // Dropping the stream releases the update subscription;
                    // the order itself stays working (transmit = true).
                    return Ok(OrderTicket {
                        order_id,
                        state: order_state_from(&s.status),
                        filled: s.filled,
                        remaining: s.remaining,
                        average_fill_price: s.average_fill_price,
                    });
                }
            }
        }
    }

    async fn await_fill(
        &self,
        order_id: i32,
        timeout: Duration,
    ) -> Result<FillOutcome, BrokerError> {
        use ibapi::orders::OrderOutcome;
        Ok(match self.client.wait_for_fill(order_id, timeout).await? {
            OrderOutcome::Filled(s) => FillOutcome::Filled {
                filled: s.filled,
                average_price: s.average_fill_price,
            },
            OrderOutcome::Ended(s) => FillOutcome::Ended {
                state: order_state_from(&s.status),
                filled: s.filled,
            },
            OrderOutcome::TimedOut(s) => FillOutcome::TimedOut {
                state: s.map(|st| order_state_from(&st.status)),
            },
            OrderOutcome::Rejected(n) => FillOutcome::Rejected(n.to_string()),
            OrderOutcome::PendingCreation(n) => {
                FillOutcome::Rejected(format!("pending creation after reconnect: {n}"))
            }
        })
    }

    async fn cancel_order(&self, order_id: i32) -> Result<(), BrokerError> {
        ensure_trading_allowed(&self.mode)?;
        let mut stream = self.client.cancel_order(order_id).await?.filter_data();
        let deadline = tokio::time::Instant::now() + CANCEL_TIMEOUT;
        loop {
            let item = tokio::time::timeout_at(deadline, stream.next())
                .await
                .map_err(|_| BrokerError::Timeout(format!("cancel of order {order_id}")))?;
            match item {
                // The reply stream ended without a terminal status: nothing
                // left to cancel.
                None => return Ok(()),
                Some(Err(e)) => return Err(e.into()),
                Some(Ok(CancelOrder::OrderStatus(s))) => {
                    if s.status.is_terminal() {
                        return Ok(());
                    }
                }
            }
        }
    }

    async fn cancel_all_orders(&self) -> Result<(), BrokerError> {
        ensure_trading_allowed(&self.mode)?;
        self.client.global_cancel().await?;
        Ok(())
    }

    async fn open_orders(&self) -> Result<Vec<OpenOrder>, BrokerError> {
        let mut stream = self.client.open_orders().await?.filter_data();
        let mut rows: Vec<OrderData> = Vec::new();
        let mut statuses: std::collections::HashMap<i32, OrderStatus> = Default::default();
        while let Some(item) = stream.next().await {
            match item? {
                Orders::OpenOrder(d) => rows.push(d),
                Orders::OrderStatus(s) => {
                    statuses.insert(s.order_id, s);
                }
            }
        }
        Ok(rows
            .iter()
            .map(|d| open_order_from(d, statuses.get(&d.order.order_id)))
            .collect())
    }

    async fn completed_orders(
        &self,
        api_only: bool,
    ) -> Result<Vec<CompletedOrderInfo>, BrokerError> {
        let which = if api_only { ApiOnly::Yes } else { ApiOnly::No };
        let mut stream = self.client.completed_orders(which).await?.filter_data();
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            out.push(completed_from(&item?));
        }
        Ok(out)
    }

    async fn executions(
        &self,
        since: Option<time::OffsetDateTime>,
        last_n_days: i32,
    ) -> Result<Vec<Execution>, BrokerError> {
        // The broker caps the window at 7 days and a `time` filter never
        // extends the days it covers, so clamp here rather than send a
        // silently-empty request.
        let filter = ibapi::orders::ExecutionFilter {
            time: since,
            last_n_days: last_n_days.clamp(0, 7),
            ..Default::default()
        };
        let mut stream = self.client.executions(filter).await?.filter_data();
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            if let Executions::ExecutionData(d) = item? {
                out.push(execution_from(&d));
            }
        }
        Ok(out)
    }
}

impl IbkrBroker {
    /// `reqMatchingSymbols` under the vendor's one-per-second pacing, shared
    /// by every broker instance in the process.
    async fn matching_symbols_paced(
        &self,
        pattern: &str,
    ) -> Result<Vec<ibapi::contracts::ContractDescription>, BrokerError> {
        let mut _gate = SEARCH_PACING.lock().await;
        if let Some(start) = *_gate {
            let since = start.elapsed();
            if since < SEARCH_PACE {
                tokio::time::sleep(SEARCH_PACE - since).await;
            }
        }
        *_gate = Some(std::time::Instant::now());
        Ok(self.client.matching_symbols(pattern).await?)
    }

    /// Resolve a fire [`Security`] to a fully-specified stock contract,
    /// currency included. Vendor fact (error 200, verified live): historical
    /// and contract-details requests for a SMART-routed stock are rejected as
    /// ambiguous without a currency, so the currency comes from a paced symbol
    /// search — preferring the listing on the security's own exchange.
    async fn stock_contract_resolved(&self, security: &Security) -> Result<Contract, BrokerError> {
        if let Some(contract) = self.resolved.lock().await.get(security) {
            return Ok(contract.clone());
        }
        let contract = self.resolve_contract(security, &security.exchange).await?;
        self.resolved
            .lock()
            .await
            .insert(security.clone(), contract.clone());
        Ok(contract)
    }

    /// The same resolution with the exchange forced to SMART — the fallback
    /// route when the listing's own exchange has no data permissions.
    async fn stock_contract_smart(&self, security: &Security) -> Result<Contract, BrokerError> {
        self.resolve_contract(security, "SMART").await
    }

    /// Build a stock contract for `security` on `exchange`, currency included.
    /// Vendor fact (error 200, verified live): contracts routed to SMART are
    /// ambiguous without a currency, so the currency comes from a paced symbol
    /// search — preferring the listing on the security's own exchange.
    async fn resolve_contract(
        &self,
        security: &Security,
        exchange: &str,
    ) -> Result<Contract, BrokerError> {
        let descriptions = self.matching_symbols_paced(&security.symbol).await?;
        let desc = descriptions
            .iter()
            .find(|d| d.contract.primary_exchange.0 == security.exchange)
            .or_else(|| {
                descriptions
                    .iter()
                    .find(|d| d.contract.symbol.0 == security.symbol)
            })
            .or_else(|| descriptions.first())
            .ok_or_else(|| BrokerError::SecurityNotFound(security.symbol.clone()))?;
        ContractBuilder::new()
            .symbol(security.symbol.as_str())
            .security_type(SecurityType::Stock)
            .exchange(exchange)
            .currency(desc.contract.currency.0.as_str())
            .build()
            .map_err(|_| BrokerError::SecurityNotFound(security.symbol.clone()))
    }

    /// One historical-bars request against a fully-resolved contract,
    /// paced right before the send.
    async fn fetch_history(
        &self,
        contract: &Contract,
        request: &HistoryRequest,
    ) -> Result<Vec<Bar>, BrokerError> {
        let base = self
            .client
            .historical_data(contract, ib_bar_size(request.bar_size));
        let hours = if request.regular_hours_only {
            TradingHours::Regular
        } else {
            TradingHours::Extended
        };
        // The pacing key identifies the request for the 15 s identical-request
        // rule; the pacer is consulted right before each send.
        let pace_key = format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{}",
            request.security.symbol,
            contract.exchange.0,
            request.bar_size,
            request.span,
            request.series,
            request.regular_hours_only
        );
        // `duration` and `between` produce different builder types, so each
        // arm fetches its own request.
        let data = match &request.span {
            HistorySpan::Back(span) => {
                self.pace_historical(&pace_key).await;
                base.duration(ib_history_duration(*span))
                    .what_to_show(ib_series(request.series))
                    .trading_hours(hours)
                    .fetch()
                    .await?
            }
            HistorySpan::Window { start, end } => {
                self.pace_historical(&pace_key).await;
                base.between(*start, *end)
                    .what_to_show(ib_series(request.series))
                    .trading_hours(hours)
                    .fetch()
                    .await?
            }
        };
        Ok(data.bars.iter().map(bar_from).collect())
    }

    /// Enforce the historical-data pacing rules for one request identified by
    /// `key`, process-wide. Sleeps outside the lock; planned send times in
    /// the pacer keep concurrent callers correctly spaced.
    async fn pace_historical(&self, key: &str) {
        let wait = {
            let mut pacer = HISTORY_PACING.lock().await;
            history_pace(std::time::Instant::now(), key, &mut pacer)
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

    /// ISIN lookup via contract details. IBKR answers with one row per listing
    /// venue — and repeats rows within a venue — so dedupe on conid, first
    /// wins.
    async fn search_by_isin(&self, isin: &str) -> Result<Vec<SearchHit>, BrokerError> {
        let contract = ContractBuilder::new()
            .security_id_type(ibapi::contracts::SecurityIdType::Isin)
            .security_id(isin)
            .build()
            .map_err(|e| BrokerError::SecurityNotFound(format!("{isin}: {e}")))?;
        let details = self.client.contract_details(&contract).fetch().await?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for d in &details {
            if !seen.insert(d.contract.contract_id) {
                continue;
            }
            out.push(SearchHit {
                conid: d.contract.contract_id,
                symbol: d.contract.symbol.0.clone(),
                name: d.long_name.clone(),
                exchange: d.contract.exchange.0.clone(),
                currency: d.contract.currency.0.clone(),
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    /// Limit prices land exactly on the tick, toward the market: buys never
    /// above the intended limit, sells never below it.
    #[test]
    fn limit_price_rounds_to_the_tick() {
        assert_eq!(round_to_tick(124.8612, 0.01, OrderAction::Buy), 124.86);
        assert_eq!(round_to_tick(124.8612, 0.01, OrderAction::Sell), 124.87);
        // HKD-style 0.5 tick
        assert_eq!(round_to_tick(55.56, 0.5, OrderAction::Buy), 55.5);
        assert_eq!(round_to_tick(55.56, 0.5, OrderAction::Sell), 56.0);
        // a missing tick falls back to cents
        assert_eq!(round_to_tick(124.8612, 0.0, OrderAction::Buy), 124.86);
        // exact multiples stay put, without float dust
        assert_eq!(round_to_tick(100.0, 0.01, OrderAction::Buy), 100.0);
    }

    /// The kill switch refuses every mode but live, and parsing fails safe:
    /// anything unknown reads as research.
    #[test]
    fn trading_guard_refuses_unless_live() {
        assert!(matches!(
            ensure_trading_allowed(&TradingMode::Research),
            Err(BrokerError::TradingDisabled)
        ));
        assert!(ensure_trading_allowed(&TradingMode::Live).is_ok());
        assert_eq!(TradingMode::parse("live"), TradingMode::Live);
        assert_eq!(TradingMode::parse(" LIVE "), TradingMode::Live);
        assert_eq!(TradingMode::parse("research"), TradingMode::Research);
        assert_eq!(TradingMode::parse("banana"), TradingMode::Research);
        assert_eq!(TradingMode::parse(""), TradingMode::Research);
        assert_eq!(TradingMode::default(), TradingMode::Research);
    }

    /// The search routes identifier-shaped input down the contract-details
    /// path; everything else is a ticker/company search. Fictional ISINs only.
    #[test]
    fn isin_shape_detection() {
        assert!(looks_like_isin("AB1234567890"));
        assert!(looks_like_isin("ZY9988776655"));
        assert!(!looks_like_isin("IBM"));
        assert!(!looks_like_isin("Renault"));
        assert!(!looks_like_isin("AB123456789")); // 11 chars
        assert!(!looks_like_isin("AB12345678901")); // 13 chars
        assert!(!looks_like_isin("1B1234567890")); // country code not alphabetic
        assert!(!looks_like_isin("AB12345-6789")); // punctuation
    }

    #[test]
    fn bar_from_normalises_daily_bars_to_midnight_utc() {
        let ib = IbBar {
            date: BarTimestamp::Date(date!(2026 - 12 - 15)),
            open: 100.0,
            high: 110.0,
            low: 99.0,
            close: 108.0,
            volume: Some(1234.0),
            wap: Some(105.0),
            count: Some(42),
        };
        let bar = bar_from(&ib);
        assert_eq!(bar.time, datetime!(2026 - 12 - 15 0:00 UTC));
        assert_eq!(bar.close, 108.0);
        assert_eq!(bar.volume, Some(1234.0));
    }

    #[test]
    fn bar_from_keeps_intraday_timestamps() {
        let ib = IbBar {
            date: BarTimestamp::DateTime(datetime!(2026 - 12 - 15 14:30 UTC)),
            open: 1.0,
            high: 2.0,
            low: 0.5,
            close: 1.5,
            volume: None,
            wap: None,
            count: None,
        };
        let bar = bar_from(&ib);
        assert_eq!(bar.time, datetime!(2026 - 12 - 15 14:30 UTC));
        assert_eq!(bar.volume, None);
    }

    /// Every fire order kind survives the round trip through ibapi's order.
    #[test]
    fn order_kind_round_trips() {
        let kinds = [
            OrderKind::Market,
            OrderKind::Limit { limit_price: 10.5 },
            OrderKind::Stop { stop_price: 9.0 },
            OrderKind::StopLimit {
                stop_price: 9.0,
                limit_price: 9.5,
            },
            OrderKind::MarketIfTouched { trigger_price: 8.0 },
            OrderKind::LimitIfTouched {
                trigger_price: 8.0,
                limit_price: 8.5,
            },
            OrderKind::MarketToLimit,
            OrderKind::MarketOnClose,
            OrderKind::LimitOnClose { limit_price: 11.0 },
        ];
        for kind in kinds {
            let (order_type, limit, aux) = ib_order_kind(&kind);
            let order = IbOrder {
                order_type: Some(order_type),
                limit_price: limit,
                aux_price: aux,
                ..Default::default()
            };
            assert_eq!(order_kind_from(&order), kind);
        }
        // Unmodelled types round-trip as Other(wire code).
        let (order_type, _, _) = ib_order_kind(&OrderKind::Other("PEG BENCH".to_string()));
        let order = IbOrder {
            order_type: Some(order_type),
            ..Default::default()
        };
        assert_eq!(
            order_kind_from(&order),
            OrderKind::Other("PEG BENCH".to_string())
        );
    }

    #[test]
    fn ib_order_carries_fire_fields() {
        let fire = TradeOrder {
            security: Security {
                symbol: "ZZZ".into(),
                exchange: "SMART".into(),
            },
            action: OrderAction::Buy,
            quantity: 2.0,
            kind: OrderKind::Limit { limit_price: 400.0 },
            time_in_force: TimeInForce::GoodTillCanceled,
            outside_regular_hours: true,
            reference: "rebalance-42".into(),
        };
        let order = ib_order(&fire);
        assert_eq!(order.action, Action::Buy);
        assert_eq!(order.total_quantity, 2.0);
        assert_eq!(order.order_type, Some(OrderType::Limit));
        assert_eq!(order.limit_price, Some(400.0));
        assert_eq!(order.tif, IbTimeInForce::GoodTillCanceled);
        assert!(order.outside_rth);
        assert_eq!(order.order_ref, "rebalance-42");
        assert!(order.transmit);
    }

    #[test]
    fn order_states_map_both_ways() {
        assert_eq!(
            order_state_from(&OrderStatusKind::Submitted),
            OrderState::Submitted
        );
        assert_eq!(
            order_state_from(&OrderStatusKind::Filled),
            OrderState::Filled
        );
        assert_eq!(
            order_state_from(&OrderStatusKind::Unknown("Weird".into())),
            OrderState::Unknown("Weird".into())
        );
    }

    #[test]
    fn history_duration_avoids_the_86400_second_cap() {
        // Vendor fact (error 321): durations in seconds above 86400 are
        // rejected, so longer spans must go out in days.
        assert_eq!(
            ib_history_duration(time::Duration::seconds(3600)),
            IbHistoryDuration::seconds(3600)
        );
        assert_eq!(
            ib_history_duration(time::Duration::days(365)),
            IbHistoryDuration::days(365)
        );
        assert_eq!(
            ib_history_duration(time::Duration::hours(25)),
            IbHistoryDuration::days(2)
        );
        assert_eq!(
            ib_history_duration(time::Duration::seconds(0)),
            IbHistoryDuration::seconds(1)
        );
    }

    #[test]
    fn tif_round_trips() {
        for tif in [
            TimeInForce::Day,
            TimeInForce::GoodTillCanceled,
            TimeInForce::ImmediateOrCancel,
            TimeInForce::FillOrKill,
            TimeInForce::OnOpen,
            TimeInForce::GoodTillDate,
        ] {
            assert_eq!(tif_from(&ib_tif(&tif)), tif);
        }
        assert_eq!(
            tif_from(&IbTimeInForce::Auction),
            TimeInForce::Other("AUC".to_string())
        );
    }

    /// The historical pacer enforces the vendor rules: 15 s between
    /// identical requests, a global minimum gap, and a 60-per-10-min cap.
    #[test]
    fn history_pacer_rules() {
        let t0 = std::time::Instant::now();
        let mut state = HistoryPacer::new();

        // First request goes immediately.
        assert_eq!(history_pace(t0, "ZZZ|Day|1Y", &mut state), Duration::ZERO);

        // A different request inside the minimum gap waits out the gap.
        let wait = history_pace(t0 + Duration::from_millis(100), "ZZZ|Day|30D", &mut state);
        assert_eq!(wait, Duration::from_millis(300));

        // An identical request inside 15 s waits out the remainder of the 15 s
        // (the first ZZZ send was planned at t0).
        let wait = history_pace(t0 + Duration::from_secs(2), "ZZZ|Day|1Y", &mut state);
        assert_eq!(wait, Duration::from_secs(13)); // planned send: t0 + 15 s

        // Still inside 15 s of that *planned* send, the next identical
        // request keeps waiting.
        let wait = history_pace(t0 + Duration::from_secs(16), "ZZZ|Day|1Y", &mut state);
        assert_eq!(wait, Duration::from_secs(14)); // planned send: t0 + 30 s

        // Once 15 s have passed since the last *planned* send (t0 + 30 s),
        // the identical rule no longer applies and only the gap can.
        let wait = history_pace(t0 + Duration::from_secs(46), "ZZZ|Day|1Y", &mut state);
        assert_eq!(wait, Duration::ZERO);
    }

    #[test]
    fn history_pacer_window_cap() {
        let t0 = std::time::Instant::now();
        let mut state = HistoryPacer::new();
        // Fill the window: send 60 requests exactly HISTORY_MIN_GAP apart
        // (all inside the 10-minute window).
        for i in 0..HISTORY_WINDOW_MAX {
            let now = t0 + HISTORY_MIN_GAP * i as u32;
            assert_eq!(
                history_pace(now, &format!("s{i}"), &mut state),
                Duration::ZERO
            );
        }
        // The 61st request must wait until the oldest send leaves the window.
        let now = t0 + HISTORY_MIN_GAP * HISTORY_WINDOW_MAX as u32;
        let wait = history_pace(now, "overflow", &mut state);
        assert_eq!(
            wait,
            HISTORY_WINDOW - HISTORY_MIN_GAP * HISTORY_WINDOW_MAX as u32
        );
        // Once the whole window has slid past, requests flow again.
        let later = t0
            + HISTORY_WINDOW
            + HISTORY_MIN_GAP * HISTORY_WINDOW_MAX as u32
            + Duration::from_secs(1);
        let wait = history_pace(later, "after", &mut state);
        assert!(wait <= HISTORY_MIN_GAP);
    }
}

#[cfg(test)]
mod market_hours_tests {
    use super::*;

    fn utc(y: i32, m: u8, d: u8, h: u8, min: u8) -> time::OffsetDateTime {
        let date = time::Date::from_calendar_date(y, m.try_into().unwrap(), d).unwrap();
        let time = time::Time::from_hms(h, min, 0).unwrap();
        time::OffsetDateTime::new_utc(date, time)
    }

    #[test]
    fn legacy_zones_map_to_iana() {
        assert!(legacy_zone("MET").is_some());
        assert!(legacy_zone("Hongkong").is_some());
        assert!(
            legacy_zone("US/Central").is_some(),
            "IANA names pass through"
        );
        assert!(legacy_zone("Nope").is_none());
    }

    #[test]
    fn sehk_split_day_parses_to_utc() {
        // Live wire format: two sessions on one date, wall clock in Hongkong.
        let hours = vec![
            "20261216:0930-20261216:1200".to_string(),
            "20261216:1300-20261216:1610".to_string(),
            "20261219:CLOSED".to_string(),
        ];
        let sessions = sessions_to_utc(&hours, "Hongkong").unwrap();
        assert_eq!(sessions.len(), 2, "CLOSED days are skipped");
        // HKT is UTC+8 with no DST.
        assert_eq!(sessions[0].0, utc(2026, 12, 16, 1, 30));
        assert_eq!(sessions[0].1, utc(2026, 12, 16, 4, 0));
        assert_eq!(sessions[1].0, utc(2026, 12, 16, 5, 0));
        assert_eq!(sessions[1].1, utc(2026, 12, 16, 8, 10));
    }

    #[test]
    fn met_session_uses_winter_offset() {
        let hours = vec!["20261216:0900-20261216:1745".to_string()];
        let sessions = sessions_to_utc(&hours, "MET").unwrap();
        // December: CET = UTC+1.
        assert_eq!(sessions[0].0, utc(2026, 12, 16, 8, 0));
        assert_eq!(sessions[0].1, utc(2026, 12, 16, 16, 45));
    }

    #[test]
    fn session_open_boundaries() {
        let sessions = vec![(utc(2026, 12, 16, 8, 0), utc(2026, 12, 16, 16, 45))];
        assert!(!session_open(&sessions, utc(2026, 12, 16, 7, 59)));
        assert!(
            session_open(&sessions, utc(2026, 12, 16, 8, 0)),
            "start inclusive"
        );
        assert!(session_open(&sessions, utc(2026, 12, 16, 16, 44)));
        assert!(
            !session_open(&sessions, utc(2026, 12, 16, 16, 45)),
            "end exclusive"
        );
        assert!(
            !session_open(&sessions, utc(2026, 12, 19, 12, 0)),
            "CLOSED day"
        );
    }

    #[test]
    fn unknown_zone_is_an_error_not_a_guess() {
        let hours = vec!["20261216:0900-20261216:1745".to_string()];
        assert!(sessions_to_utc(&hours, "Mars/Olympus").is_err());
    }

    /// Order-stream errors: a TWS order-rejection notice (10311 direct-route
    /// precaution, 201 margin, 461 lot size) maps to `OrderRejected` — the order
    /// was discarded, no retry of the identical order is useful — while any
    /// other error keeps the generic mapping.
    #[test]
    fn order_stream_errors_classify_rejections_apart() {
        let notice = |code: i32, message: &str| {
            ibapi::Error::Notice(ibapi::notices::Notice {
                request_id: Some(7),
                code,
                message: message.to_string(),
                error_time: None,
                advanced_order_reject_json: None,
            })
        };
        match order_stream_error(notice(10311, "directly routed to SBF")) {
            BrokerError::OrderRejected(m) => assert!(m.contains("[10311]")),
            other => panic!("10311 must classify as OrderRejected, got {other:?}"),
        }
        match order_stream_error(notice(201, "margin exceeded")) {
            BrokerError::OrderRejected(m) => assert!(m.contains("[201]")),
            other => panic!("201 must classify as OrderRejected, got {other:?}"),
        }
        // fractional size on a fresh order stream is a rejection too
        match order_stream_error(notice(
            10243,
            "Fractional-sized order cannot be placed via API",
        )) {
            BrokerError::OrderRejected(m) => assert!(m.contains("[10243]")),
            other => panic!("10243 must classify as OrderRejected, got {other:?}"),
        }
        // 200 on an order stream is also a rejection per the crate (the
        // contract could not be resolved, so no order was created)...
        match order_stream_error(notice(200, "no security definition")) {
            BrokerError::OrderRejected(m) => assert!(m.contains("[200]")),
            other => panic!("200 on an order stream is a rejection, got {other:?}"),
        }
        // ...while a connectivity notice is not.
        match order_stream_error(notice(1100, "Connectivity between IB and TWS restored")) {
            BrokerError::Other(m) => assert!(m.contains("[1100]")),
            other => panic!("1100 is a system message, not a rejection, got {other:?}"),
        }
        match order_stream_error(ibapi::Error::Io(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "socket closed",
        ))) {
            BrokerError::Other(_) => {}
            other => panic!("io errors stay generic, got {other:?}"),
        }
    }
}
