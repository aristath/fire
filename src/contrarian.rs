use serde::Serialize;

pub const MIN_SERIES: usize = 130;

pub const RECENT_DD_WINDOW_DAYS: usize = 42;

pub const CAP_VOLUME_WEIGHT: f64 = 0.4;

fn clip(value: f64, min_value: f64, max_value: f64) -> f64 {
    value.max(min_value).min(max_value)
}

fn stdev(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let var = values.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / values.len() as f64;
    var.sqrt()
}

pub fn recent_dd252_min(closes_oldest_first: &[f64], window_days: usize) -> f64 {
    if closes_oldest_first.is_empty() {
        return 0.0;
    }
    let closes = closes_oldest_first;
    let start_idx = closes.len().saturating_sub(window_days.max(1));
    let mut mins = Vec::new();
    for (i, &close) in closes.iter().enumerate().skip(start_idx) {
        let roll_start = i.saturating_sub(251);
        let roll_max = closes[roll_start..=i]
            .iter()
            .copied()
            .fold(0.0_f64, f64::max);
        let dd_i = if roll_max > 0.0 {
            close / roll_max - 1.0
        } else {
            0.0
        };
        mins.push(dd_i);
    }
    mins.into_iter().fold(0.0, f64::min)
}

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

#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct ContrarianSignal {
    pub dd252: f64,
    pub dd252_recent_min: f64,
    pub rsi14: f64,
    pub mom20: f64,
    pub mom60: f64,
    pub mom120: f64,
    pub vol20: f64,
    pub vol_ratio: f64,
    pub dip_score: f64,
    pub capitulation_score: f64,
    pub cycle_turn: i64,
    pub freefall_block: i64,
    pub opp_score: f64,
    pub core_rank: f64,
    pub vol_surge: f64,
}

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
    }
}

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

pub fn compute_contrarian_signal(
    closes_oldest_first: &[f64],
    volumes_oldest_first: &[Option<f64>],
) -> ContrarianSignal {
    if closes_oldest_first.len() < MIN_SERIES {
        return neutral_signal();
    }
    let closes = closes_oldest_first;
    let last = closes[closes.len() - 1];
    let rolling = if closes.len() >= 252 {
        &closes[closes.len() - 252..]
    } else {
        closes
    };
    let rolling_max = rolling.iter().copied().fold(0.0_f64, f64::max);
    let dd252 = if rolling_max > 0.0 {
        last / rolling_max - 1.0
    } else {
        0.0
    };
    let dd252_recent_min = recent_dd252_min(closes, RECENT_DD_WINDOW_DAYS);
    let rsi14 = rsi14(closes);
    let last = closes[closes.len() - 1];
    let mom20 = if closes[closes.len() - 21] > 0.0 {
        last / closes[closes.len() - 21] - 1.0
    } else {
        0.0
    };
    let mom60 = if closes[closes.len() - 61] > 0.0 {
        last / closes[closes.len() - 61] - 1.0
    } else {
        0.0
    };
    let mom120 = if closes[closes.len() - 121] > 0.0 {
        last / closes[closes.len() - 121] - 1.0
    } else {
        0.0
    };

    let returns: Vec<f64> = (1..closes.len())
        .filter(|&i| closes[i - 1] > 0.0 && closes[i] > 0.0)
        .map(|i| (closes[i] / closes[i - 1]).ln())
        .collect();
    let vol20 = if returns.len() >= 20 {
        stdev(&returns[returns.len() - 20..])
    } else {
        0.0
    };
    let vol120 = if returns.len() >= 120 {
        stdev(&returns[returns.len() - 120..])
    } else if vol20 > 0.0 {
        vol20
    } else {
        1e-9
    };
    let vol_ratio = vol20 / vol120.max(1e-9);

    let dip = clip((dd252.abs() - 0.12) / 0.23, 0.0, 1.0);

    let rsi_part = clip((30.0 - rsi14) / 20.0, 0.0, 1.0);
    let surge = if volumes_oldest_first.len() >= closes.len().min(MIN_SERIES) {
        volume_surge(volumes_oldest_first)
    } else {
        None
    };
    let (cap, vol_surge) = match surge {
        Some(s) => (
            clip(
                (1.0 - CAP_VOLUME_WEIGHT) * rsi_part + CAP_VOLUME_WEIGHT * clip(s - 1.0, 0.0, 1.0),
                0.0,
                1.0,
            ),
            s,
        ),
        None => (rsi_part, 1.0),
    };

    let turn = if mom20 > mom60 && mom20 > -0.02 { 1 } else { 0 };
    let block = if mom20 < -0.12 && vol_ratio > 1.5 {
        1
    } else {
        0
    };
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn py_round6(x: f64) -> f64 {
        let y = x * 1e6;
        let fl = y.floor();
        let frac = y - fl;
        let r = if frac == 0.5 && (fl as i64) % 2 != 0 {
            fl + 1.0
        } else {
            y.round()
        };
        r / 1e6
    }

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

    const EPS: f64 = 1e-9;

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < EPS,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn lcg_series_matches_python_oracle() {
        let closes = lcg_series(300, 42, 100.0, 0.48, 0.04);
        let sig = compute_contrarian_signal(&closes, &[]);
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

    #[test]
    fn dip_series_matches_python_oracle() {
        let sig = compute_contrarian_signal(&dip_series(), &[]);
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

    #[test]
    fn freefall_series_matches_python_oracle() {
        let closes = lcg_series(260, 7, 200.0, 0.62, 0.06);
        let sig = compute_contrarian_signal(&closes, &[]);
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
        assert_eq!(
            compute_contrarian_signal(&[100.0; 100], &[]),
            neutral_signal()
        );
        assert_eq!(compute_contrarian_signal(&[], &[]), neutral_signal());
        assert_eq!(
            compute_contrarian_signal(&[100.0; 129], &[]),
            neutral_signal()
        );
    }

    #[test]
    fn freefall_block_zeroes_the_score() {
        let mut closes: Vec<f64> = (0..240).map(|i| 100.0 * 1.001_f64.powi(i)).collect();
        for i in 0..20 {
            let last = *closes.last().unwrap();
            closes.push(last * if i % 2 == 0 { 0.94 } else { 1.02 });
        }
        let sig = compute_contrarian_signal(&closes, &[]);
        assert_close(sig.mom20, -0.343431181393);
        assert_close(sig.vol_ratio, 2.197385153737);
        assert_eq!(sig.freefall_block, 1);
        assert_eq!(sig.opp_score, 0.0);
        assert_close(sig.dip_score, 0.971439919102);
    }

    #[test]
    fn panic_volume_raises_the_capitulation_term() {
        let closes = dip_series();
        let flat: Vec<Option<f64>> = closes.iter().map(|_| Some(10_000.0)).collect();
        let mut panic = flat.clone();
        for v in panic.iter_mut().rev().take(20) {
            *v = Some(25_000.0);
        }
        let calm = compute_contrarian_signal(&closes, &flat);
        let loud = compute_contrarian_signal(&closes, &panic);
        assert_close(calm.vol_surge, 1.0);
        assert_close(loud.vol_surge, 2.0);
        assert!(loud.capitulation_score > calm.capitulation_score);
        assert_close(calm.capitulation_score, 0.0);
        assert_close(loud.capitulation_score, 0.4 * 1.0);
        assert_close(calm.opp_score, loud.opp_score - 0.3 * 0.4);
        let bare = compute_contrarian_signal(&closes, &[]);
        assert_close(bare.capitulation_score, calm.capitulation_score);
    }
}
