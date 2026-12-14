//! Serves LSE history and live data through the LSE adapter's data client (`lse`).
//!
//! The node fills history (see `catalog::NodeFill`). The data engine writes the client's answers
//! back to the catalog. The venues are:
//! - `LSEDGE`: London Strategic Edge's derived series. Each is an index instrument named after its
//!   LSE market (`GOLD-FUTURES.LSEDGE`: GOLD in `futures`). Trades come from tick slices. Bars come
//!   from candles, each stamped at its close.
//! - The CME Group venues (`XCME`, `XCBT`, `XNYM`, `XCEC`): contracts on CME Globex, Levels 1 to
//!   3 under Databento's ids, each under its exchange's MIC (`GCZ26.XCEC`), as trades, quotes,
//!   book depths and book deltas.
//! - `XNAS`: Nasdaq TotalView stocks, Levels 1 to 3 under Databento's ids (`NVDA.XNAS`), with the
//!   same data.
//! - `OPRA`: US options under Databento's ids, which are their OSI symbols
//!   (`AAPL 261120C00355000.OPRA`), as trades and bars like an `LSEDGE` series.
//!
//! Live, the client streams the following, through one subscription for each underlying's chain:
//! - Quotes for `LSEDGE` instruments.
//! - Levels 1 to 3 for CME Group contracts and `XNAS` stocks (quotes, trades, book depths and book
//!   deltas).
//! - Trades for `OPRA` contracts.
//!
//! The live node routes the client to those venues (`live_clients`). IB's execution client takes
//! the orders of the CME Group venues, `XNAS` and `OPRA`.
//!
//! A contract's definition comes from the definitions source of its row. For `LSEDGE`, the source
//! is the catalog alone, written by hand, because LSE publishes none. The data engine answers a
//! request for it from the catalog before asking the client. For the other venues, the source is
//! Databento, asked through Nautilus' Databento client. The client converts LSE's prices at the
//! definition's precision.
//!
//! LSE's reference series are custom series (`lse::LseRow`): reference collections, macro
//! releases, yields, and an instrument's splits and dividends. The same client fills them with no
//! definition. Each row is stamped when its values are known. See `README.md`.

use std::num::NonZeroUsize;

use ::lse::{
    CmeGroupVenue, LseDataClientConfig, LseDataClientFactory,
    common::credential::{LseCredential, LseProduct},
    http::{client::LseHttpClient, export::midnight},
};
use anyhow::Context;
use jiff::{SignedDuration, Timestamp};
use nautilus_live::config::RoutingConfig;
use nautilus_model::{
    data::{DEPTH10_LEN, NautilusDataType},
    enums::BookType,
    identifiers::InstrumentId,
};

use super::{BookFormat, StreamLimit};
use crate::{
    catalog::{CustomFillRequest, FillData, FillRequest, NodeClient, NodeFill, Windows},
    live::node::Clients,
    option_series::OptionSeries,
};

const DAY: SignedDuration = SignedDuration::from_hours(24);

/// The book format the adapter's data client streams and serves (`venues::book_format`).
///
/// Deltas come from an `L3_MBO` book, with orders at Level 3 by id. The book type a subscription
/// names does not matter (`subscribe_book_deltas`, `crates/lse/src/data.rs:601-605`, reads none;
/// `request_book_deltas`, `:781`). Depth snapshots are ten levels a side, Level 2, the only depth
/// the client serves. Any other depth fails, naming it (`subscribe_book_depth`, `:556-566`;
/// `request_book_depth`, `:739-746`).
pub(super) const BOOK: BookFormat = BookFormat {
    deltas: BookType::L3_MBO,
    depth: NonZeroUsize::new(DEPTH10_LEN),
};

/// Adds to `node` the LSE fill for `requests` (with any Databento definitions already separated by
/// `venues::fill_history`) and `custom`, LSE's row series.
///
/// For `LSEDGE`, each contract's definition stays in `requests`, so the data engine answers it
/// from the catalog before LSE is asked (failing, naming the instrument, if missing).
///
/// The series and rows follow, each series in `WINDOWS`. They are asked of the client that
/// `config` configures, which reads its keys only when the node creates it. The data engine caches
/// each definition, and the client reads the price precision from it. A custom series has no
/// instrument.
///
/// `now` is the time of the node's clock, which the client reads the span LSE has not loaded from
/// (`lse::http::export::loaded`): the current UTC day, and the day before until LSE holds rows of
/// it. The client answers a window reaching into that span with a response written to no catalog,
/// and a window grown over an empty stretch could reach it from days before. So each series is
/// asked apart from the start of the day before (`apart_from_the_day_before`): the windows before
/// it are written back, and only those from it are asked again by the next fill.
pub(super) fn add_fill(
    node: &mut NodeFill,
    requests: &[FillRequest],
    custom: &[CustomFillRequest],
    config: LseDataClientConfig,
    now: Timestamp,
) {
    let requests = apart_from_the_day_before(requests, midnight(now) - DAY);
    node.add_with_custom(node_client(config), &requests, custom, |_| WINDOWS);
}

/// The windows every LSE series is asked in: a UTC day, doubling over an empty stretch up to 32
/// days (see `NodeFill::add`).
///
/// The client asks LSE a window in one export (`lse::http::export`). A series with data each day,
/// a future's trades or quotes, stays at day windows, so one answer stays a day of rows. An empty
/// stretch of `n` days costs about `log2(n)` exports rather than `n`, as a strike that never
/// traded. A window after an empty run is at most twice the run and at most 32 days, so one answer
/// of a series that starts trading again stays bounded.
const WINDOWS: Windows = Windows::Growing {
    first: DAY,
    longest: SignedDuration::from_hours(32 * 24),
};

/// Returns `requests`, each series spanning `day_before`, the start of the UTC day before the
/// current one, split at it into `[from, day_before - 1 ns]` and `[day_before, to]`.
fn apart_from_the_day_before(requests: &[FillRequest], day_before: Timestamp) -> Vec<FillRequest> {
    requests
        .iter()
        .flat_map(|&request| {
            let series = !matches!(request.data, FillData::Instrument(_));
            if series && request.from < day_before && day_before <= request.to {
                vec![
                    FillRequest {
                        to: day_before - SignedDuration::from_nanos(1),
                        ..request
                    },
                    FillRequest {
                        from: day_before,
                        ..request
                    },
                ]
            } else {
                vec![request]
            }
        })
        .collect()
}

// The client is on no venue, so only requests that name it ask it (see `NodeFill::add`)
fn node_client(config: LseDataClientConfig) -> NodeClient {
    NodeClient {
        factory: Box::new(LseDataClientFactory::new()),
        config: Box::new(config),
        book_depth: BOOK.depth,
    }
}

