> This page is for TWS API.

> For clean Markdown of any page, append .md to the page URL.
> For a complete documentation index, see https://interactivebrokers.com/docs/llms.txt.

## ScannerData

| Field | Type | Description |
| ----- | ---- | ----------- |
| `reqId` | `int32` | Unique request identifier used for tracking across EWrapper |
| `scannerDataElement` | `ScannerDataElement` | Represents a single scanner data object, which contains rank, contract, marketName, distance, benchmark, projection, and comboKey. |