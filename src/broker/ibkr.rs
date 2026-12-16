//! The IBKR adapter — the only place in fire that knows IBKR exists.
//!
//! This is the **adapter** side of the seam: it implements [`Broker`] by
//! talking to Interactive Brokers through `ibapi`, and it owns every piece of
//! IBKR-specific machinery — connecting, building contracts, folding market
//! data ticks, and translating IBKR's errors into fire's [`BrokerError`].
//!
//! Nothing outside this module may import `ibapi`. If fire's logic ever needs
//! an IBKR concept, the fix is a new method on the [`Broker`] trait (in fire's
//! language), implemented here — not a leak of IBKR types inward.

use std::time::Duration;

use ibapi::contracts::ContractBuilder;
use ibapi::prelude::*;

// fire's jobs run on spawned tokio tasks and hold a broker across await points,
// which requires `ibapi::Client` to be `Send` (and `Sync` if a broker is ever
// shared). `Client` gets those auto-derived from its fields (all `Arc`s, no
// `Rc`/`RefCell`); these are compile-time proof that stays true unless ibapi's
// internals ever change.
const fn _assert_send_sync<T: Send + Sync + ?Sized>() {}
const _: () = _assert_send_sync::<Client>();

use crate::broker::{
    Account, Broker, BrokerError, FxPair, FxRate, Position, SearchHit, Security, SecurityDetails,
};
// fire's `Quote`, aliased so it does not collide with ibapi's `Quote` (which
// the prelude glob also brings in). The two are never confused: `Quote` below
// is ibapi's (ticks folded into one), `FireQuote` is fire's domain type.
use crate::broker::Quote as FireQuote;

/// How long to wait for IBKR to finish a one-shot price snapshot. IBKR ends a
/// snapshot on its own within ~11s at the latest; this only bounds a snapshot
/// that never ends.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);

/// IBKR paces symbol searches: at least one second between successive
/// `reqMatchingSymbols` calls (docs: stock-symbol-search). The rule is a
/// vendor fact, so it lives in the adapter — and process-wide, because every
/// web request builds its own broker and they must not be able to out-pace
/// each other.
const SEARCH_PACE: Duration = Duration::from_secs(1);
static SEARCH_PACING: tokio::sync::Mutex<Option<std::time::Instant>> =
    tokio::sync::Mutex::const_new(None);

/// An ISIN is 12 characters: a two-letter country code followed by ten
/// alphanumeric ones. Shape-checking lets the search route identifiers down
/// the contract-details path without a registry lookup; a false negative just
/// means a ticker-prefix search, which is harmless.
fn looks_like_isin(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 12
        && b[..2].iter().all(|c| c.is_ascii_alphabetic())
        && b[2..].iter().all(|c| c.is_ascii_alphanumeric())
}

/// fire's Security -> an IBKR stock contract. The adapter owns this
/// translation; fire never sees a `Contract`.
fn stock_contract(security: &Security) -> Result<Contract, BrokerError> {
    ContractBuilder::new()
        .symbol(security.symbol.as_str())
        .security_type(SecurityType::Stock)
        .exchange(security.exchange.as_str())
        .build()
        .map_err(|_| BrokerError::SecurityNotFound(security.symbol.clone()))
}

/// Fold a snapshot's ticks into fire's quote chain: last, else bid/ask mid,
/// else close. None of those is no price.
fn quote_from(ticks: &[TickTypes], security: &Security) -> Result<FireQuote, BrokerError> {
    let quote = Quote::from_ticks(ticks.iter());
    let mid = match (quote.bid, quote.ask) {
        (Some(bid), Some(ask)) => Some((bid + ask) / 2.0),
        _ => None,
    };
    match quote.last.or(mid).or(quote.close) {
        Some(price) => Ok(FireQuote {
            security: security.clone(),
            price,
            bid: quote.bid,
            ask: quote.ask,
        }),
        None => Err(BrokerError::NoPrice(security.symbol.clone())),
    }
}

