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
        manual_bias: 0.0,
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
    let e = entry(1, 0.0, 0.5, Some(0.15));
    let mut plan = input(vec![e], 460.0);
    plan.projected_deposits_eur = 12_000.0;
    plan.fallback_due = true;
    let out = plan_cycle(&plan);
    let spent: f64 = out.buys.iter().map(|b| b.amount_eur).sum();
    assert!(spent <= 460.0 + 1e-9, "spent {spent} exceeds cash");
    let mut plan = input(vec![entry(1, 0.0, 0.5, Some(0.9))], 0.0);
    plan.projected_deposits_eur = 12_000.0;
    plan.fallback_due = true;
    assert!(plan_cycle(&plan).buys.is_empty());
}

#[test]
fn overweight_is_never_a_standalone_sell() {
    let out = plan_cycle(&input(vec![entry(1, 9_000.0, 0.5, Some(0.9))], 1_000.0));
    assert!(out.sells.is_empty(), "{:?}", out.sells);
}

#[test]
fn the_whole_gap_floors_into_whole_lots() {
    let e = entry(1, 0.0, 0.15, Some(0.2));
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
    let plan = input(vec![entry(1, 9_700.0, 1.0, Some(0.2))], 2_000.0);
    let mut plan = plan;
    plan.params.min_trade_eur = 400.0;
    plan.fallback_due = true;
    assert!(plan_cycle(&plan).buys.is_empty());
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
    let out = plan_cycle(&input(vec![entry(1, 0.0, 0.5, Some(0.9))], 5_000.0));
    assert!(out.buys.is_empty());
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
    assert!(plan_cycle(&plan).buys.is_empty());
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
    let a = entry(1, 9_700.0, 1.0, Some(0.4));
    let b = entry(2, 8_500.0, 0.95, Some(0.3));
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
    let mut a = entry(1, 0.0, 0.30, Some(0.5));
    let mut sa = crate::contrarian::neutral_signal();
    sa.dip_score = 0.5;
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
    let mut buy = entry(1, 0.0, 0.5, Some(0.5));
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
    assert_eq!(out.sells.len() + out.buys.len(), 2);
}

#[test]
fn funding_sells_never_exceed_twelve_percent_of_a_position() {
    let mut buy = entry(1, 0.0, 0.5, Some(0.5));
    let mut s = crate::contrarian::neutral_signal();
    s.dip_score = 0.5;
    buy.signal = Some(s);
    buy.conviction = Some(0.2);
    let mut hold = entry(2, 8_000.0, 0.1, Some(0.1));
    hold.conviction = Some(0.1);
    let plan = input(vec![buy, hold], 0.0);
    let out = plan_cycle(&plan);
    let sell = out
        .sells
        .iter()
        .find(|s| s.conid == 2 && s.reason == SellReason::FundingRotation)
        .expect("a funding sell is planned");
    assert!(
        sell.value_eur <= 0.12 * 8_000.0 + 1e-9,
        "sold {} of an 8000 position, above the 12% cap",
        sell.value_eur
    );
    let spent: f64 = out.buys.iter().map(|b| b.amount_eur).sum();
    assert!(
        spent <= sell.value_eur + 1e-9,
        "spent {spent} exceeds the capped proceeds {}",
        sell.value_eur
    );
}

