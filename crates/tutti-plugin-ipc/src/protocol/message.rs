//! The control connection's messages, declared once.
//!
//! `messages!` turns one table of rows into every type a control message has on
//! the wire: a struct per request, a struct per reply, the [`ControlRequest`] and
//! [`ControlReply`] enums over them, and each request's [`Message`] impl. The
//! table is `envelope.rs`'s, and its row order is the wire's.

use super::ReqId;
use super::envelope::{ControlFrame, ControlReply, ControlRequest, Working};
use tutti_plugin_ipc_ffi::Blob;
use tutti_plugin_types::{MainThreadMarker, ServerError, StateError};
use tutti_units::{Normalized, ParamId};

/// What the server's loop does once a request is handled.
// One value per message, moved once to the transport loop; a `ControlReply`
// carries a block's inline MIDI list.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Reaction {
    /// Send this reply back to the host.
    Reply(ControlReply),
    /// Send the plugin's saved state back: a `StateReady` frame and the object
    /// holding these bytes, with the writes stated beside them.
    ///
    /// The state does not fit a frame, so it is answered as an object. The handler
    /// returns it rather than writing to the transport, so handling stays a pure
    /// function of the request, testable without a socket.
    State(SavedState),
    /// No reply; keep looping.
    None,
    /// The host asked for shutdown; leave the loop.
    Shutdown,
}

impl From<ControlReply> for Reaction {
    fn from(reply: ControlReply) -> Self {
        Self::Reply(reply)
    }
}

/// A tell is handled and nothing is sent.
impl From<()> for Reaction {
    fn from((): ()) -> Self {
        Self::None
    }
}

/// A handled save is its state, or the typed failure that answers in its place.
impl From<Result<SavedState, StateError>> for Reaction {
    fn from(handled: Result<SavedState, StateError>) -> Self {
        match handled {
            Ok(state) => state.into(),
            Err(error) => Self::Reply(ControlReply::StateRefused { error }),
        }
    }
}

/// A handled request is its reply, or the failure that answers in its place.
impl<R: Into<Reaction>> From<Result<R, ServerError>> for Reaction {
    fn from(handled: Result<R, ServerError>) -> Self {
        match handled {
            Ok(reply) => reply.into(),
            Err(error) => Self::Reply(ControlReply::Error { error }),
        }
    }
}

/// A plugin's saved state: what handling [`SaveState`](super::SaveState) returns
/// in place of its [`StateReady`](super::StateReady), whose object the transport
/// makes.
#[derive(Debug)]
pub struct SavedState {
    /// The state's bytes.
    pub bytes: Vec<u8>,
    /// The writes the plugin's control holds that no block has applied, read
    /// before the bytes.
    pub pending: Vec<(ParamId, Normalized)>,
}

impl SavedState {
    /// The answer to request `id`: a `StateReady` frame stating the writes
    /// pending, and the object that holds the bytes, which follows it on the
    /// stream. An object that cannot be made is answered as
    /// [`ServerError::StateNotShared`], with no object.
    #[must_use]
    pub fn into_reply(self, id: ReqId) -> (ControlFrame, Option<Blob>) {
        match Blob::create(&self.bytes) {
            Ok(object) => {
                let reply = ControlReply::StateReady {
                    len: self.bytes.len() as u64,
                    blob: object.wire(),
                    pending: self.pending,
                };
                (ControlFrame::Reply { id, reply }, Some(object))
            }
            Err(e) => {
                let error = ServerError::StateNotShared {
                    reason: e.to_string(),
                };
                let reply = ControlReply::Error { error };
                (ControlFrame::Reply { id, reply }, None)
            }
        }
    }
}

impl From<SavedState> for Reaction {
    fn from(state: SavedState) -> Self {
        Self::State(state)
    }
}

/// What handling [`Shutdown`](super::Shutdown) returns: the loop ends.
#[derive(Debug)]
pub struct Stop;

impl From<Stop> for Reaction {
    fn from(Stop: Stop) -> Self {
        Self::Shutdown
    }
}

/// A request the control connection carries, and what answers it.
///
/// Implemented by the macro for every row; nothing implements it by hand.
pub trait Message: Into<ControlRequest> {
    /// What the server answers with: the row's reply struct, or `()` for a request
    /// nothing answers.
    type Reply;
    /// What handling the request returns: the row's reply or the failure that
    /// answers in its place, `()` for a request nothing answers, or the row's
    /// own outcome where the table says (`=>`).
    type Handled: Into<Reaction>;
}

