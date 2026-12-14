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

use crate::broker::{Account, Broker, BrokerError, Position, Security, SecurityDetails};
// fire's `Quote`, aliased so it does not collide with ibapi's `Quote` (which
// the prelude glob also brings in). The two are never confused: `Quote` below
// is ibapi's (ticks folded into one), `FireQuote` is fire's domain type.
use crate::broker::Quote as FireQuote;

/// How long to wait for IBKR to finish a one-shot price snapshot. IBKR ends a
/// snapshot on its own within ~11s at the latest; this only bounds a snapshot
/// that never ends.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);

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
        let mut stream = self.client.positions().await?.filter_data();
        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            match item? {
                PositionUpdate::Position(p) => out.push(Position {
                    security: Security {
                        symbol: p.contract.symbol.0.clone(),
                        exchange: p.contract.exchange.0.clone(),
                    },
                    quantity: p.position,
                    average_cost: p.average_cost,
                }),
                PositionUpdate::End => break,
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
                "NetLiquidation" => account.net_liquidation = value,
                "TotalCashValue" => account.cash = value,
                "BuyingPower" => account.buying_power = value,
                _ => {}
            }
        }
        Ok(account)
    }

    async fn current_price(&self, security: &Security) -> Result<FireQuote, BrokerError> {
        // fire's Security -> an IBKR contract. The adapter owns this translation;
        // fire never sees a `Contract`.
        let contract = ContractBuilder::new()
            .symbol(security.symbol.as_str())
            .security_type(SecurityType::Stock)
            .exchange(security.exchange.as_str())
            .build()
            .map_err(|_| BrokerError::SecurityNotFound(security.symbol.clone()))?;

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
            // The ISIN rides in `sec_id_list` as a tagged value, not a field.
            let isin = d
                .sec_id_list
                .iter()
                .find(|t| t.tag == "ISIN")
                .map(|t| t.value.clone())
                .unwrap_or_default();
            out.push(SecurityDetails {
                conid: d.contract.contract_id,
                symbol: d.contract.symbol.0.clone(),
                isin,
                // An empty CUSIP means "not US-listed" — store it as absent.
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
            });
        }
        Ok(out)
    }
}
