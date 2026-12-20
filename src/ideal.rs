use rusqlite::Connection;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CashMode {
    Pct,
    Eur,
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct IdealParams {
    pub threshold: f64,
    pub strength: f64,
    pub max_cap_pct: f64,
    pub cash_mode: CashMode,
    pub cash_value: f64,
}

impl Default for IdealParams {
    fn default() -> Self {
        Self {
            threshold: 0.65,
            strength: 10.0,
            max_cap_pct: 25.0,
            cash_mode: CashMode::Pct,
            cash_value: 0.0,
        }
    }
}

impl IdealParams {
    pub fn investable_share(&self, total_eur: f64) -> f64 {
        match self.cash_mode {
            CashMode::Pct => 1.0 - (self.cash_value / 100.0).clamp(0.0, 1.0),
            CashMode::Eur => {
                if total_eur > 0.0 {
                    1.0 - (self.cash_value / total_eur).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            }
        }
    }

    pub fn hold_eur(&self, total_eur: f64) -> f64 {
        match self.cash_mode {
            CashMode::Pct => self.cash_value / 100.0 * total_eur,
            CashMode::Eur => self.cash_value,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct IdealWeight {
    pub symbol: String,
    pub score: f64,
    pub weight: f64,
}

pub fn tilted_weights(scores: &[f64], params: &IdealParams, total_eur: f64) -> Vec<f64> {
    let capacity = params.investable_share(total_eur);
    let cap = (params.max_cap_pct / 100.0).clamp(0.0, 1.0);
    if capacity <= 0.0 || cap <= 0.0 {
        return scores.iter().map(|_| 0.0).collect();
    }
    let mut tilted: Vec<f64> = Vec::new();
    for score in scores {
        if *score >= params.threshold {
            let exponent = (params.strength * (score - 0.5)).clamp(-20.0, 20.0);
            tilted.push(exponent.exp());
        } else {
            tilted.push(0.0);
        }
    }
    let total: f64 = tilted.iter().sum();
    if total <= 0.0 {
        return scores.iter().map(|_| 0.0).collect();
    }

    let mut free = capacity;
    let mut rest: Vec<usize> = (0..tilted.len()).filter(|&i| tilted[i] > 0.0).collect();
    let mut out = vec![0.0; tilted.len()];
    loop {
        if rest.is_empty() || free <= 0.0 {
            break;
        }
        let sum: f64 = rest.iter().map(|&i| tilted[i]).sum();
        if sum <= 0.0 {
            break;
        }
        let tentative: Vec<(usize, f64)> =
            rest.iter().map(|&i| (i, tilted[i] / sum * free)).collect();
        let over = |w: &f64| *w > cap + 1e-12;
        if !tentative.iter().any(|(_, w)| over(w)) {
            for (i, w) in tentative {
                out[i] = w;
            }
            break;
        }
        let mut keep: Vec<usize> = Vec::new();
        for (i, w) in tentative {
            if over(&w) {
                out[i] = cap;
                free -= cap;
            } else {
                keep.push(i);
            }
        }
        rest = keep;
    }
    out
}

pub fn ideal_weights(
    scores: &[(String, f64)],
    params: &IdealParams,
    total_eur: f64,
) -> Vec<IdealWeight> {
    let aligned: Vec<f64> = scores.iter().map(|(_, score)| *score).collect();
    let weights = tilted_weights(&aligned, params, total_eur);
    let mut out: Vec<IdealWeight> = scores
        .iter()
        .zip(weights)
        .map(|((symbol, score), weight)| IdealWeight {
            symbol: symbol.clone(),
            score: *score,
            weight,
        })
        .collect();
    out.retain(|w| w.weight > 0.0);
    out.sort_by(|a, b| {
        b.weight
            .partial_cmp(&a.weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    out
}

pub fn ideal_weights_by_conid(
    scores: &[(i32, f64)],
    params: &IdealParams,
    total_eur: f64,
) -> Vec<(i32, f64)> {
    let aligned: Vec<f64> = scores.iter().map(|(_, score)| *score).collect();
    let weights = tilted_weights(&aligned, params, total_eur);
    let mut out: Vec<(i32, f64)> = scores
        .iter()
        .zip(weights)
        .map(|((conid, _), weight)| (*conid, weight))
        .collect();
    out.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

pub fn params_from(conn: &Connection) -> IdealParams {
    let defaults = IdealParams::default();
    let num = |key: &str, fallback: f64| -> f64 {
        crate::settings::get(conn, key)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(fallback)
    };
    let mode = crate::settings::get(conn, crate::settings::IDEAL_CASH_MODE);
    let cash_mode = match mode.as_deref() {
        Some("eur") => CashMode::Eur,
        _ => CashMode::Pct,
    };
    let cash_value = crate::settings::get(conn, crate::settings::IDEAL_CASH_VALUE)
        .and_then(|v| v.parse::<f64>().ok())
        .or_else(|| {
            crate::settings::get(conn, crate::settings::IDEAL_CASH_PCT)
                .and_then(|v| v.parse::<f64>().ok())
        })
        .unwrap_or(defaults.cash_value);
    IdealParams {
        threshold: num(crate::settings::IDEAL_THRESHOLD, defaults.threshold),
        strength: num(crate::settings::IDEAL_STRENGTH, defaults.strength),
        max_cap_pct: num(crate::settings::IDEAL_MAX_CAP_PCT, defaults.max_cap_pct),
        cash_mode,
        cash_value,
    }
}

pub fn portfolio_total(conn: &Connection) -> rusqlite::Result<f64> {
    let rates = crate::fx::load_rates(conn).unwrap_or_default();
    let account = crate::sync::load_account(conn).unwrap_or(None);
    let mut total = 0.0;
    for p in crate::sync::load_positions(conn).unwrap_or_default() {
        if let Some(v) = crate::fx::to_eur(p.market_value, &p.currency, &rates) {
            total += v;
        }
    }
    if let Some(a) = account {
        if let Some(cash) = crate::fx::to_eur(a.cash, &a.currency, &rates) {
            total += cash;
        }
    }
    Ok(total)
}

pub fn refresh(conn: &mut Connection) -> rusqlite::Result<()> {
    let params = params_from(conn);
    let total = portfolio_total(conn)?;
    let rows = crate::convictions::load_convictions(conn)?;
    let pairs: Vec<(i32, f64)> = rows.iter().map(|row| (row.conid, row.score)).collect();
    for (conid, weight) in ideal_weights_by_conid(&pairs, &params, total) {
        conn.execute(
            "UPDATE securities SET conviction_ideal_weight = ?1 WHERE conid = ?2",
            rusqlite::params![weight, conid],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scores() -> Vec<(String, f64)> {
        vec![
            ("HIGH".to_string(), 0.90),
            ("MID".to_string(), 0.70),
            ("LOW".to_string(), 0.66),
        ]
    }

    #[test]
    fn zero_strength_is_equal_weight_among_qualifiers() {
        let params = IdealParams {
            strength: 0.0,
            max_cap_pct: 100.0,
            ..IdealParams::default()
        };
        let weights = ideal_weights(&scores(), &params, 10_000.0);
        assert_eq!(weights.len(), 3);
        for w in &weights {
            assert!((w.weight - 1.0 / 3.0).abs() < 1e-9, "{:?}", w);
        }
    }

    #[test]
    fn threshold_excludes_below_and_keeps_at() {
        let params = IdealParams {
            threshold: 0.70,
            ..IdealParams::default()
        };
        let weights = ideal_weights(&scores(), &params, 10_000.0);
        assert_eq!(weights.len(), 2);
        assert!(weights.iter().all(|w| w.score >= 0.70));
    }

    #[test]
    fn stronger_conviction_gets_more_weight() {
        let params = IdealParams {
            max_cap_pct: 100.0,
            ..IdealParams::default()
        };
        let weights = ideal_weights(&scores(), &params, 10_000.0);
        assert_eq!(weights[0].symbol, "HIGH");
        assert!(weights[0].weight > weights[1].weight);
        assert!(weights[1].weight > weights[2].weight);
    }

    #[test]
    fn cash_target_scales_the_total() {
        let params = IdealParams {
            cash_value: 20.0,
            max_cap_pct: 100.0,
            ..IdealParams::default()
        };
        let weights = ideal_weights(&scores(), &params, 10_000.0);
        let total: f64 = weights.iter().map(|w| w.weight).sum();
        assert!((total - 0.80).abs() < 1e-9, "{total}");
    }

    #[test]
    fn cap_pins_the_top_and_redistributes() {
        let params = IdealParams {
            max_cap_pct: 40.0,
            ..IdealParams::default()
        };
        let weights = ideal_weights(&scores(), &params, 10_000.0);
        assert!((weights[0].weight - 0.40).abs() < 1e-9, "{:?}", weights);
        let total: f64 = weights.iter().map(|w| w.weight).sum();
        assert!((total - 1.0).abs() < 1e-9, "{total}");
    }

    #[test]
    fn cap_can_leave_unavoidable_cash() {
        let params = IdealParams {
            max_cap_pct: 30.0,
            ..IdealParams::default()
        };
        let scores = vec![("A".to_string(), 0.90), ("B".to_string(), 0.80)];
        let weights = ideal_weights(&scores, &params, 10_000.0);
        let total: f64 = weights.iter().map(|w| w.weight).sum();
        assert!((total - 0.60).abs() < 1e-9, "{total}");
    }

    #[test]
    fn a_fixed_eur_hold_scales_by_the_total() {
        let params = IdealParams {
            cash_mode: CashMode::Eur,
            cash_value: 2_000.0,
            max_cap_pct: 100.0,
            ..IdealParams::default()
        };
        let weights = ideal_weights(&scores(), &params, 10_000.0);
        let total: f64 = weights.iter().map(|w| w.weight).sum();
        assert!((total - 0.80).abs() < 1e-9, "{total}");
        let big = ideal_weights(&scores(), &params, 20_000.0);
        let total: f64 = big.iter().map(|w| w.weight).sum();
        assert!((total - 0.90).abs() < 1e-9, "{total}");
    }

    #[test]
    fn no_qualifiers_is_empty() {
        let scores = vec![("A".to_string(), 0.40)];
        assert!(ideal_weights(&scores, &IdealParams::default(), 10_000.0).is_empty());
    }
}

#[cfg(test)]
mod refresh_tests {
    use super::*;

    #[test]
    fn refresh_stores_the_weight_on_each_conviction() {
        let path = std::env::temp_dir().join("fire-ideal-refresh.sqlite");
        let _ = std::fs::remove_file(&path);
        let mut conn = Connection::open(&path).unwrap();
        crate::securities::ensure(&conn).unwrap();
        conn.execute(
            "INSERT INTO securities (conid, symbol, isin, long_name, security_type, industry,
                category, subcategory, stock_type, exchange, currency, time_zone_id)
             VALUES (1, 'AAA', 'XX0000000001', 'A', 'STK', 'T', 'T', '', 'COMMON', 'X', 'EUR', 'UTC'),
                    (2, 'BBB', 'XX0000000002', 'B', 'STK', 'T', 'T', '', 'COMMON', 'X', 'EUR', 'UTC')",
            [],
        )
        .unwrap();
        crate::convictions::store_conviction(&mut conn, 1, 0.9, "why").unwrap();
        crate::convictions::store_conviction(&mut conn, 2, 0.4, "why").unwrap();
        crate::settings::set(&conn, crate::settings::IDEAL_MAX_CAP_PCT, "100").unwrap();
        crate::ideal::refresh(&mut conn).unwrap();
        let top: f64 = conn
            .query_row(
                "SELECT conviction_ideal_weight FROM securities WHERE conid = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let bottom: f64 = conn
            .query_row(
                "SELECT conviction_ideal_weight FROM securities WHERE conid = 2",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!((top - 1.0).abs() < 1e-9, "{top}");
        assert!((bottom).abs() < 1e-9, "{bottom}");
        std::fs::remove_file(path).ok();
    }
}