/// What a handler has of the loop that serves it: the main thread's proof, and
/// the sink for what a long handling has reached.
pub struct Handling<'a> {
    /// The main thread, which handling runs on.
    pub main: MainThreadMarker,
    interim: &'a mut dyn FnMut(Working),
}

impl std::fmt::Debug for Handling<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handling")
            .field("main", &self.main)
            .finish_non_exhaustive()
    }
}

impl<'a> Handling<'a> {
    /// Handling on `main`, with `interim` hearing what a handler reports.
    pub fn new(main: MainThreadMarker, interim: &'a mut dyn FnMut(Working)) -> Self {
        Self { main, interim }
    }

    /// Tells the host a long handling has reached `stage`
    /// ([`Working::Restoring`]), so what it waits for changes with it.
    pub fn interim(&mut self, stage: Working) {
        (self.interim)(stage);
    }
}

/// The server's handling of one request: it returns the row's
/// [`Handled`](Message::Handled), so a handler that answers with another row's
/// reply does not compile.
pub trait Handle<M: Message> {
    /// Handles `msg` in the loop `cx` describes.
    fn handle(&mut self, cx: &mut Handling<'_>, msg: M) -> M::Handled;
}

/// The server's handling of an [attached](super::AttachedRequest) request with the
/// object the transport read after its frame. It returns the row's
/// [`Handled`](Message::Handled), as [`Handle`] does.
///
/// An attached row has no [`Handle`], and [`serve`](super::serve) has no arm for it: the
/// transport reads the object that follows the frame off the stream, so the
/// request reaches a handler only here, with the object it announced.
pub trait HandleAttached<M: Message> {
    /// What follows the request's frame on the stream, as the transport read it.
    type Object;

