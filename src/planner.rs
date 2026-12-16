//! The planner — how incoming money approaches the ideal portfolio.
//!
//! The planner never balances the current portfolio. Existing overweight
//! positions sit until a lifecycle exit frees them; the money that arrives
//! (cash on hand) is what moves the portfolio toward the goal. For each name
//! in the goal, the gap is what it would take for its post-money weight to
//! equal its ideal weight; since buying with cash moves value from cash to
//! positions, the total stays fixed and the gaps sum to exactly the budget.
//!
//! A gap is bought only when the opportunity says the name is buyable now.
//! When nothing is buyable the money waits — and once the patience stretch
//! passes, the biggest unfilled gap is bought anyway so capital never rots.

use rusqlite::{params, Connection};
use std::sync::Arc;
use std::time::Duration;

use crate::scheduler::Job;
use crate::settings;

/// How often the planner looks, as two stored fields: a number and a unit.
/// The job ticks every second and checks the clock itself, so any unit works
/// without restarting fire. A value of 0 means "only at startup".
pub const INTERVAL_VALUE: &str = "planner_interval_value";
pub const INTERVAL_UNIT: &str = "planner_interval_unit";
pub const LAST_RUN: &str = "planner_last_run";

pub const DEFAULT_INTERVAL_VALUE: i64 = 24;
pub const DEFAULT_INTERVAL_UNIT: &str = "hours";

/// The unit multipliers the dropdown offers.
const UNITS: [(&str, i64); 3] = [("seconds", 1), ("minutes", 60), ("hours", 3600)];

/// The configured gap between plans, in seconds; 0 means never on its own.
pub fn interval_secs(conn: &Connection) -> i64 {
    let value = settings::get(conn, INTERVAL_VALUE)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| (0..=360).contains(v))
        .unwrap_or(DEFAULT_INTERVAL_VALUE);
    let unit =
        settings::get(conn, INTERVAL_UNIT).unwrap_or_else(|| DEFAULT_INTERVAL_UNIT.to_string());
    let multiplier = UNITS
        .iter()
        .find(|(name, _)| *name == unit)
        .map(|(_, m)| *m)
        .unwrap_or(DEFAULT_INTERVAL_UNIT_MULT);
    value * multiplier
}

const DEFAULT_INTERVAL_UNIT_MULT: i64 = 3600;

/// Whether a plan is due: never planned, or the gap has passed. With a zero
/// interval only the startup run happens, because the first run stamps the
/// clock and nothing is due after it.
pub fn due(conn: &Connection, now: i64) -> bool {
    let last = settings::get(conn, LAST_RUN).and_then(|v| v.parse::<i64>().ok());
    let last = match last {
        Some(t) => t,
        None => return true,
    };
    let interval = interval_secs(conn);
    interval > 0 && now - last >= interval
}

/// The `planner_plan` schema: the current plan, one row per recommended buy.
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS planner_plan (
    conid       INTEGER PRIMARY KEY,
    amount_eur  REAL    NOT NULL,
    fallback    INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    quantity    REAL
);
CREATE TABLE IF NOT EXISTS planner_sells (
    conid       INTEGER PRIMARY KEY,
    quantity    REAL    NOT NULL,
    reason      TEXT    NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS position_state (
    conid            INTEGER PRIMARY KEY,
    scaleout_stage   INTEGER NOT NULL DEFAULT 0,
    last_entry_ts    INTEGER,
    last_entry_price REAL
);",
    )?;
    // Databases written before the quantity column existed get it once.
    if let Err(e) = conn.execute_batch("ALTER TABLE planner_plan ADD COLUMN quantity REAL") {
        if !e.to_string().contains("duplicate column name") {
            return Err(e);
        }
    }
    Ok(())
}

/// Months of deposits the plan projects into its target, Sentinel's horizon.
pub const HORIZON_MONTHS: f64 = 12.0;
/// Days with no eligible buy after which the biggest gap is bought anyway.
pub const FALLBACK_DAYS: &str = "planner_fallback_days";
/// When the stuck stretch began, in unix seconds; cleared when a buy clears.
pub const STUCK_SINCE: &str = "planner_stuck_since";

/// The share of the timing score that comes from the deterministic contrarian
/// signal (the rest comes from the agent-judged opportunity). 0.5 is an equal
/// mix; 0 is opportunity only; 1 is contrarian only. Sentinel's priority blend
/// used a contrarian weight of 25%.
pub const TIMING_CONTRARIAN_WEIGHT: &str = "planner_timing_contrarian_weight";
pub const DEFAULT_TIMING_CONTRARIAN_WEIGHT: f64 = 0.5;

/// Days without progress after entry at which a holding is sold anyway
/// (Sentinel's time-stop rotation). Default 90.
pub const TIME_STOP_DAYS: &str = "planner_time_stop_days";
pub const DEFAULT_TIME_STOP_DAYS: i64 = 90;

/// One name the planner knows about: what it is worth now, what the goal
/// wants it to be, and the two timing scores — the agent-judged opportunity
/// and the deterministic contrarian signal.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanEntry {
    pub conid: i32,
    pub current_value_eur: f64,
    pub ideal_weight: f64,
    pub opportunity: Option<f64>,
    /// The deterministic contrarian opp_score, when history was synced.
    pub contrarian: Option<f64>,
    /// The name's price in the display currency, when fire knows one.
    pub price_eur: Option<f64>,
    /// The exchange's hard order-size increment: quantities are multiples of
    /// it, whatever the ladder picks.
    pub hard_increment: f64,
}

