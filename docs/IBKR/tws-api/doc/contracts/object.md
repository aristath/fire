> This page is for TWS API.

> For clean Markdown of any page, append .md to the page URL.
> For a complete documentation index, see https://interactivebrokers.com/docs/llms.txt.

# The Contract Object

An IBApi.Contract object represents trading instruments such as a stocks, futures or options. Every time a new request that requires a contract (i.e. market data, order placing, etc.) is sent to TWS, the platform will try to match the provided contract object with a single candidate.

The Contract object is an object used throughout the TWS API to define the target of your requests. Contract objects will be used for market data, portfolios, orders, executions, and even some news request. This is the staple structure used for all of the TWS API.

In all contracts, the minimum viable structure requires at least a conId and exchange; or a symbol, secType, exchange, primaryExchange, and currency. Derivatives will require additional fields, such as lastTradeDateOrExpiration, tradingClass, multiplier, strikes, and so on.

The values below represent the most common Contract values to pass for complete contracts. For a more comprehensive list of contract structures, please see [the Contracts page](/docs/tws-api/contracts/introduction).

#### Contract()

**ConId:** integer. Identifier to specify an exact contract.

**Symbol:** String. Ticker symbol of the underlying instrument.

**SecType:** String. Security type of the traded instrument.

**Exchange:** String. Exchange for which data or trades should be routed.

**PrimaryExchange:** String. Primary listing exchange of the instrument.

**Currency:** String. Base currency the instrument is traded on.

**LastTradeDateOrContractMonth:** String. For derivatives, the expiration date of the contract.

**Strike:** double. For derivatives, the strike price of the instrument.

**Right:** String. For derivatives, the right (P/C) of the instrument.

**TradingClass:** String. For derivatives, the trading class of the instrument.\
May be used to indicate between a monthly or a weekly contract.

Given additional structures for contracts are ever evolving, it is recommended to review the relevant Contract class in your programming language for a comprehensive review of what fields are available.

Contract Class Reference