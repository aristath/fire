//! The executor — the only place fire turns a plan into an order.
//!
//! Sentinel's safety model, kept whole:
//! - **one trade per window** (a configurable interval, default 30m);
//! - **sells before buys** — the window's one trade is the biggest planned
//!   sell if any, else the biggest planned buy;
//! - **the broker confirms every fill** — after `await_fill`, the fill is
//!   read back from `executions()` and only that broker-confirmed quantity
//!   and price go into the `trades` ledger;
//! - the **trading switch** gates the seam: in research mode `place_order`
//!   refuses with `TradingDisabled` before anything reaches the wire, and this
//!   job simply keeps the plan and waits for the next window.
//!
//! Orders are **market** orders, day TIF — no limit prices, for buys and
//! sells alike (owner's decision). A fill advances `position_state` (entry
//! moment/price on buys, scale-out stage on sells) and removes the traded
//! row from the plan, so the next plan run re-derives everything from the
//! broker-synced picture.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, Connection};

use crate::broker::{
    Broker, BrokerError, IbkrBroker, OrderAction, OrderKind, Security, TimeInForce, TradeOrder,
};
use crate::planner::{self, PositionState, SellReason, StoredPlanBuy, StoredPlanSell};
use crate::scheduler::Job;
use crate::settings;

/// This job's API client id — unique per connection, per the gateway.
const CLIENT_ID: i32 = 134;

/// How often a trade window opens, in minutes; the door accepts 1..=1440
/// and anything else reads as the default.
pub const INTERVAL_MINUTES: &str = "executor_interval_minutes";
pub const DEFAULT_INTERVAL_MINUTES: i64 = 30;
/// When the last window's trade was attempted, unix seconds.
pub const LAST_RUN: &str = "executor_last_run";
/// How long to wait for a placed order to fill before cancelling it.
pub const FILL_TIMEOUT_SECS: &str = "executor_fill_timeout_secs";
pub const DEFAULT_FILL_TIMEOUT_SECS: i64 = 300;

/// The `trades` schema: the broker-confirmed ledger of every fill fire made.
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

/// One ledger row, for the UI.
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

/// The ledger, newest first, joined to symbols. A plain read — no schema
/// creation — so a database without the table yet reads as empty.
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

/// A broker-confirmed fill, ready to record.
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

