# Extension `tutti.ext.clap.mini-curve-display`

Status: draft. Short name: `ext-clap-mini-curve-display`.
Format: CLAP only (`clap.mini-curve-display/3`; draft in CLAP 1.2.10, `ext/draft/`). No
other format lets the host draw a plugin's small curve without opening its editor: the
editor chapter's mapping names none. Promoted to the Editor chapter if a second format
gives the host a curve to draw.

## 1. Model

```wit
enum curve-kind { unspecified, gain-response, phase-response, transfer-curve,
                  gain-reduction, time-series }
record curve-hints { x-min: f64, x-max: f64, y-min: f64, y-max: f64 }
record mini-curve {
  kind: curve-kind,
  values: list<u16>,          // left to right; 0 and 65535 are not painted;
                              // 1 is the bottom, 65534 the top
  x-axis: string, y-axis: string,
}
// facet of a CLAP instance:
resource mini-curve-display {
  curve-count: func() -> u32;
  observe: func(on: bool, points: u32);          // a level; points: width per curve
  render: func() -> future<result<list<mini-curve>, curve-error>>;
  set-hints: func(kind: curve-kind, hints: option<curve-hints>) -> result<_, curve-error>;
                                                 // the app's source
  dynamic: func() -> bool;                       // the plugin's last word
  changed: func() -> future<_>;                  // content or an axis name changed
}
```

`curve-error` is a variant over the classes of `fund.error#4`-`#7` (refused: not observed,
an x-min other than 0 for `gain-reduction` or `time-series`, lost; unreached; declined;
failed: more curves than room).

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-mini-curve-display.model#1`
2. The curves are the plugin's, read when the app renders; they are a reading and never a
   level. The host stacks them in order: the first is painted first and each later one
   over the earlier. `ext-clap-mini-curve-display.model#2`
3. The meaning of the axes is the kind's: gain response, y in dB and x in Hz on a
   logarithmic scale; phase response, y in radians and x in Hz on a logarithmic scale;
   transfer curve, x and y in dB; gain reduction, x seconds from 0 to the window and y in
   dB; time series, x seconds from 0 to the window and y the plugin's own; unspecified, no
   unit. `ext-clap-mini-curve-display.model#3`
4. `observe` is the app's level: while it is off the plugin is never asked to render. The
   observed state starts off; turning it on invalidates the content and the axis names, so
   no `changed` is owed. `ext-clap-mini-curve-display.model#4`
5. `points` is the number of values the app wants for each curve, the width of its drawing
   in points, within a host limit fixed at load; the plugin fills at most that many.
   `ext-clap-mini-curve-display.model#5`
6. `set-hints` is the app's answer to `get_hints`: the ranges of the kind it draws. A kind
   it gave none for is answered false. For `gain-reduction` and `time-series` the x axis
   starts at 0 (mini-curve-display.h: "x_min is always 0"): hints for either kind with
   another x-min are refused by name at the call. `ext-clap-mini-curve-display.model#6`
7. A curve is static or dynamic, as the plugin last said (static at first, the plugin
   states it again). Static: the plugin signals each change with `changed`. Dynamic: the
   content is always changing and the app renders again at its own rate.
   `ext-clap-mini-curve-display.model#7`

8. The number of values of a curve is the app's drawing width, per display (`points` of
   `observe`, `model#5`); the host fixes no one width for every instance. The app owns the
   display. (mini-curve-display.h: the host's pre-allocated buffers; the header does not say
   how their size is chosen) `ext-clap-mini-curve-display.model#8`

## 2. Operations

```
tags: [app -> host, main]               (render, set-hints)
      [host -> plugin, main]            (get_curve_count, render, set_observed,
                                         get_axis_name)
      [plugin -> host, main]            (set_dynamic, changed)
      [plugin -> host, main]            (get_hints; answered from the app's record)
```

1. `render` calls the plugin on `main`; out of process it is an answer filled when the
   server returns (`fund.wait#1`). It is refused by name when `observe` is off.
   `ext-clap-mini-curve-display.op#1`
2. A curve count greater than the room the host gave is *failed*; the plugin's count of
   rendered curves is the number of curves answered, never more than the room.
   `ext-clap-mini-curve-display.op#2`
3. `get_hints` is answered at the call from the app's record, without waiting for the app.
   `ext-clap-mini-curve-display.op#3`
4. A `changed` for a curve while it is not observed, or for its content while it is
   dynamic, is not carried; a call made off `main` is counted in
   `fund.off-context-calls`. `ext-clap-mini-curve-display.op#4`
5. Notices follow the plugin's `changed`: `ext-clap-mini-curve-display.content-changed`
   and `ext-clap-mini-curve-display.axis-changed`, each a coalesced level.
   `ext-clap-mini-curve-display.op#5`

## 3. Format obligations

1. The host stacks the curves from the first to the last and paints each over the
   previous one. (mini-curve-display.h) `ext-clap-mini-curve-display.header#1`
2. The value 0 and 65535 are not painted; 1 is the bottom of the curve and 65534 the top.
   (mini-curve-display.h) `ext-clap-mini-curve-display.header#2`
3. `render` is not called while the curve is not observed. (mini-curve-display.h)
   `ext-clap-mini-curve-display.header#3`
4. The host provides the buffers; `render` fills each curve's pre-allocated values buffer
   up to the count it was given and returns the number of curves rendered.
   (mini-curve-display.h) `ext-clap-mini-curve-display.header#4`
5. The axis names are read with a capacity; a name that does not fit is a failed read
   (false). (mini-curve-display.h) `ext-clap-mini-curve-display.header#5`
6. A `changed` for the content is allowed only while the curve is observed and static; one
   for the axis names only while it is observed. (mini-curve-display.h)
   `ext-clap-mini-curve-display.header#6`
7. The curve is initially static; the plugin states its mode explicitly. (mini-curve-display.h)
   `ext-clap-mini-curve-display.header#7`
8. For a dynamic curve the host is expected to render periodically. (mini-curve-display.h)
   `ext-clap-mini-curve-display.header#8`
9. The host passes non-null `x_name` and `y_name` buffers to `get_axis_name`
   (mini-curve-display.h: "x_name and y_name must not to be null").
   `ext-clap-mini-curve-display.header#9`

### Ambiguous or silent

1. *Axis-name capacity.* The header gives no size. The host gives the room of the string
   limit it keeps for names and treats a false answer as an empty name.
   (practice, not in the header) `ext-clap-mini-curve-display.amb#1`
2. *`get_curve_count` stage.* The header gives no thread or stage. The host calls it on
   `main`, as the header tags `render`, at any stage of a live instance.
   (practice, not in the header)
   `ext-clap-mini-curve-display.amb#2`
3. *Dynamic and hints.* The header does not say whether hints change a dynamic curve; the
   app may set new hints at any time and the next render uses them.
   `ext-clap-mini-curve-display.amb#3`

## 4. Hosting

1. The same in both hostings; out of process a render is one request and one answer.
   `ext-clap-mini-curve-display.hosting#1`

## 5. Notices and counters

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-clap-mini-curve-display.notice#1` | `ext-clap-mini-curve-display.content-changed` | the plugin changed a static curve (observed only) | coalesced level |
| `ext-clap-mini-curve-display.notice#2` | `ext-clap-mini-curve-display.axis-changed` | an axis name changed (observed only) | coalesced level |

This extension has no counter.

## 6. Differences from the code today

- Absent. The extension is not queried and the host's interface is not offered.
  **Missing**.
