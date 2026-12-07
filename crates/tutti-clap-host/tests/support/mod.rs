//! Shared fixtures for this crate's integration suites.
//!
//! Each test binary compiles this tree separately, and no single binary uses
//! every item in it, so the unused-code lint is silenced here rather than
//! per-item: an item is "dead" only from the vantage of one binary, and
//! annotating for that would push noise into code that is live elsewhere.

#![allow(dead_code)]

pub(crate) use tutti_fixtures::main_thread;

pub(crate) mod active;
pub(crate) mod logs;
pub(crate) mod probe;
pub(crate) mod raw;

/// The MIDI events an output list holds, as the processor drains them.
pub(crate) fn midi_events(
    list: &mut tutti_clap_host::OutputEventList,
) -> Vec<tutti_plugin_types::WireMidi> {
    let mut out = tutti_plugin_types::RtMidiEvents::new();
    list.fill_midi_events(&mut tutti_midi_protocol::Midi2Translator::new(), &mut out);
    out.iter().copied().collect()
}

/// The parameter changes an output list holds, grouped by parameter.
pub(crate) fn param_changes(
    list: &tutti_clap_host::OutputEventList,
) -> tutti_plugin_types::ParameterChanges {
    let mut out = tutti_plugin_types::ParameterChanges::reserved(16, 64);
    assert_eq!(list.fill_param_changes(&mut out), 0, "nothing was lost");
    out
}

/// The note expressions an output list holds, as the processor drains them.
pub(crate) fn note_expressions(
    list: &tutti_clap_host::OutputEventList,
) -> Vec<tutti_clap_host::ClapNoteExpression> {
    let mut out = tutti_clap_host::RtNoteExpressions::new();
    list.fill_note_expressions(&mut out);
    out.iter().copied().collect()
}

/// The probe's parameter enumeration hole, from `at` until the drop, which
/// clears it. It holds the plugin image open: a hole set before the host loads
/// the plugin would otherwise die with the image it was set in.
pub(crate) struct ParamHole(libloading::Library);

impl ParamHole {
    pub(crate) fn at(index: u32) -> Self {
        // SAFETY: the probe is this repo's own plugin; loading it runs only its
        // static initializers, which touch nothing the test holds.
        let lib = unsafe { libloading::Library::new(tutti_fixtures::clap_probe()) }
            .expect("open reference plugin");
        Self::set(&lib, index);
        ParamHole(lib)
    }

    /// Sets the hole in the image `lib` holds; `HOLE_NONE` clears it.
    pub(crate) fn set(lib: &libloading::Library, index: u32) {
        // SAFETY: the probe exports `tutti_test_plugin_set_param_hole` as
        // `extern "C" fn(u32)`, and `lib` keeps the image loaded while `f` lives.
        let f: libloading::Symbol<unsafe extern "C" fn(u32)> =
            unsafe { lib.get(b"tutti_test_plugin_set_param_hole\0") }
                .expect("param hole symbol present");
        // SAFETY: the function stores `index` in a probe global and has no other
        // precondition.
        unsafe { f(index) }
    }
}

impl Drop for ParamHole {
    fn drop(&mut self) {
        Self::set(&self.0, tutti_clap_test_plugin::HOLE_NONE);
    }
}
