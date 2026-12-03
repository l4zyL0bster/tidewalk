//! What the rest of the workspace asks of this crate's extension point: each does nothing.

/// Called once the title's image is mapped, before any of it runs.
///
/// # Safety
/// The image stays mapped and nothing of it has run yet.
pub unsafe fn prepare(_base: usize, _info: &tidewalk_pe::ImageInfo, _data_dir: &std::path::Path) {}

/// Called for each streaming read the title queues, with its size in bytes.
pub fn stream_read(_bytes: u64) {}
