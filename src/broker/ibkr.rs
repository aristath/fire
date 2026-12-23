use std::time::Duration;

use ibapi::contracts::ContractBuilder;
use ibapi::prelude::*;

use crate::broker::Quote as FireQuote;
use crate::broker::{
    Account, AccountPnL, AccountValue, Bar, BarSize, Broker, BrokerError, CompletedOrderInfo,
    Execution, FillOutcome, FxPair, FxRate, HistoryRequest, HistorySpan, OpenOrder, OrderAction,
    OrderKind, OrderState, OrderTicket, Position, PriceSeries, SearchHit, Security,
    SecurityDetails, TimeInForce, TradeOrder, TradingMode,
};

use ibapi::market_data::historical::{
    Bar as IbBar, BarSize as IbBarSize, BarTimestamp, Duration as IbHistoryDuration,
    WhatToShow as IbWhatToShow,
};
use ibapi::orders::{
    Action, CancelOrder, CompletedOrder as IbCompletedOrder, ExecutionData, ExecutionSide,
    Executions, Order as IbOrder, OrderData, OrderStatus, OrderStatusKind, OrderType,
    TimeInForce as IbTimeInForce,
};

const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);

const SEARCH_PACE: Duration = Duration::from_secs(1);
static SEARCH_PACING: tokio::sync::Mutex<Option<std::time::Instant>> =
    tokio::sync::Mutex::const_new(None);

const HISTORY_MIN_GAP: Duration = Duration::from_millis(400);
const HISTORY_IDENTICAL_GAP: Duration = Duration::from_secs(15);
const HISTORY_WINDOW: Duration = Duration::from_secs(600);
const HISTORY_WINDOW_MAX: usize = 60;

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

