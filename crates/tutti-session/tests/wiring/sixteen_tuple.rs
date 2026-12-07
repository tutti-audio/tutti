//! A tuple of 16 targets, the most one holds, works for every verb over targets: each
//! element is written, read, dragged and watched at its own position. Every figure is the
//! value a write was given, read back.

use crate::filters::filters;
use tutti_buffers::ChannelLayout;
use tutti_nodes::SvfFilterNode;
use tutti_session::Target;
use tutti_session::{Change, IntoAssign, Key, ParamTarget, Session};
use tutti_units::{Hz, Q, SampleRate};

type Filter = Key<SvfFilterNode<f32>>;
type Sixteen<A, B> = (A, B, A, B, A, B, A, B, A, B, A, B, A, B, A, B);

fn session() -> Session {
    Session::builder()
        .outputs_floor(ChannelLayout::MONO)
        .outputs(ChannelLayout::MONO)
        .sample_rate(SampleRate::SR_48K)
        .build()
        .expect("builds")
}

/// The cutoff and Q of each of eight filters, in order.
fn targets(f: &[Filter; 8]) -> Sixteen<ParamTarget<Hz>, ParamTarget<Q>> {
    (
        f[0].cutoff(),
        f[0].q(),
        f[1].cutoff(),
        f[1].q(),
        f[2].cutoff(),
        f[2].q(),
        f[3].cutoff(),
        f[3].q(),
        f[4].cutoff(),
        f[4].q(),
        f[5].cutoff(),
        f[5].q(),
        f[6].cutoff(),
        f[6].q(),
        f[7].cutoff(),
        f[7].q(),
    )
}

/// The same targets written to the figures `v`.
fn assigns(f: &[Filter; 8], v: [f64; 16]) -> impl IntoAssign<&'static str> {
    (
        f[0].cutoff().to(Hz::new(v[0])),
        f[0].q().to(Q::new(v[1])),
        f[1].cutoff().to(Hz::new(v[2])),
        f[1].q().to(Q::new(v[3])),
        f[2].cutoff().to(Hz::new(v[4])),
        f[2].q().to(Q::new(v[5])),
        f[3].cutoff().to(Hz::new(v[6])),
        f[3].q().to(Q::new(v[7])),
        f[4].cutoff().to(Hz::new(v[8])),
        f[4].q().to(Q::new(v[9])),
        f[5].cutoff().to(Hz::new(v[10])),
        f[5].q().to(Q::new(v[11])),
        f[6].cutoff().to(Hz::new(v[12])),
        f[6].q().to(Q::new(v[13])),
        f[7].cutoff().to(Hz::new(v[14])),
        f[7].q().to(Q::new(v[15])),
    )
}

/// The figures `v` as values of the targets.
fn values(v: [f64; 16]) -> Sixteen<Hz, Q> {
    (
        Hz::new(v[0]),
        Q::new(v[1]),
        Hz::new(v[2]),
        Q::new(v[3]),
        Hz::new(v[4]),
        Q::new(v[5]),
        Hz::new(v[6]),
        Q::new(v[7]),
        Hz::new(v[8]),
        Q::new(v[9]),
        Hz::new(v[10]),
        Q::new(v[11]),
        Hz::new(v[12]),
        Q::new(v[13]),
        Hz::new(v[14]),
        Q::new(v[15]),
    )
}

/// The figures of a read.
fn read_figures(t: &Sixteen<Hz, Q>) -> [f64; 16] {
    [
        t.0.get(),
        t.1.get(),
        t.2.get(),
        t.3.get(),
        t.4.get(),
        t.5.get(),
        t.6.get(),
        t.7.get(),
        t.8.get(),
        t.9.get(),
        t.10.get(),
        t.11.get(),
        t.12.get(),
        t.13.get(),
        t.14.get(),
        t.15.get(),
    ]
}

/// The figures of a watcher's changes, `NAN` where a target did not change.
fn change_figures(
    c: &Sixteen<Option<Change<ParamTarget<Hz>>>, Option<Change<ParamTarget<Q>>>>,
) -> [f64; 16] {
    [
        c.0.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.1.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.2.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.3.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.4.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.5.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.6.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.7.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.8.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.9.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.10.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.11.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.12.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.13.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.14.as_ref().map_or(f64::NAN, |c| c.value.get()),
        c.15.as_ref().map_or(f64::NAN, |c| c.value.get()),
    ]
}

/// **A 16-tuple of targets sets, reads, drags and watches every element**: eight filters'
/// cutoff and Q, written by `set`, read back as a 16-tuple in order, dragged by a gesture
/// to other values and reported by a watcher, each at its own position.
#[test]
fn a_tuple_of_sixteen_targets_works_for_set_get_gesture_and_watch() {
    let mut s = session();
    let f = filters(&mut s, [1_000.0; 8]);
    let mut w = s.watch(targets(&f)).unwrap();

    let set: [f64; 16] = std::array::from_fn(|i| {
        if i % 2 == 0 {
            100.0 * i as f64 + 100.0
        } else {
            i as f64
        }
    });
    s.set(assigns(&f, set)).unwrap();
    assert_eq!(read_figures(&s.get(targets(&f)).unwrap()), set);
    assert_eq!(change_figures(&w.changes().unwrap()), set);

    let dragged: [f64; 16] = std::array::from_fn(|i| {
        if i % 2 == 0 {
            5_000.0 + i as f64
        } else {
            20.0 + i as f64
        }
    });
    let mut drag = s.gesture(targets(&f)).unwrap();
    drag.set(values(dragged)).unwrap();
    assert_eq!(read_figures(&s.get(targets(&f)).unwrap()), dragged);
    assert_eq!(change_figures(&w.changes().unwrap()), dragged);
}
