//! The contract against AU, from the shared plugin's Audio Unit shell. It lists
//! `hostings = [InProcess]` alone: the shared AU registers in process only (an
//! in-process registration is visible to this process only, and a served run
//! would need a system install or a registration in the server's production
//! code), so `AuLoaded`'s `OutOfProcess` impl is the one marker `cargo xtask
//! check-hosting` exempts (its `UNLISTED_MARKERS`). The refused-pull count's wire is
//! covered by `tutti-plugin-server`'s `render.rs` test
//! `a_real_aus_refused_pull_crosses_the_wire_in_each_blocks_refusals`, which
//! serves the shared AU through the server's load and render path.
#![cfg(target_os = "macos")]

tutti_plugin_contract::contract!(
    tutti_plugin_contract::Au,
    gaps = 4,
    hostings = [InProcess],
    only = [
        an_output_flag_is_never_trusted_over_the_buffer,
        a_pull_past_the_hosts_answers_is_one_refused_pull_per_block
    ]
);

mod ramped {
    use tutti_au_host::render_notify::{ParamEvent, ScheduleAddress};
    use tutti_buffers::FloatWidth;
    use tutti_plugin_contract::spec::{Mode, Param};
    use tutti_plugin_contract::{
        Active, Au, BLOCK, Format, Kind, RATE, Render, prepare, set_mode, transcript,
    };
    use tutti_plugin_types::Wraps;

    fn level_unit() -> Active<<Au as Format>::L> {
        let mut loaded = Au::load();
        set_mode::<Au, _>(&mut loaded, Mode::Level);
        Active::activate(loaded, prepare(RATE, BLOCK, FloatWidth::F32))
            .unwrap_or_else(|(_, why)| panic!("activation refused: {why:?}"))
    }

    fn ramp(a: &Active<<Au as Format>::L>, offset: i32, duration: u32, from: f32, to: f32) {
        a.controller()
            .schedule_parameters(
                Param::Level.id().get(),
                ScheduleAddress::GLOBAL,
                &[ParamEvent::Ramped {
                    start_buffer_offset: offset,
                    duration_frames: duration,
                    start_value: from,
                    end_value: to,
                }],
            )
            .expect("the unit takes a ramped event");
    }

    /// A ramped event reaches the unit as sent, and the level moves linearly from
    /// the start value over the duration and holds the end value: `AUComponent.h`,
    /// `AudioUnitParameterEvent`, `kParameterEvent_Ramped`.
    #[test]
    fn a_ramped_event_moves_the_level_linearly_over_its_duration() {
        let mut a = level_unit();
        ramp(&a, 8, 16, 0.25, 0.75);
        let out = a.silent(BLOCK);
        for (i, &v) in out[0].iter().enumerate() {
            let want = match i {
                0..8 => 0.5,
                8..24 => 0.25 + 0.5 * (i - 8) as f32 / 16.0,
                _ => 0.75,
            };
            assert_eq!(v, want, "frame {i}");
        }
        let t = transcript::<Au, _>(a.controller_mut().plugin_mut());
        let ramps: Vec<_> = t.of(Kind::Ramp).collect();
        assert_eq!(ramps.len(), 1, "one ramp arrived");
        let r = ramps[0].ramp.expect("a ramp carries its span");
        assert_eq!(
            (
                ramps[0].offset,
                ramps[0].id,
                ramps[0].value,
                r.duration,
                r.end
            ),
            (8, Param::Level.id().get(), 0.25, 16, 0.75)
        );
        assert_eq!(t.of(Kind::Param).count(), 0, "a ramp is not a point");
        assert_eq!(t.level, 0.75, "the level the ramp ends on");
    }

    /// A ramp that outlasts its block goes on in the next one, from where the
    /// first left it.
    #[test]
    fn a_ramp_continues_into_the_next_block() {
        let mut a = level_unit();
        ramp(&a, 56, 16, 0.0, 1.0);
        let first = a.silent(BLOCK);
        for (i, &v) in first[0].iter().enumerate() {
            let want = if i < 56 { 0.5 } else { (i - 56) as f32 / 16.0 };
            assert_eq!(v, want, "first block, frame {i}");
        }
        let second = a.silent(BLOCK);
        for (i, &v) in second[0].iter().enumerate() {
            let want = if i < 8 { (8 + i) as f32 / 16.0 } else { 1.0 };
            assert_eq!(v, want, "second block, frame {i}");
        }
    }
}

/// What only the AU has: its unit pulls its input through a render callback the
/// host answers per pull.
///
/// A pull on a bus past the unit's input elements is answered with flagged
/// silence; the bus-1 case below pins that (the shared unit has one input
/// element). Each element of a unit that has several is staged and answered from
/// its own channels (`tutti-au-host`'s `render/au_input_elements.rs`).
mod pulls {
    use tutti_au_host::AuLoaded;
    use tutti_buffers::FloatWidth;
    use tutti_fixtures::{main_thread, pumped_work, tempo};
    use tutti_node_contract::Direct;
    use tutti_plugin_contract::spec;
    use tutti_plugin_contract::{
        Active, Au, BLOCK, Format, Pulled, RATE, Render, au_bundle, prepare, set_pulls, transcript,
    };
    use tutti_plugin_host::load_client_restoring;
    use tutti_plugin_types::{PluginRef, ProcessContext, Wraps};
    use tutti_units::{Losses, SampleRate};

