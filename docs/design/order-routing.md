# Order routing and security identity

Status: implemented (2026-12-18 routing, 2026-12-23 conid identity, 2026-12-23 consistency pass).

## The rules

1. **Identity is the conid, everywhere.** Every match between records —
   position sync, planner, executor, market hours — keys on the conid.
   Name pairs (symbol, exchange) are never used for matching.
2. **`securities.exchange` is the primary listing venue, always.** It is
   stored from `ContractDetails.primary_exchange` (falling back to
   `contract.exchange` only when primary is empty). IB returns
   `exchange="SMART"` for conid-only details queries, so reading
   `contract.exchange` directly used to store SMART for most rows.
3. **`venue_override` is reads-only.** It selects which venue's *data* to
   read (history, prices). It never participates in identity, matching, or
   market hours. `load_all` returns the raw primary venue; data-read
   consumers apply the override themselves.
4. **Orders: conid-qualified contract + SMART routing.** The executor
   builds the `TradeOrder` with `exchange: "SMART"` and the trade's conid;
   `resolve_contract` fetches details by conid, verifies the symbol matches
   (hard error on mismatch — fail closed), and builds the contract from
   those verified details.
5. **Contract-details queries are conid-only** (or symbol-based when no
   conid exists). Conid+specific-venue queries are unreliable at IB
   (conid+ATH returns error 200 while conid+IBIS works), so
   `market_open`, `security_details` and the SMART-row refresh all query
   details by conid alone.

## How the rules were established

- **2026-12-18 (routing):** with the Gateway's "block direct-routed orders"
  precaution enabled, direct-routed orders are answered with error 10311
  and **no order is created**. Orders therefore always route via SMART;
  `venue_override` was introduced for NOKIA (conid 29816875, primary HEX,
  no market-data subscription) so its *history reads* could use GETTEX.
- **2026-12-23 (conid identity):** a planned MOH buy was deferred every
  executor minute with "SMART market closed" — the executor resolved the
  contract by symbol alone and IBKR's first "MOH" match is Molina
  Healthcare (NYSE), not the universe's Motor Oil Hellas (conid 36771903,
  ATH). The same resolution feeds `place_order`, so the order itself could
  have been routed to the wrong company. Fixed by threading the conid
  through `Security` into both `market_open` and the `TradeOrder`.
- **2026-12-23 (consistency pass):** the fill was real (broker holds 3 MOH
  @ conid 36771903) but the UI showed no position: `broker_sync` matched
  holdings by (symbol, exchange) name pair, and the universe row said
  SMART while the broker reported ATH. The same flaw had frozen NOKIA's
  position since 2026-12-17 (override GETTEX vs broker-reported HEX).
  Measured on the live DB: 46 of 67 universe rows stored `exchange=SMART`
  because add/sync paths read `contract.exchange` from conid-only details
  queries. Fixed by the rules above, plus a self-healing refresh in
  `securities_sync` that re-resolves any row still marked SMART by conid
  and stores its primary venue.

## Rejection handling

`IbkrBroker::place_order` maps stream errors through `order_stream_error`:
a notice where `is_order_rejection()` holds becomes
`BrokerError::OrderRejected("[code] message")`; everything else stays
`BrokerError::Other`. The executor treats them differently:

- `OrderRejected` — TWS created no order; retrying the identical order every
  minute is pointless, so the window **is consumed** (`executor_last_run`
  is set) and the rejection is logged loudly; the next window retries.
- any other error — window **not** consumed, next 60 s tick retries
  (transient: timeouts, connection drops, market closed).

## Verification

Read-only probes against the live gateway (via SSH forward) on 2026-12-23:

- `market_open` for MOH with conid 36771903 → **open** (Athens session);
  the symbol-only path → **closed** (Molina US hours), reproducing the
  original bug.
- Contract details by conid return `exchange="SMART"` with
  `primary_exchange="ATH"` — the origin of the SMART-column problem.
- The positions stream reports the true listing venue with the conid
  (MOH=ATH, NOKIA=HEX, NVD=IBIS) — the ground truth sync now matches on.
- The MOH buy filled at €53.10 EUR (Motor Oil Hellas, not Molina) after
  the conid fix deployed.

## If direct routing is ever wanted deliberately

Lift the Gateway's API precaution (Global Configuration → API →
Precautionary Settings, or the headless equivalent in `deploy/ib-gateway`)
— a shared-system change, needs explicit approval. After that, direct
orders work, but the default stays SMART.
