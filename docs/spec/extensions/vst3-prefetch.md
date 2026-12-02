# Extension `tutti.ext.vst3.prefetch`

Status: draft. Short name:
`ext-vst3-prefetch`. Format: VST3 (`ProcessModes::kPrefetch`, `IPrefetchableSupport`,
`kPrefetchableSupportChanged`; ivstaudioprocessor.h, ivstprefetchablesupport.h,
ivsteditcontroller.h). The neutral render mode is two-valued, realtime or offline
(`fund.rt#8`); no other format has a third pace. VST2 has a process level Prefetch (3), but
`timing` §6 lists it as its own **Missing** row, so a neutral prefetch is already two formats
in waiting: promoted to `timing` as a render pace when VST2's row is placed.

## 1. Model

```wit
enum prefetch-support { never, yet, not-yet }   // kIsNeverPrefetchable, kIsYetPrefetchable,
                                                // kIsNotYetPrefetchable
enum pace { realtime, prefetch }                // what a realtime-mode block is told
// on a VST3 instance: vst3-prefetch: func() -> result<prefetch, absent>
resource prefetch { support: func() -> prefetch-support; }
```

1. A prefetch pass is a pass whose blocks are called at a variable rate (jitter, slower or
   faster than realtime) and which the plugin processes at the quality of realtime and never
   slows to realtime (a disk-streaming plugin must not). (ivstaudioprocessor.h)
   `ext-vst3-prefetch.model#1`
2. `pace` is a fact of a block, told with the block, beside the render mode: it exists only
   in a realtime render; an offline render is `kOffline` and has no pace.
   `ext-vst3-prefetch.model#2`
3. `support` is a reading the plugin gives: `never` (no instance ever supports prefetch),
   `yet` (supports it now), `not-yet` (does not now). It is read at load and after every
   activation, and read again when the plugin raises `kPrefetchableSupportChanged`.
   (ivstprefetchablesupport.h) `ext-vst3-prefetch.model#3`
4. A plugin that answers no `IPrefetchableSupport` leaves the decision to the host
   (ivstprefetchablesupport.h); the host's decision is `amb#1`. `ext-vst3-prefetch.model#4`
5. The facet is absent as `declined` for a plugin without the interface, and as
   `not-expressible` for every other format; the pace is the host's gating
   (`fund.capability#17`), told or not, whatever the facet says. `ext-vst3-prefetch.model#5`

## 2. Operations and delivery

```
tags: [host -> plugin, audio & processing]      // the block's pace
      [app -> host, main & loaded]              // support()
```
1. The host puts `kPrefetch` in a block's process mode only when the render asks for a
   prefetch pass and the plugin's support is not `never` or `not-yet`; otherwise the block is
   `kRealtime`. `ext-vst3-prefetch.deliver#1`
2. A switch between `realtime` and `prefetch` is made block to block with no restart
   (`timing.vst3#1`). The setup's process mode stays `kRealtime`, and the plugin reads the
   block's. `ext-vst3-prefetch.deliver#2`
3. A switch to or from an offline render needs the setup call and is a restart
   (`timing.vst3#2`); `pace` has no meaning across it. `ext-vst3-prefetch.deliver#3`
4. On `kPrefetchableSupportChanged` the host deactivates the instance, reads the support and
   reactivates (`life.vst3#5`) and raises the notice `ext-vst3-prefetch.support-changed`;
   while the support is not `yet` no block is `prefetch`. `ext-vst3-prefetch.deliver#4`
5. The render declares a pass a prefetch pass, per block: a render attribute set where the
   render runs ahead of the clock. The app sets no level on the instance for it; the render
   mode follows the render. `ext-vst3-prefetch.deliver#5`

## 3. Format obligations

1. The header advises that a sampler-based plugin not be processed in prefetch.
   (ivstaudioprocessor.h) `ext-vst3-prefetch.vst3#1`

*Ambiguous or silent.*
1. What a plugin that answers no `IPrefetchableSupport` gets: the header says the host
   decides. The host gives it `realtime` always, and prefetch only in a pass the render declares
   a prefetch pass (`deliver#5`). (practice, not in the header) `ext-vst3-prefetch.amb#1`
2. How the host knows a plugin is "sampler based": the header gives no flag. The host does
   not guess; the plugin's `support` and the render's declaration decide. (practice, not in the header)
   `ext-vst3-prefetch.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the pace crosses with the block
   and `support` crosses as a reading. `ext-vst3-prefetch.hosting#1`

## 5. Counters and notices

| id | notice | raised when | coalesced or ordered |
|---|---|---|---|
| `ext-vst3-prefetch.notice#1` | `ext-vst3-prefetch.support-changed` | the plugin's support moved, after the host's restart (`deliver#4`); carries the new `support` | coalesced level |

This extension has no counter.

## 6. Differences from the code today

- Bound, unused above the format host: `Vst3Processor::set_prefetch` switches realtime and
  prefetch per block and refuses on an instance activated offline;
  `Vst3Loaded::prefetchable_support` reads the interface; `kPrefetchableSupportChanged`
  raises a restart (a plugin-server test covers it).
- Nothing in the graph, the session or the IPC calls `set_prefetch`; `support` is not
  readable by the app, and no block is ever `prefetch`.
