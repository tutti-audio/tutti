# Units

Every number in tutti says what it measures. In this chapter we build two
tones a perfect fifth apart, one in each ear, and meet the units that keep a
pitch from being mistaken for a volume along the way.

## A number needs a name

A pitch of 220 and a volume of 220 are the same number and two very
different things. So we give the number its name when we write it: a pitch is
a [`Hz`](../api/tutti/struct.Hz.html), a length of time is
[`Seconds`](../api/tutti/struct.Seconds.html), a loudness in decibels (also
known as *dB*) is a [`Db`](../api/tutti/struct.Db.html).

```rust,ignore
fn pitches() -> (Hz, Hz) {
    let left = Hz::new(220.0);
```

A number becomes a unit with `new` and leaves it with `get`. Nothing converts
quietly in between, so a `Hz` where a `Seconds` belongs is a compile error
instead of a surprise in your headphones. Don't worry if that feels strict:
the compiler is on your side here.

## The operators that mean something

Units add up the way the things they measure do. Two `Hz` add to a `Hz`, and
a `Hz` times a plain number is a `Hz`, so doubling a pitch is `pitch * 2.0`.
Two `Db` add too: 6 dB plus 6 dB is 12 dB. But `Db * 2.0` does not exist,
because it would not double anything you can hear: it would square the
amplitude. When we want a loudness as a multiplier, we say so by name:

```rust,ignore
fn level() -> Amplitude {
    Db::new(-12.0).to_amplitude()
}
```

An [`Amplitude`](../api/tutti/struct.Amplitude.html) of 1.0 is full scale,
and 12 dB below it is about a quarter.

<details><summary>🎧 Why decibels?</summary>

Our ears hear loudness in ratios, not in differences. Each 6 dB is roughly a
doubling of amplitude, so decibels turn "double it, then double it again"
into simple sums.

</details>

## Crossing from one family to another

A musical interval is easiest to say in cents (a hundredth of a semitone),
but an oscillator wants a frequency. Going from one to the other has a name,
and we use it:

```rust,ignore
// A fifth is 700 cents, and cents become a pitch ratio by name.
let right = left * Cents::new(700.0).to_pitch_ratio();
```

A pitch ratio (also known as a *frequency ratio*) is a plain number: the
right tone is 220 Hz times about 1.498. Time crosses the same way. How many
frames are two seconds? That depends on how finely time is sliced, and a
span of time rounds to a whole number of frames in one of several ways, so
the rounding is in the name:

```rust,ignore
fn frames(rate: SampleRate) -> Samples {
    length().to_samples_floor(rate)
}
```

`to_samples_floor` counts the whole frames that fit. The
[`SampleRate`](../api/tutti/struct.SampleRate.html) (also known as the
*sampling frequency*) is the slicing: 48 000 a second here.

## Some units refuse a value

A sample rate of zero is not a slow sample rate, it is a mistake. So some
units check their number. `new` gives back an `Option`, and `None` means the
value is out of range. It never quietly clamps to the nearest allowed one,
so a typo cannot hide.

```rust,ignore
assert!(Bipolar::new(1.5).is_none());
assert!(SampleRate::new(0.0).is_none());
```

[`Bipolar`](../api/tutti/struct.Bipolar.html) lives between -1 and 1, and
`SampleRate` and [`Bpm`](../api/tutti/struct.Bpm.html) must be positive and
finite. `Pan`, `Mix` and `Feedback` (found under `tutti::types`) check their
ranges the same way. Our program asks for its rate through that `Option`, and
stops with a message when the answer is `None`:

```rust,ignore
fn rate() -> Result<SampleRate, &'static str> {
    SampleRate::new(48_000.0).ok_or("a sample rate is positive and finite")
}
```

<details><summary>🦀 Why `Option` and not a panic?</summary>

A value often comes from a file or a slider, where an out-of-range number is
a fact of life and not a bug. `Option` makes the caller decide, and the
compiler reminds them.

</details>

## Hearing it

Put together, with a few lines to choose where the file goes, the program is:

```rust,ignore
{{#include ../../testing/tutti-book/examples/units.rs:imports}}

{{#include ../../testing/tutti-book/examples/units.rs:units}}

{{#include ../../testing/tutti-book/examples/units.rs:checked}}

{{#include ../../testing/tutti-book/examples/units.rs:session}}

{{#include ../../testing/tutti-book/examples/units.rs:main}}
```

Run it with `cargo run -- .` and `units.flac` appears. Here is ours:

<audio controls src="sounds/units.flac"></audio>

You should hear a clean fifth, the right ear a little higher. 🎉

## Try this

- Change `Cents::new(700.0)` to `Cents::new(400.0)`, and the fifth becomes a
  major third, a sweeter, more settled pair.
- Change `Db::new(-12.0)` to `Db::new(-6.0)` and each tone has about twice the
  amplitude.
- Change `SampleRate::new(48_000.0)` to `SampleRate::new(0.0)`, and the program
  stops with its message instead of rendering.

Next, the graph shows how the oscillators we declared here become
nodes you can wire together.
