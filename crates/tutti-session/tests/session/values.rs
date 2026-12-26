//! Saving the values of a node, and setting them with a patch.

use crate::support::{Level, NoControls, add, add_node, heard, level, level_node, session};
use tutti_param::{Controls, Param, Stepped};
use tutti_session::tutti_graph::{Declaration, Node, PrepareContext, PrepareError, Processor};
use tutti_session::{
    Key, PatchError, SavedValue, SavedValues, SetValueError, Speakers, UnknownNode, node, values,
    wire,
};
use tutti_units::{Db, Gain, Hz, Pan};

fn saved<const N: usize>(values: [(&str, SavedValue); N]) -> SavedValues {
    let named = values.map(|(name, value)| (name.to_owned(), value));
    named.into_iter().collect()
}

fn number(number: f64) -> SavedValue {
    SavedValue::Number(number)
}

fn step(name: &str) -> SavedValue {
    SavedValue::Step(name.to_owned())
}

#[test]
fn values_move_to_another_session() {
    let patch = || (level_node(1, 2.0), wire(level(1), Speakers));
    let (first, _offline) = session();
    first.patch(patch()).unwrap();
    first
        .controls(level(1))
        .unwrap()
        .level
        .store(Gain::new(7.0));
    let saved_values = first.values(level(1)).unwrap();
    assert_eq!(
        saved_values,
        saved([("level", number(7.0)), ("trim", number(0.0))])
    );

    let (second, mut offline) = session();
    second
        .patch((patch(), values(level(1), saved_values)))
        .unwrap();
    assert_eq!(heard(&mut offline), 7.0);
}

#[test]
fn a_running_node_gets_the_values_and_keeps_the_others() {
    let (session, mut offline) = session();
    let patch = || (level_node(1, 2.0), wire(level(1), Speakers));
    session.patch(patch()).unwrap();
    let controls = session.controls(level(1)).unwrap();
    controls.trim.store(Gain::new(0.5));
    let undo = values(level(1), saved([("level", number(3.0))]));
    session.patch((undo, patch())).unwrap();
    assert_eq!(
        controls.level.load().get(),
        3.0,
        "the node was not built again"
    );
    assert_eq!(heard(&mut offline), 3.5);

    controls.level.store(Gain::new(4.0));
    session.patch(patch()).unwrap();
    assert_eq!(
        heard(&mut offline),
        4.5,
        "a patch without values moves nothing"
    );
}

/// A node that is built again would keep the value it has now, but the saved one is asked for.
#[test]
fn a_saved_value_wins_over_the_one_a_new_node_keeps() {
    let (session, mut offline) = session();
    let patch = |settings: char| {
        (
            node(level(1), settings, |_| Level::new(2.0)),
            wire(level(1), Speakers),
        )
    };
    session.patch(patch('a')).unwrap();
    session
        .controls(level(1))
        .unwrap()
        .level
        .store(Gain::new(7.0));
    let old = values(level(1), saved([("level", number(3.0))]));
    session.patch((patch('b'), old)).unwrap();
    assert_eq!(heard(&mut offline), 3.0);
}

/// A node that says the value it was prepared with.
struct Prepared(Param<Gain>);

impl Node<f32> for Prepared {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        Err(PrepareError::Failed(self.0.load().get().to_string().into()))
    }
}

#[test]
fn a_new_node_is_prepared_with_its_values() {
    let (session, _offline) = session();
    let prepared = node(level(1), (), |()| {
        let controls = Level::new(2.0).1;
        (Prepared(controls.level.clone()), controls)
    });
    let error = session.patch((prepared, values(level(1), saved([("level", number(9.0))]))));
    let Err(PatchError::Prepare { source, .. }) = error else {
        panic!("{error:?}");
    };
    assert!(source.to_string().contains('9'), "{source}");
}

#[test]
fn a_refused_patch_sets_no_value() {
    let (session, _offline) = session();
    session.patch(level_node(1, 2.0)).unwrap();
    let nine = values(level(1), saved([("level", number(9.0))]));
    let error = session.patch((level_node(1, 2.0), nine, wire(level(1).output(5), Speakers)));
    assert!(matches!(error, Err(PatchError::MissingOutput { .. })));
    assert_eq!(session.controls(level(1)).unwrap().level.load().get(), 2.0);
}

#[test]
fn values_for_a_node_that_is_not_there() {
    let (session, _offline) = session();
    let error = session.patch((add_node(1, 1.0), values(level(1), SavedValues::new())));
    assert!(matches!(error, Err(PatchError::MissingNode(key)) if key == level(1).any()));
    let missing = session.values(add(1)).unwrap_err();
    assert_eq!(missing, UnknownNode(add(1).any()));
}

#[derive(Clone, Copy, Debug, PartialEq, Stepped)]
enum Shape {
    LowPass,
    HighPass,
}

#[derive(Clone, Controls)]
struct Band {
    level: Param<Db>,
    solo: Param<bool>,
}

#[derive(Clone, Controls)]
struct StripControls {
    cutoff: Param<Hz>,
    shape: Param<Shape>,
    bands: Vec<Band>,
    r#type: Param<u8>,
    pan: Param<Pan>,
}

/// A node with no ports.
struct Strip;

struct StripProcessor;

impl Node<f32> for Strip {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<f32>>), PrepareError> {
        Ok((Declaration::new(), Box::new(StripProcessor)))
    }
}