/// Fold one IBKR contract-details row into fire's reference-data type. The
/// ISIN rides in `sec_id_list` as a tagged value, not a field; an empty CUSIP
/// means "not US-listed" and is stored as absent.
fn details_from(d: &ibapi::contracts::ContractDetails) -> SecurityDetails {
    SecurityDetails {
        conid: d.contract.contract_id,
        symbol: d.contract.symbol.0.clone(),
        isin: d
            .sec_id_list
            .iter()
            .find(|t| t.tag == "ISIN")
            .map(|t| t.value.clone())
            .unwrap_or_default(),
        cusip: (!d.cusip.is_empty()).then(|| d.cusip.clone()),
        long_name: d.long_name.clone(),
        // `security_type` lives on the contract; keep IBKR's wire code ("STK").
        security_type: d
            .contract
            .security_type
            .as_ref()
            .map(|st| st.as_str().to_string())
            .unwrap_or_default(),
        industry: d.industry.clone(),
        category: d.category.clone(),
        subcategory: d.subcategory.clone(),
        stock_type: d.stock_type.clone(),
        exchange: d.contract.exchange.0.clone(),
        currency: d.contract.currency.0.clone(),
        time_zone_id: d.time_zone_id.clone(),
        size_increment: d.size_increment,
        suggested_size_increment: d.suggested_size_increment,
    }
}

/// A [`Broker`] backed by a live IBKR connection.
pub struct IbkrBroker {
    client: Client,
}

impl IbkrBroker {
    /// Attach to an already-authenticated IB Gateway.
    ///
    /// Authentication is the Gateway's job (see `deploy/ib-gateway`); this just
    /// connects to the session it holds. `addr` is the API socket, e.g.
    /// `"127.0.0.1:4001"`; `client_id` must be unique per connection.
    pub async fn connect(addr: &str, client_id: i32) -> Result<Self, BrokerError> {
        let client = Client::connect(addr, client_id)
            .await
            .map_err(|e| BrokerError::BrokerUnavailable(e.to_string()))?;
        Ok(Self { client })
    }
}

/// Map IBKR's error type into fire's vocabulary. This is the anti-corruption
/// boundary for errors: `ibapi::Error` stops here and never travels further in.
impl From<ibapi::Error> for BrokerError {
    fn from(e: ibapi::Error) -> Self {
        BrokerError::Other(e.to_string())
    }
}

