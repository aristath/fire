use super::*;
use time::macros::{date, datetime};

#[test]
fn listing_venue_prefers_primary_exchange_over_smart() {
    let smart_query = ContractBuilder::new()
        .contract_id(36771903)
        .exchange("SMART")
        .build()
        .unwrap();
    assert_eq!(listing_venue(&smart_query), "SMART");

    let with_primary = ContractBuilder::new()
        .contract_id(36771903)
        .exchange("SMART")
        .primary_exchange("ATH")
        .build()
        .unwrap();
    assert_eq!(listing_venue(&with_primary), "ATH");

    let real_venue = ContractBuilder::new()
        .symbol("NVD")
        .security_type(SecurityType::Stock)
        .exchange("IBIS")
        .currency("EUR")
        .build()
        .unwrap();
    assert_eq!(listing_venue(&real_venue), "IBIS");
}

#[test]
fn limit_price_rounds_to_the_tick() {
    assert_eq!(round_to_tick(124.8612, 0.01, OrderAction::Buy), 124.86);
    assert_eq!(round_to_tick(124.8612, 0.01, OrderAction::Sell), 124.87);
    assert_eq!(round_to_tick(55.56, 0.5, OrderAction::Buy), 55.5);
    assert_eq!(round_to_tick(55.56, 0.5, OrderAction::Sell), 56.0);
    assert_eq!(round_to_tick(124.8612, 0.0, OrderAction::Buy), 124.86);
    assert_eq!(round_to_tick(100.0, 0.01, OrderAction::Buy), 100.0);
}

#[test]
fn trading_guard_refuses_unless_live() {
    assert!(matches!(
        ensure_trading_allowed(&TradingMode::Research),
        Err(BrokerError::TradingDisabled)
    ));
    assert!(ensure_trading_allowed(&TradingMode::Live).is_ok());
    assert_eq!(TradingMode::parse("live"), TradingMode::Live);
    assert_eq!(TradingMode::parse(" LIVE "), TradingMode::Live);
    assert_eq!(TradingMode::parse("research"), TradingMode::Research);
    assert_eq!(TradingMode::parse("banana"), TradingMode::Research);
    assert_eq!(TradingMode::parse(""), TradingMode::Research);
    assert_eq!(TradingMode::default(), TradingMode::Research);
}

#[test]
fn isin_shape_detection() {
    assert!(looks_like_isin("AB1234567890"));
    assert!(looks_like_isin("ZY9988776655"));
    assert!(!looks_like_isin("IBM"));
    assert!(!looks_like_isin("Renault"));
    assert!(!looks_like_isin("AB123456789"));
    assert!(!looks_like_isin("AB12345678901"));
    assert!(!looks_like_isin("1B1234567890"));
    assert!(!looks_like_isin("AB12345-6789"));
}

#[test]
fn bar_from_normalises_daily_bars_to_midnight_utc() {
    let ib = IbBar {
        date: BarTimestamp::Date(date!(2026 - 12 - 15)),
        open: 100.0,
        high: 110.0,
        low: 99.0,
        close: 108.0,
        volume: Some(1234.0),
        wap: Some(105.0),
        count: Some(42),
    };
    let bar = Bar::from(&ib);
    assert_eq!(bar.time, datetime!(2026 - 12 - 15 0:00 UTC));
    assert_eq!(bar.close, 108.0);
    assert_eq!(bar.volume, Some(1234.0));
}

#[test]
fn bar_from_keeps_intraday_timestamps() {
    let ib = IbBar {
        date: BarTimestamp::DateTime(datetime!(2026 - 12 - 15 14:30 UTC)),
        open: 1.0,
        high: 2.0,
        low: 0.5,
        close: 1.5,
        volume: None,
        wap: None,
        count: None,
    };
    let bar = Bar::from(&ib);
    assert_eq!(bar.time, datetime!(2026 - 12 - 15 14:30 UTC));
    assert_eq!(bar.volume, None);
}

