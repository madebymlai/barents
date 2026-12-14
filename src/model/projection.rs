//! Turns a decision's feature values and per-side payoffs into each model rule's input rows and
//! names.
//!
//! Each projection pairs a level's `LevelFeatures` with the target's payoff schema so a model's
//! feature names and its input row layout stay locked together:
//! - `SideProjection` (one-sided primary): the level's features, then its side's payoff features.
//! - `PairProjection` (two-sided primary): the level's features, then the mean of the sides'
//!   payoff features (`mean_<p>`), then the long's less the short's (`diff_<p>`).
//! - `MetaProjection` (filtering meta): the level's features, then the picked side's payoff
//!   features, then `PICKED_FEATURES`.

use super::{
    calibration::Expected,
    features::LevelFeatures,
    payoff::Picked,
    targets::{PerSide, Side},
};

/// The names of the last values of a filtering meta model's rows (`picked_values`).
pub const PICKED_FEATURES: [&str; 3] = ["picked_side", "signed_side_call_z", "level_z"];

/// The values of `PICKED_FEATURES` for `picked`, of side `s`, 1 a buy and -1 a sell, and the
/// primary's standardized signals: `s`, the side call's z-score signed by `s` (`s * side_call_z`),
/// and the level's z-score (`level_z`).
///
/// The primary's signals are standardized on each primary's own calibration window rather than
/// multiplied by its shrunk calibration slope `beta`, so a meta trained on an out-of-fold primary
/// and evaluated beside a freshly refit primary sees the same feature scale across retrains.
/// `side_call_z` is positive where the long is favored, so `s * side_call_z` is positive where the
/// side picked is. A one-sided primary has `side_call_z = 0` and carries its conviction in
/// `level_z`.
fn picked_values(picked: Picked) -> [f64; 3] {
    let side = match picked.side {
        Side::Long => 1.0,
        Side::Short => -1.0,
    };
    let Expected {
        level_z,
        side_call_z,
        ..
    } = picked.expected;
    [side, side * side_call_z, level_z]
}

/// The feature schema and row projection of a one-sided primary's model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SideProjection {
    features: LevelFeatures,
    side: Side,
    payoff_width: usize,
    names: Vec<String>,
}

impl SideProjection {
    /// Builds the projection of `side` reading `features` followed by `payoff_names`.
    #[must_use]
    pub fn new(features: LevelFeatures, side: Side, payoff_names: &[String]) -> Self {
        let names = features
            .names()
            .iter()
            .chain(payoff_names)
            .cloned()
            .collect();
        Self {
            features,
            side,
            payoff_width: payoff_names.len(),
            names,
        }
    }

    /// The names of its model's features, in the order of its rows.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The side whose payoff features it reads.
    #[must_use]
    pub const fn side(&self) -> Side {
        self.side
    }

    /// Projects a decision's `features` and `payoffs` into a row for `self.side()`.
    ///
    /// # Panics
    ///
    /// Panics if the side's payoff slice differs from the target's payoff width.
    #[must_use]
    pub fn row(&self, features: &[f64], payoffs: PerSide<&[f64]>) -> Vec<f64> {
        let payoff = payoffs.of(self.side);
        assert_eq!(
            payoff.len(),
            self.payoff_width,
            "a payoff of width {}, not {:?}",
            self.payoff_width,
            payoff
        );
        self.features
            .values(features)
            .chain(payoff.iter().copied())
            .collect()
    }
}

/// The feature schema and row projection of a two-sided primary's level and side-call models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairProjection {
    features: LevelFeatures,
    payoff_width: usize,
    names: Vec<String>,
}

impl PairProjection {
    /// Builds the projection reading `features`, then `mean_<p>` for each `payoff_names`, then
    /// `diff_<p>` for each.
    #[must_use]
    pub fn new(features: LevelFeatures, payoff_names: &[String]) -> Self {
        let prefixed =
            |prefix: &'static str| payoff_names.iter().map(move |p| format!("{prefix}_{p}"));
        let names = features
            .names()
            .iter()
            .cloned()
            .chain(prefixed("mean"))
            .chain(prefixed("diff"))
            .collect();
        Self {
            features,
            payoff_width: payoff_names.len(),
            names,
        }
    }

    /// The names of its models' features, in the order of their rows.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Projects a decision's `features` and `payoffs` into a row: its features, then the mean of
    /// the sides' payoffs `(long + short) / 2`, then the long's less the short's.
    ///
    /// # Panics
    ///
    /// Panics if either side's payoff slice differs from the target's payoff width.
    #[must_use]
    pub fn row(&self, features: &[f64], payoffs: PerSide<&[f64]>) -> Vec<f64> {
        let PerSide { long, short } = payoffs;
        assert_eq!(
            long.len(),
            short.len(),
            "a payoff of each side's width, the long's {long:?} and the short's {short:?}"
        );
        assert_eq!(
            long.len(),
            self.payoff_width,
            "a payoff of width {}, not {long:?}",
            self.payoff_width
        );
        let columns = || long.iter().zip(short);
        self.features
            .values(features)
            .chain(columns().map(|(long, short)| 0.5 * (long + short)))
            .chain(columns().map(|(long, short)| long - short))
            .collect()
    }
}

