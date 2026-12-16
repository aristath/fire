//! FIRE feasibility: can this portfolio fund the stated expenses forever?
//!
//! The functionality is Sentinel's `fire-calculator.js`, ported: the target is
//! 25× annual expenses (a 4% withdrawal rate), expenses grow with inflation to
//! the month the target is reached, and the portfolio grows monthly at the
//! assumed return with the monthly deposit added. The monthly contribution is
//! an editable assumption here — Sentinel derived it from rolling deposit
//! history; fire has no cash-flow history yet, so the user states it.
//!
//! One honest limit carries over: if the portfolio grows no faster than
//! inflation and the funding ratio has already turned down, no fixed
//! contribution can recover later — the plan says "not reached" instead of
//! looping forever.

/// The withdrawal-rate multiple: 4% withdrawn per year means 25× annual
/// expenses is the target capital.
pub const EXPENSE_MULTIPLE: f64 = 25.0;

/// Six hundred months of looking. Beyond fifty years the answer is "not
/// reached" for any honest purpose.
pub const HORIZON_MONTHS: i64 = 600;

/// The assumptions and the current picture a plan is computed from.
/// The monthly contribution fire starts with, euros, before the user states
/// their own.
pub const DEFAULT_MONTHLY_DEPOSIT_EUR: f64 = 500.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireInputs {
    /// Portfolio value today, in the display currency.
    pub current_value_eur: f64,
    /// What the user adds every month, editable.
    pub monthly_deposit_eur: f64,
    /// What the household spends every month in retirement, in today's money,
    /// editable.
    pub monthly_expenses_eur: f64,
    /// Annual inflation assumed over the horizon, percent, editable.
    pub inflation_pct: f64,
    /// Annual portfolio return assumed over the horizon, percent, editable.
    pub return_pct: f64,
}

/// The computed feasibility picture.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct FirePlan {
    /// 25× annual expenses in today's money.
    pub current_target_eur: f64,
    /// Whether the horizon contains a month where value ≥ target.
    pub reached: bool,
    /// Months from today to the reach month; null when not reached.
    pub months_ahead: Option<i64>,
    /// Portfolio value in the reach month.
    pub value_at_reach_eur: Option<f64>,
    /// The inflation-adjusted target in the reach month.
    pub target_at_reach_eur: Option<f64>,
    /// 4% of the reach target, per month.
    pub monthly_withdrawal_eur: Option<f64>,
    /// That monthly income expressed in today's money.
    pub monthly_income_today_eur: Option<f64>,
}

/// Compute the plan. Pure: same inputs, same answer, no clock and no broker.
pub fn fire_plan(inputs: &FireInputs) -> FirePlan {
    let monthly_growth = (1.0 + inputs.return_pct / 100.0).powf(1.0 / 12.0) - 1.0;
    let monthly_inflation = (1.0 + inputs.inflation_pct / 100.0).powf(1.0 / 12.0);
    let annual_expenses = inputs.monthly_expenses_eur * 12.0;
    let current_target = annual_expenses * EXPENSE_MULTIPLE;

    let empty = FirePlan {
        current_target_eur: current_target,
        reached: false,
        months_ahead: None,
        value_at_reach_eur: None,
        target_at_reach_eur: None,
        monthly_withdrawal_eur: None,
        monthly_income_today_eur: None,
    };
    if inputs.monthly_expenses_eur <= 0.0 {
        return empty;
    }

    // Funded now: today's value already covers today's target.
    if inputs.current_value_eur >= current_target {
        return FirePlan {
            current_target_eur: current_target,
            reached: true,
            months_ahead: Some(0),
            value_at_reach_eur: Some(inputs.current_value_eur),
            target_at_reach_eur: Some(current_target),
            monthly_withdrawal_eur: Some(current_target * 0.04 / 12.0),
            monthly_income_today_eur: Some(current_target * 0.04 / 12.0),
        };
    }

    let mut value = inputs.current_value_eur.max(0.0);
    let mut previous_ratio = value / current_target;
    for month in 1..=HORIZON_MONTHS {
        value = (value * (1.0 + monthly_growth) + inputs.monthly_deposit_eur).max(0.0);
        let target = annual_expenses * EXPENSE_MULTIPLE * monthly_inflation.powi(month as i32);
        if value >= target {
            let monthly_income = value * 0.04 / 12.0;
            return FirePlan {
                current_target_eur: current_target,
                reached: true,
                months_ahead: Some(month),
                value_at_reach_eur: Some(value),
                target_at_reach_eur: Some(target),
                monthly_withdrawal_eur: Some(monthly_income),
                monthly_income_today_eur: Some(
                    monthly_income / monthly_inflation.powi(month as i32),
                ),
            };
        }
        // The single possible peak has passed: growth no faster than inflation
        // and the ratio falling means no fixed contribution recovers later.
        let ratio = value / target;
        if 1.0 + monthly_growth <= monthly_inflation && ratio <= previous_ratio {
            break;
        }
        previous_ratio = ratio;
    }
    empty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> FireInputs {
        FireInputs {
            current_value_eur: 20_000.0,
            monthly_deposit_eur: 500.0,
            monthly_expenses_eur: 2_000.0,
            inflation_pct: 2.0,
            return_pct: 7.0,
        }
    }

    #[test]
    fn funded_now_when_today_value_covers_today_target() {
        let mut i = inputs();
        i.current_value_eur = 1_000_000.0; // 25 × 24k = 600k target
        let plan = fire_plan(&i);
        assert!(plan.reached);
        assert_eq!(plan.months_ahead, Some(0));
        assert_eq!(plan.current_target_eur, 600_000.0);
    }

    #[test]
    fn reached_later_with_deposits_and_growth() {
        let plan = fire_plan(&inputs());
        assert!(plan.reached);
        let months = plan.months_ahead.unwrap();
        assert!(months > 0 && months < HORIZON_MONTHS);
        // The reach-month value covers the reach-month target, and the
        // today-money income is smaller than the reach-month income.
        assert!(plan.value_at_reach_eur.unwrap() >= plan.target_at_reach_eur.unwrap());
        assert!(plan.monthly_income_today_eur.unwrap() < plan.monthly_withdrawal_eur.unwrap());
    }

    #[test]
    fn not_reached_when_growth_loses_to_inflation() {
        let mut i = inputs();
        i.monthly_deposit_eur = 0.0;
        i.return_pct = 0.0;
        i.inflation_pct = 5.0;
        let plan = fire_plan(&i);
        assert!(!plan.reached);
        assert_eq!(plan.months_ahead, None);
    }

    #[test]
    fn zero_expenses_yields_no_plan() {
        let mut i = inputs();
        i.monthly_expenses_eur = 0.0;
        let plan = fire_plan(&i);
        assert!(!plan.reached);
        assert_eq!(plan.current_target_eur, 0.0);
    }
}
