# Historical data fallback

**Status:** implemented.

## Purpose

The `history_sync` job asks IBKR for daily bars for every security in the
universe. Orders route through SMART on purpose, but historical data is
not order routing: a request built from symbol + `SMART` is ambiguous —
many symbols list on several exchanges in several currencies, and IBKR
answers `[200] No security definition has been found` or
`[162] BEST queries are not supported` when it cannot resolve one
unambiguously.

## The candidate ladder

History requests carry the security's `conid` and the currency of the
listing the app holds for it (the row's `currency` column).
`IbkrBroker::history` tries contracts in order and returns the first
non-empty bar set:

1. **conid-only contract** — the universe is conid-keyed, so this is
   unambiguous by construction and needs no resolution at all.
2. **symbol + stored exchange + currency** — only when the stored
   exchange is a real venue (never `SMART`), e.g. a venue override.
3. **symbol + SMART + currency** — the currency pin usually lets SMART
   resolve to the right listing.
4. **every listing from `matching_symbols`** whose symbol and currency
   match the security, with the stored exchange preferred first.

A candidate whose bars come back empty is treated as a miss and the
ladder continues; the empty result is returned only if no candidate
produced data. Every failed attempt is logged with the conid, symbol,
venue, and currency, so a stubborn failure is diagnosable from the
journal.

## The currency guarantee

The ladder is pinned to the currency of the listing the app itself
holds for the security — the `securities.currency` column of the row.
AMD, for example, trades in USD on NASDAQ, but if the row holds the
Xetra listing, the pin is EUR and every candidate is an EUR listing of
AMD; the USD line can never be picked. A row that holds a USD listing
(AAPL as added, say) gets USD bars, because that is the listing the
app uses. No fallback can silently swap one for the other.

## Trades are untouched

Order routing still goes out as symbol + SMART, exactly as before. Only
the history path changed.

## Where the code lives

- `src/broker/mod.rs` — `HistoryRequest` carries `conid` and `currency`.
- `src/broker/ibkr.rs` — `direct_history_contracts`,
  `description_history_contracts`, and the ladder in `history`.
- `src/history.rs` — the universe query passes conid and currency.
- `src/broker/ibkr_tests.rs` — candidate order and currency guard.