/// The timing score that orders buys: the opportunity and contrarian scores
/// blended by the configured weight. When only one is known it stands alone;
/// when neither is, the score is -1 so the name sorts after every real one.
pub fn effective_timing(
    opportunity: Option<f64>,
    contrarian: Option<f64>,
    contrarian_weight: f64,
) -> f64 {
    let w = contrarian_weight.clamp(0.0, 1.0);
    match (opportunity, contrarian) {
        (Some(o), Some(c)) => (1.0 - w) * o + w * c,
        (Some(o), None) => o,
        (None, Some(c)) => c,
        (None, None) => -1.0,
    }
}

/// One recommended buy: how much of the budget it takes.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlanBuy {
    pub conid: i32,
    pub amount_eur: f64,
    /// Whole-step share count, when the price is known; the amount then
    /// rounds down to it.
    pub quantity: Option<f64>,
    /// True when bought only because the patience stretch passed.
    pub fallback: bool,
}

/// Everything the plan needs, gathered before any math.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanInput {
    /// Positions plus cash, in the display currency.
    pub total_eur: f64,
    /// Cash on hand, in the display currency.
    pub cash_eur: f64,
    /// The cash hold in euros, whatever mode the goal states it in.
    pub cash_hold_eur: f64,
    /// Buys smaller than this are not placed: IBKR's per-order commission
    /// floor makes micro-orders pure fee.
    pub min_trade_eur: f64,
    /// Deposits the incoming months are expected to bring. These project the
    /// *target* only (Sentinel's planning total) — the budget never includes
    /// them; a trade must fit in the cash on hand.
    pub projected_deposits_eur: f64,
    /// Whether the patience stretch has passed with nothing eligible.
    pub fallback_due: bool,
    /// The contrarian share of the timing blend (0..1).
    pub timing_contrarian_weight: f64,
    pub entries: Vec<PlanEntry>,
}

/// The buys for this cycle, in execution order.
///
/// Ported from Sentinel, which keeps the two roles separate: the *target* is
/// the projection — each name's ideal weight times the portfolio as it will
/// be after twelve months of deposits, minus what it carries now — but the
/// *budget* is actual cash only: cash on hand minus the goal's cash hold
/// (Sentinel's `apply_cash_constraint`: available = current_cash + net sell
/// proceeds − reserve). Future deposits steer the target, never the spend.
///
/// Each loop the biggest squared-error improvement wins: among the names
/// whose gap the money can cover at least to the minimum trade, the
/// increment that closes the most of its gap squared wins and is taken;
/// the loop repeats until nothing fits. Timing never gates a buy —
/// the conviction gate lives in the weights — the blended
/// opportunity × contrarian score only orders the ties the improvement
/// leaves, which the sort before the loop keeps as the plan's reading order.
pub fn plan_buys(input: &PlanInput) -> Vec<PlanBuy> {
    let terminal = input.total_eur + input.projected_deposits_eur;
    // Sentinel's cash constraint: the budget is actual cash minus the hold.
    // The deposit projection above sizes the target, not the spend.
    let budget = (input.cash_eur - input.cash_hold_eur).max(0.0);
    if budget <= 0.0 || terminal <= 0.0 {
        return Vec::new();
    }
    let mut gaps: Vec<(i32, f64, f64)> = input
        .entries
        .iter()
        .filter(|e| e.ideal_weight > 0.0)
        .filter_map(|e| {
            let gap = e.ideal_weight * terminal - e.current_value_eur;
            (gap > 0.0).then(|| {
                (
                    e.conid,
                    gap,
                    effective_timing(e.opportunity, e.contrarian, input.timing_contrarian_weight),
                )
            })
        })
        .collect();
    if gaps.is_empty() {
        return Vec::new();
    }
    // Timing score, then gap size: the reading order the improvement loop
    // breaks ties in.
    gaps.sort_by(|a, b| {
        b.2.partial_cmp(&a.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut bought: std::collections::HashMap<i32, f64> = std::collections::HashMap::new();
    let mut buys = Vec::new();
    let mut remaining = budget;
    loop {
        let mut best: Option<(f64, i32, f64)> = None;
        for (conid, gap0, _) in &gaps {
            let gap = *gap0 - bought.get(conid).copied().unwrap_or(0.0);
            if gap <= 0.0 {
                continue;
            }
            let wanted = gap.min(remaining);
            if wanted < input.min_trade_eur {
                // Under the commission floor's worth of trade: let it wait.
                continue;
            }
            let entry = match input.entries.iter().find(|e| e.conid == *conid) {
                Some(e) => e,
                None => continue,
            };
            let (amount, _) = sized(entry, wanted);
            if amount <= 0.0 || amount > remaining {
                // Not even one step fits; another gap takes the money.
                continue;
            }
            let improvement = gap * gap - (gap - amount) * (gap - amount);
            if improvement > 1e-9 && best.is_none_or(|(b, _, _)| improvement > b) {
                best = Some((improvement, *conid, amount));
            }
        }
        let Some((_, conid, amount)) = best else {
            break;
        };
        let entry = input.entries.iter().find(|e| e.conid == conid).unwrap();
        let (_, quantity) = sized(entry, amount);
        *bought.entry(conid).or_insert(0.0) += amount;
        remaining -= amount;
        buys.push(PlanBuy {
            conid,
            amount_eur: amount,
            quantity,
            fallback: false,
        });
    }
    if buys.is_empty() && input.fallback_due {
        // The patience stretch passed: the biggest gap, in one shot.
        if let Some((conid, gap, _)) = gaps.first() {
            if let Some(entry) = input.entries.iter().find(|e| e.conid == *conid) {
                // Patience outranks the fee floor: idle cash after the
                // stretch deploys even under the minimum.
                {
                    let (amount, quantity) = sized(entry, (*gap).min(budget));
                    if amount > 0.0 {
                        buys.push(PlanBuy {
                            conid: *conid,
                            amount_eur: amount,
                            quantity,
                            fallback: true,
                        });
                    }
                }
            }
        }
    }
    buys
}

/// The rungs of the quantity ladder, coarsest first: the money snaps to the
/// largest rung it covers at least once, so 0.6269 affordable shares become
/// 0.5 and 3.7 become 3 — never the raw fourth decimal of a division.
const RUNGS: [f64; 10] = [
    1.0, 0.5, 0.25, 0.1, 0.05, 0.01, 0.005, 0.001, 0.0005, 0.0001,
];

/// Round an amount down to a sane quantity at the name's price: the largest
/// ladder rung the money covers at least once, floored into whole rungs and
/// then into whole hard increments. With no known price the amount stands
/// as-is and the quantity stays unknown.
fn sized(entry: &PlanEntry, amount: f64) -> (f64, Option<f64>) {
    let Some(price) = entry.price_eur.filter(|p| *p > 0.0) else {
        return (amount, None);
    };
    let purchasable = amount / price;
    let Some(rung) = RUNGS.iter().copied().find(|step| purchasable >= *step) else {
        // Not even the finest rung is affordable.
        return (0.0, Some(0.0));
    };
    let mut qty = (purchasable / rung).floor() * rung;
    if entry.hard_increment > 0.0 {
        qty = (qty / entry.hard_increment).floor() * entry.hard_increment;
    }
    if qty <= 0.0 {
        (0.0, Some(qty))
    } else {
        (qty * price, Some(qty))
    }
}

// ---------------------------------------------------------------------------
// The exit lifecycle — Sentinel's forced-opportunity exits, ported
// ---------------------------------------------------------------------------

/// Per-position lifecycle state the exits read and the executor advances:
/// how many scale-out tranches have fired, and the last entry's moment/price.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionState {
    pub conid: i32,
    pub scaleout_stage: i64,
    pub last_entry_ts: Option<i64>,
    pub last_entry_price: Option<f64>,
}

/// Why a sell is recommended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SellReason {
    /// +10% from entry, first scale-out tranche (30% of the holding).
    Scaleout10,
    /// +18% from entry, second tranche.
    Scaleout18,
    /// Gained since entry but short momentum rolled under the longer one —
    /// exit the rest.
    MomentumRollover,
    /// Held past the time-stop with no progress — sell the rest.
    TimeStop,
}

impl SellReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            SellReason::Scaleout10 => "scaleout_10",
            SellReason::Scaleout18 => "scaleout_18",
            SellReason::MomentumRollover => "exit_momentum",
            SellReason::TimeStop => "time_stop_rotation",
        }
    }

    /// Parse a stored reason; unknown text is not a reason — refuse it.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "scaleout_10" => Some(SellReason::Scaleout10),
            "scaleout_18" => Some(SellReason::Scaleout18),
            "exit_momentum" => Some(SellReason::MomentumRollover),
            "time_stop_rotation" => Some(SellReason::TimeStop),
            _ => None,
        }
    }
}