#[test]
fn order_kind_round_trips() {
    let kinds = [
        OrderKind::Market,
        OrderKind::Limit { limit_price: 10.5 },
        OrderKind::Stop { stop_price: 9.0 },
        OrderKind::StopLimit {
            stop_price: 9.0,
            limit_price: 9.5,
        },
        OrderKind::MarketIfTouched { trigger_price: 8.0 },
        OrderKind::LimitIfTouched {
            trigger_price: 8.0,
            limit_price: 8.5,
        },
        OrderKind::MarketToLimit,
        OrderKind::MarketOnClose,
        OrderKind::LimitOnClose { limit_price: 11.0 },
    ];
    for kind in kinds {
        let (order_type, limit, aux) = ib_order_kind(&kind);
        let order = IbOrder {
            order_type: Some(order_type),
            limit_price: limit,
            aux_price: aux,
            ..Default::default()
        };
        assert_eq!(order_kind_from(&order), kind);
    }
    let (order_type, _, _) = ib_order_kind(&OrderKind::Other("PEG BENCH".to_string()));
    let order = IbOrder {
        order_type: Some(order_type),
        ..Default::default()
    };
    assert_eq!(
        order_kind_from(&order),
        OrderKind::Other("PEG BENCH".to_string())
    );
}

#[test]
fn ib_order_carries_fire_fields() {
    let fire = TradeOrder {
        security: Security {
            symbol: "ZZZ".into(),
            exchange: "SMART".into(),
            conid: None,
        },
        action: OrderAction::Buy,
        quantity: 2.0,
        kind: OrderKind::Limit { limit_price: 400.0 },
        time_in_force: TimeInForce::GoodTillCanceled,
        outside_regular_hours: true,
        reference: "rebalance-42".into(),
    };
    let order = IbOrder::from(&fire);
    assert_eq!(order.action, Action::Buy);
    assert_eq!(order.total_quantity, 2.0);
    assert_eq!(order.order_type, Some(OrderType::Limit));
    assert_eq!(order.limit_price, Some(400.0));
    assert_eq!(order.tif, IbTimeInForce::GoodTillCanceled);
    assert!(order.outside_rth);
    assert_eq!(order.order_ref, "rebalance-42");
    assert!(order.transmit);
}

#[test]
fn order_states_map_both_ways() {
    assert_eq!(
        OrderState::from(&OrderStatusKind::Submitted),
        OrderState::Submitted
    );
    assert_eq!(
        OrderState::from(&OrderStatusKind::Filled),
        OrderState::Filled
    );
    assert_eq!(
        OrderState::from(&OrderStatusKind::Unknown("Weird".into())),
        OrderState::Unknown("Weird".into())
    );
}

#[test]
fn history_duration_avoids_the_86400_second_cap() {
    assert_eq!(
        ib_history_duration(time::Duration::seconds(3600)),
        IbHistoryDuration::seconds(3600)
    );
    assert_eq!(
        ib_history_duration(time::Duration::days(365)),
        IbHistoryDuration::days(365)
    );
    assert_eq!(
        ib_history_duration(time::Duration::hours(25)),
        IbHistoryDuration::days(2)
    );
    assert_eq!(
        ib_history_duration(time::Duration::seconds(0)),
        IbHistoryDuration::seconds(1)
    );
}

#[test]
fn tif_round_trips() {
    for tif in [
        TimeInForce::Day,
        TimeInForce::GoodTillCanceled,
        TimeInForce::ImmediateOrCancel,
        TimeInForce::FillOrKill,
        TimeInForce::OnOpen,
        TimeInForce::GoodTillDate,
    ] {
        assert_eq!(TimeInForce::from(&IbTimeInForce::from(&tif)), tif);
    }
    assert_eq!(
        TimeInForce::from(&IbTimeInForce::Auction),
        TimeInForce::Other("AUC".to_string())
    );
}

#[test]
fn history_pacer_rules() {
    let t0 = std::time::Instant::now();
    let mut state = HistoryPacer::new();

    assert_eq!(history_pace(t0, "ZZZ|Day|1Y", &mut state), Duration::ZERO);

    let wait = history_pace(t0 + Duration::from_millis(100), "ZZZ|Day|30D", &mut state);
    assert_eq!(wait, Duration::from_millis(300));

    let wait = history_pace(t0 + Duration::from_secs(2), "ZZZ|Day|1Y", &mut state);
    assert_eq!(wait, Duration::from_secs(13));

    let wait = history_pace(t0 + Duration::from_secs(16), "ZZZ|Day|1Y", &mut state);
    assert_eq!(wait, Duration::from_secs(14));

    let wait = history_pace(t0 + Duration::from_secs(46), "ZZZ|Day|1Y", &mut state);
    assert_eq!(wait, Duration::ZERO);
}

