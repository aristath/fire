//! The deterministic contrarian signal — Sentinel's timing arithmetic, ported
//! line for line from `sentinel/strategy/contrarian.py`, plus two deliberate
//! extensions the price history can support (see below).
//!
//! Given a daily close series (oldest first), it computes the drawdown from
//! the rolling 252-day max, RSI-14, momentum over 20/60/120 days, and volatility
//! ratios, and folds them into one opportunity score in 0..1: how much of a dip
//! this is (`dip_score`), how oversold it is (`capitulation_score`), and whether
//! the short-term trend has turned up (`cycle_turn`). A freefall block zeroes
//! the score while momentum is sharply down on high volatility — catching a
//! falling knife is not a dip.
//!
//! The two extensions beyond Sentinel:
//!
//! - **Volume-aware capitulation.** A washout is a *panic*: prices down on
//!   abnormally heavy turnover. When volume history exists, the capitulation
//!   term blends RSI oversold with the recent volume surge
//!   ([`CAP_VOLUME_WEIGHT`]); without volume data the term is pure RSI, which
//!   is exactly Sentinel's behavior.
//! - **Excess drawdown.** A fall that merely tracks the market is a systemic
//!   dip — the classic, reliably mean-reverting kind. A fall far *deeper* than
//!   the market is the name's own repricing, and the price series alone cannot
//!   say whether that repricing is justified — that case belongs to the
//!   fundamentals side. So the dip term is computed against a benchmark
//!   drawdown: the name is credited for the market's fall plus a personal
//!   allowance ([`DIP_EXCESS_ALLOWANCE`]), and no further. Without a benchmark
//!   the term uses the raw drawdown, again exactly Sentinel's behavior.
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

/// How much deeper than the market's drawdown a name may fall and still be
/// credited for the whole fall. Beyond this, the excess is the name's own
/// repricing — the price series can't call that an opportunity.
pub const DIP_EXCESS_ALLOWANCE: f64 = 0.15;

/// The share of the capitulation term that comes from the volume surge (the
/// rest from RSI oversold), when volume history exists.
pub const CAP_VOLUME_WEIGHT: f64 = 0.4;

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
    /// Average volume of the last 20 sessions over the trailing 120-session
    /// average — 1.0 when volume history is missing. A surge means the
    /// selling is panicked, not drifting.
    pub vol_surge: f64,
    /// The market benchmark's drawdown the signal was measured against
    /// (0.0 when no benchmark was supplied).
    pub dd252_benchmark: f64,
    /// dd252 minus dd252_benchmark: the fall beyond the market's.
    pub dd252_excess: f64,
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
        vol_surge: 1.0,
        dd252_benchmark: 0.0,
        dd252_excess: 0.0,
    }
}

/// The drawdown from the rolling 252-day maximum of a close series — the same
/// measure the signal applies to a name, exposed so a benchmark series can be
/// measured with it too.
pub fn dd252_from_closes(closes_oldest_first: &[f64]) -> f64 {
    if closes_oldest_first.is_empty() {
        return 0.0;
    }
    let last = closes_oldest_first[closes_oldest_first.len() - 1];
    let rolling = if closes_oldest_first.len() >= 252 {
        &closes_oldest_first[closes_oldest_first.len() - 252..]
    } else {
        closes_oldest_first
    };
    let rolling_max = rolling.iter().copied().fold(0.0_f64, f64::max);
    if rolling_max > 0.0 {
        last / rolling_max - 1.0
    } else {
        0.0
    }
}

/// Average volume of the last 20 sessions over the trailing 120-session
/// average. `None` when the volume history is too sparse to mean anything —
/// the caller then falls back to the volume-free behavior.
fn volume_surge(volumes_oldest_first: &[Option<f64>]) -> Option<f64> {
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let recent: Vec<f64> = volumes_oldest_first
        .iter()
        .rev()
        .take(20)
        .flatten()
        .copied()
        .filter(|v| *v > 0.0)
        .collect();
    let base: Vec<f64> = volumes_oldest_first
        .iter()
        .rev()
        .take(120)
        .flatten()
        .copied()
        .filter(|v| *v > 0.0)
        .collect();
    if recent.len() < 10 || base.len() < 40 || base.len() <= recent.len() {
        return None;
    }
    let base_mean = mean(&base);
    if base_mean <= 0.0 {
        return None;
    }
    Some(mean(&recent) / base_mean)
}