    /// An activation whose state selected the input pull behaviour `pulls`
    /// (`spec::PULLS_*`) before it was activated, rendering the tag mode.
    fn active_pulling(pulls: u32) -> Active<<Au as Format>::L> {
        let mut loaded = Au::load();
        set_pulls::<Au, _>(&mut loaded, pulls);
        Active::activate(loaded, prepare(RATE, BLOCK, FloatWidth::F32))
            .unwrap_or_else(|(_, why)| panic!("activation refused: {why:?}"))
    }

    fn ramp(base: f32) -> Vec<f32> {
        (0..BLOCK).map(|i| base + i as f32 * 0.001).collect()
    }

    /// One block of the tag mode: every frame of the output is the input plus the
    /// channel's tag, whatever the pulls were.
    fn assert_block_is_input_plus_tag(a: &mut Active<<Au as Format>::L>) {
        let ins = [ramp(0.25), ramp(0.5)];
        let out = a.render(&ins, BLOCK, &ProcessContext::new());
        for c in 0..2 {
            for i in 0..BLOCK {
                assert_eq!(out[c][i], ins[c][i] + spec::tag(c), "ch{c} frame {i}");
            }
        }
    }

    /// The unit pulls its input in two pieces, the second at the sample time the
    /// first ends: the host answers each for the frames and time the unit names,
    /// and the whole block reaches the unit. The pulls are the plugin's own record.
    ///
    /// Spec: tutti.process.au#1, tutti.process.au#2
    #[test]
    fn a_block_pulled_in_two_pieces_reaches_the_unit_whole() {
        let mut a = active_pulling(spec::PULLS_TWO_PIECES);
        for _ in 0..2 {
            assert_block_is_input_plus_tag(&mut a);
            let pulls = transcript::<Au, _>(a.controller_mut().plugin_mut()).pulls;
            let half = (BLOCK / 2) as u32;
            let shape: Vec<_> = pulls.iter().map(|p| (p.bus, p.frame, p.frames)).collect();
            assert_eq!(shape, [(0, 0, half), (0, half, half)]);
            for Pulled { flags, nonzero, .. } in pulls {
                assert_eq!(
                    flags & spec::OUTPUT_IS_SILENCE,
                    0,
                    "staged input is no silence"
                );
                assert_eq!(
                    nonzero,
                    2 * half,
                    "every frame of the piece, on both channels"
                );
            }
        }
    }

    /// A pull for an input bus the host staged nothing for is answered with
    /// silence flagged as silence, and the staged bus is answered as before.
    ///
    /// Spec: tutti.process.au#3
    #[test]
    fn a_pull_for_a_bus_with_no_input_is_flagged_silence() {
        let mut a = active_pulling(spec::PULLS_AND_SECOND_BUS);
        assert_block_is_input_plus_tag(&mut a);
        let pulls = transcript::<Au, _>(a.controller_mut().plugin_mut()).pulls;
        let [staged, other] = pulls[..] else {
            panic!("two pulls were made, not {}", pulls.len());
        };
        assert_eq!(
            (staged.bus, staged.frame, staged.frames),
            (0, 0, BLOCK as u32)
        );
        assert_eq!(staged.flags & spec::OUTPUT_IS_SILENCE, 0);
        assert_eq!((other.bus, other.frame, other.frames), (1, 0, BLOCK as u32));
        assert_eq!(
            other.flags & spec::OUTPUT_IS_SILENCE,
            spec::OUTPUT_IS_SILENCE,
            "the answer is flagged silent"
        );
        assert_eq!(other.nonzero, 0, "and is zeros");
    }

    /// The refused pull the unit's block reports reaches the node's own loss
    /// count, block by block and cumulative: the unit pulls nine more times than
    /// the host keeps answers for, so one pull is refused in each block, and the
    /// node's `block_losses` reads one after the first and two after the second.
    ///
    /// Spec: tutti.process.au#2
    #[test]
    fn a_refused_pull_reaches_the_nodes_block_losses_each_block() {
        let mut restore = |l: &mut AuLoaded| {
            set_pulls::<Au, _>(l, spec::PULLS_PAST_SLOTS);
            Ok(())
        };
        let (client, _handle, restored) = load_client_restoring::<AuLoaded, f32>(
            main_thread(),
            &pumped_work(),
            &PluginRef::new(
                au_bundle(),
                tutti_shared_plugin::AU_ID
                    .parse()
                    .expect("the shared AU's id is an AU id"),
            ),
            SampleRate::SR_48K,
            Some(&mut restore),
        )
        .unwrap_or_else(|_| panic!("the shared AU loads as a node"));
        assert_eq!(restored, Some(Ok(())), "the pull state reached the unit");
        let controls = client.controls();
        let mut unit = Direct::new(client.bind(tempo()), SampleRate::SR_48K, BLOCK);
        for (block, want) in [(1, 1), (2, 2)] {
            unit.block();
            assert_eq!(
                controls.block_losses().input_pulls_refused,
                Losses::refused(want),
                "after block {block}"
            );
        }
    }
}
