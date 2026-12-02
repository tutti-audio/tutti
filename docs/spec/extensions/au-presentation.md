# Extension `tutti.ext.au.presentation`

Status: draft. Short name: `ext-au-presentation`. AU only: `kAudioUnitProperty_NickName`
(54) and `kAudioUnitProperty_IconLocation` (39). Grouped: both are how an instance
presents itself in the host's UI (a name the host gives, an icon the unit gives), and
neither reaches rendering.

Why no other format has them, against `load` §6 and `services` §5: the description holds
name, vendor and categories (`load.describe`), which are the plugin's and read before any
instance; the instance name the host gives is not in any row. `services.track#1` (track
info) is the nearest: AU's `ContextName`, which describes the context a unit sits in, is
there **Missing**; `NickName` is different, a name for one instance that the host can read
back to tell instances of one plugin apart. Promoted to `load` or `services` if a second
format gains a host-given instance name or a plugin-given icon.

## 1. Model

```wit
resource au-presentation {                 // the facet
  nick-name: func() -> reading<option<string>>;
  set-nick-name: func(name: option<string>) -> result<_, presentation-error>;
  icon-location: func() -> future<result<option<string>, presentation-error>>;
}
variant presentation-error {
  refused(presentation-refused), unreached(unreached), declined,
}
enum presentation-refused { lost }
```

1. The facet is offered for an AU instance whose unit answers the properties, certainty
   `unknown`; for any other format it is absent as `not-expressible`.
   `ext-au-presentation.model#1`
2. `nick-name` is the app's name for this instance. It is a level with wanted and applied;
   `none` means no name set, the header's NULL. The source is the app; the host invents no
   name. `ext-au-presentation.model#2`
3. The host does not keep names unique: uniqueness, where an app needs it, is the app's.
   (practice, not in the header) `ext-au-presentation.model#3`
4. `icon-location` is the URL the unit gives for an icon file, as text. The host does not
   open it and does not check that it names a file; the app reads files (`fund.state#3`).
   `none` means the unit gives none. `ext-au-presentation.model#4`

## 2. Operations

```
set-nick-name  [app -> host, control]
nick-name      [app -> host, any]                // answers from the host's record
icon-location  [app -> host, control]            // asks the unit, an answer
```

control:
1. Record the name as wanted; write the property on `main`; publish applied when the write
   returns. A unit that declines is given up with `fund.level-declined`.
   `ext-au-presentation.op#1`
2. A wanted name is replayed after a reload and after a restart. A state load does not
   change it, and a saved state does not carry it: the name is the app's, not the plugin's.
   (practice, not in the header) `ext-au-presentation.op#2`
3. `icon-location` asks the unit each time; a `future` filled when the read returns, at the
   next main pump in process (`fund.wait#3`). Releasing it changes nothing.
   `ext-au-presentation.op#3`

## 3. Format obligations

Each statement binds the host's mapping of AU only.

1. The host sets a name to tell apart units of one type, subtype and manufacturer, and
   keeps the names unique if uniqueness is needed; a get returns NULL when none is set.
   (AudioUnitProperties.h) `ext-au-presentation.au#1`
2. Retired: the ownership of a CF value read from a unit is stated per property, and the
   header names none for these two (`amb#4`); the parameter names are the parameter
   declaration's. `ext-au-presentation.au#2`
3. The icon URL names a file the host may use "when presenting UI for this audio unit".
   (AudioUnitProperties.h) `ext-au-presentation.au#3`

### Format text is ambiguous or silent

1. *Who keeps names unique:* the header puts it on "the host's responsibility if
   uniqueness is required". The host of this spec leaves it to the app (`model#3`).
   (practice, not in the header) `ext-au-presentation.amb#1`
2. *Stage:* the header names none for either property. The host allows both once the
   instance is loaded. (practice, not in the header) `ext-au-presentation.amb#2`
3. *Scheme of the icon URL:* the header says "a URL" and gives no scheme; the host returns
   it as the unit gave it. `ext-au-presentation.amb#3`
4. *Ownership of a CF value read:* the header says nothing of the reference a read of
   `NickName` or `IconLocation` returns. The host takes it as a retained reference and
   releases it after copying the text. Where a header does state ownership (a parameter's
   `cfNameString` and `unitName` are released only when `kAudioUnitParameterFlag_CFNameRelease`
   is set; `ElementName`, `ParameterIDName`, `PresentPreset` and `ParameterStringFromValue`
   are released by the caller), that statement is the rule for that property.
   (practice, not in the header, for the two properties here) `ext-au-presentation.amb#4`

## 4. Hosting

1. The properties are read and written in the process where the unit lives; out of process
   the wanted name crosses as a level and the icon URL as an answer. Replay is the same in
   both hostings. `ext-au-presentation.hosting#1`

## 5. Notices and counters

No notice and no counter of its own; a write the unit declines is `fund.level-declined`.

## 6. Differences from the code today

- Both properties are bound in tutti-au-ffi and read or written by tutti-au-host
  (`set_nick_name`, `nick_name`, `icon_location`; 52 of 52 units round-trip the name, 36
  of 52 give an icon in its corpus). Nothing above tutti-au-host calls them: bound but
  unused. The facet is **Missing**, and so is the replay.
