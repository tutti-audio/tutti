use super::*;
use tutti_units::{ArcRange, Hz, LineRange};

const AZ: UnitParam = UnitParam::Azimuth;
const EL: UnitParam = UnitParam::Elevation;

fn line(lo: f64, hi: f64) -> ParamRange {
    LineRange::new(Hz::new(lo), Hz::new(hi))
        .expect("ordered")
        .into()
}

fn arc(centre: f64, half: f64) -> ParamRange {
    ArcRange::new(Azimuth::new(centre), ArcDegrees::new(half))
        .expect("a finite arc")
        .into()
}

fn view(range: ParamRange, param: UnitParam) -> RangeView {
    RangeView::resolve(range, param).expect("the range fits the param")
}

/// An arc across ±180 contains 180 (and its neighbours either side) and
/// not 0, where a line of the same ends reads the other way.
#[test]
fn an_arc_across_180_contains_180_and_not_0() {
    let behind = view(arc(180.0, 20.0), AZ);
    for v in [180.0, -180.0, 165.0, -165.0, 160.0, -160.0] {
        assert!(behind.contains(v), "{v}");
    }
    for v in [0.0, 90.0, -90.0, 159.0, -159.0] {
        assert!(!behind.contains(v), "{v}");
    }
    let line = view(line(160.0, 200.0), EL);
    assert!(line.contains(180.0) && !line.contains(-180.0));
    assert_eq!(behind.span(), 40.0);
}

/// A circular range's span is its arc's length, the whole circle for an
/// unbounded or wide one; a line's is `hi - lo`.
#[test]
fn a_circular_ranges_span_is_its_arcs_length() {
    assert_eq!(view(ParamRange::UNBOUNDED, AZ).span(), 360.0);
    assert_eq!(view(line(-180.0, 180.0), AZ).span(), 360.0);
    assert_eq!(view(arc(0.0, 90.0), AZ).span(), 180.0);
    assert_eq!(view(arc(0.0, 400.0), AZ).span(), 360.0);
    assert_eq!(view(line(-90.0, 90.0), EL).span(), 180.0);
    assert!(view(ParamRange::UNBOUNDED, EL).span().is_infinite());
    assert!(RangeView::unbounded(UnitParam::Cutoff).span().is_infinite());
}

/// `constrain` wraps for a circle (190 is -170, not 180) and clamps for a
/// line; an arc holds to its nearer end.
#[test]
fn constrain_wraps_a_circle_and_clamps_a_line() {
    let r = line(-180.0, 180.0);
    assert_eq!(view(r, AZ).constrain(190.0), -170.0);
    assert_eq!(view(r, EL).constrain(190.0), 180.0);
    let arc = view(arc(90.0, 30.0), AZ);
    assert_eq!(arc.constrain(100.0), 100.0);
    assert_eq!(arc.constrain(170.0), 120.0);
    assert_eq!(arc.constrain(10.0), 60.0);
    assert_eq!(
        arc.constrain(-170.0),
        120.0,
        "the near end is the short way round"
    );
}

/// A list a node cannot declare is a named error, not a panic.
#[test]
fn an_undeclarable_list_is_a_named_error() {
    use UnitParam::*;
    let kinds = [
        Cutoff, Q, Drive, Wet, Threshold, Ratio, Attack, Release, Volume,
    ];
    assert_eq!(
        ParamPorts::try_new(&kinds).map(|p| p.len()),
        Ok(kinds.len())
    );
    let over = [Cutoff; MAX_PARAM_PORTS + 1];
    assert_eq!(
        ParamPorts::try_new(&over),
        Err(ParamPortsError::TooMany {
            count: MAX_PARAM_PORTS + 1
        })
    );
    assert_eq!(
        ParamPorts::try_new(&[Q, Cutoff, Q]),
        Err(ParamPortsError::Duplicate(Q.into()))
    );
}
