use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::broker::{
    Broker, BrokerError, IbkrBroker, OrderAction, OrderKind, Security, TimeInForce, TradeOrder,
};
use crate::planner::{self, PositionState, SellReason, StoredPlanBuy, StoredPlanSell};
use crate::scheduler::Job;
use crate::settings;

const CLIENT_ID: i32 = 134;

pub const INTERVAL_MINUTES: &str = "executor_interval_minutes";
pub const DEFAULT_INTERVAL_MINUTES: i64 = 30;
pub const LAST_RUN: &str = "executor_last_run";
pub const FILL_TIMEOUT_SECS: &str = "executor_fill_timeout_secs";
pub const DEFAULT_FILL_TIMEOUT_SECS: i64 = 300;

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
CREATE TABLE IF NOT EXISTS trades (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    conid        INTEGER NOT NULL,
    side         TEXT    NOT NULL,
    quantity     REAL    NOT NULL,
    price        REAL    NOT NULL,
    currency     TEXT    NOT NULL,
    order_id     INTEGER NOT NULL,
    execution_id TEXT    NOT NULL,
    reason       TEXT    NOT NULL,
    placed_at    INTEGER NOT NULL,
    filled_at    INTEGER NOT NULL
);",
    )
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct StoredTrade {
    pub id: i64,
    pub conid: i32,
    pub symbol: String,
    pub side: String,
    pub quantity: f64,
    pub price: f64,
    pub currency: String,
    pub reason: String,
    pub filled_at: i64,
}

