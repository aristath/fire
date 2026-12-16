//! The deterministic contrarian signal — Sentinel's timing arithmetic, ported
//! line for line from `sentinel/strategy/contrarian.py`.
//!
//! Given a daily close series (oldest first), it computes the drawdown from
//! the rolling 252-day max, RSI-14, momentum over 20/60/120 days, and volatility
//! ratios, and folds them into one opportunity score in 0..1: how much of a dip
//! this is (`dip_score`), how oversold it is (`capitulation_score`), and whether
//! the short-term trend has turned up (`cycle_turn`). A freefall block zeroes
//! the score while momentum is sharply down on high volatility — catching a
//! falling knife is not a dip.
//!
//! This is the *deterministic* half of fire's timing brain. The other half is
//! the agent-judged [`crate::opportunities`] score; how the two mix is a
//! planner decision, not made here. Everything here is pure math over closes:
//! no I/O, no broker, no clock, so it is trivially testable and replayable by
//! a backtester.
//!
//! Fewer than [`MIN_SERIES`] closes is not a series: a neutral default signal
//! comes back, never a fabricated one.

use serde::Serialize;

/// Fewer closes than this and the signal is the neutral default.
pub const MIN_SERIES: usize = 130;

/// The lookback window for the recent-minimum drawdown, in trading days.
pub const RECENT_DD_WINDOW_DAYS: usize = 42;

fn clip(value: f64, min_value: f64, max_value: f64) -> f64 {
    value.max(min_value).min(max_value)
}

/// Population standard deviation (divides by n, matching the Python original).
fn stdev(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let var = values.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / values.len() as f64;
    var.sqrt()
}

/// Minimum rolling-252-day drawdown observed in the recent lookback window.
pub fn recent_dd252_min(closes_oldest_first: &[f64], window_days: usize) -> f64 {
    if closes_oldest_first.is_empty() {
        return 0.0;
    }
    let closes = closes_oldest_first;
    let start_idx = closes.len().saturating_sub(window_days.max(1));
    let mut mins = Vec::new();
    for (i, &close) in closes.iter().enumerate().skip(start_idx) {
        let roll_start = i.saturating_sub(251);
        let roll_max = closes[roll_start..=i].iter().copied().fold(0.0_f64, f64::max);
        let dd_i = if roll_max > 0.0 { close / roll_max - 1.0 } else { 0.0 };
        mins.push(dd_i);
    }
    mins.into_iter().fold(0.0, f64::min)
}

/// RSI over the last 14 moves. Fewer than 15 closes means neutral (50).
fn rsi14(closes: &[f64]) -> f64 {
    if closes.len() < 15 {
        return 50.0;
    }
    let mut gains = Vec::with_capacity(14);
    let mut losses = Vec::with_capacity(14);
    for i in (closes.len() - 14)..closes.len() {
        let delta = closes[i] - closes[i - 1];
        if delta >= 0.0 {
            gains.push(delta);
            losses.push(0.0);
        } else {
            gains.push(0.0);
            losses.push(-delta);
        }
    }
    let avg_gain = gains.iter().sum::<f64>() / 14.0;
    let avg_loss = losses.iter().sum::<f64>() / 14.0;
    if avg_loss <= 1e-12 {
        return 100.0;
    }
    let rs = avg_gain / avg_loss;
    100.0 - 100.0 / (1.0 + rs)
}

