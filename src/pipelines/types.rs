use serde::{Deserialize, Serialize};

pub const VALID_COLUMNS: &[&str] = &[
    "conid",
    "symbol",
    "isin",
    "cusip",
    "long_name",
    "security_type",
    "industry",
    "category",
    "subcategory",
    "stock_type",
    "exchange",
    "currency",
    "time_zone_id",
    "size_increment",
    "suggested_size_increment",
    "allow_buy",
    "allow_sell",
    "venue_override",
    "conviction_score",
    "conviction_rationale",
    "conviction_updated_at",
    "conviction_ideal_weight",
    "contrarian_score",
    "contrarian_bundle",
    "contrarian_computed_at",
    "opportunity_score",
    "opportunity_reasoning",
    "opportunity_dimensions",
    "opportunity_fetched_at",
    "position_quantity",
    "position_average_cost",
    "position_market_price",
    "position_currency",
    "position_market_value",
    "position_unrealized_pnl",
    "position_realized_pnl",
    "position_synced_at",
    "price_value",
    "price_currency",
    "price_fetched_at",
    "timing_score",
    "timing_reasoning",
    "timing_as_of",
];

pub fn is_valid_column(name: &str) -> bool {
    VALID_COLUMNS.contains(&name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SaveKind {
    Conviction,
    Opportunity,
    Timing,
    Price,
}

impl SaveKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SaveKind::Conviction => "conviction",
            SaveKind::Opportunity => "opportunity",
            SaveKind::Timing => "timing",
            SaveKind::Price => "price",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "conviction" => Some(SaveKind::Conviction),
            "opportunity" => Some(SaveKind::Opportunity),
            "timing" => Some(SaveKind::Timing),
            "price" => Some(SaveKind::Price),
            _ => None,
        }
    }

    pub fn score_column(&self) -> &'static str {
        match self {
            SaveKind::Conviction => "conviction_score",
            SaveKind::Opportunity => "opportunity_score",
            SaveKind::Timing => "timing_score",
            SaveKind::Price => "price_value",
        }
    }

    pub fn reasoning_column(&self) -> &'static str {
        match self {
            SaveKind::Conviction => "conviction_rationale",
            SaveKind::Opportunity => "opportunity_reasoning",
            SaveKind::Timing => "timing_reasoning",
            SaveKind::Price => "",
        }
    }

    pub fn timestamp_column(&self) -> &'static str {
        match self {
            SaveKind::Conviction => "conviction_updated_at",
            SaveKind::Opportunity => "opportunity_fetched_at",
            SaveKind::Timing => "timing_as_of",
            SaveKind::Price => "price_fetched_at",
        }
    }

    pub fn details_column(&self) -> Option<&'static str> {
        match self {
            SaveKind::Opportunity => Some("opportunity_dimensions"),
            _ => None,
        }
    }

    pub fn currency_column(&self) -> Option<&'static str> {
        match self {
            SaveKind::Price => Some("price_currency"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineDef {
    pub id: String,
    pub enabled: bool,
    pub prompt_template: String,
    pub freshness_column: String,
    pub freshness_secs: i64,
    pub timeout_secs: i64,
    pub interval_secs: i64,
    pub save_kind: SaveKind,
    pub expose_columns: Vec<String>,
    pub include_previous: bool,
    pub workdir_suffix: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PipelineRunResult {
    pub pipeline_id: String,
    pub total_securities: usize,
    pub stale_securities: usize,
    pub sessions_launched: usize,
    pub sessions_failed: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PipelineStatus {
    #[serde(flatten)]
    pub def: PipelineDef,
    pub last_run_at: Option<i64>,
}
