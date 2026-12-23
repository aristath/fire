use super::constants::*;
use crate::contrarian::ContrarianSignal;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PlanParams {
    pub min_trade_eur: f64,
    pub max_position_pct: f64,
    pub fee_fixed_eur: f64,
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
    pub max_funding_position_pct: f64,
    pub funding_conviction_bias: f64,
    pub funding_conviction_floor: f64,
    pub balance_buffer_eur: f64,
    pub time_stop_days: i64,
    pub scaleout_max_timing: f64,
    pub scaleout_gain_1_pct: f64,
    pub scaleout_gain_2_pct: f64,
    pub scaleout_tranche_pct: f64,
    pub time_stop_max_gain_pct: f64,
    pub manual_timing_step: f64,
    pub manual_weight_step: f64,
    pub manual_sell_step: f64,
    pub coarse_stack_score: f64,
    pub priority_score_weight_pct: f64,
    pub horizon_months: f64,
    pub anomaly_multiple: f64,
    pub anomaly_window_days: i64,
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
            max_funding_position_pct: DEFAULT_MAX_FUNDING_POSITION_PCT,
            funding_conviction_bias: DEFAULT_FUNDING_CONVICTION_BIAS,
            funding_conviction_floor: DEFAULT_FUNDING_CONVICTION_FLOOR,
            balance_buffer_eur: DEFAULT_BALANCE_BUFFER_EUR,
            time_stop_days: DEFAULT_TIME_STOP_DAYS,
            scaleout_max_timing: DEFAULT_SCALEOUT_MAX_TIMING,
            scaleout_gain_1_pct: DEFAULT_SCALEOUT_GAIN_1_PCT,
            scaleout_gain_2_pct: DEFAULT_SCALEOUT_GAIN_2_PCT,
            scaleout_tranche_pct: DEFAULT_SCALEOUT_TRANCHE_PCT,
            time_stop_max_gain_pct: DEFAULT_TIME_STOP_MAX_GAIN_PCT,
            manual_timing_step: DEFAULT_MANUAL_TIMING_STEP,
            manual_weight_step: DEFAULT_MANUAL_WEIGHT_STEP,
            manual_sell_step: DEFAULT_MANUAL_SELL_STEP,
            coarse_stack_score: DEFAULT_COARSE_STACK_SCORE,
            priority_score_weight_pct: DEFAULT_PRIORITY_SCORE_WEIGHT_PCT,
            horizon_months: DEFAULT_HORIZON_MONTHS,
            anomaly_multiple: DEFAULT_ANOMALY_MULTIPLE,
            anomaly_window_days: DEFAULT_ANOMALY_WINDOW_DAYS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sleeve {
    Opportunity,
    Core,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LastTrade {
    pub buy: bool,
    pub ts: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub conid: i32,
    pub symbol: String,
    pub current_value_eur: f64,
    pub ideal_weight: f64,
    pub timing: Option<f64>,
    pub conviction: Option<f64>,
    pub signal: Option<ContrarianSignal>,
    pub price_eur: Option<f64>,
    pub hard_increment: f64,
    pub quantity: f64,
    pub average_cost_eur: f64,
    pub state: PositionState,
    pub last_trade: Option<LastTrade>,
    pub anomaly_blocked: bool,
    pub allow_buy: bool,
    pub allow_sell: bool,
    pub manual_bias: f64,
}

impl Entry {
    pub fn timing(&self) -> f64 {
        self.timing.unwrap_or(0.5).clamp(0.0, 1.0)
    }
    pub fn sleeve(&self, p: &PlanParams) -> Sleeve {
        if self.timing() >= p.min_opp_score {
            Sleeve::Opportunity
        } else {
            Sleeve::Core
        }
    }
    pub fn conviction(&self) -> f64 {
        self.conviction.unwrap_or(0.5).clamp(0.0, 1.0)
    }
    pub fn lot(&self) -> f64 {
        if self.hard_increment > 0.0 {
            self.hard_increment
        } else {
            1.0
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanInput {
    pub total_eur: f64,
    pub cash_eur: f64,
    pub cash_hold_eur: f64,
    pub projected_deposits_eur: f64,
    pub fallback_due: bool,
    pub now: i64,
    pub params: PlanParams,
    pub entries: Vec<Entry>,
}

impl PlanInput {
    pub fn planning_total(&self) -> f64 {
        let projected = self.total_eur + self.projected_deposits_eur.max(0.0);
        if projected > 0.0 {
            projected
        } else {
            self.total_eur
        }
    }
    pub fn budget_base(&self) -> f64 {
        (self.cash_eur - self.cash_hold_eur).max(0.0)
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlanBuy {
    pub conid: i32,
    pub amount_eur: f64,
    pub quantity: Option<f64>,
    pub fallback: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanOutput {
    pub buys: Vec<PlanBuy>,
    pub sells: Vec<PlanSell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LotClass {
    Standard,
    Coarse,
    Jumbo,
}

#[derive(Debug, Clone)]
pub struct BuyRec {
    pub conid: i32,
    pub symbol: String,
    pub qty: f64,
    pub value_eur: f64,
    pub price_eur: f64,
    pub lot: f64,
    pub score: f64,
    pub rec_conviction: f64,
    pub gap_ratio: f64,
    pub sleeve: Sleeve,
    pub timing_eligible: bool,
    pub is_new: bool,
    pub manual: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PositionState {
    pub conid: i32,
    pub scaleout_stage: i64,
    pub tranche_stage: i64,
    pub last_entry_ts: Option<i64>,
    pub last_entry_price: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SellReason {
    Scaleout10,
    Scaleout18,
    MomentumRollover,
    TimeStop,
    FundingRotation,
    CashDeficit,
    Manual,
}

impl SellReason {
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
            SellReason::Manual => "manual sell — your declared intent",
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
            SellReason::Manual => "manual_sell",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "scaleout_10" => Some(SellReason::Scaleout10),
            "scaleout_18" => Some(SellReason::Scaleout18),
            "exit_momentum" => Some(SellReason::MomentumRollover),
            "time_stop_rotation" => Some(SellReason::TimeStop),
            "funding_rotation_sell" => Some(SellReason::FundingRotation),
            "cash_deficit_repair" => Some(SellReason::CashDeficit),
            "manual_sell" => Some(SellReason::Manual),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PlanSell {
    pub conid: i32,
    pub quantity: f64,
    pub reason: SellReason,
    pub value_eur: f64,
    pub priority: f64,
}

#[derive(Debug, Clone)]
pub struct PlannedBuy {
    pub rec: BuyRec,
    pub qty: f64,
    pub value_eur: f64,
    pub fallback: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredPlanBuy {
    pub conid: i32,
    pub symbol: String,
    pub amount_eur: f64,
    pub quantity: Option<f64>,
    pub fallback: bool,
    pub reason: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredPlanSell {
    pub conid: i32,
    pub symbol: String,
    pub quantity: f64,
    pub reason: SellReason,
    pub updated_at: i64,
}
