# Extension `tutti.ext.clap.gain-adjustment-metering`

Status: draft. Short name: `ext-clap-gain-adjustment-metering`.
Format: CLAP only (`clap.gain-adjustment-metering/0`; draft in CLAP 1.2.10, `ext/draft/`;
the version 0 marks it experimental). No other format reports a plugin's gain reduction:
none of the mapping tables of the chapters names one (VST3 parameters flagged as meters
are ordinary read-only parameters, `params` §8). Promoted to a neutral chapter if a second
format reports gain adjustment.

## 1. Model

```wit
// facet of a CLAP instance (`decibels` is the glossary unit):
resource gain-adjustment {
  read: func() -> decibels;     // the latest reading; 0 before the first and when idle
}
```

1. The facet exists for a CLAP instance whose plugin implements the extension; for any
   other format it is absent as `not-expressible`. `ext-clap-gain-adjustment-metering.model#1`
2. The value is a reading, never a level: the plugin's dynamic gain adjustment in dB, for
   all channels at once, before any make-up gain. Zero is no adjustment, or not
   processing; negative is reduction (a compressor, a limiter); positive is expansion.
   `ext-clap-gain-adjustment-metering.model#2`
3. The reading is the plugin's adjustment at the last sample of the most recently processed
   block; the host reads it once per block, after the plugin's `process` returns, on the
   thread holding the claim, and publishes the latest value. `ext-clap-gain-adjustment-metering.model#3`
4. The app reads from any thread without waiting; a read says nothing newer than the last
   block. `ext-clap-gain-adjustment-metering.model#4`
5. A value that is not finite is not published: the previous reading stands and
   `ext-clap-gain-adjustment-metering.invalid` counts it.
   `ext-clap-gain-adjustment-metering.model#5`
6. When an instance is skipped or not processing (`timing.skip#4`, `fund.lifecycle#5`) the
   reading is 0 and the plugin is not called. `ext-clap-gain-adjustment-metering.model#6`

## 2. Context

```
tags: [host -> plugin, audio & processing]
```

1. The call is made once per block, after `process` returns, on the thread holding the
   claim; it allocates nothing and takes no lock (`fund.rt#1`).
   `ext-clap-gain-adjustment-metering.ctx#1`
2. A plugin that does not implement the extension is never called.
   `ext-clap-gain-adjustment-metering.ctx#2`

## 3. Format obligations

1. The value is informational, for a host meter or a tooltip. (gain-adjustment-metering.h)
   `ext-clap-gain-adjustment-metering.header#1`
2. The value is in dB; one value serves all channels. (gain-adjustment-metering.h)
   `ext-clap-gain-adjustment-metering.header#2`
3. The value is the dynamic reduction or expansion before make-up gain.
   (gain-adjustment-metering.h) `ext-clap-gain-adjustment-metering.header#3`
4. The call is `[audio-thread]`. (gain-adjustment-metering.h)
   `ext-clap-gain-adjustment-metering.header#4`

### Ambiguous or silent

1. *When in the block.* The header says the value is that of the last sample "in the most
   recently processed block" and tags the call `[audio-thread]`, with no stage. The host
   reads after `process` returns and before the next call. (practice, not in the header)
   `ext-clap-gain-adjustment-metering.amb#1`
2. *Range.* No range is named. Any finite value is published; the app clamps for display.
   `ext-clap-gain-adjustment-metering.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the value crosses the process edge with the
   block's result. `ext-clap-gain-adjustment-metering.hosting#1`

## 5. Notices and counters

This extension raises no notice.

| id | counter | counts |
|---|---|---|
| `ext-clap-gain-adjustment-metering.counter#1` | `ext-clap-gain-adjustment-metering.invalid` | readings that were not finite |

## 6. Differences from the code today

- Absent. The extension is not queried and no reading exists. **Missing**.