/// One recommended sell.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlanSell {
    pub conid: i32,
    pub quantity: f64,
    pub reason: SellReason,
}

/// Everything the exit rules need to know about one holding.
#[derive(Debug, Clone)]
pub struct ExitEntry {
    pub conid: i32,
    /// Current holding, in units.
    pub quantity: f64,
    /// Average cost per unit, in the listing currency.
    pub average_cost: f64,
    /// Current price per unit, in the listing currency (gain needs no FX).
    pub price: f64,
    /// The exchange's hard order-size increment (the lot), when known.
    pub hard_increment: f64,
    /// The deterministic signal, when history was synced — the momentum
    /// rollover rule reads it.
    pub signal: Option<crate::contrarian::ContrarianSignal>,
    pub state: PositionState,
    /// Unix seconds now, for the time-stop age.
    pub now: i64,
    pub time_stop_days: i64,
}

/// The forced-opportunity exits, ported from Sentinel's
/// `get_forced_opportunity_exit`: first match wins, in this order — scale-out
/// T1 (+10%), scale-out T2 (+18%), momentum rollover after a recovery, time-stop.
/// Scale-outs sell 30% of the holding (floored to whole lots, at least one
/// lot); rollover and time-stop sell everything (floored to whole lots).
pub fn plan_sells(entries: &[ExitEntry]) -> Vec<PlanSell> {
    let mut out = Vec::new();
    for e in entries {
        if e.quantity <= 0.0 {
            continue;
        }
        let entry_price = [e.average_cost, e.state.last_entry_price.unwrap_or(0.0), e.price]
            .into_iter()
            .find(|p| *p > 0.0)
            .unwrap_or(0.0);
        if entry_price <= 0.0 || e.price <= 0.0 {
            continue;
        }
        let gain = e.price / entry_price - 1.0;
        let lot = if e.hard_increment > 0.0 { e.hard_increment } else { 1.0 };
        let tranche = |q: f64| ((q * 0.30 / lot).floor() * lot).max(lot);
        let all = |q: f64| (q / lot).floor() * lot;
        let stage = e.state.scaleout_stage;

        if stage < 1 && gain >= 0.10 {
            let q = tranche(e.quantity);
            if q > 0.0 {
                out.push(PlanSell { conid: e.conid, quantity: q, reason: SellReason::Scaleout10 });
            }
            continue;
        }
        if stage < 2 && gain >= 0.18 {
            let q = tranche(e.quantity);
            if q > 0.0 {
                out.push(PlanSell { conid: e.conid, quantity: q, reason: SellReason::Scaleout18 });
            }
            continue;
        }
        if let Some(sig) = &e.signal {
            if stage >= 1 && gain > 0.0 && sig.mom20 < sig.mom60 {
                let q = all(e.quantity);
                if q > 0.0 {
                    out.push(PlanSell { conid: e.conid, quantity: q, reason: SellReason::MomentumRollover });
                }
                continue;
            }
        }
        if let Some(ts) = e.state.last_entry_ts {
            if (e.now - ts) / 86_400 >= e.time_stop_days && gain < 0.10 {
                let q = all(e.quantity);
                if q > 0.0 {
                    out.push(PlanSell { conid: e.conid, quantity: q, reason: SellReason::TimeStop });
                }
            }
        }
    }
    out
}