#[test]
fn funding_sells_are_not_limited_in_number() {
    let mut buy = entry(1, 0.0, 0.5, Some(0.5));
    let mut s = crate::contrarian::neutral_signal();
    s.dip_score = 0.5;
    buy.signal = Some(s);
    buy.conviction = Some(0.2);
    let mut holds = Vec::new();
    for conid in 2..=4 {
        let mut h = entry(conid, 8_000.0, 0.1, Some(0.1));
        h.conviction = Some(0.1);
        holds.push(h);
    }
    let mut entries = vec![buy];
    entries.extend(holds);
    let out = plan_cycle(&input(entries, 0.0));
    let funding: Vec<_> = out
        .sells
        .iter()
        .filter(|s| s.reason == SellReason::FundingRotation)
        .collect();
    assert_eq!(
        funding.len(),
        3,
        "three positions must each fund the buy: {out:?}"
    );
    for s in funding {
        assert!(s.value_eur <= 0.12 * 8_000.0 + 1e-9, "{s:?}");
    }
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
    let mut e = entry(1, 1_000.0, 0.1, Some(0.58));
    e.average_cost_eur = 100.0;
    e.price_eur = Some(110.0);
    e.quantity = 10.0;
    let out = plan_cycle(&input(vec![e.clone()], 0.0));
    assert_eq!(out.sells.len(), 1);
    assert_eq!(out.sells[0].reason, SellReason::Scaleout10);
    assert!((out.sells[0].quantity - 3.0).abs() < 1e-9);
    let mut e2 = e.clone();
    e2.timing = Some(0.1);
    assert!(plan_cycle(&input(vec![e2], 0.0)).sells.is_empty());
}