/// The full deterministic signal bundle for one close series.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct ContrarianSignal {
    /// Drawdown from the rolling 252-day maximum (≤ 0).
    pub dd252: f64,
    /// Minimum drawdown seen in the recent window (≤ 0).
    pub dd252_recent_min: f64,
    pub rsi14: f64,
    pub mom20: f64,
    pub mom60: f64,
    pub mom120: f64,
    /// Stdev of the last 20 log returns.
    pub vol20: f64,
    /// vol20 over the longer-window stdev — how elevated volatility is now.
    pub vol_ratio: f64,
    /// (abs(dd252) − 0.12) / 0.23, clipped to 0..1: how deep the dip is.
    pub dip_score: f64,
    /// (30 − rsi14) / 20, clipped to 0..1: how oversold.
    pub capitulation_score: f64,
    /// 1 when mom20 > mom60 and mom20 > −0.02: the short trend has turned.
    pub cycle_turn: i64,
    /// 1 when mom20 < −0.12 and vol_ratio > 1.5: freefall, not a dip.
    pub freefall_block: i64,
    /// 0.5·dip + 0.3·cap + 0.2·turn, clipped; zeroed while the freefall block is on.
    pub opp_score: f64,
    /// mom120 − 0.5·vol20: long-trend rank for ordering the core.
    pub core_rank: f64,
}

/// The neutral signal returned when the series is too short to mean anything.
pub fn neutral_signal() -> ContrarianSignal {
    ContrarianSignal {
        dd252: 0.0,
        dd252_recent_min: 0.0,
        rsi14: 50.0,
        mom20: 0.0,
        mom60: 0.0,
        mom120: 0.0,
        vol20: 0.0,
        vol_ratio: 1.0,
        dip_score: 0.0,
        capitulation_score: 0.0,
        cycle_turn: 0,
        freefall_block: 0,
        opp_score: 0.0,
        core_rank: 0.0,
    }
}

/// Compute the contrarian signal from a close series, oldest first.
pub fn compute_contrarian_signal(closes_oldest_first: &[f64]) -> ContrarianSignal {
    if closes_oldest_first.len() < MIN_SERIES {
        return neutral_signal();
    }
    let closes = closes_oldest_first;
    let last = closes[closes.len() - 1];
    let rolling = if closes.len() >= 252 { &closes[closes.len() - 252..] } else { closes };
    let rolling_max = rolling.iter().copied().fold(0.0_f64, f64::max);
    let dd252 = if rolling_max > 0.0 { last / rolling_max - 1.0 } else { 0.0 };
    let dd252_recent_min = recent_dd252_min(closes, RECENT_DD_WINDOW_DAYS);
    let rsi14 = rsi14(closes);
    let mom20 = if closes[closes.len() - 21] > 0.0 { last / closes[closes.len() - 21] - 1.0 } else { 0.0 };
    let mom60 = if closes[closes.len() - 61] > 0.0 { last / closes[closes.len() - 61] - 1.0 } else { 0.0 };
    let mom120 = if closes[closes.len() - 121] > 0.0 { last / closes[closes.len() - 121] - 1.0 } else { 0.0 };

    let returns: Vec<f64> = (1..closes.len())
        .filter(|&i| closes[i - 1] > 0.0 && closes[i] > 0.0)
        .map(|i| (closes[i] / closes[i - 1]).ln())
        .collect();
    let vol20 = if returns.len() >= 20 { stdev(&returns[returns.len() - 20..]) } else { 0.0 };
    let vol120 = if returns.len() >= 120 {
        stdev(&returns[returns.len() - 120..])
    } else if vol20 > 0.0 {
        vol20
    } else {
        1e-9
    };
    let vol_ratio = vol20 / vol120.max(1e-9);

    let dip = clip((dd252.abs() - 0.12) / 0.23, 0.0, 1.0);
    let cap = clip((30.0 - rsi14) / 20.0, 0.0, 1.0);
    let turn = if mom20 > mom60 && mom20 > -0.02 { 1 } else { 0 };
    let block = if mom20 < -0.12 && vol_ratio > 1.5 { 1 } else { 0 };
    let mut opp = 0.5 * dip + 0.3 * cap + 0.2 * turn as f64;
    if block == 1 {
        opp = 0.0;
    }
    let core_rank = mom120 - 0.5 * vol20;

    ContrarianSignal {
        dd252,
        dd252_recent_min,
        rsi14,
        mom20,
        mom60,
        mom120,
        vol20,
        vol_ratio,
        dip_score: dip,
        capitulation_score: cap,
        cycle_turn: turn,
        freefall_block: block,
        opp_score: clip(opp, 0.0, 1.0),
        core_rank,
    }
}

