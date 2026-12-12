> This page is for TWS API.

> For clean Markdown of any page, append .md to the page URL.
> For a complete documentation index, see https://interactivebrokers.com/docs/llms.txt.

# Understanding Market Scanners

Some scans in the TWS Advanced Market Scanner can be accessed via the TWS API through the `EClient.reqScannerSubscription`.

Results are delivered via `EWrapper.scannerData` and the `EWrapper.scannerDataEnd` marker will indicate when all results have been delivered. The returned results to scannerData simply consist of a list of contracts. There are no market data fields (bid, ask, last, volume, …) returned from the scanner, and so if these are desired they have to be requested separately with the reqMktData function. Since the scanner results do not include any market data fields, it is not necessary to have market data subscriptions to use the API scanner. However to use filters, market data subscriptions are generally required.

Since the `EClient.reqScannerSubscription` request keeps a subscription open you will keep receiving periodic updates until the request is cancelled via `EClient.cancelScannerSubscription` :

Scans are limited to a maximum result of 50 results per scan code, and only 10 API scans can be active at a time.

scannerSubscriptionFilterOptions has been added to the API to allow for generic filters. This field is entered as a list of TagValues which have a tag followed by its value, e.g. `TagValue("usdMarketCapAbove", "10000")` indicates a market cap above 10000 USD. Available filters can be found using the `EClient.reqScannerParameters` function.

A string containing all available XML-formatted parameters will then be returned via `EWrapper.scannerParameters`.

> **Tip**
>
> TWS API is just an interface to the TWS. If you are having problems defining a scanner, always make sure you can create a similar scanner using the TWS' [Advanced Market Scanner](https://ibkrguides.com/tws/usersguidebook/mosaic/advancedscanner.htm).