#[test]
fn scaleout_stages_and_precedence() {
    let mk = |conid: i32, price: f64, stage: i64| {
        let mut e = entry(conid, 1_000.0, 0.1, Some(0.58));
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
    assert!((calculate_priority(true, 1000.0, 0.5, 25.0) - 1000.0).abs() < 1e-9);
    assert!((calculate_priority(true, 1000.0, 1.0, 25.0) - 1250.0).abs() < 1e-9);
    assert!((calculate_priority(true, 1000.0, 0.0, 25.0) - 750.0).abs() < 1e-9);
    assert!((calculate_priority(false, 1000.0, 0.0, 25.0) - 1250.0).abs() < 1e-9);
    assert!((calculate_priority(false, 1000.0, 1.0, 25.0) - 750.0).abs() < 1e-9);
}

#[test]
fn high_conviction_holdings_are_not_funding_sources() {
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
    assert!((entry(1, 0.0, 0.5, None).conviction() - 0.5).abs() < 1e-12);
    let mut e = entry(1, 0.0, 0.5, Some(0.9));
    e.conviction = Some(0.7);
    assert!((e.conviction() - 0.7).abs() < 1e-12);
}

#[test]
fn buy_rank_puts_the_higher_timing_score_first_when_budget_fits_one() {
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
    assert_eq!(keys, vec!["planner_min_trade_value".to_string()]);
}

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
    let mut e = entry(1, 1_000.0, 0.1, Some(0.9));
    e.average_cost_eur = 100.0;
    e.price_eur = Some(110.0);
    e.quantity = 10.0;
    e.allow_sell = false;
    assert!(plan_cycle(&input(vec![e], 0.0)).sells.is_empty());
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

#[test]
fn a_too_big_top_buy_is_scaled_down_to_the_budget_not_skipped() {
    let mut sa = crate::contrarian::neutral_signal();
    sa.dip_score = 0.5;
    let mut e = {
        let mut x = entry(1, 797.10, 0.2691, Some(0.5));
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
    let qty = b.quantity.unwrap();
    assert!((qty - 0.5741).abs() < 0.001, "qty {qty}");
    assert!((b.amount_eur - qty * 797.10).abs() < 1e-6);
    assert!(
        b.amount_eur >= 400.0,
        "still above the min trade: {}",
        b.amount_eur
    );
    let cost = b.amount_eur + 2.0 + b.amount_eur * 0.002;
    assert!(cost <= 460.45 + 1e-9, "cost {cost} exceeds budget");
}

#[test]
fn funding_sells_are_dropped_when_no_buy_survives() {
    let mut sa = crate::contrarian::neutral_signal();
    sa.dip_score = 0.5;
    let mut buy = entry(1, 0.0, 0.9, Some(0.5));
    buy.signal = Some(sa);
    let mut hold = entry(2, 8_000.0, 0.1, Some(0.1));
    hold.conviction = Some(0.1);
    let mut plan = input(vec![buy, hold], 1_000.0);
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

#[test]
fn funding_overweight_is_measured_against_the_planning_projection() {
    let mut sa = crate::contrarian::neutral_signal();
    sa.dip_score = 0.5;
    let mk = |projected: f64| {
        let mut buy = entry(1, 0.0, 0.5, Some(0.5));
        buy.signal = Some(sa.clone());
        let mut hold = entry(2, 9_000.0, 0.5, Some(0.1));
        hold.conviction = Some(0.1);
        let mut plan = input(vec![buy, hold], 1_000.0);
        plan.projected_deposits_eur = projected;
        plan.params.min_trade_eur = 0.0;
        plan
    };
    let out = plan_cycle(&mk(10_000.0));
    assert!(out.buys.iter().any(|b| b.conid == 1), "{out:?}");
    assert!(
        !out.sells
            .iter()
            .any(|s| s.reason == SellReason::FundingRotation),
        "overweight must be measured vs the planning total: {out:?}"
    );
    let out = plan_cycle(&mk(0.0));
    assert!(
        out.sells
            .iter()
            .any(|s| s.conid == 2 && s.reason == SellReason::FundingRotation),
        "{out:?}"
    );
}

#[test]
fn manual_bias_decays_linearly_to_zero() {
    assert!((decayed_manual_bias(2.0, 0, 0, 100) - 2.0).abs() < 1e-12);
    assert!((decayed_manual_bias(2.0, 0, 50, 100) - 1.0).abs() < 1e-12);
    assert_eq!(decayed_manual_bias(2.0, 0, 100, 100), 0.0);
    assert_eq!(decayed_manual_bias(2.0, 0, 200, 100), 0.0);
}

#[test]
fn manual_buy_enters_without_a_drawdown_tranche() {
    let mut e = entry(1, 0.0, 0.5, Some(0.9));
    e.manual_bias = 1.0;
    let mut plan = input(vec![e], 5_000.0);
    plan.params.min_trade_eur = 0.0;
    let out = plan_cycle(&plan);
    assert_eq!(out.buys.len(), 1, "{out:?}");
    assert_eq!(out.buys[0].reason, "manual_buy");
    assert!(!out.buys[0].fallback);
}

#[test]
fn manual_buy_enters_through_a_recent_sell_cooldown() {
    let mut e = entry(1, 0.0, 0.5, Some(0.9));
    e.manual_bias = 1.0;
    e.last_trade = Some(LastTrade {
        buy: false,
        ts: 1_800_000_000 - 3 * 86_400,
    });
    let mut plan = input(vec![e], 5_000.0);
    plan.params.min_trade_eur = 0.0;
    assert_eq!(plan_cycle(&plan).buys.len(), 1);
}

#[test]
fn manual_buy_is_protected_from_forced_exits_and_funding() {
    let mut e = entry(1, 1_000.0, 0.1, Some(0.58));
    e.average_cost_eur = 100.0;
    e.price_eur = Some(110.0);
    e.quantity = 10.0;
    e.manual_bias = 1.0;
    assert!(plan_cycle(&input(vec![e], 0.0)).sells.is_empty());

    let mut buy = entry(2, 0.0, 0.5, Some(0.5));
    let mut signal = crate::contrarian::neutral_signal();
    signal.dip_score = 0.5;
    buy.signal = Some(signal);
    let mut hold = entry(3, 8_000.0, 0.1, Some(0.1));
    hold.manual_bias = 1.0;
    hold.conviction = Some(0.1);
    let mut plan = input(vec![buy, hold], 1_000.0);
    plan.params.min_trade_eur = 0.0;
    let out = plan_cycle(&plan);
    assert!(
        !out.sells.iter().any(|s| s.conid == 3),
        "manual buy must not be a funding source: {out:?}"
    );
}

#[test]
fn manual_sell_trims_and_comes_first() {
    let mut e = entry(1, 1_000.0, 0.1, Some(0.1));
    e.manual_bias = -1.0;
    e.price_eur = Some(100.0);
    e.quantity = 10.0;
    let out = plan_cycle(&input(vec![e], 0.0));
    assert_eq!(out.sells.len(), 1, "{out:?}");
    assert_eq!(out.sells[0].reason, SellReason::Manual);
    assert!((out.sells[0].quantity - 1.0).abs() < 1e-12);
}

#[test]
fn manual_buy_can_fund_from_a_non_overweight_allowed_holding() {
    let mut buy = entry(1, 0.0, 0.5, Some(0.9));
    buy.manual_bias = 1.0;
    buy.conviction = Some(0.6);
    let mut hold = entry(2, 1_000.0, 0.2, Some(0.1));
    hold.conviction = Some(0.1);
    let mut plan = input(vec![buy, hold], 100.0);
    plan.params.min_trade_eur = 0.0;
    let out = plan_cycle(&plan);
    assert!(
        out.sells
            .iter()
            .any(|s| s.conid == 2 && s.reason == SellReason::FundingRotation),
        "{out:?}"
    );
    assert!(out.buys.iter().any(|b| b.conid == 1), "{out:?}");
}

#[test]
fn manual_buy_never_funds_from_a_disabled_sell() {
    let mut buy = entry(1, 0.0, 0.5, Some(0.9));
    buy.manual_bias = 1.0;
    buy.conviction = Some(0.6);
    let mut hold = entry(2, 1_000.0, 0.2, Some(0.1));
    hold.conviction = Some(0.1);
    hold.allow_sell = false;
    let mut plan = input(vec![buy, hold], 100.0);
    plan.params.min_trade_eur = 0.0;
    let out = plan_cycle(&plan);
    assert!(out.sells.is_empty(), "{out:?}");
}

#[test]
fn automatic_buy_does_not_fund_from_a_non_overweight_holding() {
    let mut buy = entry(1, 0.0, 0.5, Some(0.9));
    let mut signal = crate::contrarian::neutral_signal();
    signal.dd252 = -0.12;
    buy.signal = Some(signal);
    buy.conviction = Some(0.6);
    let mut hold = entry(2, 1_000.0, 0.2, Some(0.1));
    hold.conviction = Some(0.1);
    let mut plan = input(vec![buy, hold], 100.0);
    plan.params.min_trade_eur = 0.0;
    let out = plan_cycle(&plan);
    assert!(out.sells.is_empty(), "{out:?}");
}

#[test]
fn funding_sells_below_the_min_trade_are_not_planned() {
    let mut buy = entry(1, 0.0, 0.5, Some(0.9));
    buy.manual_bias = 1.0;
    buy.conviction = Some(0.6);
    let mut hold = entry(2, 300.0, 0.2, Some(0.1));
    hold.conviction = Some(0.1);
    let mut plan = input(vec![buy, hold], 100.0);
    plan.params.min_trade_eur = 400.0;
    let out = plan_cycle(&plan);
    assert!(out.sells.is_empty(), "{out:?}");
}

#[test]
fn manual_sells_below_the_min_trade_are_not_planned() {
    let mut e = entry(1, 300.0, 0.2, Some(0.1));
    e.manual_bias = -1.0;
    e.price_eur = Some(100.0);
    e.quantity = 3.0;
    let mut plan = input(vec![e], 0.0);
    plan.params.min_trade_eur = 400.0;
    let out = plan_cycle(&plan);
    assert!(out.sells.is_empty(), "{out:?}");
}

#[test]
fn forced_sells_below_the_min_trade_are_not_planned() {
    let mut e = entry(1, 300.0, 0.1, Some(0.58));
    e.average_cost_eur = 100.0;
    e.price_eur = Some(110.0);
    e.quantity = 10.0;
    let mut plan = input(vec![e], 0.0);
    plan.params.min_trade_eur = 400.0;
    let out = plan_cycle(&plan);
    assert!(out.sells.is_empty(), "{out:?}");
}

#[test]
fn deficit_sells_below_the_min_trade_are_not_planned() {
    let hold = entry(1, 300.0, 0.1, Some(0.1));
    let mut plan = input(vec![hold], -1_000.0);
    plan.params.min_trade_eur = 400.0;
    let out = plan_cycle(&plan);
    assert!(out.sells.is_empty(), "{out:?}");
}

#[test]
fn humanize_reason_covers_every_known_tag() {
    for (tag, label) in [
        ("scaleout_10", SellReason::Scaleout10.label()),
        ("scaleout_18", SellReason::Scaleout18.label()),
        ("exit_momentum", SellReason::MomentumRollover.label()),
        ("time_stop_rotation", SellReason::TimeStop.label()),
        ("funding_rotation_sell", SellReason::FundingRotation.label()),
        ("cash_deficit_repair", SellReason::CashDeficit.label()),
        ("manual_sell", SellReason::Manual.label()),
    ] {
        assert_eq!(humanize_reason(tag), label, "sell tag {tag}");
        assert!(!label.is_empty());
    }
    assert!(humanize_reason("entry_t3").contains("tranche 3"));
    assert!(humanize_reason("entry_t1").contains("tranche 1"));
    assert!(humanize_reason("rebalance_buy").contains("rebalance"));
    assert!(humanize_reason("manual_buy").contains("manual"));
    assert!(humanize_reason("convergence_fallback").contains("fallback"));
    assert_eq!(humanize_reason("something_new"), "something_new");
}

#[test]
fn steered_weights_without_biases_are_the_ai_ideals() {
    let out = steered_weights(&[0.5, 0.3, 0.2], &[0.0, 0.0, 0.0], 0.01);
    assert_eq!(out, vec![0.5, 0.3, 0.2]);
}

#[test]
fn steering_down_redistributes_the_freed_weight_to_the_unsteered() {
    let out = steered_weights(&[0.5, 0.3, 0.2], &[-5.0, 0.0, 0.0], 0.01);
    assert!(
        (out[0] - 0.45).abs() < 1e-9,
        "the steered name keeps its target: {out:?}"
    );
    assert!((out[1] - 0.33).abs() < 1e-9, "{out:?}");
    assert!((out[2] - 0.22).abs() < 1e-9, "{out:?}");
    assert!(
        (out.iter().sum::<f64>() - 1.0).abs() < 1e-9,
        "the sum is preserved: {out:?}"
    );
}

#[test]
fn steering_up_shrinks_the_unsteered_pro_rata() {
    let out = steered_weights(&[0.5, 0.3, 0.2], &[5.0, 0.0, 0.0], 0.01);
    assert!((out[0] - 0.55).abs() < 1e-9, "{out:?}");
    assert!((out[1] - 0.27).abs() < 1e-9, "{out:?}");
    assert!((out[2] - 0.18).abs() < 1e-9, "{out:?}");
    assert!((out.iter().sum::<f64>() - 1.0).abs() < 1e-9, "{out:?}");
}

#[test]
fn steering_below_zero_floors_the_name_and_redistributes_the_rest() {
    let out = steered_weights(&[0.03, 0.5, 0.47], &[-5.0, 0.0, 0.0], 0.01);
    assert_eq!(out[0], 0.0, "floored at zero: {out:?}");
    assert!((out.iter().sum::<f64>() - 1.0).abs() < 1e-9, "{out:?}");
    assert!(
        out[1] > 0.5 && out[2] > 0.47,
        "the freed weight lands on the others: {out:?}"
    );
}

#[test]
fn with_no_unsteered_names_there_is_nothing_to_redistribute_to() {
    let out = steered_weights(&[0.5, 0.5], &[-5.0, -5.0], 0.01);
    assert_eq!(out, vec![0.45, 0.45], "raw targets stand: {out:?}");
}
