//!
//! The planner, ported from Sentinel's rebalance engine — not reinvented.
//!
//! Sentinel keeps two roles separate: the *target* is the projection — each
//! name's ideal weight times the portfolio as it will be after twelve months
//! of deposits, minus what it carries now — but the *budget* is actual cash
//! only: cash on hand minus the goal's cash hold, plus the net proceeds of the
//! planned sells (Sentinel's apply_cash_constraint). Future deposits steer
//! the target, never the spend.
//!
//! Per name, Sentinel's _build_recommendation floors the whole gap into
//! whole lots, gates the buy (the opportunity sleeve needs a tranche stage
//! from the drawdown; the core sleeve needs a timing-eligible dip), caps it
//! at the hard per-symbol limit, and drops it under the minimum trade value.
//! Overweight names are never standalone sells — they are funding sources,
//! sold only to fund a selected buy. _select_executable_plan then orders
//! sells by priority and buys by conviction, takes the timing-eligible buys
//! the cash covers, and — after the patience stretch — tries the remaining
//! candidates one by one. The executor takes one trade per window, sells
//! first.

use rusqlite::{params, Connection};
use std::sync::Arc;
use std::time::Duration;

use crate::contrarian::ContrarianSignal;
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

/// The `planner_plan`, `planner_sells` and `position_state` schemas.
pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS planner_plan (
    conid       INTEGER PRIMARY KEY,
    amount_eur  REAL    NOT NULL,
    fallback    INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    quantity    REAL,
    rank        INTEGER NOT NULL DEFAULT 0,
    reason      TEXT    NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS planner_sells (
    conid       INTEGER PRIMARY KEY,
    quantity    REAL    NOT NULL,
    reason      TEXT    NOT NULL,
    updated_at  INTEGER NOT NULL,
    rank        INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS position_state (
    conid            INTEGER PRIMARY KEY,
    scaleout_stage   INTEGER NOT NULL DEFAULT 0,
    last_entry_ts    INTEGER,
    last_entry_price REAL,
    tranche_stage    INTEGER NOT NULL DEFAULT 0
);",
    )?;
    // Databases written before a column existed get it once.
    for stmt in [
        "ALTER TABLE planner_plan ADD COLUMN quantity REAL",
        "ALTER TABLE planner_plan ADD COLUMN rank INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE planner_plan ADD COLUMN reason TEXT NOT NULL DEFAULT ''",
        "ALTER TABLE planner_sells ADD COLUMN rank INTEGER NOT NULL DEFAULT 0",
        "ALTER TABLE position_state ADD COLUMN tranche_stage INTEGER NOT NULL DEFAULT 0",
    ] {
        if let Err(e) = conn.execute_batch(stmt) {
            if !e.to_string().contains("duplicate column name") {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// Months of deposits the plan projects into its target — Sentinel's
/// PLANNING_HORIZON_MONTHS, not the FIRE horizon.
pub const HORIZON_MONTHS: f64 = 12.0;
/// Days with no timing-eligible buy after which a convergence buy is tried —
/// Sentinel's strategy_fallback_wait_days.
pub const FALLBACK_DAYS: &str = "planner_fallback_days";
/// When the stuck stretch began, in unix seconds; cleared when a timely buy
/// clears. Sentinel's FALLBACK_WAIT_STARTED_KEY.
pub const STUCK_SINCE: &str = "planner_stuck_since";

/// Days without progress after entry at which a holding is sold anyway
/// (Sentinel's time-stop rotation). Default 90.
pub const TIME_STOP_DAYS: &str = "planner_time_stop_days";
pub const DEFAULT_TIME_STOP_DAYS: i64 = 90;

// -- the strategy knobs, all with Sentinel's defaults ------------------------

pub const MAX_POSITION_PCT: &str = "planner_max_position_pct";
pub const DEFAULT_MAX_POSITION_PCT: f64 = 25.0;
pub const FEE_FIXED_EUR: &str = "planner_fee_fixed_eur";
pub const DEFAULT_FEE_FIXED_EUR: f64 = 2.0;
pub const FEE_PCT: &str = "planner_fee_pct";
pub const DEFAULT_FEE_PCT: f64 = 0.2;
pub const MIN_OPP_SCORE: &str = "planner_min_opp_score";
pub const DEFAULT_MIN_OPP_SCORE: f64 = 0.55;
pub const ENTRY_T1_DD: &str = "planner_entry_t1_dd";
pub const DEFAULT_ENTRY_T1_DD: f64 = -0.10;
pub const ENTRY_T2_DD: &str = "planner_entry_t2_dd";
pub const DEFAULT_ENTRY_T2_DD: f64 = -0.16;
pub const ENTRY_T3_DD: &str = "planner_entry_t3_dd";
pub const DEFAULT_ENTRY_T3_DD: f64 = -0.22;
pub const ADDON_THRESHOLD: &str = "planner_addon_threshold";
pub const DEFAULT_ADDON_THRESHOLD: f64 = 0.75;
pub const CORE_MIN_SCORE: &str = "planner_core_min_score";
pub const DEFAULT_CORE_MIN_SCORE: f64 = 0.30;
pub const CORE_MIN_DIP: &str = "planner_core_min_dip";
pub const DEFAULT_CORE_MIN_DIP: f64 = 0.20;
pub const LOT_STANDARD_MAX_PCT: &str = "planner_lot_standard_max_pct";
pub const DEFAULT_LOT_STANDARD_MAX_PCT: f64 = 0.08;
pub const LOT_COARSE_MAX_PCT: &str = "planner_lot_coarse_max_pct";
pub const DEFAULT_LOT_COARSE_MAX_PCT: f64 = 0.30;
pub const COARSE_MAX_NEW_LOTS: &str = "planner_coarse_max_new_lots";
pub const DEFAULT_COARSE_MAX_NEW_LOTS: f64 = 1.0;
pub const COOLDOWN_ENABLED: &str = "planner_cooldown_enabled";
pub const OPP_COOLOFF_DAYS: &str = "planner_opp_cooloff_days";
pub const DEFAULT_OPP_COOLOFF_DAYS: i64 = 7;
pub const CORE_COOLOFF_DAYS: &str = "planner_core_cooloff_days";
pub const DEFAULT_CORE_COOLOFF_DAYS: i64 = 21;
pub const SAME_SIDE_COOLOFF_DAYS: &str = "planner_same_side_cooloff_days";
pub const DEFAULT_SAME_SIDE_COOLOFF_DAYS: i64 = 15;
pub const MAX_OPP_BUYS: &str = "planner_max_opp_buys";
pub const DEFAULT_MAX_OPP_BUYS: i64 = 1;
pub const MAX_NEW_OPP_BUYS: &str = "planner_max_new_opp_buys";
pub const DEFAULT_MAX_NEW_OPP_BUYS: i64 = 1;
pub const MAX_FUNDING_SELLS: &str = "planner_max_funding_sells";
pub const DEFAULT_MAX_FUNDING_SELLS: i64 = 2;
pub const MAX_FUNDING_TURNOVER_PCT: &str = "planner_max_funding_turnover_pct";
pub const DEFAULT_MAX_FUNDING_TURNOVER_PCT: f64 = 0.12;
pub const FUNDING_CONVICTION_BIAS: &str = "planner_funding_conviction_bias";
pub const DEFAULT_FUNDING_CONVICTION_BIAS: f64 = 1.0;
pub const BALANCE_BUFFER_EUR: &str = "planner_balance_buffer_eur";
pub const DEFAULT_BALANCE_BUFFER_EUR: f64 = 10.0;
/// The coarse-lot conviction bar above which stacking is allowed (0.8).
pub const COARSE_STACK_SCORE: f64 = 0.8;

/// Every knob the planner reads, gathered once per run.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanParams {
    pub min_trade_eur: f64,
    pub max_position_pct: f64,
    pub fee_fixed_eur: f64,
    /// As a fraction (0.2% becomes 0.002).
    pub fee_pct: f64,
    pub min_opp_score: f64,
    pub entry_t1_dd: f64,
    pub entry_t2_dd: f64,
    pub entry_t3_dd: f64,
    pub addon_threshold: f64,
    pub core_min_score: f64,
    pub core_min_dip: f64,
    pub lot_standard_max_pct: f64,
    pub lot_coarse_max_pct: f64,
    pub coarse_max_new_lots: f64,
    pub cooldown_enabled: bool,
    pub opp_cooloff_days: i64,
    pub core_cooloff_days: i64,
    pub same_side_cooloff_days: i64,
    pub max_opp_buys: usize,
    pub max_new_opp_buys: usize,
    pub fallback_wait_days: i64,
    pub max_funding_sells: usize,
    pub max_funding_turnover_pct: f64,
    pub funding_conviction_bias: f64,
    pub balance_buffer_eur: f64,
    pub time_stop_days: i64,
}

impl Default for PlanParams {
    fn default() -> Self {
        Self {
            min_trade_eur: crate::settings::DEFAULT_MIN_TRADE,
            max_position_pct: DEFAULT_MAX_POSITION_PCT,
            fee_fixed_eur: DEFAULT_FEE_FIXED_EUR,
            fee_pct: DEFAULT_FEE_PCT / 100.0,
            min_opp_score: DEFAULT_MIN_OPP_SCORE,
            entry_t1_dd: DEFAULT_ENTRY_T1_DD,
            entry_t2_dd: DEFAULT_ENTRY_T2_DD,
            entry_t3_dd: DEFAULT_ENTRY_T3_DD,
            addon_threshold: DEFAULT_ADDON_THRESHOLD,
            core_min_score: DEFAULT_CORE_MIN_SCORE,
            core_min_dip: DEFAULT_CORE_MIN_DIP,
            lot_standard_max_pct: DEFAULT_LOT_STANDARD_MAX_PCT,
            lot_coarse_max_pct: DEFAULT_LOT_COARSE_MAX_PCT,
            coarse_max_new_lots: DEFAULT_COARSE_MAX_NEW_LOTS,
            cooldown_enabled: true,
            opp_cooloff_days: DEFAULT_OPP_COOLOFF_DAYS,
            core_cooloff_days: DEFAULT_CORE_COOLOFF_DAYS,
            same_side_cooloff_days: DEFAULT_SAME_SIDE_COOLOFF_DAYS,
            max_opp_buys: DEFAULT_MAX_OPP_BUYS as usize,
            max_new_opp_buys: DEFAULT_MAX_NEW_OPP_BUYS as usize,
            fallback_wait_days: 30,
            max_funding_sells: DEFAULT_MAX_FUNDING_SELLS as usize,
            max_funding_turnover_pct: DEFAULT_MAX_FUNDING_TURNOVER_PCT,
            funding_conviction_bias: DEFAULT_FUNDING_CONVICTION_BIAS,
            balance_buffer_eur: DEFAULT_BALANCE_BUFFER_EUR,
            time_stop_days: DEFAULT_TIME_STOP_DAYS,
        }
    }
}

/// How much the timing score moves the priority of a recommendation, percent
/// (Sentinel's calculate_priority default 25%).
const PRIORITY_SCORE_WEIGHT_PCT: f64 = 25.0;

/// Sentinel's calculate_priority: the EUR gap times a bounded score
/// multiplier (buys rise with the score, sells fall with it).
pub fn calculate_priority(action_buy: bool, value_delta_eur: f64, score: f64) -> f64 {
    let base = value_delta_eur.abs();
    let s = score.clamp(0.0, 1.0);
    let w = (PRIORITY_SCORE_WEIGHT_PCT / 100.0).clamp(0.0, 1.0);
    let multiplier = if action_buy {
        1.0 - w + 2.0 * w * s
    } else {
        1.0 + w - 2.0 * w * s
    };
    base * multiplier
}

/// Sentinel's two sleeves: a name whose timing score clears the minimum is
/// an opportunity (tranche-gated entries, forced exits); the rest is core
/// (timing-eligible gated entries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sleeve {
    Opportunity,
    Core,
}

/// The last broker-confirmed trade in a name, for the cool-off windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LastTrade {
    pub buy: bool,
    pub ts: i64,
}

/// One name the planner knows about: what it is worth now, what the goal
/// wants it to be, the two scores, and everything the gates read.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub conid: i32,
    pub symbol: String,
    pub current_value_eur: f64,
    pub ideal_weight: f64,
    /// The timing pipeline's moment score for this name; None until it has
    /// been judged, which reads as neutral 0.5 for ordering.
    pub timing: Option<f64>,
    /// The research rating (the convictions table); None reads as 0.5.
    pub conviction: Option<f64>,
    /// The signal bundle behind the contrarian score (drawdown, momentum,
    /// dip, turn) — the tranche and rollover gates read it.
    pub signal: Option<ContrarianSignal>,
    /// The name's price in the display currency, when fire knows one.
    pub price_eur: Option<f64>,
    /// The exchange's hard order-size increment: quantities are multiples of
    /// it, whatever the planner picks.
    pub hard_increment: f64,
    /// The current holding in units, and its average cost in the display
    /// currency (gain needs no FX).
    pub quantity: f64,
    pub average_cost_eur: f64,
    pub state: PositionState,
    pub last_trade: Option<LastTrade>,
    /// A live price far above the recent closes is an anomaly, not a dip —
    /// Sentinel's check_trade_blocking blocks the trade.
    pub anomaly_blocked: bool,
    /// The per-security switches: allow_buy off means no buy recommendation;
    /// allow_sell off means no lifecycle exit and no funding sale.
    pub allow_buy: bool,
    pub allow_sell: bool,
}

