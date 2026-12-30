//! Drawn patches, checking what `patch` does with values when nodes are built again against a
//! plain model of the rule. The model was not written by the author of the code that it checks.
//!
//! The rule, as modeled:
//!
//! - A parameter with the same first value as last time is the same parameter: it keeps its value,
//!   and the old handle sets it.
//! - One with another first value is a new parameter at that value, which the old handle does not
//!   set.
//! - One that cannot be shared, being in a bank, followed or following, gets a copy.
//! - A `Param` that a node already had is left alone.
//! - Of several rebuilt nodes on one `Param` that would keep it, the one whose id comes first gives
//!   the value and the old handle.
//! - Of the patch's values for one value under several ids, that of the first id that has one counts.
//! - What is set through an old handle while the patch runs stays.

use std::collections::BTreeMap;

use tutti_param::{Param, bank};
use tutti_session::tutti_graph::{Declaration, Node, PrepareContext, PrepareError, Processor};
use tutti_session::{
    Key, NoControls, NodeValues, Patch, SavedValue, Session, Speakers, Uncompared, Values, node,
    wire,
};
use tutti_units::Gain;

use crate::TestSample;
use crate::support::{Level, TestId, level, render_value, session};

/// The number of drawn cases.
const SEEDS: u64 = 1_000;

type TestSession = Session<TestId, TestSample>;
type TestPatch = Patch<TestId, TestSample>;

fn values(list: &[(u32, f64)]) -> Values<TestId> {
    list.iter()
        .map(|&(id, value)| {
            let values: NodeValues = [("level".to_owned(), SavedValue::Number(value))]
                .into_iter()
                .collect();
            (*level(id).id(), values)
        })
        .collect()
}

fn handle(session: &TestSession, id: u32) -> Param<Gain> {
    session.controls(level(id)).unwrap().now().level.clone()
}

/// A node with a parameter of its own that starts at `first`.
fn own(id: u32, settings: char, first: f64) -> TestPatch {
    node(level(id), (settings, first), |&(_, first)| {
        Level::new(first)
    })
}

/// A node with a parameter of the app's.
fn given(id: u32, settings: char, apps: &Param<Gain>) -> TestPatch {
    node(
        level(id),
        (settings, Uncompared(apps.clone())),
        |(_, apps)| Level::with_level(apps.0.clone()),
    )
}

/// A node that turns knobs while the patch builds it.
fn turner(turns: Vec<(Param<Gain>, f64)>) -> TestPatch {
    node(level(9), Uncompared(turns), |turns| {
        for (knob, to) in &turns.0 {
            knob.store(Gain::new(*to));
        }
        Level::new(0.0)
    })
}

fn get(param: &Param<Gain>) -> f64 {
    param.load().get()
}

/// Draws the cases of one seed.
struct Rng(u64);

impl Rng {
    /// Returns a number below `n`.
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    /// Returns `true` once in `n` times.
    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

/// How a parameter of the app's is tied to others, which says whether it can be shared.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Tie {
    Free,
    Followed,
    Following,
    InBank,
}

/// A parameter of the app's, and what has to live with it.
struct App {
    param: Param<Gain>,
    /// Its follower, or what it follows.
    other: Option<Param<Gain>>,
    _writes: Option<Box<dyn std::any::Any>>,
    tie: Tie,
}

fn app(tie: Tie, value: f64) -> App {
    let mut app = App {
        param: Param::new(Gain::new(value)),
        other: None,
        _writes: None,
        tie,
    };
    match tie {
        Tie::Free => {}
        Tie::Followed => {
            let follower = Param::new(Gain::new(value));
            follower.share_with(&app.param).unwrap();
            app.other = Some(follower);
        }
        Tie::Following => {
            let root = Param::new(Gain::new(value));
            app.param.share_with(&root).unwrap();
            app.other = Some(root);
        }
        Tie::InBank => {
            let (cells, writes) = bank([value]);
            app.param = cells.param::<Gain>(0).unwrap();
            app._writes = Some(Box::new(writes));
        }
    }
    app
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    New,
    Rebuilt,
    Stays,
}

/// A value: a node's own before the patch, its own after, or that of a `Param` of the app's.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Value {
    Old(usize),
    New(usize),
    App(usize),
}

