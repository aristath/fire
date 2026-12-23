#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Security {
    pub symbol: String,
    pub exchange: String,
    pub conid: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Position {
    pub security: Security,
    pub quantity: f64,
    pub average_cost: f64,
    pub market_price: f64,
    pub market_value: f64,
    pub unrealized_pnl: f64,
    pub realized_pnl: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SecurityDetails {
    pub conid: i32,
    pub symbol: String,
    pub isin: String,
    pub cusip: Option<String>,
    pub long_name: String,
    pub security_type: String,
    pub industry: String,
    pub category: String,
    pub subcategory: String,
    pub stock_type: String,
    pub exchange: String,
    pub currency: String,
    pub time_zone_id: String,
    pub size_increment: Option<f64>,
    pub suggested_size_increment: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Account {
    pub net_liquidation: f64,
    pub cash: f64,
    pub buying_power: f64,
    pub currency: String,
    pub settled_cash: Option<f64>,
    pub accrued_cash: Option<f64>,
    pub gross_position_value: Option<f64>,
    pub equity_with_loan: Option<f64>,
    pub available_funds: Option<f64>,
    pub excess_liquidity: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Quote {
    pub security: Security,
    pub price: f64,
    pub bid: Option<f64>,
    pub ask: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FxPair {
    pub base: String,
    pub quote: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SearchHit {
    pub conid: i32,
    pub symbol: String,
    pub name: String,
    pub exchange: String,
    pub currency: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FxRate {
    pub base: String,
    pub quote: String,
    pub rate: f64,
}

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

    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "live" => TradingMode::Live,
            _ => TradingMode::Research,
        }
    }

    pub fn allows_trades(&self) -> bool {
        matches!(self, TradingMode::Live)
    }
}

impl std::fmt::Display for TradingMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PriceSeries {
    Trades,
    Midpoint,
    Bid,
    Ask,
    BidAsk,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HistorySpan {
    Back(time::Duration),
    Window {
        start: time::OffsetDateTime,
        end: time::OffsetDateTime,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRequest {
    pub security: Security,
    pub conid: i32,
    pub currency: String,
    pub bar_size: BarSize,
    pub span: HistorySpan,
    pub series: PriceSeries,
    pub regular_hours_only: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub time: time::OffsetDateTime,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: Option<f64>,
    pub wap: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccountValue {
    pub tag: String,
    pub value: String,
    pub currency: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AccountPnL {
    pub daily: Option<f64>,
    pub unrealized: Option<f64>,
    pub realized: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OrderAction {
    Buy,
    Sell,
    SellShort,
    SellLong,
}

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
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TimeInForce {
    Day,
    GoodTillCanceled,
    ImmediateOrCancel,
    FillOrKill,
    OnOpen,
    GoodTillDate,
    Other(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TradeOrder {
    pub security: Security,
    pub action: OrderAction,
    pub quantity: f64,
    pub kind: OrderKind,
    pub time_in_force: TimeInForce,
    pub outside_regular_hours: bool,
    pub reference: String,
}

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

#[derive(Debug, Clone, PartialEq)]
pub struct OrderTicket {
    pub order_id: i32,
    pub state: OrderState,
    pub filled: f64,
    pub remaining: f64,
    pub average_fill_price: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenOrder {
    pub order_id: i32,
    pub security: Security,
    pub action: OrderAction,
    pub quantity: f64,
    pub kind: OrderKind,
    pub state: OrderState,
    pub filled: f64,
    pub remaining: f64,
    pub average_fill_price: Option<f64>,
    pub time_in_force: TimeInForce,
    pub reference: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletedOrderInfo {
    pub order_id: i32,
    pub security: Security,
    pub action: OrderAction,
    pub quantity: f64,
    pub kind: OrderKind,
    pub state: OrderState,
    pub status_detail: String,
    pub filled: f64,
    pub remaining: f64,
    pub commission_and_fees: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Execution {
    pub order_id: i32,
    pub execution_id: String,
    pub security: Security,
    pub side: OrderAction,
    pub quantity: f64,
    pub price: f64,
    pub time: Option<time::OffsetDateTime>,
    pub time_raw: String,
    pub account: String,
    pub exchange: String,
    pub cumulative_quantity: f64,
    pub average_price: f64,
    pub is_liquidation: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FillOutcome {
    Filled {
        filled: f64,
        average_price: Option<f64>,
    },
    Ended {
        state: OrderState,
        filled: f64,
    },
    TimedOut {
        state: Option<OrderState>,
    },
    Rejected(String),
}

#[derive(Debug)]
pub enum BrokerError {
    BrokerUnavailable(String),
    SecurityNotFound(String),
    NoPrice(String),
    TradingDisabled,
    OrderRejected(String),
    Timeout(String),
    InvalidRequest(String),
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

#[allow(async_fn_in_trait)]
pub trait Broker {
    async fn holdings(&self) -> Result<Vec<Position>, BrokerError>;

    async fn account(&self) -> Result<Account, BrokerError>;

    async fn current_price(&self, security: &Security) -> Result<Quote, BrokerError>;

    async fn delayed_price(&self, security: &Security) -> Result<Quote, BrokerError>;

    async fn security_details(&self) -> Result<Vec<SecurityDetails>, BrokerError>;

    async fn fx_rates(&self, pairs: &[FxPair]) -> Result<Vec<FxRate>, BrokerError>;

    async fn search(&self, pattern: &str) -> Result<Vec<SearchHit>, BrokerError>;

    async fn lookup_security(&self, conid: i32) -> Result<SecurityDetails, BrokerError>;

    async fn contract_details(&self, security: &Security) -> Result<SecurityDetails, BrokerError>;

    async fn account_values(&self) -> Result<Vec<AccountValue>, BrokerError>;

    async fn account_pnl(&self) -> Result<AccountPnL, BrokerError>;

    async fn server_time(&self) -> Result<time::OffsetDateTime, BrokerError>;

    async fn history(&self, request: &HistoryRequest) -> Result<Vec<Bar>, BrokerError>;

    async fn earliest_bar(
        &self,
        security: &Security,
        series: PriceSeries,
    ) -> Result<time::OffsetDateTime, BrokerError>;

    async fn next_order_id(&self) -> Result<i32, BrokerError>;

    async fn place_order(&self, order: &TradeOrder) -> Result<OrderTicket, BrokerError>;

    async fn await_fill(
        &self,
        order_id: i32,
        timeout: std::time::Duration,
    ) -> Result<FillOutcome, BrokerError>;

    async fn cancel_order(&self, order_id: i32) -> Result<(), BrokerError>;

    async fn cancel_all_orders(&self) -> Result<(), BrokerError>;

    async fn open_orders(&self) -> Result<Vec<OpenOrder>, BrokerError>;

    async fn completed_orders(
        &self,
        api_only: bool,
    ) -> Result<Vec<CompletedOrderInfo>, BrokerError>;

    async fn executions(
        &self,
        since: Option<time::OffsetDateTime>,
        last_n_days: i32,
    ) -> Result<Vec<Execution>, BrokerError>;

    async fn market_open(&self, security: &Security) -> Result<bool, BrokerError>;
}

mod ibkr;
pub use ibkr::IbkrBroker;
