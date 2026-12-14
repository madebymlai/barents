//! Tests overlapping trades on a hedging venue (`strategy::orders`) and that `EmaCross` skips a
//! cross while a trade is already open (`common::trades`).
//!
//! The moves are too small to reach a stop loss (50 bps) or take profit (100 bps). The 32 USD risk
//! budget over a stop about 3.10 USD away sizes each trade at 10 ounces.
//!
//! - 13:00 at 610.60: buy 10 at 610.65 (long).
//! - 14:00 at 608.60: sell 10 at 608.55 (short, skipped by `EmaCross` while the long is open).
//! - 17:00: the long's 4-hour hold sells at the bid 609.55, for -11.00.
//! - 18:00: the short's 4-hour hold buys at the ask 607.65, for +9.00.

use std::process::Command;

use barents::{
    backtest::{Backtest, Commission},
    strategy::{
        Series,
        conversions::Conversions,
        ema::EmaCross,
        orders::{self, Bracket, Exits, Trade},
        risk::Stake,
    },
};
use jiff::SignedDuration;
use nautilus_common::{actor::DataActor, timer::TimeEvent};
use nautilus_core::UnixNanos;
use nautilus_model::{
    data::{Bar, BarType},
    enums::OrderSide,
    identifiers::{InstrumentId, StrategyId},
    types::Money,
};
use nautilus_trading::{
    nautilus_strategy,
    strategy::{StrategyConfig, StrategyCore},
};
use rstest::rstest;
use rust_decimal::{Decimal, prelude::Signed};

use crate::common::{self, ic, trades};

const LEVELS: [f64; 7] = [610.0, 608.0, 608.0, 608.0, 609.0, 607.0, 608.0];

/// Sends a long bracket at 13:00 and an overlapping short bracket at 14:00 to exercise
/// `strategy::orders` on a hedging venue independently of `EmaCross`.
#[derive(Debug)]
struct OverlappingBrackets {
    core: StrategyCore,
    bar_type: BarType,
    instrument_id: InstrumentId,
    stake: Stake,
}

impl OverlappingBrackets {
    fn new(bar_type: BarType, instrument_id: InstrumentId) -> Self {
        let config = StrategyConfig {
            strategy_id: Some(StrategyId::from("OVERLAP-001")),
            ..Default::default()
        };
        Self {
            core: StrategyCore::new_checked(config).unwrap(),
            bar_type,
            instrument_id,
            stake: Stake::new("0.32%".parse().unwrap()),
        }
    }

    fn send_bracket(&mut self, bar: &Bar, side: OrderSide) -> anyhow::Result<()> {
        let instrument = self
            .cache()
            .instrument(&self.instrument_id)
            .ok_or_else(|| anyhow::anyhow!("instrument {} not in cache", self.instrument_id))?;
        let close = bar.close.as_decimal();
        let favor = match side {
            OrderSide::Sell => -Decimal::ONE,
            _ => Decimal::ONE,
        };
        let tp = close + favor * close * Decimal::from(100) / Decimal::from(10_000);
        let sl = close - favor * close * Decimal::from(50) / Decimal::from(10_000);
        let on_tick =
            |exit: Decimal| orders::nearest_tick(&instrument, exit, (exit - close).signum());
        let stop_loss = on_tick(sl)?;
        Trade::new(
            self.instrument_id,
            side,
            bar.close,
            (close - stop_loss.as_decimal()).abs(),
            Exits {
                bracket: Some(Bracket {
                    take_profit: on_tick(tp)?,
                    stop_loss,
                }),
                time_limit: Some(SignedDuration::from_hours(4)),
            },
        )
        .send(self, self.stake, Conversions::new(vec![]).rates())
    }
}

nautilus_strategy!(OverlappingBrackets);

impl DataActor for OverlappingBrackets {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        if bar.bar_type != self.bar_type {
            return Ok(());
        }

        if bar.ts_event == UnixNanos::from(trades::at("13:00")) {
            self.send_bracket(bar, OrderSide::Buy)
        } else if bar.ts_event == UnixNanos::from(trades::at("14:00")) {
            self.send_bracket(bar, OrderSide::Sell)
        } else {
            Ok(())
        }
    }

    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        orders::on_time_event(self, event)?;
        Ok(())
    }
}

#[rstest]
fn on_a_hedging_venue_overlapping_trades_are_two_positions_each_closed_by_its_hold() {
    let instrument_id = InstrumentId::from(ic::INSTRUMENT_ID);
    let mut quotes = trades::quotes(&LEVELS);
    for quote in &mut quotes {
        quote.instrument_id = instrument_id;
    }
    let end = trades::end(&LEVELS);
    let catalog = ic::catalog_of(quotes, trades::at("09:00"), end);
    let bar_type = BarType::from(ic::HOUR_BARS);
    let mut backtest = Backtest {
        start: trades::start(),
        end,
        balance: Money::from("10000 USD"),
        commission: Commission::PerOrder(Money::from("0 USD")),
        ..ic::backtest(&catalog)
    };
    backtest.requirements.bar_types = vec![bar_type];

    let result = backtest
        .run(OverlappingBrackets::new(bar_type, instrument_id))
        .unwrap()
        .result;

    // Two brackets of 3 orders, two closes
    assert_eq!(result.total_orders, 8);
    assert_eq!(result.total_positions, 2);
    let pnl = &result.stats_pnls["USD"];
    assert_eq!(pnl["Max Loser"], -11.0);
    assert_eq!(pnl["Max Winner"], 9.0);
    assert_eq!(
        result.summary["account.ICMARKETS.balance.USD.total"],
        "9998.00 USD"
    );
}