impl Broker for IbkrBroker {
    async fn holdings(&self) -> Result<Vec<Position>, BrokerError> {
        // The account-updates feed carries the full position picture — quantity,
        // cost, market value, and P&L — in one consistent subscription, and it
        // needs no market-data subscription.
        let accounts = self.client.managed_accounts().await?;
        let Some(account) = accounts.first() else {
            return Ok(Vec::new());
        };
        let mut stream = self
            .client
            .account_updates(account.as_str())
            .await?
            .filter_data();
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            match item? {
                AccountUpdate::PortfolioValue(v) => out.push(Position {
                    security: Security {
                        symbol: v.contract.symbol.0.clone(),
                        exchange: v.contract.exchange.0.clone(),
                    },
                    quantity: v.position,
                    average_cost: v.average_cost,
                    market_price: v.market_price,
                    market_value: v.market_value,
                    unrealized_pnl: v.unrealized_pnl,
                    realized_pnl: v.realized_pnl,
                }),
                AccountUpdate::End => break,
                // Account-level values and the snapshot timestamp ride the same
                // stream; fire does not need them here.
                AccountUpdate::AccountValue(_) | AccountUpdate::UpdateTime(_) => {}
            }
        }
        Ok(out)
    }

    async fn account(&self) -> Result<Account, BrokerError> {
        let mut stream = self
            .client
            .account_summary("All", AccountSummaryTags::ALL)
            .await?
            .filter_data();

        let mut account = Account::default();
        while let Some(row) = stream.next().await {
            let summary = match row? {
                AccountSummaryResult::Summary(s) => s,
                AccountSummaryResult::End => break,
            };
            // Base-currency totals only; per-currency ledgers carry distinct
            // tags (e.g. `NetLiquidationByCurrency`), so exact matches stay on
            // the base picture.
            let value = summary.value.parse().unwrap_or(0.0);
            match summary.tag.as_str() {
                "NetLiquidation" => {
                    account.net_liquidation = value;
                    account.currency = summary.currency.clone();
                }
                "TotalCashValue" => account.cash = value,
                "BuyingPower" => account.buying_power = value,
                _ => {}
            }
        }
        Ok(account)
    }

    async fn current_price(&self, security: &Security) -> Result<FireQuote, BrokerError> {
        let contract = stock_contract(security)?;
        let ticks = self
            .client
            .market_data(&contract)
            .fetch_snapshot(SNAPSHOT_TIMEOUT)
            .await?;
        quote_from(&ticks, security)
    }

    async fn delayed_price(&self, security: &Security) -> Result<FireQuote, BrokerError> {
        // The free delayed tier is a vendor fact: switch this connection's
        // market-data type, then snapshot as usual. Venues the free tier does
        // not cover answer with their own error — which is the answer: this
        // security is not priceable here without an agent or a subscription.
        self.client
            .switch_market_data_type(ibapi::market_data::MarketDataType::Delayed)
            .await?;
        let contract = stock_contract(security)?;
        let ticks = self
            .client
            .market_data(&contract)
            .fetch_snapshot(SNAPSHOT_TIMEOUT)
            .await?;
        quote_from(&ticks, security)
    }

    async fn fx_rates(&self, pairs: &[FxPair]) -> Result<Vec<FxRate>, BrokerError> {
        let mut out = Vec::with_capacity(pairs.len());
        for pair in pairs {
            // IBKR quotes forex on IDEALPRO, spelled symbol = base currency,
            // currency = quote currency, secType CASH (the crate's
            // SecurityType::ForexPair serialises to "CASH"). Verified live:
            // EUR/USD 1.0745, USD/HKD 7.8345, EUR/HKD 8.4178, realtime, with
            // no market-data subscription. The inverse directions do not
            // resolve at all, which is why callers derive them.
            let contract = ContractBuilder::new()
                .symbol(pair.base.as_str())
                .security_type(SecurityType::ForexPair)
                .exchange("IDEALPRO")
                .currency(pair.quote.as_str())
                .build()
                .map_err(|_| {
                    BrokerError::SecurityNotFound(format!("{}/{}", pair.base, pair.quote))
                })?;
            let ticks = self
                .client
                .market_data(&contract)
                .fetch_snapshot(SNAPSHOT_TIMEOUT)
                .await?;
            let quote = Quote::from_ticks(&ticks);
            let mid = match (quote.bid, quote.ask) {
                (Some(bid), Some(ask)) => Some((bid + ask) / 2.0),
                _ => None,
            };
            // The same "current price" chain as `current_price`, plus a sanity
            // filter: a non-positive or non-finite rate would poison every
            // conversion downstream, so it counts as no price.
            let rate = quote
                .last
                .or(mid)
                .or(quote.close)
                .filter(|p| p.is_finite() && *p > 0.0);
            match rate {
                Some(rate) => out.push(FxRate {
                    base: pair.base.clone(),
                    quote: pair.quote.clone(),
                    rate,
                }),
                None => {
                    return Err(BrokerError::NoPrice(format!(
                        "{}/{}",
                        pair.base, pair.quote
                    )))
                }
            }
        }
        Ok(out)
    }

    async fn security_details(&self) -> Result<Vec<SecurityDetails>, BrokerError> {
        // What fire holds right now; each holding's contract carries the id we
        // use to fetch its reference data.
        let mut contracts = Vec::new();
        let mut stream = self.client.positions().await?.filter_data();
        while let Some(item) = stream.next().await {
            match item? {
                PositionUpdate::Position(p) => contracts.push(p.contract),
                PositionUpdate::End => break,
            }
        }

        let mut out = Vec::with_capacity(contracts.len());
        for contract in &contracts {
            let details = self.client.contract_details(contract).fetch().await?;
            let Some(d) = details.first() else {
                eprintln!(
                    "broker: no contract details for {} — skipped",
                    contract.symbol.0
                );
                continue;
            };
            out.push(details_from(d));
        }
        Ok(out)
    }

    async fn search(&self, pattern: &str) -> Result<Vec<SearchHit>, BrokerError> {
        let pattern = pattern.trim();
        if pattern.is_empty() {
            return Ok(Vec::new());
        }
        if looks_like_isin(pattern) {
            return self.search_by_isin(pattern).await;
        }

        // Honor IBKR's one-per-second pacing across every broker instance.
        let mut _gate = SEARCH_PACING.lock().await;
        if let Some(start) = *_gate {
            let since = start.elapsed();
            if since < SEARCH_PACE {
                tokio::time::sleep(SEARCH_PACE - since).await;
            }
        }
        *_gate = Some(std::time::Instant::now());

        let descriptions = self.client.matching_symbols(pattern).await?;
        // The search also returns placeholder hits with no contract behind
        // them (conId 0, empty symbol — untradeable stubs); only resolvable
        // listings are candidates.
        Ok(descriptions
            .into_iter()
            .filter(|d| d.contract.contract_id != 0 && !d.contract.symbol.0.is_empty())
            .map(|d| SearchHit {
                conid: d.contract.contract_id,
                symbol: d.contract.symbol.0.clone(),
                name: d.contract.description.clone(),
                exchange: d.contract.primary_exchange.0.clone(),
                currency: d.contract.currency.0.clone(),
            })
            .collect())
    }

    async fn lookup_security(&self, conid: i32) -> Result<SecurityDetails, BrokerError> {
        // A contract_id lookup resolves without a security type: the conid
        // identifies the contract on its own (builder accepts it; TWS resolves
        // it without one).
        let contract = ContractBuilder::new()
            .contract_id(conid)
            .build()
            .map_err(|e| BrokerError::SecurityNotFound(format!("conid {conid}: {e}")))?;
        let details = self.client.contract_details(&contract).fetch().await?;
        let Some(d) = details.first() else {
            return Err(BrokerError::SecurityNotFound(format!("conid {conid}")));
        };
        Ok(details_from(d))
    }
}

