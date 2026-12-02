# Extension `tutti.ext.vst3.xml-representation`

Status: draft. Short name: `ext-vst3-xml-representation`. Format: VST3
(`IXmlRepresentationController`, `RepresentationInfo`; ivstrepresentation.h). CLAP's
`remote-controls` (`tutti.ext.clap.remote-controls`) is the same purpose in a different
shape (pages of eight parameters the plugin names); VST3's is an XML layout of pages,
cells and layers for a named remote, which carries more (control kinds, display titles of
several lengths, links between pages). The two do not share a model. Promoted only if the
app asks for a neutral remote layout.

## 1. Model

```wit
record representation-info {          // each text at most 63 characters
  vendor: string, name: string, version: string, host: option<string>,
}
// on a VST3 instance whose controller answers IXmlRepresentationController:
//   vst3-xml-representation: func() -> result<xml-representation, absent>
resource xml-representation {
  read: func(info: representation-info) -> future<result<list<u8>, ask-error>>;
}
```

1. The facet is offered when the controller answers the interface (authoritative
   `queryInterface`, learned at load); otherwise absent as `declined`; other formats
   `not-expressible`. `ext-vst3-xml-representation.model#1`
2. A representation is an XML text, UTF-8, that follows the VST Remote 1.1 document type
   definition: pages of cells, cells of layers, each layer bound to a parameter id with a
   type (knob, switch, display, LED, fader, link to another page and others). The host
   hands the bytes to the app and does not read them. (ivstrepresentation.h)
   `ext-vst3-xml-representation.model#2`
3. `read` names the representation wanted by its vendor, name, version and, if it is meant
   for a host, the host's name; the plugin writes the one that matches, or none.
   Predefined names are "Generic", "Generic 4, 8, 12 and 24 Cells", "Generic N Cells" and
   "Quick Controls 8 Cells". (ivstrepresentation.h) `ext-vst3-xml-representation.model#3`
4. The parameter ids in the text are the plugin's own (`fund.identity#3`); a change of
   declaration (`params.rescanned` with `info`) makes a read text stale.
   `ext-vst3-xml-representation.model#4`

## 2. Operations

```
tags: [app -> host, main]
```
1. `read` is a pure answer filled later (`fund.wait#1`): the host calls
   `getXmlRepresentationStream` on `main` while the instance is initialised, with a stream it
   provides for the plugin to write; releasing the answer changes nothing.
   (ivstrepresentation.h) `ext-vst3-xml-representation.op#1`
2. The host's stream grows as the plugin writes up to the host's limit (`fund.error#11`);
   a write past it fails, the answer is *failed* and nothing is returned.
   `ext-vst3-xml-representation.op#2`
3. A plugin that writes nothing, or answers `kResultFalse`, answers *declined*: the
   representation does not exist. `ext-vst3-xml-representation.op#3`

## 3. Format obligations

1. The representation info is passed in as input (`/*in*/`) and the stream is in and out.
   (ivstrepresentation.h) `ext-vst3-xml-representation.vst3#1`

*Ambiguous or silent.*
1. The XML's encoding: the header's example declares UTF-8. The host returns the bytes as
   written. `ext-vst3-xml-representation.amb#1`
2. The text a longer `RepresentationInfo` field would be cut to: each field is 64 bytes with
   the terminator. A longer text is refused at the call by name. (practice, not in the
   header) `ext-vst3-xml-representation.amb#2`

## 4. Hosting

1. The same in both hostings; out of process the stream lives in the server and the bytes
   cross in the answer. `ext-vst3-xml-representation.hosting#1`

## 5. Counters and notices

This extension raises no notice and has no counter.

## 6. Differences from the code today

- Bound, unused above the format host: the format crate calls
  `getXmlRepresentationStream`, the format host exposes `xml_representation(vendor, name,
  version, host)` returning the XML text or none, and the conformance suite reads it. No app
  surface and no answer form: the answer is an optional string through `from_utf8_lossy`,
  which joins declined, failed and empty. The identifying strings are cut to 63 bytes where
  `amb#2` refuses; the stream is bounded by `MAX_STREAM_BYTES` (= `MAX_STATE_BYTES`).
