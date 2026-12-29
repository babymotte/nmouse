//! The worterbuch keys. There is one value per object, so that updates are atomic.

/// Everything the web UI may read.
pub const ALL: &str = "nmouse/#";
/// What is derived from the model, it doesn't survive a restart.
pub const STATE: &str = "nmouse/state";
pub const SETTINGS: &str = "nmouse/config/settings";
/// The remembered connections by receiver.
pub const ROUTES: &str = "nmouse/config/routes";
/// Changes of connections that are to be made later on.
pub const SWITCHES: &str = "nmouse/config/switches";
pub const PRESETS: &str = "nmouse/config/presets";
