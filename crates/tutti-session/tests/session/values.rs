//! Saving the values of a node, and setting them with a patch.

use crate::TestSample;
use crate::support::{
    Level, LevelControls, TestId, add, add_node, level, level_node, render_value, session,
};
use tutti_param::{Controls, Param, Stepped};
use tutti_session::NoControls;
use tutti_session::tutti_graph::{Declaration, Node, PrepareContext, PrepareError, Processor};
use tutti_session::{
    ChangeResult, Key, NodeValues, PatchError, SavedValue, Session, SetValueError, Speakers,
    Uncompared, Values, node, wire,
};
use tutti_units::{Db, Gain, Hz, Pan};

fn node_values<const N: usize>(values: [(&str, SavedValue); N]) -> NodeValues {
    let named = values.map(|(name, value)| (name.to_owned(), value));
    named.into_iter().collect()
}

/// Values for one node.
fn values_for_node<C>(key: Key<C, TestId>, values: NodeValues) -> Values<TestId> {
    Values::from_iter([(*key.id(), values)])
}

fn number(number: f64) -> SavedValue {
    SavedValue::Number(number)
}

fn step(name: &str) -> SavedValue {
    SavedValue::Step(name.to_owned())
}

/// The values of all nodes are saved and set at once.
#[test]
fn values_move_to_another_session() {
    let patch = || {
        (
            (level_node(1, 2.0), add_node(1, 10.0)),
            (wire(level(1), add(1)), wire(add(1), Speakers)),
        )
    };
    let (first, _offline) = session();
    first.patch(patch()).unwrap();
    let controls = first.controls(level(1)).unwrap();
    controls.now().level.store(Gain::new(7.0));
    let controls = first.controls(add(1)).unwrap();
    controls.now().amount.store(Gain::new(20.0));
    let all = first.values();
    let ids: Vec<_> = all.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, [TestId::Level(1), TestId::Add(1)]);
    let one = node_values([("level", number(7.0)), ("trim", number(0.0))]);
    assert_eq!(all.get(&TestId::Level(1)), Some(&one));

    let (second, mut offline) = session();
    let patched = second.patch((patch(), all)).unwrap();
    assert_eq!(patched.skipped, []);
    assert_eq!(render_value(&mut offline), 27.0);
}

