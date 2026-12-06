# Extension `tutti.ext.vst3.data-exchange`

Status: draft. Short name:
`ext-vst3-data-exchange`. Format: VST3 (`IDataExchangeHandler`, `IDataExchangeReceiver`;
ivstdataexchange.h, released 3.7.9). No other format has a queue from the audio thread to the
plugin's own controller: CLAP and AU plugins are one object and share memory themselves
(`services` §5). Promoted if a second format with two halves gains one. The app sees none of
the traffic: this extension states what the host owes the plugin.

## 1. Model

```wit
record queue-config { block-size: u32, blocks: u32, alignment: u32, context: u32 }
// no app-visible operation: the facet reads the open queues
// on a VST3 instance: vst3-data-exchange: func() -> result<data-exchange, absent>
resource data-exchange { queues: func() -> list<queue-config>; }
```

1. A queue carries blocks of bytes from the audio processor to the edit controller, for
   visualisation and the like, without allocating or waiting on `audio`. A block is locked,
   filled and freed by the processor, and delivered to the controller's receiver.
   (ivstdataexchange.h) `ext-vst3-data-exchange.model#1`
2. The queue's memory, `block-size` times `blocks` bytes at `alignment` (the platform's
   default for 0), is allocated when the queue opens, on `main`, and is the host's.
   `ext-vst3-data-exchange.model#2`
3. The facet exists for every VST3 instance whose host offers the handler; for another
   format it is absent as `not-expressible`. `queues` is a reading, for the app's display.
   `ext-vst3-data-exchange.model#3`
4. The host offers the handler to a plugin through `isPlugInterfaceSupported` and through the
   host context passed at `initialize`, only once this extension is implemented
   (`services.vst3#1`). `ext-vst3-data-exchange.model#4`

## 2. Operations

```
tags: [plugin -> host, main & loaded]              // openQueue, closeQueue
      [plugin -> host, audio & processing]         // lockBlock, freeBlock
      [host -> plugin, main]                       // queueOpened, queueClosed
      [host -> plugin, main]                       // onDataExchangeBlocksReceived, by default
      [host -> plugin, control]                    // the same, when the receiver asks for a background thread
```
1. `openQueue` is allowed on `main` while the component is initialised and connected and not
   active; it allocates the queue, writes its id and notifies the controller by
   `queueOpened` on `main`. A size past the host's limit (`fund.error#11`), or a call in
   another stage or on another thread, is refused with the format's failure result, counted
   in `ext-vst3-data-exchange.refused`, and opens nothing. (ivstdataexchange.h)
   `ext-vst3-data-exchange.op#1`
2. `closeQueue` is allowed on the same terms, after the component is deactivated and before
   it is disconnected; it frees the queue and makes every locked block invalid, then calls
   `queueClosed` on `main`. (ivstdataexchange.h) `ext-vst3-data-exchange.op#2`
3. `lockBlock` is allowed only inside `process`; it answers a free block, or `kOutOfMemory`
   when every block is locked, counted in `ext-vst3-data-exchange.full`. It neither
   allocates, locks nor waits (`fund.rt#1`). (ivstdataexchange.h)
   `ext-vst3-data-exchange.op#3`
4. `freeBlock(queue, block, send)` is allowed only inside `process`; with `send` true the
   block goes to the controller's receiver, otherwise it is discarded. The block becomes
   available again after the receiver's call returns. (ivstdataexchange.h)
   `ext-vst3-data-exchange.op#4`
5. A call from another context is not run (`fund.context#9`), answers the format's failure
   result and is counted in `fund.off-context-calls`. `ext-vst3-data-exchange.op#5`
6. Every block sent is delivered before the instance's deactivation completes: the host
   delivers what the processor sent before it hands the processor back (`fund.lifecycle#18`).
   (ivstdataexchange.h) `ext-vst3-data-exchange.op#6`
7. The receiver's `queueOpened` may ask for dispatch on a background thread (the output
   `dispatchOnBackgroundThread`, false by default). When it asks, the host dispatches the
   received blocks on a dedicated thread of its executor, started for the queue and ended
   at `closeQueue`. When it does not ask, the host dispatches them on `main`, from the
   pump (`services.pump#1`), and `onBackgroundThread` is false (ivstdataexchange.h: "defaults
   to false in which case the blocks are dispatched on the main thread").
   `ext-vst3-data-exchange.op#7`
8. `onDataExchangeBlocksReceived` is given the blocks in the order locked (practice, not in
   the header); their data is valid only inside the call, and the blocks become available
   to the queue afterwards (ivstdataexchange.h). A block the receiver is slow to take keeps
   its place and is not lost: the queue fills and `lockBlock` answers `kOutOfMemory`.
   `ext-vst3-data-exchange.op#8`

## 3. Format obligations

1. The processor opens its queue before activation, best in `setupProcessing`, and closes
   it after deactivation and before disconnection. (ivstdataexchange.h)
   `ext-vst3-data-exchange.vst3#1`
2. The plugin copes with a full queue: it may use a hidden parameter to tell the controller.
   (ivstdataexchange.h) `ext-vst3-data-exchange.vst3#2`

*Ambiguous or silent.*
1. The failure result of a refused call: the header names `kResultTrue` and `kOutOfMemory`
   only. A refused `openQueue` answers `kOutOfMemory` for a size past the limit and
   `kInvalidArgument` for a stage or thread. (practice, not in the header)
   `ext-vst3-data-exchange.amb#1`
2. What happens to blocks sent when the instance is lost: the header is silent. They are
   dropped, counted in `ext-vst3-data-exchange.undelivered`.
   `ext-vst3-data-exchange.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the queue lives in the server, between its
   render thread and its main thread, and nothing but `queues` crosses.
   `ext-vst3-data-exchange.hosting#1`

## 5. Counters and notices

This extension raises no notice.

| id | counter | counts |
|---|---|---|
| `ext-vst3-data-exchange.counter#1` | `ext-vst3-data-exchange.refused` | `openQueue` and `closeQueue` calls refused (`op#1`) |
| `ext-vst3-data-exchange.counter#2` | `ext-vst3-data-exchange.full` | `lockBlock` calls that found every block locked (`op#3`) |
| `ext-vst3-data-exchange.counter#3` | `ext-vst3-data-exchange.undelivered` | blocks dropped because the instance was lost (`amb#2`) |

## 6. Differences from the code today

- Absent: the handler is not implemented and `isPlugInterfaceSupported` answers no for it
  (`vst3#1` of `services`); a plugin that wants it runs without. A test in the format crate
  fails if the host ever says yes without installing it.
- No `IDataExchangeReceiver` call is made.