impl IbkrBroker {
    /// ISIN lookup via contract details. IBKR answers with one row per listing
    /// venue — and repeats rows within a venue — so dedupe on conid, first
    /// wins.
    async fn search_by_isin(&self, isin: &str) -> Result<Vec<SearchHit>, BrokerError> {
        let contract = ContractBuilder::new()
            .security_id_type(ibapi::contracts::SecurityIdType::Isin)
            .security_id(isin)
            .build()
            .map_err(|e| BrokerError::SecurityNotFound(format!("{isin}: {e}")))?;
        let details = self.client.contract_details(&contract).fetch().await?;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for d in &details {
            if !seen.insert(d.contract.contract_id) {
                continue;
            }
            out.push(SearchHit {
                conid: d.contract.contract_id,
                symbol: d.contract.symbol.0.clone(),
                name: d.long_name.clone(),
                exchange: d.contract.exchange.0.clone(),
                currency: d.contract.currency.0.clone(),
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The search routes identifier-shaped input down the contract-details
    /// path; everything else is a ticker/company search. Fictional ISINs only.
    #[test]
    fn isin_shape_detection() {
        assert!(looks_like_isin("AB1234567890"));
        assert!(looks_like_isin("ZY9988776655"));
        assert!(!looks_like_isin("IBM"));
        assert!(!looks_like_isin("Renault"));
        assert!(!looks_like_isin("AB123456789")); // 11 chars
        assert!(!looks_like_isin("AB12345678901")); // 13 chars
        assert!(!looks_like_isin("1B1234567890")); // country code not alphabetic
        assert!(!looks_like_isin("AB12345-6789")); // punctuation
    }
}
