//! Changes to the title's code from a file outside the repository (`TIDEWALK_TITLE_PATCH_FILE=<file>`;
//! off without it), made in memory before any of the title's code runs. The title's files are not
//! touched.
//!
//! A line each: the place's offset in the image, the bytes expected there, the bytes to write
//! (hexadecimal; the two runs of bytes without spaces and of one length). `#` starts a comment.
//! A line that cannot be read, a place outside the image and a place whose bytes are not the
//! expected ones (another build of the title) are refused with a warning, and the run goes on with
//! the other lines.

/// One line of the file.
#[derive(Debug, PartialEq, Eq)]
pub struct Patch {
    pub offset: usize,
    pub old: Vec<u8>,
    pub new: Vec<u8>,
}

/// A run of bytes written as hexadecimal digits, two a byte.
pub(crate) fn hex(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(2) || !text.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

/// An offset in the image, hexadecimal, with or without `0x`.
pub(crate) fn offset(text: &str) -> Option<usize> {
    let digits = text.strip_prefix("0x").unwrap_or(text);
    digits.bytes().all(|c| c.is_ascii_hexdigit()).then(|| usize::from_str_radix(digits, 16).ok())?
}

/// The file's patches, and the numbers (from 1) of the lines that are not one.
pub fn parse(text: &str) -> (Vec<Patch>, Vec<usize>) {
    let (mut patches, mut bad) = (Vec::new(), Vec::new());
    for (n, line) in text.lines().enumerate() {
        let mut fields = line.split('#').next().unwrap_or_default().split_whitespace();
        let Some(first) = fields.next() else {
            continue;
        };
        let patch = (|| {
            let (offset, old, new) = (offset(first)?, hex(fields.next()?)?, hex(fields.next()?)?);
            (old.len() == new.len() && fields.next().is_none()).then_some(Patch { offset, old, new })
        })();
        match patch {
            Some(patch) => patches.push(patch),
            None => bad.push(n + 1),
        }
    }
    (patches, bad)
}

/// Why `patch` is not for `image`, if it is not: only a place inside it that holds the expected
/// bytes is written.
pub fn refused(patch: &Patch, image: &[u8]) -> Option<&'static str> {
    match patch.offset.checked_add(patch.old.len()).and_then(|end| image.get(patch.offset..end)) {
        None => Some("the place is outside the image"),
        Some(found) if found != patch.old => Some("the expected bytes are not there (another build?)"),
        Some(_) => None,
    }
}

/// Applies the file `TIDEWALK_TITLE_PATCH_FILE` names to the image at `base`.
///
/// # Safety
/// `base..base + size` is the mapped image, and none of its code runs yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    let Some(file) = std::env::var_os("TIDEWALK_TITLE_PATCH_FILE") else {
        return;
    };
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(file = %file.display(), %error, "TIDEWALK_TITLE_PATCH_FILE: the file cannot be read: nothing is patched");
            return;
        }
    };
    let (patches, bad) = parse(&text);
    for line in bad {
        tracing::warn!(line, "TIDEWALK_TITLE_PATCH_FILE: not `<offset> <old bytes> <new bytes>`: line refused");
    }
    // SAFETY: the mapped image, by the caller; only the places compared are read.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    let mut applied = 0;
    for patch in &patches {
        let result = match refused(patch, image) {
            Some(why) => Err(anyhow::anyhow!(why)),
            // SAFETY: inside the image and holding the expected bytes (`refused`); no title code runs.
            None => unsafe { crate::callhook::patch_bytes(base + patch.offset, &patch.old, &patch.new) },
        };
        match result {
            Ok(()) => applied += 1,
            Err(error) => tracing::warn!(offset = format!("{:#x}", patch.offset), %error, "TIDEWALK_TITLE_PATCH_FILE: patch refused"),
        }
    }
    tracing::info!(applied, of = patches.len(), "changes to the title's code from a file (TIDEWALK_TITLE_PATCH_FILE)");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_and_bad_ones_named() {
        let text = "# a comment\n\n10 0102 a1B2 # two bytes\n0x20 ff 00\n30 01 0203\n40 0g 00\nzz 01 02\n50 01\n60 01 02 03\n70 012 345\n";
        let (patches, bad) = parse(text);
        assert_eq!(
            patches,
            [
                Patch { offset: 0x10, old: vec![1, 2], new: vec![0xa1, 0xb2] },
                Patch { offset: 0x20, old: vec![0xff], new: vec![0] },
            ]
        );
        // Lengths that differ, not hexadecimal (twice), a field short, a field over, half a byte.
        assert_eq!(bad, [5, 6, 7, 8, 9, 10]);
        assert_eq!(hex("+f"), None);
        assert_eq!(offset("+f"), None);
    }

    #[test]
    fn only_the_expected_bytes_are_replaced() {
        let image = [0u8, 1, 2, 3];
        let patch = |offset, old: &[u8]| Patch { offset, old: old.to_vec(), new: old.to_vec() };
        assert_eq!(refused(&patch(1, &[1, 2]), &image), None);
        assert_eq!(refused(&patch(2, &[2, 3]), &image), None);
        assert!(refused(&patch(1, &[1, 3]), &image).is_some_and(|why| why.contains("expected")));
        assert!(refused(&patch(3, &[3, 4]), &image).is_some_and(|why| why.contains("outside")));
        assert!(refused(&patch(usize::MAX, &[0]), &image).is_some_and(|why| why.contains("outside")));
    }

    /// A refused line leaves its place alone and the next line is still written.
    #[cfg(windows)]
    #[test]
    fn a_refused_line_does_not_stop_the_next() {
        let mut image = vec![0x90u8, 0x90, 0xc3, 0xcc];
        let (patches, _) = parse("0 9191 0000\n2 c3 cc\n");
        for patch in &patches {
            if refused(patch, &image).is_none() {
                // SAFETY: a buffer of the test's, inside its bounds by `refused`.
                unsafe { crate::callhook::patch_bytes(image.as_mut_ptr() as usize + patch.offset, &patch.old, &patch.new) }.unwrap();
            }
        }
        assert_eq!(image, [0x90, 0x90, 0xcc, 0xcc]);
    }
}
