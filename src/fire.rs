pub const EXPENSE_MULTIPLE: f64 = 25.0;

pub const HORIZON_MONTHS: i64 = 600;

pub const DEFAULT_MONTHLY_DEPOSIT_EUR: f64 = 500.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireInputs {
    pub current_value_eur: f64,
    pub monthly_deposit_eur: f64,
    pub monthly_expenses_eur: f64,
    pub inflation_pct: f64,
    pub return_pct: f64,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct FirePlan {
    pub current_target_eur: f64,
    pub reached: bool,
    pub months_ahead: Option<i64>,
    pub value_at_reach_eur: Option<f64>,
    pub target_at_reach_eur: Option<f64>,
    pub monthly_withdrawal_eur: Option<f64>,
    pub monthly_income_today_eur: Option<f64>,
}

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
        i.current_value_eur = 1_000_000.0;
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
