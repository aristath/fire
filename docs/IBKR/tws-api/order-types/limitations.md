> This page is for TWS API.

> For clean Markdown of any page, append .md to the page URL.
> For a complete documentation index, see https://interactivebrokers.com/docs/llms.txt.

# Limitations of TWS API Orders

## General Limitations

* While the Interactive Brokers support team can help assist with required parameters for the API, they can not comment on best orders to use, financial or trading advice, or any further information aside from API logic.
* Orders should be tested via Paper trading accounts prior to production order submission.
* Paper Trading Accounts are based on a simulated environment, and as a result, order execution behavior is not indicative of real world trading conditions. The paper accounts should be used exclusively for understanding how tools function.
* It is important to test the order type idea manually in TWS before writing the API execution tactic because some execution ideas may not be supported by TWS.

> **Warning**
>
> If an order behavior is not possible through Trader Workstation, it is not available in the TWS API

---

## Supported TIF types

The supported time-in-force (tif) values vary by security and order type. To confirm if a given order type is compatible with a TIF value for a given security, please see the [TIF Matrices](https://www.interactivebrokers.com/lib/cstools/faq/content/1687427595) FAQ.

---

## Order Efficiency Ratio

While Interactive Brokers' API offerings do maintain their own pacing limitations, Interactive Brokers as a whole maintains an order pacing limitation. This is known as the Order Efficiency Ratio. While this does not typically effect regular traders, automated trading systems may be impacted. This is because OER does not necessarily impact a lower volume of trades, but will effect those who submit thousands of orders without regular execution.

More information about measuring and understanding the order efficiency ratio can be found in our [Order Management Overview article](https://www.ibkrguides.com/kb/article-1343.htm).

---

## Cryptocurrency Trading

Because Cryptocurrencies at Interactive Brokers are managed through external groups like *ZEROHASH* and *PAXOS*, the available order types and behaviors are slightly different. The tables below indicate what is available for BUY and SELL orders when using Cryptocurrencies.

Please be aware that no other order types are available for Crypto orders.

#### BUY

| Order Type | Designate Shares | Supported TIF       |
| ---------- | ---------------- | ------------------- |
| LMT        | "quantity"       | "DAY", "GTC", "IOC" |
| MKT        | "cashQty"        | "IOC"               |

#### SELL

| Order Type | Designate Shares | Supported TIF       |
| ---------- | ---------------- | ------------------- |
| LMT        | "quantity"       | "DAY", "GTC", "IOC" |
| MKT        | "quantity"       | "IOC"               |