/// Returns the live node's clients for `instrument_ids` and the option series `options`.
///
/// This is the adapter's data client and no execution client, because LSE trades nothing.
///
/// The client reads its keys when the node creates it, before anything connects, and its creation
/// fails naming the key missing:
/// - The LSE key for `LSEDGE` and `OPRA`, an `OPRA` option series' chain among them.
/// - The CME key for the CME Group venues, their option series' options among them.
/// - The Nasdaq key for `XNAS`.
///
/// Each option series' underlying is one of the client's option underlyings, so that it streams
/// the contracts of the series' sets as they are subscribed.
///
/// The client is on no venue, so it takes the routes of the instruments' and option series'
/// venues (`RoutingConfig::venues`) and is not the default (see `live::node::Clients`). A run can
/// read only custom LSE rows and have no instrument. Then the client takes no route, and the
/// series' subscription names it by client id (`venues::custom_data_client`).
pub(super) fn live_clients(instrument_ids: &[InstrumentId], options: &[OptionSeries]) -> Clients {
    let mut venues: Vec<String> = Vec::new();
    let mut underlyings: Vec<InstrumentId> = Vec::new();
    for series in options {
        if !underlyings.contains(&series.underlying()) {
            underlyings.push(series.underlying());
        }
    }

    for id in instrument_ids.iter().chain(&underlyings) {
        let venue = id.venue.to_string();
        if !venues.contains(&venue) {
            venues.push(venue);
        }
    }
    Clients {
        data_factory: Box::new(LseDataClientFactory::new()),
        data_config: Box::new(
            LseDataClientConfig::builder()
                .stream_ids(instrument_ids.to_vec())
                .option_underlyings(underlyings)
                .build(),
        ),
        data_routing: RoutingConfig {
            default: false,
            venues: Some(venues),
        },
        exec: None,
    }
}

/// Returns the live stream limits LSE imposes on `options`: for any CME Group option series,
/// the Level 1 concurrent contract cap of `config`'s CME key (`stream_limit`); none for OPRA.
///
/// # Errors
///
/// Returns an error if a CME Group option series is present and `stream_limit` fails.
pub(super) async fn stream_limits(
    options: &[OptionSeries],
    config: LseDataClientConfig,
) -> anyhow::Result<Vec<StreamLimit>> {
    let cme = options
        .iter()
        .any(|series| CmeGroupVenue::of(series.underlying().venue).is_some());

    if cme {
        Ok(vec![stream_limit(config).await?])
    } else {
        Ok(Vec::new())
    }
}