#[derive(Clone, Copy, Debug)]
struct Spec {
    kind: Kind,
    /// The app's parameter it has before, or `None` for its own.
    apps_before: Option<usize>,
    /// The app's parameter it has after, or `None` for its own.
    apps_after: Option<usize>,
    /// The first value of its own parameter after.
    first: f64,
    /// Set through the old handle before the patch.
    moved: Option<f64>,
    /// Set through the old handle while the patch runs.
    meanwhile: Option<f64>,
    /// The value of the patch.
    patched: Option<f64>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Refusal {
    Wire,
    Prepare,
}

/// A node that cannot be prepared.
struct Broken;

impl Node<TestSample> for Broken {
    fn prepare(
        &mut self,
        _: &mut PrepareContext<'_>,
    ) -> Result<(Declaration, Box<dyn Processor<TestSample>>), PrepareError> {
        Err(PrepareError::Failed("broken".into()))
    }
}

fn broken() -> TestPatch {
    const BROKEN: Key<NoControls, TestId> = Key::new(TestId::Other(8));
    node(BROKEN, (), |()| (Broken, NoControls))
}

fn check_case(seed: u64) -> Result<(), String> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    for _ in 0..8 {
        rng.below(2);
    }
    let count = 2 + rng.below(3) as usize;
    let app_count = 1 + rng.below(2) as usize;
    let apps: Vec<App> = (0..app_count)
        .map(|a| {
            let tie =
                [Tie::Free, Tie::Followed, Tie::Following, Tie::InBank][rng.below(4) as usize];
            let value = if rng.one_in(3) { 30.0 + a as f64 } else { 2.0 };
            app(tie, value)
        })
        .collect();
    let pick = |rng: &mut Rng| (!rng.one_in(2)).then(|| rng.below(app_count as u64) as usize);
    let specs: Vec<Spec> = (0..count)
        .map(|i| {
            let kind = [
                Kind::New,
                Kind::Rebuilt,
                Kind::Rebuilt,
                Kind::Rebuilt,
                Kind::Stays,
            ][rng.below(5) as usize];
            let apps_before = pick(&mut rng);
            let apps_after = match kind {
                Kind::Stays => apps_before,
                _ if rng.one_in(3) => apps_before,
                _ => pick(&mut rng),
            };
            let first = if rng.one_in(3) { 40.0 + i as f64 } else { 2.0 };
            let moved = (kind != Kind::New && rng.one_in(2)).then_some(100.0 + i as f64);
            let meanwhile = (kind != Kind::New && rng.one_in(6)).then_some(300.0 + i as f64);
            let patched = rng.one_in(3).then_some(200.0 + i as f64);
            Spec {
                kind,
                apps_before,
                apps_after,
                first,
                moved,
                meanwhile,
                patched,
            }
        })
        .collect();
    let context = || {
        let ties: Vec<_> = apps.iter().map(|a| a.tie).collect();
        format!("apps {ties:?} nodes {specs:?}")
    };
    let id = |i: usize| i as u32 + 1;

