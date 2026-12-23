use super::constants::*;
use super::types::*;
use crate::settings;
use rusqlite::Connection;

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

pub fn due(conn: &Connection, now: i64) -> bool {
    let last = settings::get(conn, LAST_RUN).and_then(|v| v.parse::<i64>().ok());
    let last = match last {
        Some(t) => t,
        None => return true,
    };
    let interval = interval_secs(conn);
    interval > 0 && now - last >= interval
}

pub fn manual_decay_months(conn: &Connection) -> i64 {
    settings::get(conn, MANUAL_DECAY_MONTHS)
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| (1..=24).contains(v))
        .unwrap_or(DEFAULT_MANUAL_DECAY_MONTHS)
}

pub fn decayed_manual_bias(value: f64, updated_at: i64, now: i64, horizon_secs: i64) -> f64 {
    if value == 0.0 || horizon_secs <= 0 {
        return 0.0;
    }
    let elapsed = now.saturating_sub(updated_at).max(0);
    let remaining = 1.0 - elapsed as f64 / horizon_secs as f64;
    value * remaining.clamp(0.0, 1.0)
}

pub fn steered_weights(ai: &[f64], bias: &[f64], weight_step: f64) -> Vec<f64> {
    let raw: Vec<f64> = ai
        .iter()
        .zip(bias)
        .map(|(w, b)| (w + b * weight_step).max(0.0))
        .collect();
    let investable: f64 = ai.iter().sum();
    let delta = investable - raw.iter().sum::<f64>();
    let reservoir_sum: f64 = raw
        .iter()
        .zip(bias)
        .filter(|(_, b)| **b == 0.0)
        .map(|(r, _)| *r)
        .sum();
    if delta.abs() < 1e-12 || reservoir_sum <= 0.0 {
        return raw;
    }
    let scale = ((reservoir_sum + delta) / reservoir_sum).max(0.0);
    raw.iter()
        .zip(bias)
        .map(|(r, b)| if *b == 0.0 { r * scale } else { *r })
        .collect()
}

pub fn calculate_priority(
    action_buy: bool,
    value_delta_eur: f64,
    score: f64,
    score_weight_pct: f64,
) -> f64 {
    let base = value_delta_eur.abs();
    let s = score.clamp(0.0, 1.0);
    let w = (score_weight_pct / 100.0).clamp(0.0, 1.0);
    let multiplier = if action_buy {
        1.0 - w + 2.0 * w * s
    } else {
        1.0 + w - 2.0 * w * s
    };
    base * multiplier
}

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

