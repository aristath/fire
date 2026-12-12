> This page is for TWS API.

> For clean Markdown of any page, append .md to the page URL.
> For a complete documentation index, see https://interactivebrokers.com/docs/llms.txt.

# Price Variant Percentage

[Price Variant Percentage of Volume Strategy](https://www.interactivebrokers.com/en/index.php?f=14369#collapse03) – This algo allows you to participate in volume at a user-defined rate that varies over time depending on the market price of the security. This algo allows you to buy more aggressively when the price is low and be more passive as the price increases, and just the opposite for sell orders. The order quantity and volume distribution over the time during which the order is active is determined using the target percent of volume you entered along with continuously updated volume forecasts calculated from TWS market data.

**Algo Strategy Value:** PctVolPx

**pctVol:** double. Total percentage\
Valid Value/Format: 0.1 (10%) – 0.5 (50%)

**deltaPctVol:** double. Target Percentage Change Rate\
Valid Value/Format: 0.1 (10%) – 0.5 (50%)

**minPctVol4Px:** double. Minimum Target Percentage\
Valid Value/Format: 0.1 (10%) – 0.5 (50%)

**maxPctVol4Px:** double. Maximum Target Percentage\
Valid Value/Format: 0.1 (10%) – 0.5 (50%)

**startTime:** String. Algorithm starting time\
Valid Value/Format: hh:mm:ss TMZ or YYYYMMDD-hh:mm:ss TMZ

**endTime:** String. Algorithm ending time\
Valid Value/Format: hh:mm:ss TMZ or YYYYMMDD-hh:mm:ss TMZ

**noTakeLiq:** bool. Attempt to never take liquidity\
Valid Value/Format: 1 (true) or 0 (false)

#### Python

```python
order.algoStrategy = "PctVolPx"
order.algoParams = []
order.algoParams.append(TagValue("pctVol", pctVol))
order.algoParams.append(TagValue("deltaPctVol", deltaPctVol))
order.algoParams.append(TagValue("minPctVol4Px", minPctVol4Px))
order.algoParams.append(TagValue("maxPctVol4Px", maxPctVol4Px))
order.algoParams.append(TagValue("startTime", startTime))
order.algoParams.append(TagValue("endTime", endTime))
order.algoParams.append(TagValue("noTakeLiq", int(noTakeLiq)))
```

#### Java

```java
order.algoStrategy("PctVolPx");
order.algoParams(new ArrayList());
order.algoParams().add(new TagValue("pctVol", String.valueOf(pctVol)));
order.algoParams().add(new TagValue("deltaPctVol", String.valueOf(deltaPctVol)));
order.algoParams().add(new TagValue("minPctVol4Px", String.valueOf(minPctVol4Px)));
order.algoParams().add(new TagValue("maxPctVol4Px", String.valueOf(maxPctVol4Px)));
order.algoParams().add(new TagValue("startTime", startTime));
order.algoParams().add(new TagValue("endTime", endTime));
order.algoParams().add(new TagValue("noTakeLiq", noTakeLiq ? "1" : "0"));
```

#### C++

```cpp
order.algoStrategy = "PctVolPx";
order.algoParams.reset(new TagValueList());
TagValueSPtr tag1(new TagValue("pctVol", std::to_string(pctVol)));
TagValueSPtr tag2(new TagValue("deltaPctVol", std::to_string(deltaPctVol)));
TagValueSPtr tag3(new TagValue("minPctVol4Px", std::to_string(minPctVol4Px)));
TagValueSPtr tag4(new TagValue("maxPctVol4Px", std::to_string(maxPctVol4Px)));
TagValueSPtr tag5(new TagValue("startTime", startTime));
TagValueSPtr tag6(new TagValue("endTime", endTime));
TagValueSPtr tag7(new TagValue("noTakeLiq", noTakeLiq ? "1" : "0"));
order.algoParams->push_back(tag1);
order.algoParams->push_back(tag2);
order.algoParams->push_back(tag3);
order.algoParams->push_back(tag4);
order.algoParams->push_back(tag5);
order.algoParams->push_back(tag6);
order.algoParams->push_back(tag7);
```

#### C\#

```csharp
order.AlgoStrategy = "PctVolPx";
order.AlgoParams = new List();
order.AlgoParams.Add(new TagValue("pctVol", pctVol.ToString()));
order.AlgoParams.Add(new TagValue("deltaPctVol", deltaPctVol.ToString()));
order.AlgoParams.Add(new TagValue("minPctVol4Px", minPctVol4Px.ToString()));
order.AlgoParams.Add(new TagValue("maxPctVol4Px", maxPctVol4Px.ToString()));
order.AlgoParams.Add(new TagValue("startTime", startTime));
order.AlgoParams.Add(new TagValue("endTime", endTime));
order.AlgoParams.Add(new TagValue("noTakeLiq", noTakeLiq ? "1" : "0"));
```

#### VB.NET

```vbnet
order.AlgoStrategy = "PctVolPx"
order.AlgoParams = New List(Of TagValue)
order.AlgoParams.Add(New TagValue("pctVol", pctVol.ToString()))
order.AlgoParams.Add(New TagValue("deltaPctVol", deltaPctVol.ToString()))
order.AlgoParams.Add(New TagValue("minPctVol4Px", minPctVol4Px.ToString()))
order.AlgoParams.Add(New TagValue("maxPctVol4Px", maxPctVol4Px.ToString()))
order.AlgoParams.Add(New TagValue("startTime", startTime))
order.AlgoParams.Add(New TagValue("endTime", endTime))
order.AlgoParams.Add(New TagValue("noTakeLiq", BooleantoString(noTakeLiq)))
```