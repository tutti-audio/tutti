use super::*;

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