fn buy_rank_key(b: &BuyRec) -> (u8, f64, f64, f64, f64, &str) {
    (
        if b.manual { 0 } else { 1 },
        -b.score.clamp(0.0, 1.0),
        -b.gap_ratio.clamp(0.0, 1.0),
        -b.rec_conviction,
        -b.value_eur.abs(),
        b.symbol.as_str(),
    )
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
    if delta.abs() < 0.0001 || raw_delta <= 0.0 {
        return None;
    }
    if !e.allow_buy || e.manual_bias < 0.0 {
        return None;
    }
    let price = e.price_eur.filter(|p| *p > 0.0)?;
    if e.anomaly_blocked {
        return None;
    }
    let lot = e.lot();
    let score = e.timing();
    let sleeve = e.sleeve(p);
    let manual_entry = e.manual_bias > 0.0;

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
        if desired_stage <= 0 && cycle_turn == 1 && recent_stage > 0 {
            desired_stage = (recent_stage - 1).max(1);
        }
        tranche_raising = desired_stage > e.state.tranche_stage;
    }

    if p.cooldown_enabled && !manual_entry {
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

    let mut qty = ((raw_delta / price) / lot).floor() * lot;
    if qty < lot {
        return None;
    }

    let mut timing_eligible = true;
    let reason;
    match sleeve {
        Sleeve::Opportunity => {
            if manual_entry {
                reason = "manual_buy".to_string();
            } else {
                if desired_stage <= 0 {
                    return None;
                }
                if desired_stage <= e.state.tranche_stage && e.quantity > 0.0 {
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
        }
        Sleeve::Core => {
            if manual_entry {
                reason = "manual_buy".to_string();
            } else {
                let (dip_score, cycle_turn) = match &e.signal {
                    Some(s) => (s.dip_score, s.cycle_turn),
                    None => (0.0, 0),
                };
                timing_eligible =
                    score >= p.core_min_score && (dip_score >= p.core_min_dip || cycle_turn == 1);
                reason = "rebalance_buy".to_string();
            }
        }
    }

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
    if lot_class == LotClass::Coarse && score < p.coarse_stack_score {
        qty = qty.min(p.coarse_max_new_lots * lot);
        if qty < lot {
            return None;
        }
    }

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
    if !trade_value_meets_minimum(value_eur, p) {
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
        manual: manual_entry,
        reason,
    })
}

fn throttle_opp_buys(recs: Vec<BuyRec>, p: &PlanParams) -> Vec<BuyRec> {
    let mut opp: Vec<BuyRec> = recs
        .iter()
        .filter(|r| r.sleeve == Sleeve::Opportunity && !r.manual)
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
        .filter(|r| r.sleeve != Sleeve::Opportunity || r.manual || kept.contains(&r.conid))
        .collect();
    out.sort_by(by_rank);
    out
}

pub fn humanize_reason(s: &str) -> String {
    if let Some(r) = SellReason::parse(s) {
        return r.label().to_string();
    }
    match s {
        "entry_t1" => "entry tranche 1 — first staged buy of the drawdown ladder".to_string(),
        "entry_t2" => "entry tranche 2 — second staged buy of the drawdown ladder".to_string(),
        "entry_t3" => "entry tranche 3 — final staged buy of the drawdown ladder".to_string(),
        "rebalance_buy" => "rebalance buy — toward the ideal weight".to_string(),
        "manual_buy" => "manual buy — your declared intent".to_string(),
        "convergence_fallback" => {
            "convergence fallback — buying toward the goal with no timing signal".to_string()
        }
        other => other.to_string(),
    }
}

fn trade_value_meets_minimum(value_eur: f64, params: &PlanParams) -> bool {
    value_eur >= params.min_trade_eur
}

pub fn manual_sells(input: &PlanInput) -> Vec<PlanSell> {
    let p = &input.params;
    let mut out = Vec::new();
    for e in &input.entries {
        if e.manual_bias >= 0.0 || e.quantity <= 0.0 || !e.allow_sell {
            continue;
        }
        let price = match e.price_eur {
            Some(p) if p > 0.0 => p,
            _ => continue,
        };
        let fraction = p.manual_sell_step * (-e.manual_bias).clamp(0.0, 1.0);
        let lot = e.lot();
        let mut quantity = ((e.quantity * fraction) / lot).floor() * lot;
        if quantity < lot {
            quantity = lot.min(e.quantity);
        }
        if quantity <= 0.0 {
            continue;
        }
        let value_eur = quantity * price;
        if !trade_value_meets_minimum(value_eur, p) {
            continue;
        }
        out.push(PlanSell {
            conid: e.conid,
            quantity,
            reason: SellReason::Manual,
            value_eur,
            priority: calculate_priority(false, value_eur, e.timing(), p.priority_score_weight_pct),
        });
    }
    out
}

pub fn forced_sells(input: &PlanInput) -> Vec<PlanSell> {
    let p = &input.params;
    let planning = input.planning_total();
    let mut out = Vec::new();
    for e in &input.entries {
        if e.quantity <= 0.0 {
            continue;
        }
        if e.manual_bias > 0.0 {
            continue;
        }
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
        let tranche = |q: f64| ((q * p.scaleout_tranche_pct / 100.0 / lot).floor() * lot).max(lot);
        let all = |q: f64| (q / lot).floor() * lot;
        let stage = e.state.scaleout_stage;
        let score = e.timing();
        let raw_delta = e.ideal_weight * planning - e.current_value_eur;

        let (quantity, reason) = if stage < 1
            && gain >= p.scaleout_gain_1_pct / 100.0
            && score < p.scaleout_max_timing
        {
            (tranche(e.quantity), SellReason::Scaleout10)
        } else if stage < 2
            && gain >= p.scaleout_gain_2_pct / 100.0
            && score < p.scaleout_max_timing
        {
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
            if (input.now - ts) / 86_400 >= p.time_stop_days
                && gain < p.time_stop_max_gain_pct / 100.0
            {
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
        if !trade_value_meets_minimum(value_eur, p) {
            continue;
        }
        out.push(PlanSell {
            conid: e.conid,
            quantity,
            reason,
            value_eur,
            priority: calculate_priority(false, raw_delta, score, p.priority_score_weight_pct),
        });
    }
    out.sort_by(|a, b| {
        b.priority
            .partial_cmp(&a.priority)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

fn fee_of(value_eur: f64, p: &PlanParams) -> f64 {
    p.fee_fixed_eur.max(0.0) + value_eur * p.fee_pct.max(0.0)
}

fn funding_sells(
    input: &PlanInput,
    planning_total: f64,
    target_eur: f64,
    conviction_cap: f64,
    allow_non_overweight: bool,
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
                && e.manual_bias <= 0.0
                && e.conviction() <= conviction_cap
                && e.allow_sell
                && e.price_eur.map(|pr| pr > 0.0).unwrap_or(false)
        })
        .collect();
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
        let sellable_value = if overweight_value > 0.0 {
            overweight_value
        } else if allow_non_overweight {
            c.current_value_eur
        } else {
            continue;
        }
        .min(c.current_value_eur * p.max_funding_position_pct);
        let price = c.price_eur.unwrap_or(0.0);
        let lot = c.lot();
        let sell_qty = if sellable_value <= remaining {
            ((sellable_value / price) / lot).floor() * lot
        } else {
            ((remaining / price) / lot).ceil() * lot
        }
        .min(c.quantity);
        if sell_qty < lot {
            continue;
        }
        let value = sell_qty * price;
        if !trade_value_meets_minimum(value, p) {
            continue;
        }
        let score = c.timing();
        out.push(PlanSell {
            conid: c.conid,
            quantity: sell_qty,
            reason: SellReason::FundingRotation,
            value_eur: value,
            priority: calculate_priority(false, value, score, p.priority_score_weight_pct),
        });
        remaining -= value - fee_of(value, p);
    }
    out
}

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
        if !trade_value_meets_minimum(value, p) {
            continue;
        }
        let score = c.timing();
        out.push(PlanSell {
            conid: c.conid,
            quantity: sell_qty,
            reason: SellReason::CashDeficit,
            value_eur: value,
            priority: calculate_priority(false, value, score, p.priority_score_weight_pct),
        });
        remaining -= value - fee_of(value, p);
    }
    out
}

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
        let funded = &buys[..funded_prefix.max(1)];
        let manual_funding = funded.iter().any(|b| b.manual);
        let buy_conviction_cap = funded
            .iter()
            .map(|b| b.rec_conviction)
            .fold(p.funding_conviction_floor, f64::max);
        let funding = funding_sells(
            input,
            planning_total,
            deficit + p.balance_buffer_eur,
            if manual_funding {
                1.0
            } else {
                buy_conviction_cap
            },
            manual_funding,
            &sells,
        );
        if !funding.is_empty() {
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

    let mut remaining = budget;
    let mut out: Vec<PlannedBuy> = Vec::new();
    for rec in &buys {
        let one_lot_eur = rec.lot * rec.price_eur;
        if one_lot_eur <= 0.0 {
            continue;
        }
        let full_cost = rec.value_eur + fee_of(rec.value_eur, p);
        let desired_eur = if full_cost <= remaining {
            rec.value_eur
        } else {
            ((remaining - p.fee_fixed_eur.max(0.0)) / (1.0 + p.fee_pct.max(0.0))).max(0.0)
        };
        let qty = (((desired_eur / rec.price_eur) / rec.lot).floor() * rec.lot).min(rec.qty);
        let value_eur = qty * rec.price_eur;
        if qty < rec.lot || !trade_value_meets_minimum(value_eur, p) {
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
    if out.is_empty() {
        return (base_sells, out);
    }
    (sells, out)
}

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

pub fn plan_cycle(input: &PlanInput) -> PlanOutput {
    let planning = input.planning_total();
    let manual = manual_sells(input);
    let manual_conids: std::collections::HashSet<i32> = manual.iter().map(|s| s.conid).collect();
    let mut sells = manual;
    sells.extend(
        forced_sells(input)
            .into_iter()
            .filter(|s| !manual_conids.contains(&s.conid)),
    );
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
        let a_manual = matches!(a.reason, SellReason::Manual);
        let b_manual = matches!(b.reason, SellReason::Manual);
        b_manual.cmp(&a_manual).then_with(|| {
            b.priority
                .partial_cmp(&a.priority)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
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