#[rstest]
fn ema_skips_a_cross_while_a_trade_is_open() {
    let instrument_id = InstrumentId::from(ic::INSTRUMENT_ID);
    let mut quotes = trades::quotes(&LEVELS);
    for quote in &mut quotes {
        quote.instrument_id = instrument_id;
    }
    let end = trades::end(&LEVELS);
    let catalog = ic::catalog_of(quotes, trades::at("09:00"), end);
    let backtest = Backtest {
        start: trades::start(),
        end,
        balance: Money::from("10000 USD"),
        commission: Commission::PerOrder(Money::from("0 USD")),
        ..ic::backtest(&catalog)
    };
    let mut config = common::ema_config(1, 2, Some(common::session()));
    config.data.series = vec![Series::Bars(BarType::from(ic::HOUR_BARS))];
    config.trade.instruments[0].instrument_id = instrument_id;

    let result = backtest.run(EmaCross::new(config).unwrap()).unwrap().result;

    // Only the 13:00 long bracket (3 orders + 1 time-close); the 14:00 short cross is skipped
    assert_eq!(result.total_orders, 4);
    assert_eq!(result.total_positions, 1);
    let pnl = &result.stats_pnls["USD"];
    assert_eq!(pnl["Max Loser"], -11.0);
    assert_eq!(
        result.summary["account.ICMARKETS.balance.USD.total"],
        "9989.00 USD"
    );
}

/// Starting at 13:30 (between the 13:00 cross up and the 14:00 cross down) with `warmup = "3h30m"`
/// replays from 10:00 so the EMAs warm up, suppresses the 13:00 cross inside `[10:00, 13:30)`, and
/// takes only the 14:00 short (+9.00 USD).
#[rstest]
fn a_plain_backtest_warms_up_before_start_and_suppresses_warmup_crosses() {
    let instrument_id = InstrumentId::from(ic::INSTRUMENT_ID);
    let mut quotes = trades::quotes(&LEVELS);
    for quote in &mut quotes {
        quote.instrument_id = instrument_id;
    }
    let end = trades::end(&LEVELS);
    let catalog = ic::catalog_of(quotes, trades::at("09:00"), end);
    let start = trades::at("13:30");

    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("ema.toml");
    std::fs::write(
        &config,
        format!(
            r#"
            [data]
            series = [
                {{ data = "bars", instrument_id = "{id}", bar_spec = {{ step = 1, aggregation = "HOUR", price_type = "MID" }} }},
            ]
            warmup = "3h30m"
            session = {{ open = "09:00", close = "17:30", time_zone = "Europe/Berlin" }}

            [indicators.fast]
            period = 1

            [indicators.slow]
            period = 2

            [trade]
            instruments = [{{ instrument_id = "{id}" }}]
            risk = "0.32%"
            "#,
            id = ic::INSTRUMENT_ID,
        ),
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_barents"))
        .args(["backtest", "ema", "--config"])
        .arg(&config)
        .arg("--catalog")
        .arg(catalog.path())
        .args(["--start", &start.to_string(), "--end", &end.to_string()])
        .args(["--balance", "10000 USD", "--commission", "0 USD"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Orders: 4\nPositions: 1\n"), "{stdout}");
    assert!(stdout.contains("10009.00 USD"), "{stdout}");
    assert!(!stdout.contains("Max Loser: -11"), "{stdout}");

    // Direct API check: `Backtest::run` with `requirements.warmup` and `EmaCross::backtest`
    // matches and trims returns.
    let mut ema_config = common::ema_config(1, 2, Some(common::session()));
    ema_config.data.series = vec![Series::Bars(BarType::from(ic::HOUR_BARS))];
    ema_config.trade.instruments[0].instrument_id = instrument_id;
    let mut backtest = Backtest {
        start,
        end,
        balance: Money::from("10000 USD"),
        commission: Commission::PerOrder(Money::from("0 USD")),
        ..ic::backtest(&catalog)
    };
    backtest.requirements.warmup = SignedDuration::from_mins(210);
    let outcome = backtest
        .run(EmaCross::backtest(ema_config, start).unwrap())
        .unwrap();
    assert_eq!(outcome.result.total_orders, 4);
    assert_eq!(outcome.result.total_positions, 1);
    assert_eq!(outcome.result.stats_pnls["USD"]["Max Winner"], 9.0);
}
