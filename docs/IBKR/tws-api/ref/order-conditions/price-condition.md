> This page is for TWS API.

> For clean Markdown of any page, append .md to the page URL.
> For a complete documentation index, see https://interactivebrokers.com/docs/llms.txt.

# Introduction

Used with conditional orders to cancel or submit order based on price of an instrument.

| Field           | Type              | Description                                  |
| --------------- | ----------------- | -------------------------------------------- |
| `Value`         | `override string` |                                              |
| `Price`         | `string`          | Price field used in conditional order logic. |
| `TriggerMethod` | `TriggerMethod`   |                                              |