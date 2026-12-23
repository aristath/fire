use super::constants::*;
use super::logic::*;
use super::storage::*;
use super::types::*;
use crate::contrarian::ContrarianSignal;
use crate::scheduler::Job;
use crate::settings;
use rusqlite::{params, Connection};
use std::sync::Arc;
use std::time::Duration;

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
                recalculate(&mut conn, false)?;
                Ok(())
            })
        }),
    }
}

pub fn recalculate(conn: &mut Connection, force: bool) -> rusqlite::Result<()> {
    ensure_schema(conn)?;
    let now = now_secs();
    if !force && !due(conn, now) {
        return Ok(());
    }

    let rates = crate::fx::load_rates(conn)?;
    let account = crate::sync::load_account(conn)?;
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

    let positions = crate::sync::load_positions(conn)?;
    let convictions = crate::convictions::load_convictions(conn)?;
    let secs = crate::securities::load_all(conn)?;
    let sec_by_conid: std::collections::HashMap<i32, crate::broker::SecurityDetails> =
        secs.into_iter().map(|d| (d.conid, d)).collect();
    let timings: std::collections::HashMap<i32, f64> = crate::timings::load_timings(conn)?
        .into_iter()
        .map(|t| (t.conid, t.score))
        .collect();
    let ratings: std::collections::HashMap<i32, f64> =
        convictions.iter().map(|c| (c.conid, c.score)).collect();
    let signals: std::collections::HashMap<i32, ContrarianSignal> =
        crate::history::load_all_signals(conn)?
            .into_iter()
            .map(|s| (s.conid, s.bundle))
            .collect();
    let states: std::collections::HashMap<i32, PositionState> = load_position_states(conn)?
        .into_iter()
        .map(|s| (s.conid, s))
        .collect();
    let last_trades = load_last_trades(conn).unwrap_or_default();
    let closes30 = load_closes30_avg(conn).unwrap_or_default();
    let stored_prices: std::collections::HashMap<i32, crate::prices::StoredPrice> =
        crate::prices::load_prices(conn)?
            .into_iter()
            .map(|p| (p.conid, p))
            .collect();
    let switches = crate::securities::load_switches(conn).unwrap_or_default();
    let manual_biases = crate::securities::load_manual_biases(conn).unwrap_or_default();
    let manual_horizon_secs = manual_decay_months(conn) * 30 * 86_400;
    let params = params_from(conn);

    let mut conids: std::collections::BTreeSet<i32> = positions.iter().map(|p| p.conid).collect();
    for c in &convictions {
        if c.ideal_weight.unwrap_or(0.0) > 0.0 {
            conids.insert(c.conid);
        }
    }
    for conid in manual_biases.keys() {
        conids.insert(*conid);
    }
    let exiting: std::collections::BTreeSet<i32> =
        crate::securities::load_exiting(conn)?.into_iter().collect();
    conids.retain(|c| !exiting.contains(c));

    let steer_rows: Vec<(f64, f64)> = conids
        .iter()
        .map(|conid| {
            let base = convictions
                .iter()
                .find(|c| c.conid == *conid)
                .and_then(|c| c.ideal_weight)
                .unwrap_or(0.0);
            let bias = manual_biases
                .get(conid)
                .map(|m| decayed_manual_bias(m.value, m.updated_at, now, manual_horizon_secs))
                .unwrap_or(0.0);
            (base, bias)
        })
        .collect();
    let ai_vec: Vec<f64> = steer_rows.iter().map(|r| r.0).collect();
    let bias_vec: Vec<f64> = steer_rows.iter().map(|r| r.1).collect();
    let steered_by_conid: std::collections::HashMap<i32, f64> = conids
        .iter()
        .copied()
        .zip(steered_weights(
            &ai_vec,
            &bias_vec,
            params.manual_weight_step,
        ))
        .collect();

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
            continue;
        }
        if pos.is_some() {
            total += current_value_eur;
        }
        let price_eur = price_listing.and_then(|pl| crate::fx::to_eur(pl, &currency, &rates));
        let average_cost_eur = crate::fx::to_eur(average_cost, &currency, &rates).unwrap_or(0.0);
        let anomaly_blocked = match (price_listing, closes30.get(&conid)) {
            (Some(pl), Some((avg, count)))
                if *count >= params.anomaly_window_days && *avg > 0.0 =>
            {
                pl > params.anomaly_multiple * avg
            }
            _ => false,
        };
        let manual_bias = manual_biases
            .get(&conid)
            .map(|m| decayed_manual_bias(m.value, m.updated_at, now, manual_horizon_secs))
            .unwrap_or(0.0);
        let ideal_weight = steered_by_conid.get(&conid).copied().unwrap_or(0.0);
        let base_timing = timings.get(&conid).copied();
        let timing = match base_timing {
            Some(t) => Some((t + manual_bias * params.manual_timing_step).clamp(0.0, 1.0)),
            None if manual_bias != 0.0 => {
                Some((0.5 + manual_bias * params.manual_timing_step).clamp(0.0, 1.0))
            }
            None => None,
        };
        entries.push(Entry {
            conid,
            symbol: sec.symbol.clone(),
            current_value_eur,
            ideal_weight,
            timing,
            conviction: ratings.get(&conid).copied(),
            signal: signals.get(&conid).cloned(),
            price_eur,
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
            manual_bias,
        });
    }
    total += cash_eur;

    let total_so_far = crate::ideal::portfolio_total(conn)?;
    let cash_hold = crate::ideal::params_from(conn).hold_eur(total_so_far);
    let fallback_days = params.fallback_wait_days;

    let stuck = settings::get(conn, STUCK_SINCE).and_then(|v| v.parse::<i64>().ok());
    let input = PlanInput {
        total_eur: total,
        cash_eur,
        cash_hold_eur: cash_hold,
        projected_deposits_eur: settings::get(conn, settings::MONTHLY_DEPOSIT_EUR)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(crate::fire::DEFAULT_MONTHLY_DEPOSIT_EUR)
            * params.horizon_months,
        fallback_due: stuck
            .map(|t| now - t >= fallback_days * 86_400)
            .unwrap_or(false),
        now,
        params: params.clone(),
        entries,
    };
    let plan = plan_cycle(&input);
    let has_eligible = plan.buys.iter().any(|b| !b.fallback);
    let budget = input.budget_base();
    if budget > 0.0 {
        if has_eligible {
            if stuck.is_some() {
                let _ = settings::set(conn, STUCK_SINCE, "");
            }
        } else if stuck.is_none() {
            settings::set(conn, STUCK_SINCE, &now.to_string())?;
        }
    }

    let tx = conn.transaction()?;
    tx.execute("DELETE FROM planner_plan", [])?;
    tx.execute("DELETE FROM planner_sells", [])?;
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
    settings::set(conn, LAST_RUN, &now.to_string())?;
    println!(
        "planner_plan: {} sells, {} buys for {:.2} EUR cash (budget {:.2})",
        plan.sells.len(),
        plan.buys.len(),
        cash_eur,
        budget
    );
    Ok(())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{StoredAccount, StoredPosition};

    fn conn_with_manual_target() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::settings::ensure_schema(&conn).unwrap();
        crate::sync::ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS fx_rates (
                base TEXT NOT NULL,
                quote TEXT NOT NULL,
                rate REAL NOT NULL,
                fetched_at INTEGER NOT NULL,
                PRIMARY KEY (base, quote)
            );",
        )
        .unwrap();
        let now = now_secs();
        conn.execute(
            "INSERT INTO securities (
                conid, symbol, isin, long_name, security_type, industry, category,
                subcategory, stock_type, exchange, currency, time_zone_id,
                conviction_score, conviction_rationale, conviction_updated_at,
                conviction_ideal_weight, price_value, price_currency, price_fetched_at,
                manual_bias, manual_bias_at
             ) VALUES (
                1, 'NVD', 'TEST00000001', 'Nvidia', 'STK', 'Tech', 'Semis',
                '', 'COMMON', 'IBIS', 'EUR', 'MET',
                0.7, 'long-term view', ?1, 0.05, 100.0, 'EUR', ?1, 1.0, ?1
             )",
            params![now],
        )
        .unwrap();
        crate::settings::set(&conn, crate::settings::MONTHLY_DEPOSIT_EUR, "0").unwrap();
        crate::sync::upsert_account(
            &conn,
            &StoredAccount {
                net_liquidation: 10_000.0,
                cash: 10_000.0,
                currency: "EUR".to_string(),
                synced_at: now,
                ..StoredAccount::default()
            },
        )
        .unwrap();
        conn
    }

    #[test]
    fn an_exiting_security_leaves_the_plan_entirely() {
        let mut conn = conn_with_manual_target();
        conn.execute_batch(
            "UPDATE securities SET position_quantity = 10.0, position_average_cost = 50.0,
                position_market_price = 100.0, position_currency = 'EUR',
                position_market_value = 1000.0, position_synced_at = 1",
        )
        .unwrap();
        crate::sync::upsert_position(
            &conn,
            &StoredPosition {
                conid: 1,
                quantity: 10.0,
                average_cost: 50.0,
                market_price: 100.0,
                currency: "EUR".into(),
                market_value: 1000.0,
                unrealized_pnl: 500.0,
                realized_pnl: 0.0,
                synced_at: now_secs(),
            },
        )
        .unwrap();
        crate::securities::mark_exiting(&conn, 1).unwrap();
        recalculate(&mut conn, true).unwrap();
        assert!(
            load_plan(&conn).unwrap().is_empty(),
            "no buys for a security on its way out"
        );
        assert!(
            load_sells(&conn).unwrap().is_empty(),
            "the exit belongs to the executor, not the planner"
        );
    }

    #[test]
    fn manual_bias_is_applied_to_the_plan_and_expires() {
        let mut conn = conn_with_manual_target();
        recalculate(&mut conn, true).unwrap();
        let plan = load_plan(&conn).unwrap();
        assert_eq!(plan.len(), 1, "{plan:?}");
        assert_eq!(plan[0].reason, "manual_buy");
        assert_eq!(plan[0].amount_eur, 500.0);

        conn.execute(
            "UPDATE securities SET manual_bias = 0, manual_bias_at = NULL",
            [],
        )
        .unwrap();
        recalculate(&mut conn, true).unwrap();
        assert!(load_plan(&conn).unwrap().is_empty());
    }

    #[test]
    fn manual_sell_reaches_the_stored_plan() {
        let mut conn = conn_with_manual_target();
        let now = now_secs();
        conn.execute(
            "UPDATE securities SET
                manual_bias = -1.0,
                position_quantity = 50.0,
                position_average_cost = 100.0,
                position_market_price = 100.0,
                position_currency = 'EUR',
                position_market_value = 5_000.0,
                position_unrealized_pnl = 0.0,
                position_realized_pnl = 0.0,
                position_synced_at = ?1",
            params![now],
        )
        .unwrap();
        crate::sync::upsert_position(
            &conn,
            &StoredPosition {
                conid: 1,
                quantity: 50.0,
                average_cost: 100.0,
                market_price: 100.0,
                currency: "EUR".to_string(),
                market_value: 5_000.0,
                unrealized_pnl: 0.0,
                realized_pnl: 0.0,
                synced_at: now,
            },
        )
        .unwrap();
        recalculate(&mut conn, true).unwrap();
        let sells = load_sells(&conn).unwrap();
        assert_eq!(sells.len(), 1, "{sells:?}");
        assert_eq!(sells[0].reason, SellReason::Manual);
        assert_eq!(sells[0].quantity, 5.0);
    }
}