/// Apply the guarded event-memory boost to a raw opportunity score: on the first
/// cycle turn after a deeper recent drawdown than the entry dip, add a boost
/// scaled by how much deeper the recent minimum went. Never applies during a
/// freefall block or outside the first cycle turn.
pub fn effective_opportunity_score(
    raw_opp_score: f64,
    cycle_turn: i64,
    freefall_block: i64,
    recent_dd252_min_value: f64,
    entry_t1_dd: f64,
    entry_t3_dd: f64,
    max_boost: f64,
) -> f64 {
    let raw = clip(raw_opp_score, 0.0, 1.0);
    if freefall_block == 1 || cycle_turn != 1 {
        return raw;
    }
    if recent_dd252_min_value > entry_t1_dd {
        return raw;
    }
    let depth_den = (entry_t3_dd - entry_t1_dd).abs().max(1e-9);
    let depth = clip((recent_dd252_min_value.abs() - entry_t1_dd.abs()) / depth_den, 0.0, 1.0);
    let boost = max_boost * (0.4 + 0.6 * depth);
    clip(raw + boost, 0.0, 1.0)
}

/// How coarse one minimum tradable lot of a security is, relative to the
/// portfolio — the small-portfolio sizing class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LotClass {
    Standard,
    Coarse,
    Jumbo,
}

/// The lot-size classification: the euro cost of one lot including fees,
/// as a share of the portfolio, and the class that share falls into.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LotClassification {
    pub min_ticket_eur: f64,
    pub ticket_pct: f64,
    pub lot_class: LotClass,
}

/// The inputs to [`classify_lot_size`]: one lot's price and size in the listing
/// currency, the FX rate to euros, the portfolio value, the fee model, and the
/// two class thresholds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LotSizeParams {
    pub price: f64,
    pub lot_size: f64,
    pub fx_rate_to_eur: f64,
    pub portfolio_value_eur: f64,
    pub fee_fixed_eur: f64,
    pub fee_pct: f64,
    pub standard_max_pct: f64,
    pub coarse_max_pct: f64,
}

