# fire — 01 · Broker: the IBKR seam

**Status:** agreed (shape + skeleton) · **Date:** 2026-12-13
**Scope:** the `Broker` trait — fire's port to the world of "where my money and
securities live" — and the IBKR adapter behind it. This is the layer where fire
stops speaking *IBKR* and starts speaking *fire*.
Scaffolded and proven live; see [Proven live](#proven-live) and one open
discovery, [Prices need a market-data subscription](#discovery-prices-need-a-market-data-subscription).

## The one-paragraph version

fire never talks to IBKR directly. It talks to a small **`Broker` trait** written
in fire's own language and types; a single **adapter** implements that trait on
top of `rust-ibapi` and absorbs every IBKR-specific thing — wire protocol,
contract resolution, market-data ticks, error codes. The trait is deliberately
**not exhaustive**: it starts as a three-method skeleton and grows one method at
a time as a job or the planner actually demands one. This is a
ports-and-adapters seam (an *anti-corruption layer*), and it is also the boundary
that lets the backtester ([#09](README.md)) run the real planner against a mock
broker with no live IBKR.

## The shape

```text
   fire's code  (jobs · planner · strategy)
        │  calls only this — in fire's language
        ▼
   ┌────────────────────────────┐
   │   trait Broker   (port)     │   Security · Position · Account · Quote · BrokerError
   │   src/broker/mod.rs         │   ← imports NO ibapi
   └────────────────────────────┘
        ▲ implements
        │
   ┌────────────────────────────┐
   │   IbkrBroker   (adapter)    │   connect · build contracts · fetch snapshots · map errors
   │   src/broker/ibkr.rs        │   ← the ONLY module that imports ibapi
   └────────────────────────────┘
        │  rust-ibapi  (TWS API)
        ▼
   IB Gateway ──► IBKR
```

A mock implementation of the same trait backs the tests and the backtester.

## Decisions

### 1. A trait, not raw `ibapi` calls — ports & adapters
fire's code calls the `Broker` trait and never `ibapi` directly. This is an
**anti-corruption layer**: IBKR's protocol, contract model and error vocabulary
stay inside the adapter. Three payoffs: (a) fire's logic reads in fire's terms;
(b) IBKR's quirks are quarantined in one module; (c) the same seam lets a mock
broker drive tests and the backtester. Sentinel proved the shape — its `Broker`
seam is what made the TraderNet→IBKR re-plumb a contained change
([`../analysis/broker-and-data.md`](../analysis/broker-and-data.md)); we keep the
seam and drop its breadth.

### 2. fire's language — names *and* types
Two halves of "use our terms":

- **Names** — methods are named for what *fire* is doing (`current_price`,
  `holdings`, `account`), never for IBKR's protocol vocabulary.
- **Types** — signatures speak in fire's types (`Security`, `Position`,
  `Account`, `Quote`, `BrokerError`). No `ibapi` type crosses the boundary. The
  adapter translates in both directions: IBKR → fire on the way out, fire →
  IBKR (contracts) on the way in.

### 3. Errors are fire's
`BrokerError` carries meaning — `BrokerUnavailable`, `SecurityNotFound`,
`NoPrice`, `Other` — and the adapter maps `ibapi::Error` into it, so fire's logic
branches on meaning, never on IBKR's numbers. Proven in the live run below:
IBKR's raw `[354] market data is not subscribed` arrived as a clean
`BrokerError`. New variants get added the moment fire's logic needs to treat a
failure differently — that is the "evolve" part, not a redesign.

### 4. Thin and evolutionary — this list is not a spec
The trait starts as a skeleton and grows **on demand**: a method is added when a
job or the planner needs it, never because "the broker API has it." We
deliberately do **not** commit an exhaustive broker API now, because the needs we
haven't met yet are exactly the surprising ones. The *principles* above are the
durable artifact; the *method list* is a living file that grows with the app.

### 5. The skeleton — three methods, and why these three

```text
pub trait Broker {
    async fn holdings(&self) -> Result<Vec<Position>, BrokerError>;
    async fn account(&self)  -> Result<Account, BrokerError>;
    async fn current_price(&self, security: &Security) -> Result<Quote, BrokerError>;
}
```

The three are a proof of the pattern, not an arbitrary pick: `holdings` and
`account` are the two reads already exercised against a live account, and
`current_price` is the one that takes a `Security` **argument** — so together
they prove *both* directions of the seam (IBKR → fire types on the way out,
fire type → IBKR contract on the way in). That is enough to prove the pattern;
everything else waits to be demanded.

### 6. The adapter owns the IBKR machinery
Connecting, building contracts (`ContractBuilder`), fetching a price snapshot and
folding its ticks (`Quote::from_ticks`), and mapping errors all live in
`src/broker/ibkr.rs`. `src/main.rs` imports **zero** `ibapi` — it constructs an
`IbkrBroker` and then sees only the trait and fire's types. That is the
anti-corruption property, and it is verifiable with a grep.

## Proven live

The scaffold compiles (`cargo build` and `cargo clippy` both clean) and ran
against a live IB Gateway on 2026-12-13. Through the seam alone it read the
account summary (net liquidation, cash, buying power) and every position on the
account, then requested a current price for the first holding. Account specifics
are omitted — this is a public repo.

## Discovery: prices need a market-data subscription

The `current_price` call reached IBKR and came back with error **354 —
"Requested market data is not subscribed."** The contract was built correctly and
the request was well-formed; the account simply has no market-data subscription
(real-time *or* delayed) enabled. This is an **account-side setting, not a code
fault** — and the seam surfaced it as a clean `BrokerError`, which is principle 3
doing its job.

To get prices, one of these has to happen:

- subscribe the account to real-time market data for the exchanges held
  (IBKR Client Portal → Settings → Market Data Subscription Manager), or
- enable **delayed/frozen** data (often available at no cost), or
- have the adapter request delayed/frozen data — `ibapi` exposes
  `switch_market_data_type` / `MarketDataType` for exactly this.

**→ Decision pending (yours).** For a weekly-cadence FIRE strategy, delayed data
is almost certainly enough; real-time only matters for execution quality, which
is [#05](README.md). Until this is settled, `current_price` returns an honest
error rather than silently falling back.

## What we will add on demand (not now)

Each earns its place when a job or the planner demands it. Sketches only —
signatures firm up when the method is added:

| fire needs it for | likely method | note |
|---|---|---|
| `sync:prices` → contrarian | `price_history(security, lookback)` | crate has a full historical module |
| `sync:trades` | `trades(since)` | `executions` |
| `sync:cashflows` | `cash_flows(since)` | ⚠️ IBKR statements — possibly Flex Web Service |
| `sync:dividends` | `dividends(since)` | ⚠️ same |
| `sync:exchange_rates` | `exchange_rate(from, to)` | via an FX contract quote |
| `sync:metadata` | `security_details(security)` | `contract_details` |
| execution gating | `is_market_open(security)` | `market_rule` / calendar |
| trading ([#05](README.md)) | `place_order`, `cancel_order`, `open_orders`, `order_status` | full order lifecycle |

The two ⚠️ are where IBKR is fussier than TraderNet: cash activity arrives as
statement downloads, possibly needing a second integration (IBKR's Flex Web
Service). The principle absorbs that cleanly — fire declares `cash_flows(since)`
because fire needs it, and *making IBKR deliver it is the adapter's problem*,
contained behind the trait. fire's code never learns about Flex.

## The trade-off we accepted

- **Native `async fn` in traits** (Rust 1.100) — no `async-trait` dependency.
  Consequence: the trait is generic-friendly but **not `dyn`-compatible**. Mocks
  and the backtester work via generics (`fn plan<B: Broker>(…)`) fine; if we ever
  need a boxed `dyn Broker`, swapping in `#[async_trait]` (already in the
  dependency tree via `ibapi`) is a localised change. Leaner now, swap noted.
- **Base-currency `Account` for now.** The account is multi-currency; the
  per-currency ledgers belong to the data layer ([#02](README.md)), not the seam.
- **`current_price` errors without a subscription** instead of quietly falling
  back to delayed data — until the market-data decision is made, an honest error
  beats a silent default.

## Open threads → later topics

| Topic | Picks up |
|---|---|
| **market-data decision (you)** | real-time vs delayed vs Flex — needed before prices flow |
| [#02 data](README.md) | these domain types are shared here; currency handling; idempotent trade/cash-flow sync |
| [#05 execution](README.md) | the order-lifecycle methods join the trait; execution quality may justify real-time data |
| [#09 backtester](README.md) | a mock `Broker` behind this same seam |

## Grounding

Verified against `rust-ibapi` 6.2.0 source — contract building
(`ContractBuilder`), the market-data snapshot path (`market_data(...).fetch_snapshot`
→ `Quote::from_ticks`), and the account/position streams — and against a live
IB Gateway run on 2026-12-13. Sentinel's `Broker` seam is the model for the
shape ([`../analysis/broker-and-data.md`](../analysis/broker-and-data.md)); fire
keeps its isolation and drops its breadth.