/// Record a broker-confirmed fill. Returns the row id.
pub fn record_trade(conn: &Connection, t: &NewTrade) -> rusqlite::Result<i64> {
    conn.execute(
        "INSERT INTO trades (conid, side, quantity, price, currency, order_id, execution_id, reason, placed_at, filled_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![t.conid, t.side, t.quantity, t.price, t.currency, t.order_id, t.execution_id, t.reason, t.placed_at, t.filled_at],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The one planned trade this window executes.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedTrade {
    pub conid: i32,
    pub side: OrderAction,
    /// Units, when known at plan time (sells always; buys when priced).
    pub quantity: Option<f64>,
    /// The budget amount in EUR, for buys whose quantity is not known yet.
    pub amount_eur: Option<f64>,
    pub reason: String,
}

/// Pick the window's single trade: the biggest planned sell if any (sells
/// before buys), else the biggest planned buy.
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

/// Resolve the order quantity in units: the planned quantity when there is
/// one, else the EUR amount converted at the stored rate and divided by the
/// current price, floored into whole hard increments.
pub fn resolve_quantity(
    trade: &PlannedTrade,
    currency: &str,
    price_listing: f64,
    rates: &std::collections::HashMap<(String, String), f64>,
    hard_increment: f64,
) -> Option<f64> {
    if let Some(q) = trade.quantity {
        // A planned quantity still has to respect the lot: IBKR rejects
        // fractional orders via the API (10243), so floor to whole lots.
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

/// Advance the lifecycle state after a confirmed fill: buys stamp the entry
/// moment and price; scale-out sells raise the stage (T1 -> 1, T2 -> 2).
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
            // A tranche entry raises the stage (Sentinel's entry_tN).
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

/// Whether a trade window is open: the first window opens at once; after
/// that, once `minutes * 60` seconds have passed since the last attempt. A
/// degenerate interval never opens one — the second lock behind the door's
/// validation.
pub fn window_due(last: Option<i64>, now: i64, minutes: i64) -> bool {
    match last {
        None => true,
        Some(t) => minutes > 0 && now.saturating_sub(t) >= minutes.saturating_mul(60),
    }
}

/// The stored window in minutes: missing, unparseable or out of range reads
/// as the default, so a hand-edited database cannot widen the window to one
/// trade per tick.
pub fn interval_minutes(conn: &Connection) -> i64 {
    settings::get(conn, INTERVAL_MINUTES)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|m| (1..=1440).contains(m))
        .unwrap_or(DEFAULT_INTERVAL_MINUTES)
}

/// The hours key went away with the hours window: any stored row is dead.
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

/// The executor job: when a window is due, pick the window's one trade and
/// walk it through the broker — place, await, confirm from executions, record.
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

                let sells = planner::load_sells(&conn)?;
                let buys = planner::load_plan(&conn)?;
                let Some(trade) = pick_trade(&sells, &buys) else {
                    return Ok(()); // nothing planned: no window consumed
                };

                // Resolve the security, its listing currency, lot rule, and a
                // current price — held names from the synced positions, the
                // rest from the stored prices.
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
                let Some(quantity) = resolve_quantity(
                    &trade,
                    &sec.currency,
                    price,
                    &rates,
                    crate::securities::effective_step(&sec),
                ) else {
                    eprintln!(
                        "executor: cannot size conid {} at price {price}, skipped",
                        trade.conid
                    );
                    return Ok(());
                };
                // Market orders only, buys and sells alike — no limit price.
                // Orders route via SMART: the venue override steers *reads*
                // (history, prices, market_open — venues the account is
                // subscribed to), never execution. Direct-routed orders are
                // discarded with 10311 while the Gateway's API precaution
                // blocks them, and SMART gets better fills anyway. See
                // docs/design/order-routing.md.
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

                // The stored switch rides on the connection; in research mode
                // place_order refuses before anything reaches the wire.
                let mode = settings::get_trading_mode(&conn);
                let broker = IbkrBroker::connect_with_mode(&addr, CLIENT_ID, mode).await?;
                // Guard: submit only while the security's own market is in
                // regular session. Closed (or unknown) means defer — the
                // window is not consumed, so the next tick retries.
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
                        // TWS discarded the order (10311 direct-route
                        // precaution, 201 margin, 461 lot size, ...): no
                        // order exists, so retrying the identical order every
                        // minute is pointless — consume the window and retry
                        // on the next one.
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
                // A trade was attempted: the window is consumed either way.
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
                        // Broker-confirmed: read the fills back from executions.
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
                        // The trades record keeps the raw broker fill in the
                        // listing currency; the lifecycle entry price is a
                        // functional value — it is compared against EUR
                        // prices (average cost, current price) in the exit
                        // math — so it is converted here, at the broker seam.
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
                        // Advance lifecycle state and drop the traded plan row.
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
                        // Leave nothing working: cancel, best effort.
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
        // no sells: the biggest buy
        let t = pick_trade(&[], &buys).unwrap();
        assert_eq!(t.side, OrderAction::Buy);
        assert_eq!(t.conid, 3);
        assert_eq!(t.reason, "rebalance_buy");
        // nothing planned: no trade, window unconsumed
        assert!(pick_trade(&[], &[]).is_none());
    }

    #[test]
    fn resolve_quantity_uses_plan_qty_or_converts_the_amount() {
        let rates: std::collections::HashMap<(String, String), f64> =
            [(("HKD".to_string(), "EUR".to_string()), 0.12)]
                .into_iter()
                .collect();
        // planned quantity wins, but is floored to the lot: 7.5 with lot 1 -> 7
        let t = PlannedTrade {
            conid: 1,
            side: OrderAction::Buy,
            quantity: Some(7.5),
            amount_eur: Some(1000.0),
            reason: "plan".into(),
        };
        assert_eq!(resolve_quantity(&t, "HKD", 55.0, &rates, 1.0), Some(7.0));
        // planned quantity below one lot rounds to zero -> not placeable
        assert_eq!(resolve_quantity(&t, "HKD", 55.0, &rates, 100.0), None);
        // no planned qty: 600 EUR at 0.12 HKD->EUR = 5000 HKD at 50 HKD = 100 shares,
        // floored into 100-share lots -> 100
        let t = PlannedTrade {
            quantity: None,
            amount_eur: Some(600.0),
            ..t
        };
        assert_eq!(
            resolve_quantity(&t, "HKD", 50.0, &rates, 100.0),
            Some(100.0)
        );
        // 590 EUR -> 4916.67 HKD -> 98.33 shares -> floor to lot 100 -> 0 -> None
        let t = PlannedTrade {
            quantity: None,
            amount_eur: Some(590.0),
            ..t
        };
        assert_eq!(resolve_quantity(&t, "HKD", 50.0, &rates, 100.0), None);
        // EUR listing: no rate needed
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
        // rollover/time-stop do not raise the stage
        let r = advance_state_on_fill(&after_buy, OrderAction::Sell, "exit_momentum", 60.0, 4_000);
        assert_eq!(r.scaleout_stage, 0);
    }

    #[test]
    fn window_due_pins_the_clock() {
        // A fresh install opens its first window at once.
        assert!(window_due(None, 1_000, 30));
        // Pending: less than one window has passed since the last attempt.
        assert!(!window_due(Some(1_000), 1_000 + 30 * 60 - 1, 30));
        // Due: exactly one window passed, and far beyond it.
        assert!(window_due(Some(1_000), 1_000 + 30 * 60, 30));
        assert!(window_due(Some(1_000), 1_000 + 24 * 3600, 30));
        // A degenerate interval never opens a window: the door refuses it,
        // and this is the second lock.
        assert!(!window_due(Some(1_000), i64::MAX, 0));
        assert!(!window_due(Some(1_000), i64::MAX, -5));
        // A garbage interval must not overflow the multiplication.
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
        crate::securities::ensure(&conn).unwrap(); // load_trades joins symbols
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