/// Returns how many contracts LSE's CME stream carries at once at Level 1 for the CME key of
/// `config`, or `LSE_CME_API_KEY`, as LSE names its plan (`/v3/usage`, `LseUsage::
/// cme_level_1_contracts`), an option's and a future's alike. Past it, the stream closes the
/// connection with 1008.
///
/// # Errors
///
/// Returns an error if the CME key is missing, LSE does not answer, or its plan has no cap LSE
/// documents.
pub(super) async fn stream_limit(config: LseDataClientConfig) -> anyhow::Result<StreamLimit> {
    let credential = LseCredential::resolve(LseProduct::Cme, config.cme_api_key.clone(), |var| {
        std::env::var(var).ok()
    })
    .with_context(|| {
        format!(
            "streaming an option series on a CME Group venue needs the CME key: set {}",
            LseProduct::Cme.api_key_var()
        )
    })?;
    let http = LseHttpClient::new(
        config.http_base_url().to_string(),
        &credential,
        config.cme_calls_per_minute,
    )?;
    let usage = http
        .usage()
        .await
        .context("asking LSE for the CME key's plan")?;
    Ok(StreamLimit::new(
        CmeGroupVenue::all().map(CmeGroupVenue::venue).to_vec(),
        vec![NautilusDataType::QuoteTick, NautilusDataType::TradeTick],
        usage.cme_level_1_contracts()? as usize,
        format!(
            "LSE's CME stream at Level 1 on the CME key's plan, {}",
            usage.plan
        ),
    ))
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::HashSet, num::NonZeroU32, path::Path, rc::Rc};

    use ::lse::{
        LseRow,
        testing::{
            AAPL_FACTORS, AAPL_TRADES, ALLOWANCE_EXHAUSTED, API_KEY, BTCUSDT_TRADES, CME_API_KEY,
            DATA_UNAVAILABLE_TODAY, DATE_NOT_TRADING, EUR_USD_MINUTES, GOLD_FUTURES, GOLD_SPOT,
            GOLD_SPOT_MINUTES, GOLD_TRADES, MockLse, NASDAQ_API_KEY, OGF27_P3500,
            PAIRS_CME_OPTIONS_GCG7, PAIRS_CME_OPTIONS_GCG27, PLAN_REQUIRED, REFERENCE_CATALOGUE,
            REFERENCE_DATA_UNAVAILABLE, ROWS_EXHAUSTED, RY_TRADES, Reply, SPX_MINUTES, SPX_TICKS,
            SYMBOL_UNKNOWN, US_CORE_CPI_CALENDAR, US_CORE_CPI_RELEASES, US10Y_BOND_YIELDS,
            USAGE_CME_LITEPLUS, VOD_TRADES, ZN_COT, gold_futures, gold_spot,
        },
    };
    use jiff::Timestamp;
    use nautilus_common::{
        clients::DataClient,
        clock::{Clock, VirtualClock},
        config::ConfigResult,
        messages::data::{SubscribeQuotes, SubscribeTrades, UnsubscribeTrades},
    };
    use nautilus_core::{UnixNanos, string::secret::SecretString};
    use nautilus_model::{
        data::{Bar, BarType, Data, DataType, NautilusDataType, TradeTick},
        enums::AggressorSide,
        identifiers::{ClientId, InstrumentId, StrategyId, Symbol, TradeId},
        instruments::{IndexInstrument, InstrumentAny},
        types::{Currency, Price, Quantity},
    };
    use nautilus_persistence::backend::parquet::catalog::ParquetDataCatalog;
    use nautilus_trading::strategy::StrategyConfig;
    use rstest::rstest;

    use super::*;
    use crate::{
        catalog::{missing, missing_custom},
        strategy::{
            Part, Series, StandardConfig,
            requirements::{CustomSeries, DataRequirements, TickSeries},
        },
        venues::StreamLimits,
    };

    const NOSUCH: &str = "NOSUCH-FUTURES.LSEDGE";

    fn at(time: &str) -> Timestamp {
        format!("2026-10-21T{time}Z").parse().unwrap()
    }

    fn defined_as(id: &str) -> InstrumentAny {
        let InstrumentAny::IndexInstrument(mut index) = gold_futures() else {
            unreachable!("an index");
        };
        index.id = InstrumentId::from(id);
        InstrumentAny::IndexInstrument(index)
    }

    fn fill(
        dir: &Path,
        lse: &MockLse,
        id: &str,
        definitions: Vec<InstrumentAny>,
    ) -> anyhow::Result<()> {
        fill_over(
            dir,
            lse,
            id,
            definitions,
            (at("10:00:00"), at("10:00:00.999999999")),
            settled(),
        )
    }

    fn fill_over(
        dir: &Path,
        lse: &MockLse,
        id: &str,
        definitions: Vec<InstrumentAny>,
        (from, to): (Timestamp, Timestamp),
        now: Timestamp,
    ) -> anyhow::Result<()> {
        let requirements = DataRequirements {
            bar_types: vec![],
            ticks: vec![TickSeries {
                data: NautilusDataType::TradeTick,
                instrument_id: InstrumentId::from(id),
            }],
            custom: vec![],
            options: vec![],
            warmup: SignedDuration::ZERO,
        };
        fill_at(dir, lse, &requirements, definitions, (from, to), now)
    }

    fn fill_requirements(
        dir: &Path,
        lse: &MockLse,
        requirements: &DataRequirements,
        definitions: Vec<InstrumentAny>,
        from: Timestamp,
        to: Timestamp,
    ) -> anyhow::Result<()> {
        fill_at(dir, lse, requirements, definitions, (from, to), settled())
    }

    // Days after every window the tests fill, so LSE has loaded each
    fn settled() -> Timestamp {
        "2026-11-25T12:00:00Z".parse().unwrap()
    }

    fn clock_at(now: Timestamp) -> impl Fn() -> Rc<RefCell<dyn Clock>> + 'static {
        move || {
            let clock = VirtualClock::new();
            clock.set_time(UnixNanos::from(now));
            Rc::new(RefCell::new(clock))
        }
    }

    fn fill_at(
        dir: &Path,
        lse: &MockLse,
        requirements: &DataRequirements,
        definitions: Vec<InstrumentAny>,
        (from, to): (Timestamp, Timestamp),
        now: Timestamp,
    ) -> anyhow::Result<()> {
        crate::venues::register_custom_data();
        let catalog = ParquetDataCatalog::new(dir, None, None, None, None);
        if !definitions.is_empty() {
            catalog.write_instruments(definitions).unwrap();
        }
        let slices = requirements.slices(from, to);
        let config = LseDataClientConfig::builder()
            .api_key(SecretString::from(API_KEY))
            .cme_api_key(SecretString::from(CME_API_KEY))
            .nasdaq_api_key(SecretString::from(NASDAQ_API_KEY))
            .base_url_http(lse.url().to_string())
            // The mock answers at once, as in the crate's own tests
            .calls_per_minute(NonZeroU32::new(6000).unwrap())
            .cme_calls_per_minute(NonZeroU32::new(6000).unwrap())
            .nasdaq_calls_per_minute(NonZeroU32::new(6000).unwrap())
            .build();
        let _turn = crate::live::node::turn();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let requests = missing(&catalog, &slices)?;
                let custom = missing_custom(&catalog, &requirements.custom_slices(from, to))?;
                let mut node = NodeFill::new();
                add_fill(&mut node, &requests, &custom, config, now);
                node.run(dir, clock_at(now)).await
            })
    }

    fn asked(lse: &MockLse) -> Vec<(String, String)> {
        lse.calls()
            .iter()
            .map(|call| {
                (
                    call.param("from").unwrap().to_string(),
                    call.param("to").unwrap().to_string(),
                )
            })
            .collect()
    }

    fn stored_trades(dir: &Path) -> Vec<TradeTick> {
        ParquetDataCatalog::new(dir, None, None, None, None)
            .trades()
            .identifiers(vec![GOLD_FUTURES.to_string()])
            .execute()
            .unwrap()
    }

    #[rstest]
    fn the_trades_lse_exports_are_written_back_to_the_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![Reply::file(GOLD_TRADES)]);

        fill(dir.path(), &lse, GOLD_FUTURES, vec![gold_futures()]).unwrap();

        let stored = stored_trades(dir.path());
        let rows: Vec<_> = stored
            .iter()
            .map(|t| (t.ts_event, t.price, t.size, t.aggressor_side))
            .collect();
        let row = |time, price, size| {
            (
                UnixNanos::from(at(time)),
                Price::from(price),
                Quantity::from(size),
                AggressorSide::NoAggressor,
            )
        };
        assert_eq!(
            rows,
            [
                row("10:00:00.619501", "4136.4", 1),
                row("10:00:00.619501", "4136.4", 1),
                row("10:00:00.690600", "4136.3", 1),
                row("10:00:00.690600", "4136.2", 2),
                row("10:00:00.690600", "4136.1", 2),
                row("10:00:00.901218", "4136.2", 1),
            ]
        );
        let ids: HashSet<_> = stored.iter().map(|t| t.trade_id).collect();
        assert_eq!(ids.len(), stored.len());
        let [export] = &lse.calls()[..] else {
            panic!("{:?}", lse.calls())
        };
        assert_eq!(
            (export.param("from"), export.param("to")),
            (Some("2026-10-21T10:00:00Z"), Some("2026-10-21T10:00:01Z"))
        );
    }

    #[rstest]
    fn lse_s_candles_are_written_back_to_the_catalog_as_bars_stamped_at_their_close() {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![Reply::file(GOLD_SPOT_MINUTES)]);
        let bars = format!("{GOLD_SPOT}-1-MINUTE-LAST-EXTERNAL");
        let requirements = DataRequirements {
            bar_types: vec![BarType::from(bars.as_str())],
            ticks: vec![],
            custom: vec![],
            options: vec![],
            warmup: SignedDuration::ZERO,
        };

        fill_requirements(
            dir.path(),
            &lse,
            &requirements,
            vec![gold_spot()],
            at("10:01:00"),
            at("10:05:00"),
        )
        .unwrap();

        let stored = ParquetDataCatalog::new(dir.path(), None, None, None, None)
            .bars()
            .identifiers(vec![bars])
            .execute()
            .unwrap();
        let rows: Vec<_> = stored
            .iter()
            .map(|b| (b.ts_event, b.open, b.high, b.low, b.close, b.volume))
            .collect();
        let row = |close, [open, high, low, last]: [&str; 4]| {
            (
                UnixNanos::from(at(close)),
                Price::from(open),
                Price::from(high),
                Price::from(low),
                Price::from(last),
                Quantity::from(0),
            )
        };
        assert_eq!(
            rows,
            [
                row("10:01:00", ["4118.01", "4119.21", "4116.91", "4118.01"]),
                row("10:02:00", ["4118.15", "4118.24", "4116.25", "4116.94"]),
                row("10:03:00", ["4116.97", "4117.27", "4115.27", "4116.17"]),
                row("10:04:00", ["4116.02", "4116.93", "4115.62", "4116.12"]),
                row("10:05:00", ["4116.25", "4118.36", "4116.25", "4118.16"]),
            ]
        );
        let [export] = &lse.calls()[..] else {
            panic!("{:?}", lse.calls())
        };
        assert_eq!(
            (
                export.param("timeframe"),
                export.param("from"),
                export.param("to")
            ),
            (
                Some("1m"),
                Some("2026-10-21T10:00:00Z"),
                Some("2026-10-21T10:05:00Z")
            )
        );
    }

    fn index(id: &str, raw: &str, precision: u8) -> InstrumentAny {
        InstrumentAny::IndexInstrument(
            IndexInstrument::builder()
                .instrument_id(InstrumentId::from(id))
                .raw_symbol(Symbol::from(raw))
                .currency(Currency::USD())
                .price_precision(precision)
                .size_precision(0)
                .price_increment(Price::new(10f64.powi(-i32::from(precision)), precision))
                .size_increment(Quantity::from(1))
                .ts_event(UnixNanos::default())
                .ts_init(UnixNanos::default())
                .build()
                .unwrap(),
        )
    }

    fn on_the_12th(time: &str) -> Timestamp {
        format!("2026-11-12T{time}Z").parse().unwrap()
    }

    /// The 12 November trade slice of each derived market, as pyarrow reads it.
    /// The futures' entries are in `the_trades_lse_exports_are_written_back_to_the_catalog`.
    #[rstest]
    #[case::us_stocks(
        ("AAPL-US_STOCKS.LSEDGE", "us_stocks", "AAPL"), 4, AAPL_TRADES,
        ("15:00:00", "15:00:00.999999999"), (54, 1829), ("15:00:00.00557", "15:00:00.968094"),
        ("358.54", "358.91")
    )]
    #[case::uk_stocks(
        ("VOD-UK_STOCKS.LSEDGE", "uk_stocks", "VOD"), 2, VOD_TRADES,
        ("10:00:00", "10:00:59.999999999"), (9, 33765), ("10:00:12.677", "10:00:35.279"),
        ("117.8", "117.85")
    )]
    #[case::ca_stocks(
        ("RY-CA_STOCKS.LSEDGE", "ca_stocks", "RY"), 2, RY_TRADES,
        ("15:00:00", "15:00:59.999999999"), (23, 3135), ("15:00:05.973", "15:00:36.614"),
        ("288.65", "288.86")
    )]
    #[case::crypto(
        ("BTCUSDT-CRYPTO.LSEDGE", "crypto", "BTCUSDT"), 2, BTCUSDT_TRADES,
        ("10:00:00", "10:00:00.999999999"), (36, 831_000), ("10:00:00.124", "10:00:00.124"),
        ("73496.29", "73497.39")
    )]
    fn the_trades_of_a_series_of_each_derived_market_fill_under_its_lsedge_id(
        #[case] (id, market, symbol): (&str, &str, &str),
        #[case] precision: u8,
        #[case] export: &[u8],
        #[case] window: (&str, &str),
        #[case] (count, total_size): (usize, u64),
        #[case] times: (&str, &str),
        #[case] prices: (&str, &str),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![Reply::file(export)]);
        let requirements = DataRequirements {
            bar_types: vec![],
            ticks: vec![TickSeries {
                data: NautilusDataType::TradeTick,
                instrument_id: InstrumentId::from(id),
            }],
            custom: vec![],
            options: vec![],
            warmup: SignedDuration::ZERO,
        };

        fill_requirements(
            dir.path(),
            &lse,
            &requirements,
            vec![index(id, symbol, precision)],
            on_the_12th(window.0),
            on_the_12th(window.1),
        )
        .unwrap();

        let stored = ParquetDataCatalog::new(dir.path(), None, None, None, None)
            .trades()
            .identifiers(vec![id.to_string()])
            .execute()
            .unwrap();
        let at = |time| UnixNanos::from(on_the_12th(time));
        assert_eq!(stored.len(), count);
        assert_eq!(
            (stored[0].ts_event, stored[stored.len() - 1].ts_event),
            (at(times.0), at(times.1))
        );
        assert_eq!(
            stored.iter().map(|t| t.size.as_f64()).sum::<f64>(),
            total_size as f64
        );
        let price = |price: &str| Price::from(price).as_f64();
        let (low, high) = stored.iter().fold((f64::MAX, f64::MIN), |(low, high), t| {
            (low.min(t.price.as_f64()), high.max(t.price.as_f64()))
        });
        assert_eq!((low, high), (price(prices.0), price(prices.1)));
        let [export] = &lse.calls()[..] else {
            panic!("{:?}", lse.calls())
        };
        assert_eq!(
            (
                export.param("market"),
                export.param("symbol"),
                export.param("timeframe")
            ),
            (Some(market), Some(symbol), Some("tick"))
        );
    }

    // Close, then open, high, low and last
    type BarRow = (&'static str, [&'static str; 4]);

    /// The 1-minute candles of a forex pair and an index on 12 November, as pyarrow reads them.
    ///
    /// Each bar is stamped a minute after its row opens.
    #[rstest]
    #[case::a_forex_pair(
        "EUR_USD-FOREX.LSEDGE", "forex", "EUR_USD", 5, EUR_USD_MINUTES, ("10:01:00", "10:05:00"),
        [
            ("10:01:00", ["1.10942", "1.10946", "1.10941", "1.10944"]),
            ("10:02:00", ["1.10942", "1.10944", "1.10933", "1.10938"]),
            ("10:03:00", ["1.10938", "1.10941", "1.10933", "1.10934"]),
            ("10:04:00", ["1.10933", "1.10939", "1.10930", "1.10938"]),
            ("10:05:00", ["1.10936", "1.10941", "1.10930", "1.10930"]),
        ]
    )]
    #[case::an_index(
        "SPX-INDICES.LSEDGE", "indices", "SPX", 2, SPX_MINUTES, ("15:01:00", "15:05:00"),
        [
            ("15:01:00", ["7600.07", "7600.07", "7589.80", "7590.37"]),
            ("15:02:00", ["7590.16", "7593.11", "7587.68", "7587.68"]),
            ("15:03:00", ["7587.39", "7588.30", "7584.93", "7586.79"]),
            ("15:04:00", ["7585.46", "7585.46", "7581.91", "7582.77"]),
            ("15:05:00", ["7583.60", "7590.34", "7582.70", "7588.98"]),
        ]
    )]
    fn the_bars_of_a_forex_pair_and_an_index_fill_under_their_lsedge_ids(
        #[case] id: &str,
        #[case] market: &str,
        #[case] symbol: &str,
        #[case] precision: u8,
        #[case] export: &[u8],
        #[case] window: (&str, &str),
        #[case] rows: [BarRow; 5],
    ) {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![Reply::file(export)]);
        let bars = format!("{id}-1-MINUTE-LAST-EXTERNAL");
        let requirements = DataRequirements {
            bar_types: vec![BarType::from(bars.as_str())],
            ticks: vec![],
            custom: vec![],
            options: vec![],
            warmup: SignedDuration::ZERO,
        };

        fill_requirements(
            dir.path(),
            &lse,
            &requirements,
            vec![index(id, symbol, precision)],
            on_the_12th(window.0),
            on_the_12th(window.1),
        )
        .unwrap();

        let stored = ParquetDataCatalog::new(dir.path(), None, None, None, None)
            .bars()
            .identifiers(vec![bars])
            .execute()
            .unwrap();
        let row = |b: &Bar| (b.ts_event, b.open, b.high, b.low, b.close, b.volume);
        let expected = |(close, [open, high, low, last]): BarRow| {
            (
                UnixNanos::from(on_the_12th(close)),
                Price::from(open),
                Price::from(high),
                Price::from(low),
                Price::from(last),
                Quantity::from(0),
            )
        };
        assert_eq!(
            stored.iter().map(row).collect::<Vec<_>>(),
            rows.map(expected)
        );
        let [export] = &lse.calls()[..] else {
            panic!("{:?}", lse.calls())
        };
        assert_eq!(
            (
                export.param("market"),
                export.param("symbol"),
                export.param("timeframe")
            ),
            (Some(market), Some(symbol), Some("1m"))
        );
    }

    #[rstest]
    fn an_index_s_quotes_fill_from_its_tick_slice_under_its_lsedge_id() {
        const SPX: &str = "SPX-INDICES.LSEDGE";
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![Reply::file(SPX_TICKS)]);
        let requirements = DataRequirements {
            bar_types: vec![],
            ticks: vec![TickSeries {
                data: NautilusDataType::QuoteTick,
                instrument_id: InstrumentId::from(SPX),
            }],
            custom: vec![],
            options: vec![],
            warmup: SignedDuration::ZERO,
        };

        fill_requirements(
            dir.path(),
            &lse,
            &requirements,
            vec![index(SPX, "SPX", 2)],
            on_the_12th("15:00:00"),
            on_the_12th("15:00:04.999999999"),
        )
        .unwrap();

        let stored = ParquetDataCatalog::new(dir.path(), None, None, None, None)
            .quotes()
            .identifiers(vec![SPX.to_string()])
            .execute()
            .unwrap();
        let rows: Vec<_> = stored
            .iter()
            .map(|q| (q.ts_event, q.bid_price, q.ask_price, q.bid_size, q.ask_size))
            .collect();
        let row = |time, value| {
            (
                UnixNanos::from(on_the_12th(time)),
                Price::from(value),
                Price::from(value),
                Quantity::from(0),
                Quantity::from(0),
            )
        };
        assert_eq!(
            rows,
            [
                row("15:00:00.034", "7600.07"),
                row("15:00:02.035", "7599.15"),
                row("15:00:03.067", "7599.18"),
            ]
        );
        let [export] = &lse.calls()[..] else {
            panic!("{:?}", lse.calls())
        };
        assert_eq!(
            (
                export.param("market"),
                export.param("symbol"),
                export.param("timeframe")
            ),
            (Some("indices"), Some("SPX"), Some("tick"))
        );
    }

    #[rstest]
    fn a_fill_of_an_lsedge_instrument_with_no_definition_fails_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![Reply::file(GOLD_TRADES)]);

        let err = fill(dir.path(), &lse, GOLD_FUTURES, vec![])
            .unwrap_err()
            .to_string();

        let request = format!("the definition of {GOLD_FUTURES}");
        for part in [request.as_str(), "LSE publishes no instrument definitions"] {
            assert!(err.contains(part), "{part}: {err}");
        }
        assert!(lse.calls().is_empty(), "{:?}", lse.calls());
        assert_eq!(stored_trades(dir.path()), []);
    }

    // Both are in its metadata, under the config's identifier, here the symbol
    fn lse_rows(source: &str, symbol: &str) -> CustomSeries {
        let metadata = nautilus_core::Params::new(
            [
                ("source".to_string(), serde_json::json!(source)),
                ("symbol".to_string(), serde_json::json!(symbol)),
            ]
            .into(),
        );
        CustomSeries::new("LseRow", symbol.to_string(), Some(metadata)).unwrap()
    }

    fn us10y() -> CustomSeries {
        lse_rows("bond_yields", "US10Y")
    }

    fn fill_bond_yields(dir: &Path, lse: &MockLse) -> anyhow::Result<()> {
        fill_bond_yields_over(
            dir,
            lse,
            (november("10T00:00:00"), november("13T00:00:00")),
            settled(),
        )
    }

    fn fill_bond_yields_over(
        dir: &Path,
        lse: &MockLse,
        (from, to): (Timestamp, Timestamp),
        now: Timestamp,
    ) -> anyhow::Result<()> {
        let requirements = DataRequirements {
            bar_types: vec![],
            ticks: vec![],
            custom: vec![us10y()],
            options: vec![],
            warmup: SignedDuration::ZERO,
        };
        fill_at(dir, lse, &requirements, vec![], (from, to), now)
    }

    fn november(time: &str) -> Timestamp {
        format!("2026-11-{time}Z").parse().unwrap()
    }

    #[rstest]
    #[case::under_its_symbol(us10y(), "US10Y")]
    #[case::under_the_identifier_its_config_chose(declared_treasury(), "TREASURY-10Y")]
    fn the_bond_yields_lse_exports_are_written_back_as_custom_data_of_their_series(
        #[case] series: CustomSeries,
        #[case] identifier: &str,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![
            Reply::json(REFERENCE_CATALOGUE),
            Reply::file(US10Y_BOND_YIELDS),
        ]);

        fill_custom(
            dir.path(),
            &lse,
            &series,
            ("2026-11-10T00:00:00Z", "2026-11-13T00:00:00Z"),
        )
        .unwrap();

        let mut catalog = ParquetDataCatalog::new(dir.path(), None, None, None, None);
        let stored = catalog
            .query_custom_data_dynamic(
                "LseRow",
                Some(&[identifier.to_string()]),
                None,
                None,
                None,
                None,
                true,
            )
            .unwrap();
        let rows: Vec<_> = stored
            .iter()
            .map(|data| {
                let Data::Custom(custom) = data else {
                    panic!("not custom data: {data:?}");
                };
                let row = custom.data.as_any().downcast_ref::<LseRow>().unwrap();
                (
                    custom.data_type.clone(),
                    row.ts_init,
                    row.fields["close"].clone(),
                )
            })
            .collect();
        let data_type = DataType::new(
            "LseRow",
            Some(nautilus_core::Params::new(
                [
                    ("source".to_string(), serde_json::json!("bond_yields")),
                    ("symbol".to_string(), serde_json::json!("US10Y")),
                ]
                .into(),
            )),
            Some(identifier.to_string()),
        );
        let row = |day: &str, close: f64| {
            (
                data_type.clone(),
                UnixNanos::from(november(&format!("{day}T00:00:00"))),
                serde_json::json!(close),
            )
        };
        assert_eq!(rows, [row("10", 4.884), row("11", 5.0), row("13", 5.133)]);
    }

    #[derive(Debug, Clone, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reader {}

    impl Part for Reader {
        const INSTRUMENTS: usize = 1;

        fn default_base() -> StrategyConfig {
            StrategyConfig {
                strategy_id: Some(StrategyId::from("READER-001")),
                order_id_tag: Some("001".to_string()),
                ..Default::default()
            }
        }

        fn reads(config: &StandardConfig<Self>) -> ConfigResult<Vec<Series>> {
            Ok(config.data.series.clone())
        }
    }

    // US10Y's bond yields are declared under the identifier `TREASURY-10Y`, not the symbol, and
    // loaded after the custom data types are registered, as the process does at its start.
    fn declared_treasury() -> CustomSeries {
        crate::venues::register_custom_data();
        let config: StandardConfig<Reader> = StandardConfig::load(
            r#"
            [data]
            series = [
                { data = "quotes", instrument_id = "XAUUSD.ICMARKETS" },
                { data = "Custom:LseRow", identifier = "TREASURY-10Y", metadata = { source = "bond_yields", symbol = "US10Y" } },
            ]
            warmup = "1h"

            [trade]
            instruments = [{ instrument_id = "XAUUSD.ICMARKETS" }]
            risk = "0.5%"
            "#,
        )
        .unwrap();
        let [series] = <[CustomSeries; 1]>::try_from(config.data_requirements().custom).unwrap();
        series
    }

    /// LSE has no row yet for the last date of the window (`lse`'s data client: the morning after),
    /// so the window is not recorded as stored and the next run asks again.
    #[rstest]
    fn a_window_of_bond_yields_reaching_into_a_day_lse_has_not_loaded_is_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let stored = MockLse::start(vec![
            Reply::json(REFERENCE_CATALOGUE),
            Reply::file(US10Y_BOND_YIELDS),
        ]);
        fill_bond_yields(dir.path(), &stored).unwrap();
        let now = november("16T12:00:00");
        let not_loaded = || {
            MockLse::start(vec![
                Reply::json(REFERENCE_CATALOGUE),
                Reply::refusal(404, REFERENCE_DATA_UNAVAILABLE),
            ])
        };
        let first = not_loaded();
        fill_bond_yields_over(dir.path(), &first, (november("10T00:00:00"), now), now).unwrap();

        let again = not_loaded();
        fill_bond_yields_over(dir.path(), &again, (november("10T00:00:00"), now), now).unwrap();

        let froms = [&first, &again].map(|lse| {
            lse.calls()
                .last()
                .and_then(|call| call.param("from").map(String::from))
        });
        assert_eq!(
            froms,
            [Some("2026-11-12"), Some("2026-11-12")].map(|from| from.map(String::from))
        );
    }

    /// GC rolls from GCQ26 into GCZ26 at 00:00 UTC on 29 July 2026 (`rolls/README.md`), so LSE is
    /// asked once per contract slice.
    #[rstest]
    fn a_roots_custom_series_fills_contract_by_contract_over_each_slice() {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![
            Reply::json(REFERENCE_CATALOGUE),
            Reply::file(US10Y_BOND_YIELDS),
            Reply::json(REFERENCE_CATALOGUE),
            Reply::file(US10Y_BOND_YIELDS),
        ]);
        let metadata = us10y().data_type().metadata().cloned();
        let series = CustomSeries::new("LseRow", "GC.XCEC".to_string(), metadata).unwrap();

        fill_custom(
            dir.path(),
            &lse,
            &series,
            ("2026-07-28T00:00:00Z", "2026-07-30T00:00:00Z"),
        )
        .unwrap();

        let exports: Vec<(String, String)> = lse
            .calls()
            .iter()
            .filter_map(|call| Some((call.param("from")?.into(), call.param("to")?.into())))
            .collect();
        assert_eq!(
            exports,
            [("2026-07-27", "2026-07-27"), ("2026-07-28", "2026-07-29")]
                .map(|(from, to)| (from.to_string(), to.to_string()))
        );
    }

    fn fill_custom(
        dir: &Path,
        lse: &MockLse,
        series: &CustomSeries,
        (from, to): (&str, &str),
    ) -> anyhow::Result<()> {
        let requirements = DataRequirements {
            bar_types: vec![],
            ticks: vec![],
            custom: vec![series.clone()],
            options: vec![],
            warmup: SignedDuration::ZERO,
        };
        fill_requirements(
            dir,
            lse,
            &requirements,
            vec![],
            from.parse().unwrap(),
            to.parse().unwrap(),
        )
    }

    fn stored_stamps(dir: &Path, series: &CustomSeries) -> Vec<UnixNanos> {
        let mut catalog = ParquetDataCatalog::new(dir, None, None, None, None);
        let identifier = series.identifier().to_string();
        catalog
            .query_custom_data_dynamic("LseRow", Some(&[identifier]), None, None, None, None, true)
            .unwrap()
            .iter()
            .map(|data| {
                let Data::Custom(custom) = data else {
                    panic!("not custom data: {data:?}");
                };
                assert_eq!(&custom.data_type, series.data_type());
                custom
                    .data
                    .as_any()
                    .downcast_ref::<LseRow>()
                    .unwrap()
                    .ts_init
            })
            .collect()
    }

    #[rstest]
    #[case::the_economic_calendar(
        lse_rows("economic_calendar", "US.Core Inflation Rate YoY"),
        vec![Reply::json(REFERENCE_CATALOGUE), Reply::file(US_CORE_CPI_CALENDAR)],
        ("2026-03-01T00:00:00Z", "2026-10-31T00:00:00Z"),
        US_CORE_CPI_RELEASED.to_vec()
    )]
    #[case::the_macro_series_of_releases(
        lse_rows("macro_release", "US.Core Inflation Rate YoY"),
        vec![Reply::file(US_CORE_CPI_RELEASES)],
        ("2026-03-01T00:00:00Z", "2026-10-31T00:00:00Z"),
        US_CORE_CPI_RELEASED.to_vec()
    )]
    #[case::the_commitments_of_traders(
        lse_rows("cot", "ZN"),
        vec![Reply::json(REFERENCE_CATALOGUE), Reply::file(ZN_COT)],
        ("2026-09-01T00:00:00Z", "2026-10-01T00:00:00Z"),
        vec![
            "2026-09-04T20:30:16Z",
            "2026-09-11T20:30:11Z",
            "2026-09-18T20:30:09Z",
            "2026-09-25T20:30:08Z",
        ]
    )]
    #[case::an_instrument_s_factors(
        lse_rows("factors_dividends", "AAPL-US_STOCKS"),
        vec![Reply::json(AAPL_FACTORS)],
        ("2026-01-01T00:00:00Z", "2026-10-31T00:00:00Z"),
        vec![
            "2026-02-10T00:00:00Z",
            "2026-05-12T00:00:00Z",
            "2026-08-11T00:00:00Z",
        ]
    )]
    #[case::bond_yields(
        us10y(),
        vec![Reply::json(REFERENCE_CATALOGUE), Reply::file(US10Y_BOND_YIELDS)],
        ("2026-11-10T00:00:00Z", "2026-11-13T00:00:00Z"),
        vec![
            "2026-11-10T00:00:00Z",
            "2026-11-11T00:00:00Z",
            "2026-11-13T00:00:00Z",
        ]
    )]
    fn each_kind_of_lse_s_other_sources_fills_written_back_at_the_times_its_rows_are_known(
        #[case] data_type: CustomSeries,
        #[case] script: Vec<Reply>,
        #[case] window: (&str, &str),
        #[case] stamps: Vec<&str>,
    ) {
        let utc = |time: &str| UnixNanos::from(time.parse::<Timestamp>().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let calls = script.len();
        let lse = MockLse::start(script);

        fill_custom(dir.path(), &lse, &data_type, window).unwrap();
        fill_custom(dir.path(), &lse, &data_type, window).unwrap();

        assert_eq!(
            stored_stamps(dir.path(), &data_type),
            stamps.iter().map(|time| utc(time)).collect::<Vec<_>>()
        );
        assert_eq!(lse.calls().len(), calls, "{:?}", lse.calls());
    }

    const US_CORE_CPI_RELEASED: [&str; 8] = [
        "2026-03-11T12:30:00Z",
        "2026-04-10T12:30:00Z",
        "2026-05-12T12:30:00Z",
        "2026-06-10T12:30:00Z",
        "2026-07-14T12:30:00Z",
        "2026-08-12T12:30:00Z",
        "2026-09-11T12:30:00Z",
        "2026-10-14T12:30:00Z",
    ];

    #[rstest]
    fn a_window_of_releases_lse_has_not_filled_is_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let calendar = lse_rows("economic_calendar", "US.Core Inflation Rate YoY");
        let february = ("2026-02-01T00:00:00Z", "2026-02-28T00:00:00Z");
        let lse = MockLse::start(vec![
            Reply::json(REFERENCE_CATALOGUE),
            Reply::file(US_CORE_CPI_CALENDAR),
            Reply::json(REFERENCE_CATALOGUE),
            Reply::file(US_CORE_CPI_CALENDAR),
        ]);

        fill_custom(dir.path(), &lse, &calendar, february).unwrap();
        fill_custom(dir.path(), &lse, &calendar, february).unwrap();

        assert_eq!(
            stored_stamps(dir.path(), &calendar),
            Vec::<UnixNanos>::new()
        );
        assert_eq!(lse.calls().len(), 4, "{:?}", lse.calls());
    }

    #[rstest]
    fn a_fill_of_macro_observations_fails_naming_the_releases() {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![]);

        let err = fill_custom(
            dir.path(),
            &lse,
            &lse_rows("macro_observation", "US.core_inflation_rate"),
            ("2026-06-01T00:00:00Z", "2026-10-31T00:00:00Z"),
        )
        .unwrap_err();

        assert!(err.to_string().contains("macro_release"), "{err:#}");
        assert!(lse.calls().is_empty(), "{:?}", lse.calls());
    }

    #[rstest]
    #[case::a_plan_required(
        Reply::refusal(403, PLAN_REQUIRED),
        GOLD_FUTURES,
        gold_futures(),
        &["plan-required", "This feed requires a subscription", "CME Group Lite"]
    )]
    #[case::a_symbol_unknown(
        Reply::refusal(404, SYMBOL_UNKNOWN),
        NOSUCH,
        defined_as(NOSUCH),
        &["symbol-unknown", "the trades of NOSUCH-FUTURES.LSEDGE"]
    )]
    fn lse_s_refusal_fails_the_fill_with_its_code_message_and_required_plan(
        #[case] refusal: Reply,
        #[case] id: &str,
        #[case] definition: InstrumentAny,
        #[case] parts: &[&str],
    ) {
        let dir = tempfile::tempdir().unwrap();
        let lse = MockLse::start(vec![refusal]);

        let err = fill(dir.path(), &lse, id, vec![definition])
            .unwrap_err()
            .to_string();

        for part in parts {
            assert!(err.contains(part), "{part}: {err}");
        }
        assert_eq!(stored_trades(dir.path()), []);
    }

    /// The next run asks for the 22nd alone, because LSE holds no row for it.
    #[rstest]
    #[case::of_rows(ROWS_EXHAUSTED)]
    #[case::of_the_allowance(ALLOWANCE_EXHAUSTED)]
    fn a_quota_stops_the_fill_with_lse_s_message_and_the_next_run_asks_only_what_is_missing(
        #[case] quota: &str,
    ) {
        let day = |time: &str| -> Timestamp { time.parse().unwrap() };
        let (from, to) = (
            day("2026-10-21T00:00:00Z"),
            day("2026-10-22T23:59:59.999999999Z"),
        );
        let dir = tempfile::tempdir().unwrap();

        // The first window ends at the first instant of the 22nd, which its export takes
        let refusing = MockLse::start(vec![Reply::file(GOLD_TRADES), Reply::refusal(429, quota)]);

        let err = fill_over(
            dir.path(),
            &refusing,
            GOLD_FUTURES,
            vec![gold_futures()],
            (from, to),
            settled(),
        )
        .unwrap_err()
        .to_string();

        let refusal: serde_json::Value = serde_json::from_str(quota).unwrap();
        let message = refusal["message"].as_str().unwrap();
        assert!(err.contains(message), "{message}: {err}");
        assert_eq!(stored_trades(dir.path()).len(), 6);
        let span = |from: &str, to: &str| (from.to_string(), to.to_string());
        assert_eq!(
            asked(&refusing),
            [
                span("2026-10-21T00:00:00Z", "2026-10-22T00:00:00.000000001Z"),
                span("2026-10-22T00:00:00.000000001Z", "2026-10-23T00:00:00Z"),
            ]
        );

        let resuming = MockLse::start(vec![Reply::refusal(404, DATE_NOT_TRADING)]);
        fill_over(
            dir.path(),
            &resuming,
            GOLD_FUTURES,
            vec![],
            (from, to),
            settled(),
        )
        .unwrap();

        assert_eq!(
            asked(&resuming),
            [(
                "2026-10-22T00:00:00.000000001Z".to_string(),
                "2026-10-23T00:00:00Z".to_string()
            )]
        );

        let done = MockLse::start(vec![]);
        fill_over(
            dir.path(),
            &done,
            GOLD_FUTURES,
            vec![],
            (from, to),
            settled(),
        )
        .unwrap();

        assert!(done.calls().is_empty(), "{:?}", done.calls());
    }

    #[rstest]
    fn a_window_lse_has_not_loaded_is_left_missing_for_the_next_run() {
        let dir = tempfile::tempdir().unwrap();
        let now = november("16T12:00:00");
        let from = now - SignedDuration::from_hours(72);
        let stored_to = now - SignedDuration::from_hours(20);
        let trade = TradeTick::new(
            InstrumentId::from(GOLD_FUTURES),
            Price::from("4136.4"),
            Quantity::from(1),
            AggressorSide::NoAggressor,
            TradeId::new("1"),
            UnixNanos::from(from),
            UnixNanos::from(from),
        );
        ParquetDataCatalog::new(dir.path(), None, None, None, None)
            .write_to_parquet(
                &[trade],
                Some(from.into()),
                Some((stored_to - SignedDuration::from_nanos(1)).into()),
                None,
            )
            .unwrap();

        let not_loaded = || vec![Reply::refusal(404, DATA_UNAVAILABLE_TODAY); 2];
        let first = MockLse::start(not_loaded());

        fill_over(
            dir.path(),
            &first,
            GOLD_FUTURES,
            vec![gold_futures()],
            (from, now),
            now,
        )
        .unwrap();

        let again = MockLse::start(not_loaded());
        fill_over(dir.path(), &again, GOLD_FUTURES, vec![], (from, now), now).unwrap();
        let asked = asked(&again);
        assert_eq!(
            asked.first().map(|(from, _)| from.as_str()),
            Some(stored_to.to_string().as_str()),
            "{asked:?}"
        );
    }

    /// LSE's CME stream carries as many contracts at once at Level 1 as LSE's WebSocket
    /// documentation gives the CME key's plan, `cme:liteplus` in its captured usage: 10,000,
    /// quotes and trades of any CME Group venue's contract counting together, COMEX's options
    /// beside CME's future.
    #[tokio::test]
    async fn the_cme_key_s_plan_sets_the_contracts_lse_streams_at_once_at_level_1() {
        let lse = MockLse::start(vec![Reply::json(USAGE_CME_LITEPLUS)]);
        let config = LseDataClientConfig::builder()
            .base_url_http(lse.url().to_string())
            .cme_api_key(SecretString::from(CME_API_KEY))
            .build();

        let limits = StreamLimits::new(vec![stream_limit(config).await.unwrap()]);

        // Each contract's quotes and trades, ESZ26's among them, and a depth, which Level 1 does
        // not carry
        let streamed = |count: usize| -> Vec<(NautilusDataType, InstrumentId)> {
            (1..count)
                .map(|strike| InstrumentId::from(format!("OGF27 C{strike}.XCEC").as_str()))
                .chain([InstrumentId::from("ESZ26.XCME")])
                .flat_map(|id| {
                    [
                        (NautilusDataType::QuoteTick, id),
                        (NautilusDataType::TradeTick, id),
                    ]
                })
                .chain([(
                    NautilusDataType::OrderBookDepth,
                    InstrumentId::from("GCG27.XCEC"),
                )])
                .collect()
        };
        limits.refuse_past(&streamed(10_000)).unwrap();
        let err = limits
            .refuse_past(&streamed(10_001))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("10001") && err.contains("cme:liteplus"),
            "{err}"
        );
        let [call] = <[_; 1]>::try_from(lse.calls()).unwrap();
        assert_eq!(
            (call.path.as_str(), call.api_key.as_deref()),
            ("/v3/usage", Some(CME_API_KEY))
        );
    }

    /// A live run's LSE client of GC's options, connected to a mock LSE answering GCG7's listings,
    /// GCG27's, none, and GCG7's again, and a mock CME stream. Its cache defines OGF27's 3500 call,
    /// which LSE lists, and its 3500 put moved to expire on 29 December, which it lists none of.
    struct LiveCme {
        lse: MockLse,
        stream: ::lse::testing::MockExchangeStream,
        client: Box<dyn DataClient>,
        unlisted: InstrumentId,
        listed: InstrumentId,
    }

    impl LiveCme {
        async fn connected() -> Self {
            use ::lse::testing::{
                CME_ESZ6_DOCUMENTED, MockExchangeStream, dbn_frames, ogf27_p3500, sent,
            };
            use nautilus_common::{
                cache::Cache, factories::DataClientFactory, live::runner::replace_data_event_sender,
            };
            use nautilus_model::enums::OptionKind;

            let lse = MockLse::start(vec![
                Reply::json(PAIRS_CME_OPTIONS_GCG7),
                Reply::json(PAIRS_CME_OPTIONS_GCG27),
                Reply::json(PAIRS_CME_OPTIONS_GCG7),
            ]);
            let stream = MockExchangeStream::cme(|_, _| {
                sent(dbn_frames(
                    &CME_ESZ6_DOCUMENTED.replace("ESZ6", "OGF7 C3500"),
                ))
            });
            let InstrumentAny::OptionContract(mut unlisted) = ogf27_p3500() else {
                unreachable!("an option")
            };
            let mut listed = unlisted.clone();
            listed.id = InstrumentId::from("OGF27 C3500.XCEC");
            listed.raw_symbol = "OGF7 C3500".into();
            listed.option_kind = OptionKind::Call;
            listed.expiration_ns = "2026-12-28T18:30:00Z".parse::<Timestamp>().unwrap().into();
            unlisted.expiration_ns = "2026-12-29T18:30:00Z".parse::<Timestamp>().unwrap().into();
            let mut cache = Cache::default();
            for option in [&unlisted, &listed] {
                cache
                    .add_instrument(InstrumentAny::OptionContract(option.clone()))
                    .unwrap();
            }
            let (tx, _events) = tokio::sync::mpsc::unbounded_channel();
            replace_data_event_sender(tx);
            let config = LseDataClientConfig::builder()
                .base_url_http(lse.url().to_string())
                .base_url_ws_cme(stream.url().to_string())
                .cme_api_key(SecretString::from(CME_API_KEY))
                .cme_calls_per_minute(NonZeroU32::new(6000).unwrap())
                .option_underlyings(vec![InstrumentId::from("GC.XCEC")])
                .build();
            let factory = LseDataClientFactory::new();
            let clock: Rc<RefCell<dyn Clock>> = Rc::new(RefCell::new(VirtualClock::new()));
            let mut client = factory
                .create(
                    factory.name(),
                    &config,
                    Rc::new(RefCell::new(cache)).into(),
                    clock,
                )
                .unwrap();
            client.connect().await.unwrap();
            Self {
                lse,
                stream,
                client,
                unlisted: unlisted.id,
                listed: listed.id,
            }
        }

        fn trades(id: InstrumentId) -> SubscribeTrades {
            SubscribeTrades::new(
                vec![id],
                Some(ClientId::from("LSE")),
                None,
                nautilus_core::UUID4::new(),
                UnixNanos::default(),
                None,
                None,
            )
        }

        /// The symbols each subscription of the stream named.
        fn streamed(&self) -> Vec<serde_json::Value> {
            self.stream
                .received()
                .into_iter()
                .map(|(_, frame)| frame["symbols"].clone())
                .collect()
        }
    }

    /// The warnings logged that LSE lists no listing of an option.
    fn unlisted_warnings() -> Vec<String> {
        crate::log_capture::lines()
            .into_iter()
            .filter(|line| line.starts_with("WARN") && line.contains("no listing"))
            .collect()
    }

    async fn warned() {
        nautilus_common::testing::wait_until_async(
            || {
                let warned = !unlisted_warnings().is_empty();
                async move { warned }
            },
            std::time::Duration::from_secs(10),
        )
        .await;
    }

    fn on_its_own_runtime(test: impl std::future::Future<Output = ()>) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(test);
    }

    /// A live run's LSE client of GC's options streams the members LSE lists and none of one it
    /// lists no listing of, which stays defined: its subscription asks GCG7's listings again once,
    /// warns once naming it, and streams nothing; its drop as it leaves the set and its
    /// subscription as it joins again are no error and ask LSE nothing more, as a fill of the set
    /// treats it.
    #[rstest]
    fn a_live_member_lse_lists_no_listing_of_warns_once_and_streams_nothing() {
        let name = "a_live_member_lse_lists_no_listing_of_warns_once_and_streams_nothing";
        if !crate::log_capture::alone(module_path!(), name) {
            return;
        }
        crate::log_capture::capture(log::LevelFilter::Warn);
        on_its_own_runtime(async {
            let mut live = LiveCme::connected().await;

            live.client
                .subscribe_trades(LiveCme::trades(live.unlisted))
                .unwrap();
            warned().await;
            let dropped = live.client.unsubscribe_trades(&UnsubscribeTrades::new(
                vec![live.unlisted],
                Some(ClientId::from("LSE")),
                None,
                nautilus_core::UUID4::new(),
                UnixNanos::default(),
                None,
                None,
            ));
            live.client
                .subscribe_trades(LiveCme::trades(live.unlisted))
                .unwrap();
            live.client
                .subscribe_trades(LiveCme::trades(live.listed))
                .unwrap();
            live.stream
                .wait_until(|received| !received.is_empty())
                .await;
            live.client.disconnect().await.unwrap();

            dropped.unwrap();
            assert_eq!(live.streamed(), [serde_json::json!(["OGF7 C3500"])]);
            assert_eq!(live.lse.calls().len(), 3);
            let [warning] = <[String; 1]>::try_from(unlisted_warnings()).unwrap();
            assert!(warning.contains(OGF27_P3500), "{warning}");
        });
    }

    /// A member's trades and quotes, subscribed at once, look it up twice at once, both missing
    /// it: the client warns of it once. The listed call subscribed after them streams once both
    /// lookups are done.
    #[rstest]
    fn two_lookups_at_once_of_a_member_lse_lists_no_listing_of_warn_once() {
        let name = "two_lookups_at_once_of_a_member_lse_lists_no_listing_of_warn_once";
        if !crate::log_capture::alone(module_path!(), name) {
            return;
        }
        crate::log_capture::capture(log::LevelFilter::Warn);
        on_its_own_runtime(async {
            let mut live = LiveCme::connected().await;

            live.client
                .subscribe_trades(LiveCme::trades(live.unlisted))
                .unwrap();
            live.client
                .subscribe_quotes(SubscribeQuotes::new(
                    vec![live.unlisted],
                    Some(ClientId::from("LSE")),
                    None,
                    nautilus_core::UUID4::new(),
                    UnixNanos::default(),
                    None,
                    None,
                ))
                .unwrap();
            warned().await;
            live.client
                .subscribe_trades(LiveCme::trades(live.listed))
                .unwrap();
            live.stream
                .wait_until(|received| !received.is_empty())
                .await;
            live.client.disconnect().await.unwrap();

            assert_eq!(live.streamed(), [serde_json::json!(["OGF7 C3500"])]);
            assert_eq!(live.lse.calls().len(), 3);
            let [warning] = <[String; 1]>::try_from(unlisted_warnings()).unwrap();
            assert!(warning.contains(OGF27_P3500), "{warning}");
        });
    }
}