pub fn load_trades(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<StoredTrade>> {
    let mut stmt = conn.prepare(
        "SELECT t.id, t.conid, s.symbol, t.side, t.quantity, t.price, t.currency, t.reason, t.filled_at
         FROM trades t LEFT JOIN securities s ON s.conid = t.conid
         ORDER BY t.id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map(params![limit as i64], |row| {
        let conid: i32 = row.get(1)?;
        let symbol: Option<String> = row.get(2)?;
        Ok(StoredTrade {
            id: row.get(0)?,
            conid,
            symbol: symbol.unwrap_or_else(|| format!("conid {conid}")),
            side: row.get(3)?,
            quantity: row.get(4)?,
            price: row.get(5)?,
            currency: row.get(6)?,
            reason: row.get(7)?,
            filled_at: row.get(8)?,
        })
    })?;
    rows.collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewTrade {
    pub conid: i32,
    pub side: String,
    pub quantity: f64,
    pub price: f64,
    pub currency: String,
    pub order_id: i32,
    pub execution_id: String,
    pub reason: String,
    pub placed_at: i64,
    pub filled_at: i64,
}

pub fn record_trade(conn: &Connection, t: &NewTrade) -> rusqlite::Result<i64> {
    conn.execute(
        "INSERT INTO trades (conid, side, quantity, price, currency, order_id, execution_id, reason, placed_at, filled_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![t.conid, t.side, t.quantity, t.price, t.currency, t.order_id, t.execution_id, t.reason, t.placed_at, t.filled_at],
    )?;
    Ok(conn.last_insert_rowid())
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedTrade {
    pub conid: i32,
    pub side: OrderAction,
    pub quantity: Option<f64>,
    pub amount_eur: Option<f64>,
    pub reason: String,
}

pub fn pick_trade(sells: &[StoredPlanSell], buys: &[StoredPlanBuy]) -> Option<PlannedTrade> {
    if let Some(s) = sells.first() {
        return Some(PlannedTrade {
            conid: s.conid,
            side: OrderAction::Sell,
            quantity: Some(s.quantity),
            amount_eur: None,
            reason: s.reason.as_str().to_string(),
        });
    }
    buys.first().map(|b| PlannedTrade {
        conid: b.conid,
        side: OrderAction::Buy,
        quantity: b.quantity,
        amount_eur: Some(b.amount_eur),
        reason: if b.fallback && b.reason.is_empty() {
            "convergence_fallback".to_string()
        } else {
            b.reason.clone()
        },
    })
}

/// Exits jump the queue: a removal the user asked for outranks every
/// planned trade. The full position goes out in one order, bypassing the
/// minimum trade value — "dump it all now" is the point. An exit with
/// sells disabled is skipped (with a warning at the call site), never
/// forced.
pub fn pick_trade_with_exits(
    exits: &[crate::securities::PendingExit],
    sells: &[StoredPlanSell],
    buys: &[StoredPlanBuy],
) -> Option<PlannedTrade> {
    if let Some(e) = exits.iter().find(|e| e.allow_sell) {
        return Some(PlannedTrade {
            conid: e.conid,
            side: OrderAction::Sell,
            quantity: Some(e.quantity),
            amount_eur: None,
            reason: "exit".to_string(),
        });
    }
    pick_trade(sells, buys)
}

pub fn resolve_quantity(
    trade: &PlannedTrade,
    currency: &str,
    price_listing: f64,
    rates: &std::collections::HashMap<(String, String), f64>,
    hard_increment: f64,
) -> Option<f64> {
    if let Some(q) = trade.quantity {
        let lot = if hard_increment > 0.0 {
            hard_increment
        } else {
            1.0
        };
        let q = (q / lot).floor() * lot;
        return (q > 0.0).then_some(q);
    }
    let amount = trade.amount_eur?;
    let amount_listing = crate::fx::from_eur(amount, currency, rates)?;
    let mut q = amount_listing / price_listing;
    if hard_increment > 0.0 {
        q = (q / hard_increment).floor() * hard_increment;
    }
    (q > 0.0).then_some(q)
}

pub fn advance_state_on_fill(
    state: &PositionState,
    side: OrderAction,
    reason: &str,
    fill_price: f64,
    now: i64,
) -> PositionState {
    let mut next = state.clone();
    match side {
        OrderAction::Buy => {
            next.last_entry_ts = Some(now);
            next.last_entry_price = Some(fill_price);
            if let Some(d) = reason
                .strip_prefix("entry_t")
                .and_then(|d| d.parse::<i64>().ok())
            {
                next.tranche_stage = next.tranche_stage.max(d);
            }
        }
        _ => {
            if let Some(r) = SellReason::parse(reason) {
                let stage = match r {
                    SellReason::Scaleout10 => 1,
                    SellReason::Scaleout18 => 2,
                    _ => next.scaleout_stage,
                };
                next.scaleout_stage = next.scaleout_stage.max(stage);
            }
        }
    }
    next
}

fn side_str(side: OrderAction) -> &'static str {
    match side {
        OrderAction::Buy => "buy",
        _ => "sell",
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn window_due(last: Option<i64>, now: i64, minutes: i64) -> bool {
    match last {
        None => true,
        Some(t) => minutes > 0 && now.saturating_sub(t) >= minutes.saturating_mul(60),
    }
}

pub fn interval_minutes(conn: &Connection) -> i64 {
    settings::get(conn, INTERVAL_MINUTES)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|m| (1..=1440).contains(m))
        .unwrap_or(DEFAULT_INTERVAL_MINUTES)
}

pub fn prune_removed_settings(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM settings WHERE key = 'executor_interval_hours'",
        [],
    )?;
    Ok(())
}

fn setting_i64(conn: &Connection, key: &str, default: i64) -> i64 {
    settings::get(conn, key)
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(default)
}

pub fn executor_job(addr: String, db_path: String) -> Job {
    Job {
        name: "executor",
        interval: Duration::from_secs(60),
        requires: vec![],
        timeout: None,
        body: Arc::new(move || {
            let addr = addr.clone();
            let db_path = db_path.clone();
            Box::pin(async move {
                let conn = Connection::open(&db_path)?;
                ensure_schema(&conn)?;
                planner::ensure_schema(&conn)?;
                let now = now_secs();
                let last = settings::get(&conn, LAST_RUN).and_then(|v| v.parse::<i64>().ok());
                if !window_due(last, now, interval_minutes(&conn)) {
                    return Ok(());
                }

                let exits = crate::securities::pending_exits(&conn)?;
                let blocked: Vec<i32> = exits
                    .iter()
                    .filter(|e| !e.allow_sell)
                    .map(|e| e.conid)
                    .collect();
                if !blocked.is_empty() {
                    eprintln!(
                        "executor: removal pending for conids {:?} but sells are disabled — re-enable sells to let the exit proceed",
                        blocked
                    );
                }
                let sells = planner::load_sells(&conn)?;
                let buys = planner::load_plan(&conn)?;
                let Some(trade) = pick_trade_with_exits(&exits, &sells, &buys) else {
                    return Ok(());
                };

                let sec = crate::securities::load_all(&conn)?
                    .into_iter()
                    .find(|d| d.conid == trade.conid);
                let Some(sec) = sec else {
                    eprintln!("executor: conid {} not in securities, skipped", trade.conid);
                    return Ok(());
                };
                let positions = crate::sync::load_positions(&conn)?;
                let pos = positions.iter().find(|p| p.conid == trade.conid);
                let stored_price = crate::prices::load_prices(&conn)?
                    .into_iter()
                    .find(|p| p.conid == trade.conid);
                let price = pos
                    .map(|p| p.market_price)
                    .or(stored_price.as_ref().map(|p| p.price));
                let Some(price) = price.filter(|p| *p > 0.0) else {
                    println!(
                        "executor: no current price for conid {}, window not consumed",
                        trade.conid
                    );
                    return Ok(());
                };
                let rates = crate::fx::load_rates(&conn)?;
                // An exit sells the exact held quantity, odd lot included —
                // flooring to the increment could leave dust that never
                // clears and would keep the row alive forever.
                let quantity = if trade.reason == "exit" {
                    trade.quantity.unwrap_or_default()
                } else {
                    match resolve_quantity(
                        &trade,
                        &sec.currency,
                        price,
                        &rates,
                        crate::securities::effective_step(&sec),
                    ) {
                        Some(q) => q,
                        None => {
                            eprintln!(
                                "executor: cannot size conid {} at price {price}, skipped",
                                trade.conid
                            );
                            return Ok(());
                        }
                    }
                };
                let read_security = Security {
                    symbol: sec.symbol.clone(),
                    exchange: sec.exchange.clone(),
                };
                let order = TradeOrder {
                    security: Security {
                        symbol: sec.symbol.clone(),
                        exchange: "SMART".into(),
                    },
                    action: trade.side,
                    quantity,
                    kind: OrderKind::Market,
                    time_in_force: TimeInForce::Day,
                    outside_regular_hours: false,
                    reference: trade.reason.clone(),
                };

                let mode = settings::get_trading_mode(&conn);
                let broker = IbkrBroker::connect_with_mode(&addr, CLIENT_ID, mode).await?;
                let market_open = match broker.market_open(&read_security).await {
                    Ok(open) => open,
                    Err(e) => {
                        eprintln!(
                            "executor: market_open failed for {}: {e} — deferring",
                            sec.symbol
                        );
                        false
                    }
                };
                if !market_open {
                    println!(
                        "executor: {} market closed for {} ({}) — trade deferred, window not consumed",
                        sec.exchange, sec.symbol, trade.conid
                    );
                    return Ok(());
                }
                let ticket = match broker.place_order(&order).await {
                    Ok(t) => t,
                    Err(BrokerError::TradingDisabled) => {
                        println!(
                            "executor: mode is research — no order sent ({} {} {} market); plan kept for the next window",
                            side_str(trade.side),
                            quantity,
                            sec.symbol
                        );
                        settings::set(&conn, LAST_RUN, &now.to_string())?;
                        return Ok(());
                    }
                    Err(BrokerError::OrderRejected(msg)) => {
                        eprintln!(
                            "executor: order REJECTED by the broker ({} {} {} market): {msg} — no order exists; window consumed",
                            side_str(trade.side),
                            quantity,
                            sec.symbol
                        );
                        settings::set(&conn, LAST_RUN, &now.to_string())?;
                        return Ok(());
                    }
                    Err(e) => {
                        eprintln!(
                            "executor: place_order failed: {e} — window not consumed, will retry"
                        );
                        return Ok(());
                    }
                };
                settings::set(&conn, LAST_RUN, &now.to_string())?;
                println!(
                    "executor: placed order {} ({} {} {} market, state {:?})",
                    ticket.order_id,
                    side_str(trade.side),
                    quantity,
                    sec.symbol,
                    ticket.state
                );

                let timeout = Duration::from_secs(setting_i64(
                    &conn,
                    FILL_TIMEOUT_SECS,
                    DEFAULT_FILL_TIMEOUT_SECS,
                ) as u64);
                match broker.await_fill(ticket.order_id, timeout).await? {
                    crate::broker::FillOutcome::Filled {
                        filled,
                        average_price,
                    } => {
                        let execs = broker.executions(None, 1).await.unwrap_or_default();
                        let mine: Vec<_> = execs
                            .iter()
                            .filter(|e| e.order_id == ticket.order_id)
                            .collect();
                        let fill_price = mine
                            .last()
                            .map(|e| e.average_price)
                            .or(average_price)
                            .unwrap_or(price);
                        let fill_price_eur = crate::fx::to_eur(fill_price, &sec.currency, &rates)
                            .unwrap_or(fill_price);
                        let exec_id = mine
                            .last()
                            .map(|e| e.execution_id.clone())
                            .unwrap_or_default();
                        let id = record_trade(
                            &conn,
                            &NewTrade {
                                conid: trade.conid,
                                side: side_str(trade.side).to_string(),
                                quantity: filled,
                                price: fill_price,
                                currency: sec.currency.clone(),
                                order_id: ticket.order_id,
                                execution_id: exec_id,
                                reason: trade.reason.clone(),
                                placed_at: now,
                                filled_at: now_secs(),
                            },
                        )?;
                        let states = planner::load_position_states(&conn)?;
                        let state = states
                            .into_iter()
                            .find(|s| s.conid == trade.conid)
                            .unwrap_or(PositionState {
                                conid: trade.conid,
                                scaleout_stage: 0,
                                tranche_stage: 0,
                                last_entry_ts: None,
                                last_entry_price: None,
                            });
                        let next = advance_state_on_fill(
                            &state,
                            trade.side,
                            &trade.reason,
                            fill_price_eur,
                            now,
                        );
                        planner::upsert_position_state(&conn, &next)?;
                        if trade.reason == "manual_sell" {
                            if let Err(e) = crate::securities::consume_manual_sell(
                                &conn,
                                trade.conid,
                                now_secs(),
                            ) {
                                eprintln!("executor: could not settle manual sell intent: {e}");
                            }
                        }
                        if trade.reason == "exit" {
                            match crate::securities::remove_security(&conn, trade.conid) {
                                Ok(true) => println!(
                                    "executor: exit complete — conid {} removed from the universe",
                                    trade.conid
                                ),
                                Ok(false) => eprintln!(
                                    "executor: exit filled for unknown conid {}",
                                    trade.conid
                                ),
                                Err(e) => eprintln!(
                                    "executor: could not remove conid {} after exit fill: {e}",
                                    trade.conid
                                ),
                            }
                        }
                        match trade.side {
                            OrderAction::Buy => {
                                conn.execute(
                                    "DELETE FROM planner_plan WHERE conid = ?1",
                                    params![trade.conid],
                                )?;
                            }
                            _ => {
                                conn.execute(
                                    "DELETE FROM planner_sells WHERE conid = ?1",
                                    params![trade.conid],
                                )?;
                            }
                        }
                        println!(
                            "executor: FILLED order {} — trade #{id}: {} {} {} @ {:.4} ({}), reason {}",
                            ticket.order_id,
                            side_str(trade.side),
                            filled,
                            sec.symbol,
                            fill_price,
                            sec.currency,
                            trade.reason
                        );
                    }
                    crate::broker::FillOutcome::Ended { state, filled } => {
                        println!("executor: order {} ended ({state:?}, filled {filled}) — no trade recorded", ticket.order_id);
                    }
                    crate::broker::FillOutcome::TimedOut { state } => {
                        if let Err(e) = broker.cancel_order(ticket.order_id).await {
                            eprintln!("executor: cancel of {} failed: {e}", ticket.order_id);
                        }
                        println!(
                            "executor: order {} timed out ({state:?}), cancelled",
                            ticket.order_id
                        );
                    }
                    crate::broker::FillOutcome::Rejected(m) => {
                        eprintln!(
                            "executor: order {} rejected by broker: {m}",
                            ticket.order_id
                        );
                    }
                }
                Ok(())
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sell(conid: i32, quantity: f64, reason: SellReason) -> StoredPlanSell {
        StoredPlanSell {
            conid,
            symbol: format!("S{conid}"),
            quantity,
            reason,
            updated_at: 0,
        }
    }

    fn buy(conid: i32, amount_eur: f64, quantity: Option<f64>, fallback: bool) -> StoredPlanBuy {
        StoredPlanBuy {
            conid,
            symbol: format!("B{conid}"),
            amount_eur,
            quantity,
            fallback,
            reason: if fallback {
                "convergence_fallback".to_string()
            } else {
                "rebalance_buy".to_string()
            },
            updated_at: 0,
        }
    }

    #[test]
    fn sells_before_buys_and_one_trade_per_window() {
        let sells = vec![
            sell(1, 5.0, SellReason::Scaleout10),
            sell(2, 3.0, SellReason::TimeStop),
        ];
        let buys = vec![buy(3, 1000.0, Some(10.0), false)];
        let t = pick_trade(&sells, &buys).unwrap();
        assert_eq!(t.conid, 1, "biggest sell first");
        assert_eq!(t.side, OrderAction::Sell);
        assert_eq!(t.quantity, Some(5.0));
        assert_eq!(t.reason, "scaleout_10");
        let t = pick_trade(&[], &buys).unwrap();
        assert_eq!(t.side, OrderAction::Buy);
        assert_eq!(t.conid, 3);
        assert_eq!(t.reason, "rebalance_buy");
        assert!(pick_trade(&[], &[]).is_none());
    }

    #[test]
    fn exits_jump_the_queue_and_bypass_nothing_that_isnt_theirs_to_bypass() {
        let sells = vec![sell(1, 5.0, SellReason::Scaleout10)];
        let buys = vec![buy(3, 1000.0, Some(10.0), false)];
        let exit = crate::securities::PendingExit {
            conid: 7,
            quantity: 12.5,
            allow_sell: true,
        };
        let t = pick_trade_with_exits(&[exit], &sells, &buys).unwrap();
        assert_eq!(t.conid, 7, "an exit outranks every planned trade");
        assert_eq!(t.side, OrderAction::Sell);
        assert_eq!(t.quantity, Some(12.5), "the full position, exact");
        assert_eq!(t.reason, "exit");
        // An exit with sells disabled is never forced: the plan goes on.
        let blocked = crate::securities::PendingExit {
            conid: 7,
            quantity: 12.5,
            allow_sell: false,
        };
        let t = pick_trade_with_exits(&[blocked], &sells, &buys).unwrap();
        assert_eq!(t.conid, 1, "blocked exit falls through to the plan");
        assert_eq!(t.reason, "scaleout_10");
        assert!(pick_trade_with_exits(&[], &[], &[]).is_none());
    }

    #[test]
    fn resolve_quantity_uses_plan_qty_or_converts_the_amount() {
        let rates: std::collections::HashMap<(String, String), f64> =
            [(("HKD".to_string(), "EUR".to_string()), 0.12)]
                .into_iter()
                .collect();
        let t = PlannedTrade {
            conid: 1,
            side: OrderAction::Buy,
            quantity: Some(7.5),
            amount_eur: Some(1000.0),
            reason: "plan".into(),
        };
        assert_eq!(resolve_quantity(&t, "HKD", 55.0, &rates, 1.0), Some(7.0));
        assert_eq!(resolve_quantity(&t, "HKD", 55.0, &rates, 100.0), None);
        let t = PlannedTrade {
            quantity: None,
            amount_eur: Some(600.0),
            ..t
        };
        assert_eq!(
            resolve_quantity(&t, "HKD", 50.0, &rates, 100.0),
            Some(100.0)
        );
        let t = PlannedTrade {
            quantity: None,
            amount_eur: Some(590.0),
            ..t
        };
        assert_eq!(resolve_quantity(&t, "HKD", 50.0, &rates, 100.0), None);
        let t = PlannedTrade {
            quantity: None,
            amount_eur: Some(500.0),
            ..t
        };
        assert_eq!(resolve_quantity(&t, "EUR", 50.0, &rates, 1.0), Some(10.0));
    }

    #[test]
    fn state_advances_on_fills() {
        let state = PositionState {
            conid: 1,
            scaleout_stage: 0,
            tranche_stage: 0,
            last_entry_ts: None,
            last_entry_price: None,
        };
        let after_buy = advance_state_on_fill(&state, OrderAction::Buy, "plan", 55.0, 1_000);
        assert_eq!(after_buy.last_entry_ts, Some(1_000));
        assert_eq!(after_buy.last_entry_price, Some(55.0));
        assert_eq!(after_buy.scaleout_stage, 0);
        let after_t1 =
            advance_state_on_fill(&after_buy, OrderAction::Sell, "scaleout_10", 61.0, 2_000);
        assert_eq!(after_t1.scaleout_stage, 1);
        assert_eq!(
            after_t1.last_entry_ts,
            Some(1_000),
            "sells do not touch the entry stamp"
        );
        let after_t2 =
            advance_state_on_fill(&after_t1, OrderAction::Sell, "scaleout_18", 65.0, 3_000);
        assert_eq!(after_t2.scaleout_stage, 2);
        let r = advance_state_on_fill(&after_buy, OrderAction::Sell, "exit_momentum", 60.0, 4_000);
        assert_eq!(r.scaleout_stage, 0);
    }

    #[test]
    fn window_due_pins_the_clock() {
        assert!(window_due(None, 1_000, 30));
        assert!(!window_due(Some(1_000), 1_000 + 30 * 60 - 1, 30));
        assert!(window_due(Some(1_000), 1_000 + 30 * 60, 30));
        assert!(window_due(Some(1_000), 1_000 + 24 * 3600, 30));
        assert!(!window_due(Some(1_000), i64::MAX, 0));
        assert!(!window_due(Some(1_000), i64::MAX, -5));
        assert!(!window_due(Some(1_000), 2_000, i64::MAX));
    }

    #[test]
    fn interval_minutes_falls_back_on_missing_or_bad_values() {
        let conn = Connection::open_in_memory().unwrap();
        crate::settings::ensure_schema(&conn).unwrap();
        assert_eq!(interval_minutes(&conn), DEFAULT_INTERVAL_MINUTES);
        for bad in ["0", "-5", "1441", "abc", ""] {
            crate::settings::set(&conn, INTERVAL_MINUTES, bad).unwrap();
            assert_eq!(interval_minutes(&conn), DEFAULT_INTERVAL_MINUTES, "{bad}");
        }
        for good in [1, 45, 1440] {
            crate::settings::set(&conn, INTERVAL_MINUTES, &good.to_string()).unwrap();
            assert_eq!(interval_minutes(&conn), good);
        }
    }

    #[test]
    fn prune_removes_the_dead_hours_key_and_nothing_else() {
        let conn = Connection::open_in_memory().unwrap();
        crate::settings::ensure_schema(&conn).unwrap();
        crate::settings::set(&conn, "executor_interval_hours", "24").unwrap();
        crate::settings::set(&conn, INTERVAL_MINUTES, "30").unwrap();
        crate::settings::set(&conn, FILL_TIMEOUT_SECS, "300").unwrap();
        prune_removed_settings(&conn).unwrap();
        prune_removed_settings(&conn).unwrap();
        let keys: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT key FROM settings ORDER BY key")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .map(|k| k.unwrap())
                .collect()
        };
        assert_eq!(
            keys,
            vec![
                "executor_fill_timeout_secs".to_string(),
                "executor_interval_minutes".to_string()
            ]
        );
    }

    #[test]
    fn trades_round_trip() {
        let conn = Connection::open_in_memory().unwrap();
        ensure_schema(&conn).unwrap();
        crate::securities::ensure(&conn).unwrap();
        let id = record_trade(
            &conn,
            &NewTrade {
                conid: 42,
                side: "buy".into(),
                quantity: 10.0,
                price: 55.5,
                currency: "HKD".into(),
                order_id: 7,
                execution_id: "exec.01".into(),
                reason: "plan".into(),
                placed_at: 100,
                filled_at: 110,
            },
        )
        .unwrap();
        assert_eq!(id, 1);
        let rows = load_trades(&conn, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].conid, 42);
        assert_eq!(rows[0].side, "buy");
        assert_eq!(rows[0].reason, "plan");
        assert_eq!(rows[0].filled_at, 110);
    }
}
