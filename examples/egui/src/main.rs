//! A metronome with an egui window: play and stop, tempo, volume, and a cursor that is on the beat
//! when the click is heard.
//!
//! `cargo run` in this folder runs it. It makes sound.

use eframe::egui::{self, Align2, FontId, Rect, Sense, Slider, Stroke, Ui, Vec2};
use tutti::nodes::metronome::{Metronome, MetronomeControls};
use tutti::session::OutputState;
use tutti::timeline::tutti_tempo::TempoMap;
use tutti::timeline::{At, PlayState, StopMode};
use tutti::units::{Beat, Bpm, Db};
use tutti::{Key, Session, Speakers, Uncompared, node, wire};

const CLICK: Key<MetronomeControls> = Key::new(1);
const BEATS_PER_BAR: f64 = 4.0;

struct App {
    /// It plays until it is dropped, with the window.
    session: Session,
    tempo: f64,
}

impl App {
    fn new(session: Session) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let source = Uncompared(session.transport().source());
        session.patch((
            node(CLICK, source, |source| Metronome::new(source.0.clone())),
            wire(CLICK, Speakers),
        ))?;
        Ok(Self {
            session,
            tempo: 120.0,
        })
    }

    fn show(&mut self, ui: &mut Ui) -> Result<(), Box<dyn std::error::Error>> {
        let transport = self.session.transport();
        let position = transport.position();
        let is_playing = position.state == PlayState::Playing;

        ui.horizontal(|ui| {
            if ui
                .button(if is_playing { "Stop" } else { "Play" })
                .clicked()
            {
                // The result says when the command is heard, which nothing here waits for.
                if is_playing {
                    transport.stop(StopMode::Pause, At::NextBlock)?;
                } else {
                    transport.play(At::NextBlock)?;
                }
            }
            if ui.button("To the start").clicked() {
                transport.seek(Beat::ZERO, At::NextBlock)?;
            }
            Ok::<_, tutti::timeline::CommandError>(())
        })
        .inner?;

        let tempo = Slider::new(&mut self.tempo, 40.0..=240.0).text("beats per minute");
        if ui.add(tempo).changed()
            && let Some(tempo) = Bpm::new(self.tempo)
        {
            transport.set_tempo(TempoMap::constant(tempo), At::NextBlock)?;
        }

        // A parameter is read and written directly, and the node follows without a click.
        let controls = self.session.controls(CLICK)?;
        let level = &controls.now().level;
        let mut decibels = level.load().get();
        if ui
            .add(Slider::new(&mut decibels, -60.0..=0.0).text("dB"))
            .changed()
        {
            level.store(Db::new(decibels));
        }

        show_bar(ui, position.beat);
        ui.label(match self.session.output_state() {
            OutputState::Running { device, .. } => format!("Plays on {}.", device.name),
            // It goes on by itself when there is a device.
            OutputState::Lost { error, .. } => format!("No sound: {error}."),
            _ => "Looking for a sound card.".to_owned(),
        });
        // The position goes on without an event, so it is read again for the next frame.
        ui.ctx().request_repaint();
        Ok(())
    }
}

/// The beats of a bar, and a line that moves over them.
fn show_bar(ui: &mut Ui, beat: Beat) {
    let size = Vec2::new(ui.available_width(), 80.0);
    let (area, _) = ui.allocate_exact_size(size, Sense::hover());
    let beat_width = area.width() / BEATS_PER_BAR as f32;
    let beat_in_bar = beat.get().rem_euclid(BEATS_PER_BAR) as f32;
    let painter = ui.painter_at(area);
    let visuals = ui.visuals();
    for index in 0..BEATS_PER_BAR as usize {
        let left = area.left() + index as f32 * beat_width;
        let cell = Rect::from_min_size(egui::pos2(left, area.top()), Vec2::new(beat_width, size.y));
        let is_current = beat_in_bar as usize == index;
        let fill = if is_current {
            visuals.selection.bg_fill
        } else {
            visuals.extreme_bg_color
        };
        painter.rect_filled(cell.shrink(2.0), 4.0, fill);
        let font = FontId::proportional(24.0);
        let number = (index + 1).to_string();
        painter.text(
            cell.center(),
            Align2::CENTER_CENTER,
            number,
            font,
            visuals.text_color(),
        );
    }
    let cursor = area.left() + beat_in_bar * beat_width;
    let stroke = Stroke::new(2.0, visuals.warn_fg_color);
    painter.vline(cursor, area.y_range(), stroke);
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            if let Err(error) = self.show(ui) {
                ui.label(error.to_string());
            }
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions::default();
    eframe::run_native(
        "Metronome",
        options,
        Box::new(|_| {
            let session = Session::start()?;
            Ok(Box::new(App::new(session)?))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tutti::graph::Samples;

    /// Draws the window without a screen, and plays without a sound card.
    #[test]
    fn it_draws_the_beat_that_is_heard() {
        let (session, mut offline) = Session::builder().offline().unwrap();
        let mut app = App::new(session).unwrap();
        app.session.transport().play(At::NextBlock).unwrap();
        // Two beats and a half, at 120 beats per minute.
        offline.render(Samples::new(60_000), |_| {});
        let context = egui::Context::default();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(400.0, 300.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut output = context.run_ui(input, |ui| app.show(ui).unwrap());
        // `egui` insists that the fonts for the screen are used or thrown away.
        output.textures_delta.clear();
        let lines = output.shapes.iter().filter_map(|shape| match shape.shape {
            egui::Shape::LineSegment { points, .. } => Some(points),
            _ => None,
        });
        let cursors: Vec<_> = lines.filter(|[from, to]| from.x == to.x).collect();
        let [[cursor, _]] = cursors[..] else {
            panic!("{cursors:?}")
        };
        let place = (cursor.x - screen.left()) / screen.width();
        assert!((place - 2.5 / 4.0).abs() < 0.03, "{place}");
    }
}