/// One stored plan row, for the UI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredPlanBuy {
    pub conid: i32,
    pub symbol: String,
    pub amount_eur: f64,
    /// Whole-step share count, when the price was known at plan time.
    pub quantity: Option<f64>,
    pub fallback: bool,
    pub updated_at: i64,
}

/// The stored plan, joined to symbols. A plain read — no schema creation.
pub fn load_plan(conn: &Connection) -> rusqlite::Result<Vec<StoredPlanBuy>> {
    let mut stmt = conn.prepare(
        "SELECT p.conid, s.symbol, p.amount_eur, p.fallback, p.updated_at, p.quantity
         FROM planner_plan p JOIN securities s ON s.conid = p.conid
         ORDER BY p.amount_eur DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredPlanBuy {
            conid: row.get(0)?,
            symbol: row.get(1)?,
            amount_eur: row.get(2)?,
            fallback: row.get::<_, i64>(3)? != 0,
            updated_at: row.get(4)?,
            quantity: row.get(5)?,
        })
    })?;
    rows.collect()
}

/// One stored sell row, for the UI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredPlanSell {
    pub conid: i32,
    pub symbol: String,
    pub quantity: f64,
    pub reason: SellReason,
    pub updated_at: i64,
}

/// The stored sells, joined to symbols. A plain read — no schema creation.
pub fn load_sells(conn: &Connection) -> rusqlite::Result<Vec<StoredPlanSell>> {
    let mut stmt = conn.prepare(
        "SELECT p.conid, s.symbol, p.quantity, p.reason, p.updated_at
         FROM planner_sells p JOIN securities s ON s.conid = p.conid
         ORDER BY p.quantity DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        let reason: String = row.get(3)?;
        let reason = SellReason::parse(&reason).ok_or_else(|| {
            rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                format!("unknown sell reason {reason:?}").into(),
            )
        })?;
        Ok(StoredPlanSell {
            conid: row.get(0)?,
            symbol: row.get(1)?,
            quantity: row.get(2)?,
            reason,
            updated_at: row.get(4)?,
        })
    })?;
    rows.collect()
}

/// Every stored position state.
pub fn load_position_states(conn: &Connection) -> rusqlite::Result<Vec<PositionState>> {
    let mut stmt =
        conn.prepare("SELECT conid, scaleout_stage, last_entry_ts, last_entry_price FROM position_state")?;
    let rows = stmt.query_map([], |row| {
        Ok(PositionState {
            conid: row.get(0)?,
            scaleout_stage: row.get(1)?,
            last_entry_ts: row.get(2)?,
            last_entry_price: row.get(3)?,
        })
    })?;
    rows.collect()
}

/// Upsert one position's lifecycle state (the executor advances it when a
/// trade fills).
pub fn upsert_position_state(conn: &Connection, state: &PositionState) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO position_state (conid, scaleout_stage, last_entry_ts, last_entry_price)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(conid) DO UPDATE SET
            scaleout_stage=excluded.scaleout_stage,
            last_entry_ts=excluded.last_entry_ts,
            last_entry_price=excluded.last_entry_price",
        params![
            state.conid,
            state.scaleout_stage,
            state.last_entry_ts,
            state.last_entry_price
        ],
    )?;
    Ok(())
}