/// Compute the contrarian signal from a close series, oldest first. The
/// volumes ride along (same days as the closes, `None` where the bar carries
/// none) and the benchmark is the market's own drawdown over the same
/// window, when one is known. Without volumes and without a benchmark the
/// result is exactly Sentinel's arithmetic.
pub fn compute_contrarian_signal(
    closes_oldest_first: &[f64],
    volumes_oldest_first: &[Option<f64>],
    benchmark_dd252: Option<f64>,
) -> ContrarianSignal {
    if closes_oldest_first.len() < MIN_SERIES {
        return neutral_signal();
    }
    let closes = closes_oldest_first;
    let dd252 = dd252_from_closes(closes);
    let dd252_recent_min = recent_dd252_min(closes, RECENT_DD_WINDOW_DAYS);
    let rsi14 = rsi14(closes);
    let last = closes[closes.len() - 1];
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

    // The dip term, measured against the market: the name is credited for the
    // benchmark's fall plus a personal allowance, and no further. A name that
    // merely tracks the market keeps its full drawdown credit.
    let dd_benchmark = benchmark_dd252.unwrap_or(0.0);
    let credited_dd = match benchmark_dd252 {
        Some(b) => dd252.max(b - DIP_EXCESS_ALLOWANCE),
        None => dd252,
    };
    let dip = clip((credited_dd.abs() - 0.12) / 0.23, 0.0, 1.0);

    // The capitulation term: RSI oversold, plus the volume surge when the
    // history supports it. Without volumes this is Sentinel's pure RSI term.
    let rsi_part = clip((30.0 - rsi14) / 20.0, 0.0, 1.0);
    let surge = if volumes_oldest_first.len() >= closes.len().min(MIN_SERIES) {
        volume_surge(volumes_oldest_first)
    } else {
        None
    };
    let (cap, vol_surge) = match surge {
        Some(s) => (
            clip(
                (1.0 - CAP_VOLUME_WEIGHT) * rsi_part
                    + CAP_VOLUME_WEIGHT * clip(s - 1.0, 0.0, 1.0),
                0.0,
                1.0,
            ),
            s,
        ),
        None => (rsi_part, 1.0),
    };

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
        vol_surge,
        dd252_benchmark: dd_benchmark,
        dd252_excess: dd252 - dd_benchmark,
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
        let sig = compute_contrarian_signal(&closes, &[], None);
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
        let sig = compute_contrarian_signal(&dip_series(), &[], None);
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
        let sig = compute_contrarian_signal(&closes, &[], None);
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
        assert_eq!(compute_contrarian_signal(&[100.0; 100], &[], None), neutral_signal());
        assert_eq!(compute_contrarian_signal(&[], &[], None), neutral_signal());
        assert_eq!(compute_contrarian_signal(&[100.0; 129], &[], None), neutral_signal());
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
        let sig = compute_contrarian_signal(&closes, &[], None);
        assert_close(sig.mom20, -0.343431181393);
        assert_close(sig.vol_ratio, 2.197385153737);
        assert_eq!(sig.freefall_block, 1);
        assert_eq!(sig.opp_score, 0.0);
        assert_close(sig.dip_score, 0.971439919102);
    }

    /// The dip series with panic volume: prices washed out on heavy turnover
    /// earn more capitulation credit than the same prices on drifting volume.
    #[test]
    fn panic_volume_raises_the_capitulation_term() {
        let closes = dip_series();
        let flat: Vec<Option<f64>> = closes.iter().map(|_| Some(10_000.0)).collect();
        let mut panic = flat.clone();
        // the last 20 sessions — the washout — trade 2.5x the normal volume
        for v in panic.iter_mut().rev().take(20) {
            *v = Some(25_000.0);
        }
        let calm = compute_contrarian_signal(&closes, &flat, None);
        let loud = compute_contrarian_signal(&closes, &panic, None);
        assert_close(calm.vol_surge, 1.0);
        // the trailing 120-session base includes the surge days, so the
        // surge reads 2.0x, not 2.5x — the baseline is dampened by design
        assert_close(loud.vol_surge, 2.0);
        assert!(loud.capitulation_score > calm.capitulation_score);
        // rsi ~ 50 here, so the calm cap is 0; the panic cap rides the surge
        assert_close(calm.capitulation_score, 0.0);
        assert_close(loud.capitulation_score, 0.4 * 1.0);
        // volumes alone don't move the other terms
        assert_close(calm.opp_score, loud.opp_score - 0.3 * 0.4);
        // and absent volumes keep Sentinel's pure-RSI behavior
        let bare = compute_contrarian_signal(&closes, &[], None);
        assert_close(bare.capitulation_score, calm.capitulation_score);
    }

    /// Excess drawdown: the name is credited for the market's fall plus the
    /// allowance, and no further. A name tracking the market keeps its full
    /// dip credit; a name cratering far beyond it is discounted.
    #[test]
    fn excess_drawdown_discounts_only_the_fall_beyond_the_market() {
        let closes = dip_series(); // dd252 ~ -0.4528, raw dip = 1.0

        // a market also down ~40%: the name's fall is within the allowance of
        // the market's — full credit, dip unchanged
        let systemic = compute_contrarian_signal(&closes, &[], Some(-0.40));
        assert_close(systemic.dd252_benchmark, -0.40);
        assert_close(systemic.dd252_excess, systemic.dd252 - (-0.40));
        assert_close(systemic.dip_score, 1.0);

        // a flat market: the name fell 45% on its own — credited with at most
        // the 15% allowance beyond zero, so dip ~ (0.15-0.12)/0.23 = 0.13
        let idiosyncratic = compute_contrarian_signal(&closes, &[], Some(0.0));
        assert_close(idiosyncratic.dip_score, (0.15 - 0.12) / 0.23);

        // a mildly down market (-10%): credited 25% -> dip (0.25-0.12)/0.23
        let beyond = compute_contrarian_signal(&closes, &[], Some(-0.10));
        assert_close(beyond.dip_score, (0.25 - 0.12) / 0.23);

        // and with no benchmark at all, Sentinel's raw-drawdown behavior
        let bare = compute_contrarian_signal(&closes, &[], None);
        assert_close(bare.dip_score, 1.0);
        assert_close(bare.dd252_benchmark, 0.0);
    }

    /// dd252_from_closes is the same rolling-max measure the signal uses.
    #[test]
    fn dd252_helper_matches_the_signal() {
        let closes = dip_series();
        let sig = compute_contrarian_signal(&closes, &[], None);
        assert_close(dd252_from_closes(&closes), sig.dd252);
        assert_close(dd252_from_closes(&[]), 0.0);
    }
}