/// Classify one minimum tradable ticket against the portfolio.
pub fn classify_lot_size(p: LotSizeParams) -> LotClassification {
    let one_lot_local = (p.lot_size * p.price).max(0.0);
    let one_lot_eur = one_lot_local * p.fx_rate_to_eur.max(0.0);
    let min_ticket_eur =
        one_lot_eur + p.fee_fixed_eur.max(0.0) + one_lot_eur * p.fee_pct.max(0.0);
    let ticket_pct = if p.portfolio_value_eur <= 0.0 {
        1.0
    } else {
        min_ticket_eur / p.portfolio_value_eur
    };
    let lot_class = if ticket_pct <= p.standard_max_pct {
        LotClass::Standard
    } else if ticket_pct <= p.coarse_max_pct {
        LotClass::Coarse
    } else {
        LotClass::Jumbo
    };
    LotClassification {
        min_ticket_eur,
        ticket_pct,
        lot_class,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python's `round(x, 6)`: half-to-even on the scaled value. The oracle
    /// series were rounded this way, so the test series must be too or the
    /// last-digit differences leak into ratios like RSI.
    fn py_round6(x: f64) -> f64 {
        let y = x * 1e6;
        let fl = y.floor();
        let frac = y - fl;
        // half-to-even: exact .5 goes to the even neighbour, anything else
        // rounds away from zero as usual
        let r = if frac == 0.5 && (fl as i64) % 2 != 0 {
            fl + 1.0
        } else {
            y.round()
        };
        r / 1e6
    }

    /// The same LCG the Python oracle used, so the series (and every expected
    /// value below) is reproducible in Rust without embedding 300 floats.
    fn lcg_series(n: usize, seed: u64, start: f64, drift: f64, amplitude: f64) -> Vec<f64> {
        let mut state = seed;
        let mut price = start;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            state = (1103515245 * state + 12345) % (1u64 << 31);
            let r = state as f64 / (1u64 << 31) as f64;
            price *= 1.0 + (r - drift) * amplitude;
            out.push(py_round6(price));
        }
        out
    }

    /// Rise, then a sharp drawdown, then sideways — a dip with a turn.
    fn dip_series() -> Vec<f64> {
        let mut a: Vec<f64> = (0..200).map(|i| 100.0 * 1.004_f64.powi(i)).collect();
        let peak = *a.last().unwrap();
        for i in 0..60 {
            a.push(peak * 0.99_f64.powi(i + 1));
        }
        for i in 0..40 {
            let last = *a.last().unwrap();
            a.push(last * (1.0 + 0.0005 * if i % 2 == 0 { 1.0 } else { -1.0 }));
        }
        a.into_iter().map(py_round6).collect()
    }

    // The oracle's outputs were rounded to 12 dp, so agreement to 1e-9 is exact.
    const EPS: f64 = 1e-9;

    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < EPS, "expected {expected}, got {actual}");
    }

    /// Cross-checked against Sentinel's `compute_contrarian_signal` run on the
    /// same LCG series (seed 42, start 100, drift 0.48, amplitude 0.04).
    #[test]
    fn lcg_series_matches_python_oracle() {
        let closes = lcg_series(300, 42, 100.0, 0.48, 0.04);
        let sig = compute_contrarian_signal(&closes);
        assert_close(sig.dd252, -0.019320643343);
        assert_close(sig.dd252_recent_min, -0.037580164978);
        assert_close(sig.rsi14, 57.120198983404);
        assert_close(sig.mom20, 0.048532573039);
        assert_close(sig.mom60, 0.140401561248);
        assert_close(sig.mom120, 0.301273761147);
        assert_close(sig.vol20, 0.012472396553);
        assert_close(sig.vol_ratio, 1.00710507441);
        assert_close(sig.dip_score, 0.0);
        assert_close(sig.capitulation_score, 0.0);
        assert_eq!(sig.cycle_turn, 0);
        assert_eq!(sig.freefall_block, 0);
        assert_close(sig.opp_score, 0.0);
        assert_close(sig.core_rank, 0.295037562871);
    }

    /// The dip series: deep drawdown, turned short trend — dip 1.0, turn 1,
    /// opp 0.7, per the Python oracle.
    #[test]
    fn dip_series_matches_python_oracle() {
        let sig = compute_contrarian_signal(&dip_series());
        assert_close(sig.dd252, -0.452846092235);
        assert_close(sig.dd252_recent_min, -0.452846092235);
        assert_close(sig.rsi14, 49.987497965471);
        assert_close(sig.mom20, -0.000002502207);
        assert_close(sig.mom60, -0.182097153541);
        assert_close(sig.mom120, -0.407369823719);
        assert_close(sig.vol20, 0.000500000254);
        assert_close(sig.vol_ratio, 0.085453889601);
        assert_close(sig.dip_score, 1.0);
        assert_close(sig.capitulation_score, 0.0);
        assert_eq!(sig.cycle_turn, 1);
        assert_eq!(sig.freefall_block, 0);
        assert_close(sig.opp_score, 0.7);
        assert_close(sig.core_rank, -0.407619823846);
    }

    /// A persistent freefall with elevated volatility: Python gives
    /// freefall_block 0 here (vol_ratio 1.02 < 1.5) — the block needs both
    /// conditions; this pins the exact oracle values.
    #[test]
    fn freefall_series_matches_python_oracle() {
        let closes = lcg_series(260, 7, 200.0, 0.62, 0.06);
        let sig = compute_contrarian_signal(&closes);
        assert_close(sig.dd252, -0.856799293811);
        assert_close(sig.rsi14, 23.36169121438);
        assert_close(sig.mom20, -0.165861622099);
        assert_close(sig.vol20, 0.017878606252);
        assert_close(sig.vol_ratio, 1.018199432735);
        assert_close(sig.dip_score, 1.0);
        assert_close(sig.capitulation_score, 0.331915439281);
        assert_eq!(sig.cycle_turn, 0);
        assert_eq!(sig.freefall_block, 0);
        assert_close(sig.opp_score, 0.599574631784);
    }

    #[test]
    fn short_series_is_neutral_not_fabricated() {
        assert_eq!(compute_contrarian_signal(&[100.0; 100]), neutral_signal());
        assert_eq!(compute_contrarian_signal(&[]), neutral_signal());
        assert_eq!(compute_contrarian_signal(&[100.0; 129]), neutral_signal());
    }

    /// A quiet uptrend followed by violent alternating moves: mom20 < −0.12 and
    /// vol_ratio > 1.5, so the freefall block fires and zeroes the score.
    /// Values cross-checked against the Python oracle.
    #[test]
    fn freefall_block_zeroes_the_score() {
        let mut closes: Vec<f64> = (0..240).map(|i| 100.0 * 1.001_f64.powi(i)).collect();
        for i in 0..20 {
            let last = *closes.last().unwrap();
            closes.push(last * if i % 2 == 0 { 0.94 } else { 1.02 });
        }
        let sig = compute_contrarian_signal(&closes);
        assert_close(sig.mom20, -0.343431181393);
        assert_close(sig.vol_ratio, 2.197385153737);
        assert_eq!(sig.freefall_block, 1);
        assert_eq!(sig.opp_score, 0.0);
        assert_close(sig.dip_score, 0.971439919102);
    }

    /// Event-memory boost, cross-checked with the Python oracle: boosted to 0.85
    /// on a first cycle turn with a deeper recent minimum; untouched otherwise.
    #[test]
    fn effective_score_boost_matches_python_oracle() {
        assert_close(
            effective_opportunity_score(0.6, 1, 0, -0.30, -0.12, -0.28, 0.25),
            0.85,
        );
        // no cycle turn: raw
        assert_close(
            effective_opportunity_score(0.6, 0, 0, -0.30, -0.12, -0.28, 0.25),
            0.6,
        );
        // freefall: raw
        assert_close(
            effective_opportunity_score(0.6, 1, 1, -0.30, -0.12, -0.28, 0.25),
            0.6,
        );
        // recent minimum shallower than the entry dip: raw
        assert_close(
            effective_opportunity_score(0.6, 1, 0, -0.05, -0.12, -0.28, 0.25),
            0.6,
        );
    }

    /// Lot classification, cross-checked with the Python oracle.
    #[test]
    fn lot_classification_matches_python_oracle() {
        let params = |price, lot_size, fx, portfolio| LotSizeParams {
            price,
            lot_size,
            fx_rate_to_eur: fx,
            portfolio_value_eur: portfolio,
            fee_fixed_eur: 1.0,
            fee_pct: 0.001,
            standard_max_pct: 0.02,
            coarse_max_pct: 0.08,
        };
        let lot = classify_lot_size(params(55.5, 100.0, 0.12, 22000.0));
        assert_close(lot.min_ticket_eur, 667.666);
        assert_close(lot.ticket_pct, 0.030348454545454547);
        assert_eq!(lot.lot_class, LotClass::Coarse);
        // a cheap lot is standard, an empty portfolio makes everything jumbo
        assert_eq!(classify_lot_size(params(5.0, 1.0, 1.0, 22000.0)).lot_class, LotClass::Standard);
        assert_eq!(classify_lot_size(params(55.5, 100.0, 0.12, 0.0)).lot_class, LotClass::Jumbo);
    }
}
