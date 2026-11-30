use core::fmt;

/// Why a game operation didn't happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// There is no player yet (loading screen, menus).
    NotInGame,
    /// The entity behind a handle no longer exists.
    EntityGone,
    /// The game has no model with this hash.
    UnknownModel,
    /// The model exists but is the wrong kind (e.g. a ped model given to `spawn_vehicle`).
    WrongModelKind,
    /// The model isn't streamed in yet. Returned from an action, this asks VIper to run the action
    /// again shortly, until the model is in or `viper.model_wait_ms` has passed.
    ModelStreaming,
    /// The model still wasn't streamed in after `viper.model_wait_ms`.
    ModelNotLoaded,
    /// The game has no weapon with this name.
    UnknownWeapon,
    /// The ped has no inventory.
    NoInventory,
    /// Nothing matched (e.g. no vehicle nearby).
    NotFound,
    /// A value was out of range (non-finite position, negative distance, ...).
    InvalidArgument(&'static str),
    /// The game declined (pool full, inventory refused the item, ...).
    Refused(&'static str),
    /// This feature's game addresses aren't known for this build yet.
    Unsupported(&'static str),
    /// A file couldn't be read or written (what, e.g. "can't write the store").
    Io(&'static str),
    /// Another mod (by [`Game::call_export`](crate::Game::call_export)) is not there, not running,
    /// or has no such export.
    NoSuchExport,
    /// The other mod is busy (running on another thread right now, or calling back into the
    /// caller); try again on a later call.
    Busy,
    /// An export or command returned an error (its text is in its mod's log, or the message).
    Failed(&'static str),
    /// Not ready yet (a movie that hasn't run its first frame); try again on a later call.
    NotReady,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotInGame => f.write_str("not in game (no player yet)"),
            Error::EntityGone => f.write_str("the entity no longer exists"),
            Error::UnknownModel => f.write_str("the game has no such model"),
            Error::WrongModelKind => f.write_str("wrong kind of model"),
            Error::ModelStreaming => f.write_str("the model is still streaming in"),
            Error::ModelNotLoaded => f.write_str("the model did not stream in in time"),
            Error::UnknownWeapon => f.write_str("the game has no such weapon"),
            Error::NoInventory => f.write_str("the ped has no inventory"),
            Error::NotFound => f.write_str("nothing found"),
            Error::InvalidArgument(what) => write!(f, "invalid argument: {what}"),
            Error::Refused(what) => write!(f, "the game refused: {what}"),
            Error::Unsupported(what) => write!(f, "not supported in this build yet: {what}"),
            Error::Io(what) => write!(f, "file error: {what}"),
            Error::NoSuchExport => f.write_str("no such mod or export (or the mod isn't running)"),
            Error::Busy => f.write_str("the other mod is busy; try again"),
            Error::NotReady => f.write_str("not ready yet"),
            Error::Failed(what) => write!(f, "failed: {what}"),
        }
    }
}

/// `Result` with VIper's [`Error`].
pub type Result<T, E = Error> = core::result::Result<T, E>;