#[test]
fn history_pacer_window_cap() {
    let t0 = std::time::Instant::now();
    let mut state = HistoryPacer::new();
    for i in 0..HISTORY_WINDOW_MAX {
        let now = t0 + HISTORY_MIN_GAP * i as u32;
        assert_eq!(
            history_pace(now, &format!("s{i}"), &mut state),
            Duration::ZERO
        );
    }
    let now = t0 + HISTORY_MIN_GAP * HISTORY_WINDOW_MAX as u32;
    let wait = history_pace(now, "overflow", &mut state);
    assert_eq!(
        wait,
        HISTORY_WINDOW - HISTORY_MIN_GAP * HISTORY_WINDOW_MAX as u32
    );
    let later =
        t0 + HISTORY_WINDOW + HISTORY_MIN_GAP * HISTORY_WINDOW_MAX as u32 + Duration::from_secs(1);
    let wait = history_pace(later, "after", &mut state);
    assert!(wait <= HISTORY_MIN_GAP);
}

fn utc(y: i32, m: u8, d: u8, h: u8, min: u8) -> time::OffsetDateTime {
    let date = time::Date::from_calendar_date(y, m.try_into().unwrap(), d).unwrap();
    let time = time::Time::from_hms(h, min, 0).unwrap();
    time::OffsetDateTime::new_utc(date, time)
}

#[test]
fn legacy_zones_map_to_iana() {
    assert!(legacy_zone("MET").is_some());
    assert!(legacy_zone("Hongkong").is_some());
    assert!(
        legacy_zone("US/Central").is_some(),
        "IANA names pass through"
    );
    assert!(legacy_zone("Nope").is_none());
}

#[test]
fn sehk_split_day_parses_to_utc() {
    let hours = vec![
        "20261216:0930-20261216:1200".to_string(),
        "20261216:1300-20261216:1610".to_string(),
        "20261219:CLOSED".to_string(),
    ];
    let sessions = sessions_to_utc(&hours, "Hongkong").unwrap();
    assert_eq!(sessions.len(), 2, "CLOSED days are skipped");
    assert_eq!(sessions[0].0, utc(2026, 12, 16, 1, 30));
    assert_eq!(sessions[0].1, utc(2026, 12, 16, 4, 0));
    assert_eq!(sessions[1].0, utc(2026, 12, 16, 5, 0));
    assert_eq!(sessions[1].1, utc(2026, 12, 16, 8, 10));
}

#[test]
fn met_session_uses_winter_offset() {
    let hours = vec!["20261216:0900-20261216:1745".to_string()];
    let sessions = sessions_to_utc(&hours, "MET").unwrap();
    assert_eq!(sessions[0].0, utc(2026, 12, 16, 8, 0));
    assert_eq!(sessions[0].1, utc(2026, 12, 16, 16, 45));
}

#[test]
fn session_open_boundaries() {
    let sessions = vec![(utc(2026, 12, 16, 8, 0), utc(2026, 12, 16, 16, 45))];
    assert!(!session_open(&sessions, utc(2026, 12, 16, 7, 59)));
    assert!(
        session_open(&sessions, utc(2026, 12, 16, 8, 0)),
        "start inclusive"
    );
    assert!(session_open(&sessions, utc(2026, 12, 16, 16, 44)));
    assert!(
        !session_open(&sessions, utc(2026, 12, 16, 16, 45)),
        "end exclusive"
    );
    assert!(
        !session_open(&sessions, utc(2026, 12, 19, 12, 0)),
        "CLOSED day"
    );
}

#[test]
fn unknown_zone_is_an_error_not_a_guess() {
    let hours = vec!["20261216:0900-20261216:1745".to_string()];
    assert!(sessions_to_utc(&hours, "Mars/Olympus").is_err());
}