#[test]
fn a_running_node_gets_the_values_and_keeps_the_others() {
    let (session, mut offline) = session();
    let patch = || (level_node(1, 2.0), wire(level(1), Speakers));
    session.patch(patch()).unwrap();
    let controls = session.controls(level(1)).unwrap();
    controls.now().trim.store(Gain::new(0.5));
    let undo = values_for_node(level(1), node_values([("level", number(3.0))]));
    session.patch((undo, patch())).unwrap();
    assert_eq!(
        controls.now().level.load().get(),
        3.0,
        "the node was not built again"
    );
    assert_eq!(render_value(&mut offline), 3.5);

    controls.now().level.store(Gain::new(4.0));
    session.patch(patch()).unwrap();
    assert_eq!(
        render_value(&mut offline),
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
        .now()
        .level
        .store(Gain::new(7.0));
    let old = values_for_node(level(1), node_values([("level", number(3.0))]));
    session.patch((patch('b'), old)).unwrap();
    assert_eq!(render_value(&mut offline), 3.0);
}

/// A value that was opened stays when the node is built again.
#[test]
fn a_saved_value_is_not_taken_for_the_one_a_node_starts_with() {
    let (session, _offline) = session();
    let patch = |settings: char| node(level(1), settings, |_| Level::new(2.0));
    let nine = values_for_node(level(1), node_values([("level", number(9.0))]));
    session.patch((patch('a'), nine)).unwrap();
    session.patch(patch('b')).unwrap();
    assert_eq!(
        session.controls(level(1)).unwrap().now().level.load().get(),
        9.0
    );
}

/// Two nodes can share a parameter, so a new node must not move it before the patch is accepted.
#[test]
fn a_refused_patch_moves_no_shared_parameter() {
    let (session, _offline) = session();
    session.patch(level_node(1, 2.0)).unwrap();
    let running = session.controls(level(1)).unwrap();
    let patch = |output| {
        let shared = Uncompared((*running.now()).clone());
        let build = |shared: &Uncompared<LevelControls>| (Level::new(2.0).0, shared.0.clone());
        let nine = values_for_node(level(2), node_values([("level", number(9.0))]));
        let nodes = (level_node(1, 2.0), node(level(2), shared, build));
        (nodes, nine, wire(level(1).output(output), Speakers))
    };
    assert!(session.patch(patch(5)).is_err());
    assert_eq!(running.now().level.load().get(), 2.0);
    session.patch(patch(0)).unwrap();
    assert_eq!(running.now().level.load().get(), 9.0);
}

/// The same for a node that is built again and would keep its value.
#[test]
fn a_refused_patch_keeps_no_value_in_a_shared_parameter() {
    let (session, _offline) = session();
    session
        .patch((level_node(1, 2.0), node(level(2), 'a', |_| Level::new(2.0))))
        .unwrap();
    let first = session.controls(level(1)).unwrap();
    let second = session.controls(level(2)).unwrap();
    second.now().level.store(Gain::new(7.0));
    let shared = Uncompared((*first.now()).clone());
    let again = node(level(2), ('b', shared), |(_, shared)| {
        (Level::new(2.0).0, shared.0.clone())
    });
    let bad = wire(level(1).output(5), Speakers);
    assert!(session.patch((level_node(1, 2.0), again, bad)).is_err());
    assert_eq!(first.now().level.load().get(), 2.0);
}

/// A node that says the value it was prepared with.
struct Prepared(Param<Gain>);

impl Node<TestSample> for Prepared {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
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
    let error = session.patch((
        prepared,
        values_for_node(level(1), node_values([("level", number(9.0))])),
    ));
    let Err(PatchError::Prepare { error, .. }) = error else {
        panic!("{error:?}");
    };
    assert!(error.to_string().contains('9'), "{error}");
}

#[test]
fn a_refused_patch_sets_no_value() {
    let (session, _offline) = session();
    session.patch(level_node(1, 2.0)).unwrap();
    let nine = values_for_node(level(1), node_values([("level", number(9.0))]));
    let error = session.patch((level_node(1, 2.0), nine, wire(level(1).output(5), Speakers)));
    assert!(matches!(error, Err(PatchError::MissingOutput { .. })));
    assert_eq!(
        session.controls(level(1)).unwrap().now().level.load().get(),
        2.0
    );
}

#[test]
fn the_values_of_a_replaced_patch_are_heard_with_the_newer_one() {
    // For a node that the replaced patch added, and for one that was there.
    for is_there in [false, true] {
        let (session, mut offline) = session();
        let values = values_for_node(level(1), node_values([("level", number(5.0))]));
        let song = || (level_node(1, 2.0), wire(level(1), Speakers));
        // A second node, so that the graph changes and the first patch has one to be replaced.
        let more = || (song(), level_node(2, 0.0));
        if is_there {
            session.patch(song()).unwrap();
            assert_eq!(render_value(&mut offline), 2.0);
        }
        let first = session.patch((more(), values)).unwrap().applied;
        let second = session.patch(more()).unwrap().applied;
        assert_eq!(first.wait().unwrap(), ChangeResult::Replaced);
        assert!(!second.is_finished());
        assert_eq!(render_value(&mut offline), 5.0, "was there: {is_there}");
        assert_eq!(second.wait().unwrap(), ChangeResult::Applied);
    }
}

/// An app can undo with all values it has, also those of nodes it no longer has.
#[test]
fn values_of_a_node_that_is_not_there_are_skipped() {
    let (session, mut offline) = session();
    let mut values = values_for_node(level(1), node_values([("level", number(5.0))]));
    values.insert(TestId::Add(9), node_values([("amount", number(1.0))]));
    let patch = (level_node(1, 2.0), wire(level(1), Speakers));
    let patched = session.patch((patch, values)).unwrap();
    assert_eq!(render_value(&mut offline), 5.0);
    assert_eq!(
        patched.skipped,
        [SetValueError::UnknownNode(TestId::Add(9))]
    );
}

#[test]
fn the_last_of_several_values_counts() {
    let (session, _offline) = session();
    let old = values_for_node(
        level(1),
        node_values([("level", number(5.0)), ("trim", number(1.0))]),
    );
    let new = values_for_node(level(1), node_values([("level", number(6.0))]));
    session.patch((level_node(1, 2.0), old, new)).unwrap();
    let both = node_values([("level", number(6.0)), ("trim", number(1.0))]);
    assert_eq!(session.values().get(&TestId::Level(1)), Some(&both));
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

impl Node<TestSample> for Strip {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        Ok((Declaration::new(), Box::new(StripProcessor)))
    }
}

impl Processor<TestSample> for StripProcessor {
    fn process(&mut self, _: &mut tutti_session::tutti_graph::Io<'_, '_, TestSample>) {}
}

const STRIP: Key<StripControls, TestId> = Key::new(TestId::Other(1));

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

/// Patches a strip with `saved`. Returns the session, and what it saves of the strip.
fn patch_strip(
    saved: NodeValues,
) -> (
    Session<TestId, TestSample>,
    NodeValues,
    Vec<SetValueError<TestId>>,
) {
    let (session, _offline) = session();
    let node = node(STRIP, (), |()| (Strip, strip()));
    let skipped = session
        .patch((node, values_for_node(STRIP, saved)))
        .unwrap()
        .skipped;
    let now = session.values().remove(STRIP.id()).unwrap();
    (session, now, skipped)
}

#[test]
fn every_kind_of_value_is_set_and_saved_again() {
    let all = node_values([
        ("bands.0.level", number(f64::NEG_INFINITY)),
        ("bands.0.solo", number(1.0)),
        ("cutoff", number(300.0)),
        ("pan", number(-0.5)),
        ("shape", step("HighPass")),
        ("type", number(200.0)),
    ]);
    let (session, again, skipped) = patch_strip(all.clone());
    assert_eq!(again, all);
    assert_eq!(skipped, []);
    let controls = session.controls(STRIP).unwrap();
    assert_eq!(controls.now().shape.load(), Shape::HighPass);
    assert_eq!(
        controls.now().bands[0].level.load().get(),
        f64::NEG_INFINITY
    );
    assert!(controls.now().bands[0].solo.load());
    assert_eq!(controls.now().r#type.load(), 200);
}

#[test]
fn a_value_that_does_not_fit_is_skipped_and_reported() {
    let invalid = [
        ("bands.0.level", number(f64::INFINITY)),
        ("bands.0.solo", number(2.0)),
        ("cutoff", number(f64::NEG_INFINITY)),
        ("pan", number(1.5)),
        // The index of a step can change between versions, so only its name counts.
        ("shape", number(1.0)),
        ("type", step("LowPass")),
    ];
    let mut old = node_values(invalid.clone());
    old.insert("bands.1.level".to_owned(), number(-3.0));
    let (_, now, skipped) = patch_strip(old);
    assert_eq!(now, patch_strip(NodeValues::new()).1, "nothing is set");

    let mut errors: Vec<_> = invalid
        .into_iter()
        .map(|(name, value)| SetValueError::InvalidValue {
            id: *STRIP.id(),
            name: name.to_owned(),
            value,
        })
        .collect();
    let id = *STRIP.id();
    let name = "bands.1.level".to_owned();
    errors.insert(2, SetValueError::UnknownParameter { id, name });
    assert_eq!(skipped, errors);
}

#[test]
fn a_parameter_without_a_valid_value_is_not_saved() {
    let (session, _offline) = session();
    let node = node(STRIP, (), |()| (Strip, strip()));
    session.patch(node).unwrap();
    let controls = session.controls(STRIP).unwrap();
    controls.now().cutoff.store(Hz::new(f64::NAN));
    controls.now().bands[0].level.store(Db::new(f64::INFINITY));
    let all = session.values();
    let values = all.get(STRIP.id()).unwrap();
    assert_eq!(values.get("cutoff"), None);
    assert_eq!(values.get("bands.0.level"), None);
    assert_eq!(values.get("shape"), Some(&step("LowPass")));
}

#[test]
fn a_node_without_parameters_has_no_values() {
    let (session, _offline) = session();
    let key: Key<NoControls, TestId> = Key::new(TestId::Other(1));
    session
        .patch(node(key, (), |()| (Strip, NoControls)))
        .unwrap();
    assert!(session.values().is_empty());
}

#[cfg(feature = "serde")]
mod files {
    use super::*;

    fn values() -> NodeValues {
        node_values([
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
        assert_eq!(serde_json::from_str::<NodeValues>(&json).unwrap(), values());
    }

    #[test]
    fn all_values_are_a_list_of_nodes() {
        let mut all = values_for_node(level(1), node_values([("level", number(2.5))]));
        all.insert(TestId::Add(1), node_values([("amount", number(1.0))]));
        let json = serde_json::to_string(&all).unwrap();
        assert_eq!(
            json,
            r#"[{"node":{"Level":1},"values":{"level":2.5}},{"node":{"Add":1},"values":{"amount":1.0}}]"#
        );
        assert_eq!(serde_json::from_str::<Values<TestId>>(&json).unwrap(), all);
        let bytes = postcard::to_allocvec(&all).unwrap();
        assert_eq!(postcard::from_bytes::<Values<TestId>>(&bytes).unwrap(), all);
    }

    /// `serde_json` gives this for the number 300.5 if any crate of the app turns on its feature
    /// `arbitrary_precision`.
    #[test]
    fn a_number_of_arbitrary_precision_is_read() {
        let read = |json| serde_json::from_str::<SavedValue>(json);
        let value = read(r#"{"$serde_json::private::Number":"300.5"}"#).unwrap();
        assert_eq!(value, number(300.5));
        assert!(read(r#"{"$serde_json::private::Number":"inf"}"#).is_err());
        assert!(read(r#"{"number":"300.5"}"#).is_err());
        assert!(read("{}").is_err());
    }

    /// Inside of an enum with a tag, serde does not tell a value that the format is binary.
    #[test]
    fn a_binary_format_reads_values_inside_of_an_enum_with_a_tag() {
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        #[serde(tag = "version")]
        enum File {
            One { knobs: Values<TestId> },
        }
        let knobs = values_for_node(level(1), values());
        let file = File::One { knobs };
        let mut bytes = Vec::new();
        ciborium::into_writer(&file, &mut bytes).unwrap();
        assert_eq!(ciborium::from_reader::<File, _>(&bytes[..]).unwrap(), file);
    }

    #[test]
    fn whole_numbers_in_json_are_read() {
        let read: NodeValues = serde_json::from_str(r#"{"a":3,"b":-3}"#).unwrap();
        assert_eq!(read, node_values([("a", number(3.0)), ("b", number(-3.0))]));
    }

    #[test]
    fn a_binary_format_reads_back_what_it_wrote() {
        let bytes = postcard::to_allocvec(&values()).unwrap();
        assert_eq!(
            postcard::from_bytes::<NodeValues>(&bytes).unwrap(),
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