    let (session, mut offline) = session();
    let mut before_patch: Vec<TestPatch> = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        match (spec.kind, spec.apps_before) {
            (Kind::New, _) => {}
            (_, Some(a)) => before_patch.push(given(id(i), 'a', &apps[a].param)),
            (Kind::Stays, None) => before_patch.push(own(id(i), 'k', 2.0)),
            (Kind::Rebuilt, None) => before_patch.push(own(id(i), 'a', 2.0)),
        }
        if spec.kind != Kind::New {
            before_patch.push(wire(level(id(i)), Speakers));
        }
    }
    // The first value of each old node: what its parameter had when it was built.
    let old_first: Vec<f64> = specs
        .iter()
        .map(|spec| spec.apps_before.map_or(2.0, |a| get(&apps[a].param)))
        .collect();
    session
        .patch(before_patch)
        .map_err(|e| format!("first patch: {e:?}"))?;
    let old: Vec<Option<Param<Gain>>> = specs
        .iter()
        .enumerate()
        .map(|(i, spec)| (spec.kind != Kind::New).then(|| handle(&session, id(i))))
        .collect();
    let old_value = |i: usize| specs[i].apps_before.map_or(Value::Old(i), Value::App);
    // The value of each cell that ran, after what is turned before the patch.
    let mut running: BTreeMap<Value, f64> = BTreeMap::new();
    for i in (0..count).filter(|&i| specs[i].kind != Kind::New) {
        running.insert(old_value(i), old_first[i]);
    }
    for (i, spec) in specs.iter().enumerate() {
        if let (Some(knob), Some(value)) = (&old[i], spec.moved) {
            knob.store(Gain::new(value));
            running.insert(old_value(i), value);
        }
    }
    let app_now: Vec<f64> = apps.iter().map(|a| get(&a.param)).collect();
    // Turned while the patch runs.
    let mut turned: BTreeMap<Value, f64> = BTreeMap::new();
    let mut turns = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        if let (Some(knob), Some(value)) = (&old[i], spec.meanwhile) {
            turns.push((knob.clone(), value));
            turned.insert(old_value(i), value);
        }
    }

    let second = |refusal: Option<Refusal>| -> Vec<TestPatch> {
        let mut patch: Vec<TestPatch> = Vec::new();
        for (i, spec) in specs.iter().enumerate() {
            let settings = if spec.kind == Kind::Stays {
                if spec.apps_before.is_some() { 'a' } else { 'k' }
            } else {
                'b'
            };
            let first = if spec.kind == Kind::Stays {
                2.0
            } else {
                spec.first
            };
            match spec.apps_after {
                Some(a) => patch.push(given(id(i), settings, &apps[a].param)),
                None => patch.push(own(id(i), settings, first)),
            }
            patch.push(wire(level(id(i)), Speakers));
        }
        // Built last, so that every first value is read before a knob is turned.
        patch.push(turner(turns.clone()));
        patch.push(wire(level(9), Speakers));
        match refusal {
            Some(Refusal::Wire) => patch.push(wire(level(99), Speakers)),
            Some(Refusal::Prepare) => patch.push(broken()),
            None => {}
        }
        patch
    };
    let patch_values: Vec<(u32, f64)> = specs
        .iter()
        .enumerate()
        .filter_map(|(i, spec)| spec.patched.map(|value| (id(i), value)))
        .collect();

    // A refused patch leaves all as it was. The turner is a function of the app: what it turned
    // stays, so the refusal is drawn only without it.
    if turns.is_empty() {
        let snapshot = || -> Vec<u64> {
            let apps = apps.iter().flat_map(|a| [Some(&a.param), a.other.as_ref()]);
            let all = apps.flatten().chain(old.iter().flatten());
            all.map(|param| get(param).to_bits()).collect()
        };
        let before = snapshot();
        for refusal in [Refusal::Wire, Refusal::Prepare] {
            if session
                .patch((second(Some(refusal)), values(&patch_values)))
                .is_ok()
            {
                return Err(format!("{refusal:?} was not refused {}", context()));
            }
            if snapshot() != before {
                return Err(format!("{refusal:?} refusal moved a value {}", context()));
            }
            for (i, knob) in old.iter().enumerate() {
                let Some(knob) = knob else { continue };
                if !knob.to_cell().ptr_eq(&handle(&session, id(i)).to_cell()) {
                    return Err(format!(
                        "{refusal:?} refusal changed handle {} {}",
                        id(i),
                        context()
                    ));
                }
            }
        }
    }

    // The model.
    // The first value of each new parameter.
    let new_first = |i: usize| specs[i].apps_after.map_or(specs[i].first, |a| app_now[a]);
    let new_param = |i: usize| specs[i].apps_after.map_or(Value::New(i), Value::App);
    let is_shareable = |cell: Value| match cell {
        Value::App(a) => apps[a].tie == Tie::Free,
        _ => true,
    };
    // For each new parameter that is kept, the first id that keeps it.
    let mut source: BTreeMap<Value, usize> = BTreeMap::new();
    for (i, spec) in specs.iter().enumerate() {
        if spec.kind == Kind::Rebuilt
            && !running.contains_key(&new_param(i))
            && new_first(i).to_bits() == old_first[i].to_bits()
        {
            source.entry(new_param(i)).or_insert(i);
        }
    }
    // The cell that each node plays after the patch.
    let played: Vec<Value> = (0..count)
        .map(|i| {
            if specs[i].kind == Kind::Stays {
                return old_value(i);
            }
            let param = new_param(i);
            match source.get(&param) {
                Some(&from) if is_shareable(param) => old_value(from),
                _ => param,
            }
        })
        .collect();
    let value_of = |cell: Value| -> f64 {
        let patched = (0..count).find_map(|i| specs[i].patched.filter(|_| played[i] == cell));
        if let Some(&now) = running.get(&cell) {
            return turned.get(&cell).copied().or(patched).unwrap_or(now);
        }
        if let Some(&from) = source.get(&cell) {
            // A copy.
            let from = old_value(from);
            return turned
                .get(&from)
                .copied()
                .or(patched)
                .unwrap_or(running[&from]);
        }
        patched.unwrap_or_else(|| match cell {
            Value::App(a) => app_now[a],
            Value::New(i) => specs[i].first,
            Value::Old(_) => unreachable!("it ran"),
        })
    };
    let expected: Vec<f64> = played.iter().map(|&cell| value_of(cell)).collect();

    session
        .patch((second(None), values(&patch_values)))
        .map_err(|e| format!("second patch: {e:?} {}", context()))?;
    let got: Vec<f64> = (0..count).map(|i| get(&handle(&session, id(i)))).collect();
    if got != expected {
        return Err(format!(
            "values {got:?}, the model has {expected:?} {}",
            context()
        ));
    }
    let heard = f64::from(render_value(&mut offline));
    if heard != expected.iter().sum::<f64>() {
        return Err(format!(
            "heard {heard}, the model has {expected:?} {}",
            context()
        ));
    }
    // Which old handles set which node.
    for (i, knob) in old.iter().enumerate() {
        let Some(knob) = knob else { continue };
        let probe = 500.0 + i as f64;
        knob.store(Gain::new(probe));
        for (j, &cell) in played.iter().enumerate() {
            let sets = cell == old_value(i);
            if (get(&handle(&session, id(j))) == probe) != sets {
                return Err(format!(
                    "old handle {} should{} set node {} {}",
                    id(i),
                    if sets { "" } else { " not" },
                    id(j),
                    context()
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn drawn_patches_do_what_the_model_says() {
    let mut failures: Vec<String> = (1..=SEEDS)
        .filter_map(|seed| {
            check_case(seed)
                .err()
                .map(|error| format!("seed {seed}: {error}"))
        })
        .collect();
    println!("{} of {SEEDS} differ", failures.len());
    failures.sort_by_key(String::len);
    for failure in failures.iter().take(8) {
        println!("{failure}");
    }
    assert!(failures.is_empty());
}