/// The feature schema and row projection of a filtering meta model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaProjection {
    features: LevelFeatures,
    payoff_width: usize,
    names: Vec<String>,
}

impl MetaProjection {
    /// Builds the projection reading `features`, then `payoff_names`, then `PICKED_FEATURES`.
    #[must_use]
    pub fn new(features: LevelFeatures, payoff_names: &[String]) -> Self {
        let names = features
            .names()
            .iter()
            .chain(payoff_names)
            .cloned()
            .chain(PICKED_FEATURES.map(String::from))
            .collect();
        Self {
            features,
            payoff_width: payoff_names.len(),
            names,
        }
    }

    /// The names of its meta model's features, in the order of its rows.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Projects a decision's `features`, `payoffs`, and primary `picked` into the meta model's
    /// row.
    ///
    /// # Panics
    ///
    /// Panics if the picked side's payoff slice differs from the target's payoff width.
    #[must_use]
    pub fn row(&self, features: &[f64], payoffs: PerSide<&[f64]>, picked: Picked) -> Vec<f64> {
        let payoff = payoffs.of(picked.side);
        assert_eq!(
            payoff.len(),
            self.payoff_width,
            "a payoff of width {}, not {payoff:?}",
            self.payoff_width
        );
        self.features
            .values(features)
            .chain(payoff.iter().copied())
            .chain(picked_values(picked))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use nautilus_model::identifiers::InstrumentId;
    use rstest::rstest;

    use super::*;
    use crate::{
        model::{config::Level, features::FeatureSet},
        strategy::{Declared, EmaArgs, IndicatorsConfig, Series, risk::R},
    };

    const AUD: &str = "AUD/USD.SIM";
    const GBP: &str = "GBP/USD.SIM";
    const EUR: &str = "EUR/USD.SIM";

    const A: Declared<EmaArgs> = Declared::new("a");
    const B: Declared<EmaArgs> = Declared::new("b");
    const C: Declared<EmaArgs> = Declared::new("c");

    fn by_level() -> std::rc::Rc<FeatureSet> {
        let indicators: IndicatorsConfig = toml::from_str(
            r#"
            a = { period = 1, price_type = "MID" }
            b = { period = 1, price_type = "MID" }
            c = { period = 1, price_type = "MID" }
            "#,
        )
        .unwrap();
        FeatureSet::builder()
            .feature(
                &[Series::quotes(InstrumentId::from(AUD))],
                A.meta(),
                &indicators,
            )
            .feature(&[Series::quotes(InstrumentId::from(GBP))], B, &indicators)
            .feature(
                &[Series::quotes(InstrumentId::from(EUR))],
                C.primary(),
                &indicators,
            )
            .build()
            .unwrap()
    }

    #[rstest]
    fn a_side_models_row_is_its_levels_features_then_its_sides_payoff() {
        let projection = SideProjection::new(
            by_level().level(Level::Primary),
            Side::Short,
            &["stop_loss_r".to_string()],
        );

        assert_eq!(projection.names(), ["b", "c", "stop_loss_r"]);
        let payoffs = PerSide {
            long: &[1.0][..],
            short: &[2.0][..],
        };
        let row = projection.row(&[0.7, 0.9, 1.1], payoffs);
        assert_eq!(row, [0.9, 1.1, 2.0]);
        assert_eq!(row.len(), projection.names().len());
    }

    #[rstest]
    #[case::a_bracket(
        &["take_profit_r", "stop_loss_r", "spread_r", "commission_r"],
        &[
            "mean_take_profit_r",
            "mean_stop_loss_r",
            "mean_spread_r",
            "mean_commission_r",
            "diff_take_profit_r",
            "diff_stop_loss_r",
            "diff_spread_r",
            "diff_commission_r",
        ]
    )]
    #[case::a_time_only_target(
        &["spread_r", "commission_r"],
        &["mean_spread_r", "mean_commission_r", "diff_spread_r", "diff_commission_r"]
    )]
    fn a_pair_models_names_are_its_levels_features_then_each_payoffs_mean_then_its_difference(
        #[case] payoff_names: &[&str],
        #[case] pair_payoff_names: &[&str],
    ) {
        let payoff_names: Vec<String> = payoff_names.iter().map(ToString::to_string).collect();
        let projection = PairProjection::new(by_level().level(Level::Primary), &payoff_names);

        assert_eq!(
            projection.names(),
            [&["b", "c"][..], pair_payoff_names].concat()
        );
    }

    /// The long's bracket is 1.5R and 2R, the short's 1.25R and 2.5R, both spread 0.125R, and the
    /// commission 0.25R and 0.5R: their means 1.375, 2.25, 0.125 and 0.375, and the long's less the
    /// short's 0.25, -0.5, 0 and -0.25.
    #[rstest]
    fn a_pair_models_row_is_its_levels_features_then_the_sides_mean_payoffs_then_their_differences()
    {
        let payoff_names: Vec<String> =
            ["take_profit_r", "stop_loss_r", "spread_r", "commission_r"]
                .into_iter()
                .map(String::from)
                .collect();
        let projection = PairProjection::new(by_level().level(Level::Primary), &payoff_names);
        let payoffs = PerSide {
            long: &[1.5, 2.0, 0.125, 0.25][..],
            short: &[1.25, 2.5, 0.125, 0.5][..],
        };

        let row = projection.row(&[0.7, 0.9, 1.1], payoffs);

        assert_eq!(
            row,
            [0.9, 1.1, 1.375, 2.25, 0.125, 0.375, 0.25, -0.5, 0.0, -0.25]
        );
        assert_eq!(row.len(), projection.names().len());
    }

    #[rstest]
    #[should_panic(expected = "a payoff of each side's width")]
    fn a_pair_models_row_of_sides_of_other_payoff_widths_is_refused() {
        let payoff_names = vec!["spread_r".to_string(), "commission_r".to_string()];
        let projection = PairProjection::new(by_level().level(Level::Primary), &payoff_names);
        let payoffs = PerSide {
            long: &[1.5, 2.0][..],
            short: &[1.25][..],
        };

        let _ = projection.row(&[0.7, 0.9, 1.1], payoffs);
    }

    #[rstest]
    #[should_panic(expected = "a payoff of width 2")]
    fn a_side_models_row_of_another_payoff_width_is_refused() {
        let payoff_names = vec!["spread_r".to_string(), "commission_r".to_string()];
        let projection =
            SideProjection::new(by_level().level(Level::Primary), Side::Long, &payoff_names);
        let payoffs = PerSide {
            long: &[1.5][..],
            short: &[1.25][..],
        };

        let _ = projection.row(&[0.7, 0.9, 1.1], payoffs);
    }

    /// A bracket's payoff is its take-profit and stop in R, its spread and its commission, a
    /// time-only target's its spread and its commission.
    #[rstest]
    #[case::a_bracket(&["take_profit_r", "stop_loss_r", "spread_r", "commission_r"])]
    #[case::a_time_only_target(&["spread_r", "commission_r"])]
    fn a_filtering_metas_names_are_its_levels_features_then_the_payoffs_then_the_picked_features(
        #[case] payoff_names: &[&str],
    ) {
        let payoff_names: Vec<String> = payoff_names.iter().map(ToString::to_string).collect();
        let projection = MetaProjection::new(by_level().level(Level::Meta), &payoff_names);

        assert_eq!(
            projection.names(),
            [
                &["a", "b"][..],
                &payoff_names.iter().map(String::as_str).collect::<Vec<_>>(),
                &["picked_side", "signed_side_call_z", "level_z"],
            ]
            .concat()
        );
    }

    /// A pick of standardized level `level_z = 0.25`. Two-sided, `side_call_z` is `1.5` towards the
    /// long or `-1.5` towards the short, so `signed_side_call_z` is `1.5` for either side;
    /// one-sided, `side_call_z = 0`.
    #[rstest]
    #[case::a_long(Side::Long, 1.5, 0.5, &[1.5, 2.0, 0.125, 0.25], &[1.0, 1.5, 0.25])]
    #[case::a_short(Side::Short, -1.5, 0.5, &[1.25, 2.5, 0.125, 0.5], &[-1.0, 1.5, 0.25])]
    #[case::a_one_sided_long(Side::Long, 0.0, 0.25, &[1.5, 2.0, 0.125, 0.25], &[1.0, 0.0, 0.25])]
    #[case::a_one_sided_short(Side::Short, 0.0, 0.25, &[1.25, 2.5, 0.125, 0.5], &[-1.0, 0.0, 0.25])]
    fn a_filtering_metas_row_is_its_features_the_picked_sides_payoff_and_its_signed_expectations(
        #[case] side: Side,
        #[case] side_call_z: f64,
        #[case] expected_r: f64,
        #[case] payoff: &[f64],
        #[case] picked_values: &[f64],
    ) {
        let payoff_names: Vec<String> =
            ["take_profit_r", "stop_loss_r", "spread_r", "commission_r"]
                .into_iter()
                .map(String::from)
                .collect();
        let projection = MetaProjection::new(by_level().level(Level::Meta), &payoff_names);
        let picked = Picked {
            side,
            expected_r: R::new(expected_r),
            expected: Expected {
                level: 0.25,
                side_call: 0.5,
                level_z: 0.25,
                side_call_z,
            },
        };
        let payoffs = PerSide {
            long: &[1.5, 2.0, 0.125, 0.25][..],
            short: &[1.25, 2.5, 0.125, 0.5][..],
        };

        let row = projection.row(&[0.7, 0.9, 1.1], payoffs, picked);

        assert_eq!(row, [&[0.7, 0.9][..], payoff, picked_values].concat());
        assert_eq!(row.len(), projection.names().len());
    }
}
