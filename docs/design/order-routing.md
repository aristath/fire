# Order routing: SMART for orders, effective venue for reads

Status: implemented (2026-12-18).

## Findings that motivated this

1. **The `venue_override` column exists for data, not for execution.** It
   was introduced in `e764b29` for exactly one live case: NOKIA (conid
   29816875) has primary venue HEX, which the account has **no market-data
   subscription** for, so its history came back empty; routing its *reads* to
   GETTEX (subscribed) filled 365 daily bars and produced the contrarian
   signal. `securities::load_all` resolves the override into
   `SecurityDetails.exchange` (`COALESCE(venue_override, exchange)`), so every
   consumer — history sync, price pipelines, `market_open`, and the executor —
   sees the *effective* venue. The sync upsert never touches the column.

2. **IBKR error 10311 means the order was discarded, not warned.** With the
   Gateway's API precautionary setting "block direct-routed orders" enabled,
   any order routed directly to an exchange is answered with
   `[10311] This order will be directly routed to <X>…` and **no order is
   created** — the ibapi crate's live-probed wire-facts
   (`ibapi-6.2.0/docs/wire-facts/orders.md`, "Orders TWS discards (461 and
   10311)") confirm: no OpenOrder/OrderStatus follows, a cancel draws
   "Order was discarded", and `all_open_orders` lists nothing. The crate
   classifies 10311 (with 461, 201, 200-on-order-stream, …) as
   `NoticeCategory::OrderRejection` via `Notice::is_order_rejection()`.
   `advanced_error_override="10311"` does **not** bypass it; the Gateway's
   precaution setting is the only switch. On 2026-12-18 this discarded the
   planned STMPA sell (primary SBF) every executor window — the `trades`
   ledger stayed empty and the synced position was unchanged, so no orphaned
   orders existed.

## The rule

- **Reads** (history sync, price pipelines, `market_open`): effective venue —
  override when set, else the broker's primary. Unchanged.
- **Orders**: always `SMART`. The executor builds the `TradeOrder` with
  `exchange: "SMART"` while `market_open` still checks the listing's own
  venue. SMART is not direct-routed, so 10311 cannot fire; it also gives
  IBKR's best-execution routing (the 10311 text itself warns direct routing
  may cost more). Venue overrides were never meant to pin execution venue.

## Contract identity: conid first, symbol only as fallback

Status: implemented (2026-12-23), after the MOH incident.

On 2026-12-23 a planned MOH buy was deferred every executor minute with
"SMART market closed": the executor resolved the contract **by symbol
alone**, and IBKR's first symbol match for "MOH" is Molina Healthcare
(NYSE, USD) — not the universe's Motor Oil Hellas (conid 36771903, ATH,
EUR). The market-hours check therefore used US hours and reported closed
while Athens was open. The same symbol-based resolution feeds
`place_order`, so during US hours the order itself could have been routed
to the wrong company. Earlier trades were unaffected only because their
symbols are unambiguous.

The rule now:

- `broker::Security` carries `conid: Option<i32>`. The executor threads
  the planned trade's conid into both the `market_open` check and the
  `TradeOrder`; history universe members, MCP price lookups and broker
  holdings fill it too.
- `resolve_contract` with a conid fetches contract details **by conid**,
  verifies the returned symbol matches the expected one (mismatch is a
  hard error — fail closed, never trade a wrong security), and builds the
  contract as conid + symbol + type + currency from those details, with
  the requested routing exchange (SMART for orders).
- Without a conid the old symbol-based resolution remains as fallback.
- The market-hours cache key includes the conid, so two securities that
  share a symbol can never share cached hours.

Verified live on 2026-12-23 against the gateway (read-only, via SSH
forward): `market_open` for MOH with conid 36771903 returned **open**
(Athens session) while the symbol-only path returned **closed** (Molina
US hours) at 09:58 UTC.

## Rejection handling

`IbkrBroker::place_order` maps stream errors through `order_stream_error`:
a notice where `is_order_rejection()` holds becomes
`BrokerError::OrderRejected("[code] message")`; everything else stays
`BrokerError::Other`. The executor treats them differently:

- `OrderRejected` — TWS created no order; retrying the identical order every
  minute is pointless, so the window **is consumed** (`executor_last_run` is
  set) and the rejection is logged loudly; the next window retries.
- any other error — window **not** consumed, next 60 s tick retries
  (transient: timeouts, connection drops, market closed).

## If direct routing is ever wanted deliberately

Lift the Gateway's API precaution (Global Configuration → API →
Precautionary Settings, or the headless equivalent in `deploy/ib-gateway`)
— a shared-system change, needs explicit approval. After that, direct
orders work, but the default stays SMART.