#[test]
fn order_stream_errors_classify_rejections_apart() {
    let notice = |code: i32, message: &str| {
        ibapi::Error::Notice(ibapi::notices::Notice {
            request_id: Some(7),
            code,
            message: message.to_string(),
            error_time: None,
            advanced_order_reject_json: None,
        })
    };
    match order_stream_error(notice(10311, "directly routed to SBF")) {
        BrokerError::OrderRejected(m) => assert!(m.contains("[10311]")),
        other => panic!("10311 must classify as OrderRejected, got {other:?}"),
    }
    match order_stream_error(notice(201, "margin exceeded")) {
        BrokerError::OrderRejected(m) => assert!(m.contains("[201]")),
        other => panic!("201 must classify as OrderRejected, got {other:?}"),
    }
    match order_stream_error(notice(
        10243,
        "Fractional-sized order cannot be placed via API",
    )) {
        BrokerError::OrderRejected(m) => assert!(m.contains("[10243]")),
        other => panic!("10243 must classify as OrderRejected, got {other:?}"),
    }
    match order_stream_error(notice(200, "no security definition")) {
        BrokerError::OrderRejected(m) => assert!(m.contains("[200]")),
        other => panic!("200 on an order stream is a rejection, got {other:?}"),
    }
    match order_stream_error(notice(1100, "Connectivity between IB and TWS restored")) {
        BrokerError::Other(m) => assert!(m.contains("[1100]")),
        other => panic!("1100 is a system message, not a rejection, got {other:?}"),
    }
    match order_stream_error(ibapi::Error::Io(std::io::Error::new(
        std::io::ErrorKind::BrokenPipe,
        "socket closed",
    ))) {
        BrokerError::Other(_) => {}
        other => panic!("io errors stay generic, got {other:?}"),
    }
}

fn history_request(symbol: &str, exchange: &str, conid: i32, currency: &str) -> HistoryRequest {
    HistoryRequest {
        security: Security {
            symbol: symbol.to_string(),
            exchange: exchange.to_string(),
            conid: None,
        },
        conid,
        currency: currency.to_string(),
        bar_size: BarSize::Day,
        span: HistorySpan::Back(time::Duration::days(30)),
        series: PriceSeries::Trades,
        regular_hours_only: true,
    }
}

fn description(
    symbol: &str,
    exchange: &str,
    currency: &str,
) -> ibapi::contracts::ContractDescription {
    ibapi::contracts::ContractDescription {
        contract: ibapi::contracts::Contract {
            symbol: ibapi::contracts::Symbol(symbol.to_string()),
            primary_exchange: ibapi::contracts::Exchange(exchange.to_string()),
            currency: ibapi::contracts::Currency(currency.to_string()),
            ..Default::default()
        },
        derivative_security_types: Vec::new(),
    }
}

#[test]
fn direct_history_candidates_lead_with_the_conid() {
    let request = history_request("HO", "SMART", 917799, "EUR");
    let contracts = direct_history_contracts(&request);
    assert_eq!(contracts[0].contract_id, 917799);
    assert_eq!(contracts[0].exchange.0, "SMART");
    assert_eq!(contracts[0].currency.0, "EUR");
    assert_eq!(contracts[1].symbol.0, "HO");
    assert_eq!(contracts[1].exchange.0, "SMART");
    assert_eq!(contracts.len(), 2, "SMART must not be tried twice");
}

#[test]
fn a_real_venue_is_tried_before_smart() {
    let request = history_request("SAP", "IBIS", 5432, "EUR");
    let contracts = direct_history_contracts(&request);
    let exchanges: Vec<&str> = contracts.iter().map(|c| c.exchange.0.as_str()).collect();
    assert_eq!(exchanges, vec!["IBIS", "IBIS", "SMART"]);
    assert_eq!(contracts[0].contract_id, 5432);
    assert!(
        contracts[0].symbol.0.is_empty(),
        "the conid speaks for itself"
    );
}

#[test]
fn description_candidates_stay_in_the_security_currency_and_prefer_the_stored_venue() {
    let request = history_request("HO", "SMART", 917799, "EUR");
    let descriptions = vec![
        description("HO", "LSE", "GBP"),
        description("HO", "EPA", "EUR"),
        description("HO", "XETRA", "EUR"),
        description("HOX", "EPA", "EUR"),
    ];
    let contracts = description_history_contracts(&request, &descriptions);
    let exchanges: Vec<&str> = contracts.iter().map(|c| c.exchange.0.as_str()).collect();
    assert_eq!(
        exchanges,
        vec!["EPA", "XETRA"],
        "wrong-currency and wrong-symbol listings are dropped"
    );
    assert!(contracts.iter().all(|c| c.currency.0 == "EUR"));
}
