//! What this crate offers an extension, in a build without one (the input hook is not an extension's:
//! `modules::gameinput::mousehook`, installed by `crate::start`).

/// Called once the title's image is mapped and bound, before a title thread runs.
///
/// # Safety
/// `base` is the mapped image.
pub unsafe fn start(_base: usize) {}
