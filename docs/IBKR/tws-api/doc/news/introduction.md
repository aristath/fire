> This page is for TWS API.

> For clean Markdown of any page, append .md to the page URL.
> For a complete documentation index, see https://interactivebrokers.com/docs/llms.txt.

# Market News through the API

API news requires news subscriptions that are specific to the API; most news services in TWS are not also available in the API. There are three API news services enabled in accounts by default and available from the API. They are:

* Briefing.com Analyst Actions (BRFUPDN)
* Briefing.com General Market Columns (BRFG)
* Dow Jones Newsletters (DJNL) -- Additional *Dow Jones* market data subscriptions may be avialable as indicated within Global Configuration.

There are also four additional news services available with all TWS versions which require **API-specific subscriptions** to first be made in Account Management. They have different data fees than the subscription for the same news in TWS-only. As with all subscriptions, they only apply to the specific TWS username under which they were made:

* Benzinga Pro (BZ)
* The Fly (FLY)

The API functions which handle news are able to query available news provides, subscribe to news in real time to receive headlines as they are released, request specific news articles, and return a historical list of news stories that are cached in the system.