    /// Handles `msg` with `object` on the main thread `main` proves.
    fn handle_attached(
        &mut self,
        main: MainThreadMarker,
        msg: M,
        object: Self::Object,
    ) -> M::Handled;
}

/// An answered request that is one frame out and one frame back: no object
/// follows it and none follows its reply. Every row but the attached ones and
/// [`ReturnsState`].
pub(crate) trait Alone: Answered {}

/// An answered request whose reply is followed by a state's object.
pub(crate) trait ReturnsState: Answered {}

/// A request the server answers: its [`Reply`](Message::Reply) is built from, and
/// only from, the [`ControlReply`] of its row, so a call
/// that asks it gets that reply or a refusal and never another kind.
pub trait Answered: Message<Reply: TryFrom<ControlReply, Error = ControlReply>> {}

/// A request nothing answers: only a tell can carry it.
pub trait Unanswered: Message<Reply = ()> {}

/// Declares the control messages: one row per request, in two classes, `plain`
/// rows then `attached` rows.
///
/// A row is the request's docs, its name, its fields in braces (none for a unit
/// request), then an optional `->` and the reply it is answered with, written the
/// same way, then `;`:
///
/// ```text
/// /// Read one parameter's current normalized value.
/// GetParameter { param_id: ParamId }
/// ->
/// /// One parameter's normalized value, or `None` if the plugin declined.
/// ParameterValue {
///     value: Option<Normalized>,
/// };
/// ```
///
/// A row with no `->` is a request nothing answers. A row may end in `=>` and
/// the type its handler returns in place of the reply (`Result<Reply,
/// ServerError>`, or `()` for a request nothing answers): `SaveState` returns
/// the state's bytes, whose object the transport makes, and `Shutdown` returns
/// [`Stop`].
///
/// A **plain** row is a variant of [`ControlRequest`] and is [`Alone`], or
/// [`ReturnsState`] where its name is preceded by `@state`. An **attached**
/// row is followed on the stream by an object the transport reads: it is a
/// variant of [`AttachedRequest`](super::AttachedRequest), which [`ControlRequest::Attached`] holds, so
/// no [`Handle`] covers it and [`serve`](super::serve) takes a request that cannot be one.
///
/// It declares, for every row, a `pub struct` for the request and one for the
/// reply (docs and field attributes carried through), a variant of the same
/// name and fields in the request enum and in [`ControlReply`] (which ends in
/// `Error`, the failure any request may be answered with), `From<Request> for
/// ControlRequest`, `From<Reply> for ControlReply`, `TryFrom<ControlReply>` for
/// the reply (the one place a reply's variant is matched), and [`Message`] for
/// the request, with [`Answered`] or [`Unanswered`] by whether it has a reply.
/// It also declares `serve`, the one match over the plain requests
/// (`ControlRequest<Infallible>`, which [`ControlRequest::plain`] makes): it
/// calls the [`Handle`] of the row and returns what that handled as a
/// [`Reaction`], and it compiles only for a handler of every plain row.
///
/// A request's wire tag is its row's place among the plain rows (the attached
/// request follows them all), and a reply's is its place among the rows that
/// have one, plain then attached: append a row to a class, never reorder them,
/// and bump [`PROTOCOL_VERSION`](super::PROTOCOL_VERSION).
macro_rules! messages {
    (@request $(#[$meta:meta])* $name:ident { $($(#[$fmeta:meta])* $field:ident : $fty:ty),* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $name {
            $($(#[$fmeta])* pub $field: $fty,)*
        }

        impl From<$name> for ControlRequest {
            fn from(m: $name) -> Self {
                Self::$name { $($field: m.$field),* }
            }
        }
    };
    (@request $(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
        pub struct $name;

        impl From<$name> for ControlRequest {
            fn from(_: $name) -> Self {
                Self::$name
            }
        }
    };
    (@attached_request $(#[$meta:meta])* $name:ident { $($(#[$fmeta:meta])* $field:ident : $fty:ty),* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $name {
            $($(#[$fmeta])* pub $field: $fty,)*
        }

        impl From<$name> for AttachedRequest {
            fn from(m: $name) -> Self {
                Self::$name { $($field: m.$field),* }
            }
        }

        impl From<$name> for ControlRequest {
            fn from(m: $name) -> Self {
                Self::Attached(m.into())
            }
        }
    };
    (@reply $(#[$meta:meta])* $name:ident { $($(#[$fmeta:meta])* $field:ident : $fty:ty),* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct $name {
            $($(#[$fmeta])* pub $field: $fty,)*
        }

        impl From<$name> for ControlReply {
            fn from(m: $name) -> Self {
                Self::$name { $($field: m.$field),* }
            }
        }

        impl From<$name> for Reaction {
            fn from(m: $name) -> Self {
                Self::Reply(m.into())
            }
        }

        impl TryFrom<ControlReply> for $name {
            type Error = ControlReply;

            fn try_from(reply: ControlReply) -> Result<Self, ControlReply> {
                match reply {
                    ControlReply::$name { $($field),* } => Ok(Self { $($field),* }),
                    other => Err(other),
                }
            }
        }
    };
    (@reply $(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, Serialize, Deserialize)]
        pub struct $name;

        impl From<$name> for ControlReply {
            fn from(_: $name) -> Self {
                Self::$name
            }
        }

        impl From<$name> for Reaction {
            fn from(m: $name) -> Self {
                Self::Reply(m.into())
            }
        }

        impl TryFrom<ControlReply> for $name {
            type Error = ControlReply;

            fn try_from(reply: ControlReply) -> Result<Self, ControlReply> {
                match reply {
                    ControlReply::$name => Ok(Self),
                    other => Err(other),
                }
            }
        }
    };
    (@impl $name:ident -> $reply:ident => $handled:ty) => {
        impl Message for $name {
            type Reply = $reply;
            type Handled = $handled;
        }

        impl Answered for $name {}
    };
    (@impl $name:ident -> $reply:ident) => {
        messages! { @impl $name -> $reply => Result<$reply, ServerError> }
    };
    (@impl $name:ident => $handled:ty) => {
        impl Message for $name {
            type Reply = ();
            type Handled = $handled;
        }

        impl Unanswered for $name {}
    };
    (@impl $name:ident) => {
        messages! { @impl $name => () }
    };
    (@kind $name:ident -> $reply:ident) => {
        impl Alone for $name {}
    };
    (@kind $name:ident -> $reply:ident state) => {
        impl ReturnsState for $name {}
    };
    (@kind $name:ident) => {};
    (
        plain {$(
            $(#[$meta:meta])*
            $(@$kind:ident)?
            $name:ident $({ $($(#[$fmeta:meta])* $field:ident : $fty:ty),* $(,)? })?
            $(->
                $(#[$rmeta:meta])*
                $reply:ident $({ $($(#[$rfmeta:meta])* $rfield:ident : $rfty:ty),* $(,)? })?
            )?
            $(=> $handled:ty)?
            ;
        )*}
        attached {$(
            $(#[$ameta:meta])*
            $aname:ident { $($(#[$afmeta:meta])* $afield:ident : $afty:ty),* $(,)? }
            ->
                $(#[$armeta:meta])*
                $areply:ident $({ $($(#[$arfmeta:meta])* $arfield:ident : $arfty:ty),* $(,)? })?
            ;
        )*}
    ) => {
        $(
            messages! { @request $(#[$meta])* $name $({ $($(#[$fmeta])* $field : $fty),* })? }
            $(messages! { @reply $(#[$rmeta])* $reply $({ $($(#[$rfmeta])* $rfield : $rfty),* })? })?
            messages! { @impl $name $(-> $reply)? $(=> $handled)? }
            messages! { @kind $name $(-> $reply)? $($kind)? }
        )*
        $(
            messages! { @attached_request $(#[$ameta])* $aname { $($(#[$afmeta])* $afield : $afty),* } }
            messages! { @reply $(#[$armeta])* $areply $({ $($(#[$arfmeta])* $arfield : $arfty),* })? }
            messages! { @impl $aname -> $areply }
        )*

        /// A request on the control connection: everything but a block.
        ///
        /// One variant per plain row of the message table, with the fields of
        /// the row's request struct, and [`Attached`](Self::Attached) last.
        /// Variant order is wire-significant; see the module docs.
        ///
        /// `A` is what an attached request is: [`AttachedRequest`] on the wire,
        /// and [`Infallible`] once the transport has taken those out
        /// ([`plain`](ControlRequest::plain)), so what the server handles has
        /// no such variant.
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub enum ControlRequest<A = AttachedRequest> {
            $(
                $(#[$meta])*
                $name $({ $($(#[$fmeta])* $field : $fty),* })?,
            )*
            /// A request an object follows on the stream.
            Attached(A),
        }

        /// A request an object follows on the stream: one variant per attached
        /// row, with the fields of the row's request struct. Variant order is
        /// wire-significant; see the module docs.
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub enum AttachedRequest {
            $(
                $(#[$ameta])*
                $aname { $($(#[$afmeta])* $afield : $afty),* },
            )*
        }

        /// What the server answers a [`ControlRequest`] with.
        ///
        /// One variant per row that has a reply, plain rows then attached ones,
        /// with the fields of the row's reply struct, and [`Error`](Self::Error)
        /// last. Variant order is wire-significant; see the module docs.
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub enum ControlReply {
            $($(
                $(#[$rmeta])*
                $reply $({ $($(#[$rfmeta])* $rfield : $rfty),* })?,
            )?)*
            $(
                $(#[$armeta])*
                $areply $({ $($(#[$arfmeta])* $arfield : $arfty),* })?,
            )*
            /// The subprocess failed at something it was asked to do, in place of
            /// the answer a request awaits.
            Error {
                /// What failed.
                error: ServerError,
            },
            /// The plugin could not save its state: its own typed failure, in
            /// place of the [`StateReady`] a save awaits.
            StateRefused {
                /// Why.
                error: StateError,
            },
        }

        impl ControlRequest {
            /// How many requests there are, [`Attached`](Self::Attached) and
            /// the attached rows each counted.
            pub const VARIANTS: usize =
                [$(stringify!($name),)* $(stringify!($aname)),*].len();

            /// The request as the server handles it, or the attached request
            /// whose object the transport has yet to read.
            ///
            /// # Errors
            ///
            /// The request is attached.
            pub fn plain(self) -> Result<ControlRequest<Infallible>, AttachedRequest> {
                match self {
                    $(
                        Self::$name $({ $($field),* })? => {
                            Ok(ControlRequest::$name $({ $($field),* })?)
                        }
                    )*
                    Self::Attached(attached) => Err(attached),
                }
            }
        }

        /// Handles `request` with the handler of its row and returns what the
        /// server's loop does next.
        pub fn serve<H>(
            handler: &mut H,
            cx: &mut Handling<'_>,
            request: ControlRequest<Infallible>,
        ) -> Reaction
        where
            H: $(Handle<$name> +)*
        {
            match request {
                $(
                    ControlRequest::$name $({ $($field),* })? => {
                        <H as Handle<$name>>::handle(handler, cx, $name $({ $($field),* })?)
                        .into()
                    }
                )*
            }
        }

        impl ControlReply {
            /// How many replies there are, the failure included.
            pub const VARIANTS: usize = 1
                $($(+ { let _ = stringify!($reply); 1 })?)*
                $(+ { let _ = stringify!($areply); 1 })*;
        }
    };
}