impl Entry {
    fn timing(&self) -> f64 {
        self.timing.unwrap_or(0.5).clamp(0.0, 1.0)
    }
    fn sleeve(&self, p: &PlanParams) -> Sleeve {
        if self.timing() >= p.min_opp_score {
            Sleeve::Opportunity
        } else {
            Sleeve::Core
        }
    }
    /// The stored research rating is the conviction (Sentinel's
    /// ai_research_multiplier, normalized); 0.5 when fire has none.
    fn conviction(&self) -> f64 {
        self.conviction.unwrap_or(0.5).clamp(0.0, 1.0)
    }
    fn lot(&self) -> f64 {
        if self.hard_increment > 0.0 {
            self.hard_increment
        } else {
            1.0
        }
    }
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
    /// Deposits the incoming months are expected to bring. These project the
    /// *target* only (Sentinel's planning total) — the budget never includes
    /// them; a trade must fit in the cash on hand.
    pub projected_deposits_eur: f64,
    /// Whether the patience stretch has passed with nothing timing-eligible.
    pub fallback_due: bool,
    pub now: i64,
    pub params: PlanParams,
    pub entries: Vec<Entry>,
}

impl PlanInput {
    /// Sentinel's planning total: the portfolio as it will be after the
    /// horizon's deposits. The projection sizes the target, never the
    /// budget.
    pub fn planning_total(&self) -> f64 {
        let projected = self.total_eur + self.projected_deposits_eur.max(0.0);
        if projected > 0.0 {
            projected
        } else {
            self.total_eur
        }
    }
    /// The budget: actual cash minus the hold, before sell proceeds.
    pub fn budget_base(&self) -> f64 {
        (self.cash_eur - self.cash_hold_eur).max(0.0)
    }
}

/// One recommended buy: how much of the budget it takes.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlanBuy {
    pub conid: i32,
    pub amount_eur: f64,
    /// Whole-lot share count, when the price is known; the amount is the
    /// count times the price.
    pub quantity: Option<f64>,
    /// True when bought only as the convergence fallback.
    pub fallback: bool,
    /// Why: entry_t1..t3 for the opportunity sleeve, rebalance_buy for the
    /// core, convergence_fallback for the patience buy.
    pub reason: String,
}

/// The cycle's plan: sells first (by priority), then buys (by conviction) —
/// the executor takes the first row.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanOutput {
    pub buys: Vec<PlanBuy>,
    pub sells: Vec<PlanSell>,
}

// -- the pure rules, ported from Sentinel's planner/rebalance_rules.py -----

/// Map a drawdown to the target tranche stage (0..3).
pub fn desired_tranche_stage(dd252: f64, t1: f64, t2: f64, t3: f64) -> i64 {
    if dd252 <= t3 {
        3
    } else if dd252 <= t2 {
        2
    } else if dd252 <= t1 {
        1
    } else {
        0
    }
}

/// Sentinel's buy_rank_key: timing first, then how much of the target is
/// missing, then the research rating, then the raw size, then the name.
fn buy_rank_key(b: &BuyRec) -> (f64, f64, f64, f64, &str) {
    (
        -b.score.clamp(0.0, 1.0),
        -b.gap_ratio.clamp(0.0, 1.0),
        -b.rec_conviction,
        -b.value_eur.abs(),
        b.symbol.as_str(),
    )
}

/// Sentinel's classify_lot_size: the minimum ticket (one lot plus fees) as a
/// share of the portfolio decides standard / coarse / jumbo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LotClass {
    Standard,
    Coarse,
    Jumbo,
}

fn classify_lot_class(
    price_eur: f64,
    lot: f64,
    total_eur: f64,
    fee_fixed_eur: f64,
    fee_pct: f64,
    standard_max_pct: f64,
    coarse_max_pct: f64,
) -> LotClass {
    let one_lot_eur = (lot * price_eur).max(0.0);
    let min_ticket_eur = one_lot_eur + fee_fixed_eur.max(0.0) + one_lot_eur * fee_pct.max(0.0);
    let ticket_pct = if total_eur > 0.0 {
        min_ticket_eur / total_eur
    } else {
        1.0
    };
    if ticket_pct <= standard_max_pct {
        LotClass::Standard
    } else if ticket_pct <= coarse_max_pct {
        LotClass::Coarse
    } else {
        LotClass::Jumbo
    }
}

/// Sentinel's _check_cooloff_violation: the opposite-side window and the
/// same-side window, in days, against the name's last trade.
fn cooloff_blocked(
    action_buy: bool,
    cooloff_days: i64,
    same_side_days: i64,
    last: Option<&LastTrade>,
    now: i64,
) -> bool {
    if cooloff_days <= 0 && same_side_days <= 0 {
        return false;
    }
    let Some(last) = last else { return false };
    let days_since = (now - last.ts) / 86_400;
    if action_buy && !last.buy && cooloff_days > 0 && days_since < cooloff_days {
        return true;
    }
    if action_buy && last.buy && same_side_days > 0 && days_since < same_side_days {
        return true;
    }
    if !action_buy && last.buy && cooloff_days > 0 && days_since < cooloff_days {
        return true;
    }
    if !action_buy && !last.buy && same_side_days > 0 && days_since < same_side_days {
        return true;
    }
    false
}

// -- the internal recommendation --------------------------------------------

/// One buy candidate, as Sentinel's _build_recommendation builds it.
#[derive(Debug, Clone)]
struct BuyRec {
    conid: i32,
    symbol: String,
    /// Lot-floored, cap-applied quantity.
    qty: f64,
    value_eur: f64,
    price_eur: f64,
    lot: f64,
    score: f64,
    /// The research rating half of the rank key (0.5 when unknown).
    rec_conviction: f64,
    gap_ratio: f64,
    sleeve: Sleeve,
    timing_eligible: bool,
    is_new: bool,
    reason: String,
}

/// Sentinel's _build_recommendation, buy side: the whole gap floored into
/// whole lots, gated by sleeve and cool-off, capped, floored at the minimum
/// trade. Overweight names return None — they are funding sources, not sells.
fn build_buy_rec(e: &Entry, input: &PlanInput, planning_total: f64) -> Option<BuyRec> {
    let p = &input.params;
    let total = input.total_eur;
    let target_eur = e.ideal_weight * planning_total;
    let current_eur = e.current_value_eur;
    let raw_delta = target_eur - current_eur;
    let delta = if total > 0.0 {
        raw_delta / total
    } else {
        e.ideal_weight
    };
    // No significant change needed — and overweight is never a standalone sell.
    if delta.abs() < 0.0001 || raw_delta <= 0.0 {
        return None;
    }
    // The security's own switch: no buys when allow_buy is off.
    if !e.allow_buy {
        return None;
    }
    let price = e.price_eur.filter(|p| *p > 0.0)?;
    if e.anomaly_blocked {
        return None;
    }
    let lot = e.lot();
    let score = e.timing();
    let sleeve = e.sleeve(p);

    // Pre-compute the opportunity-sleeve tranche intent; a tranche-raising buy
    // is exempt from the same-side cool-off (laddering deeper is intended).
    let mut desired_stage = 0i64;
    let mut tranche_raising = false;
    if sleeve == Sleeve::Opportunity {
        let (dd, recent_min, cycle_turn) = match &e.signal {
            Some(s) => (s.dd252, s.dd252_recent_min, s.cycle_turn),
            None => (0.0, 0.0, 0),
        };
        desired_stage = desired_tranche_stage(dd, p.entry_t1_dd, p.entry_t2_dd, p.entry_t3_dd);
        let recent_stage =
            desired_tranche_stage(recent_min, p.entry_t1_dd, p.entry_t2_dd, p.entry_t3_dd);
        // Event memory: allow entry after rebound if a qualifying dip happened recently.
        if desired_stage <= 0 && cycle_turn == 1 && recent_stage > 0 {
            desired_stage = (recent_stage - 1).max(1);
        }
        tranche_raising = desired_stage > e.state.tranche_stage;
    }

    // Cool-off.
    if p.cooldown_enabled {
        let cooloff_days = match sleeve {
            Sleeve::Opportunity => p.opp_cooloff_days,
            Sleeve::Core => p.core_cooloff_days,
        };
        let same_side = if tranche_raising {
            0
        } else {
            p.same_side_cooloff_days
        };
        if cooloff_blocked(
            true,
            cooloff_days,
            same_side,
            e.last_trade.as_ref(),
            input.now,
        ) {
            return None;
        }
    }

    // Quantity: the whole gap, floored into whole lots.
    let mut qty = ((raw_delta / price) / lot).floor() * lot;
    if qty < lot {
        return None;
    }

    // Sleeve gates.
    let mut timing_eligible = true;
    let reason;
    match sleeve {
        Sleeve::Opportunity => {
            if desired_stage <= 0 {
                return None;
            }
            if desired_stage <= e.state.tranche_stage && e.quantity > 0.0 {
                // Additional accumulation only on very strong opportunities, under the cap.
                let current_alloc = if total > 0.0 {
                    current_eur / total
                } else {
                    0.0
                };
                if !(score >= p.addon_threshold && current_alloc < p.max_position_pct / 100.0) {
                    return None;
                }
            }
            reason = format!("entry_t{desired_stage}");
        }
        Sleeve::Core => {
            let (dip_score, cycle_turn) = match &e.signal {
                Some(s) => (s.dip_score, s.cycle_turn),
                None => (0.0, 0),
            };
            timing_eligible =
                score >= p.core_min_score && (dip_score >= p.core_min_dip || cycle_turn == 1);
            reason = "rebalance_buy".to_string();
        }
    }

    // Lot class gates.
    let lot_class = classify_lot_class(
        price,
        lot,
        total,
        p.fee_fixed_eur,
        p.fee_pct,
        p.lot_standard_max_pct,
        p.lot_coarse_max_pct,
    );
    if lot_class == LotClass::Jumbo && e.quantity <= 0.0 {
        return None;
    }
    if lot_class == LotClass::Coarse && score < COARSE_STACK_SCORE {
        qty = qty.min(p.coarse_max_new_lots * lot);
        if qty < lot {
            return None;
        }
    }

    // Hard per-symbol cap.
    let max_buy_eur = (p.max_position_pct / 100.0) * total - current_eur;
    if max_buy_eur <= 0.0 {
        return None;
    }
    if qty * price > max_buy_eur {
        let capped = ((max_buy_eur / price) / lot).floor() * lot;
        if capped < lot {
            return None;
        }
        qty = capped;
    }

    let value_eur = qty * price;
    if value_eur < p.min_trade_eur {
        return None;
    }

    Some(BuyRec {
        conid: e.conid,
        symbol: e.symbol.clone(),
        qty,
        value_eur,
        price_eur: price,
        lot,
        score,
        rec_conviction: e.conviction(),
        gap_ratio: if target_eur > 0.0 {
            raw_delta / target_eur
        } else {
            0.0
        },
        sleeve,
        timing_eligible,
        is_new: current_eur <= 1e-6,
        reason,
    })
}