fn history_pace(now: std::time::Instant, key: &str, state: &mut HistoryPacer) -> Duration {
    let mut wait = Duration::ZERO;
    state
        .recent
        .retain(|(_, t)| now.saturating_duration_since(*t) < HISTORY_IDENTICAL_GAP);
    if let Some((_, t)) = state.recent.iter().find(|(k, _)| k == key) {
        let since = now.saturating_duration_since(*t);
        if since < HISTORY_IDENTICAL_GAP {
            wait = wait.max(HISTORY_IDENTICAL_GAP - since);
        }
    }
    if let Some(last_at) = state.last {
        let since = now.saturating_duration_since(last_at);
        if since < HISTORY_MIN_GAP {
            wait = wait.max(HISTORY_MIN_GAP - since);
        }
    }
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

fn looks_like_isin(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 12
        && b[..2].iter().all(|c| c.is_ascii_alphabetic())
        && b[2..].iter().all(|c| c.is_ascii_alphanumeric())
}

fn stock_contract(security: &Security) -> Result<Contract, BrokerError> {
    ContractBuilder::new()
        .symbol(security.symbol.as_str())
        .security_type(SecurityType::Stock)
        .exchange(security.exchange.as_str())
        .build()
        .map_err(|_| BrokerError::SecurityNotFound(security.symbol.clone()))
}

fn stock_contract_on(
    symbol: &str,
    exchange: &str,
    currency: &str,
) -> Result<Contract, BrokerError> {
    ContractBuilder::new()
        .symbol(symbol)
        .security_type(SecurityType::Stock)
        .exchange(exchange)
        .currency(currency)
        .build()
        .map_err(|_| BrokerError::SecurityNotFound(symbol.to_string()))
}

pub(crate) fn direct_history_contracts(request: &HistoryRequest) -> Vec<Contract> {
    let mut contracts = Vec::new();
    if request.conid != 0 {
        if let Ok(c) = ContractBuilder::new()
            .contract_id(request.conid)
            .security_type(SecurityType::Stock)
            .exchange(request.security.exchange.as_str())
            .currency(request.currency.as_str())
            .build()
        {
            contracts.push(c);
        }
    }
    if request.security.exchange != "SMART" {
        if let Ok(c) = stock_contract_on(
            &request.security.symbol,
            &request.security.exchange,
            &request.currency,
        ) {
            contracts.push(c);
        }
    }
    if let Ok(c) = stock_contract_on(&request.security.symbol, "SMART", &request.currency) {
        contracts.push(c);
    }
    contracts
}

pub(crate) fn description_history_contracts(
    request: &HistoryRequest,
    descriptions: &[ibapi::contracts::ContractDescription],
) -> Vec<Contract> {
    let mut hits: Vec<&ibapi::contracts::ContractDescription> = descriptions
        .iter()
        .filter(|d| {
            d.contract.symbol.0 == request.security.symbol
                && d.contract.currency.0 == request.currency
                && d.contract.primary_exchange.0 != "SMART"
        })
        .collect();
    hits.sort_by_key(|d| d.contract.primary_exchange.0 != request.security.exchange);
    hits.iter()
        .filter_map(|d| {
            stock_contract_on(
                &request.security.symbol,
                &d.contract.primary_exchange.0,
                &request.currency,
            )
            .ok()
        })
        .collect()
}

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

const ORDER_ACK_TIMEOUT: Duration = Duration::from_secs(30);

const CANCEL_TIMEOUT: Duration = Duration::from_secs(15);

const PNL_TIMEOUT: Duration = Duration::from_secs(15);

impl From<OrderAction> for Action {
    fn from(action: OrderAction) -> Self {
        match action {
            OrderAction::Buy => Action::Buy,
            OrderAction::Sell => Action::Sell,
            OrderAction::SellShort => Action::SellShort,
            OrderAction::SellLong => Action::SellLong,
        }
    }
}

impl From<&Action> for OrderAction {
    fn from(action: &Action) -> Self {
        match action {
            Action::Buy => OrderAction::Buy,
            Action::Sell => OrderAction::Sell,
            Action::SellShort => OrderAction::SellShort,
            Action::SellLong => OrderAction::SellLong,
        }
    }
}

impl From<BarSize> for IbBarSize {
    fn from(size: BarSize) -> Self {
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
}

impl From<PriceSeries> for IbWhatToShow {
    fn from(series: PriceSeries) -> Self {
        match series {
            PriceSeries::Trades => IbWhatToShow::Trades,
            PriceSeries::Midpoint => IbWhatToShow::MidPoint,
            PriceSeries::Bid => IbWhatToShow::Bid,
            PriceSeries::Ask => IbWhatToShow::Ask,
            PriceSeries::BidAsk => IbWhatToShow::BidAsk,
        }
    }
}

impl From<&OrderStatusKind> for OrderState {
    fn from(status: &OrderStatusKind) -> Self {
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
}

impl From<&Contract> for Security {
    fn from(c: &Contract) -> Self {
        Security {
            symbol: c.symbol.0.clone(),
            exchange: c.exchange.0.clone(),
            conid: (c.contract_id > 0).then_some(c.contract_id),
        }
    }
}

impl From<&IbBar> for Bar {
    fn from(b: &IbBar) -> Self {
        let time = match &b.date {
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
}

fn listing_venue(contract: &ibapi::contracts::Contract) -> String {
    if contract.primary_exchange.0.is_empty() {
        contract.exchange.0.clone()
    } else {
        contract.primary_exchange.0.clone()
    }
}

impl From<&ibapi::contracts::ContractDetails> for SecurityDetails {
    fn from(d: &ibapi::contracts::ContractDetails) -> Self {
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
            exchange: listing_venue(&d.contract),
            currency: d.contract.currency.0.clone(),
            time_zone_id: d.time_zone_id.clone(),
            size_increment: d.size_increment,
            suggested_size_increment: d.suggested_size_increment,
        }
    }
}

impl From<&TimeInForce> for IbTimeInForce {
    fn from(tif: &TimeInForce) -> Self {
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
}

impl From<&IbTimeInForce> for TimeInForce {
    fn from(tif: &IbTimeInForce) -> Self {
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
}

impl From<&TradeOrder> for IbOrder {
    fn from(order: &TradeOrder) -> Self {
        let (order_type, limit_price, aux_price) = ib_order_kind(&order.kind);
        IbOrder {
            action: order.action.into(),
            total_quantity: order.quantity,
            order_type: Some(order_type),
            limit_price,
            aux_price,
            tif: (&order.time_in_force).into(),
            outside_rth: order.outside_regular_hours,
            order_ref: order.reference.clone(),
            transmit: true,
            ..Default::default()
        }
    }
}

fn round_to_tick(price: f64, tick: f64, action: OrderAction) -> f64 {
    let tick = if tick > 0.0 { tick } else { 0.01 };
    let rounded = match action {
        OrderAction::Buy => (price / tick).floor() * tick,
        _ => (price / tick).ceil() * tick,
    };
    (rounded * 1e8).round() / 1e8
}

fn ensure_trading_allowed(mode: &TradingMode) -> Result<(), BrokerError> {
    if mode.allows_trades() {
        Ok(())
    } else {
        Err(BrokerError::TradingDisabled)
    }
}

fn is_routing_msg(m: &str) -> bool {
    m.contains("[162]") || m.contains("[200]")
}

fn ib_history_duration(span: time::Duration) -> IbHistoryDuration {
    const DAY: i64 = 86_400;
    let secs = span.whole_seconds().clamp(1, i64::from(i32::MAX));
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

fn open_order_from(data: &OrderData, status: Option<&OrderStatus>) -> OpenOrder {
    let order = &data.order;
    OpenOrder {
        order_id: order.order_id,
        security: Security::from(&data.contract),
        action: OrderAction::from(&order.action),
        quantity: order.total_quantity,
        kind: order_kind_from(order),
        state: status
            .map(|s| OrderState::from(&s.status))
            .unwrap_or(OrderState::Submitted),
        filled: status.map(|s| s.filled).unwrap_or(0.0),
        remaining: status.map(|s| s.remaining).unwrap_or(order.total_quantity),
        average_fill_price: status.and_then(|s| s.average_fill_price),
        time_in_force: TimeInForce::from(&order.tif),
        reference: order.order_ref.clone(),
    }
}

fn completed_from(c: &IbCompletedOrder) -> CompletedOrderInfo {
    let order = &c.order;
    CompletedOrderInfo {
        order_id: order.order_id,
        security: Security::from(&c.contract),
        action: OrderAction::from(&order.action),
        quantity: order.total_quantity + order.filled_quantity,
        kind: order_kind_from(order),
        state: OrderState::from(&c.order_state.status),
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
        security: Security::from(&data.contract),
        side: match e.side {
            ExecutionSide::Bought => OrderAction::Buy,
            ExecutionSide::Sold => OrderAction::Sell,
        },
        quantity: e.shares,
        price: e.price,
        time: e.time_parsed().and_then(|t| t.utc()),
        time_raw: e.time.clone(),
        account: e.account.clone(),
        exchange: e.exchange.clone(),
        cumulative_quantity: e.cumulative_quantity,
        average_price: e.average_price,
        is_liquidation: e.is_liquidation,
    }
}

pub struct IbkrBroker {
    client: Client,
    resolved: tokio::sync::Mutex<std::collections::HashMap<Security, Contract>>,
    mode: TradingMode,
    market_hours: tokio::sync::Mutex<std::collections::HashMap<SecurityKey, DaySessions>>,
}

impl IbkrBroker {
    pub async fn connect(addr: &str, client_id: i32) -> Result<Self, BrokerError> {
        Self::connect_with_mode(addr, client_id, TradingMode::default()).await
    }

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

struct DaySessions {
    utc_date: time::Date,
    sessions: Vec<(time::OffsetDateTime, time::OffsetDateTime)>,
}

type SecurityKey = (String, String, Option<i32>);

fn security_key(security: &Security) -> SecurityKey {
    (
        security.symbol.clone(),
        security.exchange.clone(),
        security.conid,
    )
}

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

fn session_open(
    sessions: &[(time::OffsetDateTime, time::OffsetDateTime)],
    now: time::OffsetDateTime,
) -> bool {
    sessions.iter().any(|(s, e)| now >= *s && now < *e)
}

impl From<ibapi::Error> for BrokerError {
    fn from(e: ibapi::Error) -> Self {
        BrokerError::Other(e.to_string())
    }
}

const FRACTIONAL_ORDER_CODE: i32 = 10243;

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
                        conid: (v.contract.contract_id > 0).then_some(v.contract.contract_id),
                    },
                    quantity: v.position,
                    average_cost: v.average_cost,
                    market_price: v.market_price,
                    market_value: v.market_value,
                    unrealized_pnl: v.unrealized_pnl,
                    realized_pnl: v.realized_pnl,
                }),
                AccountUpdate::End => break,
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
            let query = if contract.contract_id > 0 {
                ContractBuilder::new()
                    .contract_id(contract.contract_id)
                    .build()
                    .map_err(|e| BrokerError::Other(format!("details query: {e}")))?
            } else {
                contract.clone()
            };
            let details = self.client.contract_details(&query).fetch().await?;
            let Some(d) = details.first() else {
                eprintln!(
                    "broker: no contract details for {} — skipped",
                    contract.symbol.0
                );
                continue;
            };
            out.push(SecurityDetails::from(d));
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
        let contract = ContractBuilder::new()
            .contract_id(conid)
            .build()
            .map_err(|e| BrokerError::SecurityNotFound(format!("conid {conid}: {e}")))?;
        let details = self.client.contract_details(&contract).fetch().await?;
        let Some(d) = details.first() else {
            return Err(BrokerError::SecurityNotFound(format!("conid {conid}")));
        };
        Ok(SecurityDetails::from(d))
    }

    async fn contract_details(&self, security: &Security) -> Result<SecurityDetails, BrokerError> {
        let details = match security.conid.filter(|c| *c > 0) {
            Some(conid) => {
                let query = ContractBuilder::new()
                    .contract_id(conid)
                    .build()
                    .map_err(|e| BrokerError::Other(format!("market_open query: {e}")))?;
                let details = self.client.contract_details(&query).fetch().await?;
                let Some(d) = details.first() else {
                    return Err(BrokerError::SecurityNotFound(security.symbol.clone()));
                };
                if d.contract.symbol.0 != security.symbol {
                    return Err(BrokerError::Other(format!(
                        "conid {conid} resolved to {} but {} was expected",
                        d.contract.symbol.0, security.symbol
                    )));
                }
                details
            }
            None => {
                let contract = self.stock_contract_resolved(security).await?;
                self.client.contract_details(&contract).fetch().await?
            }
        };
        let Some(d) = details.first() else {
            return Err(BrokerError::SecurityNotFound(security.symbol.clone()));
        };
        Ok(SecurityDetails::from(d))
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
        let mut contracts = direct_history_contracts(request);
        let descriptions = self
            .matching_symbols_paced(&request.security.symbol)
            .await
            .unwrap_or_default();
        contracts.extend(description_history_contracts(request, &descriptions));
        let mut last_empty: Option<Vec<Bar>> = None;
        let mut first_error: Option<BrokerError> = None;
        for contract in &contracts {
            match self.fetch_history(contract, request).await {
                Ok(bars) if !bars.is_empty() => return Ok(bars),
                Ok(bars) => last_empty = Some(bars),
                Err(e) => {
                    eprintln!(
                        "broker: history attempt failed for conid {} ({} on {}, {}): {e}",
                        request.conid,
                        request.security.symbol,
                        contract.exchange.0,
                        request.currency
                    );
                    first_error = first_error.or(Some(e));
                }
            }
        }
        if let Some(bars) = last_empty {
            return Ok(bars);
        }
        Err(first_error
            .unwrap_or_else(|| BrokerError::SecurityNotFound(request.security.symbol.clone())))
    }

    async fn earliest_bar(
        &self,
        security: &Security,
        series: PriceSeries,
    ) -> Result<time::OffsetDateTime, BrokerError> {
        let contract = self.stock_contract_resolved(security).await?;
        let first = self
            .client
            .head_timestamp(&contract, series.into(), TradingHours::Regular)
            .await;
        if matches!(&first, Err(e) if is_routing_msg(&e.to_string())) {
            let smart = self.stock_contract_smart(security).await?;
            return Ok(self
                .client
                .head_timestamp(&smart, series.into(), TradingHours::Regular)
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
        let contract = self.stock_contract_resolved(&order.security).await?;
        let mut ib_order = IbOrder::from(order);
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
                    return Ok(OrderTicket {
                        order_id,
                        state: OrderState::from(&s.status),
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
                state: OrderState::from(&s.status),
                filled: s.filled,
            },
            OrderOutcome::TimedOut(s) => FillOutcome::TimedOut {
                state: s.map(|st| OrderState::from(&st.status)),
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

    async fn stock_contract_smart(&self, security: &Security) -> Result<Contract, BrokerError> {
        self.resolve_contract(security, "SMART").await
    }

    async fn resolve_contract(
        &self,
        security: &Security,
        exchange: &str,
    ) -> Result<Contract, BrokerError> {
        if let Some(conid) = security.conid.filter(|c| *c > 0) {
            let query = ContractBuilder::new()
                .contract_id(conid)
                .build()
                .map_err(|e| BrokerError::SecurityNotFound(format!("conid {conid}: {e}")))?;
            let details = self.client.contract_details(&query).fetch().await?;
            let Some(d) = details.first() else {
                return Err(BrokerError::SecurityNotFound(format!("conid {conid}")));
            };
            if d.contract.symbol.0 != security.symbol {
                return Err(BrokerError::Other(format!(
                    "conid {conid} resolved to {} but {} was expected",
                    d.contract.symbol.0, security.symbol
                )));
            }
            return ContractBuilder::new()
                .contract_id(conid)
                .symbol(d.contract.symbol.0.as_str())
                .security_type(
                    d.contract
                        .security_type
                        .clone()
                        .unwrap_or(SecurityType::Stock),
                )
                .exchange(exchange)
                .currency(d.contract.currency.0.as_str())
                .build()
                .map_err(|_| BrokerError::SecurityNotFound(security.symbol.clone()));
        }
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

    async fn fetch_history(
        &self,
        contract: &Contract,
        request: &HistoryRequest,
    ) -> Result<Vec<Bar>, BrokerError> {
        let base = self
            .client
            .historical_data(contract, request.bar_size.into());
        let hours = if request.regular_hours_only {
            TradingHours::Regular
        } else {
            TradingHours::Extended
        };
        let pace_key = format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{}",
            request.security.symbol,
            contract.exchange.0,
            request.bar_size,
            request.span,
            request.series,
            request.regular_hours_only
        );
        let data = match &request.span {
            HistorySpan::Back(span) => {
                self.pace_historical(&pace_key).await;
                base.duration(ib_history_duration(*span))
                    .what_to_show(request.series.into())
                    .trading_hours(hours)
                    .fetch()
                    .await?
            }
            HistorySpan::Window { start, end } => {
                self.pace_historical(&pace_key).await;
                base.between(*start, *end)
                    .what_to_show(request.series.into())
                    .trading_hours(hours)
                    .fetch()
                    .await?
            }
        };
        Ok(data.bars.iter().map(Bar::from).collect())
    }

    async fn pace_historical(&self, key: &str) {
        let wait = {
            let mut pacer = HISTORY_PACING.lock().await;
            history_pace(std::time::Instant::now(), key, &mut pacer)
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }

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
#[path = "ibkr_tests.rs"]
mod tests;