/// The planner job: gather from the database, compute, store. No broker call
/// at all — the picture comes from the sync job's tables.
pub fn plan_job(db_path: String) -> Job {
    Job {
        name: "planner_plan",
        interval: Duration::from_secs(1),
        requires: vec![],
        timeout: None,
        body: Arc::new(move || {
            let db_path = db_path.clone();
            Box::pin(async move {
                let mut conn = Connection::open(&db_path)?;
                ensure_schema(&conn)?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                // The ticker wakes every second; the configured clock decides.
                if !due(&conn, now) {
                    return Ok(());
                }

                let rates = crate::fx::load_rates(&conn)?;
                let account = crate::sync::load_account(&conn)?;
                let account = match account {
                    Some(a) => a,
                    None => {
                        println!("planner_plan: no account snapshot yet, waiting");
                        return Ok(());
                    }
                };
                let cash = crate::fx::to_eur(account.cash, &account.currency, &rates);
                let cash_eur = match cash {
                    Some(c) => c,
                    None => {
                        println!("planner_plan: no rate for account currency, waiting");
                        return Ok(());
                    }
                };

                let positions = crate::sync::load_positions(&conn)?;
                let convictions = crate::convictions::load_convictions(&conn)?;
                let sec_by_conid: std::collections::HashMap<i32, crate::broker::SecurityDetails> =
                    crate::securities::load_all(&conn)?
                        .into_iter()
                        .map(|d| (d.conid, d))
                        .collect();
                let opportunities: std::collections::HashMap<i32, f64> =
                    crate::opportunities::load_opportunities(&conn)?
                        .into_iter()
                        .map(|o| (o.conid, o.score))
                        .collect();
                let contrarian: std::collections::HashMap<i32, f64> =
                    crate::history::load_all_signals(&conn)?
                        .into_iter()
                        .map(|s| (s.conid, s.bundle.opp_score))
                        .collect();
                let signals: std::collections::HashMap<i32, crate::contrarian::ContrarianSignal> =
                    crate::history::load_all_signals(&conn)?
                        .into_iter()
                        .map(|s| (s.conid, s.bundle))
                        .collect();
                let states: std::collections::HashMap<i32, PositionState> =
                    load_position_states(&conn)?.into_iter().map(|s| (s.conid, s)).collect();
                let mut entries = Vec::new();
                let mut exit_entries = Vec::new();
                let mut total = 0.0;
                for p in &positions {
                    let value = match crate::fx::to_eur(p.market_value, &p.currency, &rates) {
                        Some(v) => v,
                        None => continue,
                    };
                    total += value;
                    let weight = convictions
                        .iter()
                        .find(|c| c.conid == p.conid)
                        .and_then(|c| c.ideal_weight)
                        .unwrap_or(0.0);
                    let hard_increment = sec_by_conid
                        .get(&p.conid)
                        .and_then(|d| d.size_increment)
                        .unwrap_or(0.0001);
                    entries.push(PlanEntry {
                        conid: p.conid,
                        current_value_eur: value,
                        ideal_weight: weight,
                        opportunity: opportunities.get(&p.conid).copied(),
                        contrarian: contrarian.get(&p.conid).copied(),
                        price_eur: crate::fx::to_eur(p.market_price, &p.currency, &rates),
                        hard_increment,
                    });
                    exit_entries.push(ExitEntry {
                        conid: p.conid,
                        quantity: p.quantity,
                        average_cost: p.average_cost,
                        price: p.market_price,
                        hard_increment,
                        signal: signals.get(&p.conid).cloned(),
                        state: states
                            .get(&p.conid)
                            .cloned()
                            .unwrap_or(PositionState {
                                conid: p.conid,
                                scaleout_stage: 0,
                                last_entry_ts: None,
                                last_entry_price: None,
                            }),
                        now,
                        time_stop_days: settings::get(&conn, TIME_STOP_DAYS)
                            .and_then(|v| v.parse::<i64>().ok())
                            .unwrap_or(DEFAULT_TIME_STOP_DAYS),
                    });
                }
                total += cash_eur;

                let params = crate::ideal::params_from(&conn);
                let total_so_far = crate::ideal::portfolio_total(&conn)?;
                let cash_hold = params.hold_eur(total_so_far);
                let fallback_days = settings::get(&conn, FALLBACK_DAYS)
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(30);

                // The patience clock: starts when a cycle finds nothing
                // eligible, clears the moment one does.
                let stuck = settings::get(&conn, STUCK_SINCE).and_then(|v| v.parse::<i64>().ok());
                let input = PlanInput {
                    total_eur: total,
                    cash_eur,
                    min_trade_eur: crate::settings::get(&conn, crate::settings::PLANNER_MIN_TRADE)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(crate::settings::DEFAULT_MIN_TRADE),
                    projected_deposits_eur: crate::settings::get(&conn, crate::settings::MONTHLY_DEPOSIT_EUR)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(crate::fire::DEFAULT_MONTHLY_DEPOSIT_EUR)
                        * HORIZON_MONTHS,
                    cash_hold_eur: cash_hold,
                    fallback_due: stuck
                        .map(|t| now - t >= fallback_days * 86400)
                        .unwrap_or(false),
                    timing_contrarian_weight: settings::get(&conn, TIMING_CONTRARIAN_WEIGHT)
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(DEFAULT_TIMING_CONTRARIAN_WEIGHT),
                    entries: entries.clone(),
                };
                let buys = plan_buys(&input);
                let sells = plan_sells(&exit_entries);
                let has_eligible = buys.iter().any(|b| !b.fallback);
                // The clock only means something when there was money to
                // deploy and nothing was eligible; with no budget there is
                // nothing to wait for, so the clock neither starts nor stops.
                let budget = (cash_eur - cash_hold).max(0.0);
                if budget > 0.0 {
                    if has_eligible {
                        if stuck.is_some() {
                            let _ = settings::set(&mut conn, STUCK_SINCE, "");
                        }
                    } else if stuck.is_none() {
                        settings::set(&mut conn, STUCK_SINCE, &now.to_string())?;
                    }
                }

                let tx = conn.transaction()?;
                tx.execute("DELETE FROM planner_plan", [])?;
                for buy in &buys {
                    tx.execute(
                        "INSERT INTO planner_plan (conid, amount_eur, fallback, updated_at, quantity)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![buy.conid, buy.amount_eur, buy.fallback as i64, now, buy.quantity],
                    )?;
                }
                tx.execute("DELETE FROM planner_sells", [])?;
                for sell in &sells {
                    tx.execute(
                        "INSERT INTO planner_sells (conid, quantity, reason, updated_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![sell.conid, sell.quantity, sell.reason.as_str(), now],
                    )?;
                }
                tx.commit()?;
                settings::set(&mut conn, LAST_RUN, &now.to_string())?;
                println!(
                    "planner_plan: {} buys, {} sells for {cash_eur:.2} EUR cash",
                    buys.len(),
                    sells.len()
                );
                Ok(())
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(conid: i32, value: f64, weight: f64, opp: Option<f64>) -> PlanEntry {
        PlanEntry {
            conid,
            current_value_eur: value,
            ideal_weight: weight,
            opportunity: opp,
            contrarian: None,
            price_eur: None,
            hard_increment: 0.0001,
        }
    }

    fn input(entries: Vec<PlanEntry>, cash: f64) -> PlanInput {
        PlanInput {
            total_eur: 10_000.0,
            cash_eur: cash,
            cash_hold_eur: 0.0,
            min_trade_eur: 0.0,
            projected_deposits_eur: 0.0,
            fallback_due: false,
            timing_contrarian_weight: DEFAULT_TIMING_CONTRARIAN_WEIGHT,
            entries,
        }
    }

    #[test]
    fn fills_the_biggest_eligible_gap_first_and_stops_at_budget() {
        // Gaps: name 1 wants 3000 more, name 2 wants 1000 more; 2000 of cash.
        // Equal opportunity, so the gap size decides: name 1 takes all of it.
        let entries = vec![
            entry(1, 0.0, 0.30, Some(0.6)),
            entry(2, 9_000.0, 1.0, Some(0.6)),
        ];
        let input = input(entries, 2_000.0);
        let buys = plan_buys(&input);
        assert_eq!(buys.len(), 1);
        assert_eq!(buys[0].conid, 1);
        assert_eq!(buys[0].amount_eur, 2_000.0);
    }

    /// Sentinel's cash constraint: the deposit projection sizes the target
    /// but never the budget — a trade must fit in the cash on hand.
    #[test]
    fn budget_is_cash_only_never_the_projection() {
        // 460 EUR cash, but a 12k projection: the plan may only spend 460.
        let mut plan = input(vec![entry(1, 0.0, 0.5, Some(0.9))], 460.0);
        plan.projected_deposits_eur = 12_000.0;
        let buys = plan_buys(&plan);
        let spent: f64 = buys.iter().map(|b| b.amount_eur).sum();
        assert!(spent > 0.0 && spent <= 460.0 + 1e-9, "spent {spent} exceeds cash");
        // no cash at all: no buys, projection notwithstanding
        let mut plan = input(vec![entry(1, 0.0, 0.5, Some(0.9))], 0.0);
        plan.projected_deposits_eur = 12_000.0;
        assert!(plan_buys(&plan).is_empty());
    }

    #[test]
    fn conviction_gates_and_opportunity_never_does() {
        // A name with no conviction weight is not in the goal at all.
        let no_conviction = vec![entry(1, 8_000.0, 0.0, Some(0.9))];
        assert!(plan_buys(&input(no_conviction, 1_000.0)).is_empty());
        // A low opportunity score no longer bars the buy.
        let low_opp = vec![entry(1, 8_000.0, 0.90, Some(0.30))];
        let buys = plan_buys(&input(low_opp, 1_000.0));
        assert_eq!(buys.len(), 1);
        assert!(!buys[0].fallback);
    }

    #[test]
    fn patience_fallback_deploys_when_the_fee_floor_holds_the_money() {
        let entries = vec![entry(1, 8_000.0, 0.90, Some(0.30))];
        let mut input = input(entries, 1_000.0);
        input.min_trade_eur = 1_500.0;
        assert!(plan_buys(&input).is_empty());
        input.fallback_due = true;
        let buys = plan_buys(&input);
        assert_eq!(buys.len(), 1);
        assert!(buys[0].fallback);
        assert_eq!(buys[0].amount_eur, 1_000.0);
    }

    #[test]
    fn the_bigger_squared_gap_wins_and_opportunity_orders_ties() {
        let entries = vec![
            entry(1, 8_000.0, 0.95, Some(0.6)), // gap 1500
            entry(2, 9_000.0, 1.0, Some(0.8)),  // gap 1000
        ];
        let plan_input = input(entries, 1_200.0);
        let buys = plan_buys(&plan_input);
        // Improvement closes squared error: the 1500 gap beats the 1000 gap,
        // and it takes the whole budget.
        assert_eq!(buys[0].conid, 1);
        assert_eq!(buys[0].amount_eur, 1_200.0);
        assert_eq!(buys.len(), 1);

        // Equal gaps: the stronger opportunity is read first.
        let ties = vec![
            entry(1, 8_000.0, 0.90, Some(0.6)),
            entry(2, 8_000.0, 0.90, Some(0.8)),
        ];
        let tie_input = input(ties, 1_000.0);
        let buys = plan_buys(&tie_input);
        assert_eq!(buys[0].conid, 2);
    }

    #[test]
    fn cash_target_holds_back_its_share() {
        let entries = vec![entry(1, 9_000.0, 0.90, Some(0.9))];
        let mut input = input(entries, 1_000.0);
        input.cash_hold_eur = 2_000.0; // 2000 of the 10000 must stay cash
        assert!(plan_buys(&input).is_empty());
    }

    #[test]
    fn no_goal_no_plan() {
        let entries = vec![entry(1, 10_000.0, 0.0, Some(0.9))];
        assert!(plan_buys(&input(entries, 1_000.0)).is_empty());
    }
}

#[cfg(test)]
mod step_tests {
    use super::*;

    fn entry(conid: i32, value: f64, weight: f64, opp: Option<f64>) -> PlanEntry {
        PlanEntry {
            conid,
            current_value_eur: value,
            ideal_weight: weight,
            opportunity: opp,
            contrarian: None,
            price_eur: None,
            hard_increment: 0.0001,
        }
    }

    fn input(entries: Vec<PlanEntry>, cash: f64) -> PlanInput {
        PlanInput {
            total_eur: 10_000.0,
            cash_eur: cash,
            cash_hold_eur: 0.0,
            min_trade_eur: 0.0,
            projected_deposits_eur: 0.0,
            fallback_due: false,
            timing_contrarian_weight: DEFAULT_TIMING_CONTRARIAN_WEIGHT,
            entries,
        }
    }

    #[test]
    fn quantity_rounds_down_to_whole_steps() {
        let mut e = entry(1, 8_000.0, 0.95, Some(0.9));
        e.price_eur = Some(100.0);
        e.hard_increment = 0.0001;
        // Gap 1500 at price 100 is 15 shares — exactly whole 0.25 steps.
        let input = PlanInput {
            total_eur: 10_000.0,
            cash_eur: 2_000.0,
            cash_hold_eur: 0.0,
            min_trade_eur: 0.0,
            projected_deposits_eur: 0.0,
            timing_contrarian_weight: DEFAULT_TIMING_CONTRARIAN_WEIGHT,
            fallback_due: false,
            entries: vec![e],
        };
        let buys = plan_buys(&input);
        assert_eq!(buys[0].quantity, Some(15.0));
        assert_eq!(buys[0].amount_eur, 1_500.0);
    }

    #[test]
    fn buys_under_the_minimum_trade_value_are_not_placed() {
        // The commission floor makes micro-orders pure fee: a 30 EUR gap
        // waits for the money while a 400 EUR gap is placed.
        let mut small = entry(1, 9_500.0, 1.0, Some(0.9));
        small.price_eur = Some(100.0);
        let mut big = entry(2, 5_000.0, 0.9, Some(0.9));
        big.price_eur = Some(100.0);
        let input = PlanInput {
            total_eur: 15_000.0,
            cash_eur: 500.0,
            cash_hold_eur: 0.0,
            min_trade_eur: 300.0,
            projected_deposits_eur: 0.0,
            timing_contrarian_weight: DEFAULT_TIMING_CONTRARIAN_WEIGHT,
            fallback_due: false,
            entries: vec![small, big],
        };
        let buys = plan_buys(&input);
        assert_eq!(buys.len(), 1, "{buys:?}");
        assert_eq!(buys[0].conid, 2);
    }

    #[test]
    fn a_sub_share_amount_snaps_to_the_largest_covered_rung() {
        // 510.45 EUR at 814.20 buys 0.6269 shares raw; the largest rung the
        // money covers once is 0.5, so that is what gets bought.
        let mut e = entry(1, 9_000.0, 1.0, Some(0.9));
        e.price_eur = Some(814.2);
        let input = input(vec![e], 510.45);
        let buys = plan_buys(&input);
        assert_eq!(buys[0].quantity, Some(0.5));
        assert!(
            (buys[0].amount_eur - 407.10).abs() < 0.01,
            "{}",
            buys[0].amount_eur
        );
    }

    #[test]
    fn a_board_lot_skips_what_it_cannot_buy() {
        let mut e = entry(1, 9_900.0, 1.0, Some(0.9));
        e.price_eur = Some(50.0);
        e.hard_increment = 200.0;
        // Gap 100 EUR is less than one 200-share lot; the money waits.
        let input = input(vec![e], 500.0);
        assert!(plan_buys(&input).is_empty());
    }

    // -- the timing mix -----------------------------------------------------

    #[test]
    fn effective_timing_blends_and_falls_back() {
        // equal mix
        assert!((effective_timing(Some(0.8), Some(0.4), 0.5) - 0.6).abs() < 1e-12);
        // weight extremes pick one side
        assert!((effective_timing(Some(0.8), Some(0.4), 0.0) - 0.8).abs() < 1e-12);
        assert!((effective_timing(Some(0.8), Some(0.4), 1.0) - 0.4).abs() < 1e-12);
        // weight is clamped into 0..1
        assert!((effective_timing(Some(0.8), Some(0.4), 7.0) - 0.4).abs() < 1e-12);
        // one missing: the other stands alone
        assert!((effective_timing(Some(0.8), None, 0.5) - 0.8).abs() < 1e-12);
        assert!((effective_timing(None, Some(0.4), 0.5) - 0.4).abs() < 1e-12);
        // neither: sorts after every real score
        assert_eq!(effective_timing(None, None, 0.5), -1.0);
    }

    #[test]
    fn contrarian_can_outrank_opportunity_in_the_mix() {
        // Same opportunity, same gap: with weight 1.0 the contrarian score decides.
        let mut a = entry(1, 0.0, 0.30, Some(0.9));
        a.contrarian = Some(0.2);
        let mut b = entry(2, 0.0, 0.30, Some(0.9));
        b.contrarian = Some(0.9);
        let mut input = input(vec![a, b], 10_000.0);
        input.timing_contrarian_weight = 1.0;
        let buys = plan_buys(&input);
        assert_eq!(buys[0].conid, 2, "higher contrarian score buys first at weight 1");
        // and with weight 0 the blend is pure opportunity: tie, gap decides —
        // both gaps equal, so the first in reading order wins either way.
        input.timing_contrarian_weight = 0.0;
        let buys = plan_buys(&input);
        assert_eq!(buys.len(), 2);
    }

    // -- the exit lifecycle ---------------------------------------------------

    fn exit_entry(
        conid: i32,
        quantity: f64,
        avg_cost: f64,
        price: f64,
        stage: i64,
        last_entry_ts: Option<i64>,
        signal: Option<crate::contrarian::ContrarianSignal>,
    ) -> ExitEntry {
        ExitEntry {
            conid,
            quantity,
            average_cost: avg_cost,
            price,
            hard_increment: 1.0,
            signal,
            state: PositionState {
                conid,
                scaleout_stage: stage,
                last_entry_ts,
                last_entry_price: None,
            },
            now: 1_800_000_000,
            time_stop_days: 90,
        }
    }

    fn signal_with_mom(mom20: f64, mom60: f64) -> crate::contrarian::ContrarianSignal {
        let mut s = crate::contrarian::neutral_signal();
        s.mom20 = mom20;
        s.mom60 = mom60;
        s
    }

    /// +10% at stage 0 sells one 30% tranche, floored to whole lots, min one lot.
    #[test]
    fn scaleout_t1_sells_thirty_percent_in_lots() {
        let e = exit_entry(1, 10.0, 100.0, 110.0, 0, None, None);
        let sells = plan_sells(&[e]);
        assert_eq!(sells.len(), 1);
        assert_eq!(sells[0].reason, SellReason::Scaleout10);
        assert!((sells[0].quantity - 3.0).abs() < 1e-9);
    }

    /// With a 200-share board lot, a 1000-share holding at +10% sells
    /// max(200, floor(300/200)*200) = 200... floor(300/200)=1 -> 200.
    #[test]
    fn scaleout_respects_the_board_lot() {
        let mut e = exit_entry(1, 1000.0, 100.0, 112.0, 0, None, None);
        e.hard_increment = 200.0;
        let sells = plan_sells(&[e]);
        assert_eq!(sells[0].reason, SellReason::Scaleout10);
        assert!((sells[0].quantity - 200.0).abs() < 1e-9);
    }

    /// +18% at stage 1 fires T2; at stage 0, T1 wins first (precedence).
    #[test]
    fn scaleout_stages_and_precedence() {
        let t2 = exit_entry(1, 10.0, 100.0, 120.0, 1, None, None);
        let sells = plan_sells(&[t2]);
        assert_eq!(sells[0].reason, SellReason::Scaleout18);
        let t1_first = exit_entry(2, 10.0, 100.0, 120.0, 0, None, None);
        let sells = plan_sells(&[t1_first]);
        assert_eq!(sells[0].reason, SellReason::Scaleout10, "T1 precedes T2 at stage 0");
        // stage 2: no more scale-outs
        let done = exit_entry(3, 10.0, 100.0, 120.0, 2, None, None);
        assert!(plan_sells(&[done]).is_empty());
    }

    /// Rollover needs stage >= 1, a gain, and mom20 < mom60 — then sells all.
    #[test]
    fn momentum_rollover_sells_the_rest() {
        let e = exit_entry(1, 10.0, 100.0, 105.0, 1, None, Some(signal_with_mom(-0.05, 0.02)));
        let sells = plan_sells(&[e]);
        assert_eq!(sells.len(), 1);
        assert_eq!(sells[0].reason, SellReason::MomentumRollover);
        assert!((sells[0].quantity - 10.0).abs() < 1e-9);
        // no gain: no rollover
        let no_gain = exit_entry(2, 10.0, 100.0, 99.0, 1, None, Some(signal_with_mom(-0.05, 0.02)));
        assert!(plan_sells(&[no_gain]).is_empty());
        // stage 0: no rollover even with the momentum cross — but +10% T1 fires
        let early = exit_entry(3, 10.0, 100.0, 110.0, 0, None, Some(signal_with_mom(-0.05, 0.02)));
        let sells = plan_sells(&[early]);
        assert_eq!(sells[0].reason, SellReason::Scaleout10, "stage 0 +10% takes precedence");
    }

    /// Time-stop: 90+ days since entry and gain < 10% sells everything.
    #[test]
    fn time_stop_sells_after_the_stretch_without_progress() {
        let now = 1_800_000_000;
        let entry_91d = now - 91 * 86_400;
        let mut e = exit_entry(1, 10.0, 100.0, 105.0, 2, Some(entry_91d), None);
        e.now = now;
        let sells = plan_sells(&[e]);
        assert_eq!(sells.len(), 1);
        assert_eq!(sells[0].reason, SellReason::TimeStop);
        assert!((sells[0].quantity - 10.0).abs() < 1e-9);
        // recent entry: no time-stop
        let mut recent = exit_entry(2, 10.0, 100.0, 105.0, 2, Some(now - 10 * 86_400), None);
        recent.now = now;
        assert!(plan_sells(&[recent]).is_empty());
        // but a big gain escapes the time-stop
        let mut winner = exit_entry(3, 10.0, 100.0, 115.0, 2, Some(entry_91d), None);
        winner.now = now;
        assert!(plan_sells(&[winner]).is_empty());
    }

    #[test]
    fn flat_or_empty_holdings_sell_nothing() {
        let zero = exit_entry(1, 0.0, 100.0, 110.0, 0, None, None);
        assert!(plan_sells(&[zero]).is_empty());
        let no_price = exit_entry(2, 10.0, 100.0, 0.0, 0, None, None);
        assert!(plan_sells(&[no_price]).is_empty());
    }
}
