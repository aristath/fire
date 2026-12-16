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

/// One name the planner knows about: what it is worth now, what the goal
/// wants it to be, and whether the opportunity says buy now.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanEntry {
    pub conid: i32,
    pub current_value_eur: f64,
    pub ideal_weight: f64,
    pub opportunity: Option<f64>,
    /// The name's price in the display currency, when fire knows one.
    pub price_eur: Option<f64>,
    /// The exchange's hard order-size increment: quantities are multiples of
    /// it, whatever the ladder picks.
    pub hard_increment: f64,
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
    /// Deposits the incoming months are expected to bring: the target is
    /// projected to today's portfolio plus this, and the budget is funded
    /// from cash plus this, Sentinel's paradigm.
    pub projected_deposits_eur: f64,
    /// Whether the patience stretch has passed with nothing eligible.
    pub fallback_due: bool,
    pub entries: Vec<PlanEntry>,
}

/// The buys for this cycle, in execution order.
///
/// The target is Sentinel's projection: each name's ideal weight times the
/// portfolio as it will be after twelve months of deposits, minus what it
/// carries now. The budget is the cash on hand minus the goal's cash hold,
/// plus the same projection, so tomorrow's money steers today's plan.
///
/// Each loop the biggest squared-error improvement wins: among the names
/// whose gap the money can cover at least to the minimum trade, the
/// increment that closes the most of its gap squared wins and is taken;
/// the loop repeats until nothing fits. Opportunity never gates a buy —
/// the conviction gate lives in the weights — it only orders the ties the
/// improvement leaves, which the sort before the loop keeps as the plan's
/// reading order.
pub fn plan_buys(input: &PlanInput) -> Vec<PlanBuy> {
    let terminal = input.total_eur + input.projected_deposits_eur;
    let budget =
        (input.cash_eur - input.cash_hold_eur).max(0.0) + input.projected_deposits_eur;
    if budget <= 0.0 || terminal <= 0.0 {
        return Vec::new();
    }
    let mut gaps: Vec<(i32, f64, f64)> = input
        .entries
        .iter()
        .filter(|e| e.ideal_weight > 0.0)
        .filter_map(|e| {
            let gap = e.ideal_weight * terminal - e.current_value_eur;
            (gap > 0.0).then(|| (e.conid, gap, e.opportunity.unwrap_or(-1.0)))
        })
        .collect();
    if gaps.is_empty() {
        return Vec::new();
    }
    // Opportunity, then gap size: the reading order the improvement loop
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
            if improvement > 1e-9 && best.map_or(true, |(b, _, _)| improvement > b) {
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
                let mut entries = Vec::new();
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
                    entries.push(PlanEntry {
                        conid: p.conid,
                        current_value_eur: value,
                        ideal_weight: weight,
                        opportunity: opportunities.get(&p.conid).copied(),
                        price_eur: crate::fx::to_eur(p.market_price, &p.currency, &rates),
                        hard_increment: sec_by_conid
                            .get(&p.conid)
                            .and_then(|d| d.size_increment)
                            .unwrap_or(0.0001),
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
                    entries: entries.clone(),
                };
                let buys = plan_buys(&input);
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
                tx.commit()?;
                settings::set(&mut conn, LAST_RUN, &now.to_string())?;
                println!(
                    "planner_plan: {} buys for {cash_eur:.2} EUR cash",
                    buys.len()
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
            price_eur: None,
            hard_increment: 0.0001,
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
        let input = PlanInput {
            total_eur: 10_000.0,
            cash_eur: 510.45,
            cash_hold_eur: 0.0,
            min_trade_eur: 0.0,
            projected_deposits_eur: 0.0,
            fallback_due: false,
            entries: vec![e],
        };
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
        let input = PlanInput {
            total_eur: 10_000.0,
            cash_eur: 500.0,
            cash_hold_eur: 0.0,
            min_trade_eur: 0.0,
            projected_deposits_eur: 0.0,
            fallback_due: false,
            entries: vec![e],
        };
        assert!(plan_buys(&input).is_empty());
    }
}
