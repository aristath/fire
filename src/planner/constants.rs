pub const INTERVAL_VALUE: &str = "planner_interval_value";
pub const INTERVAL_UNIT: &str = "planner_interval_unit";
pub const LAST_RUN: &str = "planner_last_run";

pub const DEFAULT_INTERVAL_VALUE: i64 = 24;
pub const DEFAULT_INTERVAL_UNIT: &str = "hours";

pub const UNITS: [(&str, i64); 3] = [("seconds", 1), ("minutes", 60), ("hours", 3600)];

pub const DEFAULT_INTERVAL_UNIT_MULT: i64 = 3600;

pub const HORIZON_MONTHS: f64 = 12.0;
pub const FALLBACK_DAYS: &str = "planner_fallback_days";
pub const STUCK_SINCE: &str = "planner_stuck_since";

pub const TIME_STOP_DAYS: &str = "planner_time_stop_days";
pub const DEFAULT_TIME_STOP_DAYS: i64 = 90;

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
pub const SCALEOUT_MAX_TIMING: &str = "planner_scaleout_max_timing";
pub const DEFAULT_SCALEOUT_MAX_TIMING: f64 = 0.60;

pub const MANUAL_DECAY_MONTHS: &str = "planner_manual_decay_months";
pub const DEFAULT_MANUAL_DECAY_MONTHS: i64 = 5;
pub const MANUAL_TIMING_STEP: f64 = 0.05;
pub const MANUAL_WEIGHT_STEP: f64 = 0.01;
pub const MANUAL_SELL_STEP: f64 = 0.10;
pub const COARSE_STACK_SCORE: f64 = 0.8;

pub const PRIORITY_SCORE_WEIGHT_PCT: f64 = 25.0;
