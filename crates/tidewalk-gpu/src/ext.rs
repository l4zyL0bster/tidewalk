//! What this crate offers an extension, in a build without one: nothing is added, and every
//! question is answered no.

use std::path::Path;

/// Whether an extension's answer is in use (see [`answer`]).
pub(crate) fn answers() -> bool {
    false
}

/// The answer for DLSS Frame Generation in place of the card's own, if something gives one
/// (`card` asks the card, only if that is wanted).
pub(crate) fn answer(_card: impl FnOnce() -> Result<(), Option<i32>>) -> Option<Result<(), Option<i32>>> {
    None
}

/// Before Streamline is initialised, with the folder its files are in.
pub(crate) fn before_init(_dir: &Path) {}

/// After the steps of Streamline's start, and before frame generation's options are set.
pub(crate) fn flush_log() {}

/// The start's notice lines for a running DLSS Frame Generation, if something words them
/// (`answered`: [`answers`]).
pub(crate) fn dlss_lines(_answered: bool, _adapter: &str) -> Option<Vec<&'static str>> {
    None
}

/// What the F1 menu says under a line of the extension's own.
pub(crate) fn about(_var: &str) -> Option<[&'static str; 3]> {
    None
}

/// The value the F1 menu shows for a line of the extension's own, from the one set (`None`:
/// not its line).
pub(crate) fn value(_var: &str, _set: &str) -> Option<String> {
    None
}

/// The extension's lines of the F1 menu, passed to the macro that makes the list: none.
macro_rules! menu_items {
    ($list:ident) => {
        $list! {}
    };
}
pub(crate) use menu_items;