/// Sentinel's _apply_opportunity_buy_throttle: at most `max_new_opp_buys` new
/// and `max_opp_buys` total opportunity buys per cycle, best ranked first.
fn throttle_opp_buys(recs: Vec<BuyRec>, p: &PlanParams) -> Vec<BuyRec> {
    let mut opp: Vec<BuyRec> = recs
        .iter()
        .filter(|r| r.sleeve == Sleeve::Opportunity)
        .cloned()
        .collect();
    if opp.is_empty() {
        return recs;
    }
    let by_rank = |a: &BuyRec, b: &BuyRec| {
        buy_rank_key(a)
            .partial_cmp(&buy_rank_key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    };
    opp.sort_by(by_rank);
    let new_opp: Vec<BuyRec> = opp.iter().filter(|r| r.is_new).cloned().collect();
    let add_opp: Vec<BuyRec> = opp.iter().filter(|r| !r.is_new).cloned().collect();
    let mut new_opp = new_opp;
    let mut add_opp = add_opp;
    new_opp.sort_by(by_rank);
    add_opp.sort_by(by_rank);
    let kept_new: Vec<BuyRec> = new_opp.into_iter().take(p.max_new_opp_buys).collect();
    let remaining = p.max_opp_buys.saturating_sub(kept_new.len());
    let kept_add: Vec<BuyRec> = add_opp.into_iter().take(remaining).collect();
    let kept: std::collections::HashSet<i32> = kept_new
        .iter()
        .chain(kept_add.iter())
        .map(|r| r.conid)
        .collect();
    let mut out: Vec<BuyRec> = recs
        .into_iter()
        .filter(|r| r.sleeve != Sleeve::Opportunity || kept.contains(&r.conid))
        .collect();
    out.sort_by(by_rank);
    out
}

// -- the exit lifecycle — Sentinel's get_forced_opportunity_exit --------------

/// Per-position lifecycle state the exits read and the executor advances:
/// how many scale-out tranches have fired, the entry tranche stage, and the
/// last entry's moment/price.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionState {
    pub conid: i32,
    pub scaleout_stage: i64,
    pub tranche_stage: i64,
    pub last_entry_ts: Option<i64>,
    /// The last entry's fill price, in EUR — the executor converts the
    /// listing-currency fill at the broker seam, so the exit gain math
    /// compares it against EUR prices.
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
    /// Overweight holding sold to fund a selected buy (funding_rotation_sell).
    FundingRotation,
    /// Sold to repair a negative cash balance (cash_deficit_repair).
    CashDeficit,
}

impl SellReason {
    /// Human-readable prose for UIs; the stored tag stays the machine key.
    pub fn label(&self) -> &'static str {
        match self {
            SellReason::Scaleout10 => "scale-out tranche 1 — position up at least 10%",
            SellReason::Scaleout18 => "scale-out tranche 2 — position up at least 18%",
            SellReason::MomentumRollover => {
                "momentum rollover — 20-day momentum crossed below the 60-day after a gain"
            }
            SellReason::TimeStop => "time stop — held past the rotation window with gain under 10%",
            SellReason::FundingRotation => "funding rotation — raising cash for planned buys",
            SellReason::CashDeficit => "cash deficit repair — restoring the cash target",
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            SellReason::Scaleout10 => "scaleout_10",
            SellReason::Scaleout18 => "scaleout_18",
            SellReason::MomentumRollover => "exit_momentum",
            SellReason::TimeStop => "time_stop_rotation",
            SellReason::FundingRotation => "funding_rotation_sell",
            SellReason::CashDeficit => "cash_deficit_repair",
        }
    }

    /// Parse a stored reason; unknown text is not a reason — refuse it.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "scaleout_10" => Some(SellReason::Scaleout10),
            "scaleout_18" => Some(SellReason::Scaleout18),
            "exit_momentum" => Some(SellReason::MomentumRollover),
            "time_stop_rotation" => Some(SellReason::TimeStop),
            "funding_rotation_sell" => Some(SellReason::FundingRotation),
            "cash_deficit_repair" => Some(SellReason::CashDeficit),
            _ => None,
        }
    }
}

/// Any stored reason tag as prose for the UI. Sell tags go through
/// [`SellReason::parse`] + [`SellReason::label`]; buy tags are matched here;
/// unknown text passes through unchanged so nothing is ever hidden.
pub fn humanize_reason(s: &str) -> String {
    if let Some(r) = SellReason::parse(s) {
        return r.label().to_string();
    }
    match s {
        "entry_t1" => "entry tranche 1 — first staged buy of the drawdown ladder".to_string(),
        "entry_t2" => "entry tranche 2 — second staged buy of the drawdown ladder".to_string(),
        "entry_t3" => "entry tranche 3 — final staged buy of the drawdown ladder".to_string(),
        "rebalance_buy" => "rebalance buy — toward the ideal weight".to_string(),
        "convergence_fallback" => {
            "convergence fallback — buying toward the goal with no timing signal".to_string()
        }
        other => other.to_string(),
    }
}

/// One recommended sell.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlanSell {
    pub conid: i32,
    pub quantity: f64,
    pub reason: SellReason,
    /// Gross sale value in the display currency, for the cash constraint.
    pub value_eur: f64,
    /// Execution priority (Sentinel's calculate_priority on the sell).
    pub priority: f64,
}

