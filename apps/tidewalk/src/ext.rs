//! What this program asks of an extension: each does nothing.

use std::collections::BTreeMap;
use std::path::Path;

/// `play`, before the layer makes its device or loads Streamline.
pub(crate) fn before_device() {}

/// `run --execute`, at the same point.
pub(crate) fn before_device_from_run() {}

/// `TIDEWALK_...` variables an extension keeps through the clearing of the others (`play`).
pub(crate) fn kept() -> &'static [&'static str] {
    &[]
}

/// The extension's part of the settings `play` starts with.
pub(crate) fn settle(_s: &mut BTreeMap<String, String>, _menu: &[(String, String)], _menu_file: &Path, _no_mods_beside: bool) {}