impl Processor<f32> for StripProcessor {
    fn process(&mut self, _: &mut tutti_session::tutti_graph::Io<'_, '_, f32>) {}
}

const STRIP: Key<StripControls, u32> = Key::new(1);

fn strip() -> StripControls {
    StripControls {
        cutoff: Param::new(Hz::new(1_000.0)),
        shape: Param::new(Shape::LowPass),
        bands: vec![Band {
            level: Param::new(Db::UNITY),
            solo: Param::new(false),
        }],
        r#type: Param::new(4),
        pan: Param::new(Pan::default()),
    }
}

/// Patches a strip with `values` and returns its controls and what is saved of them.
fn with(saved: SavedValues) -> (StripControls, SavedValues) {
    let (session, _offline) = session();
    let node = node(STRIP, (), |()| (Strip, strip()));
    session.patch((node, values(STRIP, saved))).unwrap();
    (
        session.controls(STRIP).unwrap(),
        session.values(STRIP).unwrap(),
    )
}

#[test]
fn every_kind_of_value_is_set_and_saved_again() {
    let all = saved([
        ("bands.0.level", number(f64::NEG_INFINITY)),
        ("bands.0.solo", number(1.0)),
        ("cutoff", number(300.0)),
        ("pan", number(-0.5)),
        ("shape", step("HighPass")),
        ("type", number(200.0)),
    ]);
    let (controls, again) = with(all.clone());
    assert_eq!(again, all);
    assert_eq!(all.check(&controls), []);
    assert_eq!(controls.shape.load(), Shape::HighPass);
    assert_eq!(controls.bands[0].level.load().get(), f64::NEG_INFINITY);
    assert!(controls.bands[0].solo.load());
    assert_eq!(controls.r#type.load(), 200);
}

#[test]
fn a_value_that_does_not_fit_is_skipped_and_reported() {
    let invalid = [
        ("bands.0.level", number(f64::INFINITY)),
        ("bands.0.solo", number(2.0)),
        ("cutoff", step("LowPass")),
        ("pan", number(1.5)),
        // The index of a step can change between versions, so only its name counts.
        ("shape", number(1.0)),
        ("type", number(0.5)),
    ];
    let mut old = saved(invalid.clone());
    old.insert("bands.1.level".to_owned(), number(-3.0));
    let (controls, now) = with(old.clone());
    assert_eq!(now, with(SavedValues::new()).1, "nothing is set");

    let mut errors: Vec<_> = invalid
        .into_iter()
        .map(|(name, value)| SetValueError::InvalidValue {
            name: name.to_owned(),
            value,
        })
        .collect();
    let name = "bands.1.level".to_owned();
    errors.insert(2, SetValueError::UnknownParameter { name });
    assert_eq!(old.check(&controls), errors);
}

#[test]
fn a_parameter_without_a_valid_value_is_not_saved() {
    let (session, _offline) = session();
    let node = node(STRIP, (), |()| (Strip, strip()));
    session.patch(node).unwrap();
    let controls = session.controls(STRIP).unwrap();
    controls.cutoff.store(Hz::new(f64::NAN));
    controls.bands[0].level.store(Db::new(f64::INFINITY));
    let values = session.values(STRIP).unwrap();
    assert_eq!(values.get("cutoff"), None);
    assert_eq!(values.get("bands.0.level"), None);
    assert_eq!(values.get("shape"), Some(&step("LowPass")));
}

#[test]
fn a_node_without_parameters_has_no_values() {
    let (session, _offline) = session();
    let key: Key<NoControls, u32> = Key::new(1);
    session
        .patch(node(key, (), |()| (Strip, NoControls)))
        .unwrap();
    assert!(session.values(key).unwrap().is_empty());
}

#[cfg(feature = "serde")]
mod serde {
    use super::*;

    fn values() -> SavedValues {
        saved([
            ("level", number(f64::NEG_INFINITY)),
            ("cutoff", number(1_000.0)),
            ("shape", step("HighPass")),
        ])
    }

    #[test]
    fn json_is_a_map_of_numbers_and_names() {
        let json = serde_json::to_string(&values()).unwrap();
        assert_eq!(
            json,
            r#"{"cutoff":1000.0,"level":"-inf","shape":"HighPass"}"#
        );
        assert_eq!(
            serde_json::from_str::<SavedValues>(&json).unwrap(),
            values()
        );
    }

    #[test]
    fn whole_numbers_in_json_are_read() {
        let read: SavedValues = serde_json::from_str(r#"{"a":3,"b":-3}"#).unwrap();
        assert_eq!(read, saved([("a", number(3.0)), ("b", number(-3.0))]));
    }

    #[test]
    fn a_binary_format_reads_back_what_it_wrote() {
        let bytes = postcard::to_allocvec(&values()).unwrap();
        assert_eq!(
            postcard::from_bytes::<SavedValues>(&bytes).unwrap(),
            values()
        );
    }

    #[test]
    fn nan_and_positive_infinity_are_refused() {
        for bad in [f64::NAN, f64::INFINITY] {
            assert!(serde_json::to_string(&number(bad)).is_err());
            assert!(postcard::to_allocvec(&number(bad)).is_err());
            // The first byte is the variant.
            let bytes: Vec<u8> = [0].into_iter().chain(bad.to_le_bytes()).collect();
            assert!(postcard::from_bytes::<SavedValue>(&bytes).is_err());
        }
    }
}