/// The forced-opportunity exits, ported from Sentinel's
/// get_forced_opportunity_exit: first match wins, in this order — scale-out
/// T1 (+10%), scale-out T2 (+18%), momentum rollover after a recovery,
/// time-stop. Only the opportunity sleeve carries these exits. Scale-outs
/// sell 30% of the holding (floored to whole lots, at least one lot);
/// rollover and time-stop sell everything (floored to whole lots).
pub fn forced_sells(input: &PlanInput) -> Vec<PlanSell> {
    let p = &input.params;
    let planning = input.planning_total();
    let mut out = Vec::new();
    for e in &input.entries {
        if e.quantity <= 0.0 {
            continue;
        }
        // Forced exits are an opportunity-sleeve lifecycle, and the
        // security's own switch can forbid selling it.
        if e.sleeve(p) != Sleeve::Opportunity || !e.allow_sell {
            continue;
        }
        let price = match e.price_eur {
            Some(p) if p > 0.0 => p,
            _ => continue,
        };
        let entry_price = [
            e.average_cost_eur,
            e.state.last_entry_price.unwrap_or(0.0),
            price,
        ]
        .into_iter()
        .find(|p| *p > 0.0)
        .unwrap_or(0.0);
        if entry_price <= 0.0 {
            continue;
        }
        let gain = price / entry_price - 1.0;
        let lot = e.lot();
        let tranche = |q: f64| ((q * 0.30 / lot).floor() * lot).max(lot);
        let all = |q: f64| (q / lot).floor() * lot;
        let stage = e.state.scaleout_stage;
        let score = e.timing();
        let raw_delta = e.ideal_weight * planning - e.current_value_eur;

        let (quantity, reason) = if stage < 1 && gain >= 0.10 {
            (tranche(e.quantity), SellReason::Scaleout10)
        } else if stage < 2 && gain >= 0.18 {
            (tranche(e.quantity), SellReason::Scaleout18)
        } else if stage >= 1
            && gain > 0.0
            && e.signal
                .as_ref()
                .map(|s| s.mom20 < s.mom60)
                .unwrap_or(false)
        {
            (all(e.quantity), SellReason::MomentumRollover)
        } else if let Some(ts) = e.state.last_entry_ts {
            if (input.now - ts) / 86_400 >= p.time_stop_days && gain < 0.10 {
                (all(e.quantity), SellReason::TimeStop)
            } else {
                continue;
            }
        } else {
            continue;
        };
        if quantity <= 0.0 {
            continue;
        }
        let value_eur = quantity * price;
        out.push(PlanSell {
            conid: e.conid,
            quantity,
            reason,
            value_eur,
            priority: calculate_priority(false, raw_delta, score),
        });
    }
    // Sells execute by descending priority.
    out.sort_by(|a, b| {
        b.priority
            .partial_cmp(&a.priority)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

// -- the cash constraint — Sentinel's apply_cash_constraint -------------------

fn fee_of(value_eur: f64, p: &PlanParams) -> f64 {
    p.fee_fixed_eur.max(0.0) + value_eur * p.fee_pct.max(0.0)
}

/// A buy that survived the cash constraint, possibly scaled down to a lot.
#[derive(Debug, Clone)]
struct PlannedBuy {
    rec: BuyRec,
    qty: f64,
    value_eur: f64,
    fallback: bool,
}

/// Funding-rotation sells: overweight holdings whose conviction does not
/// exceed the buys they would fund, cool-off permitting, weakest first —
/// Sentinel's generate_deficit_sells with reason_kind="funding_rotation".
fn funding_sells(
    input: &PlanInput,
    planning_total: f64,
    target_eur: f64,
    conviction_cap: f64,
    existing: &[PlanSell],
) -> Vec<PlanSell> {
    let p = &input.params;
    let existing_conids: std::collections::HashSet<i32> =
        existing.iter().map(|s| s.conid).collect();
    let mut cands: Vec<&Entry> = input
        .entries
        .iter()
        .filter(|e| {
            e.quantity > 0.0
                && !existing_conids.contains(&e.conid)
                && e.conviction() <= conviction_cap
                && e.allow_sell
                && e.price_eur.map(|pr| pr > 0.0).unwrap_or(false)
        })
        .collect();
    // Cool-off for funding sells: the core window as the opposite-side bound.
    if p.cooldown_enabled {
        cands.retain(|e| {
            !cooloff_blocked(
                false,
                p.core_cooloff_days,
                p.same_side_cooloff_days,
                e.last_trade.as_ref(),
                input.now,
            )
        });
    }
    // Sort: most overweight first, then lowest conviction (squared, biased),
    // then lowest score, then smallest.
    cands.sort_by(|a, b| {
        let ow = |e: &Entry| (e.current_value_eur - e.ideal_weight * planning_total).max(0.0);
        let key = |e: &Entry| {
            (
                std::cmp::Reverse(ow(e)),
                e.conviction() * e.conviction() * p.funding_conviction_bias,
                e.timing(),
                e.current_value_eur,
            )
        };
        key(a)
            .partial_cmp(&key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut remaining = target_eur;
    let mut out = Vec::new();
    for c in cands {
        if remaining <= 0.0 {
            break;
        }
        let overweight_value = (c.current_value_eur - c.ideal_weight * planning_total).max(0.0);
        if overweight_value <= 0.0 {
            continue; // funding rotation only sells overweight names
        }
        let price = c.price_eur.unwrap_or(0.0);
        let lot = c.lot();
        let sell_qty = if overweight_value <= remaining {
            ((overweight_value / price) / lot).floor() * lot
        } else {
            ((remaining / price) / lot).ceil() * lot
        }
        .min(c.quantity);
        if sell_qty < lot {
            continue;
        }
        let value = sell_qty * price;
        let score = c.timing();
        out.push(PlanSell {
            conid: c.conid,
            quantity: sell_qty,
            reason: SellReason::FundingRotation,
            value_eur: value,
            priority: calculate_priority(false, value, score),
        });
        remaining -= value - fee_of(value, p);
    }
    out
}

/// Cash-deficit repair sells for a negative cash balance — must sell even
/// names that are not overweight (Sentinel's reason_kind="cash_deficit"),
/// cool-off notwithstanding: margin interest accrues daily.
fn deficit_sells(input: &PlanInput, deficit_eur: f64) -> Vec<PlanSell> {
    let p = &input.params;
    let mut cands: Vec<&Entry> = input
        .entries
        .iter()
        .filter(|e| {
            e.allow_sell && e.quantity > 0.0 && e.price_eur.map(|pr| pr > 0.0).unwrap_or(false)
        })
        .collect();
    cands.sort_by(|a, b| {
        let key = |e: &Entry| (e.timing(), e.current_value_eur);
        key(a)
            .partial_cmp(&key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut remaining = deficit_eur;
    let mut out = Vec::new();
    for c in cands {
        if remaining <= 0.0 {
            break;
        }
        let price = c.price_eur.unwrap_or(0.0);
        let lot = c.lot();
        let sell_qty = (((remaining / price) / lot).ceil() * lot).min(c.quantity);
        if sell_qty < lot {
            continue;
        }
        let value = sell_qty * price;
        let score = c.timing();
        out.push(PlanSell {
            conid: c.conid,
            quantity: sell_qty,
            reason: SellReason::CashDeficit,
            value_eur: value,
            priority: calculate_priority(false, value, score),
        });
        remaining -= value - fee_of(value, p);
    }
    out
}

/// Sentinel's apply_cash_constraint: the budget is cash on hand minus the
/// hold plus the net sell proceeds; buys are funded in rank order, fully
/// until one does not fit (funding sells may raise the budget for it), then
/// that buy is scaled down to what actually fits — fixed fee included —
/// floored to the venue's increment and the minimum trade. The approach to
/// the ideal is gradual: one ranked name per step, sized to the cash.
fn cash_constrain(
    input: &PlanInput,
    planning_total: f64,
    mut sells: Vec<PlanSell>,
    mut buys: Vec<BuyRec>,
    fallback: bool,
) -> (Vec<PlanSell>, Vec<PlannedBuy>) {
    let p = &input.params;
    let by_rank = |a: &BuyRec, b: &BuyRec| {
        buy_rank_key(a)
            .partial_cmp(&buy_rank_key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    };
    buys.sort_by(by_rank);
    if buys.is_empty() {
        return (sells, Vec::new());
    }
    // Sentinel keeps the caller's sells apart: funding rotations exist only to
    // support selected demand, so they are dropped again if no buy survives.
    let base_sells = sells.clone();

    let net_sell_proceeds = |sells: &[PlanSell]| -> f64 {
        sells
            .iter()
            .map(|s| s.value_eur - fee_of(s.value_eur, p))
            .sum()
    };
    let mut budget = (input.cash_eur - input.cash_hold_eur + net_sell_proceeds(&sells)).max(0.0);

    let total_buy_cost = |buys: &[BuyRec]| -> f64 {
        buys.iter()
            .map(|b| b.value_eur + fee_of(b.value_eur, p))
            .sum()
    };
    if total_buy_cost(&buys) <= budget {
        let out = buys
            .into_iter()
            .map(|rec| PlannedBuy {
                qty: rec.qty,
                value_eur: rec.value_eur,
                rec,
                fallback,
            })
            .collect();
        return (sells, out);
    }

    // Walk the ranked buys: fully funded until the first that does not fit;
    // its deficit may be covered by funding sells.
    let mut remaining = budget;
    let mut deficit = 0.0;
    let mut funded_prefix = 0usize;
    for b in &buys {
        let cost = b.value_eur + fee_of(b.value_eur, p);
        if cost <= remaining {
            remaining -= cost;
            funded_prefix += 1;
            continue;
        }
        deficit = cost - remaining;
        break;
    }
    if deficit > 0.0 {
        let buy_conviction_cap = buys
            .iter()
            .take(funded_prefix.max(1))
            .map(|b| b.rec_conviction)
            .fold(0.5_f64, f64::max);
        let funding = funding_sells(
            input,
            planning_total,
            deficit + p.balance_buffer_eur,
            buy_conviction_cap,
            &sells,
        );
        if !funding.is_empty() {
            let mut funding = funding;
            funding.truncate(p.max_funding_sells);
            // Turnover cap: funding sells may not exceed the configured share
            // of the portfolio in one cycle (the first sell always counts).
            let max_turnover_value = input.total_eur * p.max_funding_turnover_pct;
            if max_turnover_value > 0.0 {
                let mut running = 0.0;
                let mut capped: Vec<PlanSell> = Vec::new();
                for s in funding {
                    if !capped.is_empty() && running + s.value_eur > max_turnover_value {
                        break;
                    }
                    running += s.value_eur;
                    capped.push(s);
                }
                funding = capped;
            }
            let existing: std::collections::HashSet<i32> = sells.iter().map(|s| s.conid).collect();
            sells.extend(funding.into_iter().filter(|s| !existing.contains(&s.conid)));
            budget = (input.cash_eur - input.cash_hold_eur + net_sell_proceeds(&sells)).max(0.0);
            if total_buy_cost(&buys) <= budget {
                let out = buys
                    .into_iter()
                    .map(|rec| PlannedBuy {
                        qty: rec.qty,
                        value_eur: rec.value_eur,
                        rec,
                        fallback,
                    })
                    .collect();
                return (sells, out);
            }
        }
    }

    // Waterfall: fully fund each ranked buy while the budget allows; the
    // first that does not fit is partially funded down to a lot and the
    // minimum trade; the rest are the tail of the plan.
    let mut remaining = budget;
    let mut out: Vec<PlannedBuy> = Vec::new();
    for rec in &buys {
        let one_lot_eur = rec.lot * rec.price_eur;
        if one_lot_eur <= 0.0 {
            continue;
        }
        let full_cost = rec.value_eur + fee_of(rec.value_eur, p);
        // Scale down to what fits — the *whole* cost, fixed fee included.
        // Sentinel's formula is remaining/(1+pct), which works there because
        // flooring to a whole-share lot absorbs the fixed fee; with fractional
        // (0.0001) lots it does not, so the fixed fee is subtracted explicitly.
        let desired_eur = if full_cost <= remaining {
            rec.value_eur
        } else {
            ((remaining - p.fee_fixed_eur.max(0.0)) / (1.0 + p.fee_pct.max(0.0))).max(0.0)
        };
        let qty = (((desired_eur / rec.price_eur) / rec.lot).floor() * rec.lot).min(rec.qty);
        let value_eur = qty * rec.price_eur;
        if qty < rec.lot || value_eur < p.min_trade_eur {
            continue;
        }
        let cost = value_eur + fee_of(value_eur, p);
        if cost > remaining {
            continue;
        }
        out.push(PlannedBuy {
            rec: rec.clone(),
            qty,
            value_eur,
            fallback,
        });
        remaining -= cost;
    }
    // Sentinel's `if not final_buys: return base_sells` — a funding rotation
    // with no buy to fund is not a trade.
    if out.is_empty() {
        return (base_sells, out);
    }
    (sells, out)
}

/// Sentinel's _select_executable_plan: timing-eligible buys first; when none
/// is executable, the patience stretch lets one convergence candidate
/// through, tried candidate by candidate in rank order.
fn select_executable(
    input: &PlanInput,
    planning_total: f64,
    sells: Vec<PlanSell>,
    recs: Vec<BuyRec>,
) -> (Vec<PlanSell>, Vec<PlannedBuy>) {
    let mut buys = recs;
    buys.sort_by(|a, b| {
        buy_rank_key(a)
            .partial_cmp(&buy_rank_key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let timely: Vec<BuyRec> = buys.iter().filter(|r| r.timing_eligible).cloned().collect();
    if !timely.is_empty() {
        let (s, b) = cash_constrain(input, planning_total, sells.clone(), timely, false);
        if !b.is_empty() {
            return (s, b);
        }
    }
    if input.fallback_due {
        for cand in buys.iter().filter(|r| !r.timing_eligible) {
            let (s, b) = cash_constrain(
                input,
                planning_total,
                sells.clone(),
                vec![cand.clone()],
                true,
            );
            if !b.is_empty() {
                return (s, b);
            }
        }
    }
    (sells, Vec::new())
}

/// The whole cycle: forced exits, buy recommendations, throttle, selection —
/// returned in execution order (sells by priority, then buys by conviction).
pub fn plan_cycle(input: &PlanInput) -> PlanOutput {
    let planning = input.planning_total();
    let mut sells = forced_sells(input);
    // Negative cash is repaired first: margin interest accrues daily.
    if input.cash_eur < 0.0 {
        let mut deficit = deficit_sells(input, -input.cash_eur + input.params.balance_buffer_eur);
        deficit.append(&mut sells);
        sells = deficit;
    }
    let recs: Vec<BuyRec> = input
        .entries
        .iter()
        .filter_map(|e| build_buy_rec(e, input, planning))
        .collect();
    let recs = throttle_opp_buys(recs, &input.params);
    let (mut sells, planned) = select_executable(input, planning, sells, recs);

    sells.sort_by(|a, b| {
        b.priority
            .partial_cmp(&a.priority)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut planned = planned;
    planned.sort_by(|a, b| {
        buy_rank_key(&a.rec)
            .partial_cmp(&buy_rank_key(&b.rec))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let buys = planned
        .into_iter()
        .map(|pb| PlanBuy {
            conid: pb.rec.conid,
            amount_eur: pb.value_eur,
            quantity: Some(pb.qty),
            fallback: pb.fallback,
            reason: if pb.fallback {
                "convergence_fallback".to_string()
            } else {
                pb.rec.reason
            },
        })
        .collect();
    PlanOutput { buys, sells }
}

// -- stored plan -------------------------------------------------------------

/// One stored plan row, for the UI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredPlanBuy {
    pub conid: i32,
    pub symbol: String,
    pub amount_eur: f64,
    /// Whole-lot share count, when the price was known at plan time.
    pub quantity: Option<f64>,
    pub fallback: bool,
    pub reason: String,
    pub updated_at: i64,
}

/// The stored plan in execution order, joined to symbols. A plain read — no
/// schema creation.
pub fn load_plan(conn: &Connection) -> rusqlite::Result<Vec<StoredPlanBuy>> {
    let mut stmt = conn.prepare(
        "SELECT p.conid, s.symbol, p.amount_eur, p.fallback, p.updated_at, p.quantity, p.reason
         FROM planner_plan p JOIN securities s ON s.conid = p.conid
         ORDER BY p.rank ASC, p.conid ASC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(StoredPlanBuy {
            conid: row.get(0)?,
            symbol: row.get(1)?,
            amount_eur: row.get(2)?,
            fallback: row.get::<_, i64>(3)? != 0,
            updated_at: row.get(4)?,
            quantity: row.get(5)?,
            reason: row.get(6)?,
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

/// The stored sells in execution order, joined to symbols. A plain read — no
/// schema creation.
pub fn load_sells(conn: &Connection) -> rusqlite::Result<Vec<StoredPlanSell>> {
    let mut stmt = conn.prepare(
        "SELECT p.conid, s.symbol, p.quantity, p.reason, p.updated_at
         FROM planner_sells p JOIN securities s ON s.conid = p.conid
         ORDER BY p.rank ASC, p.conid ASC",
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
    let mut stmt = conn.prepare(
        "SELECT conid, scaleout_stage, last_entry_ts, last_entry_price, tranche_stage FROM position_state",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(PositionState {
            conid: row.get(0)?,
            scaleout_stage: row.get(1)?,
            last_entry_ts: row.get(2)?,
            last_entry_price: row.get(3)?,
            tranche_stage: row.get(4)?,
        })
    })?;
    rows.collect()
}

/// Upsert one position's lifecycle state (the executor advances it when a
/// trade fills).
pub fn upsert_position_state(conn: &Connection, state: &PositionState) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO position_state (conid, scaleout_stage, last_entry_ts, last_entry_price, tranche_stage)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(conid) DO UPDATE SET
            scaleout_stage=excluded.scaleout_stage,
            last_entry_ts=excluded.last_entry_ts,
            last_entry_price=excluded.last_entry_price,
            tranche_stage=excluded.tranche_stage",
        params![
            state.conid,
            state.scaleout_stage,
            state.last_entry_ts,
            state.last_entry_price,
            state.tranche_stage
        ],
    )?;
    Ok(())
}

// -- the job -------------------------------------------------------------------

fn param_f64(conn: &Connection, key: &str, default: f64) -> f64 {
    settings::get(conn, key)
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(default)
}

fn param_i64(conn: &Connection, key: &str, default: i64) -> i64 {
    settings::get(conn, key)
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(default)
}

/// The planner's blend knobs were removed together with the blend itself.
/// Any stored rows for them are dead keys: delete them so the settings table
/// holds only live settings.
pub fn prune_removed_settings(conn: &Connection) -> rusqlite::Result<()> {
    for key in [
        "planner_timing_contrarian_weight",
        "planner_priority_contrarian_weight_pct",
    ] {
        conn.execute("DELETE FROM settings WHERE key = ?1", [key])?;
    }
    Ok(())
}

/// The params the planner reads, from settings with Sentinel's defaults.
pub fn params_from(conn: &Connection) -> PlanParams {
    let p = PlanParams::default();
    PlanParams {
        min_trade_eur: param_f64(conn, settings::PLANNER_MIN_TRADE, p.min_trade_eur),
        max_position_pct: param_f64(conn, MAX_POSITION_PCT, p.max_position_pct),
        fee_fixed_eur: param_f64(conn, FEE_FIXED_EUR, p.fee_fixed_eur),
        fee_pct: param_f64(conn, FEE_PCT, p.fee_pct * 100.0) / 100.0,
        min_opp_score: param_f64(conn, MIN_OPP_SCORE, p.min_opp_score),
        entry_t1_dd: param_f64(conn, ENTRY_T1_DD, p.entry_t1_dd),
        entry_t2_dd: param_f64(conn, ENTRY_T2_DD, p.entry_t2_dd),
        entry_t3_dd: param_f64(conn, ENTRY_T3_DD, p.entry_t3_dd),
        addon_threshold: param_f64(conn, ADDON_THRESHOLD, p.addon_threshold),
        core_min_score: param_f64(conn, CORE_MIN_SCORE, p.core_min_score),
        core_min_dip: param_f64(conn, CORE_MIN_DIP, p.core_min_dip),
        lot_standard_max_pct: param_f64(conn, LOT_STANDARD_MAX_PCT, p.lot_standard_max_pct),
        lot_coarse_max_pct: param_f64(conn, LOT_COARSE_MAX_PCT, p.lot_coarse_max_pct),
        coarse_max_new_lots: param_f64(conn, COARSE_MAX_NEW_LOTS, p.coarse_max_new_lots),
        cooldown_enabled: settings::get(conn, COOLDOWN_ENABLED)
            .map(|v| !v.is_empty() && v != "0")
            .unwrap_or(p.cooldown_enabled),
        opp_cooloff_days: param_i64(conn, OPP_COOLOFF_DAYS, p.opp_cooloff_days),
        core_cooloff_days: param_i64(conn, CORE_COOLOFF_DAYS, p.core_cooloff_days),
        same_side_cooloff_days: param_i64(conn, SAME_SIDE_COOLOFF_DAYS, p.same_side_cooloff_days),
        max_opp_buys: param_i64(conn, MAX_OPP_BUYS, p.max_opp_buys as i64).max(0) as usize,
        max_new_opp_buys: param_i64(conn, MAX_NEW_OPP_BUYS, p.max_new_opp_buys as i64).max(0)
            as usize,
        fallback_wait_days: param_i64(conn, FALLBACK_DAYS, p.fallback_wait_days),
        max_funding_sells: param_i64(conn, MAX_FUNDING_SELLS, p.max_funding_sells as i64).max(0)
            as usize,
        max_funding_turnover_pct: param_f64(
            conn,
            MAX_FUNDING_TURNOVER_PCT,
            p.max_funding_turnover_pct,
        ),
        funding_conviction_bias: param_f64(
            conn,
            FUNDING_CONVICTION_BIAS,
            p.funding_conviction_bias,
        ),
        balance_buffer_eur: param_f64(conn, BALANCE_BUFFER_EUR, p.balance_buffer_eur),
        time_stop_days: param_i64(conn, TIME_STOP_DAYS, p.time_stop_days),
    }
}

/// The last broker-confirmed trade per conid, for the cool-off windows.
fn load_last_trades(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashMap<i32, LastTrade>> {
    let mut stmt = conn.prepare("SELECT conid, side, MAX(filled_at) FROM trades GROUP BY conid")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, i32>(0)?,
            LastTrade {
                buy: row.get::<_, String>(1)? == "buy",
                ts: row.get(2)?,
            },
        ))
    })?;
    Ok(rows.filter_map(|r| r.ok()).collect())
}

/// The average of the last 30 closes per conid, in the listing currency —
/// Sentinel's price-anomaly context. A live price more than 10x that average
/// is an API artifact, not a dip, and blocks the trade.
fn load_closes30_avg(
    conn: &Connection,
) -> rusqlite::Result<std::collections::HashMap<i32, (f64, i64)>> {
    let mut out = std::collections::HashMap::new();
    let mut ids = conn.prepare("SELECT DISTINCT conid FROM price_history")?;
    let conids: Vec<i32> = ids
        .query_map([], |r| r.get(0))?
        .filter_map(|r| r.ok())
        .collect();
    drop(ids);
    for conid in conids {
        let mut stmt = conn.prepare(
            "SELECT AVG(close), COUNT(*) FROM (
                SELECT close FROM price_history WHERE conid = ?1 ORDER BY day DESC LIMIT 30
            )",
        )?;
        let (avg, count): (Option<f64>, i64) =
            stmt.query_row(params![conid], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if let Some(avg) = avg {
            out.insert(conid, (avg, count));
        }
    }
    Ok(out)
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
                let secs = crate::securities::load_all(&conn)?;
                let sec_by_conid: std::collections::HashMap<i32, crate::broker::SecurityDetails> =
                    secs.into_iter().map(|d| (d.conid, d)).collect();
                let timings: std::collections::HashMap<i32, f64> =
                    crate::timings::load_timings(&conn)?
                        .into_iter()
                        .map(|t| (t.conid, t.score))
                        .collect();
                let ratings: std::collections::HashMap<i32, f64> =
                    convictions.iter().map(|c| (c.conid, c.score)).collect();
                let signals: std::collections::HashMap<i32, ContrarianSignal> =
                    crate::history::load_all_signals(&conn)?
                        .into_iter()
                        .map(|s| (s.conid, s.bundle))
                        .collect();
                let states: std::collections::HashMap<i32, PositionState> =
                    load_position_states(&conn)?
                        .into_iter()
                        .map(|s| (s.conid, s))
                        .collect();
                let last_trades = load_last_trades(&conn).unwrap_or_default();
                let closes30 = load_closes30_avg(&conn).unwrap_or_default();
                let stored_prices: std::collections::HashMap<i32, crate::prices::StoredPrice> =
                    crate::prices::load_prices(&conn)?
                        .into_iter()
                        .map(|p| (p.conid, p))
                        .collect();
                let switches = crate::securities::load_switches(&conn).unwrap_or_default();

                // Every name the plan knows: the goal's names plus the holdings.
                let mut conids: std::collections::BTreeSet<i32> =
                    positions.iter().map(|p| p.conid).collect();
                for c in &convictions {
                    if c.ideal_weight.unwrap_or(0.0) > 0.0 {
                        conids.insert(c.conid);
                    }
                }

                let mut entries = Vec::new();
                let mut total = 0.0;
                for conid in conids {
                    let sec = match sec_by_conid.get(&conid) {
                        Some(s) => s,
                        None => continue,
                    };
                    let pos = positions.iter().find(|p| p.conid == conid);
                    let (value_eur, price_listing, currency, quantity, average_cost) = match pos {
                        Some(p) => {
                            let v = crate::fx::to_eur(p.market_value, &p.currency, &rates);
                            (
                                v,
                                Some(p.market_price),
                                p.currency.clone(),
                                p.quantity,
                                p.average_cost,
                            )
                        }
                        None => match stored_prices.get(&conid) {
                            Some(sp) => (
                                crate::fx::to_eur(sp.price, &sp.currency, &rates),
                                Some(sp.price),
                                sp.currency.clone(),
                                0.0,
                                0.0,
                            ),
                            None => (None, None, "EUR".to_string(), 0.0, 0.0),
                        },
                    };
                    let current_value_eur = value_eur.unwrap_or(0.0);
                    if pos.is_some() && value_eur.is_none() {
                        continue; // a holding without a rate is not plannable
                    }
                    if pos.is_some() {
                        total += current_value_eur;
                    }
                    let price_eur =
                        price_listing.and_then(|pl| crate::fx::to_eur(pl, &currency, &rates));
                    let average_cost_eur =
                        crate::fx::to_eur(average_cost, &currency, &rates).unwrap_or(0.0);
                    // Price anomaly: the live price against the last 30 closes.
                    let anomaly_blocked = match (price_listing, closes30.get(&conid)) {
                        (Some(pl), Some((avg, count))) if *count >= 30 && *avg > 0.0 => {
                            pl > 10.0 * avg
                        }
                        _ => false,
                    };
                    let ideal_weight = convictions
                        .iter()
                        .find(|c| c.conid == conid)
                        .and_then(|c| c.ideal_weight)
                        .unwrap_or(0.0);
                    entries.push(Entry {
                        conid,
                        symbol: sec.symbol.clone(),
                        current_value_eur,
                        ideal_weight,
                        timing: timings.get(&conid).copied(),
                        conviction: ratings.get(&conid).copied(),
                        signal: signals.get(&conid).cloned(),
                        price_eur,
                        // The lot to round quantities to: the suggested size
                        // increment (board lot), never finer than the hard
                        // increment — not the price tick, which would leave
                        // fractional share counts IBKR rejects with 10243.
                        hard_increment: crate::securities::effective_step(sec),
                        quantity,
                        average_cost_eur,
                        state: states.get(&conid).cloned().unwrap_or(PositionState {
                            conid,
                            scaleout_stage: 0,
                            tranche_stage: 0,
                            last_entry_ts: None,
                            last_entry_price: None,
                        }),
                        last_trade: last_trades.get(&conid).copied(),
                        anomaly_blocked,
                        allow_buy: switches.get(&conid).map(|s| s.allow_buy).unwrap_or(true),
                        allow_sell: switches.get(&conid).map(|s| s.allow_sell).unwrap_or(true),
                    });
                }
                total += cash_eur;

                let params = params_from(&conn);
                let total_so_far = crate::ideal::portfolio_total(&conn)?;
                let cash_hold = crate::ideal::params_from(&conn).hold_eur(total_so_far);
                let fallback_days = params.fallback_wait_days;

                // The patience clock: starts when a cycle finds nothing
                // timing-eligible, clears the moment one does.
                let stuck = settings::get(&conn, STUCK_SINCE).and_then(|v| v.parse::<i64>().ok());
                let input = PlanInput {
                    total_eur: total,
                    cash_eur,
                    cash_hold_eur: cash_hold,
                    projected_deposits_eur: settings::get(&conn, settings::MONTHLY_DEPOSIT_EUR)
                        .and_then(|v| v.parse::<f64>().ok())
                        .unwrap_or(crate::fire::DEFAULT_MONTHLY_DEPOSIT_EUR)
                        * HORIZON_MONTHS,
                    fallback_due: stuck
                        .map(|t| now - t >= fallback_days * 86_400)
                        .unwrap_or(false),
                    now,
                    params: params.clone(),
                    entries,
                };
                let plan = plan_cycle(&input);
                let has_eligible = plan.buys.iter().any(|b| !b.fallback);
                // The clock only means something when there was money to
                // deploy and nothing was eligible; with no budget there is
                // nothing to wait for, so the clock neither starts nor stops.
                let budget = input.budget_base();
                if budget > 0.0 {
                    if has_eligible {
                        if stuck.is_some() {
                            let _ = settings::set(&conn, STUCK_SINCE, "");
                        }
                    } else if stuck.is_none() {
                        settings::set(&conn, STUCK_SINCE, &now.to_string())?;
                    }
                }

                let tx = conn.transaction()?;
                tx.execute("DELETE FROM planner_plan", [])?;
                tx.execute("DELETE FROM planner_sells", [])?;
                // Sells rank first, then buys: the executor takes rank 1.
                let n_sells = plan.sells.len() as i64;
                for (i, sell) in plan.sells.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO planner_sells (conid, quantity, reason, updated_at, rank)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            sell.conid,
                            sell.quantity,
                            sell.reason.as_str(),
                            now,
                            i as i64 + 1
                        ],
                    )?;
                }
                for (i, buy) in plan.buys.iter().enumerate() {
                    tx.execute(
                        "INSERT INTO planner_plan (conid, amount_eur, fallback, updated_at, quantity, rank, reason)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            buy.conid,
                            buy.amount_eur,
                            buy.fallback as i64,
                            now,
                            buy.quantity,
                            i as i64 + 1 + n_sells,
                            buy.reason
                        ],
                    )?;
                }
                tx.commit()?;
                settings::set(&conn, LAST_RUN, &now.to_string())?;
                println!(
                    "planner_plan: {} sells, {} buys for {:.2} EUR cash (budget {:.2})",
                    plan.sells.len(),
                    plan.buys.len(),
                    cash_eur,
                    budget
                );
                Ok(())
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn entry(conid: i32, value: f64, weight: f64, timing: Option<f64>) -> Entry {
        Entry {
            conid,
            symbol: format!("S{conid}"),
            current_value_eur: value,
            ideal_weight: weight,
            timing,
            conviction: None,
            signal: None,
            price_eur: Some(100.0),
            hard_increment: 1.0,
            quantity: if value > 0.0 { value / 100.0 } else { 0.0 },
            average_cost_eur: 100.0,
            state: PositionState {
                conid,
                scaleout_stage: 0,
                tranche_stage: 0,
                last_entry_ts: None,
                last_entry_price: None,
            },
            last_trade: None,
            anomaly_blocked: false,
            allow_buy: true,
            allow_sell: true,
        }
    }

    pub(super) fn input(entries: Vec<Entry>, cash: f64) -> PlanInput {
        PlanInput {
            total_eur: 10_000.0,
            cash_eur: cash,
            cash_hold_eur: 0.0,
            projected_deposits_eur: 0.0,
            fallback_due: false,
            now: 1_800_000_000,
            params: PlanParams {
                min_trade_eur: 0.0,
                max_position_pct: 100.0,
                ..PlanParams::default()
            },
            entries,
        }
    }

    #[test]
    fn desired_tranche_stage_maps_drawdowns() {
        assert_eq!(desired_tranche_stage(-0.30, -0.10, -0.16, -0.22), 3);
        assert_eq!(desired_tranche_stage(-0.20, -0.10, -0.16, -0.22), 2);
        assert_eq!(desired_tranche_stage(-0.12, -0.10, -0.16, -0.22), 1);
        assert_eq!(desired_tranche_stage(-0.05, -0.10, -0.16, -0.22), 0);
    }

    #[test]
    fn budget_is_cash_only_never_the_projection() {
        // 460 EUR cash, but a 12k projection: the plan may only spend 460.
        // Core sleeve (timing 0.15 < 0.55), no dip -> not timing-eligible, so
        // only the patience stretch can deploy it.
        let e = entry(1, 0.0, 0.5, Some(0.15));
        let mut plan = input(vec![e], 460.0);
        plan.projected_deposits_eur = 12_000.0;
        plan.fallback_due = true; // patience stretch: the convergence buy may go
        let out = plan_cycle(&plan);
        let spent: f64 = out.buys.iter().map(|b| b.amount_eur).sum();
        assert!(spent <= 460.0 + 1e-9, "spent {spent} exceeds cash");
        // no cash at all: no buys, projection notwithstanding
        let mut plan = input(vec![entry(1, 0.0, 0.5, Some(0.9))], 0.0);
        plan.projected_deposits_eur = 12_000.0;
        plan.fallback_due = true;
        assert!(plan_cycle(&plan).buys.is_empty());
    }

    #[test]
    fn overweight_is_never_a_standalone_sell() {
        // 9000 of 10000 in one name whose goal weight is 0.5: no sell planned.
        let out = plan_cycle(&input(vec![entry(1, 9_000.0, 0.5, Some(0.9))], 1_000.0));
        assert!(out.sells.is_empty(), "{:?}", out.sells);
    }

    #[test]
    fn the_whole_gap_floors_into_whole_lots() {
        // Gap 1500 at price 100 with lot 1: 15 shares, exactly.
        let e = entry(1, 0.0, 0.15, Some(0.2)); // core sleeve, but not timing-eligible without a dip
        let mut plan = input(vec![e], 2_000.0);
        plan.fallback_due = true;
        let out = plan_cycle(&plan);
        assert_eq!(out.buys.len(), 1);
        assert_eq!(out.buys[0].quantity, Some(15.0));
        assert_eq!(out.buys[0].amount_eur, 1_500.0);
        assert!(out.buys[0].fallback);
    }

    #[test]
    fn buys_under_the_minimum_trade_value_are_not_placed() {
        // A 300 EUR gap is under the 400 floor: even as the patience buy,
        // it is not placed.
        let plan = input(vec![entry(1, 9_700.0, 1.0, Some(0.2))], 2_000.0);
        let mut plan = plan;
        plan.params.min_trade_eur = 400.0;
        plan.fallback_due = true;
        assert!(plan_cycle(&plan).buys.is_empty());
        // A 4000 gap next to it goes instead.
        let a = entry(1, 9_700.0, 1.0, Some(0.4));
        let b = entry(2, 5_000.0, 0.9, Some(0.3));
        let mut plan = input(vec![a, b], 2_000.0);
        plan.params.min_trade_eur = 400.0;
        plan.fallback_due = true;
        let out = plan_cycle(&plan);
        assert_eq!(out.buys.len(), 1, "{out:?}");
        assert_eq!(
            out.buys[0].conid, 2,
            "the 300 gap is under the floor; the 4000 gap goes"
        );
    }

    #[test]
    fn hard_per_symbol_cap_limits_the_buy() {
        // 25% of 10000 = 2500 max in one name; it holds 0, target weight 0.9
        // (gap 9000): the buy caps at 2500 -> 25 shares at 100.
        let e = entry(1, 0.0, 0.9, Some(0.2));
        let mut plan = input(vec![e], 9_000.0);
        plan.params.max_position_pct = 25.0;
        plan.fallback_due = true;
        plan.params.min_trade_eur = 0.0;
        let out = plan_cycle(&plan);
        assert_eq!(out.buys.len(), 1);
        assert!(
            (out.buys[0].amount_eur - 2_500.0).abs() < 1e-9,
            "{}",
            out.buys[0].amount_eur
        );
        assert_eq!(out.buys[0].quantity, Some(25.0));
    }

    #[test]
    fn opportunity_sleeve_needs_a_tranche_stage() {
        // Score 0.9 -> opportunity sleeve; no signal -> dd 0 -> stage 0 -> no buy.
        let out = plan_cycle(&input(vec![entry(1, 0.0, 0.5, Some(0.9))], 5_000.0));
        assert!(out.buys.is_empty());
        // With a -12% drawdown signal, stage 1 opens the door.
        let mut e = entry(1, 0.0, 0.5, Some(0.9));
        let mut s = crate::contrarian::neutral_signal();
        s.dd252 = -0.12;
        e.signal = Some(s);
        let mut plan = input(vec![e], 5_000.0);
        plan.params.min_trade_eur = 0.0;
        let out = plan_cycle(&plan);
        assert_eq!(out.buys.len(), 1);
        assert_eq!(out.buys[0].reason, "entry_t1");
        assert!(!out.buys[0].fallback);
    }

    #[test]
    fn cooloff_blocks_a_buy_right_after_a_sell() {
        let mut e = entry(1, 0.0, 0.5, Some(0.9));
        let mut s = crate::contrarian::neutral_signal();
        s.dd252 = -0.12;
        e.signal = Some(s);
        e.last_trade = Some(LastTrade {
            buy: false,
            ts: 1_800_000_000 - 3 * 86_400,
        });
        let mut plan = input(vec![e], 5_000.0);
        plan.params.min_trade_eur = 0.0;
        // 3 days after a sell, the 7-day opportunity cool-off blocks the buy.
        assert!(plan_cycle(&plan).buys.is_empty());
        // 8 days after: allowed.
        plan.entries[0].last_trade = Some(LastTrade {
            buy: false,
            ts: 1_800_000_000 - 8 * 86_400,
        });
        assert_eq!(plan_cycle(&plan).buys.len(), 1);
    }

    #[test]
    fn price_anomaly_blocks_the_trade() {
        let mut e = entry(1, 0.0, 0.5, Some(0.9));
        let mut s = crate::contrarian::neutral_signal();
        s.dd252 = -0.12;
        e.signal = Some(s);
        e.anomaly_blocked = true;
        let mut plan = input(vec![e], 5_000.0);
        plan.params.min_trade_eur = 0.0;
        assert!(plan_cycle(&plan).buys.is_empty());
    }

    #[test]
    fn fallback_tries_candidates_in_rank_order_and_keeps_the_min_trade() {
        // Two core names, neither timing-eligible. The higher-scored one is
        // tried first; with a min trade above its gap, the next one goes.
        let a = entry(1, 9_700.0, 1.0, Some(0.4)); // gap 300, higher score
        let b = entry(2, 8_500.0, 0.95, Some(0.3)); // gap 1000, lower score
        let mut plan = input(vec![a, b], 2_000.0);
        plan.params.min_trade_eur = 500.0;
        plan.fallback_due = true;
        let out = plan_cycle(&plan);
        assert_eq!(out.buys.len(), 1);
        assert_eq!(
            out.buys[0].conid, 2,
            "the 300 gap is under the floor; the 1000 gap goes"
        );
        assert!(out.buys[0].fallback);
    }

    #[test]
    fn cash_waterfall_partially_funds_the_first_buy_that_does_not_fit() {
        // One timing-eligible core name with a 3000 gap and a 2000 budget: the
        // buy is scaled down to what fits after the fee — 19 shares, 1900 EUR.
        let mut a = entry(1, 0.0, 0.30, Some(0.5)); // timing 0.5, core (0.5 < 0.55)
        let mut sa = crate::contrarian::neutral_signal();
        sa.dip_score = 0.5; // timing-eligible
        a.signal = Some(sa);
        let mut plan = input(vec![a], 2_000.0);
        plan.params.min_trade_eur = 0.0;
        let out = plan_cycle(&plan);
        assert_eq!(out.buys.len(), 1);
        assert_eq!(out.buys[0].conid, 1);
        assert_eq!(out.buys[0].quantity, Some(19.0));
        assert!((out.buys[0].amount_eur - 1_900.0).abs() < 1e-9);
        assert!(!out.buys[0].fallback);
    }

    #[test]
    fn funding_sells_rotate_an_overweight_holding_to_fund_a_buy() {
        // Buy candidate: name 1 target 5000, current 0 (gap 5000). Budget 1000.
        // Name 2: held 8000, goal weight 0.1 (target 1000) -> overweight 7000,
        // low conviction -> funding sell covers the deficit.
        let mut buy = entry(1, 0.0, 0.5, Some(0.5)); // timing 0.5 -> core, timing-eligible via dip
        let mut s = crate::contrarian::neutral_signal();
        s.dip_score = 0.5;
        buy.signal = Some(s);
        buy.conviction = Some(0.2);
        let mut hold = entry(2, 8_000.0, 0.1, Some(0.1));
        hold.conviction = Some(0.1);
        let plan = input(vec![buy, hold], 1_000.0);
        let mut plan = plan;
        plan.params.min_trade_eur = 0.0;
        let out = plan_cycle(&plan);
        assert!(
            out.sells
                .iter()
                .any(|s| s.conid == 2 && s.reason == SellReason::FundingRotation),
            "{out:?}"
        );
        assert!(out.buys.iter().any(|b| b.conid == 1), "{out:?}");
        // sells rank ahead of buys in the output order
        assert_eq!(out.sells.len() + out.buys.len(), 2);
    }

    #[test]
    fn negative_cash_triggers_a_deficit_sell() {
        let hold = entry(1, 8_000.0, 0.1, Some(0.1));
        let plan = input(vec![hold], -500.0);
        let out = plan_cycle(&plan);
        assert!(
            out.sells
                .iter()
                .any(|s| s.reason == SellReason::CashDeficit),
            "{out:?}"
        );
    }

    #[test]
    fn forced_exits_only_for_the_opportunity_sleeve() {
        // +10% gain, stage 0: scale-out fires only when the timing score clears 0.55.
        let mut e = entry(1, 1_000.0, 0.1, Some(0.9));
        e.average_cost_eur = 100.0;
        e.price_eur = Some(110.0);
        e.quantity = 10.0;
        let out = plan_cycle(&input(vec![e.clone()], 0.0));
        assert_eq!(out.sells.len(), 1);
        assert_eq!(out.sells[0].reason, SellReason::Scaleout10);
        assert!((out.sells[0].quantity - 3.0).abs() < 1e-9);
        // core sleeve: no forced exit
        let mut e2 = e.clone();
        e2.timing = Some(0.1);
        assert!(plan_cycle(&input(vec![e2], 0.0)).sells.is_empty());
    }

    #[test]
    fn scaleout_stages_and_precedence() {
        let mk = |conid: i32, price: f64, stage: i64| {
            let mut e = entry(conid, 1_000.0, 0.1, Some(0.9));
            e.average_cost_eur = 100.0;
            e.price_eur = Some(price);
            e.quantity = 10.0;
            e.state.scaleout_stage = stage;
            e
        };
        let out = plan_cycle(&input(vec![mk(1, 120.0, 1)], 0.0));
        assert_eq!(out.sells[0].reason, SellReason::Scaleout18);
        let out = plan_cycle(&input(vec![mk(2, 120.0, 0)], 0.0));
        assert_eq!(
            out.sells[0].reason,
            SellReason::Scaleout10,
            "T1 precedes T2 at stage 0"
        );
        assert!(plan_cycle(&input(vec![mk(3, 120.0, 2)], 0.0))
            .sells
            .is_empty());
    }

    #[test]
    fn momentum_rollover_and_time_stop() {
        let now = 1_800_000_000;
        // rollover: stage 1, gain, mom20 < mom60
        let mut e = entry(1, 1_050.0, 0.1, Some(0.9));
        e.average_cost_eur = 100.0;
        e.price_eur = Some(105.0);
        e.quantity = 10.0;
        e.state.scaleout_stage = 1;
        let mut s = crate::contrarian::neutral_signal();
        s.mom20 = -0.05;
        s.mom60 = 0.02;
        e.signal = Some(s);
        let mut plan = input(vec![e], 0.0);
        plan.now = now;
        let out = plan_cycle(&plan);
        assert_eq!(out.sells[0].reason, SellReason::MomentumRollover);
        assert!((out.sells[0].quantity - 10.0).abs() < 1e-9);
        // time-stop: 91 days since entry, gain < 10%
        let mut e = entry(2, 1_050.0, 0.1, Some(0.9));
        e.average_cost_eur = 100.0;
        e.price_eur = Some(105.0);
        e.quantity = 10.0;
        e.state.scaleout_stage = 2;
        e.state.last_entry_ts = Some(now - 91 * 86_400);
        let mut plan = input(vec![e], 0.0);
        plan.now = now;
        let out = plan_cycle(&plan);
        assert_eq!(out.sells[0].reason, SellReason::TimeStop);
    }

    #[test]
    fn opportunity_buy_throttle_keeps_one_per_cycle() {
        // Two opportunity names with tranche signals; only the best-ranked buys.
        let mk = |conid: i32, opp: f64| {
            let mut e = entry(conid, 0.0, 0.2, Some(opp));
            let mut s = crate::contrarian::neutral_signal();
            s.dd252 = -0.12;
            e.signal = Some(s);
            e
        };
        let plan = input(vec![mk(1, 0.9), mk(2, 0.8)], 20_000.0);
        let mut plan = plan;
        plan.params.min_trade_eur = 0.0;
        let out = plan_cycle(&plan);
        let opp_buys = out
            .buys
            .iter()
            .filter(|b| b.reason.starts_with("entry_t"))
            .count();
        assert_eq!(opp_buys, 1, "{out:?}");
    }

    #[test]
    fn priority_blend_matches_sentinel() {
        // w = 25%: buy multiplier 1 - w + 2ws; sell 1 + w - 2ws.
        assert!((calculate_priority(true, 1000.0, 0.5) - 1000.0).abs() < 1e-9);
        assert!((calculate_priority(true, 1000.0, 1.0) - 1250.0).abs() < 1e-9);
        assert!((calculate_priority(true, 1000.0, 0.0) - 750.0).abs() < 1e-9);
        assert!((calculate_priority(false, 1000.0, 0.0) - 1250.0).abs() < 1e-9);
        assert!((calculate_priority(false, 1000.0, 1.0) - 750.0).abs() < 1e-9);
    }

    #[test]
    fn high_conviction_holdings_are_not_funding_sources() {
        // The funding cap is the best funded buy's conviction: a holding
        // rated above it stays put even when it is the overweight one.
        let mut buy = entry(1, 0.0, 0.5, Some(0.5));
        buy.conviction = Some(0.9);
        let mut s = crate::contrarian::neutral_signal();
        s.dip_score = 0.5;
        buy.signal = Some(s);
        let mut hold = entry(2, 8_000.0, 0.1, Some(0.1));
        hold.conviction = Some(0.95);
        let mut plan = input(vec![buy, hold], 1_000.0);
        plan.params.min_trade_eur = 0.0;
        let out = plan_cycle(&plan);
        assert!(
            !out.sells
                .iter()
                .any(|s| s.reason == SellReason::FundingRotation),
            "{out:?}"
        );
        assert!(out.buys.iter().any(|b| b.conid == 1), "{out:?}");
    }

    #[test]
    fn timing_is_neutral_when_the_pipeline_has_no_row() {
        // A name the timing pipeline has not judged yet is neutral for
        // ordering: 0.5 sorts in the middle, and lands in the core sleeve.
        let e = entry(1, 0.0, 0.5, None);
        assert!((e.timing() - 0.5).abs() < 1e-12);
        assert_eq!(e.sleeve(&PlanParams::default()), Sleeve::Core);
    }

    #[test]
    fn sleeve_follows_the_timing_score() {
        let p = PlanParams::default();
        assert_eq!(
            entry(1, 0.0, 0.5, Some(0.6)).sleeve(&p),
            Sleeve::Opportunity
        );
        assert_eq!(entry(1, 0.0, 0.5, Some(0.4)).sleeve(&p), Sleeve::Core);
    }

    #[test]
    fn conviction_reads_the_research_rating() {
        // The gate reads the convictions table, not the opportunity score.
        assert!((entry(1, 0.0, 0.5, None).conviction() - 0.5).abs() < 1e-12);
        let mut e = entry(1, 0.0, 0.5, Some(0.9));
        e.conviction = Some(0.7);
        assert!((e.conviction() - 0.7).abs() < 1e-12);
    }

    #[test]
    fn buy_rank_puts_the_higher_timing_score_first_when_budget_fits_one() {
        // Two opportunity names, one tranche stage each, one budget: the
        // better-timed one takes it. The symbol tie-break would pick the
        // other if the score key stopped varying.
        let sig = || {
            let mut s = crate::contrarian::neutral_signal();
            s.dd252 = -0.12;
            s
        };
        let mut a = entry(2, 0.0, 0.3, Some(0.9));
        a.signal = Some(sig());
        let mut b = entry(1, 0.0, 0.3, Some(0.6));
        b.signal = Some(sig());
        let mut plan = input(vec![a, b], 600.0);
        plan.params.min_trade_eur = 0.0;
        let out = plan_cycle(&plan);
        assert_eq!(out.buys.len(), 1, "{out:?}");
        assert_eq!(out.buys[0].conid, 2, "{out:?}");
    }

    #[test]
    fn prune_removes_the_dead_blend_keys_and_nothing_else() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::settings::ensure_schema(&conn).unwrap();
        crate::settings::set(&conn, "planner_timing_contrarian_weight", "0.5").unwrap();
        crate::settings::set(&conn, "planner_priority_contrarian_weight_pct", "25").unwrap();
        crate::settings::set(&conn, "planner_min_trade_value", "300").unwrap();
        prune_removed_settings(&conn).unwrap();
        prune_removed_settings(&conn).unwrap(); // idempotent
        let keys: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT key FROM settings ORDER BY key")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(|k| k.unwrap())
                .collect()
        };
        assert_eq!(keys, vec!["planner_min_trade_value".to_string()]);
    }
}

#[cfg(test)]
mod switch_tests {
    use super::tests::{entry, input};
    use super::*;

    #[test]
    fn allow_buy_off_blocks_the_buy() {
        let mut e = entry(1, 0.0, 0.5, Some(0.9));
        let mut s = crate::contrarian::neutral_signal();
        s.dd252 = -0.12;
        e.signal = Some(s);
        e.allow_buy = false;
        let mut plan = input(vec![e], 5_000.0);
        plan.params.min_trade_eur = 0.0;
        assert!(plan_cycle(&plan).buys.is_empty());
    }

    #[test]
    fn allow_sell_off_blocks_exits_and_funding() {
        // Opportunity sleeve, +10%: the scale-out would fire — unless selling
        // is switched off.
        let mut e = entry(1, 1_000.0, 0.1, Some(0.9));
        e.average_cost_eur = 100.0;
        e.price_eur = Some(110.0);
        e.quantity = 10.0;
        e.allow_sell = false;
        assert!(plan_cycle(&input(vec![e], 0.0)).sells.is_empty());
        // And an overweight holding is not sold as a funding source either.
        let mut buy = entry(2, 0.0, 0.5, Some(0.2));
        let mut sb = crate::contrarian::neutral_signal();
        sb.dip_score = 0.5;
        buy.signal = Some(sb);
        buy.conviction = Some(0.2);
        let mut hold = entry(3, 8_000.0, 0.1, Some(0.1));
        hold.allow_sell = false;
        let mut plan = input(vec![buy, hold], 1_000.0);
        plan.params.min_trade_eur = 0.0;
        let out = plan_cycle(&plan);
        assert!(
            out.sells.is_empty(),
            "no funding sell when allow_sell is off: {out:?}"
        );
    }
}

#[cfg(test)]
mod waterfall_scaling_tests {
    use super::tests::{entry, input};
    use super::*;

    /// The fractional-lot scenario: the top-ranked buy's whole gap (€1,894) exceeds the
    /// €460.45 budget. With fractional (0.0001) lots the planner must scale
    /// the buy down to what fits — fixed fee included — not skip it.
    #[test]
    fn a_too_big_top_buy_is_scaled_down_to_the_budget_not_skipped() {
        let mut sa = crate::contrarian::neutral_signal();
        sa.dip_score = 0.5;
        // planning total 10000: force the gap via weight
        let mut e = {
            let mut x = entry(1, 797.10, 0.2691, Some(0.5)); // target 2691, gap 1894
            x.price_eur = Some(797.10);
            x.hard_increment = 0.0001;
            x.signal = Some(sa.clone());
            x
        };
        e.ideal_weight = 0.2691;
        let mut plan = input(vec![e], 460.45);
        plan.params.min_trade_eur = 400.0;
        let out = plan_cycle(&plan);
        assert_eq!(out.buys.len(), 1, "{out:?}");
        let b = &out.buys[0];
        // desired = (460.45 - 2) / 1.002 = 457.53 -> 0.5741 shares at 797.10
        let qty = b.quantity.unwrap();
        assert!((qty - 0.5741).abs() < 0.001, "qty {qty}");
        assert!((b.amount_eur - qty * 797.10).abs() < 1e-6);
        assert!(
            b.amount_eur >= 400.0,
            "still above the min trade: {}",
            b.amount_eur
        );
        // and the whole cost fits the budget
        let cost = b.amount_eur + 2.0 + b.amount_eur * 0.002;
        assert!(cost <= 460.45 + 1e-9, "cost {cost} exceeds budget");
    }

    /// Sentinel's `if not final_buys: return base_sells`: when the waterfall
    /// cannot fund any buy (here the scaled buy lands under the min trade),
    /// the funding sells that were raised for it are dropped again — a
    /// rotation with no buy to fund is not a trade.
    #[test]
    fn funding_sells_are_dropped_when_no_buy_survives() {
        let mut sa = crate::contrarian::neutral_signal();
        sa.dip_score = 0.5;
        // buy: gap 9000 (weight 0.9 of 10000), price 100 -> 90 whole shares
        let mut buy = entry(1, 0.0, 0.9, Some(0.5)); // timing 0.5 -> core, timing-eligible
        buy.signal = Some(sa);
        // holding: overweight (8000 vs target 1000), low conviction ->
        // would be the funding source
        let mut hold = entry(2, 8_000.0, 0.1, Some(0.1));
        hold.conviction = Some(0.1);
        let mut plan = input(vec![buy, hold], 1_000.0);
        // after the 7000 funding sell the scaled buy would be ~7900 EUR,
        // under this min trade -> no buy survives
        plan.params.min_trade_eur = 8_500.0;
        let out = plan_cycle(&plan);
        assert!(out.buys.is_empty(), "{out:?}");
        assert!(
            !out.sells
                .iter()
                .any(|s| s.reason == SellReason::FundingRotation),
            "funding sell must be dropped when no buy survives: {out:?}"
        );
    }

    /// Overweight for funding rotation is measured against the *projected*
    /// planning total (today + 12 months of deposits), not today's portfolio.
    /// Sentinel: overweight_value = eur_value - target_alloc * planning_value.
    #[test]
    fn funding_overweight_is_measured_against_the_planning_projection() {
        let mut sa = crate::contrarian::neutral_signal();
        sa.dip_score = 0.5;
        let mk = |projected: f64| {
            let mut buy = entry(1, 0.0, 0.5, Some(0.5));
            buy.signal = Some(sa.clone());
            // holding: 9000 vs weight 0.5 — overweight by 4000 against today's
            // 10000 portfolio, but *under* the 10000 target once the 10000 of
            // projected deposits are included (planning total 20000)
            let mut hold = entry(2, 9_000.0, 0.5, Some(0.1));
            hold.conviction = Some(0.1);
            let mut plan = input(vec![buy, hold], 1_000.0);
            plan.projected_deposits_eur = projected;
            plan.params.min_trade_eur = 0.0;
            plan
        };
        // against the projection: not overweight -> no funding sell
        let out = plan_cycle(&mk(10_000.0));
        assert!(out.buys.iter().any(|b| b.conid == 1), "{out:?}");
        assert!(
            !out.sells
                .iter()
                .any(|s| s.reason == SellReason::FundingRotation),
            "overweight must be measured vs the planning total: {out:?}"
        );
        // control: with no projection the same holding is overweight -> sell
        let out = plan_cycle(&mk(0.0));
        assert!(
            out.sells
                .iter()
                .any(|s| s.conid == 2 && s.reason == SellReason::FundingRotation),
            "{out:?}"
        );
    }

    /// Every stored reason tag becomes prose; unknown tags pass through.
    #[test]
    fn humanize_reason_covers_every_known_tag() {
        for (tag, label) in [
            ("scaleout_10", SellReason::Scaleout10.label()),
            ("scaleout_18", SellReason::Scaleout18.label()),
            ("exit_momentum", SellReason::MomentumRollover.label()),
            ("time_stop_rotation", SellReason::TimeStop.label()),
            ("funding_rotation_sell", SellReason::FundingRotation.label()),
            ("cash_deficit_repair", SellReason::CashDeficit.label()),
        ] {
            assert_eq!(humanize_reason(tag), label, "sell tag {tag}");
            assert!(!label.is_empty());
        }
        assert!(humanize_reason("entry_t3").contains("tranche 3"));
        assert!(humanize_reason("entry_t1").contains("tranche 1"));
        assert!(humanize_reason("rebalance_buy").contains("rebalance"));
        assert!(humanize_reason("convergence_fallback").contains("fallback"));
        // unknown text is shown as-is, never dropped
        assert_eq!(humanize_reason("something_new"), "something_new");
    }
}
